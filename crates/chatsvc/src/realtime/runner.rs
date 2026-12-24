use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use session::{App, Session, TabControl, TabEvents};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::time::{MissedTickBehavior, interval, sleep};

use super::RealtimeConfig;
use super::callback::{CallbackReply, TrouterCallback, decode_callback, reply_expression};
use super::event::{RealtimeEvent, StatusEvent, StatusKind, decode_payload_for};
use super::host::ic3_scope;

pub(super) const DEFAULT_GLOBAL_NAME: &str = "__chatsvcTrouter";
pub(super) const DEFAULT_BINDING_NAME: &str = "__chatsvcRealtime";
pub(super) const DEFAULT_EPID_KEY: &str = "__chatsvcEpid";
const WORKER_TEMPLATE: &str = include_str!("../../assets/trouter.js");
const PERSONAL_TOKEN_SCRIPT: &str = include_str!("../../assets/personal_cookie_fetch.js");
const FORWARD_CALLBACKS_OFF: &str = "const FORWARD_CALLBACKS = false;";
const REGISTRATION_OFF: &str = "const RINGABLE = false;";
const WORK_REGISTRAR: &str = "location.origin + '/registrar/prod/V2/registrations'";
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
const STOP_STEP_TIMEOUT: Duration = Duration::from_secs(10);

/// The page worker with this instance's names baked in.
#[derive(Clone)]
pub(super) struct PageScript {
    pub global_name: String,
    pub binding_name: String,
    pub worker_source: String,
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
        }
    }

    fn ensure_body(&self) -> String {
        format!(
            "{}\nreturn window.{}.ensure({{token, host: args.host, registrar: args.registrar, activity: args.activity}});",
            self.worker_source, self.global_name
        )
    }

    /// Personal mode primes the SkypeToken inside the page, then hands it to the worker.
    /// The token is never returned to Rust (ADR 0031).
    fn personal_ensure_body(&self) -> String {
        format!(
            "const auth = (async () => {{\n\
             const args = {{url: 'https://teams.live.com/', method: 'GET', headers: {{}}}};\n\
             {script}\n\
             }})();\n\
             const authResult = await auth;\n\
             if (!authResult || !authResult.status || authResult.status >= 400) \
             return {{error: 'personal_authz_http_' + (authResult && authResult.status ? authResult.status : 0)}};\n\
             const cached = window.__rustyTeamsPersonalSkype;\n\
             if (!cached || !cached.token) return {{error: 'no_personal_skypetoken'}};\n\
             {worker}\n\
             return window.{name}.ensure({{token: cached.token, host: args.host, activity: args.activity}});",
            script = PERSONAL_TOKEN_SCRIPT,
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

    fn confirm_alive_expression(&self) -> String {
        format!(
            "window.{name} ? window.{name}.confirmAlive() : null",
            name = self.global_name
        )
    }

    fn stop_expression(&self) -> String {
        format!(
            "window.{name} ? window.{name}.stop() : null",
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
    events: Option<TabEvents>,
    script_identifier: String,
    stop_expression: String,
    cleaned: bool,
}

pub(super) async fn attach(
    session: &Session,
    script: &PageScript,
    app: App,
) -> crate::error::Result<Attached> {
    let (control, events) = session.subscribe(app).await?;
    control.enable_events().await?;
    control.add_binding(&script.binding_name).await?;
    let script_identifier = control.inject_script(&script.worker_source).await?;
    Ok(Attached {
        control,
        events: Some(events),
        script_identifier,
        stop_expression: script.stop_expression(),
        cleaned: false,
    })
}

impl Attached {
    pub(super) async fn shutdown(mut self) {
        self.cleaned = true;
        let control = self.control.clone();
        let events = self.events.take();
        let stop_expression = self.stop_expression.clone();
        let script_identifier = self.script_identifier.clone();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _ =
                tokio::time::timeout(STOP_STEP_TIMEOUT, control.evaluate(&stop_expression)).await;
            let _ = tokio::time::timeout(
                STOP_STEP_TIMEOUT,
                control.remove_injected_script(&script_identifier),
            )
            .await;
            drop(events);
            let _ = done_tx.send(());
        });
        track_pending_cleanup(task);
        let _ = done_rx.await;
    }
}

static PENDING_CLEANUPS: std::sync::LazyLock<std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>> =
    std::sync::LazyLock::new(Default::default);

/// Registers a cleanup task (from `Attached::drop` or a dropped page-runner `Realtime`) so
/// `wait_pending_cleanup()` can await it before a replacement attaches to the same page global.
pub(super) fn track_pending_cleanup(handle: tokio::task::JoinHandle<()>) {
    let mut guard = PENDING_CLEANUPS.lock().expect("pending cleanups lock");
    guard.retain(|existing| !existing.is_finished());
    guard.push(handle);
}

/// Awaits any page-runner cleanup tasks registered by dropping an `Attached` guard or an
/// unstopped page-runner `Realtime`.
pub async fn wait_pending_cleanup() {
    let pending: Vec<_> = {
        let mut guard = PENDING_CLEANUPS.lock().expect("pending cleanups lock");
        std::mem::take(&mut *guard)
    };
    for handle in pending {
        let _ = handle.await;
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let control = self.control.clone();
        let events = self.events.take();
        let stop_expression = self.stop_expression.clone();
        let script_identifier = self.script_identifier.clone();
        let cleanup = handle.spawn(async move {
            let _ =
                tokio::time::timeout(STOP_STEP_TIMEOUT, control.evaluate(&stop_expression)).await;
            let _ = tokio::time::timeout(
                STOP_STEP_TIMEOUT,
                control.remove_injected_script(&script_identifier),
            )
            .await;
            drop(events);
        });
        track_pending_cleanup(cleanup);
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
    registrar: String,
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
        registrar: String,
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
            registrar,
            output,
            activity,
            resend,
            force_refresh: false,
            last_error: None,
        }
    }

    pub(super) async fn ensure(&mut self) -> session::Result<Value> {
        let args = json!({
            "host": self.host,
            "registrar": self.registrar,
            "activity": activity_label(*self.activity.borrow()),
        });
        let outcome = if self.config.app == App::Personal {
            self.session
                .run_page_script(
                    App::Personal,
                    &self.script.personal_ensure_body(),
                    &args,
                    true,
                )
                .await
        } else {
            self.session
                .run_with_token(
                    App::Teams,
                    &ic3_scope(),
                    &self.script.ensure_body(),
                    &args,
                    self.force_refresh,
                    true,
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
        let mut tick = interval(self.config.ensure_interval);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        tick.tick().await;
        self.ensure_and_report().await;
        let retry_signal = self.config.retry.clone();
        loop {
            tokio::select! {
                event = attached.events.as_mut().expect("events present while driving").recv() => {
                    let Some(event) = event else { return DriveEnd::TabLost };
                    if let Some(payload) = event.binding_payload(&self.script.binding_name) {
                        self.forward_payload(payload);
                    } else if is_main_frame_navigation(&event.method, &event.params) {
                        sleep(self.config.navigation_settle).await;
                        self.ensure_and_report().await;
                    }
                }
                _ = tick.tick() => self.ensure_and_report().await,
                _ = async {
                    match &retry_signal {
                        Some(signal) => signal.notified().await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.ensure_and_report().await;
                    let expression = self.script.confirm_alive_expression();
                    let _ = attached.control.evaluate(&expression).await;
                }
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
                done = &mut *stop => {
                    attached.shutdown().await;
                    return DriveEnd::Stopped(done.ok());
                }
                _ = self.output.closed() => {
                    attached.shutdown().await;
                    return DriveEnd::Stopped(None);
                }
            }
        }
    }

    fn forward_payload(&mut self, payload: &str) {
        if let Some(callback) = decode_callback(payload) {
            let _ = self.callbacks.output.send(callback);
            return;
        }
        let personal = self.config.app == session::App::Personal;
        let Ok(event) = decode_payload_for(payload, personal) else {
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
            Ok(outcome) => match outcome.get("error").and_then(Value::as_str) {
                // A personal page without a usable token answers instead of failing.
                Some(error) => self.report_error(format!("ensure_failed: {error}")),
                None => self.last_error = None,
            },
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
        assert_eq!(
            script.confirm_alive_expression(),
            "window.__chatsvcTrouter ? window.__chatsvcTrouter.confirmAlive() : null"
        );
        assert!(script.worker_source.contains("PROOF_WAIT_MS = 4000"));
        assert!(script.worker_source.contains("no_answer_to_probe"));
        assert!(script.worker_source.contains("confirmAlive"));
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
        assert!(ensure_body.starts_with("(() => {"));
        assert!(ensure_body.trim_end().ends_with(
            "window.__chatsvcTrouter.ensure({token, host: args.host, registrar: args.registrar, activity: args.activity});"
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
        assert_eq!(
            script.stop_expression(),
            "window.__callingTrouter ? window.__callingTrouter.stop() : null"
        );
        let default_script = PageScript::new(&RealtimeConfig::default());
        assert!(default_script.worker_source.contains(FORWARD_CALLBACKS_OFF));
    }

    #[test]
    fn personal_worker_uses_the_live_captured_registrar_and_skype_token() {
        let script = PageScript::new(&RealtimeConfig::personal());
        assert!(script.worker_source.contains(PERSONAL_REGISTRAR));
        assert!(!script.worker_source.contains(WORK_REGISTRAR));
        assert_eq!(script.worker_source.matches(SKYPE_HEADER).count(), 5);
        assert!(!script.worker_source.contains(BEARER_HEADER));
        // The replacement lands inside an object literal, so the header name stays quoted.
        // Unquoted it reads `{X-Skypetoken: ...}`, which is a SyntaxError in the page.
        assert!(
            script
                .worker_source
                .contains("? {'X-Skypetoken': state.token}")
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
                    .contains("RINGABLE ? {productContext: IS_PERSONAL ? 'TFL' : ''} : {}")
            );
        }
    }
}
