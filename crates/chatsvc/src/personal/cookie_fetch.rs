//! Page-fetch transport for personal chatsvc/CSA on `teams.live.com`.
//!
//! Runs inside the Personal tab via [`session::Session::run_page_script`] (no Graph acquire
//! gate). The page script calls consumer authz with an in-page MSAL bearer, then attaches
//! `X-Skypetoken` for chatsvc/CSA. SkypeToken and bearers stay in the page; Rust only sees
//! status and JSON bodies (ADR 0031).

use session::trusted_url::{HostRule, trusted_https_url};
use session::{ApiResponse, App, Request, Session};

use crate::error::{Error, Result};
use crate::messages::MessageTransport;
use crate::pins::transport::{skype_fetch_answer, skype_fetch_args};

const PERSONAL_FETCH_HOSTS: &[HostRule] = &[
    HostRule::Exact("teams.live.com"),
    HostRule::Exact("presence.teams.live.com"),
    HostRule::Exact("noam.presence.teams.live.com"),
    HostRule::Exact("emea.presence.teams.live.com"),
    HostRule::Exact("apac.presence.teams.live.com"),
    HostRule::Exact("api.flightproxy.skype.com"),
    HostRule::Exact("edge.skype.com"),
    HostRule::Exact("go.trouter.skype.com"),
];

pub(super) const PERSONAL_COOKIE_FETCH: &str =
    include_str!("../../assets/personal_cookie_fetch.js");

pub(crate) fn is_allowed_personal_fetch_url(url: &str) -> bool {
    session::trusted_url::may_carry_credentials(url)
        && trusted_https_url(url, PERSONAL_FETCH_HOSTS).is_some()
}

pub struct PersonalCookieTransport {
    session: Session,
}

impl PersonalCookieTransport {
    pub fn new(session: &Session) -> Self {
        PersonalCookieTransport {
            session: session.clone(),
        }
    }
}

impl MessageTransport for PersonalCookieTransport {
    async fn send(&self, request: Request) -> Result<ApiResponse> {
        if !is_allowed_personal_fetch_url(&request.url) {
            return Err(Error::UnexpectedAnswer(format!(
                "refusing personal page-fetch to {}",
                request.url
            )));
        }
        let answer = self
            .session
            .run_page_script(
                App::Personal,
                PERSONAL_COOKIE_FETCH,
                &skype_fetch_args(&request),
                request.method != session::Method::Get,
            )
            .await?;
        Ok(skype_fetch_answer(answer))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn skype_fetch_args_shape_is_reused() {
        let request = Request::get("https://teams.live.com/api/csa/api/v3/teams/users/me/updates");
        let args = skype_fetch_args(&request);
        assert_eq!(args["method"], json!("GET"));
        assert!(args["url"].as_str().unwrap().contains("/api/csa/"));
    }

    #[test]
    fn personal_fetch_script_rethrows_security_error_and_retries_401() {
        assert!(PERSONAL_COOKIE_FETCH.contains(r#"error.name === "SecurityError""#));
        assert!(PERSONAL_COOKIE_FETCH.contains("response.status === 401"));
    }

    #[test]
    fn personal_fetch_allows_teams_live_and_presence_only() {
        assert!(is_allowed_personal_fetch_url(
            "https://teams.live.com/api/csa/api/v3/teams/users/me/updates"
        ));
        assert!(is_allowed_personal_fetch_url(
            crate::personal::PERSONAL_PRESENCE_URL
        ));
        assert!(!is_allowed_personal_fetch_url(
            "https://evil.example/v1/presence/getpresence/"
        ));
        assert!(!is_allowed_personal_fetch_url(
            "http://presence.teams.live.com/v1/presence/getpresence/"
        ));
    }
}
