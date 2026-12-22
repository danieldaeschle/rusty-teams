//! A [`session::Transport`] over the Chromium debugging pipe. Each tab connection is a flat
//! session on the one pipe (`Target.attachToTarget` with `flatten`): commands carry its
//! `sessionId`, its events come back with it, and the connection ends when the tab goes away,
//! the session detaches, or the browser closes the pipe, just as a tab's WebSocket would close.

use std::sync::Arc;

use serde_json::{Value, json};
use session::{
    App, BoxFuture, Diagnosis, Error, OpenedTab, Result, TabChannel, TabCommand, TabEvent,
    Transport, is_login_url,
};
use tokio::sync::mpsc;

use crate::devtools::Devtools;
use crate::error::BrowserError;
use crate::pipe::PipeConnection;

const ENDPOINT_NAME: &str = "the browser's debugging pipe";
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

type PipeSource = Arc<dyn Fn() -> Option<PipeConnection> + Send + Sync>;

/// Serves the session over whatever pipe the browser has now: a relaunch (headless to the
/// sign-in window and back) brings a new pipe, and the next `open` uses it.
pub struct PipeTransport {
    pipe: PipeSource,
}

impl PipeTransport {
    pub fn new(browser: crate::browser::Browser) -> Self {
        PipeTransport::with_source(Arc::new(move || browser.pipe()))
    }

    /// A transport with no browser behind it: every call fails as "not running", and nothing
    /// reaches for a port another program may hold.
    pub fn without_browser() -> Self {
        PipeTransport::with_source(Arc::new(|| None))
    }

    pub(crate) fn with_source(pipe: PipeSource) -> Self {
        PipeTransport { pipe }
    }

    fn pipe(&self) -> Result<PipeConnection> {
        (self.pipe)().ok_or_else(|| Error::NoBrowser {
            endpoint: ENDPOINT_NAME.into(),
            reason: "the browser is not running".into(),
        })
    }

    /// The page targets as `(id, url)`.
    async fn pages(&self, pipe: &PipeConnection) -> Result<Vec<(String, String)>> {
        let answer = timed(
            "Target.getTargets",
            pipe.call("Target.getTargets", json!({}), None),
        )
        .await?;
        Ok(answer
            .get("targetInfos")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|info| info.get("type").and_then(Value::as_str) == Some("page"))
            .filter_map(|info| {
                Some((
                    info.get("targetId")?.as_str()?.to_owned(),
                    info.get("url")?.as_str()?.to_owned(),
                ))
            })
            .collect())
    }

    async fn app_page(&self, pipe: &PipeConnection, app: App) -> Result<Option<(String, String)>> {
        Ok(self
            .pages(pipe)
            .await?
            .into_iter()
            .find(|(_, url)| app.is_app_url(url)))
    }
}

impl Transport for PipeTransport {
    fn check(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let pipe = self.pipe()?;
            timed(
                "Browser.getVersion",
                pipe.call("Browser.getVersion", json!({}), None),
            )
            .await
            .map(drop)
            .map_err(|error| Error::NoBrowser {
                endpoint: ENDPOINT_NAME.into(),
                reason: error.to_string(),
            })
        })
    }

    fn open(&self, app: App, with_events: bool) -> BoxFuture<'_, Result<Option<OpenedTab>>> {
        Box::pin(async move {
            let pipe = self.pipe()?;
            let Some((target, _)) = self.app_page(&pipe, app).await? else {
                return Ok(None);
            };
            let attached = timed(
                "Target.attachToTarget",
                pipe.call(
                    "Target.attachToTarget",
                    json!({ "targetId": target, "flatten": true }),
                    None,
                ),
            )
            .await?;
            let session = attached
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| Error::Cdp("Target.attachToTarget: no sessionId".into()))?
                .to_owned();
            // Subscribed with or without events: the subscription ending is how a detached or
            // closed tab, or a closed pipe, ends this connection.
            let tab_events = pipe.subscribe_session(&session);
            let channel = TabChannel::new(with_events);
            tokio::spawn(serve(
                pipe,
                session,
                channel.commands,
                tab_events,
                channel.event_sink,
            ));
            Ok(Some((channel.control, channel.events)))
        })
    }

    fn wake(&self, app: App) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let pipe = self.pipe()?;
            let Some((target, url)) = self.app_page(&pipe, app).await? else {
                return Ok(());
            };
            let (method, params) = if app.is_park_url(&url) {
                ("Page.navigate", json!({ "url": app.start_url_like(&url) }))
            } else {
                ("Page.reload", json!({ "ignoreCache": false }))
            };
            Devtools::Pipe(pipe)
                .page_call(&target, method, params, CALL_TIMEOUT)
                .await
                .map(drop)
                .map_err(protocol)
        })
    }

    fn diagnose(&self, apps: &'static [App]) -> BoxFuture<'_, Result<Diagnosis>> {
        Box::pin(async move {
            let pipe = self.pipe()?;
            let pages = self.pages(&pipe).await?;
            Ok(Diagnosis {
                login_pending: pages.iter().any(|(_, url)| is_login_url(url)),
                app_tab_open: apps
                    .iter()
                    .any(|&app| pages.iter().any(|(_, url)| app.is_app_url(url))),
            })
        })
    }
}

async fn serve(
    pipe: PipeConnection,
    session: String,
    mut commands: mpsc::UnboundedReceiver<TabCommand>,
    mut tab_events: mpsc::UnboundedReceiver<Value>,
    sink: Option<mpsc::UnboundedSender<TabEvent>>,
) {
    let mut commands_open = true;
    loop {
        tokio::select! {
            command = commands.recv(), if commands_open => match command {
                Some(mut command) => {
                    let (pipe, session) = (pipe.clone(), session.clone());
                    tokio::spawn(async move {
                        if !command.begin_dispatch() {
                            return;
                        }
                        let outcome = pipe
                            .call(&command.method, command.params.clone(), Some(&session))
                            .await
                            .map_err(protocol);
                        command.respond(outcome);
                    });
                }
                None if sink.is_none() => break,
                None => commands_open = false,
            },
            event = tab_events.recv() => {
                let Some(event) = event else { break };
                let Some(sink) = &sink else { continue };
                let Some(method) = event.get("method").and_then(Value::as_str) else { continue };
                let event = TabEvent {
                    method: method.to_owned(),
                    params: event.get("params").cloned().unwrap_or(Value::Null),
                };
                if sink.send(event).is_err() {
                    break;
                }
            },
            _ = sink_closed(&sink) => break,
        }
    }
    pipe.forget_session(&session);
    if !pipe.is_closed() {
        let _ = timed(
            "Target.detachFromTarget",
            pipe.call(
                "Target.detachFromTarget",
                json!({ "sessionId": session }),
                None,
            ),
        )
        .await;
    }
}

async fn sink_closed(sink: &Option<mpsc::UnboundedSender<TabEvent>>) {
    match sink {
        Some(sender) => sender.closed().await,
        None => std::future::pending().await,
    }
}

async fn timed(
    method: &str,
    call: impl std::future::Future<Output = std::result::Result<Value, BrowserError>>,
) -> Result<Value> {
    tokio::time::timeout(CALL_TIMEOUT, call)
        .await
        .map_err(|_| Error::Cdp(format!("{method} timed out")))?
        .map_err(protocol)
}

fn protocol(error: BrowserError) -> Error {
    match error {
        BrowserError::Cdp(message) => Error::Cdp(message),
        other => Error::Cdp(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, WriteHalf};

    use super::*;

    const TEAMS: &str = "https://teams.cloud.microsoft/v2/";

    /// A Chromium stand-in on the far end of an in-memory pipe. It answers the `Target.*`
    /// commands, echoes `Runtime.evaluate` back with the session it came on, and records
    /// every command it saw.
    struct FakeChromium {
        writer: Arc<tokio::sync::Mutex<WriteHalf<DuplexStream>>>,
        seen: Arc<Mutex<Vec<Value>>>,
    }

    impl FakeChromium {
        fn start(pages: Vec<(&'static str, &'static str)>) -> (PipeConnection, FakeChromium) {
            let (app, browser) = tokio::io::duplex(1 << 20);
            let (app_reader, app_writer) = tokio::io::split(app);
            let (mut reader, writer) = tokio::io::split(browser);
            let writer = Arc::new(tokio::sync::Mutex::new(writer));
            let seen = Arc::new(Mutex::new(Vec::new()));
            let (answers, log) = (writer.clone(), seen.clone());
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let mut chunk = [0_u8; 4096];
                loop {
                    let Ok(count) = reader.read(&mut chunk).await else {
                        return;
                    };
                    if count == 0 {
                        return;
                    }
                    buffer.extend_from_slice(&chunk[..count]);
                    while let Some(end) = buffer.iter().position(|byte| *byte == 0) {
                        let frame: Value = serde_json::from_slice(&buffer[..end]).unwrap();
                        buffer.drain(..=end);
                        log.lock().unwrap().push(frame.clone());
                        let answer = json!({"id": frame["id"], "result": answer(&pages, &frame)});
                        send(&answers, answer).await;
                    }
                }
            });
            (
                PipeConnection::new(app_reader, app_writer),
                FakeChromium { writer, seen },
            )
        }

        async fn emit(&self, frame: Value) {
            send(&self.writer, frame).await;
        }

        fn saw(&self, method: &str) -> Vec<Value> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .filter(|frame| frame["method"] == method)
                .cloned()
                .collect()
        }
    }

    fn answer(pages: &[(&str, &str)], frame: &Value) -> Value {
        match frame["method"].as_str().unwrap() {
            "Browser.getVersion" => json!({"product": "Chrome/150.0"}),
            "Target.getTargets" => json!({"targetInfos": pages.iter().map(|(id, url)| {
                json!({"targetId": id, "type": "page", "url": url, "attached": false})
            }).collect::<Vec<_>>()}),
            "Target.attachToTarget" => {
                json!({"sessionId": format!("S-{}", frame["params"]["targetId"].as_str().unwrap())})
            }
            "Runtime.evaluate" => {
                json!({"result": {"value": frame["sessionId"].clone()}})
            }
            _ => json!({}),
        }
    }

    async fn send(writer: &tokio::sync::Mutex<WriteHalf<DuplexStream>>, frame: Value) {
        let mut bytes = frame.to_string().into_bytes();
        bytes.push(0);
        let mut writer = writer.lock().await;
        writer.write_all(&bytes).await.unwrap();
        writer.flush().await.unwrap();
    }

    fn transport(pipe: &PipeConnection) -> PipeTransport {
        let pipe = pipe.clone();
        PipeTransport::with_source(Arc::new(move || Some(pipe.clone())))
    }

    async fn soon<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), future)
            .await
            .expect("timed out")
    }

    #[tokio::test]
    async fn open_attaches_a_flat_session_to_the_app_tab_and_sends_commands_in_it() {
        let (pipe, chromium) =
            FakeChromium::start(vec![("OTHER", "https://example.com/"), ("TEAMS", TEAMS)]);
        let (control, _) = soon(transport(&pipe).open(App::Teams, false))
            .await
            .unwrap()
            .expect("the Teams tab");
        assert_eq!(
            chromium.saw("Target.attachToTarget")[0]["params"],
            json!({"targetId": "TEAMS", "flatten": true})
        );
        let value = soon(control.call("Runtime.evaluate", json!({"expression": "1"})))
            .await
            .unwrap();
        assert_eq!(value["result"]["value"], "S-TEAMS");
    }

    #[tokio::test]
    async fn no_app_tab_opens_nothing() {
        let (pipe, chromium) = FakeChromium::start(vec![("OTHER", "https://example.com/")]);
        assert!(
            soon(transport(&pipe).open(App::Teams, true))
                .await
                .unwrap()
                .is_none()
        );
        assert!(chromium.saw("Target.attachToTarget").is_empty());
    }

    #[tokio::test]
    async fn tab_events_reach_the_session_and_a_detach_ends_them() {
        let (pipe, chromium) = FakeChromium::start(vec![("TEAMS", TEAMS)]);
        let (_control, events) = soon(transport(&pipe).open(App::Teams, true))
            .await
            .unwrap()
            .unwrap();
        let mut events = events.expect("events");
        chromium
            .emit(json!({"method": "Runtime.bindingCalled", "params": {"name": "b", "payload": "p"}, "sessionId": "S-TEAMS"}))
            .await;
        chromium
            .emit(json!({"method": "Runtime.bindingCalled", "params": {"name": "b", "payload": "other"}, "sessionId": "S-ELSE"}))
            .await;
        let event = soon(events.recv()).await.unwrap();
        assert_eq!(event.binding_payload("b"), Some("p"));
        chromium
            .emit(
                json!({"method": "Target.detachedFromTarget", "params": {"sessionId": "S-TEAMS"}}),
            )
            .await;
        assert!(soon(events.recv()).await.is_none());
    }

    #[tokio::test]
    async fn a_tab_without_events_also_ends_when_its_session_detaches() {
        let (pipe, chromium) = FakeChromium::start(vec![("TEAMS", TEAMS)]);
        let (control, events) = soon(transport(&pipe).open(App::Teams, false))
            .await
            .unwrap()
            .unwrap();
        assert!(events.is_none());
        chromium
            .emit(
                json!({"method": "Target.detachedFromTarget", "params": {"sessionId": "S-TEAMS"}}),
            )
            .await;
        soon(async {
            while control.call("Runtime.evaluate", json!({})).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
    }

    #[tokio::test]
    async fn dropping_the_tab_detaches_its_session() {
        let (pipe, chromium) = FakeChromium::start(vec![("TEAMS", TEAMS)]);
        let opened = soon(transport(&pipe).open(App::Teams, false))
            .await
            .unwrap()
            .unwrap();
        drop(opened);
        soon(async {
            while chromium.saw("Target.detachFromTarget").is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert_eq!(
            chromium.saw("Target.detachFromTarget")[0]["params"]["sessionId"],
            "S-TEAMS"
        );
    }

    #[tokio::test]
    async fn a_closed_pipe_fails_the_tab_like_a_closed_socket() {
        let (pipe, chromium) = FakeChromium::start(vec![("TEAMS", TEAMS)]);
        let (control, events) = soon(transport(&pipe).open(App::Teams, true))
            .await
            .unwrap()
            .unwrap();
        drop(chromium);
        pipe.shutdown();
        soon(pipe.closed()).await;
        assert!(soon(events.unwrap().recv()).await.is_none());
        assert!(matches!(
            soon(control.call("Runtime.evaluate", json!({}))).await,
            Err(Error::Cdp(_))
        ));
    }

    #[tokio::test]
    async fn wake_navigates_a_parked_tab_back_and_reloads_a_running_one() {
        let (pipe, chromium) = FakeChromium::start(vec![("TEAMS", App::Teams.park_url(false))]);
        soon(transport(&pipe).wake(App::Teams)).await.unwrap();
        let navigate = chromium.saw("Page.navigate");
        assert_eq!(navigate.len(), 1);
        assert_eq!(navigate[0]["sessionId"], "S-TEAMS");
        assert!(App::Teams.is_app_url(navigate[0]["params"]["url"].as_str().unwrap()));

        let (pipe, chromium) = FakeChromium::start(vec![("TEAMS", TEAMS)]);
        soon(transport(&pipe).wake(App::Teams)).await.unwrap();
        assert_eq!(chromium.saw("Page.reload").len(), 1);
        assert!(chromium.saw("Page.navigate").is_empty());
    }

    #[tokio::test]
    async fn diagnose_and_check_read_the_pipe() {
        let (pipe, _chromium) = FakeChromium::start(vec![
            ("LOGIN", "https://login.microsoftonline.com/common/oauth2"),
            ("TEAMS", TEAMS),
        ]);
        let transport = transport(&pipe);
        soon(transport.check()).await.unwrap();
        let diagnosis = soon(transport.diagnose(&App::ALL)).await.unwrap();
        assert!(diagnosis.login_pending);
        assert!(diagnosis.app_tab_open);
    }

    #[tokio::test]
    async fn no_running_browser_is_no_browser() {
        let transport = PipeTransport::with_source(Arc::new(|| None));
        assert!(matches!(
            soon(transport.check()).await,
            Err(Error::NoBrowser { .. })
        ));
        assert!(matches!(
            soon(transport.open(App::Teams, false)).await,
            Err(Error::NoBrowser { .. })
        ));
    }
}
