//! MQTT transport, settings and Home Assistant discovery (ADR 0043).

mod client;
mod discovery;
pub mod settings;
mod state;

pub use client::MqttPublisher;
pub use discovery::{MqttDevice, discovery_messages, removal_messages};
pub use settings::{DEFAULT_PORT, DEFAULT_TOPIC_PREFIX, MqttSettings, MqttTopics, SETTINGS_KEY};
pub use state::{command, state_document};
