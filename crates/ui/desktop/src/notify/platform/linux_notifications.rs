use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use futures_util::{FutureExt, StreamExt};
use zbus::Connection;
use zbus::zvariant::{OwnedValue, Value};

use crate::notify::wake::Waker;
use app_base::linux_desktop::DESKTOP_ID;

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const INTERFACE: &str = "org.freedesktop.Notifications";

const STARTUP_TIMEOUT: Duration = Duration::from_secs(3);

static MISSING_DAEMON_LOGGED: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusNotification {
    pub logical_key: String,
    pub message_count: Option<u32>,
    pub replace_key: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<(String, String)>,
    pub timeout_ms: i32,
    pub urgency: u8,
    pub category: String,
    pub image: Option<NotificationImage>,
    /// Ask the desktop notification daemon to stay silent (true when Teams plays its own sound
    /// or the notification is muted/throttled).
    pub suppress_sound: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationEvent {
    Action {
        logical_key: String,
        action_id: String,
    },
    Reply {
        logical_key: String,
        text: String,
    },
    Closed {
        logical_key: String,
        reason: u32,
    },
}

enum Command {
    Sync {
        visible: Vec<BusNotification>,
        close: Vec<String>,
        withdraw: Vec<String>,
        clear_history: bool,
    },
    Shutdown,
}

struct Published {
    dbus_id: u32,
    logical_key: String,
    fingerprint: u64,
}

/// Notifications that left the app's toast stack but stay in the desktop's history (ADR 0015),
/// one per replace key. Remembered so a later notification for the same conversation replaces
/// the old entry, and so the entry can be withdrawn once the conversation is read.
#[derive(Default)]
struct History {
    by_replace: HashMap<String, u32>,
    logical_keys: HashMap<u32, String>,
    /// Replace keys, oldest first, to drop the oldest beyond [`HISTORY_LIMIT`].
    order: std::collections::VecDeque<String>,
}

/// Desktops trim their own history long before this; the oldest ids are no use by then.
const HISTORY_LIMIT: usize = 200;
/// `NotificationClosed` reason: the notification expired. KDE sends it when the popup times out
/// but keeps the entry in its history, so the id must be kept.
const CLOSED_EXPIRED: u32 = 1;

impl History {
    fn keep(&mut self, replace_key: String, dbus_id: u32, logical_key: String) {
        // Only a conversation's entry can be withdrawn; `conversation:` alone is a status toast
        // for someone without a 1:1 chat.
        if !replace_key
            .strip_prefix("conversation:")
            .is_some_and(|conversation_id| !conversation_id.is_empty())
        {
            return;
        }
        self.order.retain(|kept| *kept != replace_key);
        self.order.push_back(replace_key.clone());
        if let Some(previous) = self.by_replace.insert(replace_key, dbus_id) {
            self.logical_keys.remove(&previous);
        }
        self.logical_keys.insert(dbus_id, logical_key);
        while self.order.len() > HISTORY_LIMIT {
            if let Some(oldest) = self.order.pop_front()
                && let Some(dbus_id) = self.by_replace.remove(&oldest)
            {
                self.logical_keys.remove(&dbus_id);
            }
        }
    }

    fn get(&self, replace_key: &str) -> Option<u32> {
        self.by_replace.get(replace_key).copied()
    }

    fn logical_key(&self, dbus_id: u32) -> Option<&String> {
        self.logical_keys.get(&dbus_id)
    }

    /// Oldest first.
    fn entries(&self) -> Vec<(String, u32)> {
        self.order
            .iter()
            .filter_map(|key| Some((key.clone(), *self.by_replace.get(key)?)))
            .collect()
    }

    /// Sends an entry to the back, so one the desktop keeps failing on does not starve the rest.
    fn defer(&mut self, replace_key: &str) {
        if self.by_replace.contains_key(replace_key) {
            self.order.retain(|kept| kept != replace_key);
            self.order.push_back(replace_key.to_owned());
        }
    }

    /// Keeps the id for a retry but stops the entry from acting for its conversation: one the
    /// desktop would not close was withdrawn or muted on purpose, so a click on it does nothing.
    fn unroute(&mut self, replace_key: &str) {
        if let Some(dbus_id) = self.by_replace.get(replace_key) {
            self.logical_keys.remove(dbus_id);
        }
    }

    fn unroute_all(&mut self) {
        self.logical_keys.clear();
    }

    fn take(&mut self, replace_key: &str) -> Option<u32> {
        self.order.retain(|kept| kept != replace_key);
        let dbus_id = self.by_replace.remove(replace_key)?;
        self.logical_keys.remove(&dbus_id);
        Some(dbus_id)
    }

    /// The desktop closed the notification itself (the user dismissed it, or cleared the list).
    fn forget(&mut self, dbus_id: u32, reason: u32) {
        if reason == CLOSED_EXPIRED {
            return;
        }
        self.by_replace.retain(|_, kept| *kept != dbus_id);
        self.logical_keys.remove(&dbus_id);
        let by_replace = &self.by_replace;
        self.order.retain(|kept| by_replace.contains_key(kept));
    }
}

pub struct DesktopNotifications {
    commands: Sender<Command>,
    events: Mutex<Receiver<NotificationEvent>>,
    startup: Mutex<Option<Startup>>,
    worker_gone: AtomicBool,
    supports_actions: AtomicBool,
}

struct Startup {
    ready: Receiver<Result<Capabilities, String>>,
    since: Instant,
}

struct Capabilities {
    supports_actions: bool,
}

fn capabilities_support_actions(caps: &[String]) -> bool {
    caps.iter().any(|cap| cap == "actions")
}

impl DesktopNotifications {
    /// Clicks, replies and closes wake `waker`'s loop, which then polls them.
    pub fn start(waker: Waker) -> Option<Self> {
        let (command_tx, command_rx) = channel();
        let (event_tx, event_rx) = channel();
        let (ready_tx, ready_rx) = channel();
        thread::Builder::new()
            .name("linux-notifications".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = ready_tx.send(Err(error.to_string()));
                        waker.wake();
                        return;
                    }
                };
                runtime.block_on(worker(command_rx, event_tx, ready_tx, waker));
            })
            .ok()?;
        Some(Self {
            commands: command_tx,
            events: Mutex::new(event_rx),
            startup: Mutex::new(Some(Startup {
                ready: ready_rx,
                since: Instant::now(),
            })),
            worker_gone: AtomicBool::new(false),
            supports_actions: AtomicBool::new(false),
        })
    }

    /// Without a notification daemon the caller falls back to its own toast windows.
    pub fn failed(&self) -> bool {
        if self.worker_gone.load(Ordering::Relaxed) {
            log_missing_once("notification worker stopped");
            return true;
        }
        let Ok(mut startup) = self.startup.lock() else {
            return true;
        };
        let Some(pending) = startup.as_ref() else {
            return false;
        };
        let error = match pending.ready.try_recv() {
            Ok(Ok(caps)) => {
                self.supports_actions
                    .store(caps.supports_actions, Ordering::Relaxed);
                *startup = None;
                return false;
            }
            Err(TryRecvError::Empty) if pending.since.elapsed() < STARTUP_TIMEOUT => return false,
            Ok(Err(error)) => error,
            Err(TryRecvError::Empty) => "notification daemon did not answer".to_owned(),
            Err(TryRecvError::Disconnected) => "notification worker did not start".to_owned(),
        };
        log_missing_once(&error);
        true
    }

    /// Whether a notification daemon has answered, so it can be left to play the sound.
    pub fn connected(&self) -> bool {
        !self.failed() && self.startup.lock().is_ok_and(|startup| startup.is_none())
    }

    /// Whether the connected notification daemon advertises `actions`, so incoming call and
    /// meeting desktop notifications can carry Accept/Decline/Join/Snooze buttons on their own.
    pub fn supports_actions(&self) -> bool {
        if self.failed() {
            return false;
        }
        self.supports_actions.load(Ordering::Relaxed)
    }

    /// Publishes `visible`, closes the notifications with the logical keys in `close`, and
    /// withdraws from the desktop's history the notifications with the replace keys in `withdraw`,
    /// or all of them when `clear_history` is set.
    pub fn sync(
        &self,
        visible: Vec<BusNotification>,
        close: Vec<String>,
        withdraw: Vec<String>,
        clear_history: bool,
    ) {
        if self
            .commands
            .send(Command::Sync {
                visible,
                close,
                withdraw,
                clear_history,
            })
            .is_err()
        {
            self.worker_gone.store(true, Ordering::Relaxed);
        }
    }

    pub fn poll(&self) -> Vec<NotificationEvent> {
        let Ok(receiver) = self.events.lock() else {
            return Vec::new();
        };
        let mut events = Vec::new();
        loop {
            match receiver.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        events
    }
}

impl Drop for DesktopNotifications {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Shutdown);
    }
}

fn log_missing_once(detail: &str) {
    if MISSING_DAEMON_LOGGED
        .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        log::warn!("desktop notifications unavailable: {detail}");
    }
}

fn fingerprint(note: &BusNotification) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    note.logical_key.hash(&mut hasher);
    note.replace_key.hash(&mut hasher);
    note.summary.hash(&mut hasher);
    note.body.hash(&mut hasher);
    note.actions.hash(&mut hasher);
    note.timeout_ms.hash(&mut hasher);
    note.urgency.hash(&mut hasher);
    note.category.hash(&mut hasher);
    // Some desktops show a replacement as a fresh banner. Include a cached
    // avatar on delivery, but don't resend a message just because it loaded.
    if let Some(count) = note.message_count {
        // Bundled messages can have identical text when previews are off.
        count.hash(&mut hasher);
    } else {
        note.image
            .as_ref()
            .map(|image| (image.width, image.height, image.rgba.len()))
            .hash(&mut hasher);
    }
    hasher.finish()
}

/// Coalesces queued `Command::Sync` snapshots without dropping an unsuppressed OS alert sound
/// from an earlier update for the same toast within the 40ms debounce window.
fn merge_sync_visible(
    previous: &[BusNotification],
    mut latest: Vec<BusNotification>,
) -> Vec<BusNotification> {
    let unsuppressed: std::collections::HashSet<&str> = previous
        .iter()
        .filter(|note| !note.suppress_sound)
        .map(|note| note.logical_key.as_str())
        .collect();
    if !unsuppressed.is_empty() {
        for note in &mut latest {
            if unsuppressed.contains(note.logical_key.as_str()) {
                note.suppress_sound = false;
            }
        }
    }
    latest
}

async fn worker(
    commands: Receiver<Command>,
    events: Sender<NotificationEvent>,
    ready: Sender<Result<Capabilities, String>>,
    waker: Waker,
) {
    let connection = match Connection::session().await {
        Ok(connection) => connection,
        Err(error) => {
            let _ = ready.send(Err(error.to_string()));
            waker.wake();
            return;
        }
    };
    let caps = match get_capabilities(&connection).await {
        Ok(caps) => caps,
        Err(error) => {
            let _ = ready.send(Err(error));
            waker.wake();
            return;
        }
    };
    let _ = ready.send(Ok(Capabilities {
        supports_actions: capabilities_support_actions(&caps),
    }));
    waker.wake();

    let mut by_replace: HashMap<String, Published> = HashMap::new();
    let mut by_dbus: HashMap<u32, String> = HashMap::new();
    let mut history = History::default();
    let mut pending_sound: std::collections::HashSet<String> = std::collections::HashSet::new();
    let supports_inline_reply = caps.iter().any(|cap| cap == "inline-reply");
    let supports_body_markup = caps.iter().any(|cap| cap == "body-markup");

    let mut action_stream = match receive_signal(&connection, "ActionInvoked").await {
        Ok(stream) => stream,
        Err(error) => {
            log::warn!("notifications ActionInvoked stream failed: {error}");
            return;
        }
    };
    let mut replied_stream = receive_signal(&connection, "NotificationReplied")
        .await
        .ok();
    let mut closed_stream = receive_signal(&connection, "NotificationClosed").await.ok();

    loop {
        tokio::select! {
            biased;
            message = action_stream.next() => {
                let Some(message) = message else { break };
                if let Ok(message) = message
                    && let Some(event) = parse_action_invoked(&message, &by_dbus, &history)
                {
                    let _ = events.send(event);
                    waker.wake();
                }
            }
            message = async {
                match replied_stream.as_mut() {
                    Some(stream) => stream.next().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(Ok(message)) = message
                    && let Some(event) = parse_replied(&message, &by_dbus, &history)
                {
                    let _ = events.send(event);
                    waker.wake();
                }
            }
            message = async {
                match closed_stream.as_mut() {
                    Some(stream) => stream.next().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(Ok(message)) = message {
                    handle_closed(&message, &by_dbus, &mut history, &events, &waker);
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(40)) => {
                let mut latest: Option<Vec<BusNotification>> = None;
                let mut close = Vec::new();
                let mut withdraw = Vec::new();
                let mut clear_history = false;
                loop {
                    match commands.try_recv() {
                        Ok(Command::Shutdown) | Err(TryRecvError::Disconnected) => return,
                        Err(TryRecvError::Empty) => break,
                        Ok(Command::Sync { visible, close: closing, withdraw: withdrawing, clear_history: clear }) => {
                            close.extend(closing);
                            withdraw.extend(withdrawing);
                            clear_history |= clear;
                            latest = Some(match latest {
                                Some(previous) => merge_sync_visible(&previous, visible),
                                None => visible,
                            });
                        }
                    }
                }
                if let Some(visible) = latest {
                    apply_sync(
                        &connection,
                        Tables {
                            by_replace: &mut by_replace,
                            by_dbus: &mut by_dbus,
                            history: &mut history,
                            pending_sound: &mut pending_sound,
                        },
                        Signals {
                            closed: &mut closed_stream,
                            events: &events,
                            waker: &waker,
                        },
                        visible,
                        close,
                        withdraw,
                        clear_history,
                        supports_inline_reply,
                        supports_body_markup,
                    )
                    .await;
                }
            }
        }
    }
}

struct Tables<'a> {
    by_replace: &'a mut HashMap<String, Published>,
    by_dbus: &'a mut HashMap<u32, String>,
    history: &'a mut History,
    pending_sound: &'a mut std::collections::HashSet<String>,
}

/// What `apply_sync` must keep reading while it closes notifications.
struct Signals<'a> {
    closed: &'a mut Option<zbus::MessageStream>,
    events: &'a Sender<NotificationEvent>,
    waker: &'a Waker,
}

fn handle_closed(
    message: &zbus::Message,
    by_dbus: &HashMap<u32, String>,
    history: &mut History,
    events: &Sender<NotificationEvent>,
    waker: &Waker,
) {
    if let Ok((dbus_id, reason)) = message.body().deserialize::<(u32, u32)>() {
        history.forget(dbus_id, reason);
    }
    if let Some(event) = parse_closed(message, by_dbus) {
        let _ = events.send(event);
        waker.wake();
    }
}

/// Every close makes the desktop send `NotificationClosed`. The stream stops reading the
/// socket once 32 of them are queued, which would leave the next close without its reply.
fn drain_closed(signals: &mut Signals<'_>, by_dbus: &HashMap<u32, String>, history: &mut History) {
    let Some(stream) = signals.closed.as_mut() else {
        return;
    };
    while let Some(Some(Ok(message))) = stream.next().now_or_never() {
        handle_closed(&message, by_dbus, history, signals.events, signals.waker);
    }
}

async fn apply_sync(
    connection: &Connection,
    tables: Tables<'_>,
    mut signals: Signals<'_>,
    visible: Vec<BusNotification>,
    close: Vec<String>,
    withdraw: Vec<String>,
    clear_history: bool,
    supports_inline_reply: bool,
    supports_body_markup: bool,
) {
    let Tables {
        by_replace,
        by_dbus,
        history,
        pending_sound,
    } = tables;
    for logical in close {
        pending_sound.remove(&logical);
        if let Some((replace_key, dbus_id)) = by_replace
            .iter()
            .find(|(_, published)| published.logical_key == logical)
            .map(|(key, published)| (key.clone(), published.dbus_id))
        {
            drain_closed(&mut signals, by_dbus, history);
            let _ = close_notification(connection, dbus_id).await;
            by_dbus.remove(&dbus_id);
            by_replace.remove(&replace_key);
        }
    }
    let visible_keys: std::collections::HashSet<_> = visible
        .iter()
        .map(|note| note.replace_key.clone())
        .collect();
    let visible_logical: std::collections::HashSet<_> = visible
        .iter()
        .map(|note| note.logical_key.clone())
        .collect();
    pending_sound.retain(|logical| visible_logical.contains(logical));
    by_replace.retain(|key, published| {
        if visible_keys.contains(key) {
            true
        } else {
            by_dbus.remove(&published.dbus_id);
            history.keep(
                key.clone(),
                published.dbus_id,
                published.logical_key.clone(),
            );
            false
        }
    });
    if clear_history {
        // An id the desktop failed to close stays, so turning the switch on again retries it.
        // A desktop that fails twice in a row is not answering: stop so it cannot hold the worker.
        history.unroute_all();
        let mut failed_in_a_row = 0;
        let deadline = Instant::now() + CLEAR_BUDGET;
        for (replace_key, dbus_id) in history.entries() {
            drain_closed(&mut signals, by_dbus, history);
            if history.get(&replace_key) != Some(dbus_id) {
                continue;
            }
            if Instant::now() >= deadline {
                break;
            }
            if close_notification(connection, dbus_id).await.is_ok() {
                history.take(&replace_key);
                failed_in_a_row = 0;
            } else {
                history.defer(&replace_key);
                failed_in_a_row += 1;
                if failed_in_a_row == CLEAR_GIVE_UP {
                    break;
                }
            }
        }
    }
    for replace_key in withdraw {
        drain_closed(&mut signals, by_dbus, history);
        if let Some(dbus_id) = history.get(&replace_key) {
            if close_notification(connection, dbus_id).await.is_ok() {
                history.take(&replace_key);
            } else {
                history.unroute(&replace_key);
            }
        }
    }
    for mut note in visible {
        if !note.suppress_sound {
            pending_sound.insert(note.logical_key.clone());
        } else if pending_sound.contains(&note.logical_key) {
            note.suppress_sound = false;
        }
        let print = fingerprint(&note);
        if let Some(existing) = by_replace.get(&note.replace_key)
            && existing.fingerprint == print
            && existing.logical_key == note.logical_key
        {
            pending_sound.remove(&note.logical_key);
            continue;
        }
        let live = by_replace
            .get(&note.replace_key)
            .map(|published| published.dbus_id);
        let kept = live
            .is_none()
            .then(|| history.get(&note.replace_key))
            .flatten();
        let replaces = live.or(kept).unwrap_or(0);
        match notify(
            connection,
            &note,
            replaces,
            supports_inline_reply,
            supports_body_markup,
        )
        .await
        {
            Ok(dbus_id) => {
                pending_sound.remove(&note.logical_key);
                if kept.is_some() {
                    history.take(&note.replace_key);
                }
                if let Some(previous) = by_replace.insert(
                    note.replace_key.clone(),
                    Published {
                        dbus_id,
                        logical_key: note.logical_key.clone(),
                        fingerprint: print,
                    },
                ) {
                    by_dbus.remove(&previous.dbus_id);
                }
                by_dbus.insert(dbus_id, note.logical_key);
            }
            Err(error) => log::warn!("Notify failed: {error}"),
        }
    }
}

async fn get_capabilities(connection: &Connection) -> Result<Vec<String>, String> {
    let reply = connection
        .call_method(Some(SERVICE), PATH, Some(INTERFACE), "GetCapabilities", &())
        .await
        .map_err(|error| error.to_string())?;
    reply
        .body()
        .deserialize()
        .map_err(|error| error.to_string())
}

/// A desktop that never answers must not stall the worker, so a close gives up after this.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Clearing the history stops after this many failed closes in a row.
const CLEAR_GIVE_UP: u32 = 2;

/// Clearing the history stops once this long has passed, however the closes went. What is left
/// stays retained, so turning the switch on again picks it up.
const CLEAR_BUDGET: Duration = Duration::from_secs(10);

async fn close_notification(connection: &Connection, id: u32) -> Result<(), String> {
    let call = connection.call_method(
        Some(SERVICE),
        PATH,
        Some(INTERFACE),
        "CloseNotification",
        &id,
    );
    tokio::time::timeout(CLOSE_TIMEOUT, call)
        .await
        .map_err(|_| "CloseNotification timed out".to_string())?
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn notification_hints<'a>(note: &'a BusNotification) -> HashMap<&'a str, Value<'a>> {
    let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
    hints.insert("urgency", Value::U8(note.urgency));
    hints.insert("category", Value::Str(note.category.as_str().into()));
    hints.insert("desktop-entry", Value::Str(DESKTOP_ID.into()));
    if note.suppress_sound {
        hints.insert("suppress-sound", Value::Bool(true));
    }

    if let Some(image) = &note.image {
        let rowstride = image.width * 4;
        let value = Value::from((
            image.width as i32,
            image.height as i32,
            rowstride as i32,
            true,
            8_i32,
            4_i32,
            image.rgba.clone(),
        ));
        hints.insert("image-data", value);
    }
    hints
}

async fn notify(
    connection: &Connection,
    note: &BusNotification,
    replaces_id: u32,
    supports_inline_reply: bool,
    supports_body_markup: bool,
) -> Result<u32, String> {
    let mut actions: Vec<String> = Vec::new();
    actions.push("default".into());
    actions.push(String::new());
    for (id, label) in &note.actions {
        let id = if id == "inline-reply" && !supports_inline_reply {
            "reply-open"
        } else {
            id.as_str()
        };
        actions.push(id.to_owned());
        actions.push(label.clone());
    }
    let action_refs: Vec<&str> = actions.iter().map(String::as_str).collect();

    let hints = notification_hints(note);

    let reply = connection
        .call_method(
            Some(SERVICE),
            PATH,
            Some(INTERFACE),
            "Notify",
            &(
                &*app_base::app_name(),
                replaces_id,
                "",
                note.summary.as_str(),
                notification_body(&note.body, supports_body_markup),
                action_refs,
                hints,
                note.timeout_ms,
            ),
        )
        .await
        .map_err(|error| error.to_string())?;
    reply
        .body()
        .deserialize()
        .map_err(|error| error.to_string())
}

fn notification_body(text: &str, supports_markup: bool) -> std::borrow::Cow<'_, str> {
    if supports_markup {
        escape_markup(text).into()
    } else {
        text.into()
    }
}

fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod markup_tests {
    #[test]
    fn notification_text_cannot_inject_links() {
        assert_eq!(
            super::notification_body("A&B <plain>", false),
            "A&B <plain>"
        );
        assert_eq!(
            super::notification_body("A&B <plain>", true),
            "A&amp;B &lt;plain&gt;"
        );
        assert_eq!(
            super::escape_markup("<a href=\"x\">A&B</a>"),
            "&lt;a href=\"x\"&gt;A&amp;B&lt;/a&gt;"
        );
    }
}

async fn receive_signal(
    connection: &Connection,
    member: &str,
) -> Result<zbus::MessageStream, String> {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(INTERFACE)
        .map_err(|error| error.to_string())?
        .member(member)
        .map_err(|error| error.to_string())?
        .path(PATH)
        .map_err(|error| error.to_string())?
        .build();
    zbus::MessageStream::for_match_rule(rule, connection, Some(32))
        .await
        .map_err(|error| error.to_string())
}

fn parse_action_invoked(
    message: &zbus::Message,
    by_dbus: &HashMap<u32, String>,
    history: &History,
) -> Option<NotificationEvent> {
    let (id, action_key): (u32, String) = message.body().deserialize().ok()?;
    let logical_key = by_dbus.get(&id).or(history.logical_key(id))?.clone();
    if action_key == "inline-reply" {
        return None;
    }
    Some(NotificationEvent::Action {
        logical_key,
        action_id: if action_key.is_empty() {
            "default".into()
        } else {
            action_key
        },
    })
}

fn parse_replied(
    message: &zbus::Message,
    by_dbus: &HashMap<u32, String>,
    history: &History,
) -> Option<NotificationEvent> {
    let (id, text): (u32, String) = message.body().deserialize().ok()?;
    let logical_key = by_dbus.get(&id).or(history.logical_key(id))?.clone();
    Some(NotificationEvent::Reply { logical_key, text })
}

fn parse_closed(
    message: &zbus::Message,
    by_dbus: &HashMap<u32, String>,
) -> Option<NotificationEvent> {
    let (id, reason): (u32, u32) = message.body().deserialize().ok()?;
    let logical_key = by_dbus.get(&id)?.clone();
    Some(NotificationEvent::Closed {
        logical_key,
        reason,
    })
}

fn inhibit_runtime() -> Option<&'static tokio::runtime::Runtime> {
    static RUNTIME: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            // Multi-thread so `block_on` is safe from the UI thread and tests.
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .ok()
        })
        .as_ref()
}

/// A session bus that never answers must not stall the notification center, so connecting to it
/// and asking whether notifications are inhibited give up after this.
const INHIBITED_TIMEOUT: Duration = Duration::from_secs(2);

pub fn notifications_inhibited() -> bool {
    let Some(runtime) = inhibit_runtime() else {
        return false;
    };
    runtime.block_on(inhibited_within(INHIBITED_TIMEOUT, async {
        let Ok(connection) = Connection::session().await else {
            return false;
        };
        inhibited_on(&connection).await
    }))
}

async fn inhibited_within(
    timeout: Duration,
    reply: impl std::future::Future<Output = bool>,
) -> bool {
    tokio::time::timeout(timeout, reply).await.unwrap_or(false)
}

async fn inhibited_on(connection: &Connection) -> bool {
    let reply = connection
        .call_method(
            Some(SERVICE),
            PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(INTERFACE, "Inhibited"),
        )
        .await;
    let Ok(reply) = reply else {
        return false;
    };
    let Ok(value) = reply.body().deserialize::<OwnedValue>() else {
        return false;
    };
    bool::try_from(value).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_history_lists_every_retained_entry_until_each_is_taken() {
        let mut history = History::default();
        history.keep("conversation:a".into(), 1, "message:a".into());
        history.keep("conversation:b".into(), 2, "message:b".into());
        let mut entries = history.entries();
        entries.sort();
        assert_eq!(
            entries,
            [
                ("conversation:a".to_string(), 1),
                ("conversation:b".to_string(), 2)
            ]
        );
        history.defer("conversation:a");
        assert_eq!(history.entries()[0].0, "conversation:b");
        history.take("conversation:a");
        assert_eq!(history.entries(), [("conversation:b".to_string(), 2)]);
    }

    #[test]
    fn an_unrouted_entry_is_kept_for_a_retry_but_no_longer_acts() {
        let mut history = History::default();
        history.keep("conversation:a".into(), 1, "message:a".into());
        history.keep("conversation:b".into(), 2, "message:b".into());
        history.unroute("conversation:a");
        assert_eq!(history.get("conversation:a"), Some(1));
        assert!(history.logical_key(1).is_none());
        assert!(history.logical_key(2).is_some());
        history.unroute_all();
        assert!(history.logical_key(2).is_none());
        assert_eq!(history.get("conversation:b"), Some(2));
    }

    #[test]
    fn a_late_avatar_does_not_reannounce_a_message_but_new_content_does() {
        let mut note = BusNotification {
            logical_key: "message:1".into(),
            message_count: Some(1),
            replace_key: "conversation:a".into(),
            summary: "Priya".into(),
            body: "one".into(),
            actions: vec![("mark-read".into(), "Mark as read".into())],
            timeout_ms: 6000,
            urgency: 1,
            category: "im.received".into(),
            image: None,
            suppress_sound: true,
        };
        let first = fingerprint(&note);
        note.image = Some(NotificationImage {
            width: 1,
            height: 1,
            rgba: vec![0, 0, 0, 255],
        });
        assert_eq!(first, fingerprint(&note));
        note.suppress_sound = false;
        assert_eq!(first, fingerprint(&note));
        note.body = "two".into();
        assert_ne!(first, fingerprint(&note));
        note.body = "one".into();
        note.message_count = Some(2);
        assert_ne!(first, fingerprint(&note));
        note.message_count = Some(1);
        note.logical_key = "message:2".into();
        assert_ne!(first, fingerprint(&note));
    }

    #[test]
    fn suppress_sound_hint_follows_the_notification_flag() {
        let mut note = BusNotification {
            logical_key: "message:1".into(),
            message_count: Some(1),
            replace_key: "conversation:a".into(),
            summary: "Priya".into(),
            body: "one".into(),
            actions: Vec::new(),
            timeout_ms: 6000,
            urgency: 1,
            category: "im.received".into(),
            image: None,
            suppress_sound: true,
        };
        assert_eq!(
            notification_hints(&note).get("suppress-sound"),
            Some(&Value::Bool(true))
        );
        note.suppress_sound = false;
        assert!(!notification_hints(&note).contains_key("suppress-sound"));
    }

    #[test]
    fn coalescing_sync_batches_preserves_unsuppressed_sound() {
        let base = |logical_key: &str, replace_key: &str, body: &str, suppress_sound: bool| {
            BusNotification {
                logical_key: logical_key.into(),
                message_count: Some(1),
                replace_key: replace_key.into(),
                summary: "Priya".into(),
                body: body.into(),
                actions: Vec::new(),
                timeout_ms: 6000,
                urgency: 1,
                category: "im.received".into(),
                image: None,
                suppress_sound,
            }
        };
        let merged = merge_sync_visible(
            &[base("message:1", "conversation:a", "first", false)],
            vec![
                base("message:1", "conversation:a", "second", true),
                base("message:2", "conversation:a", "repeat", true),
                base("message:3", "conversation:b", "other", true),
            ],
        );
        assert!(!merged[0].suppress_sound);
        assert!(merged[1].suppress_sound);
        assert!(merged[2].suppress_sound);
    }

    #[test]
    fn history_keeps_one_entry_per_replace_key() {
        let mut history = History::default();
        history.keep("conversation:a".into(), 7, "message:7".into());
        history.keep("conversation:a".into(), 9, "message:9".into());
        assert_eq!(history.take("conversation:a"), Some(9));
        assert_eq!(history.take("conversation:a"), None);
    }

    #[test]
    fn history_forgets_what_the_desktop_closed() {
        let mut history = History::default();
        history.keep("conversation:a".into(), 7, "message:7".into());
        history.keep("conversation:b".into(), 8, "message:8".into());
        history.forget(7, 2);
        assert_eq!(history.take("conversation:a"), None);
        assert_eq!(history.take("conversation:b"), Some(8));
    }

    #[test]
    fn history_keeps_only_conversations() {
        let mut history = History::default();
        history.keep("conversation:".into(), 7, "message:7".into());
        history.keep("ring:1".into(), 8, "ring:1".into());
        assert!(history.by_replace.is_empty());
    }

    #[test]
    fn history_keeps_an_expired_entry() {
        let mut history = History::default();
        history.keep("conversation:a".into(), 7, "message:7".into());
        history.forget(7, CLOSED_EXPIRED);
        assert_eq!(history.take("conversation:a"), Some(7));
    }

    #[test]
    fn history_drops_the_oldest_beyond_the_limit() {
        let mut history = History::default();
        for index in 0..=HISTORY_LIMIT {
            history.keep(
                format!("conversation:{index}"),
                index as u32,
                format!("message:{index}"),
            );
        }
        assert_eq!(history.take("conversation:0"), None);
        assert_eq!(history.take("conversation:1"), Some(1));
        assert_eq!(history.by_replace.len(), HISTORY_LIMIT - 1);
        assert_eq!(history.logical_keys.len(), HISTORY_LIMIT - 1);
    }

    #[test]
    fn history_finds_the_logical_key_of_a_kept_entry() {
        let mut history = History::default();
        history.keep("conversation:a".into(), 7, "message:1".into());
        assert_eq!(
            history.logical_key(7).map(String::as_str),
            Some("message:1")
        );
        history.keep("conversation:a".into(), 9, "message:2".into());
        assert_eq!(history.logical_key(7), None);
        assert_eq!(
            history.logical_key(9).map(String::as_str),
            Some("message:2")
        );
        history.forget(9, 2);
        assert_eq!(history.logical_key(9), None);
        history.keep("conversation:b".into(), 11, "message:3".into());
        history.take("conversation:b");
        assert_eq!(history.logical_key(11), None);
    }

    #[test]
    fn missing_inhibited_property_is_not_quiet() {
        let _ = notifications_inhibited();
    }

    #[test]
    fn asking_the_desktop_about_inhibited_does_not_stall() {
        let started = Instant::now();
        let _ = notifications_inhibited();
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_notification_daemon_that_never_answers_is_not_quiet() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let started = Instant::now();
        let quiet = runtime.block_on(inhibited_within(
            Duration::from_millis(50),
            std::future::pending::<bool>(),
        ));
        assert!(!quiet);
        assert!(started.elapsed() >= Duration::from_millis(40));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn an_answered_inhibited_lookup_keeps_the_desktops_answer() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        assert!(runtime.block_on(inhibited_within(
            Duration::from_secs(1),
            std::future::ready(true)
        )));
        assert!(!runtime.block_on(inhibited_within(
            Duration::from_secs(1),
            std::future::ready(false)
        )));
    }

    #[test]
    fn log_missing_once_is_idempotent() {
        MISSING_DAEMON_LOGGED.store(false, Ordering::Relaxed);
        log_missing_once("test");
        log_missing_once("test again");
        assert!(MISSING_DAEMON_LOGGED.load(Ordering::Relaxed));
    }

    #[test]
    fn capabilities_detect_actions_support() {
        assert!(capabilities_support_actions(&[
            "body".into(),
            "actions".into(),
            "persistence".into()
        ]));
        assert!(!capabilities_support_actions(&[
            "body".into(),
            "action-icons".into()
        ]));
        assert!(!capabilities_support_actions(&[]));
    }
}
