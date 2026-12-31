//! Runs the macOS host in a real WebKit. WebKit needs the main thread, which the test harness
//! never gives to a test, so this file brings its own `main`. The first process serves the test
//! page and starts itself again for each step, as the app does: signed in, restarted, signed out.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    macos::main();
}

#[cfg(target_os = "macos")]
mod macos {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::net::TcpListener;
    use std::process::Command;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use objc2_foundation::{NSDate, NSRunLoop};
    use serde_json::{Value, json};
    use session::{App, TabControl, TabEvents, Transport as _};
    use webview::{HostConfig, WebViewTransport, remove_stores, start};

    const STEP: &str = "WEBKIT_TEST_STEP";
    const PAGE: &str = "WEBKIT_TEST_PAGE";
    const STORE: &str = "webkit-test";
    const LIMIT: Duration = Duration::from_secs(120);

    pub fn main() {
        match std::env::var(STEP).as_deref() {
            Ok("sign out") => {
                assert_eq!(remove_stores(&[STORE.to_owned()]), Vec::<String>::new());
            }
            Ok(step) => run(step.to_owned()),
            Err(_) => {
                let page = serve();
                // A run that was stopped leaves its store behind, and its cookie fails the first start.
                let steps = [
                    "sign out",
                    "first start",
                    "restart",
                    "sign out",
                    "after the sign-out",
                ];
                for step in steps {
                    println!("webkit: {step}");
                    let status = Command::new(std::env::current_exe().unwrap())
                        .env(STEP, step)
                        .env(PAGE, &page)
                        .status()
                        .unwrap();
                    assert!(status.success(), "{step}: {status}");
                }
            }
        }
    }

    fn serve() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let page = format!(
            "http://localhost:{}/",
            listener.local_addr().unwrap().port()
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                std::thread::spawn(move || {
                    let mut lines = BufReader::new(stream.try_clone().unwrap())
                        .lines()
                        .map_while(Result::ok);
                    let slow = lines.next().is_some_and(|line| line.contains("/slow"));
                    let _ = lines.find(|line| line.is_empty());
                    if slow {
                        std::thread::sleep(Duration::from_secs(60));
                    }
                    let html = "<!doctype html><title>Test page</title>";
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\n\
                         Connection: close\r\n\r\n{html}",
                        html.len()
                    );
                });
            }
        });
        page
    }

    fn run(step: String) {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let transport = start(HostConfig {
            store: STORE.to_owned(),
            user_agent: None,
            login_hint: Arc::new(|| None),
            expected_user: None,
            window_title: "WebKit test".to_owned(),
            log: Arc::new(|line| println!("{line}")),
            apps: &App::ALL,
            park_clock: None,
            runtime: runtime.handle().clone(),
        });
        let checks = runtime.spawn(async move {
            tokio::time::timeout(LIMIT, check(&step, &transport))
                .await
                .expect("the checks end in time");
        });
        let run_loop = NSRunLoop::mainRunLoop();
        while !checks.is_finished() {
            run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.05));
        }
        runtime.block_on(checks).unwrap();
    }

    async fn check(step: &str, transport: &WebViewTransport) {
        transport.check().await.unwrap();
        let (tab, events) = transport.open(App::Teams, true).await.unwrap().unwrap();
        let mut events = events.unwrap();
        if step == "first start" {
            teams_goes_to_the_sign_in(transport).await;
        }
        let page = std::env::var(PAGE).unwrap();
        open_page(&tab, &mut events, &page).await;
        let stored = "[localStorage.getItem('kept'), document.cookie]";
        match step {
            "first start" => {
                scripts_answer(&tab).await;
                a_navigation_can_be_stopped(&tab, &page).await;
                the_page_calls_the_app(&tab, &mut events, &page).await;
                cookies_are_written_and_read(&tab, &page).await;
                a_hidden_page_goes_on(&tab, transport).await;
                tab.evaluate(
                    "(localStorage.setItem('kept', 'yes'), \
                     document.cookie = 'kept=yes; max-age=86400')",
                )
                .await
                .unwrap();
                // WebKit writes to the disk a moment later.
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            "restart" => {
                let kept = tab.evaluate(stored).await.unwrap();
                assert_eq!(kept[0], "yes");
                assert!(kept[1].as_str().unwrap().contains("kept=yes"), "{kept}");
            }
            _ => assert_eq!(tab.evaluate(stored).await.unwrap(), json!([null, ""])),
        }
    }

    /// Only reported: the network of the test machine is no reason to fail.
    async fn teams_goes_to_the_sign_in(transport: &WebViewTransport) {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(40) {
            let pending = transport.diagnose(&App::ALL).await.unwrap().login_pending;
            if pending && transport.login_visible() {
                let seconds = started.elapsed().as_secs();
                return println!("webkit: Teams opened the sign-in window after {seconds} s");
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        println!("webkit: WARNING, Teams did not open the sign-in window");
    }

    async fn open_page(tab: &TabControl, events: &mut TabEvents, page: &str) {
        navigate(tab, page).await;
        loop {
            let event = events.recv().await.unwrap();
            if event.method == "Page.frameNavigated" && event.params["frame"]["url"] == page {
                break;
            }
        }
        let title = "new Promise(done => document.readyState === 'complete' ? done(document.title) \
                     : addEventListener('load', () => done(document.title)))";
        assert_eq!(tab.evaluate(title).await.unwrap(), "Test page");
    }

    async fn navigate(tab: &TabControl, page: &str) {
        let target = json!({"url": page});
        tab.call("Page.navigate", target).await.unwrap();
    }

    async fn scripts_answer(tab: &TabControl) {
        assert_eq!(tab.evaluate("1 + 1;").await.unwrap(), 2);
        assert_eq!(tab.evaluate("undefined").await.unwrap(), Value::Null);
        let later = "(async () => { await new Promise(done => setTimeout(done, 50)); \
                     return {text: 'ä', list: [1, null]}; })()";
        let answer = tab.evaluate(later).await.unwrap();
        assert_eq!(answer, json!({"text": "ä", "list": [1, null]}));
        let error = tab.evaluate("missing()").await.unwrap_err().to_string();
        assert!(error.contains("missing"), "{error}");
        let browser = tab.evaluate("navigator.userAgent").await.unwrap();
        assert!(browser.as_str().unwrap().contains("Safari/"), "{browser}");
    }

    /// A call that rings while the page changes keeps the page it has.
    async fn a_navigation_can_be_stopped(tab: &TabControl, page: &str) {
        tab.evaluate("(window.here = 1)").await.unwrap();
        let target = json!({"url": format!("{page}slow")});
        let navigation = tab.call("Page.navigate", target);
        let stop = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            tab.call("Page.stopLoading", json!({})).await
        };
        let (answer, stopped) = tokio::join!(navigation, stop);
        stopped.unwrap();
        assert!(answer.unwrap()["errorText"].is_string());
        assert_eq!(tab.evaluate("window.here").await.unwrap(), 1);
        navigate(tab, page).await;
        let new_page = tab.evaluate("window.here ?? 'new page'").await.unwrap();
        assert_eq!(new_page, "new page", "it answers once the page is there");
    }

    async fn the_page_calls_the_app(tab: &TabControl, events: &mut TabEvents, page: &str) {
        tab.add_binding("tellApp").await.unwrap();
        tab.add_binding("tellApp").await.unwrap();
        tab.evaluate("tellApp('now')").await.unwrap();
        assert_eq!(said(events).await, "now");

        let script = json!({"source": "tellApp('new document')"});
        let added = tab
            .call("Page.addScriptToEvaluateOnNewDocument", script)
            .await
            .unwrap();
        navigate(tab, page).await;
        assert_eq!(said(events).await, "new document");

        tab.call("Page.removeScriptToEvaluateOnNewDocument", added)
            .await
            .unwrap();
        tab.call("Page.reload", json!({})).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        tab.evaluate("tellApp('after the reload')").await.unwrap();
        assert_eq!(said(events).await, "after the reload");
    }

    async fn said(events: &mut TabEvents) -> String {
        loop {
            let event = events.recv().await.unwrap();
            if event.method == "Runtime.bindingCalled" {
                assert_eq!(event.params["name"], "tellApp");
                return event.params["payload"].as_str().unwrap().to_owned();
            }
        }
    }

    async fn cookies_are_written_and_read(tab: &TabControl, page: &str) {
        let expires = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() + 3600;
        let cookie = json!({"name": "secret", "value": "a=b", "url": page, "httpOnly": true,
            "expires": expires});
        tab.call("Storage.setCookies", json!({"cookies": [cookie]}))
            .await
            .unwrap();
        let answer = tab.call("Storage.getCookies", json!({})).await.unwrap();
        let cookies = answer["cookies"].as_array().unwrap();
        let read = cookies
            .iter()
            .find(|cookie| cookie["name"] == "secret")
            .unwrap_or_else(|| panic!("not among {} cookies", cookies.len()));
        assert_eq!(read["value"], "a=b");
        assert_eq!(read["domain"], "localhost");
        assert_eq!(read["httpOnly"], true);
        assert_eq!(read["session"], false);
        assert_eq!(tab.evaluate("document.cookie").await.unwrap(), "");
    }

    /// New messages come through the page while no window shows it.
    async fn a_hidden_page_goes_on(tab: &TabControl, transport: &WebViewTransport) {
        transport.hide_login();
        tab.evaluate("(window.ticks = 0, setInterval(() => window.ticks++, 1000), 0)")
            .await
            .unwrap();
        assert!(!transport.login_visible());
        tokio::time::sleep(Duration::from_secs(20)).await;
        let ticks = tab.evaluate("window.ticks").await.unwrap();
        println!("webkit: {ticks} of 20 timers of the hidden page ran");
        assert!(ticks.as_u64().unwrap() >= 15, "{ticks}");
    }
}
