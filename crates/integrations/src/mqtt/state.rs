//! The retained state document and the switches Home Assistant writes back.

use serde_json::json;

use crate::mqtt::settings::MqttTopics;
use crate::status::{StatusCommand, StatusSnapshot};

/// All sensor values in one retained document, so the last will can leave the whole
/// device off when the app dies without saying goodbye.
pub fn state_document(status: &StatusSnapshot) -> String {
    json!({
        "presence": status.presence.as_str(),
        "camera": status.camera.as_str(),
        "microphone": status.microphone.as_str(),
        "in_call": status.in_call,
        "meeting": status.meeting,
        "hand_raised": status.hand_raised,
        "sharing": status.sharing,
        "incoming_call": status.incoming_call,
    })
    .to_string()
}

/// The command a switch payload asks for, or `None` for another topic or payload.
pub fn command(topics: &MqttTopics, topic: &str, payload: &[u8]) -> Option<StatusCommand> {
    let on = switch_state(payload)?;
    if topic == topics.camera_set {
        Some(StatusCommand::SetCamera { on })
    } else if topic == topics.microphone_set {
        Some(StatusCommand::SetMicrophone { on })
    } else if topic == topics.raise_hand_set {
        Some(StatusCommand::SetHand { raised: on })
    } else {
        None
    }
}

/// Home Assistant sends `ON` and `OFF`; a lower-case payload is accepted as well.
fn switch_state(payload: &[u8]) -> Option<bool> {
    let text = std::str::from_utf8(payload).ok()?.trim();
    if text.eq_ignore_ascii_case("on") || text == "1" {
        Some(true)
    } else if text.eq_ignore_ascii_case("off") || text == "0" {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mqtt::settings::MqttSettings;
    use crate::status::{CameraStatus, MicrophoneStatus, UserPresence};

    fn topics() -> MqttTopics {
        MqttSettings {
            topic_prefix: "teams".to_owned(),
            ..MqttSettings::default()
        }
        .topics(Some("work"))
    }

    #[test]
    fn the_document_carries_every_sensor_value() {
        let status = StatusSnapshot {
            presence: UserPresence::Invisible,
            camera: CameraStatus::InUse,
            microphone: MicrophoneStatus::Muted,
            in_call: true,
            meeting: true,
            hand_raised: true,
            sharing: true,
            incoming_call: true,
        };
        let document: serde_json::Value = serde_json::from_str(&state_document(&status)).unwrap();
        assert_eq!(document["presence"], "invisible");
        assert_eq!(document["camera"], "in_use");
        assert_eq!(document["microphone"], "muted");
        assert_eq!(document["in_call"], true);
        assert_eq!(document["meeting"], true);
        assert_eq!(document["hand_raised"], true);
        assert_eq!(document["sharing"], true);
        assert_eq!(document["incoming_call"], true);
    }

    #[test]
    fn the_off_document_matches_the_shutdown_snapshot() {
        let document: serde_json::Value =
            serde_json::from_str(&state_document(&StatusSnapshot::OFF)).unwrap();
        assert_eq!(document["presence"], "offline");
        assert_eq!(document["camera"], "off");
        assert_eq!(document["microphone"], "off");
        assert_eq!(document["in_call"], false);
        assert_eq!(document["meeting"], false);
        assert_eq!(document["hand_raised"], false);
        assert_eq!(document["sharing"], false);
        assert_eq!(document["incoming_call"], false);
    }

    #[test]
    fn switches_map_to_camera_microphone_and_hand_commands() {
        let topics = topics();
        assert_eq!(
            command(&topics, &topics.camera_set, b"ON"),
            Some(StatusCommand::SetCamera { on: true })
        );
        assert_eq!(
            command(&topics, &topics.camera_set, b"OFF"),
            Some(StatusCommand::SetCamera { on: false })
        );
        assert_eq!(
            command(&topics, &topics.microphone_set, b"on"),
            Some(StatusCommand::SetMicrophone { on: true })
        );
        assert_eq!(
            command(&topics, &topics.microphone_set, b"off"),
            Some(StatusCommand::SetMicrophone { on: false })
        );
        assert_eq!(
            command(&topics, &topics.raise_hand_set, b"ON"),
            Some(StatusCommand::SetHand { raised: true })
        );
        assert_eq!(
            command(&topics, &topics.raise_hand_set, b"OFF"),
            Some(StatusCommand::SetHand { raised: false })
        );
        assert_eq!(
            command(&topics, &topics.camera_set, b"1"),
            Some(StatusCommand::SetCamera { on: true })
        );
        assert_eq!(
            command(&topics, &topics.camera_set, b"0"),
            Some(StatusCommand::SetCamera { on: false })
        );
    }

    #[test]
    fn another_topic_or_payload_is_ignored() {
        let topics = topics();
        assert_eq!(command(&topics, "teams/other/state", b"ON"), None);
        assert_eq!(command(&topics, &topics.camera_set, b"maybe"), None);
        assert_eq!(command(&topics, &topics.camera_set, b""), None);
    }
}
