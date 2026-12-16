//! The bridge between Teams state and the outgoing status integrations (ADR 0043).
//!
//! [`StatusBridge`] owns the saved MQTT settings and the live publisher. A one second
//! tick turns the current presence, call and ringing phone into a [`StatusSnapshot`] and
//! hands it to the publisher; the publisher deduplicates it, so an idle session sends
//! nothing.

use std::time::Duration;

use gpui_kit::*;
use integrations::mqtt::{MqttDevice, MqttPublisher, MqttSettings};
use integrations::status::{
    CameraStatus, MicrophoneStatus, PublisherStatus, StatusCommand, StatusPublisher,
    StatusSnapshot, UserPresence,
};
use store::Store;

use crate::app_state::AppState;
use crate::call::{CallKind, CallModel};
use crate::data::PresenceKind;

/// How often the published state is compared with the last one.
pub const TICK: Duration = Duration::from_secs(1);

/// The user's presence reduced to the states the presence sensor offers. An offline user
/// is still running the app, so the sensor says "invisible"; "offline" is what a closed
/// app leaves behind.
pub fn user_presence(kind: PresenceKind) -> UserPresence {
    match kind {
        PresenceKind::Available => UserPresence::Connected,
        PresenceKind::Busy | PresenceKind::DoNotDisturb => UserPresence::Busy,
        PresenceKind::Away | PresenceKind::OutOfOffice => UserPresence::Away,
        PresenceKind::Offline => UserPresence::Invisible,
        PresenceKind::Unknown => UserPresence::Offline,
    }
}

/// The camera the running call uses, or none outside a call.
pub fn camera_status(model: Option<&CallModel>) -> CameraStatus {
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
pub fn microphone_status(model: Option<&CallModel>) -> MicrophoneStatus {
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
pub fn in_call(model: Option<&CallModel>) -> bool {
    model.is_some_and(CallModel::is_live)
}

/// A meeting that has started, as opposed to a one-to-one or group call.
pub fn meeting(model: Option<&CallModel>) -> bool {
    model.is_some_and(|model| model.kind == CallKind::Meeting && model.is_live())
}

/// The local user's hand, raised in a running meeting or group call.
pub fn hand_raised(model: Option<&CallModel>) -> bool {
    model.is_some_and(|model| {
        model.is_active() && model.has_reaction_controls() && model.own_hand.is_some()
    })
}

/// The local user is sharing their screen in the running call.
pub fn sharing_screen(model: Option<&CallModel>) -> bool {
    model.is_some_and(|model| model.is_live() && model.local_share_source.is_some())
}

/// The snapshot the application publishes for a presence, a call and the ringing phone.
pub fn snapshot_for(
    presence: PresenceKind,
    model: Option<&CallModel>,
    incoming_call: bool,
) -> StatusSnapshot {
    StatusSnapshot {
        presence: user_presence(presence),
        camera: camera_status(model),
        microphone: microphone_status(model),
        in_call: in_call(model),
        meeting: meeting(model),
        hand_raised: hand_raised(model),
        sharing: sharing_screen(model),
        incoming_call,
    }
}

/// The saved settings, the live publisher and its last state.
pub struct StatusBridge {
    settings: MqttSettings,
    publisher: Option<Box<dyn StatusPublisher>>,
    last: Option<StatusSnapshot>,
    status: PublisherStatus,
    started: bool,
}

impl StatusBridge {
    pub fn load(store: &Store) -> Self {
        StatusBridge {
            settings: MqttSettings::load(store),
            publisher: None,
            last: None,
            status: PublisherStatus::default(),
            started: false,
        }
    }

    pub fn settings(&self) -> &MqttSettings {
        &self.settings
    }

    /// The connection state the settings page shows.
    pub fn status(&self) -> PublisherStatus {
        self.status.clone()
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

    /// Persists new settings and replaces the connection when they changed.
    pub fn save(
        &mut self,
        settings: MqttSettings,
        store: &Store,
        account: Option<&str>,
        runtime: tokio::runtime::Handle,
    ) {
        let changed = settings != self.settings;
        self.settings = settings;
        self.settings.save(store);
        if changed && self.started {
            self.reconnect(account, runtime);
        }
    }

    /// Sends the snapshot when it changed, then reads the connection state back.
    /// Returns whether the settings page should redraw.
    pub fn tick(&mut self, snapshot: StatusSnapshot) -> bool {
        let mut changed = false;
        if self.last != Some(snapshot) {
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
            MqttDevice::new(device_name(account), env!("CARGO_PKG_VERSION")),
            runtime,
        )
        .map(|publisher| Box::new(publisher) as Box<dyn StatusPublisher>);
    }
}

fn device_name(account: Option<&str>) -> String {
    match account {
        Some(name) => format!("{} ({name})", app_base::APP_NAME),
        None => app_base::APP_NAME.to_owned(),
    }
}

impl AppState {
    pub fn mqtt_settings(&self) -> MqttSettings {
        self.status_bridge.settings().clone()
    }

    pub fn mqtt_status(&self) -> PublisherStatus {
        self.status_bridge.status()
    }

    /// The state the sensors show right now.
    pub fn status_snapshot(&self) -> StatusSnapshot {
        snapshot_for(
            self.own_presence_kind(),
            self.call.as_ref().map(|call| &call.model),
            self.rings.is_ringing(),
        )
    }

    /// Persists the settings page and reconnects when the server changed.
    pub fn save_mqtt_settings(&mut self, settings: MqttSettings, cx: &mut Context<Self>) {
        let account = self.account.name().map(str::to_owned);
        self.status_bridge.save(
            settings,
            &self.store,
            account.as_deref(),
            app_base::runtime::handle(),
        );
        let snapshot = self.status_snapshot();
        self.status_bridge.tick(snapshot);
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
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let updated = this.update(cx, |state, cx| {
                    state.apply_status_commands(cx);
                    let snapshot = state.status_snapshot();
                    if state.status_bridge.tick(snapshot) {
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}
