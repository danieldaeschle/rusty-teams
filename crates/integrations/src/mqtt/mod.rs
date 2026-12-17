//! MQTT transport, settings and Home Assistant discovery (ADR 0046).

mod client;
mod discovery;
mod settings;
mod state;

pub use client::{MqttPublisher, wait_for_shutdown};
pub use discovery::MqttDevice;
pub use settings::{
    MqttSettings, MqttTopics, normalize_host, secure_scheme, stores_password, topic_prefix_is_valid,
};
