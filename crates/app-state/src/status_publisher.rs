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
        let changed = settings != self.settings || password_edited;
        let mut settings = settings;
        // A launch that skipped the read leaves the password unknown. Re-adding a host
        // must pick the saved entry up again instead of persisting an empty password and
        // deleting it, unless the user typed a new one in this save.
        if !password_edited && self.password_unread {
            self.adopt_keyring_password(store);
            settings.password = self.settings.password.clone();
        }
        let password_changed = password_edited || settings.password != self.settings.password;
        self.settings = settings;
        // An explicit edit is a choice; every other save leaves an unread keyring entry
        // alone instead of deleting it as if it had been cleared.
        if password_edited {
            self.password_unread = false;
        }
        // Only touch the keyring when the password changed, or while the fallback owns
        // it and the keyring may work now: every other field edit must not unlock it
        // again. The owner marker keeps a stale entry from winning on the next launch.
        let mut clear_document = self.password_in_keyring;
        if password_changed || (!self.password_unread && !self.password_in_keyring) {
            // Record the document as owner before the keyring is touched. A crash or a
            // failed keyring write then leaves the document authoritative, so an old
            // entry can never win on the next launch; a success moves it back below.
            remember_password_owner(store, false);
            self.password_in_keyring = self.persist_password();
        }
        if !self.password_unread {
            // Record the owner on every save, so a marker write that failed when the
            // password moved across is retried; the document copy stays until it lands.
            let recorded = remember_password_owner(store, self.password_in_keyring);
            clear_document = self.password_in_keyring && recorded;
        }
        let stored = if clear_document {
            self.settings.save_without_password(store)
        } else {
            self.settings.save(store)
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

    /// Reads the keyring for a password the launch did not read, because no server was
    /// configured then. Keeps the saved entry usable after a host is cleared and added
    /// again, and drops a document copy written before the keyring rule.
    fn adopt_keyring_password(&mut self, store: &Store) {
        if !self.settings.has_server() {
            return;
        }
        match crate::mqtt_credentials::load_password_optional(self.settings.credential_key()) {
            Ok(Some(password)) => {
                self.settings.password = password;
                self.password_in_keyring = true;
                self.password_unread = false;
            }
            Ok(None) => {
                self.password_in_keyring = false;
                self.password_unread = false;
            }
            // Still unreadable: keep the unknown state and try again on the next save.
            Err(_) => return,
        }
        if stores_password(store) && remember_password_owner(store, true) {
            self.settings.save_without_password(store);
        }
    }

    /// Writes the password to the OS keyring. Returns whether the keyring now owns it; an
    /// empty password removes the entry and counts as owned, so the document stays clean.
    /// When the keyring is unavailable (no Secret Service, a failed unlock) the same
    /// document keeps it as the fallback that [`load_settings`] reads.
    fn persist_password(&self) -> bool {
        if self.settings.password.is_empty() {
            if let Err(error) =
                crate::mqtt_credentials::delete_password(self.settings.credential_key())
            {
                log::warn!("could not remove the MQTT password from the keyring: {error}");
                return false;
            }
            return true;
        }
        match crate::mqtt_credentials::store_password(
            self.settings.credential_key(),
            &self.settings.password,
        ) {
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
