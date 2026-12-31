---
status: accepted
date: 2026-12-31
superseded-by:
---

# ADR 0141: macOS can sign in with WebKit inside the app

## Context

On macOS the session runs in a Chromium or Firefox browser that the app starts and hides ([ADR 0003](0003-sign-in-through-a-browser-session.md)). With only Safari installed nobody can sign in ([#618](https://github.com/danieldaeschle/rusty-teams/issues/618)). Safari itself cannot take that part: it is controlled through `safaridriver`, which needs a switch in its developer settings and starts every window without a saved sign-in.

## Decision

- **WebKit inside the app** (`WKWebView`), behind the same `session::Transport` as WebView2 on Windows. Nothing above it changes. When the window shows, when the page is parked and when it may navigate follow the rules Windows has (`sign_in.rs`, `park.rs`).
- **Off by default.** Settings > General > Teams session browser has the entry "In the app (WebKit)". Automatic takes it only when no usable browser is installed. The browsers stay: an organization can refuse an embedded page.
- **One store per account and context.** WebKit keeps cookies and storage under a UUID made from the account's name. Signing out deletes it, also when a browser is chosen by then.
- **Tracking prevention is off for that store.** It deletes what a page stored when nobody clicked in it for a week of use, and nobody ever clicks in the hidden page. WebKit has no public switch for it, so the app sets the private one when it exists.
- **The page is Safari to Microsoft.** WebKit names no browser by itself, and Teams turns an unknown one away. The user agent from Settings replaces it.
- **Camera and microphone are refused** to the page. Calls use the app's own.

## Consequences

- WebKit belongs to the main thread, so every page command goes through the main queue. A script runs in the page's own process and does not hold up the window.
- The page stays open while it is parked. Closing it when nothing happens for long, as on Windows ([ADR 0059](0059-linux-macos-sleep-the-idle-browser.md) does it for the browser), can follow.
- Passkeys may need an entitlement that Apple grants on request (`com.apple.developer.web-browser.public-key-credential`). Until that is known, an account with a passkey uses a browser.
- Documents, videos and app dialogs still open in the browser on macOS. They can follow with the same store.
- From the draft in [#710](https://github.com/danieldaeschle/rusty-teams/pull/710) by penguinstark, which signed in with a real account and found it again after a restart.
