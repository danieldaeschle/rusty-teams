use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use session::{App, Error, Method, Request, Scope, Session, SessionConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;

type Script = Arc<Mutex<VecDeque<Value>>>;

struct MockBrowser {
    endpoint: String,
    expressions: Arc<Mutex<Vec<String>>>,
    script: Script,
}

async fn start_browser(outcomes: Vec<Value>, tab_urls: Vec<&'static str>) -> MockBrowser {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let script: Script = Arc::new(Mutex::new(outcomes.into()));
    let expressions = Arc::new(Mutex::new(Vec::new()));
    let seen = expressions.clone();
    let kept_script = script.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(serve(
                stream,
                port,
                tab_urls.clone(),
                script.clone(),
                seen.clone(),
            ));
        }
    });
    MockBrowser {
        endpoint: format!("http://127.0.0.1:{port}"),
        expressions,
        script: kept_script,
    }
}

async fn serve(
    mut stream: TcpStream,
    port: u16,
    tab_urls: Vec<&'static str>,
    script: Script,
    seen: Arc<Mutex<Vec<String>>>,
) {
    let mut peek = [0u8; 16];
    let count = stream.peek(&mut peek).await.unwrap();
    if !peek[..count].starts_with(b"GET /json") {
        let mut websocket = tokio_tungstenite::accept_async(stream).await.unwrap();
        while let Some(Ok(Message::Text(text))) = websocket.next().await {
            let call: Value = serde_json::from_str(text.as_str()).unwrap();
            let result = match call["method"].as_str().unwrap() {
                "Runtime.evaluate" => {
                    seen.lock()
                        .unwrap()
                        .push(call["params"]["expression"].as_str().unwrap().to_owned());
                    let outcome = script
                        .lock()
                        .unwrap()
                        .pop_front()
                        .expect("script exhausted");
                    json!({"result": {"type": "object", "value": outcome}})
                }
                _ => json!({}),
            };
            let answer = json!({"id": call["id"], "result": result});
            websocket
                .send(Message::text(answer.to_string()))
                .await
                .unwrap();
        }
        return;
    }
    let mut discard = [0u8; 1024];
    let _ = stream.read(&mut discard).await.unwrap();
    let targets: Vec<Value> = tab_urls
        .iter()
        .enumerate()
        .map(|(index, url)| json!({"type": "page", "url": url, "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/page/{index}")}))
        .collect();
    let body = serde_json::to_string(&targets).unwrap();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.unwrap();
}

fn fast_config() -> SessionConfig {
    SessionConfig {
        token_wait: Duration::from_millis(100),
        token_poll: Duration::from_millis(20),
        default_retry_wait: Duration::from_millis(10),
        unauthorized_reload_wait: Duration::from_millis(10),
        ..SessionConfig::default()
    }
}

const TEAMS_TAB: [&str; 1] = ["https://teams.cloud.microsoft/v2/"];
const PERSONAL_TAB: [&str; 1] = ["https://teams.live.com/v2/"];

#[tokio::test]
async fn request_returns_body() {
    let browser = start_browser(
        vec![json!({"results": [{"status": 200, "body": {"id": "u1"}}]})],
        TEAMS_TAB.to_vec(),
    )
    .await;
    let session = Session::connect_with(&browser.endpoint, fast_config())
        .await
        .unwrap();
    let response = session
        .request(
            Method::Get,
            "https://graph.microsoft.com/v1.0/me",
            &Scope::graph("User.Read"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(response.body["id"], "u1");
    let expressions = browser.expressions.lock().unwrap();
    assert!(expressions[0].contains("\"scope\":\"User.Read\""));
    assert!(expressions[0].contains("\"forceRefresh\":false"));
}

#[tokio::test]
async fn throttled_request_is_retried_after_retry_after() {
    let browser = start_browser(
        vec![
            json!({"results": [{"status": 429, "retryAfter": "0", "body": "slow down"}]}),
            json!({"results": [{"status": 200, "body": {"ok": true}}]}),
        ],
        TEAMS_TAB.to_vec(),
    )
    .await;
    let session = Session::connect_with(&browser.endpoint, fast_config())
        .await
        .unwrap();
    let response = session
        .request(
            Method::Get,
            "https://graph.microsoft.com/v1.0/me/chats",
            &Scope::graph("ChannelMessage.Read.All"),
            None,
        )
        .await
        .unwrap();
    assert_eq!(response.body["ok"], true);
    assert_eq!(browser.expressions.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn batch_retries_only_throttled_requests() {
    let browser = start_browser(
        vec![
            json!({"results": [{"status": 200, "body": "a"}, {"status": 429, "retryAfter": "0", "body": null}]}),
            json!({"results": [{"status": 200, "body": "b"}]}),
        ],
        TEAMS_TAB.to_vec(),
    )
    .await;
    let session = Session::connect_with(&browser.endpoint, fast_config())
        .await
        .unwrap();
    let requests = [
        Request::get("https://graph.microsoft.com/v1.0/a"),
        Request::get("https://graph.microsoft.com/v1.0/b"),
    ];
    let responses = session
        .batch(&requests, &Scope::graph("ChannelMessage.Read.All"))
        .await
        .unwrap();
    assert_eq!(responses[0].body, "a");
    assert_eq!(responses[1].body, "b");
}

#[tokio::test]
async fn api_error_is_typed() {
    let browser = start_browser(
        vec![json!({"results": [{"status": 404, "body": {"error": {"message": "gone"}}}]})],
        TEAMS_TAB.to_vec(),
    )
    .await;
    let session = Session::connect_with(&browser.endpoint, fast_config())
        .await
        .unwrap();
    let error = session
        .request(
            Method::Get,
            "https://graph.microsoft.com/v1.0/chats/x",
            &Scope::graph("ChannelMessage.Read.All"),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Api { status: 404, .. }));
}

#[tokio::test]
async fn ungranted_scope_is_login_required() {
    let denied =
        json!({"noToken": true, "refreshError": "the app is not granted ChannelMessage.Read.All"});
    let browser = start_browser(vec![denied], TEAMS_TAB.to_vec()).await;
    let session = Session::connect_with(&browser.endpoint, fast_config())
        .await
        .unwrap();
    let error = session
        .request(
            Method::Get,
            "https://graph.microsoft.com/v1.0/me/chats",
            &Scope::graph("ChannelMessage.Read.All"),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::LoginRequired(_)));
}

#[tokio::test]
async fn missing_token_without_login_tab_is_no_fresh_token() {
    let missing = json!({"noToken": true, "refreshError": "invalid_grant"});
    let browser = start_browser(vec![missing; 40], TEAMS_TAB.to_vec()).await;
    let session = Session::connect_with(&browser.endpoint, fast_config())
        .await
        .unwrap();
    let error = session
        .request(
            Method::Get,
            "https://graph.microsoft.com/v1.0/me",
            &Scope::graph("User.Read"),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::NoFreshToken { .. }), "{error}");
}

#[tokio::test]
async fn a_refused_guest_tenant_fails_at_once_without_waiting_or_reloading() {
    let refused = json!({"noToken": true, "refreshError": "invalid_grant: AADSTS50076"});
    let browser = start_browser(vec![refused; 40], TEAMS_TAB.to_vec()).await;
    let config = SessionConfig {
        token_wait: Duration::from_secs(30),
        ..fast_config()
    };
    let home = Session::connect_with(&browser.endpoint, config)
        .await
        .unwrap();
    let guest = home.in_tenant("aaaa-01");
    let started = std::time::Instant::now();
    let error = guest
        .request(
            Method::Get,
            "https://graph.microsoft.com/v1.0/me",
            &Scope::graph("User.Read"),
            None,
        )
        .await
        .unwrap_err();
    assert!(error.refresh_refused(), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(browser.expressions.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn missing_token_with_login_tab_is_login_required() {
    let missing = json!({"noToken": true, "refreshError": "invalid_grant"});
    let tabs = vec![
        "https://teams.cloud.microsoft/v2/",
        "https://login.microsoftonline.com/common/oauth2/authorize",
    ];
    let browser = start_browser(vec![missing; 40], tabs).await;
    let session = Session::connect_with(&browser.endpoint, fast_config())
        .await
        .unwrap();
    let error = session
        .request(
            Method::Get,
            "https://graph.microsoft.com/v1.0/me",
            &Scope::graph("User.Read"),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::LoginRequired(_)), "{error}");
}

#[tokio::test]
async fn run_page_script_skips_the_token_acquire_gate() {
    let browser = start_browser(
        vec![json!({"status": 200, "body": {"ok": true}})],
        PERSONAL_TAB.to_vec(),
    )
    .await;
    let session = Session::connect_with(
        &browser.endpoint,
        SessionConfig {
            apps: &App::PERSONAL,
            ..fast_config()
        },
    )
    .await
    .unwrap();
    let outcome = session
        .run_page_script(App::Personal, "return args;", &json!({"ok": true}), false)
        .await
        .unwrap();
    assert_eq!(outcome["body"]["ok"], true);
    let expressions = browser.expressions.lock().unwrap();
    assert_eq!(expressions.len(), 1);
    assert!(!expressions[0].contains("acquire"));
    assert!(expressions[0].contains("\"ok\":true"));
}

#[tokio::test]
async fn no_browser_is_typed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let error = Session::connect(&format!("http://127.0.0.1:{port}"))
        .await
        .err()
        .unwrap();
    assert!(matches!(error, Error::NoBrowser { .. }));
}

#[tokio::test]
async fn a_scope_whose_token_wait_timed_out_is_not_waited_for_again_until_a_token_shows_up() {
    let missing = json!({"noToken": true, "refreshError": "invalid_grant"});
    let found = json!({"results": [{"status": 200, "body": {"id": "u1"}}]});
    let browser = start_browser(vec![missing.clone(); 100], TEAMS_TAB.to_vec()).await;
    let session = Session::connect_with(&browser.endpoint, fast_config())
        .await
        .unwrap();
    let scope = Scope::graph("User.Read");
    let ask = || {
        session.request(
            Method::Get,
            "https://graph.microsoft.com/v1.0/me",
            &scope,
            None,
        )
    };
    let tries = || browser.expressions.lock().unwrap().len();
    assert!(matches!(
        ask().await.unwrap_err(),
        Error::NoFreshToken { .. }
    ));
    let after_wait = tries();
    assert!(matches!(
        ask().await.unwrap_err(),
        Error::NoFreshToken { .. }
    ));
    assert_eq!(tries(), after_wait + 1, "cooling down: one try, no wait");
    *browser.script.lock().unwrap() = [found].into();
    ask().await.unwrap();
    *browser.script.lock().unwrap() = vec![missing; 100].into();
    let before = tries();
    assert!(matches!(
        ask().await.unwrap_err(),
        Error::NoFreshToken { .. }
    ));
    assert!(tries() > before + 1, "cooldown cleared, waits again");
}

#[tokio::test]
async fn concurrent_requests_for_a_missing_scope_share_one_token_wait() {
    // Not a refusal, which would end the wait after two polls and leave nothing to share.
    let missing = json!({"noToken": true, "refreshError": "timeout"});
    let browser = start_browser(vec![missing; 200], TEAMS_TAB.to_vec()).await;
    let config = || SessionConfig {
        token_wait: Duration::from_millis(300),
        ..fast_config()
    };
    let scope = Scope::graph("User.Read");
    let tries = || browser.expressions.lock().unwrap().len();
    // Baseline: what one caller's wait costs, on its own session so its cooldown doesn't leak.
    let solo = Session::connect_with(&browser.endpoint, config())
        .await
        .unwrap();
    let before = tries();
    assert!(matches!(
        solo.request(
            Method::Get,
            "https://graph.microsoft.com/v1.0/me",
            &scope,
            None
        )
        .await
        .unwrap_err(),
        Error::NoFreshToken { .. }
    ));
    let one_wait = tries() - before;
    let session = Session::connect_with(&browser.endpoint, config())
        .await
        .unwrap();
    let ask = || {
        session.request(
            Method::Get,
            "https://graph.microsoft.com/v1.0/me",
            &scope,
            None,
        )
    };
    let before = tries();
    let (a, b, c) = tokio::join!(ask(), ask(), ask());
    for error in [a, b, c] {
        assert!(matches!(error.unwrap_err(), Error::NoFreshToken { .. }));
    }
    // Shared: one wait plus a few rechecks. Separate waits would cost about 3 × one_wait.
    assert!(
        tries() - before < 2 * one_wait,
        "three callers shared one wait: {} tries, one wait is {one_wait}",
        tries() - before
    );
}

#[tokio::test]
async fn a_token_wait_stops_once_the_reloaded_page_refuses_twice() {
    let refused = json!({"noToken": true, "refreshError": "interaction_required"});
    let browser = start_browser(vec![refused; 40], TEAMS_TAB.to_vec()).await;
    let config = SessionConfig {
        token_wait: Duration::from_secs(30),
        ..fast_config()
    };
    let session = Session::connect_with(&browser.endpoint, config)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let error = session
        .request(
            Method::Get,
            "https://graph.microsoft.com/v1.0/me",
            &Scope::graph("User.Read"),
            None,
        )
        .await
        .unwrap_err();
    assert!(error.refresh_refused(), "{error}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(
        browser.expressions.lock().unwrap().len(),
        3,
        "one try before the reload, two refusals after it"
    );
}

const TEAMS_AND_SIGN_IN_TABS: [&str; 2] = [
    "https://teams.cloud.microsoft/v2/",
    "https://login.microsoftonline.com/common/oauth2/authorize",
];

async fn wait_on_sign_in_page(token_wait: Duration, login_page_wait: Duration) -> Duration {
    let missing = json!({"noToken": true});
    let browser = start_browser(vec![missing; 400], TEAMS_AND_SIGN_IN_TABS.to_vec()).await;
    let config = SessionConfig {
        token_wait,
        login_page_wait,
        ..fast_config()
    };
    let session = Session::connect_with(&browser.endpoint, config)
        .await
        .unwrap();
    let started = std::time::Instant::now();
    let error = session
        .request(
            Method::Get,
            "https://graph.microsoft.com/v1.0/me",
            &Scope::graph("User.Read"),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::LoginRequired(_)), "{error}");
    started.elapsed()
}

#[tokio::test]
async fn a_token_wait_stops_once_the_tab_stayed_on_the_sign_in_page_for_the_login_page_wait() {
    let waited = wait_on_sign_in_page(Duration::from_secs(30), Duration::from_millis(300)).await;
    assert!(waited >= Duration::from_millis(300), "{waited:?}");
    assert!(waited < Duration::from_secs(5), "{waited:?}");
}

#[tokio::test]
async fn a_shorter_stay_on_the_sign_in_page_does_not_end_the_token_wait() {
    // A silent sign-in passes through the sign-in page: until login_page_wait has passed, the
    // wait goes on as before.
    let waited = wait_on_sign_in_page(Duration::from_millis(500), Duration::from_secs(30)).await;
    assert!(waited >= Duration::from_millis(500), "{waited:?}");
}
