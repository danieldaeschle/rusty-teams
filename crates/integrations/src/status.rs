//! The values an integration publishes and the interface every transport implements.

/// The user's own Teams presence, reduced to the states the sensors expose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UserPresence {
    Connected,
    Away,
    Busy,
    /// The user chose "Offline" in Teams: the app runs, but the user hides.
    Invisible,
    /// No session at all, which is also what a closed app leaves behind.
    #[default]
    Offline,
}

impl UserPresence {
    pub fn as_str(self) -> &'static str {
        match self {
            UserPresence::Connected => "connected",
            UserPresence::Away => "away",
            UserPresence::Busy => "busy",
            UserPresence::Invisible => "invisible",
            UserPresence::Offline => "offline",
        }
    }
}

/// The local camera during a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CameraStatus {
    /// The camera is sending video.
    InUse,
    /// No video is sent, either in a call with the camera off or outside a call.
    #[default]
    Off,
    /// The running call has no camera device.
    NoCamera,
}

impl CameraStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            CameraStatus::InUse => "in_use",
            CameraStatus::Off => "off",
            CameraStatus::NoCamera => "no_camera",
        }
    }
}

/// The local microphone during a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MicrophoneStatus {
    /// The call is open and the microphone is not muted.
    On,
    /// The call is open, but the microphone is muted, audio is off, or the call is listen-only.
    Muted,
    /// No call is open.
    #[default]
    Off,
    /// The running call has no microphone device.
    NoMicrophone,
}

impl MicrophoneStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            MicrophoneStatus::On => "on",
            MicrophoneStatus::Muted => "muted",
            MicrophoneStatus::Off => "off",
            MicrophoneStatus::NoMicrophone => "no_microphone",
        }
    }
}

/// What the user's Teams session shows right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatusSnapshot {
    pub presence: UserPresence,
    pub camera: CameraStatus,
    pub microphone: MicrophoneStatus,
    /// Any live call, a meeting or a one-to-one call alike.
    pub in_call: bool,
    /// A live meeting, as opposed to a one-to-one or group call.
    pub meeting: bool,
    /// The local user's hand is raised in the running meeting or group call.
    pub hand_raised: bool,
    /// The local user is sharing their screen in the running call.
    pub sharing: bool,
    /// Someone is calling and the call has not been answered.
    pub incoming_call: bool,
}

impl StatusSnapshot {
    /// Everything off: what a closed app leaves on the broker, by the last will or by
    /// the orderly shutdown before the disconnect.
    pub const OFF: StatusSnapshot = StatusSnapshot {
        presence: UserPresence::Offline,
        camera: CameraStatus::Off,
        microphone: MicrophoneStatus::Off,
        in_call: false,
        meeting: false,
        hand_raised: false,
        sharing: false,
        incoming_call: false,
    };
}

/// A change the other side asked for, handed over on the next
/// [`StatusPublisher::take_commands`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusCommand {
    /// Turn the camera on or off during a call.
    SetCamera { on: bool },
    /// Unmute (`on`) or mute the microphone during a call.
    SetMicrophone { on: bool },
    /// Raise (`true`) or lower the local hand in a meeting or group call.
    SetHand { raised: bool },
}

/// What an integration reports about its own connection, for the settings page.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PublisherStatus {
    pub connected: bool,
    pub last_error: Option<String>,
}

/// A destination for [`StatusSnapshot`], and a source of [`StatusCommand`].
///
/// A new transport implements this trait and the application can publish to it without
/// knowing whether the other side speaks MQTT, REST, Kafka or a plain socket. Calls are
/// non-blocking: a slow or unreachable destination must not hold the user interface.
pub trait StatusPublisher: Send + Sync {
    fn publish(&self, status: &StatusSnapshot);

    /// The commands the destination received since the last call. The application
    /// polls this on its own thread, so a transport never calls into the interface.
    fn take_commands(&self) -> Vec<StatusCommand> {
        Vec::new()
    }

    /// The connection state a settings page may show. Transports that have no connection
    /// keep the default.
    fn status(&self) -> PublisherStatus {
        PublisherStatus::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_value_has_a_stable_slug() {
        assert_eq!(UserPresence::Connected.as_str(), "connected");
        assert_eq!(UserPresence::Away.as_str(), "away");
        assert_eq!(UserPresence::Busy.as_str(), "busy");
        assert_eq!(UserPresence::Invisible.as_str(), "invisible");
        assert_eq!(UserPresence::Offline.as_str(), "offline");
        assert_eq!(CameraStatus::InUse.as_str(), "in_use");
        assert_eq!(CameraStatus::Off.as_str(), "off");
        assert_eq!(CameraStatus::NoCamera.as_str(), "no_camera");
        assert_eq!(MicrophoneStatus::On.as_str(), "on");
        assert_eq!(MicrophoneStatus::Muted.as_str(), "muted");
        assert_eq!(MicrophoneStatus::Off.as_str(), "off");
        assert_eq!(MicrophoneStatus::NoMicrophone.as_str(), "no_microphone");
    }

    #[test]
    fn the_shutdown_snapshot_is_all_off() {
        assert_eq!(StatusSnapshot::OFF, StatusSnapshot::default());
        assert_eq!(StatusSnapshot::OFF.presence, UserPresence::Offline);
        const {
            assert!(!StatusSnapshot::OFF.in_call);
            assert!(!StatusSnapshot::OFF.meeting);
            assert!(!StatusSnapshot::OFF.hand_raised);
            assert!(!StatusSnapshot::OFF.sharing);
            assert!(!StatusSnapshot::OFF.incoming_call);
        }
    }
}
