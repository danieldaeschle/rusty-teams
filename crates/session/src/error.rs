use serde_json::Value;

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) const NATIVE_TIMEOUT_PREFIX: &str = "request timed out: ";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no browser on {endpoint}: {reason}")]
    NoBrowser { endpoint: String, reason: String },
    /// The managed browser runs but refuses the app: only its restart helps.
    #[error("the connection to the session browser failed")]
    BrowserStuck,
    #[error("no open Teams or Outlook tab in the browser")]
    NoAppTab,
    #[error("Microsoft 365 login required: {0}")]
    LoginRequired(String),
    #[error("no fresh token for {scope}{detail}")]
    NoFreshToken { scope: String, detail: String },
    #[error("HTTP {status}: {message} ({url})")]
    Api {
        status: u16,
        url: String,
        message: String,
        body: Box<Value>,
    },
    #[error("browser protocol error: {0}")]
    Cdp(String),
    #[error("tab connection lost during a write ({0}); check whether it was sent before retrying")]
    WriteInterrupted(String),
}

impl Error {
    pub fn api(status: u16, url: &str, body: Value) -> Self {
        let message = match body.pointer("/error/message").and_then(Value::as_str) {
            Some(text) => text.to_owned(),
            None => body.to_string().chars().take(300).collect(),
        };
        Error::Api {
            status,
            url: url.to_owned(),
            message,
            body: Box::new(body),
        }
    }

    /// A native per-request timeout after the connection phase, or the native
    /// redirect-chain deadline. Does not classify connection or other status-0 errors.
    pub fn is_native_request_timeout(&self) -> bool {
        let Self::Api {
            status: 0, body, ..
        } = self
        else {
            return false;
        };
        body.as_str().is_some_and(|message| {
            message
                .strip_prefix(NATIVE_TIMEOUT_PREFIX)
                .is_some_and(|reason| !reason.is_empty())
                || message
                    .strip_prefix("no answer within ")
                    .and_then(|seconds| seconds.strip_suffix(" s"))
                    .and_then(|seconds| {
                        seconds
                            .parse::<u64>()
                            .ok()
                            .filter(|value| value.to_string() == seconds)
                    })
                    .is_some()
        })
    }

    /// The browser waits on the Microsoft sign-in page for the user.
    pub fn sign_in_pending(&self) -> bool {
        matches!(self, Error::LoginRequired(detail) if detail == SIGN_IN_PENDING)
    }

    /// Microsoft refused the refresh token, e.g. a tenant that wants MFA: only a sign-in page can help.
    pub fn refresh_refused(&self) -> bool {
        matches!(self, Error::NoFreshToken { detail, .. } if is_refusal(detail))
    }

    /// AADSTS50020: the org removed this guest account. Teams may still list the org, but no
    /// sign-in can open it again.
    pub fn account_removed(&self) -> bool {
        matches!(self, Error::NoFreshToken { detail, .. } if detail.contains("AADSTS50020"))
    }

    /// The browser is signed in as somebody else than [`crate::Transport::expected_user`].
    pub fn other_account(&self) -> bool {
        matches!(self, Error::NoFreshToken { detail, .. } if is_other_account(detail))
    }

    /// Every refresh token in Teams web has expired (`fetch.js`). Unlike a refusal by Microsoft,
    /// Teams web keeps renewing in a hidden frame on its own, and that can still work: the sign-in
    /// cookie of login.microsoftonline.com outlives the refresh tokens.
    pub fn teams_session_expired(&self) -> bool {
        matches!(
            self,
            Error::NoFreshToken { detail, .. }
                if detail.contains(TEAMS_ASKS_TO_SIGN_IN)
                    || detail.contains(ALL_REFRESH_TOKENS_EXPIRED)
                    || detail.contains(TEAMS_RENEWS_ITSELF)
        )
    }

    /// The proxy in front of Teams web turns away every token request of the page (`fetch.js`).
    /// Teams web gets its own org's tokens in other ways, so this hits a guest org, and retrying
    /// soon does not help: no network change makes the proxy let it through.
    pub fn proxy_blocks_tokens(&self) -> bool {
        matches!(self, Error::NoFreshToken { detail, .. } if detail.contains(PROXY_BLOCKS_TOKENS))
    }

    /// Teams web itself flags that it needs a sign-in.
    pub fn teams_asks_for_sign_in(&self) -> bool {
        matches!(self, Error::NoFreshToken { detail, .. } if detail.contains(TEAMS_ASKS_TO_SIGN_IN))
    }

    /// Cold tab after launch: the document cannot run page script yet, so a write body did not start.
    pub fn is_loading_document_denial(&self) -> bool {
        match self {
            Error::Cdp(text) | Error::WriteInterrupted(text) => {
                text.contains(LOADING_DOCUMENT_DENIAL)
            }
            _ => false,
        }
    }
}

/// The reason `fetch.js` gives when the proxy turned the token request away.
const PROXY_BLOCKS_TOKENS: &str = "proxy_blocked: the proxy turns away token requests of the page";

/// Chromium denies script access while the app tab still holds a loading document.
pub(crate) const LOADING_DOCUMENT_DENIAL: &str = "Access is denied for this document";

/// The reasons `fetch.js` gives when every refresh token in Teams web has expired.
const TEAMS_ASKS_TO_SIGN_IN: &str = "Teams web asks to sign in again";
/// Added when Teams web recorded `InteractionRequired`, and not a renewal that merely failed.
const MICROSOFT_WANTS_THE_USER: &str = "Microsoft wants the user";
const ALL_REFRESH_TOKENS_EXPIRED: &str = "all refresh tokens expired";
/// Teams web has no refresh token at all, it renews its access tokens itself after they ran out.
const TEAMS_RENEWS_ITSELF: &str = "Teams web renews its tokens itself";

/// Detail of `LoginRequired` while a tab shows the sign-in page.
pub(crate) const SIGN_IN_PENDING: &str = "sign in in the browser window";

/// [`Error::teams_asks_for_sign_in`] for an error that only kept its text.
pub fn text_asks_for_sign_in(text: &str) -> bool {
    text.contains("no fresh token for ") && text.contains(TEAMS_ASKS_TO_SIGN_IN)
}

/// Whether the text of an error says that the hidden renewal of Teams web cannot work any more.
pub fn text_wants_the_user(text: &str) -> bool {
    text_asks_for_sign_in(text) && text.contains(MICROSOFT_WANTS_THE_USER)
}

/// [`Error::sign_in_pending`] for an error that only kept its text.
pub fn text_sign_in_pending(text: &str) -> bool {
    text.contains(&Error::LoginRequired(SIGN_IN_PENDING.into()).to_string())
}

/// Whether the text of an error says that the request never got through the network.
pub fn text_network_failed(text: &str) -> bool {
    text.contains("HTTP 0:") || text.contains("Failed to fetch")
}

/// The reason `fetch.js` gives when another account is signed in.
const OTHER_ACCOUNT: &str = "other_account: the browser is signed in with another account";

pub(crate) fn is_other_account(reason: &str) -> bool {
    reason.contains(OTHER_ACCOUNT)
}

pub(crate) fn is_refusal(reason: &str) -> bool {
    reason.contains("invalid_grant") || reason.contains("interaction_required")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_the_proxy_reason_means_the_proxy_blocks_tokens() {
        let blocked = Error::NoFreshToken {
            scope: "https://ic3.teams.office.com/Teams.AccessAsUser.All".into(),
            detail: format!(" (token refresh failed in teams: {PROXY_BLOCKS_TOKENS})"),
        };
        assert!(blocked.proxy_blocks_tokens());
        assert!(!blocked.refresh_refused());
        let offline = Error::NoFreshToken {
            scope: "x".into(),
            detail: " (token refresh failed in teams: TypeError: Failed to fetch)".into(),
        };
        assert!(!offline.proxy_blocks_tokens());
        assert!(!Error::NoAppTab.proxy_blocks_tokens());
    }

    #[test]
    fn teams_renewing_its_own_tokens_waits_like_an_expired_session() {
        let renewing = Error::NoFreshToken {
            scope: "https://ic3.teams.office.com/Teams.AccessAsUser.All".into(),
            detail: format!(" (token refresh failed in teams: {TEAMS_RENEWS_ITSELF})"),
        };
        assert!(renewing.teams_session_expired());
        assert!(!renewing.refresh_refused());
        assert!(crate::session::FETCH_SCRIPT.contains(TEAMS_RENEWS_ITSELF));
        // without any reason it still is a sign-in, the page has nothing of the account
        let empty = Error::NoFreshToken {
            scope: "x".into(),
            detail: String::new(),
        };
        assert!(!empty.teams_session_expired());
    }

    #[test]
    fn the_proxy_reason_is_the_one_fetch_js_gives() {
        assert!(crate::session::FETCH_SCRIPT.contains(PROXY_BLOCKS_TOKENS));
    }

    #[test]
    fn the_other_account_reason_is_the_one_fetch_js_gives() {
        assert!(crate::session::FETCH_SCRIPT.contains(OTHER_ACCOUNT));
    }

    #[test]
    fn api_error_uses_graph_message() {
        let error = Error::api(
            403,
            "https://graph.microsoft.com/v1.0/me",
            json!({"error": {"message": "Forbidden"}}),
        );
        assert_eq!(
            error.to_string(),
            "HTTP 403: Forbidden (https://graph.microsoft.com/v1.0/me)"
        );
    }

    #[test]
    fn a_refused_refresh_is_told_apart_from_a_missing_token() {
        let refused = |detail: &str| {
            Error::NoFreshToken {
                scope: "s".into(),
                detail: detail.into(),
            }
            .refresh_refused()
        };
        assert!(refused(
            " (token refresh failed in teams: invalid_grant: AADSTS50076: MFA)"
        ));
        assert!(refused(
            " (token refresh failed in teams: interaction_required)"
        ));
        assert!(!refused(" [teams: https://teams.cloud.microsoft/]"));
        let removed = Error::NoFreshToken {
            scope: "s".into(),
            detail: " (token refresh failed in teams: invalid_grant: AADSTS50020: User account \
                     does not exist in tenant)"
                .into(),
        };
        assert!(removed.account_removed());
        assert!(removed.refresh_refused());
        assert!(
            !Error::NoFreshToken {
                scope: "s".into(),
                detail: " (token refresh failed in teams: invalid_grant: AADSTS50076: MFA)".into(),
            }
            .account_removed()
        );
        assert!(!Error::LoginRequired("x".into()).refresh_refused());
        assert!(!Error::LoginRequired("x".into()).sign_in_pending());
        assert!(Error::LoginRequired(SIGN_IN_PENDING.into()).sign_in_pending());
        assert!(text_sign_in_pending(
            &Error::LoginRequired(SIGN_IN_PENDING.into()).to_string()
        ));
        assert!(!text_sign_in_pending(
            &Error::LoginRequired("other".into()).to_string()
        ));
        assert!(text_network_failed(
            &Error::api(0, "csa", json!("error sending request")).to_string()
        ));
        assert!(!text_network_failed(
            &Error::api(503, "csa", json!("busy")).to_string()
        ));
    }

    #[test]
    fn an_expired_teams_session_is_told_apart_from_a_refusal() {
        let error = |detail: &str| Error::NoFreshToken {
            scope: "s".into(),
            detail: detail.into(),
        };
        let expired = error(
            " (token refresh failed in teams: interaction_required: Teams web asks to sign in again)",
        );
        assert!(expired.teams_session_expired());
        assert!(expired.refresh_refused());
        assert!(!text_wants_the_user(&expired.to_string()));
        let wants_the_user = error(
            " (token refresh failed in teams: interaction_required: Teams web asks to sign in again, Microsoft wants the user)",
        );
        assert!(wants_the_user.teams_session_expired());
        assert!(wants_the_user.teams_asks_for_sign_in());
        assert!(text_wants_the_user(&wants_the_user.to_string()));
        let expired_tokens = error(
            " (token refresh failed in teams: interaction_required: all refresh tokens expired)",
        );
        assert!(expired_tokens.teams_session_expired());
        assert!(expired_tokens.refresh_refused());
        assert!(
            !error(" (token refresh failed in teams: invalid_grant: AADSTS50076: MFA)")
                .teams_session_expired()
        );
        assert!(
            !Error::LoginRequired("Teams web asks to sign in again".into()).teams_session_expired()
        );
    }

    #[test]
    fn api_error_truncates_plain_bodies() {
        let Error::Api { message, .. } = Error::api(0, "u", json!("x".repeat(1000))) else {
            unreachable!()
        };
        assert_eq!(message.chars().count(), 300);
    }

    #[test]
    fn a_loading_document_denial_is_recognized_on_cdp_and_interrupted_writes() {
        let denial = Error::Cdp(format!("page script failed: {LOADING_DOCUMENT_DENIAL}"));
        assert!(denial.is_loading_document_denial());
        let interrupted = Error::WriteInterrupted(denial.to_string());
        assert!(interrupted.is_loading_document_denial());
        assert!(!Error::Cdp("Runtime.evaluate timed out".into()).is_loading_document_denial());
        assert!(!Error::WriteInterrupted("websocket closed".into()).is_loading_document_denial());
    }
}
