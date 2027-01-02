use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::json;

use crate::app::{App, find_app_tab, has_login_tab};
use crate::error::Result;
use crate::events::{TabControl, TabEvents, open};
use crate::http::list_targets;
use crate::personal_account::{
    PERSONAL_SIGN_IN_EXPRESSION, TENANT_HINTS_EXPRESSION, TenantHints, parse_personal_sign_in,
    parse_tenant_hints, ready_personal_account,
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
/// While it lives the host does not navigate the page: a navigation would cut a running request,
/// and nobody could tell whether the server got it.
pub type PageLease = tokio::sync::OwnedRwLockReadGuard<()>;
pub type OpenedTab = (TabControl, Option<TabEvents>);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Diagnosis {
    pub login_pending: bool,
    pub app_tab_open: bool,
}

/// Reads the user id whose data the app holds, `None` while it holds none.
pub type ExpectedUser = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Where the signed-in Teams web app lives: a debug port or an embedded webview.
pub trait Transport: Send + Sync {
    fn check(&self) -> BoxFuture<'_, Result<()>>;

    /// `None` when the app has no tab. Without `with_events` the tab's protocol events are dropped.
    fn open(&self, app: App, with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>>;

    /// Reloads the app so it fetches tokens again.
    fn wake(&self, app: App) -> BoxFuture<'_, Result<()>>;

    /// Reports whether a tab for the session's configured apps is available.
    fn diagnose(&self, apps: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>>;

    /// Whether the OS signed the work tab in with a personal account and Microsoft holds that
    /// sign-in up on its terms of use. No token and no refusal ever comes from there.
    fn os_sso_took_personal_account(&self) -> bool {
        false
    }

    /// Whether the sign-in window opens by itself once Teams goes to the Microsoft page, as the
    /// page inside the app does. The app opens the window of a browser.
    fn shows_sign_in_itself(&self) -> bool {
        false
    }

    /// Whether the transport accepts raw CDP methods. WebDriver BiDi does not, so session-level
    /// CDP work such as the MSAL cookie must stay off it.
    fn supports_cdp(&self) -> bool {
        true
    }

    /// Whether `Storage.getCookies` and `Storage.setCookies` work on the tab channel. True for
    /// CDP; BiDi lacks the methods but translates them to `storage.getCookies` and
    /// `storage.setCookie`.
    fn supports_cookie_storage(&self) -> bool {
        self.supports_cdp()
    }

    /// The user id the browser has to be signed in with. No token of another account is used.
    fn expected_user(&self) -> Option<String> {
        None
    }

    /// Taken for every script run in the page; waits while the host navigates it. `None` when the
    /// host never navigates this app's page on its own, or copes with a cut request.
    fn lease_page(&self, _app: App) -> BoxFuture<'_, Option<PageLease>> {
        Box::pin(async { None })
    }

    /// While held the host starts no navigation of the app on its own (no parking), and stops one
    /// that has not replaced the page yet.
    fn hold(&self, _app: App, _held: bool) {}

    /// The host stopped the browser on purpose. Page calls must not start it again.
    fn resting(&self) -> bool {
        false
    }

    /// The account name the signed-in Personal page names, when that same account is ready.
    /// Defaults to opening the Personal tab and evaluating the shared page probe.
    fn personal_account(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            let (control, _) = self.open(App::Personal, false).await.ok()??;
            let value = control.evaluate(&PERSONAL_SIGN_IN_EXPRESSION).await.ok()?;
            ready_personal_account(&parse_personal_sign_in(&value))
        })
    }

    /// Home tenant and any guest tenant realms already cached on the Teams page.
    fn tenant_hints(&self) -> BoxFuture<'_, TenantHints> {
        Box::pin(async move {
            let Some((control, _)) = self.open(App::Teams, false).await.ok().flatten() else {
                return TenantHints::default();
            };
            let Ok(value) = control.evaluate(&TENANT_HINTS_EXPRESSION).await else {
                return TenantHints::default();
            };
            parse_tenant_hints(&value)
        })
    }
}

pub struct CdpTransport {
    endpoint: String,
    user: Option<ExpectedUser>,
}

impl CdpTransport {
    pub fn new(endpoint: &str) -> Self {
        CdpTransport {
            endpoint: endpoint.trim_end_matches('/').to_owned(),
            user: None,
        }
    }

    pub fn for_user(mut self, user: ExpectedUser) -> Self {
        self.user = Some(user);
        self
    }
}

impl Transport for CdpTransport {
    fn expected_user(&self) -> Option<String> {
        self.user.as_ref().and_then(|user| user())
    }

    fn check(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move { list_targets(&self.endpoint).await.map(drop) })
    }

    fn open(&self, app: App, with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
        Box::pin(async move {
            let targets = list_targets(&self.endpoint).await?;
            let Some(websocket_url) =
                find_app_tab(&targets, app).and_then(|target| target.websocket_url.clone())
            else {
                return Ok(None);
            };
            open(&websocket_url, with_events).await.map(Some)
        })
    }

    fn wake(&self, app: App) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let targets = list_targets(&self.endpoint).await?;
            let Some(target) = find_app_tab(&targets, app) else {
                return Ok(());
            };
            let parked = app.is_park_url(&target.url);
            let (control, _) =
                open(target.websocket_url.as_deref().unwrap_or_default(), false).await?;
            if parked {
                control
                    .call(
                        "Page.navigate",
                        json!({"url": app.start_url_like(&target.url)}),
                    )
                    .await?;
            } else {
                control
                    .call("Page.reload", json!({"ignoreCache": false}))
                    .await?;
            }
            Ok(())
        })
    }

    fn diagnose(&self, apps: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
        Box::pin(async move {
            let targets = list_targets(&self.endpoint).await?;
            Ok(Diagnosis {
                login_pending: has_login_tab(&targets),
                app_tab_open: apps
                    .iter()
                    .any(|&app| find_app_tab(&targets, app).is_some()),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[tokio::test]
    async fn diagnose_recognizes_personal_tab() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let body = r#"[{"type":"page","url":"https://teams.live.com/v2/","webSocketDebuggerUrl":"ws://127.0.0.1/1"}]"#;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let transport = CdpTransport::new(&endpoint);
        let diagnosis = transport.diagnose(&App::PERSONAL).await.unwrap();
        assert!(diagnosis.app_tab_open);
        assert!(!diagnosis.login_pending);
        let work = transport.diagnose(&App::ALL).await.unwrap();
        assert!(!work.app_tab_open);
        assert!(!work.login_pending);
        server.await.unwrap();
    }
}
