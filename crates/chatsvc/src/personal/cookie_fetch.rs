//! Page-fetch transport for personal chatsvc/CSA on `teams.live.com`.
//!
//! Runs inside the Personal tab via [`session::Session::run_page_script`] (no Graph acquire
//! gate). The page script calls consumer authz with an in-page MSAL bearer, then attaches
//! `X-Skypetoken` for chatsvc/CSA. SkypeToken and bearers stay in the page; Rust only sees
//! status and JSON bodies (ADR 0031).

use std::sync::LazyLock;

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

pub(crate) static PERSONAL_COOKIE_FETCH: LazyLock<String> = LazyLock::new(|| {
    include_str!("../../assets/personal_cookie_fetch.js")
        .replace("__TOKEN_CACHE__", &session::TOKEN_CACHE_SCRIPT)
});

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
                &PERSONAL_COOKIE_FETCH,
                &skype_fetch_args(&request),
                request.method != session::Method::Get,
            )
            .await?;
        Ok(skype_fetch_answer(answer))
    }
}

impl MessageTransport for &PersonalCookieTransport {
    async fn send(&self, request: Request) -> Result<ApiResponse> {
        PersonalCookieTransport::send(*self, request).await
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

    /// The page's token cache is sealed (#1897). The script finds the token and trades it.
    #[test]
    fn a_sealed_token_cache_is_opened_for_a_request() {
        let script = format!(
            r#"{page}
            const token = (secret, host) => [secret, {{credentialType: 'AccessToken', tokenType: 'Bearer', secret,
              homeAccountId: 'home-a', expiresOn: String(Date.now() / 1000 + 3600), target: `https://${{host}}/.default`}}];
            const asked = [];
            global.fetch = async (url, init) => {{
              asked.push([url, init.headers.Authorization ?? null, init.headers['X-Skypetoken'] ?? null]);
              return new Response(JSON.stringify(url.includes('/authz/') ? {{skypeToken: {{skypetoken: 'skype', expiresIn: 3600}}}} : {{}}));
            }};
            const args = {{url: 'https://teams.live.com/api/mt/beta/me', method: 'GET'}};
            sealedPage([token('auth', 'auth.fl.teams.microsoft.com'), token('middle', 'mtsvc.fl.teams.microsoft.com')])
              .then(async () => {{ {fetch} }})
              .then((answer) => process.stdout.write(JSON.stringify([answer.status, asked])));"#,
            page = include_str!("../../../session/tests/sealed_page.js"),
            fetch = *PERSONAL_COOKIE_FETCH,
        );
        let output = std::process::Command::new("node")
            .args(["-e", &script])
            .output()
            .expect("node runs the Teams Free page script");
        let seen: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_default();
        assert_eq!(
            seen,
            json!([
                200,
                [
                    [
                        "https://teams.live.com/api/auth/v2.0/authz/consumer",
                        "Bearer auth",
                        null
                    ],
                    [
                        "https://teams.live.com/api/mt/beta/me",
                        "Bearer middle",
                        "skype"
                    ]
                ]
            ]),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// Teams web leaves the `mtsvc` token of a hidden page expired. Names and the status need it.
    #[test]
    fn an_expired_token_is_renewed_once_for_all_requests() {
        let answers = |renewal: &str| {
            let script = format!(
                r#"{page}
                const now = Date.now() / 1000;
                const token = (secret, host, seconds) => [secret, {{credentialType: 'AccessToken', tokenType: 'Bearer', secret,
                  homeAccountId: 'user.tenant', expiresOn: String(now + seconds), target: `https://${{host}}/.default`}}];
                const refresh = (secret, home) => [secret, {{credentialType: 'RefreshToken', secret, clientId: 'client',
                  homeAccountId: home, expiresOn: String(now + 3600)}}];
                const asked = [];
                global.fetch = async (url, init) => {{
                  if (url.includes('/authz/')) return new Response(JSON.stringify({{skypeToken: {{skypetoken: 'skype', expiresIn: 3600}}}}));
                  if (url.includes('/oauth2/')) {{
                    asked.push([url, init.headers['Content-Type'], init.body.get('refresh_token'), init.body.get('scope').split(' ')[0]]);
                    return {renewal};
                  }}
                  asked.push([url, init.headers.Authorization]);
                  return new Response('{{}}');
                }};
                const run = async (url) => {{ const args = {{url, method: 'GET'}}; {fetch} }};
                sealedPage([token('auth', 'auth.fl.teams.microsoft.com', 3600), token('old', 'mtsvc.fl.teams.microsoft.com', -60),
                    refresh('other', 'other.tenant'), refresh('mine', 'user.tenant'),
                    ['x.active-account-filters', {{homeAccountId: 'user.tenant'}}]])
                  .then(async () => {{
                    const first = await Promise.all(['a', 'b'].map((name) => run('https://teams.live.com/api/mt/' + name)));
                    const later = await run('https://teams.live.com/ups/global/c');
                    return [...first, later].map((answer) => answer.status);
                  }})
                  .then((statuses) => process.stdout.write(JSON.stringify([statuses, asked.sort()])));"#,
                page = include_str!("../../../session/tests/sealed_page.js"),
                fetch = *PERSONAL_COOKIE_FETCH,
            );
            let output = std::process::Command::new("node")
                .args(["-e", &script])
                .output()
                .expect("node runs the Teams Free page script");
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap_or_else(|_| {
                panic!("{}", String::from_utf8_lossy(&output.stderr));
            })
        };
        let renewal = json!([
            "https://login.microsoftonline.com/tenant/oauth2/v2.0/token",
            "application/x-www-form-urlencoded;charset=UTF-8",
            "mine",
            "https://mtsvc.fl.teams.microsoft.com/teams.mt.readwrite"
        ]);
        assert_eq!(
            answers("new Response(JSON.stringify({access_token: 'new', expires_in: 3600}))"),
            json!([
                [200, 200, 200],
                [
                    renewal,
                    ["https://teams.live.com/api/mt/a", "Bearer new"],
                    ["https://teams.live.com/api/mt/b", "Bearer new"],
                    ["https://teams.live.com/ups/global/c", "Bearer new"]
                ]
            ])
        );
        assert_eq!(
            answers("new Response('{}', {status: 400})"),
            json!([[0, 0, 0], [renewal]])
        );
    }

    /// An account can be at home in another region than `global` (#984). Its sign-in names the
    /// place, and the service can name another one with a 404. A foreign one gets no bearer.
    #[test]
    fn presence_goes_to_the_region_of_the_account() {
        let sent = |named: &str, moved: &str| {
            let script = format!(
                r#"{page}
                const token = (secret, host) => [secret, {{credentialType: 'AccessToken', tokenType: 'Bearer', secret,
                  homeAccountId: 'home-a', expiresOn: String(Date.now() / 1000 + 3600), target: `https://${{host}}/.default`}}];
                const asked = [];
                global.fetch = async (url) => {{
                  if (url.includes('/authz/')) return new Response(JSON.stringify({{
                    skypeToken: {{skypetoken: 'skype', expiresIn: 3600}}, regionGtms: {{presenceUPS: {named:?}}}}}));
                  asked.push(url);
                  return url.includes('/ups/emea/')
                    ? new Response('{{}}')
                    : new Response(null, {{status: 404, headers: {moved:?} ? {{Location: {moved:?}}} : {{}}}});
                }};
                const args = {{url: 'https://teams.live.com/ups/global/v1/me/forceavailability/', method: 'PUT'}};
                const run = async () => {{ {fetch} }};
                sealedPage([token('auth', 'auth.fl.teams.microsoft.com'), token('middle', 'mtsvc.fl.teams.microsoft.com')])
                  .then(async () => [(await run()).status, (await run()).status])
                  .then((statuses) => process.stdout.write(JSON.stringify([...statuses, ...asked])));"#,
                page = include_str!("../../../session/tests/sealed_page.js"),
                fetch = *PERSONAL_COOKIE_FETCH,
            );
            let output = std::process::Command::new("node")
                .args(["-e", &script])
                .output()
                .expect("node runs the Teams Free page script");
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap_or_else(|_| {
                panic!("{}", String::from_utf8_lossy(&output.stderr));
            })
        };
        let at =
            |region: &str| format!("https://teams.live.com/ups/{region}/v1/me/forceavailability/");
        assert_eq!(
            sent("https://teams.live.com/ups/emea", ""),
            json!([200, 200, at("emea"), at("emea")])
        );
        assert_eq!(
            sent(
                "https://teams.live.com/ups/global",
                "https://teams.live.com/ups/emea/v1/me/forceavailability/"
            ),
            json!([200, 200, at("global"), at("emea"), at("emea")])
        );
        assert_eq!(
            sent(
                "https://evil.example/ups/emea",
                "https://evil.example/ups/emea"
            ),
            json!([404, 404, at("global"), at("global")])
        );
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
