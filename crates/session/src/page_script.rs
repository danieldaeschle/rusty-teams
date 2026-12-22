use std::time::Duration;

use serde_json::{Value, json};

use crate::app::App;
use crate::error::{Error, Result};
use crate::events::{TabControl, TabEvents};
use crate::personal_account::{
    PERSONAL_SIGN_IN_EXPRESSION, PersonalSignIn, parse_personal_sign_in,
};
use crate::request::Outcome;
use crate::scope::Scope;
use crate::session::{FETCH_SCRIPT, NOT_GRANTED_PREFIX, Session};

const LOADING_DOCUMENT_DENIAL: &str = "Access is denied for this document";
const LOADING_DOCUMENT_WAIT: Duration = Duration::from_secs(1);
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
        let body = format!("return await {PERSONAL_SIGN_IN_EXPRESSION};");
        let value = self
            .run_page_script(App::Personal, &body, &json!({}))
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
    ) -> Result<Value> {
        self.run_with_token_allowing(app, scope, body, args, force_refresh, Duration::ZERO)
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
        });
        let script = format!(
            "{head}{TOKEN_MARKER}\nconst args = {args};\n{body}\n}})",
            head = &FETCH_SCRIPT[..marker_at]
        );
        let expression = format!("({script})({payload})");
        // Right after launch the app tab can still hold a document without storage access; it settles within a second.
        let outcome = match self.evaluate_in_allowing(app, &expression, extra).await {
            Err(Error::Cdp(text)) if text.contains(LOADING_DOCUMENT_DENIAL) => {
                tokio::time::sleep(LOADING_DOCUMENT_WAIT).await;
                self.evaluate_in_allowing(app, &expression, extra).await
            }
            outcome => outcome,
        }?;
        let Some(outcome) = outcome else {
            return Err(self.no_app_tab().await);
        };
        if outcome.get("noToken").and_then(Value::as_bool) == Some(true) {
            let outcome: Outcome = serde_json::from_value(outcome)
                .map_err(|error| Error::Cdp(format!("unexpected page answer: {error}")))?;
            let reason = outcome.refresh_error.unwrap_or_default();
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
        Ok(outcome)
    }

    /// Runs `body` inside the app tab directly on `args`, with no acquire-token gate first.
    /// For the personal path, where chatsvc/CSA calls carry only page cookies (ADR 0031): no
    /// Graph scope, no consumer bearer, nothing held in Rust.
    pub async fn run_page_script(&self, app: App, body: &str, args: &Value) -> Result<Value> {
        self.run_page_script_allowing(app, body, args, Duration::ZERO)
            .await
    }

    /// Like `run_page_script`, waiting `extra` beyond the evaluate timeout, e.g. for a large upload.
    pub async fn run_page_script_allowing(
        &self,
        app: App,
        body: &str,
        args: &Value,
        extra: Duration,
    ) -> Result<Value> {
        self.ensure_live()?;
        let script = format!("(async () => {{\nconst args = {args};\n{body}\n}})");
        let expression = format!("({script})()");
        // Same cold-start race as `run_with_token`: the app tab can still hold a document
        // without storage access for about a second after launch.
        let outcome = match self.evaluate_in_allowing(app, &expression, extra).await {
            Err(Error::Cdp(text)) if text.contains(LOADING_DOCUMENT_DENIAL) => {
                tokio::time::sleep(LOADING_DOCUMENT_WAIT).await;
                self.evaluate_in_allowing(app, &expression, extra).await
            }
            outcome => outcome,
        }?;
        outcome.ok_or(Error::NoAppTab)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::session::SessionConfig;
    use crate::test_tab::ScriptedTab;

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
            session.run_with_token(App::Teams, &scope, "", &json!({}), false),
        )
        .await;
        assert!(matches!(plain, Ok(Err(Error::Cdp(_)))), "{plain:?}");
        let allowing = tokio::time::timeout(
            wait,
            session.run_with_token_allowing(App::Teams, &scope, "", &json!({}), false, wait),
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
            .run_page_script(App::Personal, "", &json!({}))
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
            tokio::spawn(async move { session.run_page_script(App::Teams, "", &json!({})).await })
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
            tokio::spawn(async move { session.run_page_script(App::Teams, "", &json!({})).await })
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
            tokio::spawn(async move { session.run_page_script(App::Teams, "", &json!({})).await })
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
}
