//! The MQTT transport behind [`crate::status::StatusPublisher`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use rumqttc::{
    AsyncClient, Event, EventLoop, LastWill, MqttOptions, Packet, Publish, QoS, SubscribeFilter,
    SubscribeReasonCode, TlsConfiguration, Transport,
};
use tokio::runtime::Handle;
use tokio::sync::watch;

use crate::mqtt::discovery::{MqttDevice, discovery_messages, removal_messages};
use crate::mqtt::settings::{MqttSettings, MqttTopics, normalize_host};
use crate::mqtt::state::{command as command_from, state_document};
use crate::status::{PublisherStatus, StatusCommand, StatusPublisher, StatusSnapshot};

const CLIENT_CAPACITY: usize = 64;
const KEEP_ALIVE: Duration = Duration::from_secs(30);
const RECONNECT_MIN: Duration = Duration::from_secs(2);
const RECONNECT_MAX: Duration = Duration::from_secs(60);
const RETRY_STATE: Duration = Duration::from_millis(500);
/// How many times the current state is sent again after a connect, so a will from the
/// session it replaced cannot leave the off document on the broker for good.
const REPAIR_ROUNDS: u8 = 6;
const CLEANUP_FLUSH: Duration = Duration::from_secs(2);
const CLEANUP_IDLE: Duration = Duration::from_millis(200);
const MAX_ERROR_CHARS: usize = 160;
/// More than the three switches need; an unknown client cannot grow the queue without bound.
const MAX_PENDING_COMMANDS: usize = 16;

/// One live connection per broker and topic set. A settings change starts a new session
/// before the old one has left its state behind, so the old one must not overwrite the
/// new one's state afterwards.
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
static ACTIVE_SESSIONS: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Clone)]
struct Session {
    key: String,
    generation: u64,
}

impl Session {
    fn register(key: String) -> Self {
        let generation = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        lock_sessions().insert(key.clone(), generation);
        Session { key, generation }
    }

    /// Runs `work` only while this is the newest session for its broker, so an old task
    /// cannot publish after a settings change.
    fn while_current<T>(&self, work: impl FnOnce() -> T) -> Option<T> {
        let sessions = lock_sessions();
        (sessions.get(&self.key) == Some(&self.generation)).then(work)
    }

    fn release(&self) {
        let mut sessions = lock_sessions();
        if sessions.get(&self.key) == Some(&self.generation) {
            sessions.remove(&self.key);
        }
    }
}

fn lock_sessions() -> MutexGuard<'static, HashMap<String, u64>> {
    ACTIVE_SESSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Waits until every publisher task has finished its final publish, or the deadline
/// passes. Dropping a [`MqttPublisher`] only starts the cleanup, which runs on the
/// network runtime; a quit calls this after the interface loop returns so the off
/// document leaves before the process does. The last will stays the fallback.
pub fn wait_for_shutdown(deadline: Duration) -> bool {
    let start = std::time::Instant::now();
    loop {
        if lock_sessions().is_empty() {
            return true;
        }
        if start.elapsed() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn lock_commands(queue: &Mutex<Vec<StatusCommand>>) -> MutexGuard<'_, Vec<StatusCommand>> {
    queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn session_key(settings: &MqttSettings, node_id: &str, topics: &MqttTopics) -> String {
    format!(
        "{}\u{0}{}\u{0}{}\u{0}{}",
        normalize_host(&settings.host),
        settings.port,
        node_id,
        topics.state
    )
}

/// Publishes the user's state over MQTT, with optional Home Assistant discovery.
///
/// The connection lives on the network runtime. [`StatusPublisher::publish`] only updates a
/// watch channel, so the interface thread never waits for a broker. The camera and
/// microphone switches arrive on the command topics and wait in a queue until the
/// application takes them.
///
/// A closed app leaves the discovered device in place, with every value off: dropping this
/// value publishes that state, and the retained last will does the same when the process
/// dies without a chance to publish.
pub struct MqttPublisher {
    updates: watch::Sender<Option<StatusSnapshot>>,
    commands: Arc<Mutex<Vec<StatusCommand>>>,
    status: Arc<Mutex<PublisherStatus>>,
}

impl MqttPublisher {
    pub fn start(
        settings: MqttSettings,
        account: Option<&str>,
        device: MqttDevice,
        runtime: Handle,
    ) -> Option<Self> {
        if !settings.is_live() {
            return None;
        }
        let node_id = settings.node_id(account);
        let topics = settings.topics(account);
        let session = Session::register(session_key(&settings, &node_id, &topics));
        let (updates, receiver) = watch::channel(None);
        let commands = Arc::new(Mutex::new(Vec::new()));
        let task_commands = commands.clone();
        let status = Arc::new(Mutex::new(PublisherStatus::default()));
        let task_status = status.clone();
        runtime.spawn(async move {
            run(
                settings,
                node_id,
                topics,
                device,
                receiver,
                task_commands,
                task_status,
                session,
            )
            .await;
        });
        Some(MqttPublisher {
            updates,
            commands,
            status,
        })
    }
}

impl StatusPublisher for MqttPublisher {
    fn publish(&self, status: &StatusSnapshot) {
        let _ = self.updates.send_if_modified(|current| {
            if current.as_ref() == Some(status) {
                return false;
            }
            *current = Some(*status);
            true
        });
    }

    fn take_commands(&self) -> Vec<StatusCommand> {
        latest_commands(std::mem::take(&mut *lock_commands(&self.commands)))
    }

    fn status(&self) -> PublisherStatus {
        self.status
            .lock()
            .map(|status| status.clone())
            .unwrap_or_default()
    }
}

/// Only the last request per switch matters, so a burst collapses to at most three
/// commands and cannot flood the call loop.
fn latest_commands(queued: Vec<StatusCommand>) -> Vec<StatusCommand> {
    let mut latest: Vec<StatusCommand> = Vec::with_capacity(queued.len());
    for command in queued {
        latest.retain(|known| std::mem::discriminant(known) != std::mem::discriminant(&command));
        latest.push(command);
    }
    latest
}

enum SessionEnd {
    /// The publisher was dropped; the connection has left its final state behind.
    Closed,
    /// The connection failed. `connected` resets the backoff after a working session.
    Lost { error: String, connected: bool },
}

#[allow(clippy::too_many_arguments)]
async fn run(
    settings: MqttSettings,
    node_id: String,
    topics: MqttTopics,
    device: MqttDevice,
    mut updates: watch::Receiver<Option<StatusSnapshot>>,
    commands: Arc<Mutex<Vec<StatusCommand>>>,
    status: Arc<Mutex<PublisherStatus>>,
    session: Session,
) {
    let mut backoff = RECONNECT_MIN;
    loop {
        match connect(
            &settings,
            &node_id,
            &topics,
            &device,
            &mut updates,
            &commands,
            &status,
            &session,
        )
        .await
        {
            SessionEnd::Closed => break,
            SessionEnd::Lost { error, connected } => {
                set_status(&status, false, Some(error.clone()));
                log::warn!("MQTT connection lost: {error}");
                if connected {
                    backoff = RECONNECT_MIN;
                }
                // A status change while the broker is down is no reason to connect
                // sooner; the snapshot waits in the watch channel for the next session.
                if !wait_backoff(&mut updates, backoff).await {
                    break;
                }
                backoff = (backoff * 2).min(RECONNECT_MAX);
            }
        }
    }
    session.release();
    set_status(&status, false, None);
}

/// Waits the whole backoff before the next attempt. Status changes keep the latest
/// snapshot in the watch channel, which the next connection publishes; they must not
/// shorten the wait, or a busy call during an outage turns the backoff into a tight
/// reconnect loop. Returns false when the publisher was dropped.
async fn wait_backoff(
    updates: &mut watch::Receiver<Option<StatusSnapshot>>,
    backoff: Duration,
) -> bool {
    let sleep = tokio::time::sleep(backoff);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            _ = &mut sleep => return true,
            changed = updates.changed() => {
                if changed.is_err() {
                    return false;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn connect(
    settings: &MqttSettings,
    node_id: &str,
    topics: &MqttTopics,
    device: &MqttDevice,
    updates: &mut watch::Receiver<Option<StatusSnapshot>>,
    commands: &Mutex<Vec<StatusCommand>>,
    status: &Arc<Mutex<PublisherStatus>>,
    session: &Session,
) -> SessionEnd {
    let options = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        options_for(settings, node_id, topics)
    })) {
        Ok(options) => options,
        Err(_) => {
            // rumqttc's native TLS setup panics instead of returning when the system
            // store cannot be read; report it on the settings page and keep retrying.
            return SessionEnd::Lost {
                error: "could not read the system certificates for TLS".to_owned(),
                connected: false,
            };
        }
    };
    let (client, mut eventloop) = AsyncClient::new(options, CLIENT_CAPACITY);
    let mut connected = false;
    let mut pending = false;
    let mut repairs = 0;
    // A snapshot can arrive after the connect; the repair window starts with the first
    // state this session actually publishes, not with the handshake.
    let mut first_publish = false;
    loop {
        // Before the handshake completes, keep one `poll()` future alive and only watch
        // for the publisher closing beside it. Awaiting a fresh `poll()` after a status
        // change would restart rumqttc's connection timeout, so a broker that accepts TCP
        // but never sends CONNACK could keep the attempt alive forever while snapshots
        // change. A snapshot stays in the watch channel for the CONNACK; the handshake
        // ends here only when the publisher is dropped, so a late CONNACK cannot queue
        // discovery or a stale state after publishing was disabled.
        if !connected {
            let poll = eventloop.poll();
            tokio::pin!(poll);
            let event = loop {
                tokio::select! {
                    event = &mut poll => break event,
                    changed = updates.changed() => {
                        if changed.is_err() {
                            return SessionEnd::Closed;
                        }
                    }
                }
            };
            match event {
                Ok(Event::Incoming(Packet::ConnAck(_))) => {
                    // The switches are the only thing the broker sends us; the state and
                    // the discovery documents are ours alone.
                    subscribe_switches(&client, topics);
                    // A snapshot that has not been submitted is not a state yet:
                    // publishing the default would claim `offline` at startup.
                    let snapshot = *updates.borrow();
                    let Some(()) = session.while_current(|| {
                        announce(&client, settings, node_id, topics, device);
                        if let Some(snapshot) = snapshot {
                            let _ = publish_state(&client, topics, &snapshot);
                        }
                    }) else {
                        return SessionEnd::Closed;
                    };
                    connected = true;
                    set_status(status, true, None);
                    // A will from a superseded session may still be in flight and land
                    // after this session's first publish, so the current state is sent
                    // again for a bounded time. It is also the retry when the request
                    // queue was full.
                    pending = true;
                    repairs = if snapshot.is_some() { REPAIR_ROUNDS } else { 0 };
                    first_publish = snapshot.is_none();
                }
                Ok(_) => {}
                Err(error) => {
                    return SessionEnd::Lost {
                        error: short_error(error),
                        connected,
                    };
                }
            }
            continue;
        }
        tokio::select! {
            event = eventloop.poll() => match event {
                Ok(Event::Incoming(Packet::ConnAck(_))) => {
                    // A second CONNACK only follows a reconnection inside one poll; the
                    // subscriptions and the state are sent again.
                    subscribe_switches(&client, topics);
                    let snapshot = *updates.borrow();
                    if session.while_current(|| {
                        announce(&client, settings, node_id, topics, device);
                        if let Some(snapshot) = snapshot {
                            let _ = publish_state(&client, topics, &snapshot);
                        }
                    }).is_none() {
                        return SessionEnd::Closed;
                    }
                    set_status(status, true, None);
                    pending = true;
                    repairs = if snapshot.is_some() { REPAIR_ROUNDS } else { 0 };
                    first_publish = snapshot.is_none();
                }
                Ok(Event::Incoming(Packet::Publish(publish))) => {
                    if let Some(command) = switch_command(topics, &publish) {
                        session.while_current(|| {
                            let mut queue = lock_commands(commands);
                            if queue.len() >= MAX_PENDING_COMMANDS {
                                queue.remove(0);
                            }
                            queue.push(command);
                        });
                    }
                }
                // A broker can accept the connection and the state topic but refuse a
                // `/set` subscription; the affected switch then never delivers a
                // command. Report it instead of showing a working integration.
                Ok(Event::Incoming(Packet::SubAck(suback))) => {
                    if let Some(error) = refused_switches(&suback) {
                        log::warn!("MQTT: {error}");
                        set_status(status, true, Some(error));
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    return SessionEnd::Lost {
                        error: short_error(error),
                        connected,
                    };
                }
            },
            changed = updates.changed() => {
                if changed.is_err() {
                    cleanup(&client, &mut eventloop, topics, session).await;
                    return SessionEnd::Closed;
                }
                let snapshot = *updates.borrow();
                let Some(sent) = session.while_current(|| match snapshot {
                    Some(snapshot) => publish_state(&client, topics, &snapshot),
                    None => true,
                }) else {
                    return SessionEnd::Closed;
                };
                pending = !sent;
                if sent {
                    // The first state this session published starts the repair window,
                    // so a will from the session it replaced cannot keep the off
                    // document on the broker.
                    if first_publish {
                        first_publish = false;
                        repairs = REPAIR_ROUNDS;
                    }
                    repairs = repairs.saturating_sub(1);
                }
            }
            // A full request queue is retried after the event loop has drained it, and
            // the state is republished a few times so a late will cannot keep the off
            // document on the broker.
            _ = tokio::time::sleep(RETRY_STATE), if pending || repairs > 0 => {
                let snapshot = *updates.borrow();
                let Some(sent) = session.while_current(|| match snapshot {
                    Some(snapshot) => publish_state(&client, topics, &snapshot),
                    None => true,
                }) else {
                    return SessionEnd::Closed;
                };
                pending = !sent;
                if sent {
                    if first_publish {
                        first_publish = false;
                        repairs = REPAIR_ROUNDS;
                    }
                    repairs = repairs.saturating_sub(1);
                }
            }
        }
    }
}

/// A switch is an event, not a state. A retained `ON` on a `/set` topic comes back on
/// every subscribe after a reconnect and would switch the camera on again after the user
/// turned it off, so only payloads the broker did not keep are a command. The state we
/// publish is the retained document under `/state`.
fn switch_command(topics: &MqttTopics, publish: &Publish) -> Option<StatusCommand> {
    if publish.retain {
        return None;
    }
    command_from(topics, &publish.topic, &publish.payload)
}

/// One SUBSCRIBE for every switch, in this order, so a SUBACK return code maps to a named
/// switch instead of a count.
const SWITCHES: [&str; 3] = ["camera", "microphone", "raise-hand"];

fn subscribe_switches(client: &AsyncClient, topics: &MqttTopics) {
    // The switches are the only thing the broker sends us; the state and the discovery
    // documents are ours alone.
    let _ = client.try_subscribe_many([
        SubscribeFilter::new(topics.camera_set.clone(), QoS::AtLeastOnce),
        SubscribeFilter::new(topics.microphone_set.clone(), QoS::AtLeastOnce),
        SubscribeFilter::new(topics.raise_hand_set.clone(), QoS::AtLeastOnce),
    ]);
}

/// The error a refused subscription leaves on the settings page, or `None` when every
/// `/set` topic was accepted. The state topic is published regardless.
fn refused_switches(suback: &rumqttc::SubAck) -> Option<String> {
    let refused: Vec<&str> = SWITCHES
        .iter()
        .zip(&suback.return_codes)
        .filter(|(_, code)| matches!(code, SubscribeReasonCode::Failure))
        .map(|(name, _)| *name)
        .collect();
    if refused.is_empty() {
        return None;
    }
    let plural = if refused.len() == 1 {
        "topic"
    } else {
        "topics"
    };
    Some(format!(
        "the broker refused the {} switch {plural}; the state is still published",
        refused.join(", ")
    ))
}

fn options_for(settings: &MqttSettings, node_id: &str, topics: &MqttTopics) -> MqttOptions {
    let mut options = MqttOptions::new(node_id, normalize_host(&settings.host), settings.port);
    options.set_keep_alive(KEEP_ALIVE);
    // The will carries the whole off document, so a crash leaves no sensor stale.
    options.set_last_will(LastWill::new(
        topics.state.clone(),
        state_document(&StatusSnapshot::OFF),
        QoS::AtLeastOnce,
        true,
    ));
    if settings.use_tls {
        ensure_crypto_provider();
        options.set_transport(Transport::Tls(TlsConfiguration::default()));
    }
    if !settings.username.trim().is_empty() {
        options.set_credentials(settings.username.trim(), settings.password.clone());
    }
    options
}

/// Both rustls providers end up compiled in through other crates, and then rustls refuses
/// to pick one on its own; the first TLS setup selects ring. Same rule as
/// `session::native::ensure_crypto_provider`.
fn ensure_crypto_provider() {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
}

fn announce(
    client: &AsyncClient,
    settings: &MqttSettings,
    node_id: &str,
    topics: &MqttTopics,
    device: &MqttDevice,
) {
    let messages = if settings.home_assistant {
        discovery_messages(node_id, topics, device)
    } else {
        // A broker may still hold discovery from an earlier run; clear it as this run
        // starts, so turning discovery off does not leave dead entities in Home Assistant.
        removal_messages(node_id)
    };
    for (topic, payload) in messages {
        publish(client, topic, payload);
    }
}

/// Leaves the device in place with every value off. Home Assistant keeps the entities, so
/// the next run finds them instead of creating them again.
async fn cleanup(
    client: &AsyncClient,
    eventloop: &mut EventLoop,
    topics: &MqttTopics,
    session: &Session,
) {
    let published = session.while_current(|| publish_state(client, topics, &StatusSnapshot::OFF));
    // Without the off document a clean disconnect would suppress the will and leave the
    // live retained state on the broker, so let the socket drop in that case.
    if published != Some(true) {
        return;
    }
    let _ = tokio::time::timeout(CLEANUP_FLUSH, async {
        loop {
            tokio::select! {
                _ = tokio::time::sleep(CLEANUP_IDLE) => break,
                event = eventloop.poll() => {
                    if event.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = client.disconnect().await;
        let _ = eventloop.poll().await;
    })
    .await;
}

/// Publishes the state document. Returns false when the request queue was full and the
/// caller should try again after the event loop drained it.
fn publish_state(client: &AsyncClient, topics: &MqttTopics, status: &StatusSnapshot) -> bool {
    publish(client, topics.state.clone(), state_document(status))
}

fn publish(client: &AsyncClient, topic: String, payload: impl Into<Vec<u8>>) -> bool {
    client
        .try_publish(topic, QoS::AtLeastOnce, true, payload)
        .is_ok()
}

fn set_status(shared: &Arc<Mutex<PublisherStatus>>, connected: bool, error: Option<String>) {
    if let Ok(mut status) = shared.lock() {
        status.connected = connected;
        status.last_error = error;
    }
}

fn short_error(error: impl std::fmt::Display) -> String {
    let text = error.to_string();
    text.chars().take(MAX_ERROR_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> MqttSettings {
        MqttSettings {
            enabled: true,
            host: "broker.example".to_owned(),
            port: 8883,
            use_tls: true,
            username: "teams".to_owned(),
            password: "s3cret".to_owned(),
            ..MqttSettings::default()
        }
    }

    #[test]
    fn the_client_connects_with_credentials_and_an_off_last_will() {
        let settings = settings();
        let topics = settings.topics(None);
        let options = options_for(&settings, "rusty_teams", &topics);
        assert_eq!(
            options.broker_address(),
            ("broker.example".to_owned(), 8883)
        );
        let credentials = options.credentials().unwrap();
        assert_eq!(credentials.username, "teams");
        assert_eq!(credentials.password, "s3cret");
        let will = options.last_will().unwrap();
        assert_eq!(will.topic, topics.state);
        assert_eq!(will.message, state_document(&StatusSnapshot::OFF).as_str());
        assert!(will.retain);
        assert!(matches!(options.transport(), Transport::Tls(_)));
    }

    #[test]
    fn a_plain_server_keeps_tcp_and_no_credentials() {
        let settings = MqttSettings {
            host: "broker.local".to_owned(),
            ..MqttSettings::default()
        };
        let options = options_for(&settings, "rusty_teams", &settings.topics(None));
        assert!(matches!(options.transport(), Transport::Tcp));
        assert!(options.credentials().is_none());
    }

    #[test]
    fn a_connection_error_is_shortened_for_the_settings_page() {
        assert_eq!(
            short_error("x".repeat(MAX_ERROR_CHARS + 20)).len(),
            MAX_ERROR_CHARS
        );
    }

    #[test]
    fn a_newer_session_stops_the_older_one_from_cleaning_up() {
        let first = Session::register("test/session".to_owned());
        let second = Session::register("test/session".to_owned());
        assert!(first.while_current(|| ()).is_none());
        assert!(second.while_current(|| ()).is_some());
        first.release();
        assert!(second.while_current(|| ()).is_some());
        second.release();
        assert!(second.while_current(|| ()).is_none());
    }

    #[test]
    fn a_burst_of_switch_commands_keeps_the_last_request_per_switch() {
        let commands = latest_commands(vec![
            StatusCommand::SetCamera { on: true },
            StatusCommand::SetMicrophone { on: false },
            StatusCommand::SetCamera { on: false },
        ]);
        assert_eq!(
            commands,
            vec![
                StatusCommand::SetMicrophone { on: false },
                StatusCommand::SetCamera { on: false },
            ]
        );
    }

    #[test]
    fn the_client_id_carries_the_install_id() {
        let settings = MqttSettings {
            install_id: "a1b2c3".to_owned(),
            ..settings()
        };
        let topics = settings.topics(None);
        let options = options_for(&settings, &settings.node_id(None), &topics);
        assert_eq!(options.client_id(), "rusty_teams_a1b2c3");
    }

    #[test]
    fn a_retained_switch_payload_is_ignored() {
        let topics = settings().topics(None);
        for topic in [
            topics.camera_set.clone(),
            topics.microphone_set.clone(),
            topics.raise_hand_set.clone(),
        ] {
            let mut publish = Publish::new(topic.clone(), QoS::AtLeastOnce, b"ON".to_vec());
            publish.retain = true;
            assert_eq!(switch_command(&topics, &publish), None, "{topic}");

            publish.retain = false;
            assert!(
                switch_command(&topics, &publish).is_some(),
                "a live payload on {topic} must still switch"
            );
        }
    }

    #[test]
    fn a_live_switch_payload_still_reaches_the_queue() {
        let topics = settings().topics(None);
        let publish = Publish::new(
            topics.microphone_set.clone(),
            QoS::AtLeastOnce,
            b"OFF".to_vec(),
        );
        assert_eq!(
            switch_command(&topics, &publish),
            Some(StatusCommand::SetMicrophone { on: false })
        );
    }

    #[test]
    fn a_refused_switch_subscription_names_the_switch() {
        let accepted = rumqttc::SubAck::new(
            1,
            vec![
                SubscribeReasonCode::Success(QoS::AtLeastOnce),
                SubscribeReasonCode::Success(QoS::AtLeastOnce),
                SubscribeReasonCode::Success(QoS::AtLeastOnce),
            ],
        );
        assert_eq!(refused_switches(&accepted), None);
        // One SUBSCRIBE carries all three filters, so the return codes are positional.
        let one = rumqttc::SubAck::new(
            2,
            vec![
                SubscribeReasonCode::Success(QoS::AtLeastOnce),
                SubscribeReasonCode::Failure,
                SubscribeReasonCode::Success(QoS::AtLeastOnce),
            ],
        );
        let error = refused_switches(&one).expect("reported");
        assert!(error.contains("the microphone switch topic"), "{error}");
        assert!(error.contains("state is still published"), "{error}");
        let two = rumqttc::SubAck::new(
            3,
            vec![
                SubscribeReasonCode::Failure,
                SubscribeReasonCode::Failure,
                SubscribeReasonCode::Success(QoS::AtLeastOnce),
            ],
        );
        let error = refused_switches(&two).expect("reported");
        assert!(
            error.contains("camera, microphone switch topics"),
            "{error}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_status_change_never_shortens_the_reconnect_wait() {
        let (updates, mut receiver) = watch::channel(None);
        // A change that landed just before the backoff starts, as a call would during an
        // outage, must be consumed without ending the wait.
        updates
            .send(Some(StatusSnapshot {
                in_call: true,
                ..StatusSnapshot::default()
            }))
            .unwrap();
        let start = tokio::time::Instant::now();
        assert!(wait_backoff(&mut receiver, RECONNECT_MIN).await);
        assert!(start.elapsed() >= RECONNECT_MIN);
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_the_publisher_ends_the_reconnect_wait() {
        let (updates, mut receiver) = watch::channel(None);
        drop(updates);
        assert!(!wait_backoff(&mut receiver, RECONNECT_MAX).await);
    }
}
