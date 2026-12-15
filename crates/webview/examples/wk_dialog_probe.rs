//! Live WKWebView task-dialog probe (macOS only, not shipped).
//!
//! Opens a hosted dialog through the real transport, exchanges a message
//! through the chrome.webview shim, resizes, then closes and expects the
//! Closed event. The main thread spins the run loop like GPUI would.
#![cfg(target_os = "macos")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use objc2::MainThreadMarker;
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSDate, NSRunLoop};
use serde_json::json;
use session::App;

const PAGE_HTML: &str = r##"<!doctype html><html><body style="margin:0;font-family:sans-serif;background:#1b1b1f;color:#eee">
<div id="log" style="padding:16px;font-size:18px">dialog page loaded, no host message yet</div>
<script>
window.chrome.webview.addEventListener('message', function(event) {
  var el = document.getElementById('log');
  el.textContent = 'host directive: ' + JSON.stringify(event.data);
  el.style.background = '#234';
});
window.chrome.webview.postMessage(JSON.stringify({kind: 'probe', text: 'hello-from-page'}));
</script></body></html>"##;

fn main() {
    let done = Arc::new(AtomicBool::new(false));
    let worker_done = done.clone();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async move {
            let transport = webview::start(webview::HostConfig {
                window_title: "Rusty Teams sign-in".to_owned(),
                log: |line| eprintln!("[host] {line}"),
                apps: &[App::Teams],
            });
            let (handle, mut events) = transport.open_dialog(webview::DialogSpec {
                mode: webview::DialogMode::Hosted,
                title: "WK dialog probe".to_owned(),
                width: 520,
                height: 400,
                background: 0x1b1b1f,
                owner: None,
                page_url: "https://teams.cloud.microsoft/__rusty/dialog".to_owned(),
                page_html: PAGE_HTML.to_owned(),
            });
            println!("[probe] dialog open requested");
            let first = tokio::time::timeout(Duration::from_secs(15), events.recv()).await;
            match &first {
                Ok(Some(webview::DialogEvent::Message(raw))) => {
                    println!("[probe] got page message: {raw}");
                    handle.post(json!({"kind": "probe-directive", "n": 1}).to_string());
                    println!("[probe] posted directive");
                }
                other => println!("[probe] first event missing: {other:?}"),
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
            handle.resize(Some(640), Some(480));
            println!("[probe] resized");
            tokio::time::sleep(Duration::from_secs(3)).await;
            handle.close();
            println!("[probe] close requested");
            let closed = tokio::time::timeout(Duration::from_secs(6), events.recv()).await;
            println!("[probe] after close: {closed:?}");
            worker_done.store(true, Ordering::SeqCst);
        });
    });

    let mtm = MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.activateIgnoringOtherApps(true);
    let run_loop = NSRunLoop::mainRunLoop();
    let deadline = Instant::now() + Duration::from_secs(35);
    while !done.load(Ordering::SeqCst) {
        run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.05));
        if Instant::now() >= deadline {
            println!("[probe] deadline hit");
            break;
        }
    }
}
