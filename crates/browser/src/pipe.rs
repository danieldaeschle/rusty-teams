//! The DevTools protocol over `--remote-debugging-pipe`: Chromium reads commands from fd 3 and
//! writes answers and events to fd 4, each message one JSON text ended by a NUL byte. Only the
//! process that started the browser holds those descriptors, so no other program on the
//! computer can drive the signed-in Teams page, unlike a debugging port on loopback.
//!
//! One connection serves the whole browser. Tabs are reached through flat sessions
//! (`Target.attachToTarget` with `flatten`): a command carries the tab's `sessionId`, and the
//! events of that tab come back with it.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::error::BrowserError;

const EVENT_BUFFER: usize = 1024;
const READ_CHUNK: usize = 64 * 1024;
const CLOSED: &str = "the browser closed the debugging pipe";
/// The route key of [`PipeConnection::subscribe_browser`]; no `sessionId` starts with NUL.
const BROWSER_ROUTE: &str = "\0browser";
const DETACHED_MEMORY: usize = 64;

type Reply = oneshot::Sender<Result<Value, BrowserError>>;
type Routes = Arc<Mutex<RouteTable>>;

#[derive(Default)]
struct RouteTable {
    open: HashMap<String, mpsc::UnboundedSender<Value>>,
    /// Sessions that detached while nobody had subscribed yet, newest last.
    detached: VecDeque<String>,
}

impl RouteTable {
    fn detach(&mut self, session: &str) {
        if self.open.remove(session).is_none() {
            if self.detached.len() == DETACHED_MEMORY {
                self.detached.pop_front();
            }
            self.detached.push_back(session.to_owned());
        }
    }
}

struct Outgoing {
    frame: Value,
    reply: Reply,
}

/// The app's end of the debugging pipe. Cheap to clone; every clone shares the one pipe.
#[derive(Clone)]
pub struct PipeConnection {
    commands: mpsc::UnboundedSender<Outgoing>,
    next_id: Arc<AtomicU64>,
    routes: Routes,
    /// Kept only to hand out receivers: the pump owns the sender, so receivers end with the pipe.
    events: Arc<broadcast::Receiver<Value>>,
    closed: watch::Receiver<bool>,
    shutdown: Arc<tokio::sync::Notify>,
}

impl PipeConnection {
    /// Serves the protocol over `reader` (what the browser writes) and `writer` (what it reads).
    /// Needs a Tokio runtime: the pump runs as a task until either side closes.
    pub fn new<R, W>(reader: R, writer: W) -> PipeConnection
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (commands, receiver) = mpsc::unbounded_channel();
        let (events_sender, events) = broadcast::channel(EVENT_BUFFER);
        let (closed_sender, closed) = watch::channel(false);
        let routes = Routes::default();
        let shutdown = Arc::new(tokio::sync::Notify::new());
        tokio::spawn(pump(
            reader,
            writer,
            receiver,
            events_sender,
            routes.clone(),
            closed_sender,
            shutdown.clone(),
        ));
        PipeConnection {
            commands,
            next_id: Arc::new(AtomicU64::new(1)),
            routes,
            events: Arc::new(events),
            closed,
            shutdown,
        }
    }

    /// Closes the app's end of the pipe. Chromium quits when it reads the end of its command
    /// stream, so this stops a browser that ignores `Browser.close`, even one only reachable
    /// through `flatpak-spawn`.
    pub fn shutdown(&self) {
        self.shutdown.notify_one();
    }

    /// Sends `method` to the browser, or to the tab of `session` when given, and waits for its
    /// answer. Fails at once when the pipe is closed.
    pub async fn call(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Result<Value, BrowserError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let mut frame = Map::new();
        frame.insert("id".into(), json!(id));
        frame.insert("method".into(), Value::String(method.to_owned()));
        frame.insert("params".into(), params);
        if let Some(session) = session {
            frame.insert("sessionId".into(), Value::String(session.to_owned()));
        }
        let (reply, answer) = oneshot::channel();
        self.commands
            .send(Outgoing {
                frame: Value::Object(frame),
                reply,
            })
            .map_err(|_| BrowserError::Cdp(CLOSED.into()))?;
        answer
            .await
            .unwrap_or_else(|_| Err(BrowserError::Cdp(CLOSED.into())))
    }

    /// Events of the tab behind `session`, as `{method, params}`, until [`Self::forget_session`]
    /// or the pipe closes.
    pub fn subscribe_session(&self, session: &str) -> mpsc::UnboundedReceiver<Value> {
        let (sender, receiver) = mpsc::unbounded_channel();
        if *self.closed.borrow() {
            return receiver;
        }
        if let Ok(mut routes) = self.routes.lock() {
            if let Some(index) = routes.detached.iter().position(|gone| gone == session) {
                routes.detached.remove(index);
                return receiver;
            }
            routes.open.insert(session.to_owned(), sender);
        }
        // The pump marks the pipe closed before it clears the routes: a route added after that
        // is taken out again here.
        if *self.closed.borrow() {
            self.forget_session(session);
        }
        receiver
    }

    /// Every browser-level event (one without a `sessionId`), whole, until the pipe closes or a
    /// later call replaces this subscriber. Unlike [`Self::events`] it never drops an event, for a
    /// reader that must answer each one, such as paused requests.
    pub fn subscribe_browser(&self) -> mpsc::UnboundedReceiver<Value> {
        self.subscribe_session(BROWSER_ROUTE)
    }

    pub fn forget_browser(&self) {
        self.forget_session(BROWSER_ROUTE);
    }

    pub fn forget_session(&self, session: &str) {
        if let Ok(mut routes) = self.routes.lock() {
            routes.open.remove(session);
        }
    }

    /// Events no tab subscription took, browser-level ones included, from the moment of the call.
    pub fn events(&self) -> broadcast::Receiver<Value> {
        self.events.resubscribe()
    }

    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Returns once the pipe is closed: the browser quit, crashed or closed its end.
    pub async fn closed(&self) {
        let mut closed = self.closed.clone();
        let _ = closed.wait_for(|closed| *closed).await;
    }
}

/// The descriptor numbers Chromium's `--remote-debugging-pipe` reads commands from and writes
/// answers to.
#[cfg(unix)]
const BROWSER_READS: std::os::fd::RawFd = 3;
#[cfg(unix)]
const BROWSER_WRITES: std::os::fd::RawFd = 4;
/// Pipe ends move above this number first, so placing one on 3 or 4 cannot overwrite the other.
#[cfg(unix)]
const SCRATCH_FD: std::os::fd::RawFd = 10;

/// Spawns `command` with a fresh debugging pipe on fds 3 and 4 and returns the app's end.
/// Every other descriptor of the pipes is close-on-exec, so neither the browser's own children
/// nor any other program the app starts inherits them. Must run inside a Tokio runtime.
#[cfg(unix)]
pub(crate) fn spawn_with_pipe(
    command: &mut std::process::Command,
) -> std::io::Result<(std::process::Child, PipeConnection)> {
    use std::os::fd::{AsRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;

    tokio::runtime::Handle::try_current().map_err(std::io::Error::other)?;
    let (browser_reads, app_writes) = std::io::pipe()?;
    let (app_reads, browser_writes) = std::io::pipe()?;
    // Other pipes in this process must not leak into the browser child on exec.
    for fd in [
        browser_reads.as_raw_fd(),
        app_writes.as_raw_fd(),
        app_reads.as_raw_fd(),
        browser_writes.as_raw_fd(),
    ] {
        cvt(unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) })?;
    }
    let (commands_end, answers_end) = (browser_reads.as_raw_fd(), browser_writes.as_raw_fd());
    // SAFETY: the closure runs in the child between fork and exec and calls only `fcntl` and
    // `dup2`, which are async-signal-safe; it allocates nothing and touches no lock.
    unsafe {
        command.pre_exec(move || {
            let commands = cvt(libc::fcntl(commands_end, libc::F_DUPFD_CLOEXEC, SCRATCH_FD))?;
            let answers = cvt(libc::fcntl(answers_end, libc::F_DUPFD_CLOEXEC, SCRATCH_FD))?;
            cvt(libc::dup2(commands, BROWSER_READS))?;
            cvt(libc::dup2(answers, BROWSER_WRITES))?;
            #[cfg(target_os = "linux")]
            {
                // Keep stdio, the debugging pipe ends and Rust's exec-error pipe; make every
                // other inherited descriptor close-on-exec without closing it before exec.
                let marked = libc::close_range(
                    (BROWSER_WRITES + 1) as u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC as libc::c_int,
                );
                if marked != 0 {
                    let mut limits = libc::rlimit {
                        rlim_cur: 0,
                        rlim_max: 0,
                    };
                    let max_fd = if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limits) == 0 {
                        limits.rlim_cur.min(i32::MAX as libc::rlim_t) as libc::c_int
                    } else {
                        65_536
                    };
                    for fd in (BROWSER_WRITES + 1)..max_fd {
                        let flags = libc::fcntl(fd, libc::F_GETFD);
                        if flags >= 0 {
                            let _ = libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
                        }
                    }
                }
            }
            Ok(())
        });
    }
    let child = command.spawn()?;
    drop((browser_reads, browser_writes));
    let reader = tokio::net::unix::pipe::Receiver::from_owned_fd(OwnedFd::from(app_reads))?;
    let writer = tokio::net::unix::pipe::Sender::from_owned_fd(OwnedFd::from(app_writes))?;
    Ok((child, PipeConnection::new(reader, writer)))
}

#[cfg(unix)]
fn cvt(result: libc::c_int) -> std::io::Result<libc::c_int> {
    if result < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

async fn pump<R, W>(
    mut reader: R,
    mut writer: W,
    mut commands: mpsc::UnboundedReceiver<Outgoing>,
    events: broadcast::Sender<Value>,
    routes: Routes,
    closed: watch::Sender<bool>,
    shutdown: Arc<tokio::sync::Notify>,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut pending: HashMap<u64, Reply> = HashMap::new();
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = vec![0_u8; READ_CHUNK];
    loop {
        tokio::select! {
            () = shutdown.notified() => break,
            outgoing = commands.recv() => {
                let Some(Outgoing { frame, reply }) = outgoing else { break };
                let Some(id) = frame.get("id").and_then(Value::as_u64) else { continue };
                let mut bytes = frame.to_string().into_bytes();
                bytes.push(0);
                if writer.write_all(&bytes).await.is_err() || writer.flush().await.is_err() {
                    let _ = reply.send(Err(BrowserError::Cdp(CLOSED.into())));
                    break;
                }
                pending.insert(id, reply);
            }
            read = reader.read(&mut chunk) => {
                let count = match read {
                    Ok(0) | Err(_) => break,
                    Ok(count) => count,
                };
                buffer.extend_from_slice(&chunk[..count]);
                for frame in take_frames(&mut buffer) {
                    dispatch(frame, &mut pending, &events, &routes);
                }
            }
        }
    }
    let _ = closed.send(true);
    for (_, reply) in pending.drain() {
        let _ = reply.send(Err(BrowserError::Cdp(CLOSED.into())));
    }
    if let Ok(mut routes) = routes.lock() {
        routes.open.clear();
    }
}

/// The complete NUL-ended messages at the front of `buffer`, parsed; a partial message stays.
fn take_frames(buffer: &mut Vec<u8>) -> Vec<Value> {
    let mut frames = Vec::new();
    while let Some(end) = buffer.iter().position(|byte| *byte == 0) {
        let message: Vec<u8> = buffer.drain(..=end).collect();
        match serde_json::from_slice(&message[..end]) {
            Ok(frame) => frames.push(frame),
            Err(error) => log::warn!("devtools pipe: unreadable message: {error}"),
        }
    }
    frames
}

fn dispatch(
    frame: Value,
    pending: &mut HashMap<u64, Reply>,
    events: &broadcast::Sender<Value>,
    routes: &Routes,
) {
    if let Some(id) = frame.get("id").and_then(Value::as_u64) {
        if let Some(reply) = pending.remove(&id) {
            let _ = reply.send(answer_of(&frame));
        }
        return;
    }
    let Some(session) = frame.get("sessionId").and_then(Value::as_str) else {
        if frame.get("method").and_then(Value::as_str) == Some("Target.detachedFromTarget")
            && let Some(detached) = frame.pointer("/params/sessionId").and_then(Value::as_str)
            && let Ok(mut routes) = routes.lock()
        {
            // Dropping the route ends its subscriber, and a detach before the subscription is
            // remembered for it: a detach can never be missed.
            routes.detach(detached);
        }
        let browser = routes
            .lock()
            .ok()
            .and_then(|routes| routes.open.get(BROWSER_ROUTE).cloned());
        if let Some(browser) = browser {
            let _ = browser.send(frame.clone());
        }
        let _ = events.send(frame);
        return;
    };
    // A session nobody subscribed to (a one-off page call) has no reader for its events.
    let route = routes
        .lock()
        .ok()
        .and_then(|routes| routes.open.get(session).cloned());
    if let Some(route) = route {
        let event = json!({
            "method": frame.get("method").cloned().unwrap_or(Value::Null),
            "params": frame.get("params").cloned().unwrap_or(Value::Null),
        });
        let _ = route.send(event);
    }
}

fn answer_of(frame: &Value) -> Result<Value, BrowserError> {
    if let Some(error) = frame.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        return Err(BrowserError::Cdp(message.to_owned()));
    }
    Ok(frame.get("result").cloned().unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{DuplexStream, ReadHalf, WriteHalf};

    use super::*;

    /// The browser's side of an in-memory pipe.
    struct FakeBrowser {
        reader: ReadHalf<DuplexStream>,
        writer: WriteHalf<DuplexStream>,
        buffer: Vec<u8>,
    }

    impl FakeBrowser {
        async fn next_command(&mut self) -> Option<Value> {
            loop {
                if let Some(frame) = take_frames(&mut self.buffer).into_iter().next() {
                    return Some(frame);
                }
                let mut chunk = [0_u8; 4096];
                let count = self.reader.read(&mut chunk).await.ok()?;
                if count == 0 {
                    return None;
                }
                self.buffer.extend_from_slice(&chunk[..count]);
            }
        }

        async fn send_raw(&mut self, bytes: &[u8]) {
            self.writer.write_all(bytes).await.unwrap();
            self.writer.flush().await.unwrap();
        }

        async fn send(&mut self, frame: Value) {
            let mut bytes = frame.to_string().into_bytes();
            bytes.push(0);
            self.send_raw(&bytes).await;
        }
    }

    fn connected() -> (PipeConnection, FakeBrowser) {
        let (app, browser) = tokio::io::duplex(64 * 1024);
        let (app_reader, app_writer) = tokio::io::split(app);
        let (reader, writer) = tokio::io::split(browser);
        (
            PipeConnection::new(app_reader, app_writer),
            FakeBrowser {
                reader,
                writer,
                buffer: Vec::new(),
            },
        )
    }

    async fn soon<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(5), future)
            .await
            .expect("timed out")
    }

    #[test]
    fn frames_split_on_nul_and_keep_a_partial_rest() {
        let mut buffer = b"{\"id\":1}\0{\"id\":2}\0{\"id\"".to_vec();
        let frames = take_frames(&mut buffer);
        assert_eq!(frames, vec![json!({"id": 1}), json!({"id": 2})]);
        assert_eq!(buffer, b"{\"id\"");
        buffer.extend_from_slice(b":3}\0");
        assert_eq!(take_frames(&mut buffer), vec![json!({"id": 3})]);
        assert!(buffer.is_empty());
    }

    #[test]
    fn an_unreadable_frame_is_dropped_and_the_next_one_still_parses() {
        let mut buffer = b"not json\0{\"id\":4}\0".to_vec();
        assert_eq!(take_frames(&mut buffer), vec![json!({"id": 4})]);
    }

    #[tokio::test]
    async fn a_call_gets_the_answer_with_its_id() {
        let (pipe, mut browser) = connected();
        let call = tokio::spawn({
            let pipe = pipe.clone();
            async move {
                pipe.call("Browser.getVersion", json!({}), None)
                    .await
                    .unwrap()
            }
        });
        let command = soon(browser.next_command()).await.unwrap();
        assert_eq!(command["method"], "Browser.getVersion");
        assert!(command.get("sessionId").is_none());
        browser
            .send(json!({"id": command["id"], "result": {"product": "Chrome/150"}}))
            .await;
        assert_eq!(soon(call).await.unwrap(), json!({"product": "Chrome/150"}));
    }

    #[tokio::test]
    async fn answers_out_of_order_reach_their_own_callers() {
        let (pipe, mut browser) = connected();
        let first = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.call("A", json!({}), None).await.unwrap() }
        });
        let a = soon(browser.next_command()).await.unwrap();
        let second = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.call("B", json!({}), Some("s1")).await.unwrap() }
        });
        let b = soon(browser.next_command()).await.unwrap();
        assert_eq!(b["sessionId"], "s1");
        browser
            .send(json!({"id": b["id"], "result": {"name": "b"}}))
            .await;
        browser
            .send(json!({"id": a["id"], "result": {"name": "a"}}))
            .await;
        assert_eq!(soon(first).await.unwrap()["name"], "a");
        assert_eq!(soon(second).await.unwrap()["name"], "b");
    }

    #[tokio::test]
    async fn an_error_answer_becomes_a_devtools_error() {
        let (pipe, mut browser) = connected();
        let call = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.call("Nope", json!({}), None).await }
        });
        let command = soon(browser.next_command()).await.unwrap();
        browser
            .send(json!({"id": command["id"], "error": {"code": -32601, "message": "'Nope' wasn't found"}}))
            .await;
        match soon(call).await.unwrap() {
            Err(BrowserError::Cdp(message)) => assert!(message.contains("wasn't found")),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_frame_split_across_writes_is_read_whole() {
        let (pipe, mut browser) = connected();
        let call = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.call("A", json!({}), None).await.unwrap() }
        });
        let command = soon(browser.next_command()).await.unwrap();
        let text =
            json!({"id": command["id"], "result": {"value": "x".repeat(200_000)}}).to_string();
        let (head, tail) = text.as_bytes().split_at(70_000);
        browser.send_raw(head).await;
        browser.send_raw(tail).await;
        browser.send_raw(b"\0").await;
        assert_eq!(
            soon(call).await.unwrap()["value"].as_str().unwrap().len(),
            200_000
        );
    }

    #[tokio::test]
    async fn session_events_go_to_their_subscriber_and_others_to_the_broadcast() {
        let (pipe, mut browser) = connected();
        let mut tab = pipe.subscribe_session("s1");
        let mut rest = pipe.events();
        browser
            .send(json!({"method": "Runtime.bindingCalled", "params": {"name": "x"}, "sessionId": "s1"}))
            .await;
        browser
            .send(json!({"method": "Target.targetCreated", "params": {"targetInfo": {}}}))
            .await;
        browser
            .send(json!({"method": "Page.loadEventFired", "params": {}, "sessionId": "unknown"}))
            .await;
        assert_eq!(
            soon(tab.recv()).await.unwrap(),
            json!({"method": "Runtime.bindingCalled", "params": {"name": "x"}})
        );
        assert_eq!(
            soon(rest.recv()).await.unwrap()["method"],
            "Target.targetCreated"
        );
        // The unsubscribed session's event reaches nobody: the next broadcast is the marker.
        browser
            .send(json!({"method": "Target.targetInfoChanged", "params": {}}))
            .await;
        assert_eq!(
            soon(rest.recv()).await.unwrap()["method"],
            "Target.targetInfoChanged"
        );
    }

    #[tokio::test]
    async fn a_detach_ends_the_session_subscription_even_past_a_full_broadcast() {
        let (pipe, mut browser) = connected();
        let mut tab = pipe.subscribe_session("s1");
        let _unread = pipe.events();
        for index in 0..(EVENT_BUFFER + 10) {
            browser
                .send(json!({"method": "Target.targetInfoChanged", "params": {"n": index}}))
                .await;
        }
        browser
            .send(json!({"method": "Target.detachedFromTarget", "params": {"sessionId": "s1"}}))
            .await;
        assert!(soon(tab.recv()).await.is_none());
    }

    #[tokio::test]
    async fn a_detach_before_the_subscription_ends_it_at_once() {
        let (pipe, mut browser) = connected();
        let mut probe = pipe.subscribe_browser();
        browser
            .send(json!({"method": "Target.detachedFromTarget", "params": {"sessionId": "s1"}}))
            .await;
        soon(probe.recv()).await.unwrap();
        let mut tab = pipe.subscribe_session("s1");
        assert!(soon(tab.recv()).await.is_none());
    }

    #[tokio::test]
    async fn the_browser_subscriber_gets_every_browser_event_whole() {
        let (pipe, mut browser) = connected();
        let mut paused = pipe.subscribe_browser();
        for index in 0..3 {
            browser
                .send(json!({"method": "Fetch.requestPaused", "params": {"requestId": index}}))
                .await;
        }
        browser
            .send(json!({"method": "Page.loadEventFired", "params": {}, "sessionId": "s1"}))
            .await;
        for index in 0..3 {
            let event = soon(paused.recv()).await.unwrap();
            assert_eq!(event["method"], "Fetch.requestPaused");
            assert_eq!(event["params"]["requestId"], index);
        }
        pipe.forget_browser();
        assert!(soon(paused.recv()).await.is_none());
    }

    #[tokio::test]
    async fn a_forgotten_session_stops_getting_events() {
        let (pipe, mut browser) = connected();
        let mut tab = pipe.subscribe_session("s1");
        pipe.forget_session("s1");
        browser
            .send(json!({"method": "Page.loadEventFired", "params": {}, "sessionId": "s1"}))
            .await;
        assert!(soon(tab.recv()).await.is_none());
    }

    #[cfg(unix)]
    fn stand_in(script: &str) -> std::process::Command {
        let mut command = std::process::Command::new("sh");
        command
            .args(["-c", script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null());
        command
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_spawned_child_reads_fd_3_and_writes_fd_4() {
        // `cat` echoes each command back; a frame with an id and no error reads as an empty answer.
        let (mut child, pipe) = spawn_with_pipe(&mut stand_in("exec cat <&3 >&4")).unwrap();
        assert_eq!(
            soon(pipe.call("Browser.getVersion", json!({}), None))
                .await
                .unwrap(),
            Value::Null
        );
        child.kill().unwrap();
        child.wait().unwrap();
        soon(pipe.closed()).await;
    }

    /// Looks only at the descriptors of the two pipes, not at how many the child has: tests run
    /// in parallel, and the child also inherits whatever the test process holds open without
    /// close-on-exec at the moment of the fork.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn only_descriptors_3_and_4_of_the_child_are_ends_of_the_pipes() {
        let mut command =
            stand_in(r#"for fd in /proc/$$/fd/*; do echo "${fd##*/} $(readlink "$fd")"; done"#);
        command.stdout(std::process::Stdio::piped());
        let (child, _pipe) = spawn_with_pipe(&mut command).unwrap();
        let listing = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
        assert_eq!(pipe_holders(&listing), [3, 4], "{listing}");
    }

    /// The descriptors in a `<number> <target>` listing that are an end of the pipes on 3 and 4;
    /// none when 3 and 4 are not two different pipes.
    #[cfg(target_os = "linux")]
    fn pipe_holders(listing: &str) -> Vec<u32> {
        let descriptors: Vec<(u32, &str)> = listing
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter_map(|(fd, target)| Some((fd.parse().ok()?, target)))
            .collect();
        let pipes: Vec<&str> = descriptors
            .iter()
            .filter(|(fd, target)| matches!(fd, 3 | 4) && target.starts_with("pipe:"))
            .map(|(_, target)| *target)
            .collect();
        if pipes.len() != 2 || pipes[0] == pipes[1] {
            return Vec::new();
        }
        let mut holders: Vec<u32> = descriptors
            .iter()
            .filter(|(_, target)| pipes.contains(target))
            .map(|(fd, _)| *fd)
            .collect();
        holders.sort_unstable();
        holders
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_leaked_pipe_end_is_found_and_an_unrelated_descriptor_is_not() {
        let clean = "0 /dev/null\n1 pipe:[7]\n2 /dev/pts/0\n3 pipe:[11]\n4 pipe:[12]\n";
        assert_eq!(pipe_holders(clean), [3, 4]);
        let unrelated = format!("{clean}142 socket:[90]\n145 pipe:[13]\n");
        assert_eq!(pipe_holders(&unrelated), [3, 4]);
        let leaked = format!("10 pipe:[11]\n{clean}57 pipe:[12]\n");
        assert_eq!(pipe_holders(&leaked), [3, 4, 10, 57]);
        let nothing: [u32; 0] = [];
        assert_eq!(
            pipe_holders("0 /dev/null\n3 /dev/null\n4 pipe:[12]\n"),
            nothing
        );
        assert_eq!(pipe_holders("3 pipe:[11]\n4 pipe:[11]\n"), nothing);
    }

    /// Against a real Chromium: `TEAMS_TEST_CHROME=/path/to/chrome cargo test -p browser
    /// real_chromium -- --ignored`. A throwaway profile on `about:blank`; nothing is fetched.
    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "needs a Chromium binary in TEAMS_TEST_CHROME"]
    async fn real_chromium_answers_over_the_pipe_and_quits_when_it_closes() {
        let chrome = std::env::var("TEAMS_TEST_CHROME").expect("TEAMS_TEST_CHROME");
        let profile = tempfile::tempdir().unwrap();
        let mut command = std::process::Command::new(chrome);
        command
            .args([
                "--headless=new",
                "--remote-debugging-pipe",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-networking",
                "--disable-component-update",
                "--disable-sync",
            ])
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .arg("about:blank")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let (mut child, pipe) = spawn_with_pipe(&mut command).unwrap();
        let version = tokio::time::timeout(
            Duration::from_secs(20),
            pipe.call("Browser.getVersion", json!({}), None),
        )
        .await
        .expect("no answer over the pipe")
        .unwrap();
        assert!(version["product"].as_str().unwrap().contains('/'));
        let targets = soon(pipe.call("Target.getTargets", json!({}), None))
            .await
            .unwrap();
        let page = targets["targetInfos"]
            .as_array()
            .unwrap()
            .iter()
            .find(|target| target["type"] == "page")
            .expect("a page target")["targetId"]
            .clone();
        let attached = soon(pipe.call(
            "Target.attachToTarget",
            json!({"targetId": page, "flatten": true}),
            None,
        ))
        .await
        .unwrap();
        let session = attached["sessionId"].as_str().unwrap().to_owned();
        let evaluated = soon(pipe.call(
            "Runtime.evaluate",
            json!({"expression": "6 * 7", "returnByValue": true}),
            Some(&session),
        ))
        .await
        .unwrap();
        assert_eq!(evaluated["result"]["value"], 42);
        drop(pipe);
        let quit = tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            while std::time::Instant::now() < deadline {
                if child.try_wait().unwrap().is_some() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.kill();
            false
        });
        assert!(
            quit.await.unwrap(),
            "Chromium kept running after the app closed its end of the pipe"
        );
    }

    #[tokio::test]
    async fn shutdown_closes_the_app_end_so_the_browser_reads_its_end() {
        let (pipe, mut browser) = connected();
        pipe.shutdown();
        soon(pipe.closed()).await;
        assert!(soon(browser.next_command()).await.is_none());
    }

    #[tokio::test]
    async fn a_closed_pipe_fails_waiting_and_later_calls_and_ends_subscriptions() {
        let (pipe, mut browser) = connected();
        let mut tab = pipe.subscribe_session("s1");
        let waiting = tokio::spawn({
            let pipe = pipe.clone();
            async move { pipe.call("A", json!({}), None).await }
        });
        soon(browser.next_command()).await.unwrap();
        drop(browser);
        assert!(matches!(
            soon(waiting).await.unwrap(),
            Err(BrowserError::Cdp(_))
        ));
        soon(pipe.closed()).await;
        assert!(pipe.is_closed());
        assert!(soon(tab.recv()).await.is_none());
        assert!(matches!(
            soon(pipe.call("B", json!({}), None)).await,
            Err(BrowserError::Cdp(_))
        ));
        assert!(soon(pipe.subscribe_session("s2").recv()).await.is_none());
    }
}
