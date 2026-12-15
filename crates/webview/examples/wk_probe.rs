//! WKWebView feasibility probe (macOS only, not shipped).
//!
//! Loads a URL in a hidden WKWebView, spins the main run loop, and polls
//! evaluateJavaScript for user agent, location, title, a document-start
//! injected marker, and a timer tick counter. Answers three ADR 0039
//! questions: does the Teams web sign-in page load under a Safari user
//! agent, do timers run in a hidden web view, and does document-start
//! injection land in the main frame.
#![cfg(target_os = "macos")]

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{NSDate, NSError, NSRect, NSRunLoop, NSString, NSURL, NSURLRequest};
use objc2_web_kit::{WKUserScript, WKUserScriptInjectionTime, WKWebView, WKWebViewConfiguration};

const SAFARI_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";

fn evaluate(webview: &WKWebView, script: &str, out: &Rc<RefCell<Option<String>>>) {
    let slot = out.clone();
    let handler = RcBlock::new(move |result: *mut AnyObject, error: *mut NSError| {
        let text = if !result.is_null() {
            // The probe scripts all return strings (JSON.stringify or a literal).
            unsafe { &*result.cast::<NSString>() }.to_string()
        } else if !error.is_null() {
            format!("ERROR {}", unsafe { &*error })
        } else {
            "nil".to_owned()
        };
        *slot.borrow_mut() = Some(text);
    });
    let js = NSString::from_str(script);
    unsafe { webview.evaluateJavaScript_completionHandler(&js, Some(&handler)) };
}

fn main() {
    let url = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "https://teams.cloud.microsoft/".to_owned());
    let started = Instant::now();
    let result: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    unsafe {
        let mtm = MainThreadMarker::new().expect("probe must run on the main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

        let config = WKWebViewConfiguration::new(mtm);
        let content = config.userContentController();
        let marker = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
            mtm.alloc::<WKUserScript>(),
            &NSString::from_str("window.__rustyProbe = 1;"),
            WKUserScriptInjectionTime::AtDocumentStart,
            true,
        );
        content.addUserScript(&marker);

        let webview = WKWebView::initWithFrame_configuration(
            mtm.alloc::<WKWebView>(),
            NSRect::new(
                objc2_foundation::NSPoint::new(0.0, 0.0),
                objc2_foundation::NSSize::new(1280.0, 800.0),
            ),
            &config,
        );
        webview.setCustomUserAgent(Some(&NSString::from_str(SAFARI_UA)));

        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc::<NSWindow>(),
            NSRect::new(
                objc2_foundation::NSPoint::new(0.0, 0.0),
                objc2_foundation::NSSize::new(1280.0, 800.0),
            ),
            NSWindowStyleMask::Titled,
            NSBackingStoreType::Buffered,
            false,
        );
        if let Some(content_view) = window.contentView() {
            content_view.addSubview(&webview);
        }
        // Deliberately never ordered front: the host page stays hidden.

        let request =
            NSURLRequest::requestWithURL(&NSURL::URLWithString(&NSString::from_str(&url)).unwrap());
        webview.loadRequest(&request);
        println!("[0.0s] loading {url}");

        let run_loop = NSRunLoop::mainRunLoop();
        let mut tick_started = false;
        let mut last_poll = Instant::now() - Duration::from_secs(10);
        let deadline = started + Duration::from_secs(24);
        loop {
            let until = NSDate::dateWithTimeIntervalSinceNow(0.05);
            run_loop.runUntilDate(&until);
            let elapsed = started.elapsed();
            if !tick_started && elapsed >= Duration::from_millis(1500) {
                tick_started = true;
                evaluate(
                    &webview,
                    "window.__ticks = 0; setInterval(function () { window.__ticks++; }, 500); 'ticks-started'",
                    &result,
                );
            }
            if last_poll.elapsed() >= Duration::from_millis(2500) && result.borrow().is_none() {
                last_poll = Instant::now();
                if tick_started {
                    evaluate(
                        &webview,
                        "JSON.stringify({ua: navigator.userAgent, href: location.href, title: document.title, ready: document.readyState, probe: window.__rustyProbe || 0, ticks: window.__ticks || 0})",
                        &result,
                    );
                }
            }
            if let Some(text) = result.borrow_mut().take() {
                let current = webview
                    .URL()
                    .map(|u| {
                        u.absoluteString()
                            .map(|s| s.to_string())
                            .unwrap_or_default()
                    })
                    .unwrap_or_default();
                println!("[{}s] url={current} eval={text}", elapsed.as_secs_f32());
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        println!("[done] probe finished after {:?}", started.elapsed());
    }
}
