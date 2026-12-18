use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use session::{App, Session, TabControl, TabEvents};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::time::{MissedTickBehavior, interval, sleep};

use super::RealtimeConfig;
use super::callback::{CallbackReply, TrouterCallback, decode_callback, reply_expression};
use super::event::{RealtimeEvent, StatusEvent, StatusKind, decode_payload};
use super::host::ic3_scope;

pub(super) const DEFAULT_GLOBAL_NAME: &str = "__chatsvcTrouter";
pub(super) const DEFAULT_BINDING_NAME: &str = "__chatsvcRealtime";
pub(super) const DEFAULT_EPID_KEY: &str = "__chatsvcEpid";
const WORKER_TEMPLATE: &str = include_str!("../../assets/trouter.js");
const PERSONAL_TOKEN_SCRIPT: &str = include_str!("../../assets/personal_cookie_fetch.js");
const FORWARD_CALLBACKS_OFF: &str = "const FORWARD_CALLBACKS = false;";
const REGISTRATION_OFF: &str = "const RINGABLE = false;";
const WORK_REGISTRAR: &str = "'https://teams.cloud.microsoft/registrar/prod/V2/registrations'";
const PERSONAL_REGISTRAR: &str = "'https://teams.microsoft.com/registrar/prod/v2/registrations'";
const BEARER_HEADER: &str = "Authorization: 'Bearer ' + state.token";
const SKYPE_HEADER: &str = "'X-Skypetoken': state.token";
const WORK_CALLING_REGISTRATION: &str =
    "{appId: 'SkypeSpacesWeb', templateKey: 'SkypeSpacesWeb_2.6'}";
const PERSONAL_CALLING_REGISTRATION: &str =
    "{appId: 'SkypeSpacesWeb', templateKey: 'TFLSkypeSpacesWeb_2.0'}";
const REGISTRATION_CHOICE: &str = "RINGABLE ? CALLING_REGISTRATION : WORKER_REGISTRATION";
const WORK_UA: &str = "ua: 'TeamsCDL'";
const PERSONAL_UA: &str = "ua: 'SkypeSpaces'";
const WORK_PLATFORM: &str = "platform: 'chrome'";
const PERSONAL_PLATFORM: &str = "platform: 'edgeChromium'";
const ATTACH_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_STEP_TIMEOUT: Duration = Duration::from_secs(10);

/// The page worker with this instance's names baked in.
#[derive(Clone)]
pub(super) struct PageScript {
    pub global_name: String,
    pub binding_name: String,
    pub worker_source: String,
    generation: String,
}

impl PageScript {
    pub(super) fn new(config: &RealtimeConfig) -> Self {
        let names = &config.instance;
        let quoted = |name: &str| format!("'{name}'");
        let mut worker_source = WORKER_TEMPLATE
            .replace(&quoted(DEFAULT_GLOBAL_NAME), &quoted(&names.global))
            .replace(&quoted(DEFAULT_BINDING_NAME), &quoted(&names.binding))
            .replace(
                &quoted(DEFAULT_EPID_KEY),
                &quoted(&names.endpoint_storage_key),
            );
        if config.forward_callbacks {
            worker_source =
                worker_source.replace(FORWARD_CALLBACKS_OFF, "const FORWARD_CALLBACKS = true;");
        }
        if config.ringable {
            worker_source = worker_source.replace(REGISTRATION_OFF, "const RINGABLE = true;");
        }
        if config.app == App::Personal {
            worker_source = worker_source
                .replace(WORK_REGISTRAR, PERSONAL_REGISTRAR)
                .replace(BEARER_HEADER, SKYPE_HEADER)
                .replace(WORK_CALLING_REGISTRATION, PERSONAL_CALLING_REGISTRATION)
                .replace(REGISTRATION_CHOICE, "CALLING_REGISTRATION")
                .replace(WORK_UA, PERSONAL_UA)
                .replace(WORK_PLATFORM, PERSONAL_PLATFORM);
        }
        PageScript {
            global_name: names.global.clone(),
            binding_name: names.binding.clone(),
            worker_source,
            generation: uuid::Uuid::new_v4().to_string(),
        }
    }

    fn owner_property(&self) -> String {
        format!("window.{}Owner", self.global_name)
    }

    fn generation_matches(&self) -> String {
        format!("{} === '{}'", self.owner_property(), self.generation)
    }

    fn ensure_guard(&self) -> String {
        format!("if (!({})) return null;", self.generation_matches())
    }

    /// Only attaching a runner claims ownership. A late ensure must not create
    /// another worker after its runner has stopped or a replacement has attached.
    fn attach_source(&self) -> String {
        format!(
            "(() => {{ if (window.top !== window || !location.origin.startsWith('https://teams.')) return; if (!({matches}) && window.{name}) void window.{name}.stop(); {owner} = '{generation}'; {worker} }})();",
            matches = self.generation_matches(),
            name = self.global_name,
            owner = self.owner_property(),
            generation = self.generation,
            worker = self.worker_source,
        )
    }

    fn ensure_body(&self) -> String {
        format!(
            "{}\n{}\nreturn window.{}.ensure({{token, host: args.host, activity: args.activity}});",
            self.ensure_guard(),
            self.worker_source,
            self.global_name
        )
    }

    /// Personal mode primes the SkypeToken inside the page, then hands it to the worker.
    /// The token is never returned to Rust (ADR 0031).
    fn personal_ensure_body(&self) -> String {
        format!(
            "{guard}\n\
            const auth = (async () => {{\n\
             const args = {{url: 'https://teams.live.com/', method: 'GET', headers: {{}}}};\n\
             {script}\n\
             }})();\n\
             const authResult = await auth;\n\
             {guard}\n\
             if (!authResult || !authResult.status || authResult.status >= 400) \
             return {{error: 'personal_authz_http_' + (authResult && authResult.status ? authResult.status : 0)}};\n\
             const cached = window.__rustyTeamsPersonalSkype;\n\
             if (!cached || !cached.token) return {{error: 'no_personal_skypetoken'}};\n\
             {worker}\n\
             return window.{name}.ensure({{token: cached.token, host: args.host, activity: args.activity}});",
            script = PERSONAL_TOKEN_SCRIPT,
            guard = self.ensure_guard(),
            worker = self.worker_source,
            name = self.global_name,
        )
    }

    fn set_activity_expression(&self, active: bool) -> String {
        format!(
            "window.{name} ? window.{name}.setActivity('{state}') : null",
            name = self.global_name,
            state = activity_label(active)
        )
    }

    fn resend_activity_expression(&self) -> String {
        format!(
            "window.{name} ? window.{name}.resendActivity() : null",
            name = self.global_name
        )
    }

    fn stop_expression(&self) -> String {
        format!(
            "(() => {{ if (!({matches})) return null; {owner} = null; return window.{name} ? window.{name}.stop() : null; }})()",
            matches = self.generation_matches(),
            owner = self.owner_property(),
            name = self.global_name
        )
    }
}

pub(super) struct CallbackPipes {
    pub output: mpsc::UnboundedSender<TrouterCallback>,
    pub replies: mpsc::UnboundedReceiver<CallbackReply>,
}

pub(super) struct Attached {
    control: TabControl,
    events: TabEvents,
    script_identifier: String,
    stop_expression: String,
}

pub(super) async fn attach(
    session: &Session,
    script: &PageScript,
    app: App,
) -> crate::error::Result<Attached> {
    attach_within(session, script, app, ATTACH_TIMEOUT).await
}

async fn attach_within(
    session: &Session,
    script: &PageScript,
    app: App,
    limit: Duration,
) -> crate::error::Result<Attached> {
    let deadline = tokio::time::Instant::now() + limit;
    let timed_out = |_| session::Error::Cdp("realtime page attachment timed out".into());
    let (control, events) = tokio::time::timeout_at(deadline, session.subscribe(app))
        .await
        .map_err(timed_out)??;
    tokio::time::timeout_at(deadline, control.enable_events())
        .await
        .map_err(timed_out)??;
    tokio::time::timeout_at(deadline, control.add_binding(&script.binding_name))
        .await
        .map_err(timed_out)??;
    let source = script.attach_source();
    let script_identifier = tokio::time::timeout_at(deadline, control.preload_script(&source))
        .await
        .map_err(timed_out)??;
    let attached = Attached {
        control,
        events,
        script_identifier,
        stop_expression: script.stop_expression(),
    };
    let evaluated = tokio::time::timeout_at(deadline, attached.control.evaluate(&source))
        .await
        .map_err(timed_out)
        .and_then(|result| result);
    if let Err(error) = evaluated {
        // The script identifier is already known, so a failed current-document
        // evaluation cannot skip removal of the registered preload.
        attached.shutdown().await;
        return Err(error.into());
    }
    Ok(attached)
}

impl Attached {
    pub(super) async fn shutdown(self) {
        let _ = tokio::time::timeout(
            STOP_STEP_TIMEOUT,
            self.control.remove_injected_script(&self.script_identifier),
        )
        .await;
        let _ = tokio::time::timeout(
            STOP_STEP_TIMEOUT,
            self.control.evaluate(&self.stop_expression),
        )
        .await;
    }
}

enum DriveEnd {
    Stopped(Option<oneshot::Sender<()>>),
    TabLost,
}

pub(super) struct Runner {
    session: Session,
    config: RealtimeConfig,
    script: PageScript,
    callbacks: CallbackPipes,
    host: String,
    output: mpsc::UnboundedSender<RealtimeEvent>,
    activity: watch::Receiver<bool>,
    resend: Arc<Notify>,
    force_refresh: bool,
    last_error: Option<String>,
}

impl Runner {
    pub(super) fn new(
        session: Session,
        config: RealtimeConfig,
        script: PageScript,
        host: String,
        output: mpsc::UnboundedSender<RealtimeEvent>,
        callbacks: CallbackPipes,
        activity: watch::Receiver<bool>,
        resend: Arc<Notify>,
    ) -> Self {
        Runner {
            session,
            config,
            script,
            callbacks,
            host,
            output,
            activity,
            resend,
            force_refresh: false,
            last_error: None,
        }
    }

    pub(super) async fn ensure(&mut self) -> session::Result<Value> {
        let args = json!({"host": self.host, "activity": activity_label(*self.activity.borrow())});
        let outcome = if self.config.app == App::Personal {
            self.session
                .run_page_script(App::Personal, &self.script.personal_ensure_body(), &args)
                .await
        } else {
            self.session
                .run_with_token(
                    App::Teams,
                    &ic3_scope(),
                    &self.script.ensure_body(),
                    &args,
                    self.force_refresh,
                )
                .await
        };
        if outcome.is_ok() {
            self.force_refresh = false;
        }
        outcome
    }

    pub(super) async fn run(
        mut self,
        first: Attached,
        mut stop: oneshot::Receiver<oneshot::Sender<()>>,
    ) {
        let mut attached = Some(first);
        let mut backoff = Duration::from_secs(1);
        let retry_signal = self.config.retry.clone();
        loop {
            let current = match attached.take() {
                Some(current) => current,
                None => match attach(&self.session, &self.script, self.config.app).await {
                    Ok(current) => {
                        backoff = Duration::from_secs(1);
                        current
                    }
                    Err(error) => {
                        self.report_error(format!("reattach_failed: {error}"));
                        tokio::select! {
                            _ = sleep(backoff) => {}
                            _ = &mut stop => return,
                            _ = self.output.closed() => return,
                            _ = async {
                                match &retry_signal {
                                    Some(signal) => signal.notified().await,
                                    None => std::future::pending().await,
                                }
                            } => backoff = Duration::from_millis(500),
                        }
                        backoff = (backoff * 2).min(self.config.max_reattach_backoff);
                        continue;
                    }
                },
            };
            match self.drive(current, &mut stop).await {
                DriveEnd::Stopped(done) => {
                    if let Some(done) = done {
                        let _ = done.send(());
                    }
                    return;
                }
                DriveEnd::TabLost => {
                    self.send(RealtimeEvent::Status(StatusEvent {
                        kind: StatusKind::Disconnected,
                        detail: "tab_connection_lost".into(),
                    }));
                    sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }

    async fn drive(
        &mut self,
        mut attached: Attached,
        stop: &mut oneshot::Receiver<oneshot::Sender<()>>,
    ) -> DriveEnd {
        let output = self.output.clone();
        let result = tokio::select! {
            biased;
            done = &mut *stop => DriveEnd::Stopped(done.ok()),
            _ = output.closed() => DriveEnd::Stopped(None),
            ended = self.drive_until_tab_lost(&mut attached) => ended,
        };
        if matches!(result, DriveEnd::Stopped(_)) {
            attached.shutdown().await;
        }
        result
    }

    async fn drive_until_tab_lost(&mut self, attached: &mut Attached) -> DriveEnd {
        let mut tick = interval(self.config.ensure_interval);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        tick.tick().await;
        self.ensure_and_report().await;
        loop {
            tokio::select! {
                event = attached.events.recv() => {
                    let Some(event) = event else { return DriveEnd::TabLost };
                    if let Some(payload) = event.binding_payload(&self.script.binding_name) {
                        self.forward_payload(payload);
                    } else if is_main_frame_navigation(&event.method, &event.params) {
                        sleep(self.config.navigation_settle).await;
                        self.ensure_and_report().await;
                    }
                }
                _ = tick.tick() => self.ensure_and_report().await,
                _ = self.resend.notified() => {
                    let expression = self.script.resend_activity_expression();
                    let _ = attached.control.evaluate(&expression).await;
                }
                changed = self.activity.changed() => {
                    if changed.is_ok() {
                        let expression = self.script.set_activity_expression(*self.activity.borrow_and_update());
                        let _ = attached.control.evaluate(&expression).await;
                    }
                }
                Some(reply) = self.callbacks.replies.recv() => {
                    let expression = reply_expression(&self.script.global_name, &reply);
                    let _ = attached.control.evaluate(&expression).await;
                }
            }
        }
    }

    fn forward_payload(&mut self, payload: &str) {
        if let Some(callback) = decode_callback(payload) {
            let _ = self.callbacks.output.send(callback);
            return;
        }
        let Ok(event) = decode_payload(payload) else {
            return;
        };
        if let RealtimeEvent::Status(status) = &event
            && status.kind == StatusKind::Error
            && is_auth_failure(&status.detail)
        {
            self.force_refresh = true;
        }
        self.send(event);
    }

    async fn ensure_and_report(&mut self) {
        match self.ensure().await {
            Ok(_) => self.last_error = None,
            Err(error) => self.report_error(format!("ensure_failed: {error}")),
        }
    }

    fn report_error(&mut self, detail: String) {
        if self.last_error.as_deref() == Some(detail.as_str()) {
            return;
        }
        self.last_error = Some(detail.clone());
        self.send(RealtimeEvent::Status(StatusEvent {
            kind: StatusKind::Error,
            detail,
        }));
    }

    fn send(&self, event: RealtimeEvent) {
        let _ = self.output.send(event);
    }
}

fn activity_label(active: bool) -> &'static str {
    if active { "active" } else { "inactive" }
}

fn is_main_frame_navigation(method: &str, params: &Value) -> bool {
    method == "Page.frameNavigated" && params.pointer("/frame/parentId").is_none()
}

fn is_auth_failure(detail: &str) -> bool {
    detail == "registrar_http_401" || detail == "registrar_http_403"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stop_interrupts_page_ensure_and_runs_both_cleanup_steps() {
        use session::{BoxFuture, Diagnosis, OpenedTab, SessionConfig, TabChannel, Transport};
        struct WaitingTransport(Arc<Notify>);
        impl Transport for WaitingTransport {
            fn check(&self) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn open(&self, _: App, _: bool) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
                Box::pin(async {
                    self.0.notify_one();
                    std::future::pending().await
                })
            }
            fn wake(&self, _: App) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn diagnose(&self, _: &'static [App]) -> BoxFuture<'_, session::Result<Diagnosis>> {
                Box::pin(async { Ok(Diagnosis::default()) })
            }
        }

        let entered = Arc::new(Notify::new());
        let session = Session::with_transport(
            Arc::new(WaitingTransport(entered.clone())),
            SessionConfig::for_personal(),
        )
        .await
        .unwrap();
        let config = RealtimeConfig::personal();
        let script = PageScript::new(&config);
        let (output, _events) = mpsc::unbounded_channel();
        let (callback_output, _callbacks) = mpsc::unbounded_channel();
        let (_replies, replies) = mpsc::unbounded_channel();
        let (_activity, activity) = watch::channel(false);
        let mut runner = Runner::new(
            session,
            config,
            script,
            String::new(),
            output,
            CallbackPipes {
                output: callback_output,
                replies,
            },
            activity,
            Arc::new(Notify::new()),
        );

        let TabChannel {
            control,
            events,
            mut commands,
            event_sink: _event_sink,
        } = TabChannel::new(true);
        let attached = Attached {
            control,
            events: events.unwrap(),
            script_identifier: "worker-script".into(),
            stop_expression: "worker.stop()".into(),
        };
        let (stop, mut receiver) = oneshot::channel();
        let task = tokio::spawn(async move { runner.drive(attached, &mut receiver).await });
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .unwrap();
        let (done, _finished) = oneshot::channel();
        stop.send(done).unwrap();
        let cleanup = async {
            let command = commands.recv().await.unwrap();
            assert_eq!(command.method, "Page.removeScriptToEvaluateOnNewDocument");
            assert_eq!(command.params["identifier"], "worker-script");
            command.respond(Ok(json!({})));
            let command = commands.recv().await.unwrap();
            assert_eq!(command.method, "Runtime.evaluate");
            assert_eq!(command.params["expression"], "worker.stop()");
            command.respond(Ok(json!({"result": {"value": null}})));
            assert!(matches!(task.await.unwrap(), DriveEnd::Stopped(Some(_))));
        };
        tokio::time::timeout(Duration::from_secs(2), cleanup)
            .await
            .unwrap();
    }

    #[test]
    fn generation_guards_late_ensures_and_replacement_cleanup() {
        let script = PageScript::new(&RealtimeConfig::personal());
        let next = PageScript::new(&RealtimeConfig::personal());
        assert_ne!(script.generation, next.generation);
        let work_guard = script.ensure_guard();
        assert!(script.ensure_body().starts_with(&work_guard));
        let personal = script.personal_ensure_body();
        let after_auth = personal
            .split("const authResult = await auth;")
            .nth(1)
            .unwrap();
        assert!(after_auth.trim_start().starts_with(&work_guard));
        let stop = script.stop_expression();
        assert!(stop.contains(&script.generation_matches()));
        assert!(stop.find("Owner = null;").unwrap() < stop.find(".stop()").unwrap());
        assert!(
            script
                .attach_source()
                .contains(&script.generation_matches())
        );
        assert!(!next.generation_matches().contains(&script.generation));
    }

    #[tokio::test]
    async fn attachment_timeout_removes_registered_preload_before_stopping_worker() {
        use session::{BoxFuture, Diagnosis, OpenedTab, SessionConfig, TabChannel, Transport};
        struct OneTab(std::sync::Mutex<Option<OpenedTab>>);
        impl Transport for OneTab {
            fn check(&self) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn open(&self, _: App, _: bool) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
                Box::pin(async { Ok(self.0.lock().unwrap().take()) })
            }
            fn wake(&self, _: App) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn diagnose(&self, _: &'static [App]) -> BoxFuture<'_, session::Result<Diagnosis>> {
                Box::pin(async { Ok(Diagnosis::default()) })
            }
        }

        let TabChannel {
            control,
            events,
            mut commands,
            event_sink: _event_sink,
        } = TabChannel::new(true);
        let session = Session::with_transport(
            Arc::new(OneTab(std::sync::Mutex::new(Some((control, events))))),
            SessionConfig::for_personal(),
        )
        .await
        .unwrap();
        let script = PageScript::new(&RealtimeConfig::personal());
        let expected_stop = script.stop_expression();
        let task = tokio::spawn(async move {
            attach_within(&session, &script, App::Personal, Duration::from_millis(100)).await
        });
        let cleanup = async {
            for method in ["Runtime.enable", "Page.enable", "Runtime.addBinding"] {
                let command = commands.recv().await.unwrap();
                assert_eq!(command.method, method);
                command.respond(Ok(json!({})));
            }
            let command = commands.recv().await.unwrap();
            assert_eq!(command.method, "Page.addScriptToEvaluateOnNewDocument");
            command.respond(Ok(json!({"identifier":"worker-script"})));
            let stuck = commands.recv().await.unwrap();
            assert_eq!(stuck.method, "Runtime.evaluate");
            // Keep the command unanswered until the setup deadline expires.
            let remove = commands.recv().await.unwrap();
            assert_eq!(remove.method, "Page.removeScriptToEvaluateOnNewDocument");
            assert_eq!(remove.params["identifier"], "worker-script");
            remove.respond(Ok(json!({})));
            let stop = commands.recv().await.unwrap();
            assert_eq!(stop.method, "Runtime.evaluate");
            assert_eq!(stop.params["expression"], expected_stop);
            stop.respond(Ok(json!({"result":{"value":null}})));
            drop(stuck);
            assert!(task.await.unwrap().is_err());
        };
        tokio::time::timeout(Duration::from_secs(3), cleanup)
            .await
            .unwrap();
    }

    #[test]
    fn only_top_level_navigations_trigger_ensure() {
        assert!(is_main_frame_navigation(
            "Page.frameNavigated",
            &json!({"frame": {"id": "a"}})
        ));
        assert!(!is_main_frame_navigation(
            "Page.frameNavigated",
            &json!({"frame": {"id": "b", "parentId": "a"}})
        ));
        assert!(!is_main_frame_navigation("Page.loadEventFired", &json!({})));
    }

    #[test]
    fn activity_is_labelled_and_set_through_the_page_global() {
        assert_eq!(activity_label(true), "active");
        assert_eq!(activity_label(false), "inactive");
        let script = PageScript::new(&RealtimeConfig::default());
        assert_eq!(
            script.set_activity_expression(false),
            "window.__chatsvcTrouter ? window.__chatsvcTrouter.setActivity('inactive') : null"
        );
    }

    #[test]
    fn resend_goes_through_the_page_global() {
        let script = PageScript::new(&RealtimeConfig::default());
        assert_eq!(
            script.resend_activity_expression(),
            "window.__chatsvcTrouter ? window.__chatsvcTrouter.resendActivity() : null"
        );
    }

    #[test]
    fn worker_reports_activity_on_change_only() {
        let worker = PageScript::new(&RealtimeConfig::default()).worker_source;
        assert!(!worker.contains("activity();"));
        assert_eq!(worker.matches("'user.activity'").count(), 1);
    }

    #[test]
    fn rejected_bearer_forces_token_refresh() {
        assert!(is_auth_failure("registrar_http_401"));
        assert!(!is_auth_failure("registrar_http_500"));
        assert!(!is_auth_failure("registrar_failed"));
    }

    #[test]
    fn ensure_body_embeds_the_worker_once_before_the_call() {
        let ensure_body = PageScript::new(&RealtimeConfig::default()).ensure_body();
        assert!(ensure_body.starts_with("if (!("));
        assert!(ensure_body.contains("(() => {"));
        assert!(ensure_body.trim_end().ends_with(
            "window.__chatsvcTrouter.ensure({token, host: args.host, activity: args.activity});"
        ));
        assert_eq!(ensure_body.matches("const VERSION").count(), 1);
    }

    #[test]
    fn second_instance_gets_its_own_page_names_and_callbacks() {
        let config = RealtimeConfig {
            instance: super::super::InstanceNames {
                global: "__callingTrouter".into(),
                binding: "__callingRealtime".into(),
                endpoint_storage_key: "__callingEpid".into(),
            },
            forward_callbacks: true,
            ..RealtimeConfig::default()
        };
        let script = PageScript::new(&config);
        assert!(!script.worker_source.contains("__chatsvc"));
        assert!(
            script
                .worker_source
                .contains("const GLOBAL_NAME = '__callingTrouter';")
        );
        assert!(
            script
                .worker_source
                .contains("const FORWARD_CALLBACKS = true;")
        );
        assert!(
            script
                .stop_expression()
                .contains("window.__callingTrouterOwner = null;")
        );
        assert!(
            script
                .stop_expression()
                .contains("window.__callingTrouter.stop()")
        );
        let default_script = PageScript::new(&RealtimeConfig::default());
        assert!(default_script.worker_source.contains(FORWARD_CALLBACKS_OFF));
    }

    #[test]
    fn personal_worker_uses_the_live_captured_registrar_and_skype_token() {
        let script = PageScript::new(&RealtimeConfig::personal());
        assert!(script.worker_source.contains(PERSONAL_REGISTRAR));
        assert!(!script.worker_source.contains(WORK_REGISTRAR));
        assert_eq!(script.worker_source.matches(SKYPE_HEADER).count(), 3);
        assert!(!script.worker_source.contains(BEARER_HEADER));
        // The replacement lands inside an object literal, so the header name stays quoted.
        // Unquoted it reads `{X-Skypetoken: ...}`, which is a SyntaxError in the page.
        assert!(
            script
                .worker_source
                .contains("headers: {'X-Skypetoken': state.token")
        );
        assert!(!script.worker_source.contains("{X-Skypetoken"));
        assert!(!script.worker_source.contains(", X-Skypetoken"));
        assert!(script.worker_source.contains(PERSONAL_CALLING_REGISTRATION));
        assert!(
            script
                .worker_source
                .contains("const registration = CALLING_REGISTRATION;")
        );
        assert!(script.worker_source.contains(PERSONAL_UA));
        assert!(script.worker_source.contains(PERSONAL_PLATFORM));

        let ensure = script.personal_ensure_body();
        assert!(ensure.contains("api/auth/v2.0/authz/consumer"));
        assert!(ensure.contains("window.__rustyTeamsPersonalSkype"));
        assert!(ensure.contains("token: cached.token"));
        assert!(!ensure.contains("Authorization: 'Bearer '"));
        // Priming only needs the SkypeToken. A /api/mt/ URL would also demand an
        // mtsvc MSAL token and abort realtime before the worker ever starts.
        assert!(ensure.contains("url: 'https://teams.live.com/'"));
        assert!(!ensure.contains("url: 'https://teams.live.com/api/mt/"));

        let work = PageScript::new(&RealtimeConfig::default());
        assert!(work.worker_source.contains(WORK_REGISTRAR));
        assert_eq!(work.worker_source.matches(BEARER_HEADER).count(), 3);
    }

    #[test]
    fn only_the_ringable_instance_registers_for_calls() {
        let ringable = PageScript::new(&RealtimeConfig {
            ringable: true,
            ..RealtimeConfig::default()
        });
        assert!(ringable.worker_source.contains("const RINGABLE = true;"));
        let quiet = PageScript::new(&RealtimeConfig::default());
        assert!(quiet.worker_source.contains(REGISTRATION_OFF));
        for script in [ringable, quiet] {
            assert!(
                script
                    .worker_source
                    .contains("{appId: 'SkypeSpacesWeb', templateKey: 'SkypeSpacesWeb_2.6'}")
            );
            assert!(
                script
                    .worker_source
                    .contains("{appId: 'TeamsCDLWebWorker', templateKey: 'TeamsCDLWebWorker_2.6'}")
            );
            assert!(
                script
                    .worker_source
                    .contains("RINGABLE ? {productContext: ''} : {}")
            );
        }
    }
}
