//! Home Assistant MQTT discovery documents.
//!
//! Every entity reads the one retained state document ([`crate::mqtt::state`]). Presence
//! and in-call are read-only sensors; camera and microphone are switches whose command
//! topics the application subscribes to.

use serde_json::json;

use crate::mqtt::settings::MqttTopics;

/// The device Home Assistant shows the entities under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MqttDevice {
    pub name: String,
    pub manufacturer: String,
    pub model: String,
    pub sw_version: String,
}

impl MqttDevice {
    pub fn new(name: impl Into<String>, sw_version: impl Into<String>) -> Self {
        MqttDevice {
            name: name.into(),
            manufacturer: "Rusty Teams".to_owned(),
            model: "Microsoft Teams client".to_owned(),
            sw_version: sw_version.into(),
        }
    }
}

struct Entity {
    component: &'static str,
    object_id: &'static str,
    name: &'static str,
    icon: &'static str,
    value_template: &'static str,
    device_class: Option<&'static str>,
    options: &'static [&'static str],
    /// The command topic of a switch. `None` for the read-only entities.
    command: Option<fn(&MqttTopics) -> &str>,
}

const ENTITIES: [Entity; 8] = [
    Entity {
        component: "sensor",
        object_id: "presence",
        name: "Presence",
        icon: "mdi:account-circle",
        value_template: "{{ value_json.presence }}",
        device_class: Some("enum"),
        options: &["connected", "away", "busy", "invisible", "offline"],
        command: None,
    },
    Entity {
        component: "switch",
        object_id: "camera",
        name: "Camera",
        icon: "mdi:video",
        value_template: "{{ 'ON' if value_json.camera == 'in_use' else 'OFF' }}",
        device_class: None,
        options: &[],
        command: Some(|topics| &topics.camera_set),
    },
    Entity {
        component: "switch",
        object_id: "microphone",
        name: "Microphone",
        icon: "mdi:microphone",
        value_template: "{{ 'ON' if value_json.microphone == 'on' else 'OFF' }}",
        device_class: None,
        options: &[],
        command: Some(|topics| &topics.microphone_set),
    },
    Entity {
        component: "switch",
        object_id: "raise_hand",
        name: "Raise hand",
        icon: "mdi:hand-back-right",
        value_template: "{{ 'ON' if value_json.hand_raised else 'OFF' }}",
        device_class: None,
        options: &[],
        command: Some(|topics| &topics.raise_hand_set),
    },
    Entity {
        component: "binary_sensor",
        object_id: "in_call",
        name: "In call",
        icon: "mdi:video-account",
        value_template: "{{ 'ON' if value_json.in_call else 'OFF' }}",
        device_class: None,
        options: &[],
        command: None,
    },
    Entity {
        component: "binary_sensor",
        object_id: "meeting",
        name: "Meeting",
        icon: "mdi:account-group",
        value_template: "{{ 'ON' if value_json.meeting else 'OFF' }}",
        device_class: None,
        options: &[],
        command: None,
    },
    Entity {
        component: "binary_sensor",
        object_id: "incoming_call",
        name: "Incoming call",
        icon: "mdi:phone-incoming",
        value_template: "{{ 'ON' if value_json.incoming_call else 'OFF' }}",
        device_class: None,
        options: &[],
        command: None,
    },
    Entity {
        component: "binary_sensor",
        object_id: "sharing",
        name: "Sharing screen",
        icon: "mdi:monitor-share",
        value_template: "{{ 'ON' if value_json.sharing else 'OFF' }}",
        device_class: None,
        options: &[],
        command: None,
    },
];

fn config_topic(node_id: &str, entity: &Entity) -> String {
    format!(
        "homeassistant/{}/{node_id}/{}/config",
        entity.component, entity.object_id
    )
}

/// Every discovery document, one per entity. Publish retained; Home Assistant keeps the
/// entities until an empty payload removes them.
pub fn discovery_messages(
    node_id: &str,
    topics: &MqttTopics,
    device: &MqttDevice,
) -> Vec<(String, String)> {
    ENTITIES
        .iter()
        .map(|entity| {
            let mut payload = json!({
                "name": entity.name,
                "unique_id": format!("{node_id}_{}", entity.object_id),
                "state_topic": topics.state,
                "value_template": entity.value_template,
                "icon": entity.icon,
                "device": {
                    "identifiers": [node_id],
                    "name": device.name,
                    "manufacturer": device.manufacturer,
                    "model": device.model,
                    "sw_version": device.sw_version,
                },
                "origin": {
                    "name": device.manufacturer,
                },
            });
            if let Some(device_class) = entity.device_class {
                payload["device_class"] = json!(device_class);
            }
            if !entity.options.is_empty() {
                payload["options"] = json!(entity.options);
            }
            if let Some(command) = entity.command {
                payload["command_topic"] = json!(command(topics));
                payload["payload_on"] = json!("ON");
                payload["payload_off"] = json!("OFF");
                payload["state_on"] = json!("ON");
                payload["state_off"] = json!("OFF");
            }
            if entity.component == "binary_sensor" {
                payload["payload_on"] = json!("ON");
                payload["payload_off"] = json!("OFF");
            }
            (config_topic(node_id, entity), payload.to_string())
        })
        .collect()
}

/// The discovered entities as empty retained messages, which removes them from Home Assistant.
pub fn removal_messages(node_id: &str) -> Vec<(String, String)> {
    ENTITIES
        .iter()
        .map(|entity| (config_topic(node_id, entity), String::new()))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::mqtt::settings::MqttSettings;

    fn topics() -> MqttTopics {
        MqttSettings {
            topic_prefix: "teams".to_owned(),
            ..MqttSettings::default()
        }
        .topics(Some("work"))
    }

    fn device() -> MqttDevice {
        MqttDevice::new("Rusty Teams (work)", "0.9.0")
    }

    #[test]
    fn discovery_creates_one_sensor_three_switches_and_four_binary_sensors() {
        let messages = discovery_messages("rusty_teams_work", &topics(), &device());
        assert_eq!(messages.len(), 8);
        let topics: Vec<&str> = messages.iter().map(|(topic, _)| topic.as_str()).collect();
        assert!(topics.contains(&"homeassistant/sensor/rusty_teams_work/presence/config"));
        assert!(topics.contains(&"homeassistant/switch/rusty_teams_work/camera/config"));
        assert!(topics.contains(&"homeassistant/switch/rusty_teams_work/microphone/config"));
        assert!(topics.contains(&"homeassistant/switch/rusty_teams_work/raise_hand/config"));
        assert!(topics.contains(&"homeassistant/binary_sensor/rusty_teams_work/in_call/config"));
        assert!(topics.contains(&"homeassistant/binary_sensor/rusty_teams_work/meeting/config"));
        assert!(
            topics.contains(&"homeassistant/binary_sensor/rusty_teams_work/incoming_call/config")
        );
        assert!(topics.contains(&"homeassistant/binary_sensor/rusty_teams_work/sharing/config"));
    }

    #[test]
    fn every_entity_reads_the_state_document() {
        let topics = topics();
        let messages = discovery_messages("rusty_teams_work", &topics, &device());
        let payloads: Vec<Value> = messages
            .iter()
            .map(|(_, payload)| serde_json::from_str(payload).unwrap())
            .collect();
        let by_id = |id: &str| {
            payloads
                .iter()
                .find(|payload| payload["unique_id"] == format!("rusty_teams_work_{id}"))
                .unwrap()
        };
        for id in [
            "presence",
            "camera",
            "microphone",
            "raise_hand",
            "in_call",
            "meeting",
            "incoming_call",
            "sharing",
        ] {
            assert_eq!(by_id(id)["state_topic"], topics.state);
        }
        assert_eq!(
            by_id("presence")["value_template"],
            "{{ value_json.presence }}"
        );
        assert_eq!(
            by_id("raise_hand")["value_template"],
            "{{ 'ON' if value_json.hand_raised else 'OFF' }}"
        );
        assert_eq!(
            by_id("in_call")["value_template"],
            "{{ 'ON' if value_json.in_call else 'OFF' }}"
        );
        assert_eq!(
            by_id("meeting")["value_template"],
            "{{ 'ON' if value_json.meeting else 'OFF' }}"
        );
        assert_eq!(
            by_id("incoming_call")["value_template"],
            "{{ 'ON' if value_json.incoming_call else 'OFF' }}"
        );
        assert_eq!(
            by_id("sharing")["value_template"],
            "{{ 'ON' if value_json.sharing else 'OFF' }}"
        );
        assert_eq!(by_id("presence")["device"]["name"], "Rusty Teams (work)");
    }

    #[test]
    fn the_switches_offer_their_command_topics() {
        let topics = topics();
        let messages = discovery_messages("rusty_teams_work", &topics, &device());
        let payload = |id: &str| {
            let (_, payload) = messages
                .iter()
                .find(|(topic, _)| topic.contains(&format!("/{id}/config")))
                .unwrap();
            serde_json::from_str::<Value>(payload).unwrap()
        };
        assert_eq!(payload("camera")["command_topic"], topics.camera_set);
        assert_eq!(
            payload("microphone")["command_topic"],
            topics.microphone_set
        );
        assert_eq!(
            payload("raise_hand")["command_topic"],
            topics.raise_hand_set
        );
        assert_eq!(payload("camera")["payload_on"], "ON");
        assert_eq!(payload("camera")["payload_off"], "OFF");
        assert_eq!(payload("camera")["state_on"], "ON");
        assert_eq!(payload("presence")["command_topic"], Value::Null);
        assert_eq!(
            payload("presence")["options"],
            json!(["connected", "away", "busy", "invisible", "offline"])
        );
        assert_eq!(payload("in_call")["payload_on"], "ON");
        assert_eq!(payload("in_call")["payload_off"], "OFF");
        assert_eq!(payload("sharing")["payload_on"], "ON");
        assert_eq!(payload("sharing")["payload_off"], "OFF");
    }

    #[test]
    fn every_template_reads_a_field_the_state_document_has() {
        let state: Value =
            serde_json::from_str(&crate::mqtt::state::state_document(&Default::default())).unwrap();
        for (topic, payload) in discovery_messages("rusty_teams_work", &topics(), &device()) {
            let payload: Value = serde_json::from_str(&payload).unwrap();
            let mut template = payload["value_template"].as_str().unwrap();
            while let Some(start) = template.find("value_json.") {
                let after = &template[start + "value_json.".len()..];
                let end = after
                    .find(|character: char| !character.is_ascii_alphanumeric() && character != '_')
                    .unwrap_or(after.len());
                let field = &after[..end];
                assert!(
                    state.get(field).is_some(),
                    "{topic} reads value_json.{field}, which the state document does not carry"
                );
                template = &after[end..];
            }
        }
    }

    #[test]
    fn removal_uses_the_same_topics_with_an_empty_payload() {
        let messages = removal_messages("rusty_teams_work");
        assert_eq!(messages.len(), 8);
        assert!(messages.iter().all(|(_, payload)| payload.is_empty()));
        assert!(
            messages
                .iter()
                .any(|(topic, _)| topic.ends_with("/in_call/config"))
        );
    }
}
