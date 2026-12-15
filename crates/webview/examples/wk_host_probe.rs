//! Live WKWebView host probe (macOS only, not shipped).
//!
//! Starts the real host, waits for ready, opens the Teams tab, evaluates
//! page probes, round-trips a cookie, installs a binding and fires it,
//! then navigates to example.com and evaluates again. The main thread
//! spins the run loop because GPUI would own it in the real app.
#![cfg(target_os = "macos")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use objc2::MainThreadMarker;
use objc2_foundation::{NSDate, NSRunLoop};
use serde_json::json;
use session::{App, Transport};

fn main() {
    let done = Arc::new(AtomicBool::new(false));
    let worker_done = done.clone();
    let stage = Arc::new(AtomicU8::new(0));
    let worker_stage = stage.clone();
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
            match tokio::time::timeout(Duration::from_secs(45), transport.check()).await {
                Ok(Ok(())) => println!("[probe] transport ready"),
                Ok(Err(error)) => {
                    println!("[probe] check failed: {error}");
                    worker_done.store(true, Ordering::SeqCst);
                    return;
                }
                Err(_) => {
                    println!("[probe] check timed out");
                    worker_done.store(true, Ordering::SeqCst);
                    return;
                }
            }
            let diagnosis = transport.diagnose().await;
            println!("[probe] diagnose: {diagnosis:?}");
            let Some((control, mut events)) = transport.open(App::Teams, true).await.ok().flatten() else {
                println!("[probe] open returned no tab");
                worker_done.store(true, Ordering::SeqCst);
                return;
            };
            println!("[probe] tab open");
            let probe = control.evaluate("JSON.stringify({href: location.href, title: document.title, ua: navigator.userAgent})").await;
            println!("[probe] teams page: {probe:?}");
            println!("[probe] addBinding: {:?}", control.add_binding("probeSink").await);
            let _ = control.evaluate("probeSink('ping')").await;
            match tokio::time::timeout(Duration::from_secs(5), events.as_mut().expect("events").recv()).await {
                Ok(Some(event)) => println!("[probe] binding event: {} payload={:?}", event.method, event.binding_payload("probeSink")),
                other => println!("[probe] binding event missing: {other:?}"),
            }
            let set = control
                .call("Storage.setCookies", json!({"cookies": [{"name": "probe", "value": "1", "domain": "example.com", "path": "/"}, {"name": "msal.cache.encryption", "value": "k", "url": "https://teams.cloud.microsoft/", "path": "/", "secure": true, "expires": 2000000000.0}]}))
                .await;
            println!("[probe] setCookies: {set:?}");
            let got = control.call("Storage.getCookies", json!({})).await;
            println!("[probe] getCookies: {got:?}");
            let nav = control
                .call("Page.navigate", json!({"url": "https://example.com/"}))
                .await;
            println!("[probe] navigate: {nav:?}");
            tokio::time::sleep(Duration::from_secs(3)).await;
            let after = control.evaluate("document.title").await;
            println!("[probe] after navigate title: {after:?}");
            // Hand over to the main thread, which clears the whole default store.
            println!("[probe] events channel present: {}", events.is_some());
            worker_stage.store(1, Ordering::SeqCst);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            loop {
                if worker_stage.load(Ordering::SeqCst) >= 2 {
                    break;
                }
                if tokio::time::Instant::now() >= deadline {
                    println!("[probe] clear stage timed out");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let after_clear = control.call("Storage.getCookies", json!({})).await;
            println!("[probe] cookies after clear: {after_clear:?}");
            worker_done.store(true, Ordering::SeqCst);
        });
    });
    let mtm = MainThreadMarker::new().expect("main thread");
    let run_loop = NSRunLoop::mainRunLoop();
    let deadline = Instant::now() + Duration::from_secs(75);
    while !done.load(Ordering::SeqCst) {
        if stage.load(Ordering::SeqCst) == 1 {
            let cleared = webview::clear_default_website_data();
            println!("[probe] clear_default_website_data: {cleared}");
            stage.store(2, Ordering::SeqCst);
        }
        run_loop.runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.05));
        if Instant::now() >= deadline {
            println!("[probe] deadline hit");
            break;
        }
    }
    let _: MainThreadMarker = mtm;
}
