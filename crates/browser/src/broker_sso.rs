//! Single sign-on through the identity broker for a Chromium sign-in browser. Requests for Entra
//! sign-in documents are paused over CDP; when the request names the account signing in and the
//! broker holds that account, its PRT SSO cookie rides along as a header, so conditional access
//! sees the registered device. Any other request continues untouched, as does every request when
//! no broker is on the bus.

use std::collections::VecDeque;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use session::trusted_url::{HostRule, trusted_https_url};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::broker::{self, Broker, SsoCookie};
use crate::browser::Browser;

const LOGIN_HOST: HostRule = HostRule::Exact("login.microsoftonline.com");
const LOGIN_DOCUMENTS: &str = "https://login.microsoftonline.com/*";
const BROWSER_POLL: Duration = Duration::from_millis(250);
const BROKER_RECHECK: Duration = Duration::from_secs(60);
/// A paused sign-in waits at most this long for the broker, then goes on without the cookie.
const DECISION_BUDGET: Duration = Duration::from_secs(8);
const REMEMBERED_REDIRECTS: usize = 64;

/// Runs for the app's lifetime. Returns at once for a Firefox browser or without a session bus.
pub async fn broker_sso(browser: Browser) {
    if browser.bidi().is_some() {
        return;
    }
    let broker = match Broker::on_session_bus().await {
        Ok(broker) => broker,
        Err(error) => {
            log::debug!("no session bus for the identity broker: {error}");
            return;
        }
    };
    let mut announced = false;
    loop {
        let Some(websocket_url) = browser.devtools_url().await else {
            tokio::time::sleep(BROWSER_POLL).await;
            continue;
        };
        if broker.accounts().await.is_err() {
            tokio::time::sleep(BROKER_RECHECK).await;
            continue;
        }
        if !std::mem::replace(&mut announced, true) {
            log::info!("identity broker found: sign-ins of an account it holds get its SSO cookie");
        }
        if let Err(error) = intercept(&websocket_url, &broker).await {
            log::warn!("broker single sign-on stopped: {error}");
        }
        tokio::time::sleep(BROWSER_POLL).await;
    }
}

/// Pauses sign-in documents of every tab until the socket closes. A closed socket releases any
/// request still paused, so the sign-in never hangs on this connection.
async fn intercept(websocket_url: &str, broker: &Broker) -> Result<(), String> {
    let (socket, _) = tokio_tungstenite::connect_async(websocket_url)
        .await
        .map_err(|error| error.to_string())?;
    let (mut sink, mut stream) = socket.split();
    let enable = json!({ "id": 1, "method": "Fetch.enable", "params": { "patterns": [
        { "urlPattern": LOGIN_DOCUMENTS, "resourceType": "Document", "requestStage": "Request" }
    ]}});
    sink.send(Message::text(enable.to_string()))
        .await
        .map_err(|error| error.to_string())?;
    let (decisions, mut decided) = mpsc::unbounded_channel::<Value>();
    let mut redirects = RedirectMemory::default();
    let mut next_id: u64 = 2;
    loop {
        tokio::select! {
            Some(params) = decided.recv() => {
                let frame = json!({ "id": next_id, "method": "Fetch.continueRequest", "params": params });
                next_id += 1;
                sink.send(Message::text(frame.to_string()))
                    .await
                    .map_err(|error| error.to_string())?;
            }
            message = stream.next() => {
                let Some(Ok(message)) = message else { return Ok(()) };
                let Message::Text(text) = message else { continue };
                let Ok(frame) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                if frame["id"] == 1
                    && let Some(error) = frame.get("error")
                {
                    return Err(format!("Fetch.enable: {}", error["message"]));
                }
                if frame["method"] != "Fetch.requestPaused" {
                    continue;
                }
                let paused = frame["params"].clone();
                let username = redirects.username_for(&paused);
                tokio::spawn(decide(broker.clone(), paused, username, decisions.clone()));
            }
        }
    }
}

async fn decide(
    broker: Broker,
    paused: Value,
    username: Option<String>,
    decisions: mpsc::UnboundedSender<Value>,
) {
    let request_id = paused["requestId"].as_str().unwrap_or_default();
    let request = &paused["request"];
    let cookie = match username {
        Some(username) => {
            let url = request["url"].as_str().unwrap_or_default();
            tokio::time::timeout(DECISION_BUDGET, cookie_for(&broker, &username, url))
                .await
                .ok()
                .flatten()
        }
        None => None,
    };
    let _ = decisions.send(continue_params(
        request_id,
        &request["headers"],
        cookie.as_ref(),
    ));
}

async fn cookie_for(broker: &Broker, username: &str, url: &str) -> Option<SsoCookie> {
    let accounts = match broker.accounts().await {
        Ok(accounts) => accounts,
        Err(error) => {
            log::warn!("identity broker accounts unavailable: {error}");
            return None;
        }
    };
    let Some(account) = broker::account_for(&accounts, username) else {
        log::info!("the identity broker does not hold the account signing in: no SSO cookie");
        return None;
    };
    match broker.sso_cookie(account, url).await {
        Ok(cookie) => {
            log::debug!("identity broker SSO cookie attached to a sign-in request");
            Some(cookie)
        }
        Err(error) => {
            log::warn!("identity broker gave no SSO cookie: {error}");
            None
        }
    }
}

/// The account a paused request signs in, carried across redirect hops: CDP pauses each hop
/// again and a header override does not follow the redirect.
#[derive(Default)]
struct RedirectMemory {
    usernames: VecDeque<(String, String)>,
}

impl RedirectMemory {
    fn username_for(&mut self, paused: &Value) -> Option<String> {
        let request = &paused["request"];
        let inherited = paused["redirectedRequestId"]
            .as_str()
            .and_then(|id| self.take(id));
        let username = sign_in_username(
            request["url"].as_str().unwrap_or_default(),
            request["postData"].as_str(),
        )
        .or(inherited)?;
        if let Some(request_id) = paused["requestId"].as_str() {
            if self.usernames.len() == REMEMBERED_REDIRECTS {
                self.usernames.pop_front();
            }
            self.usernames
                .push_back((request_id.to_owned(), username.clone()));
        }
        Some(username)
    }

    fn take(&mut self, request_id: &str) -> Option<String> {
        let index = self.usernames.iter().position(|(id, _)| id == request_id)?;
        self.usernames.remove(index).map(|(_, username)| username)
    }
}

/// The user name an Entra sign-in request names: the authorize request's `login_hint`, or the
/// `login` / `loginfmt` field the sign-in page posts once the user typed it.
fn sign_in_username(url: &str, post_data: Option<&str>) -> Option<String> {
    let url = trusted_https_url(url, &[LOGIN_HOST])?;
    let from_query = url
        .query_pairs()
        .find(|(key, _)| key == "login_hint")
        .map(|(_, value)| value.into_owned());
    let from_form = || {
        let fields: Vec<(String, String)> =
            url::form_urlencoded::parse(post_data.unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
        ["login", "loginfmt"].into_iter().find_map(|wanted| {
            fields
                .iter()
                .find(|(key, value)| key == wanted && !value.trim().is_empty())
                .map(|(_, value)| value.clone())
        })
    };
    from_query
        .filter(|hint| !hint.trim().is_empty())
        .or_else(from_form)
        .map(|username| username.trim().to_owned())
}

/// `Fetch.continueRequest` parameters. Headers set there replace all of the request's headers,
/// so the cookie is added to the original ones.
fn continue_params(request_id: &str, headers: &Value, cookie: Option<&SsoCookie>) -> Value {
    let Some(cookie) = cookie else {
        return json!({ "requestId": request_id });
    };
    let mut entries: Vec<Value> = headers
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, _)| !name.eq_ignore_ascii_case(&cookie.name))
        .map(|(name, value)| json!({ "name": name, "value": value }))
        .collect();
    entries.push(json!({ "name": cookie.name, "value": cookie.content }));
    json!({ "requestId": request_id, "headers": entries })
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUTHORIZE: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";

    fn cookie() -> SsoCookie {
        SsoCookie {
            name: "x-ms-RefreshTokenCredential".into(),
            content: "jwt".into(),
        }
    }

    #[test]
    fn reads_the_login_hint_of_an_authorize_request() {
        let url = format!("{AUTHORIZE}?client_id=c&login_hint=Ada%40contoso.example&prompt=none");
        assert_eq!(
            sign_in_username(&url, None).as_deref(),
            Some("Ada@contoso.example")
        );
        assert_eq!(
            sign_in_username(&format!("{AUTHORIZE}?client_id=c"), None),
            None
        );
        assert_eq!(
            sign_in_username(&format!("{AUTHORIZE}?login_hint=%20"), None),
            None
        );
    }

    #[test]
    fn reads_the_user_name_the_sign_in_page_posts() {
        let url = "https://login.microsoftonline.com/common/login";
        let form = "i13=0&login=ada%40contoso.example&loginfmt=ada%40contoso.example&passwd=x";
        assert_eq!(
            sign_in_username(url, Some(form)).as_deref(),
            Some("ada@contoso.example")
        );
        assert_eq!(
            sign_in_username(url, Some("login=&loginfmt=bob%40fabrikam.example")).as_deref(),
            Some("bob@fabrikam.example")
        );
        assert_eq!(sign_in_username(url, Some("passwd=x")), None);
    }

    #[test]
    fn only_the_entra_sign_in_host_counts() {
        for url in [
            "https://login.microsoftonline.com.evil.example/?login_hint=ada%40contoso.example",
            "http://login.microsoftonline.com/?login_hint=ada%40contoso.example",
            "https://login.microsoftonline.com:8443/?login_hint=ada%40contoso.example",
            "https://login.live.com/?login_hint=ada%40contoso.example",
            "not a url",
        ] {
            assert_eq!(sign_in_username(url, None), None, "{url}");
        }
    }

    #[test]
    fn redirect_hops_keep_the_account_of_their_origin() {
        let mut memory = RedirectMemory::default();
        let posted = json!({ "requestId": "job-1.0", "request": {
            "url": "https://login.microsoftonline.com/common/login",
            "postData": "login=ada%40contoso.example",
        }});
        assert_eq!(
            memory.username_for(&posted).as_deref(),
            Some("ada@contoso.example")
        );
        let hop = json!({ "requestId": "job-1.1", "redirectedRequestId": "job-1.0", "request": {
            "url": "https://login.microsoftonline.com/kmsi",
        }});
        assert_eq!(
            memory.username_for(&hop).as_deref(),
            Some("ada@contoso.example")
        );
        let unrelated = json!({ "requestId": "job-2.0", "request": { "url": AUTHORIZE }});
        assert_eq!(memory.username_for(&unrelated), None);
        let stale = json!({ "requestId": "job-1.2", "redirectedRequestId": "job-1.0", "request": {
            "url": AUTHORIZE,
        }});
        assert_eq!(memory.username_for(&stale), None);
    }

    #[test]
    fn a_hop_naming_another_account_wins_over_its_origin() {
        let mut memory = RedirectMemory::default();
        let first = json!({ "requestId": "a", "request": {
            "url": format!("{AUTHORIZE}?login_hint=ada%40contoso.example"),
        }});
        memory.username_for(&first);
        let hop = json!({ "requestId": "b", "redirectedRequestId": "a", "request": {
            "url": format!("{AUTHORIZE}?login_hint=bob%40fabrikam.example"),
        }});
        assert_eq!(
            memory.username_for(&hop).as_deref(),
            Some("bob@fabrikam.example")
        );
    }

    #[test]
    fn redirect_memory_stays_bounded() {
        let mut memory = RedirectMemory::default();
        for index in 0..REMEMBERED_REDIRECTS + 10 {
            let paused = json!({ "requestId": index.to_string(), "request": {
                "url": format!("{AUTHORIZE}?login_hint=ada%40contoso.example"),
            }});
            memory.username_for(&paused);
        }
        assert_eq!(memory.usernames.len(), REMEMBERED_REDIRECTS);
    }

    #[test]
    fn continues_untouched_without_a_cookie() {
        let headers = json!({ "Accept": "text/html" });
        assert_eq!(
            continue_params("r1", &headers, None),
            json!({ "requestId": "r1" })
        );
    }

    #[test]
    fn adds_the_cookie_to_the_original_headers() {
        let headers = json!({
            "Accept": "text/html",
            "Cookie": "esctx=1",
            "X-Ms-Refreshtokencredential": "stale",
        });
        let params = continue_params("r1", &headers, Some(&cookie()));
        assert_eq!(params["requestId"], "r1");
        let entries = params["headers"].as_array().unwrap();
        assert!(entries.contains(&json!({ "name": "Accept", "value": "text/html" })));
        assert!(entries.contains(&json!({ "name": "Cookie", "value": "esctx=1" })));
        assert!(
            entries.contains(&json!({ "name": "x-ms-RefreshTokenCredential", "value": "jwt" }))
        );
        assert_eq!(entries.len(), 3);
    }
}
