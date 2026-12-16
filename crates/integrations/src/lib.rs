//! Outgoing status integrations (ADR 0046).
//!
//! [`status::StatusPublisher`] is the interface a transport implements. The transport
//! receives a [`status::StatusSnapshot`] and decides how to show it: MQTT is the first
//! implementation ([`mqtt`]), and REST, Kafka or a socket belong beside it without
//! touching the application state.

pub mod mqtt;
pub mod status;
