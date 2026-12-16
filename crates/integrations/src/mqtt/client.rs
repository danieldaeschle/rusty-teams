//! The MQTT transport behind [`crate::status::StatusPublisher`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use rumqttc::{
    AsyncClient, Event, EventLoop, LastWill, MqttOptions, Packet, QoS, TlsConfiguration, Transport,
};
use tokio::runtime::Handle;
use tokio::sync::watch;

use crate::mqtt::discovery::{MqttDevice, discovery_messages, removal_messages};
use crate::mqtt::settings::{MqttSettings, MqttTopics};
use crate::mqtt::state::{command as command_from, state_document};
use crate::status::{PublisherStatus, StatusCommand, StatusPublisher, StatusSnapshot};

const CLIENT_CAPACITY: usize = 64;
const KEEP_ALIVE: Duration = Duration::from_secs(30);
const RECONNECT_MIN: Duration = Duration::from_secs(2);
const RECONNECT_MAX: Duration = Duration::from_secs(60);
const RETRY_STATE: Duration = Duration::from_millis(500);
const CLEANUP_FLUSH: Duration = Duration::from_secs(2);
const CLEANUP_IDLE: Duration = Duration::from_millis(200);
const MAX_ERROR_CHARS: usize = 160;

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

fn lock_commands(queue: &Mutex<Vec<StatusCommand>>) -> MutexGuard<'_, Vec<StatusCommand>> {
    queue
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn session_key(settings: &MqttSettings, node_id: &str, topics: &MqttTopics) -> String {
    format!(
        "{}\u{0}{}\u{0}{}\u{0}{}",
        settings.host.trim(),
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
    updates: watch::Sender<StatusSnapshot>,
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
        let node_id = MqttSettings::node_id(account);
        let topics = settings.topics(account);
        let session = Session::register(session_key(&settings, &node_id, &topics));
        let (updates, receiver) = watch::channel(StatusSnapshot::default());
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
            if current == status {
                return false;
            }
            *current = *status;
            true
        });
    }

    fn take_commands(&self) -> Vec<StatusCommand> {
        std::mem::take(&mut *lock_commands(&self.commands))
    }

    fn status(&self) -> PublisherStatus {
        self.status
            .lock()
            .map(|status| status.clone())
            .unwrap_or_default()
    }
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
    mut updates: watch::Receiver<StatusSnapshot>,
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
                let sleep = tokio::time::sleep(backoff);
                tokio::pin!(sleep);
                tokio::select! {
                    _ = &mut sleep => {}
                    changed = updates.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                }
                backoff = (backoff * 2).min(RECONNECT_MAX);
            }
        }
    }
    session.release();
    set_status(&status, false, None);
}

#[allow(clippy::too_many_arguments)]
async fn connect(
    settings: &MqttSettings,
    node_id: &str,
    topics: &MqttTopics,
    device: &MqttDevice,
    updates: &mut watch::Receiver<StatusSnapshot>,
    commands: &Mutex<Vec<StatusCommand>>,
    status: &Arc<Mutex<PublisherStatus>>,
    session: &Session,
) -> SessionEnd {
    let options = options_for(settings, node_id, topics);
    let (client, mut eventloop) = AsyncClient::new(options, CLIENT_CAPACITY);
    let mut connected = false;
    let mut pending = false;
    loop {
        tokio::select! {
            event = eventloop.poll() => match event {
                Ok(Event::Incoming(Packet::ConnAck(_))) => {
                    // The switches are the only thing the broker sends us; the state and
                    // the discovery documents are ours alone.
                    let _ = client.try_subscribe(topics.camera_set.clone(), QoS::AtLeastOnce);
                    let _ = client.try_subscribe(topics.microphone_set.clone(), QoS::AtLeastOnce);
                    let _ = client.try_subscribe(topics.raise_hand_set.clone(), QoS::AtLeastOnce);
                    let Some(pending_state) = session.while_current(|| {
                        announce(&client, settings, node_id, topics, device);
                        !publish_state(&client, topics, &updates.borrow())
                    }) else {
                        return SessionEnd::Closed;
                    };
                    connected = true;
                    set_status(status, true, None);
                    pending = pending_state;
                }
                Ok(Event::Incoming(Packet::Publish(publish))) => {
                    if let Some(command) = command_from(topics, &publish.topic, &publish.payload) {
                        session.while_current(|| lock_commands(commands).push(command));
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
                    if connected {
                        cleanup(&client, &mut eventloop, topics, session).await;
                    }
                    return SessionEnd::Closed;
                }
                if connected {
                    match session.while_current(|| publish_state(&client, topics, &updates.borrow())) {
                        Some(sent) => pending = !sent,
                        None => return SessionEnd::Closed,
                    }
                }
            }
            // A full request queue is retried after the event loop has drained it.
            _ = tokio::time::sleep(RETRY_STATE), if pending => {
                match session.while_current(|| publish_state(&client, topics, &updates.borrow())) {
                    Some(sent) => pending = !sent,
                    None => return SessionEnd::Closed,
                }
            }
        }
    }
}

fn options_for(settings: &MqttSettings, node_id: &str, topics: &MqttTopics) -> MqttOptions {
    let mut options = MqttOptions::new(node_id, settings.host.trim(), settings.port);
    options.set_keep_alive(KEEP_ALIVE);
    // The will carries the whole off document, so a crash leaves no sensor stale.
    options.set_last_will(LastWill::new(
        topics.state.clone(),
        state_document(&StatusSnapshot::OFF),
        QoS::AtLeastOnce,
        true,
    ));
    if settings.use_tls {
        options.set_transport(Transport::Tls(TlsConfiguration::default()));
    }
    if !settings.username.trim().is_empty() {
        options.set_credentials(settings.username.trim(), settings.password.clone());
    }
    options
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
    if published.is_none() {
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
}
