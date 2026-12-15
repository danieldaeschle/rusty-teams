---
status: proposed
date: 2026-12-15
---

# ADR 0039: macOS sign-in and session host in WKWebView

## Context

ADR 0003 keeps Windows on embedded WebView2 and puts Linux and macOS on a managed Chrome or Firefox with a debug port. On macOS that costs a full browser process (close to a gigabyte with the Teams web app loaded, see ADR 0022), needs Chrome or Firefox installed, and keeps sign-in cookies in an external profile the app does not own.

WebView2 has two macOS equivalents in reach: an embedded WKWebView, controlled from Rust through objc2, and the system browser. WKWebView cannot speak CDP and cannot run off the main thread. The session layer already tolerates both constraints elsewhere: the Firefox transport (ADR 0003) answers the same small CDP subset over WebDriver BiDi, and supports_cdp() == false already gates the MSAL cookie work that needs raw CDP.

The session surface a transport must answer is small: evaluate JavaScript, add a message binding, inject a script on new documents, navigate, reload, read and set cookies, and report frame navigations. Each maps to a WKWebView API: evaluateJavaScript, a WKScriptMessageHandler on the user content controller, WKUserScript at document start, loadRequest, and the default website data store cookie store.

## Decision (proposed)

On macOS, replace the managed browser with a hidden WKWebView host inside the app, behind the same session::Transport trait the WebView2 and BiDi hosts implement. The host owns two pages, Teams and Outlook, in the default website data store, which is the same sharing model the managed Chrome profile uses today. Sign-in shows the page in a visible window until the login completes, then hides it again.

Windows keeps WebView2. Linux keeps managed Chrome and Firefox. Nothing above the transport changes.

## Consequences

- macOS no longer needs Chrome or Firefox installed to sign in, and drops the external browser process.
- The Safari user agent is a risk: Microsoft may serve or gate the Teams web app differently. A probe must confirm the sign-in page loads and the MSAL cache works before this replaces the browser path.
- WKWebView must be created and used on the main thread, which GPUI owns on macOS. The host thread dispatches to the main queue and forwards delegate callbacks back.
- Hidden web views may throttle timers. The parking strategy from ADR 0022 (navigate the idle page to a local robots.txt) applies here too, and the probe must confirm timers run in a hidden window before parking is needed.
- Page media permission prompts belong to the app bundle. The host denies page capture requests by default; Rust owns camera and microphone natively.
- Sign-out (ADR 0029) must also clear the WKWebView data store alongside the browser profiles.
- Visible embeds parent the WKWebView under the GPUI window's native view (cliprect coordinates converted with the window backing scale). Channel website tabs do not use embeds on any platform today; they open in the system browser.

Probe results (2026-12-15, crates/webview/examples/wk_probe.rs): a hidden WKWebView with a Safari user agent loaded teams.cloud.microsoft, redirected to the MSAL authorize endpoint, and reported title and readyState complete. A document-start user script marker was present on both documents. A 500 ms interval in the hidden web view ticked at full rate over the probe window. Sign-in completion still needs a visible-window test with a real account.

Host probe (2026-12-15, crates/webview/examples/wk_host_probe.rs): the host reached ready, opened the Teams tab, evaluated page probes, set and read back a cookie alongside the real Teams cookies, delivered a binding event, and navigated with evaluate agreeing afterwards. One runtime gap: WKHTTPCookieStore setCookies:completionHandler: was not found on this macOS, so set_cookies uses per-cookie setCookie: calls.

App wiring (2026-12-15): on macOS with no `--endpoint`, the app starts the WKWebView host instead of the managed browser; `--endpoint` still drives an external browser over CDP. Sign-out clears the default website data store through `WKWebsiteDataStore` before the account files go (ADR 0029), verified by the host probe (cookies empty after `clear_default_website_data`). Guest-org sign-in windows stay on the managed-browser path for now, so on macOS a refused guest renewal leaves the org, as on Windows. Sign-in completion with a real account is still the open verification.

Real-account verification (2026-12-15): sign-in completed in the visible WKWebView window (passkey path included), the app reached Online with the calls engine registered, and a quit/relaunch cycle reconnected silently in about 9 seconds with no sign-in window. One bug surfaced on the first restart: the MSAL cache key cookie is host-only and arrives as a CDP `url` param, which the host dropped while still reporting success, leaving the sealed token cache unopenable after restart. Fixed by deriving the host from the URL authority and failing `setCookies` when no cookie can be built (see the host tests and probe). Remaining risk is the Safari user agent over longer sessions, not sign-in or persistence.

Embeds (2026-12-15, P3): inline video embeds are WKWebViews added under the GPUI window's content view, behind the same EmbedHost API WebView2 uses on Windows. Navigation is limited to trusted Microsoft HTTPS pages (about/data/blob allowed), cutouts hide the web view behind GPUI overlays by keeping the largest uncovered rectangle, and link-activated popups are reported back so the app can open them externally. The embed probe (crates/webview/examples/wk_embed_probe.rs) loaded the Teams page and the MSAL redirect inside the embed view; a screenshot-level check inside the running app is still open because the probe window could not be brought to the front during the test.

Task dialogs (2026-12-15, P4): hosted task dialogs open in a WKWebView window. The page expects the WebView2 chrome.webview bridge; a document-start script provides it on top of a WKScriptMessageHandler, and host-to-page messages are dispatched back through the same shim. The probe (crates/webview/examples/wk_dialog_probe.rs) completed the full round trip: page message received, host directive posted and handled, window resized, close reported. Closing runs outside the dialog registry borrow because will-close fires synchronously. On macOS the app now installs the task-dialog host, matching Windows; other platforms keep their existing paths.
