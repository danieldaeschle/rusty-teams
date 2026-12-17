//! The bridge between Teams state and the outgoing status integrations (ADR 0046).
//!
//! [`StatusBridge`] owns the saved MQTT settings and the live publisher. A one second
//! tick turns the current presence, call and ringing phone into a [`StatusSnapshot`] and
//! hands it to the publisher; the publisher deduplicates it, so an idle session sends
//! nothing.

use std::time::Duration;

use gpui_kit::*;
use integrations::mqtt::{MqttDevice, MqttPublisher, MqttSettings, stores_password};
use integrations::status::{
    CameraStatus, MicrophoneStatus, PublisherStatus, StatusCommand, StatusPublisher,
    StatusSnapshot, UserPresence,
};
use store::Store;

use crate::app_state::AppState;
use crate::backend::ConnectionState;
use crate::call::{CallKind, CallModel};
use crate::data::PresenceKind;

/// How often the published state is compared with the last one.
const TICK: Duration = Duration::from_secs(1);

/// Which side owns the latest password choice. Without the marker a stale keyring entry
/// would win over a fallback the document had to keep after a failed keyring write.
const PASSWORD_OWNER: &str = "mqtt.password_owner";
const OWNER_KEYRING: &str = "keyring";
const OWNER_DOCUMENT: &str = "document";

fn password_owner_is_document(store: &Store) -> bool {
    store.meta(PASSWORD_OWNER).ok().flatten().as_deref() == Some(OWNER_DOCUMENT)
}

/// Records which side owns the password. Returns whether the marker was written: the
/// caller must not clear the document password when it was not, or a launch whose marker
/// write failed would delete a password the keyring had just received.
fn remember_password_owner(store: &Store, in_keyring: bool) -> bool {
    let owner = if in_keyring {
        OWNER_KEYRING
    } else {
        OWNER_DOCUMENT
    };
    store.set_meta(PASSWORD_OWNER, owner).is_ok()
}

/// The database and keyring writes the password handoff makes. A test replaces them with
/// a fake, because the ordering between the document, the owner marker and the keyring
/// write is what keeps an exit between two of them from losing the only copy of a
/// password, and the real keyring cannot be made to fail on demand.
trait PasswordSides {
    /// Whether the document holds the latest choice.
    fn owner_is_document(&self) -> bool;
    /// Records which side owns the latest choice. Returns whether it was written.
    fn record_owner(&self, in_keyring: bool) -> bool;
    /// Stores the settings document, with or without its password field.
    fn save_document(&self, settings: &MqttSettings, with_password: bool) -> bool;
    /// The keyring entry: `Ok(None)` when there is none, `Err` when it is unreadable.
    fn read_keyring(&self, key: &str) -> Result<Option<String>, String>;
    /// Writes the keyring entry; an empty password removes it.
    fn write_keyring(&self, key: &str, password: &str) -> Result<(), String>;
}

/// The real sides: the local database and the OS keyring.
struct StoreSides<'a>(&'a Store);

impl PasswordSides for StoreSides<'_> {
    fn owner_is_document(&self) -> bool {
        password_owner_is_document(self.0)
    }

    fn record_owner(&self, in_keyring: bool) -> bool {
        remember_password_owner(self.0, in_keyring)
    }

    fn save_document(&self, settings: &MqttSettings, with_password: bool) -> bool {
        if with_password {
            settings.save(self.0)
        } else {
            settings.save_without_password(self.0)
        }
    }

    fn read_keyring(&self, key: &str) -> Result<Option<String>, String> {
        crate::mqtt_credentials::load_password_optional(key)
    }

    fn write_keyring(&self, key: &str, password: &str) -> Result<(), String> {
        if password.is_empty() {
            crate::mqtt_credentials::delete_password(key)
        } else {
            crate::mqtt_credentials::store_password(key, password)
        }
    }
}

/// The user's presence reduced to the states the presence sensor offers. An offline user
/// is still running the app, so the sensor says "invisible"; "offline" is what a closed
/// app leaves behind.
fn user_presence(kind: PresenceKind) -> UserPresence {
    match kind {
        PresenceKind::Available => UserPresence::Connected,
        PresenceKind::Busy | PresenceKind::DoNotDisturb => UserPresence::Busy,
        PresenceKind::Away | PresenceKind::OutOfOffice => UserPresence::Away,
        PresenceKind::Offline => UserPresence::Invisible,
        PresenceKind::Unknown => UserPresence::Offline,
    }
}

/// The camera the running call uses, or none outside a call.
fn camera_status(model: Option<&CallModel>) -> CameraStatus {
    let Some(model) = model.filter(|model| model.is_live()) else {
        return CameraStatus::Off;
    };
    if model.camera_on {
        CameraStatus::InUse
    } else if model.cameras.is_empty() {
        CameraStatus::NoCamera
    } else {
        CameraStatus::Off
    }
}

/// The microphone the running call records from, or none outside a call.
fn microphone_status(model: Option<&CallModel>) -> MicrophoneStatus {
    let Some(model) = model.filter(|model| model.is_live()) else {
        return MicrophoneStatus::Off;
    };
    if model.devices.inputs.is_empty() {
        MicrophoneStatus::NoMicrophone
    } else if model.muted || model.audio_off || model.listen_only {
        MicrophoneStatus::Muted
    } else {
        MicrophoneStatus::On
    }
}

/// Any live call, a meeting or a one-to-one call alike.
fn in_call(model: Option<&CallModel>) -> bool {
    model.is_some_and(CallModel::is_live)
}

/// A meeting that has started, as opposed to a one-to-one or group call.
fn meeting(model: Option<&CallModel>) -> bool {
    model.is_some_and(|model| model.kind == CallKind::Meeting && model.is_live())
}

/// The local user's hand, raised in a running meeting or group call. The in-call fields
/// use the live state, so the document never says the hand is up when no call is running.
fn hand_raised(model: Option<&CallModel>) -> bool {
    model.is_some_and(|model| {
        model.is_live() && model.has_reaction_controls() && model.own_hand.is_some()
    })
}

/// The local user is sharing their screen in the running call.
fn sharing_screen(model: Option<&CallModel>) -> bool {
    model.is_some_and(|model| model.is_live() && model.local_share_source.is_some())
}

/// The snapshot the application publishes for a presence, a call and the ringing phone.
fn snapshot_for(
    presence: UserPresence,
    model: Option<&CallModel>,
    incoming_call: bool,
) -> StatusSnapshot {
    StatusSnapshot {
        presence,
        camera: camera_status(model),
        microphone: microphone_status(model),
        in_call: in_call(model),
        meeting: meeting(model),
        hand_raised: hand_raised(model),
        sharing: sharing_screen(model),
        incoming_call,
    }
}

/// The saved settings with the password the keyring holds. The keyring is read only when
/// a server is configured, so a user without MQTT never sees a prompt. The flag says
/// whether the keyring actually owns the password; `false` means the stored document is
/// the fallback. The third value says the keyring could not be read at all: the password
/// is unknown, not empty, so an unrelated save must not delete the entry.
fn load_settings(store: &Store) -> (MqttSettings, bool, bool) {
    let mut settings = MqttSettings::load(store);
    if !settings.has_server() {
        // No server, so the keyring is not read: the password is unknown, not empty, and
        // a later save must not delete a saved entry because this launch skipped it.
        return (settings, false, true);
    }
    // The document owns the latest choice after a failed keyring write or a failed
    // delete of a cleared password; an older keyring entry must not overwrite it.
    if password_owner_is_document(store) {
        let in_keyring = if settings.password.is_empty() {
            crate::mqtt_credentials::delete_password(settings.credential_key()).is_ok()
        } else {
            crate::mqtt_credentials::store_password(settings.credential_key(), &settings.password)
                .is_ok()
        };
        let recorded = remember_password_owner(store, in_keyring);
        if in_keyring && recorded {
            settings.save_without_password(store);
        }
        return (settings, in_keyring, false);
    }
    match crate::mqtt_credentials::load_password_optional(settings.credential_key()) {
        Ok(Some(password)) => {
            settings.password = password;
            // A document written before the keyring rule still carries the same
            // password in the database; drop it, but only when the owner marker was
            // recorded too, so a failed marker write cannot delete the entry later.
            if stores_password(store) && remember_password_owner(store, true) {
                settings.save_without_password(store);
            }
            (settings, true, false)
        }
        // No keyring entry: move a password from the stored document across so the next
        // save no longer leaves it in the database.
        Ok(None) if !settings.password.is_empty() => {
            let stored = crate::mqtt_credentials::store_password(
                settings.credential_key(),
                &settings.password,
            )
            .is_ok();
            let recorded = remember_password_owner(store, stored);
            if stored && recorded {
                settings.save_without_password(store);
            }
            (settings, stored, false)
        }
        Ok(None) => {
            remember_password_owner(store, true);
            (settings, false, false)
        }
        // The keyring could not be read: the password is unknown, so the document keeps
        // whatever it has and the keyring is left alone until the user edits it.
        Err(_) => (settings, false, true),
    }
}

/// The saved settings, the live publisher and its last state.
pub struct StatusBridge {
    settings: MqttSettings,
    password_in_keyring: bool,
    /// The keyring could not be read at launch: the password is unknown, not empty.
    /// An unrelated settings save must leave the keyring entry alone until the user
    /// types a password, which is an explicit choice.
    password_unread: bool,
    /// The last settings write failed, so the page does not claim the choice persisted.
    save_error: Option<String>,
    publisher: Option<Box<dyn StatusPublisher>>,
    last: Option<StatusSnapshot>,
    status: PublisherStatus,
    started: bool,
    ticking: bool,
}

impl StatusBridge {
    pub fn load(store: &Store) -> Self {
        let (settings, password_in_keyring, password_unread) = load_settings(store);
        StatusBridge {
            settings,
            password_in_keyring,
            password_unread,
            save_error: None,
            publisher: None,
            last: None,
            status: PublisherStatus::default(),
            started: false,
            ticking: false,
        }
    }

    pub fn settings(&self) -> &MqttSettings {
        &self.settings
    }

    /// Whether the one second tick has anything to do.
    pub fn is_live(&self) -> bool {
        self.publisher.is_some()
    }

    /// The connection state the settings page shows. A failed settings write is carried
    /// as the error line, so it stays visible next to the connection state.
    pub fn status(&self) -> PublisherStatus {
        let mut status = self.status.clone();
        if let Some(error) = &self.save_error {
            status.last_error = Some(error.clone());
        }
        status
    }

    /// The camera and microphone switches that arrived since the last look.
    pub fn take_commands(&self) -> Vec<StatusCommand> {
        self.publisher
            .as_ref()
            .map(|publisher| publisher.take_commands())
            .unwrap_or_default()
    }

    /// Connects with the saved settings. Called once as the window opens.
    pub fn start(&mut self, account: Option<&str>, runtime: tokio::runtime::Handle) {
        if self.started {
            return;
        }
        self.started = true;
        self.reconnect(account, runtime);
    }

    /// Persists new settings and replaces the connection when they changed. `edited`
    /// says the user typed the password in this save, so clearing it is an explicit
    /// choice even when the field already showed empty.
    pub fn save(
        &mut self,
        settings: MqttSettings,
        password_edited: bool,
        store: &Store,
        account: Option<&str>,
        runtime: tokio::runtime::Handle,
    ) {
        self.save_with(
            settings,
            password_edited,
            &StoreSides(store),
            account,
            runtime,
        );
    }

    fn save_with(
        &mut self,
        mut settings: MqttSettings,
        password_edited: bool,
        sides: &dyn PasswordSides,
        account: Option<&str>,
        runtime: tokio::runtime::Handle,
    ) {
        // A launch that skipped the read leaves the password unknown. A host added now
        // must pick the saved entry up before the reconnect, instead of connecting with
        // the empty document and deleting what the keyring holds.
        if !password_edited && self.password_unread {
            self.adopt_keyring_password(&mut settings, sides);
        }
        let changed = settings != self.settings || password_edited;
        let password_changed = password_edited || settings.password != self.settings.password;
        self.settings = settings;
        // An explicit edit is a choice; every other save leaves an unread keyring entry
        // alone instead of deleting it as if it had been cleared.
        if password_edited {
            self.password_unread = false;
        }
        // The keyring is touched when the password changed, and while the fallback owns it
        // in case the keyring works again; every other field edit must not unlock it.
        let handoff = password_changed || (!self.password_unread && !self.password_in_keyring);
        let stored = if handoff && !self.password_unread {
            self.handoff_password(sides)
        } else {
            self.store_document(sides)
        };
        // A failed write leaves the page showing Off while the database still says On;
        // say so instead of pretending the choice was recorded.
        self.save_error = (!stored).then(|| {
            "the settings could not be saved; they may return on the next launch".to_owned()
        });
        if !stored {
            log::warn!("MQTT settings could not be saved");
        }
        if changed && self.started {
            self.reconnect(account, runtime);
        }
    }

    /// Moves the password to the keyring in the only order that survives an exit between
    /// the writes, then stores the document. Returns whether the document was stored.
    ///
    /// The document keeps the submitted password before the owner marker names it, so an
    /// exit right after that marker finds the value instead of reading an empty document
    /// as an explicit clear and deleting the entry. The marker moves back to the keyring
    /// only after the keyring really has the value, and the document copy is cleared only
    /// then, so a failed write stays the fallback a launch reads and retries.
    fn handoff_password(&mut self, sides: &dyn PasswordSides) -> bool {
        if !sides.save_document(&self.settings, true) || !sides.record_owner(false) {
            // Nothing moved: the next save must try the whole handoff again, not clear a
            // copy the keyring never received.
            self.password_in_keyring = false;
            return false;
        }
        let in_keyring = self.write_keyring(sides);
        self.password_in_keyring = in_keyring;
        let recorded = in_keyring && sides.record_owner(true);
        sides.save_document(&self.settings, !recorded)
    }

    /// Stores the document without moving the password. Its copy is cleared only while the
    /// keyring owns the value and the marker that says so was recorded, retried here
    /// because a failed marker write must not be forgotten by the next save.
    fn store_document(&self, sides: &dyn PasswordSides) -> bool {
        let clear = !self.password_unread && self.password_in_keyring && sides.record_owner(true);
        sides.save_document(&self.settings, !clear)
    }

    /// Reads the keyring for a password the launch did not read, because no server was
    /// configured then. The submitted host decides whether to read at all, and the owner
    /// marker decides what wins: the document is the latest choice after a failed keyring
    /// write, so it is retried into the keyring instead of being replaced by an older
    /// entry. Only the keyring is touched; the enclosing save stores the document.
    fn adopt_keyring_password(&mut self, submitted: &mut MqttSettings, sides: &dyn PasswordSides) {
        if !submitted.has_server() {
            return;
        }
        let key = submitted.credential_key();
        if sides.owner_is_document() {
            // Move the committed value across as a launch does; an empty value is a
            // committed clear, which removes the entry.
            let moved = sides.write_keyring(key, &submitted.password).is_ok();
            self.password_in_keyring = moved && sides.record_owner(true);
            self.password_unread = false;
            return;
        }
        match sides.read_keyring(key) {
            Ok(Some(password)) => {
                submitted.password = password;
                self.password_in_keyring = true;
                self.password_unread = false;
            }
            Ok(None) => {
                // No entry and the document does not own the choice: nothing to adopt.
                // The document keeps whatever it has and the enclosing save stores it as
                // the fallback, instead of clearing it before the keyring has it.
                self.password_in_keyring = false;
                self.password_unread = false;
            }
            // Still unreadable: keep the unknown state and try again on the next save.
            Err(_) => {}
        }
    }

    /// Writes the password to the OS keyring. Returns whether the keyring owns it; an empty
    /// password removes the entry and counts as owned. When the keyring is unavailable (no
    /// Secret Service, a failed unlock) the document keeps it as the fallback that
    /// [`load_settings`] reads.
    fn write_keyring(&self, sides: &dyn PasswordSides) -> bool {
        match sides.write_keyring(self.settings.credential_key(), &self.settings.password) {
            Ok(()) => true,
            Err(error) => {
                log::warn!("MQTT password kept in the local settings, keyring failed: {error}");
                false
            }
        }
    }

    /// Sends the snapshot when it changed, then reads the connection state back.
    /// Returns whether the settings page should redraw. A `None` snapshot means the
    /// presence is not known yet, so nothing is published and no sensor goes stale.
    pub fn tick(&mut self, snapshot: Option<StatusSnapshot>) -> bool {
        let mut changed = false;
        if let Some(snapshot) = snapshot.filter(|snapshot| self.last != Some(*snapshot)) {
            self.last = Some(snapshot);
            if let Some(publisher) = &self.publisher {
                publisher.publish(&snapshot);
            }
            changed = true;
        }
        let status = self
            .publisher
            .as_ref()
            .map(|publisher| publisher.status())
            .unwrap_or_default();
        if status != self.status {
            self.status = status;
            changed = true;
        }
        changed
    }

    /// Ends the publisher and starts its final off publish. The task is detached, so a
    /// quit waits for it with [`integrations::mqtt::wait_for_shutdown`].
    pub fn stop(&mut self) {
        self.publisher = None;
        self.started = false;
        self.last = None;
        self.status = PublisherStatus::default();
    }

    fn reconnect(&mut self, account: Option<&str>, runtime: tokio::runtime::Handle) {
        // Dropping the old publisher closes its channel. A new session on the same broker
        // takes over first, so the old task does not remove the entities the new one just
        // announced. Turning publishing off leaves no new session, so the old one cleans up.
        self.publisher = None;
        self.status = PublisherStatus::default();
        self.last = None;
        if !self.settings.is_live() {
            return;
        }
        self.publisher = MqttPublisher::start(
            self.settings.clone(),
            account,
            MqttDevice::new(app_base::app_name().into_owned(), env!("CARGO_PKG_VERSION")),
            runtime,
        )
        .map(|publisher| Box::new(publisher) as Box<dyn StatusPublisher>);
    }
}

impl AppState {
    pub fn mqtt_settings(&self) -> MqttSettings {
        self.status_bridge.settings().clone()
    }

    pub fn mqtt_status(&self) -> PublisherStatus {
        self.status_bridge.status()
    }

    /// The state the sensors show right now. `None` while the app is still signing in or
    /// the directory has not loaded the own presence: publishing "offline" then would
    /// claim that the app is closed.
    pub fn status_snapshot(&self) -> Option<StatusSnapshot> {
        let presence = match self.connection {
            ConnectionState::Online => {
                let kind = self.own_presence_kind();
                if kind == PresenceKind::Unknown {
                    return None;
                }
                user_presence(kind)
            }
            ConnectionState::Connecting => return None,
            // The session is gone and the directory cache still reports the last kind,
            // which is not a session any more: the app is open, but nobody is online.
            // This is `offline`, not the `invisible` a user chooses in Teams.
            _ => UserPresence::Offline,
        };
        Some(snapshot_for(
            presence,
            self.call.as_ref().map(|call| &call.model),
            self.rings.is_ringing(),
        ))
    }

    /// Persists the settings page and reconnects when the server changed. `password_edited`
    /// says the user typed the password, so clearing it is explicit even when the field
    /// already looked empty.
    pub fn save_mqtt_settings(
        &mut self,
        settings: MqttSettings,
        password_edited: bool,
        cx: &mut Context<Self>,
    ) {
        let account = self.account.name().map(str::to_owned);
        self.status_bridge.save(
            settings,
            password_edited,
            &self.store,
            account.as_deref(),
            app_base::runtime::handle(),
        );
        let snapshot = self.status_snapshot();
        self.status_bridge.tick(snapshot);
        self.ensure_status_tick(cx);
        cx.notify();
    }

    /// Applies the camera, microphone and raise-hand switches that arrived over MQTT,
    /// at the same limits as the in-call buttons.
    pub fn apply_status_commands(&mut self, cx: &mut Context<Self>) {
        for command in self.status_bridge.take_commands() {
            match command {
                StatusCommand::SetCamera { on } => self.set_call_camera(on, cx),
                StatusCommand::SetMicrophone { on } => self.set_call_muted(!on, cx),
                StatusCommand::SetHand { raised } => self.set_call_hand_raised(raised, cx),
            }
        }
    }

    /// Connects the saved server and publishes on every change of presence or call.
    /// Called once when the main window opens. The demo must not publish its fixtures to a
    /// broker that the real account saved.
    pub fn start_status_publisher(&mut self, cx: &mut Context<Self>) {
        if self.mode.demo {
            return;
        }
        let account = self.account.name().map(str::to_owned);
        self.status_bridge
            .start(account.as_deref(), app_base::runtime::handle());
        let snapshot = self.status_snapshot();
        self.status_bridge.tick(snapshot);
        self.ensure_status_tick(cx);
    }

    /// Ends the publisher so its final off publish starts before the process leaves.
    pub fn stop_status_publisher(&mut self) {
        self.status_bridge.stop();
    }

    /// Starts the one second tick while a publisher exists. It stops by itself when the
    /// server is turned off, so a user without MQTT pays for nothing.
    fn ensure_status_tick(&mut self, cx: &mut Context<Self>) {
        if self.status_bridge.ticking || !self.status_bridge.is_live() {
            return;
        }
        self.status_bridge.ticking = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let keep = this.update(cx, |state, cx| {
                    if !state.status_bridge.is_live() {
                        return false;
                    }
                    state.apply_status_commands(cx);
                    let snapshot = state.status_snapshot();
                    if state.status_bridge.tick(snapshot) {
                        cx.notify();
                    }
                    true
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
            }
            let _ = this.update(cx, |state, _| state.status_bridge.ticking = false);
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use calling::{AudioDevice, CallState, CameraDevice, ShareKind, ShareSource};

    // Not `use super::*`: the module that owns this file glob-imports `gpui_kit`, and
    // that glob would bring gpui's `test` module along, which shadows `#[test]`.
    use super::{
        CallKind, CallModel, CameraStatus, MicrophoneStatus, MqttSettings, PresenceKind,
        PublisherStatus, StatusBridge, StatusCommand, StatusPublisher, StatusSnapshot,
        UserPresence, camera_status, hand_raised, in_call, load_settings, meeting,
        microphone_status, password_owner_is_document, remember_password_owner, sharing_screen,
        snapshot_for, user_presence,
    };

    fn call(kind: CallKind) -> CallModel {
        let mut model = CallModel::test();
        model.kind = kind;
        model.state = CallState::Connected {
            since: Instant::now(),
        };
        model.devices.inputs = vec![AudioDevice {
            index: 0,
            guid: "mic".to_owned(),
            name: "Microphone".to_owned(),
        }];
        model.cameras = vec![CameraDevice {
            key: "cam".to_owned(),
            name: "Camera".to_owned(),
        }];
        model
    }

    #[derive(Clone, Default)]
    struct FakePublisher {
        published: Arc<Mutex<Vec<StatusSnapshot>>>,
        commands: Arc<Mutex<Vec<StatusCommand>>>,
        status: Arc<Mutex<PublisherStatus>>,
    }

    impl StatusPublisher for FakePublisher {
        fn publish(&self, status: &StatusSnapshot) {
            self.published.lock().unwrap().push(*status);
        }

        fn take_commands(&self) -> Vec<StatusCommand> {
            std::mem::take(&mut *self.commands.lock().unwrap())
        }

        fn status(&self) -> PublisherStatus {
            self.status.lock().unwrap().clone()
        }
    }

    fn bridge(publisher: FakePublisher) -> StatusBridge {
        StatusBridge {
            settings: MqttSettings::default(),
            password_in_keyring: false,
            password_unread: false,
            save_error: None,
            publisher: Some(Box::new(publisher)),
            last: None,
            status: PublisherStatus::default(),
            started: true,
            ticking: false,
        }
    }

    /// A fake database and keyring, so a single failed write can be checked. The order of
    /// the writes is what keeps an exit in the middle from losing the only copy of a
    /// password, and the real keyring cannot be made to fail on demand.
    #[derive(Clone, Default)]
    struct FakeSides {
        document: Arc<Mutex<Option<MqttSettings>>>,
        owner_document: Arc<Mutex<bool>>,
        keyring: Arc<Mutex<Option<String>>>,
        /// The one write that fails, by name.
        fail: Arc<Mutex<Option<&'static str>>>,
        /// Every write, in the order it was attempted.
        wrote: Arc<Mutex<Vec<&'static str>>>,
    }

    impl FakeSides {
        fn with(keyring: Option<&str>, document: &MqttSettings, owner_document: bool) -> Self {
            let sides = FakeSides::default();
            *sides.keyring.lock().unwrap() = keyring.map(str::to_owned);
            *sides.document.lock().unwrap() = Some(document.clone());
            *sides.owner_document.lock().unwrap() = owner_document;
            sides
        }

        fn failing(self, step: &'static str) -> Self {
            *self.fail.lock().unwrap() = Some(step);
            self
        }

        fn fails(&self, step: &str) -> bool {
            let mut fail = self.fail.lock().unwrap();
            if fail.as_deref() == Some(step) {
                *fail = None;
                return true;
            }
            false
        }

        fn keyring(&self) -> Option<String> {
            self.keyring.lock().unwrap().clone()
        }

        fn document(&self) -> MqttSettings {
            self.document.lock().unwrap().clone().expect("stored")
        }

        fn document_owns(&self) -> bool {
            *self.owner_document.lock().unwrap()
        }

        fn wrote(&self) -> Vec<&'static str> {
            self.wrote.lock().unwrap().clone()
        }
    }

    impl super::PasswordSides for FakeSides {
        fn owner_is_document(&self) -> bool {
            self.document_owns()
        }

        fn record_owner(&self, in_keyring: bool) -> bool {
            let step = if in_keyring {
                "marker_keyring"
            } else {
                "marker_document"
            };
            self.wrote.lock().unwrap().push(step);
            if self.fails(step) {
                return false;
            }
            *self.owner_document.lock().unwrap() = !in_keyring;
            true
        }

        fn save_document(&self, settings: &MqttSettings, with_password: bool) -> bool {
            self.wrote.lock().unwrap().push("document");
            if self.fails("document") {
                return false;
            }
            let mut document = settings.clone();
            if !with_password {
                document.password.clear();
            }
            *self.document.lock().unwrap() = Some(document);
            true
        }

        fn read_keyring(&self, _key: &str) -> Result<Option<String>, String> {
            if self.fails("read") {
                return Err("unreadable".to_owned());
            }
            Ok(self.keyring())
        }

        fn write_keyring(&self, _key: &str, password: &str) -> Result<(), String> {
            self.wrote.lock().unwrap().push("keyring");
            if self.fails("keyring") {
                return Err("failed".to_owned());
            }
            *self.keyring.lock().unwrap() = (!password.is_empty()).then(|| password.to_owned());
            Ok(())
        }
    }

    fn password_bridge(settings: MqttSettings, in_keyring: bool, unread: bool) -> StatusBridge {
        let mut bridge = bridge(FakePublisher::default());
        bridge.settings = settings;
        bridge.password_in_keyring = in_keyring;
        bridge.password_unread = unread;
        // Not started, so a save never reconnects; the runtime handle is unused.
        bridge.started = false;
        bridge
    }

    fn unused_runtime() -> tokio::runtime::Handle {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .handle()
            .clone()
    }

    fn server(password: &str) -> MqttSettings {
        MqttSettings {
            enabled: true,
            host: "broker.local".to_owned(),
            password: password.to_owned(),
            install_id: "install".to_owned(),
            ..MqttSettings::default()
        }
    }

    #[test]
    fn the_password_moves_to_the_keyring_only_after_the_document_has_it() {
        let stored = server("");
        let sides = FakeSides::with(Some("P1"), &stored, false);
        let mut bridge = password_bridge(stored, true, false);

        bridge.save_with(server("P2"), true, &sides, None, unused_runtime());

        assert_eq!(
            sides.wrote(),
            vec![
                "document",
                "marker_document",
                "keyring",
                "marker_keyring",
                "document"
            ],
            "the fallback is written before the marker, and cleared after the marker"
        );
        assert_eq!(sides.keyring().as_deref(), Some("P2"));
        assert!(!sides.document_owns());
        assert_eq!(sides.document().password, "");
    }

    #[test]
    fn a_failed_document_write_stops_the_handoff() {
        let stored = server("");
        let sides = FakeSides::with(Some("P1"), &stored, false).failing("document");
        let mut bridge = password_bridge(stored, true, false);

        bridge.save_with(server("P2"), true, &sides, None, unused_runtime());

        // The document never got P2, so neither the keyring nor its marker may claim it.
        assert_eq!(sides.keyring().as_deref(), Some("P1"));
        assert!(!sides.document_owns());
        assert_eq!(sides.wrote(), vec!["document"]);
        assert!(!bridge.password_in_keyring);
    }

    #[test]
    fn a_failed_marker_write_keeps_the_document_copy() {
        let stored = server("");
        let sides = FakeSides::with(Some("P1"), &stored, false).failing("marker_keyring");
        let mut bridge = password_bridge(stored, true, false);

        // The keyring took P2 but the marker that would let the document copy go was not
        // written: P2 stays in the document, or a launch would read an empty document as
        // an explicit clear and delete the entry.
        bridge.save_with(server("P2"), true, &sides, None, unused_runtime());

        assert_eq!(sides.keyring().as_deref(), Some("P2"));
        assert!(sides.document_owns());
        assert_eq!(sides.document().password, "P2");

        // A later, unrelated save retries the marker before it clears anything.
        bridge.save_with(server("P2"), false, &sides, None, unused_runtime());

        assert!(!sides.document_owns());
        assert_eq!(sides.document().password, "");
        assert_eq!(sides.keyring().as_deref(), Some("P2"));
    }

    #[test]
    fn a_restored_host_reads_the_keyring_for_the_submitted_server() {
        let sides = FakeSides::with(Some("P1"), &MqttSettings::default(), false);
        let mut bridge = password_bridge(MqttSettings::default(), false, true);

        // The launch skipped the read because no server was configured; adding one now
        // must connect with the saved password, not with the empty document.
        bridge.save_with(server(""), false, &sides, None, unused_runtime());

        assert_eq!(bridge.settings().password, "P1");
        assert_eq!(sides.keyring().as_deref(), Some("P1"));
        assert!(!bridge.password_unread);
    }

    #[test]
    fn the_document_password_is_never_replaced_by_an_older_entry() {
        let document = server("P2");
        let sides = FakeSides::with(Some("P1"), &document, true);
        let mut bridge = password_bridge(MqttSettings::default(), false, true);

        // The document holds the replacement whose keyring write failed, so it wins over
        // the old entry instead of being replaced by it.
        bridge.save_with(document.clone(), false, &sides, None, unused_runtime());

        assert_eq!(bridge.settings().password, "P2");
        assert_eq!(sides.keyring().as_deref(), Some("P2"));
        assert!(!sides.document_owns());
    }

    #[test]
    fn an_empty_keyring_keeps_the_document_fallback() {
        let document = server("P2");
        let sides = FakeSides::with(None, &document, false);
        let mut bridge = password_bridge(MqttSettings::default(), false, true);

        // No entry: the fallback is moved to the keyring, never dropped from both sides.
        bridge.save_with(document.clone(), false, &sides, None, unused_runtime());

        assert_eq!(sides.keyring().as_deref(), Some("P2"));
        assert_eq!(bridge.settings().password, "P2");
        assert!(!sides.document_owns());
    }

    #[test]
    fn presence_maps_to_the_five_sensor_states() {
        assert_eq!(
            user_presence(PresenceKind::Available),
            UserPresence::Connected
        );
        assert_eq!(user_presence(PresenceKind::Busy), UserPresence::Busy);
        assert_eq!(
            user_presence(PresenceKind::DoNotDisturb),
            UserPresence::Busy
        );
        assert_eq!(user_presence(PresenceKind::Away), UserPresence::Away);
        assert_eq!(user_presence(PresenceKind::OutOfOffice), UserPresence::Away);
        assert_eq!(
            user_presence(PresenceKind::Offline),
            UserPresence::Invisible
        );
        assert_eq!(user_presence(PresenceKind::Unknown), UserPresence::Offline);
    }

    #[test]
    fn outside_a_call_camera_and_microphone_are_off() {
        assert_eq!(camera_status(None), CameraStatus::Off);
        assert_eq!(microphone_status(None), MicrophoneStatus::Off);
        assert!(!in_call(None));
    }

    #[test]
    fn a_connected_call_reports_its_devices() {
        let call = call(CallKind::Direct);
        assert_eq!(camera_status(Some(&call)), CameraStatus::Off);
        assert_eq!(microphone_status(Some(&call)), MicrophoneStatus::On);

        let mut muted = self::call(CallKind::Direct);
        muted.muted = true;
        assert_eq!(microphone_status(Some(&muted)), MicrophoneStatus::Muted);

        let mut audio_off = self::call(CallKind::Direct);
        audio_off.audio_off = true;
        assert_eq!(microphone_status(Some(&audio_off)), MicrophoneStatus::Muted);

        let mut listen_only = self::call(CallKind::Direct);
        listen_only.listen_only = true;
        assert_eq!(
            microphone_status(Some(&listen_only)),
            MicrophoneStatus::Muted
        );

        let mut camera = self::call(CallKind::Direct);
        camera.camera_on = true;
        assert_eq!(camera_status(Some(&camera)), CameraStatus::InUse);

        let mut no_camera = self::call(CallKind::Direct);
        no_camera.cameras.clear();
        assert_eq!(camera_status(Some(&no_camera)), CameraStatus::NoCamera);
    }

    #[test]
    fn a_call_without_inputs_has_no_microphone() {
        let mut call = call(CallKind::Direct);
        call.devices.inputs.clear();
        assert_eq!(
            microphone_status(Some(&call)),
            MicrophoneStatus::NoMicrophone
        );
    }

    #[test]
    fn any_live_call_sets_the_call_sensor() {
        assert!(in_call(Some(&call(CallKind::Meeting))));
        assert!(in_call(Some(&call(CallKind::Direct))));
        assert!(in_call(Some(&call(CallKind::Group))));
        let mut connecting = call(CallKind::Meeting);
        connecting.state = CallState::Connecting;
        assert!(!in_call(Some(&connecting)));
        assert!(!in_call(None));
    }

    #[test]
    fn only_a_live_meeting_sets_the_meeting_sensor() {
        assert!(meeting(Some(&call(CallKind::Meeting))));
        assert!(!meeting(Some(&call(CallKind::Direct))));
        assert!(!meeting(Some(&call(CallKind::Group))));
        let mut connecting = call(CallKind::Meeting);
        connecting.state = CallState::Connecting;
        assert!(!meeting(Some(&connecting)));
        assert!(!meeting(None));
    }

    #[test]
    fn hand_and_sharing_follow_the_running_call() {
        let mut raised = call(CallKind::Meeting);
        raised.own_hand = Some(1);
        assert!(hand_raised(Some(&raised)));
        assert!(!hand_raised(Some(&call(CallKind::Meeting))));
        assert!(!hand_raised(None));

        let mut connecting = call(CallKind::Meeting);
        connecting.state = CallState::Connecting;
        connecting.own_hand = Some(1);
        assert!(!hand_raised(Some(&connecting)));

        let mut direct = call(CallKind::Direct);
        direct.own_hand = Some(1);
        assert!(!hand_raised(Some(&direct)));

        let mut sharing = call(CallKind::Direct);
        sharing.local_share_source = Some(ShareSource {
            id: 7,
            kind: ShareKind::Screen,
            title: String::new(),
        });
        assert!(sharing_screen(Some(&sharing)));
        assert!(!sharing_screen(Some(&call(CallKind::Direct))));
        assert!(!sharing_screen(None));
    }

    #[test]
    fn a_snapshot_combines_presence_with_the_call_and_the_ringing_phone() {
        let mut call = call(CallKind::Meeting);
        call.own_hand = Some(1);
        let snapshot = snapshot_for(user_presence(PresenceKind::Busy), Some(&call), true);
        assert_eq!(snapshot.presence, UserPresence::Busy);
        assert_eq!(snapshot.microphone, MicrophoneStatus::On);
        assert!(snapshot.in_call);
        assert!(snapshot.meeting);
        assert!(snapshot.hand_raised);
        assert!(snapshot.incoming_call);
        assert!(!snapshot.sharing);

        let ringing = snapshot_for(user_presence(PresenceKind::Available), None, true);
        assert!(ringing.incoming_call);
        assert!(!ringing.in_call);
        assert!(!ringing.meeting);
    }

    #[test]
    fn a_reconnecting_call_is_still_a_live_call() {
        let mut call = call(CallKind::Direct);
        call.state = CallState::Reconnecting {
            since: Instant::now(),
        };
        assert!(in_call(Some(&call)));
        assert_eq!(microphone_status(Some(&call)), MicrophoneStatus::On);
    }

    #[test]
    fn equal_snapshots_are_sent_once_and_an_unknown_presence_sends_nothing() {
        let fake = FakePublisher::default();
        let published = fake.published.clone();
        let mut bridge = bridge(fake);
        let snapshot = snapshot_for(user_presence(PresenceKind::Available), None, false);

        assert!(bridge.tick(Some(snapshot)));
        assert!(!bridge.tick(Some(snapshot)));
        assert!(!bridge.tick(None));
        assert_eq!(*published.lock().unwrap(), vec![snapshot]);
    }

    #[test]
    fn the_bridge_hands_over_the_switch_commands_it_received() {
        let fake = FakePublisher::default();
        fake.commands
            .lock()
            .unwrap()
            .push(StatusCommand::SetCamera { on: true });
        let bridge = bridge(fake);

        assert_eq!(
            bridge.take_commands(),
            vec![StatusCommand::SetCamera { on: true }]
        );
        assert!(bridge.take_commands().is_empty());
    }

    #[test]
    fn a_connection_change_asks_the_page_to_redraw() {
        let fake = FakePublisher::default();
        let status = fake.status.clone();
        let mut bridge = bridge(fake);
        let snapshot = snapshot_for(user_presence(PresenceKind::Available), None, false);

        assert!(bridge.tick(Some(snapshot)));
        status.lock().unwrap().connected = true;
        assert!(bridge.tick(Some(snapshot)));
        assert!(bridge.status().connected);
        assert!(!bridge.tick(Some(snapshot)));
    }

    #[test]
    fn a_document_without_a_server_keeps_the_password_unknown() {
        use store::Store;

        let store = Store::open_in_memory().unwrap();
        MqttSettings::default().save(&store);
        // The keyring was skipped, which is not the same as a known empty password: a
        // later save must not delete a saved entry because this launch did not look.
        let (settings, in_keyring, unread) = load_settings(&store);
        assert!(!settings.has_server());
        assert!(!in_keyring);
        assert!(unread);
    }

    #[test]
    fn the_document_owns_the_password_after_a_failed_keyring_write() {
        use store::Store;

        let store = Store::open_in_memory().unwrap();
        assert!(!password_owner_is_document(&store));
        assert!(remember_password_owner(&store, false));
        assert!(password_owner_is_document(&store));
        assert!(remember_password_owner(&store, true));
        assert!(!password_owner_is_document(&store));
    }

    #[gpui_kit::test]
    fn a_signed_out_app_is_offline_and_not_invisible(cx: &mut gpui_kit::TestAppContext) {
        use crate::app_state::{AppState, Mode};
        use crate::backend::ConnectionState;
        use gpui_kit::AppContext as _;
        use store::Store;

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, _| {
                // No session: the app is open, but nobody is online. That is `offline`,
                // not the `invisible` a user chooses in Teams.
                state.connection = ConnectionState::LoginRequired;
                assert_eq!(
                    state.status_snapshot().map(|snapshot| snapshot.presence),
                    Some(UserPresence::Offline)
                );
                // While signing in nothing is claimed at all.
                state.connection = ConnectionState::Connecting;
                assert!(state.status_snapshot().is_none());
            });
        });
    }
}
