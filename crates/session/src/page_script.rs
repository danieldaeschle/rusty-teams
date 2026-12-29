use std::time::Duration;

use serde_json::{Value, json};

use crate::app::App;
use crate::error::{Error, Result};
use crate::events::{CallReason, TabControl, TabEvents};
use crate::personal_account::{
    PERSONAL_SIGN_IN_EXPRESSION, PersonalSignIn, parse_personal_sign_in,
};
use crate::request::Outcome;
use crate::scope::Scope;
use crate::session::{FETCH_SCRIPT, NOT_GRANTED_PREFIX, Session};

const TOKEN_MARKER: &str = "if (!token) return {noToken: true, refreshError, page};";
const ACQUIRE_CALL: &str = "const {token, refreshError} = await acquire(resource, scope);";

/// A JS function expression: `(factory)({marginMs, forceRefresh})` resolves to `acquire(resource, scope)`, which answers `{token, refreshError}`.
pub fn token_acquirer_script() -> String {
    let call_at = FETCH_SCRIPT
        .find(ACQUIRE_CALL)
        .expect("fetch.js contains the acquire call");
    format!("{}return acquire;}})", &FETCH_SCRIPT[..call_at])
}

impl Session {
    /// Reads the Teams Free page's ready token and account name. Bearers stay in the page.
    pub async fn personal_sign_in(&self) -> Result<PersonalSignIn> {
        self.ensure_live()?;
        let body = format!("return await {};", *PERSONAL_SIGN_IN_EXPRESSION);
        let value = self
            .run_page_script(App::Personal, &body, &json!({}), false)
            .await?;
        Ok(parse_personal_sign_in(&value))
    }

    /// Opens a dedicated CDP connection to the app tab. Events of the tab arrive on the stream.
    pub async fn subscribe(&self, app: App) -> Result<(TabControl, TabEvents)> {
        let Some((control, events)) = self.transport.open(app, true).await? else {
            return Err(self.no_app_tab().await);
        };
        Ok((control, events.expect("opened with events")))
    }

    /// No app tab. When the browser stands on the microsoft sign-in the session ran out
    /// (the daily timeout), that is a sign-in and not a missing tab.
    pub(crate) async fn no_app_tab(&self) -> Error {
        match self.transport.diagnose(self.config.apps).await {
            Ok(diagnosis) if diagnosis.login_pending => {
                Error::LoginRequired("sign in in the browser window".into())
            }
            _ => Error::NoAppTab,
        }
    }

    /// Runs `body` inside the app tab after the token lookup of the fetch script.
    /// `body` is an async function body that sees `token` and `args`; the token never leaves the page.
    pub async fn run_with_token(
        &self,
        app: App,
        scope: &Scope,
        body: &str,
        args: &Value,
        force_refresh: bool,
        has_write: bool,
    ) -> Result<Value> {
        self.run_with_token_allowing(
            app,
            scope,
            body,
            args,
            force_refresh,
            Duration::ZERO,
            has_write,
        )
        .await
    }

    /// Like `run_with_token`, waiting `extra` beyond the evaluate timeout, e.g. for a large upload.
    pub async fn run_with_token_allowing(
        &self,
        app: App,
        scope: &Scope,
        body: &str,
        args: &Value,
        force_refresh: bool,
        extra: Duration,
        has_write: bool,
    ) -> Result<Value> {
        self.run_with_token_with_reason(
            app,
            scope,
            body,
            args,
            force_refresh,
            extra,
            has_write,
            CallReason::Normal,
        )
        .await
    }

    pub(crate) async fn run_with_token_with_reason(
        &self,
        app: App,
        scope: &Scope,
        body: &str,
        args: &Value,
        force_refresh: bool,
        extra: Duration,
        has_write: bool,
        reason: CallReason,
    ) -> Result<Value> {
        let marker_at = FETCH_SCRIPT
            .find(TOKEN_MARKER)
            .expect("fetch.js contains the token marker");
        let payload = json!({
            "requests": [],
            "resource": scope.resource,
            "scope": scope.name,
            "nestedApp": scope.nested_app_json(),
            "marginMs": self.config.refresh_margin.as_millis() as u64,
            "concurrency": 1,
            "maxBytes": 1,
            "forceRefresh": force_refresh,
            "tenant": self.tenant(),
            "expectedUser": self.transport.expected_user(),
        });
        let script = format!(
            "{head}{TOKEN_MARKER}\nconst args = {args};\n{body}\n}})",
            head = &FETCH_SCRIPT[..marker_at]
        );
        let expression = format!("({script})({payload})");
        let outcome = self
            .evaluate_in_allowing_with_reason(app, &expression, extra, has_write, reason)
            .await?;
        let Some(outcome) = outcome else {
            return Err(self.no_app_tab().await);
        };
        if outcome.get("noToken").and_then(Value::as_bool) == Some(true) {
            let outcome: Outcome = serde_json::from_value(outcome)
                .map_err(|error| Error::Cdp(format!("unexpected page answer: {error}")))?;
            let reason = outcome.refresh_error.unwrap_or_default();
            self.login_ended.token_refused(&scope.to_string(), &reason);
            if reason.starts_with(NOT_GRANTED_PREFIX) {
                return Err(Error::LoginRequired(format!(
                    "{app} app is not granted {scope}"
                )));
            }
            let mut detail = if reason.is_empty() {
                String::new()
            } else {
                format!(" (token refresh failed in {app}: {reason})")
            };
            if let Some(page) = outcome.page {
                detail.push_str(&format!(" [{app}: {page}]"));
            }
            return Err(Error::NoFreshToken {
                scope: scope.to_string(),
                detail,
            });
        }
        self.login_ended.token_works(&scope.to_string());
        Ok(outcome)
    }

    /// Runs `body` inside the app tab directly on `args`, with no acquire-token gate first.
    /// For the personal path, where chatsvc/CSA calls carry only page cookies (ADR 0031): no
    /// Graph scope, no consumer bearer, nothing held in Rust.
    pub async fn run_page_script(
        &self,
        app: App,
        body: &str,
        args: &Value,
        has_write: bool,
    ) -> Result<Value> {
        self.run_page_script_allowing(app, body, args, Duration::ZERO, has_write)
            .await
    }

    /// Like `run_page_script`, waiting `extra` beyond the evaluate timeout, e.g. for a large upload.
    pub async fn run_page_script_allowing(
        &self,
        app: App,
        body: &str,
        args: &Value,
        extra: Duration,
        has_write: bool,
    ) -> Result<Value> {
        self.ensure_live()?;
        let script = format!("(async () => {{\nconst args = {args};\n{body}\n}})");
        let expression = format!("({script})()");
        let outcome = self
            .evaluate_in_allowing(app, &expression, extra, has_write)
            .await?;
        outcome.ok_or(Error::NoAppTab)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::error::LOADING_DOCUMENT_DENIAL;
    use crate::events::TabChannel;
    use crate::request::{Method, Request};
    use crate::session::SessionConfig;
    use crate::test_tab::ScriptedTab;
    use crate::transport::{BoxFuture, Diagnosis, OpenedTab, Transport};

    #[tokio::test(start_paused = true)]
    async fn a_slow_page_script_gets_the_extra_time_it_asks_for() {
        let session =
            Session::with_transport(ScriptedTab::answering(Vec::new()), SessionConfig::default())
                .await
                .unwrap();
        let scope = Scope::graph("User.Read");
        let wait = SessionConfig::default().evaluate_timeout * 2;
        let plain = tokio::time::timeout(
            wait,
            session.run_with_token(App::Teams, &scope, "", &json!({}), false, false),
        )
        .await;
        assert!(matches!(plain, Ok(Err(Error::Cdp(_)))), "{plain:?}");
        let allowing = tokio::time::timeout(
            wait,
            session.run_with_token_allowing(App::Teams, &scope, "", &json!({}), false, wait, false),
        )
        .await;
        assert!(allowing.is_err(), "still waiting for the page");
    }

    #[tokio::test]
    async fn an_independent_queue_reaches_the_personal_page() {
        let session = Session::with_transport(
            ScriptedTab::answering(Vec::new()),
            SessionConfig::for_personal(),
        )
        .await
        .unwrap();
        // The scripted browser has no personal tab: the lookup must report that, not panic.
        let outcome = session
            .with_independent_page_queue()
            .run_page_script(App::Personal, "", &json!({}), false)
            .await;
        assert!(matches!(outcome, Err(Error::NoAppTab)), "{outcome:?}");
    }

    struct MissingAfterRevoke {
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }

    impl crate::transport::Transport for MissingAfterRevoke {
        fn check(&self) -> crate::transport::BoxFuture<'_, crate::error::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(
            &self,
            _app: App,
            _with_events: bool,
        ) -> crate::transport::BoxFuture<
            '_,
            crate::error::Result<Option<crate::transport::OpenedTab>>,
        > {
            let entered = self.entered.clone();
            let release = self.release.clone();
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
                Ok(None)
            })
        }

        fn wake(&self, _app: App) -> crate::transport::BoxFuture<'_, crate::error::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(
            &self,
            _: &'static [App],
        ) -> crate::transport::BoxFuture<'_, crate::error::Result<crate::transport::Diagnosis>>
        {
            Box::pin(async { Ok(crate::transport::Diagnosis::default()) })
        }
    }

    #[tokio::test]
    async fn a_revoke_while_the_tab_is_missing_stays_a_withdrawn_session() {
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let session = Session::with_transport(
            Arc::new(MissingAfterRevoke {
                entered: entered.clone(),
                release: release.clone(),
            }),
            SessionConfig::default(),
        )
        .await
        .unwrap();
        let pending = {
            let session = session.clone();
            tokio::spawn(async move {
                session
                    .run_page_script(App::Teams, "", &json!({}), false)
                    .await
            })
        };
        entered.notified().await;
        session.revoke();
        release.notify_one();
        let outcome = pending.await.unwrap();
        assert!(
            matches!(&outcome, Err(Error::LoginRequired(detail)) if detail == crate::PERSONAL_SESSION_WITHDRAWN),
            "{outcome:?}"
        );
    }

    #[tokio::test]
    async fn a_revoked_session_does_not_dispatch_queued_page_work() {
        let tab = ScriptedTab::answering(Vec::new());
        let session = Session::with_transport(tab.clone(), SessionConfig::default())
            .await
            .unwrap();
        let first = {
            let session = session.clone();
            tokio::spawn(async move {
                session
                    .run_page_script(App::Teams, "", &json!({}), false)
                    .await
            })
        };
        let started = tokio::time::Instant::now();
        while tab.expressions().is_empty() {
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "the first page script never reached the tab"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let second = {
            let session = session.clone();
            tokio::spawn(async move {
                session
                    .run_page_script(App::Teams, "", &json!({}), false)
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        session.revoke();
        tab.push(json!({}));
        let first = first.await.unwrap();
        let second = second.await.unwrap();
        assert!(first.is_ok(), "{first:?}");
        assert!(
            matches!(&second, Err(Error::LoginRequired(detail)) if detail == crate::PERSONAL_SESSION_WITHDRAWN),
            "{second:?}"
        );
        assert_eq!(tab.expressions().len(), 1);
    }

    #[test]
    fn the_dummy_user_never_counts_as_a_dead_login() {
        // the shared sign-in check skips the dummy user in its own way
        let script = crate::session::FETCH_SCRIPT.replace(crate::ASKS_FOR_SIGN_IN_SCRIPT, "");
        let checks = script.matches(r"/^tmp\.auth\.v1\.").count();
        // the proxy refusal asks the shared check, which only counts the active account
        assert!(script.contains(r#"teamsAsksForSignIn(/"InteractionRequired"/)"#));
        assert_eq!(
            checks,
            script.matches(r"/^tmp\.auth\.v1\.(?!dummy-user)").count()
        );
    }

    #[test]
    fn acquirer_script_returns_the_acquire_function_before_any_request_runs() {
        let script = token_acquirer_script();
        assert!(script.starts_with("(async ({"));
        assert!(script.ends_with("return acquire;})"));
        assert!(!script.contains("const run = "));
    }

    struct FailFirstEvaluate {
        calls: Arc<AtomicUsize>,
        first: String,
    }

    impl Transport for FailFirstEvaluate {
        fn check(&self) -> BoxFuture<'_, Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(&self, app: App, _with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
            let calls = self.calls.clone();
            let first = self.first.clone();
            Box::pin(async move {
                if app != App::Teams {
                    return Ok(None);
                }
                let TabChannel {
                    control,
                    mut commands,
                    ..
                } = TabChannel::new(false);
                tokio::spawn(async move {
                    while let Some(mut command) = commands.recv().await {
                        if !command.begin_dispatch() {
                            continue;
                        }
                        if command.method != "Runtime.evaluate" {
                            command.respond(Ok(json!({})));
                            continue;
                        }
                        if command.params["expression"] == "document.URL" {
                            command.respond(Ok(json!({"result": {"value": "about:blank"}})));
                            continue;
                        }
                        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                            command.respond(Err(Error::Cdp(first.clone())));
                            continue;
                        }
                        command.respond(Ok(json!({"result": {"value": {"ok": true}}})));
                    }
                });
                Ok(Some((control, None)))
            })
        }

        fn wake(&self, _app: App) -> BoxFuture<'_, Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(&self, _apps: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
            Box::pin(async { Ok(Diagnosis::default()) })
        }
    }

    #[tokio::test]
    async fn a_write_retries_a_cold_document_denial() {
        let calls = Arc::new(AtomicUsize::new(0));
        let session = Session::with_transport(
            Arc::new(FailFirstEvaluate {
                calls: calls.clone(),
                first: LOADING_DOCUMENT_DENIAL.to_owned(),
            }),
            SessionConfig::default(),
        )
        .await
        .unwrap();
        let outcome = session
            .run_page_script(App::Teams, "", &json!({}), true)
            .await;
        assert!(outcome.is_ok(), "{outcome:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_token_write_retries_a_cold_document_denial() {
        let calls = Arc::new(AtomicUsize::new(0));
        let session = Session::with_transport(
            Arc::new(FailFirstEvaluate {
                calls: calls.clone(),
                first: LOADING_DOCUMENT_DENIAL.to_owned(),
            }),
            SessionConfig::default(),
        )
        .await
        .unwrap();
        let outcome = session
            .run_with_token(
                App::Teams,
                &Scope::graph("User.Read"),
                "",
                &json!({}),
                false,
                true,
            )
            .await;
        assert!(outcome.is_ok(), "{outcome:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_write_does_not_retry_an_ambiguous_page_error() {
        let calls = Arc::new(AtomicUsize::new(0));
        let session = Session::with_transport(
            Arc::new(FailFirstEvaluate {
                calls: calls.clone(),
                first: "websocket closed".into(),
            }),
            SessionConfig::default(),
        )
        .await
        .unwrap();
        let outcome = session
            .run_page_script(App::Teams, "", &json!({}), true)
            .await;
        assert!(
            matches!(outcome, Err(Error::WriteInterrupted(_))),
            "{outcome:?}"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    /// Teams URL, but `document` inside until the tab has loaded.
    struct LoadingTab {
        document: &'static str,
        loaded_at: tokio::time::Instant,
        evaluations: Arc<AtomicUsize>,
        finished: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl LoadingTab {
        async fn session(
            document: &'static str,
            load_time: Duration,
        ) -> (Session, Arc<AtomicUsize>) {
            let (session, evaluations, _) = Self::recorded(document, load_time).await;
            (session, evaluations)
        }

        async fn recorded(
            document: &'static str,
            load_time: Duration,
        ) -> (
            Session,
            Arc<AtomicUsize>,
            Arc<std::sync::Mutex<Vec<String>>>,
        ) {
            let finished = Arc::<std::sync::Mutex<Vec<String>>>::default();
            let evaluations = Arc::new(AtomicUsize::new(0));
            let session = Session::with_transport(
                Arc::new(LoadingTab {
                    document,
                    loaded_at: tokio::time::Instant::now() + load_time,
                    evaluations: evaluations.clone(),
                    finished: finished.clone(),
                }),
                SessionConfig::default(),
            )
            .await
            .unwrap();
            (session, evaluations, finished)
        }
    }

    impl Transport for LoadingTab {
        fn check(&self) -> BoxFuture<'_, Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(&self, _app: App, _with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
            let document = self.document;
            let loaded_at = self.loaded_at;
            let evaluations = self.evaluations.clone();
            let finished = self.finished.clone();
            Box::pin(async move {
                let TabChannel {
                    control,
                    mut commands,
                    ..
                } = TabChannel::new(false);
                tokio::spawn(async move {
                    while let Some(mut command) = commands.recv().await {
                        if !command.begin_dispatch() {
                            continue;
                        }
                        if command.method != "Runtime.evaluate" {
                            command.respond(Ok(json!({})));
                            continue;
                        }
                        if command.params["expression"] == "document.URL" {
                            command.respond(Ok(json!({"result": {"value": document}})));
                            continue;
                        }
                        evaluations.fetch_add(1, Ordering::SeqCst);
                        let script = command.params["expression"].to_string();
                        command.respond(Ok(if tokio::time::Instant::now() < loaded_at {
                            json!({"exceptionDetails": {"exception": {
                                "description": format!("SecurityError: {LOADING_DOCUMENT_DENIAL}.")
                            }}})
                        } else {
                            finished.lock().unwrap().push(script);
                            json!({"result": {"value": crate::test_tab::page_result(200, None)}})
                        }));
                    }
                });
                Ok(Some((control, None)))
            })
        }

        fn wake(&self, _app: App) -> BoxFuture<'_, Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(&self, _apps: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
            Box::pin(async { Ok(Diagnosis::default()) })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_request_waits_for_a_slowly_loading_tab() {
        let (session, evaluations) =
            LoadingTab::session("about:blank", Duration::from_secs(4)).await;
        let request = Request::with_body(
            Method::Put,
            "https://presence.teams.microsoft.com/v1/me/forceavailability/",
            json!({"availability": "Busy"}),
        );
        let answer = session
            .send(request, &Scope::graph("User.Read"))
            .await
            .unwrap();
        assert_eq!(answer.status, 200);
        assert!(evaluations.load(Ordering::SeqCst) <= 18);
    }

    #[tokio::test(start_paused = true)]
    async fn a_page_script_waits_for_a_slowly_loading_tab() {
        let (session, _) = LoadingTab::session("about:blank", Duration::from_secs(4)).await;
        let outcome = session
            .run_page_script(App::Teams, "", &json!({}), false)
            .await;
        assert!(outcome.is_ok(), "{outcome:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_tab_that_never_loads_ends_the_wait() {
        let (session, evaluations) =
            LoadingTab::session("about:blank", Duration::from_secs(3600)).await;
        let started = tokio::time::Instant::now();
        let error = session
            .run_page_script(App::Teams, "", &json!({}), true)
            .await
            .unwrap_err();
        assert!(error.is_loading_document_denial(), "{error:?}");
        let waited = started.elapsed().as_secs();
        assert!((10..=11).contains(&waited), "{waited} s");
        assert!(evaluations.load(Ordering::SeqCst) <= 42);
    }

    #[tokio::test(start_paused = true)]
    async fn a_read_request_waits_for_a_slowly_loading_tab() {
        let (session, evaluations) =
            LoadingTab::session("about:blank", Duration::from_secs(4)).await;
        let answer = session
            .send(
                Request::get("https://graph.microsoft.com/v1.0/me"),
                &Scope::graph("User.Read"),
            )
            .await
            .unwrap();
        assert_eq!(answer.status, 200);
        assert!(evaluations.load(Ordering::SeqCst) <= 18);
    }

    #[tokio::test(start_paused = true)]
    async fn an_error_page_is_not_waited_for() {
        let (session, evaluations) =
            LoadingTab::session("chrome-error://chromewebdata/", Duration::from_secs(3600)).await;
        let started = tokio::time::Instant::now();
        let outcome = session
            .run_page_script(App::Teams, "", &json!({}), false)
            .await;
        assert!(outcome.is_err(), "{outcome:?}");
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(evaluations.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_later_write_does_not_overtake_one_that_waits_for_the_tab() {
        let (session, _, finished) =
            LoadingTab::recorded("about:blank", Duration::from_millis(300)).await;
        let args = json!({});
        let first = session.run_page_script(App::Teams, "/* first */", &args, true);
        let second = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            session
                .run_page_script(App::Teams, "/* second */", &args, true)
                .await
        };
        let (first, second) = tokio::join!(first, second);
        assert!(first.is_ok() && second.is_ok());
        let finished = finished.lock().unwrap();
        assert_eq!(finished.len(), 2);
        assert!(finished[0].contains("first") && finished[1].contains("second"));
    }
}
