//! MQTT settings, kept in the local database like the other own settings (ADR 0046).
//! The password lives in the OS keyring; the database only keeps it as the fallback for a
//! machine without a usable keyring.

use std::fmt;
use std::hash::{BuildHasher, Hasher};

use serde::{Deserialize, Serialize};
use store::Store;

pub const SETTINGS_KEY: &str = "mqtt.settings";
pub const DEFAULT_PORT: u16 = 1883;
pub const DEFAULT_TOPIC_PREFIX: &str = "rusty-teams";

/// Where the state is published and which sensors Home Assistant should create.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MqttSettings {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub use_tls: bool,
    pub username: String,
    pub password: String,
    pub topic_prefix: String,
    pub home_assistant: bool,
    /// Random once per installation. Two people on one broker keep their device and
    /// their retained topics apart, and the broker never sees the same client id twice.
    pub install_id: String,
}

impl Default for MqttSettings {
    fn default() -> Self {
        MqttSettings {
            enabled: false,
            host: String::new(),
            port: DEFAULT_PORT,
            use_tls: false,
            username: String::new(),
            password: String::new(),
            topic_prefix: DEFAULT_TOPIC_PREFIX.to_owned(),
            home_assistant: true,
            install_id: String::new(),
        }
    }
}

impl fmt::Debug for MqttSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The password must not reach a log even through `{:?}` on the whole document.
        f.debug_struct("MqttSettings")
            .field("enabled", &self.enabled)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("use_tls", &self.use_tls)
            .field("username", &self.username)
            .field(
                "password",
                &if self.password.is_empty() { "" } else { "***" },
            )
            .field("topic_prefix", &self.topic_prefix)
            .field("home_assistant", &self.home_assistant)
            .field("install_id", &self.install_id)
            .finish()
    }
}

impl MqttSettings {
    pub fn load(store: &Store) -> MqttSettings {
        let mut settings: MqttSettings = store
            .meta(SETTINGS_KEY)
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        if settings.install_id.is_empty() {
            settings.install_id = new_install_id();
            settings.save(store);
        }
        settings
    }

    /// Returns whether the document was stored, so the page can say when a change such as
    /// turning publishing off did not reach the database.
    pub fn save(&self, store: &Store) -> bool {
        let Ok(text) = serde_json::to_string(self) else {
            return false;
        };
        store.set_meta(SETTINGS_KEY, &text).is_ok()
    }

    /// Writes the document with an empty password, for when the keyring took it.
    pub fn save_without_password(&self, store: &Store) -> bool {
        let mut document = self.clone();
        document.password.clear();
        document.save(store)
    }

    /// A host is all a connection needs besides the defaults. `enabled` is checked by the
    /// caller so a saved server can be edited while publishing is off.
    pub fn has_server(&self) -> bool {
        !normalize_host(&self.host).is_empty() && self.port > 0
    }

    pub fn is_live(&self) -> bool {
        self.enabled && self.has_server()
    }

    /// The keyring entry that holds the password. The install id is stable while the
    /// account or the broker changes, so a saved password survives both.
    pub fn credential_key(&self) -> &str {
        if self.install_id.is_empty() {
            "default"
        } else {
            &self.install_id
        }
    }

    /// The topic segment that keeps accounts, devices and installations apart. The
    /// install id is what a broker sees as the client id too, so two home-automation
    /// users on a public broker never collide.
    pub fn node_id(&self, account: Option<&str>) -> String {
        let mut node = String::from("rusty_teams");
        if !self.install_id.is_empty() {
            node.push('_');
            node.push_str(&self.install_id);
        }
        if let Some(name) = account
            .map(sanitize_node_part)
            .filter(|name| !name.is_empty())
        {
            node.push('_');
            node.push_str(&name);
        }
        node
    }

    pub fn topics(&self, account: Option<&str>) -> MqttTopics {
        MqttTopics::new(self, &self.node_id(account))
    }

    /// A topic prefix with a wildcard would make every publish a protocol violation.
    pub fn has_valid_topic_prefix(&self) -> bool {
        topic_prefix_is_valid(&self.topic_prefix)
    }
}

pub fn topic_prefix_is_valid(prefix: &str) -> bool {
    let prefix = prefix.trim();
    prefix.is_empty()
        || !prefix
            .chars()
            .any(|character| matches!(character, '+' | '#' | '\0'))
}

/// Whether the saved JSON still carries the password. Only a document written before the
/// keyring rule, or after a keyring failure, does.
pub fn stores_password(store: &Store) -> bool {
    store
        .meta(SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|document| {
            document
                .get("password")
                .and_then(serde_json::Value::as_str)
                .map(|password| !password.is_empty())
        })
        .unwrap_or(false)
}

/// A pasted `mqtt://broker.local:1883/` would be looked up with the scheme, the port and
/// the path still attached, so the host field only keeps the name. The port has its own
/// field and is authoritative; leaving one in the host would make rumqttc look up
/// `broker.local:1883:1883`.
pub fn normalize_host(host: &str) -> String {
    let host = host.trim();
    let host = ["mqtt://", "mqtts://", "ssl://", "tcp://"]
        .iter()
        .find_map(|scheme| host.strip_prefix(scheme))
        .unwrap_or(host);
    let host = host.split('/').next().unwrap_or_default().trim();
    // Brackets keep an IPv6 address apart from the colons inside it, so only a port
    // after the closing bracket is removed there.
    let host = match host.strip_prefix('[') {
        Some(rest) => match rest.find(']') {
            Some(close) => &host[..close + 2],
            None => host,
        },
        None => match host.rsplit_once(':') {
            Some((name, port))
                if !name.contains(':')
                    && !port.is_empty()
                    && port.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                name
            }
            _ => host,
        },
    };
    host.trim().to_owned()
}

/// Whether a pasted host asked for TLS with its scheme. The settings page turns the TLS
/// switch on for these, so a `mqtts://` host can never end up on a plaintext connection.
pub fn secure_scheme(host: &str) -> bool {
    let host = host.trim();
    host.starts_with("mqtts://") || host.starts_with("ssl://")
}

fn new_install_id() -> String {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    // The hasher is seeded per process, so the id differs between two installations
    // without pulling in a random-number dependency.
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    hasher.write_u128(seed);
    format!("{:06x}", hasher.finish() & 0x00ff_ffff)
}

fn sanitize_node_part(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect()
}

/// The retained state document and the command topics Home Assistant switches write to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MqttTopics {
    pub state: String,
    pub camera_set: String,
    pub microphone_set: String,
    pub raise_hand_set: String,
}

impl MqttTopics {
    fn new(settings: &MqttSettings, node_id: &str) -> Self {
        let prefix = settings.topic_prefix.trim().trim_matches('/');
        // A stored wildcard or NUL would make every publish a protocol violation, so a
        // bad prefix falls back to the default instead of disconnecting in a loop.
        let prefix = if prefix.is_empty() || !topic_prefix_is_valid(prefix) {
            DEFAULT_TOPIC_PREFIX
        } else {
            prefix
        };
        MqttTopics {
            state: format!("{prefix}/{node_id}/state"),
            camera_set: format!("{prefix}/{node_id}/camera/set"),
            microphone_set: format!("{prefix}/{node_id}/microphone/set"),
            raise_hand_set: format!("{prefix}/{node_id}/raise_hand/set"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_ship_a_complete_server_document() {
        let settings = MqttSettings::default();
        assert!(!settings.enabled);
        assert_eq!(settings.port, DEFAULT_PORT);
        assert_eq!(settings.topic_prefix, DEFAULT_TOPIC_PREFIX);
        assert!(!settings.has_server());
        assert!(!settings.is_live());
    }

    #[test]
    fn settings_round_trip_through_the_store() {
        let store = Store::open_in_memory().unwrap();
        let loaded = MqttSettings::load(&store);
        assert_eq!(loaded.install_id.len(), 6);
        assert_eq!(MqttSettings::load(&store), loaded);
        let settings = MqttSettings {
            enabled: true,
            host: "broker.example".to_owned(),
            port: 8883,
            use_tls: true,
            username: "teams".to_owned(),
            password: "s3cret".to_owned(),
            topic_prefix: "home/teams".to_owned(),
            home_assistant: false,
            install_id: loaded.install_id,
        };
        settings.save(&store);
        assert_eq!(MqttSettings::load(&store), settings);
    }

    #[test]
    fn the_keyring_entry_is_stable_across_accounts() {
        let settings = MqttSettings {
            install_id: "a1b2c3".to_owned(),
            ..MqttSettings::default()
        };
        assert_eq!(settings.credential_key(), "a1b2c3");
        assert_eq!(MqttSettings::default().credential_key(), "default");
    }

    #[test]
    fn a_document_written_without_the_password_stays_without_it() {
        let store = Store::open_in_memory().unwrap();
        let settings = MqttSettings {
            password: "s3cret".to_owned(),
            install_id: "a1b2c3".to_owned(),
            ..MqttSettings::default()
        };
        settings.save(&store);
        assert!(stores_password(&store));

        settings.save_without_password(&store);
        assert!(!stores_password(&store));
        assert!(MqttSettings::load(&store).password.is_empty());
    }

    #[test]
    fn the_password_never_reaches_a_debug_log() {
        let settings = MqttSettings {
            password: "s3cret".to_owned(),
            ..MqttSettings::default()
        };
        let text = format!("{settings:?}");
        assert!(!text.contains("s3cret"));
        assert!(text.contains("***"));
    }

    #[test]
    fn garbage_falls_back_to_the_default_document() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(SETTINGS_KEY, "{not json").unwrap();
        let loaded = MqttSettings::load(&store);
        assert_eq!(loaded.install_id.len(), 6);
        assert_eq!(
            MqttSettings {
                install_id: String::new(),
                ..loaded
            },
            MqttSettings::default()
        );
    }

    #[test]
    fn a_live_server_needs_a_host_and_an_enabled_switch() {
        let settings = MqttSettings {
            enabled: true,
            host: " broker.example ".to_owned(),
            ..MqttSettings::default()
        };
        assert!(settings.is_live());
        assert!(
            !MqttSettings {
                host: " ".into(),
                ..settings.clone()
            }
            .is_live()
        );
        assert!(
            !MqttSettings {
                enabled: false,
                ..settings
            }
            .is_live()
        );
    }

    #[test]
    fn accounts_and_installations_get_their_own_node_and_topics() {
        let plain = MqttSettings::default();
        assert_eq!(plain.node_id(None), "rusty_teams");
        assert_eq!(plain.node_id(Some("Work-1")), "rusty_teams_work_1");

        let settings = MqttSettings {
            topic_prefix: "/home/teams/".to_owned(),
            install_id: "a1b2c3".to_owned(),
            ..MqttSettings::default()
        };
        assert_eq!(settings.node_id(None), "rusty_teams_a1b2c3");
        let topics = settings.topics(Some("work"));
        assert_eq!(topics.state, "home/teams/rusty_teams_a1b2c3_work/state");
        assert_eq!(
            topics.camera_set,
            "home/teams/rusty_teams_a1b2c3_work/camera/set"
        );
        assert_eq!(
            topics.microphone_set,
            "home/teams/rusty_teams_a1b2c3_work/microphone/set"
        );
        assert_eq!(
            topics.raise_hand_set,
            "home/teams/rusty_teams_a1b2c3_work/raise_hand/set"
        );
    }

    #[test]
    fn a_scheme_without_a_host_is_not_a_server() {
        let settings = MqttSettings {
            enabled: true,
            host: "mqtt://".to_owned(),
            ..MqttSettings::default()
        };
        assert!(!settings.is_live());
    }

    #[test]
    fn a_pasted_url_becomes_a_host_name() {
        assert_eq!(normalize_host("  broker.local  "), "broker.local");
        assert_eq!(normalize_host("mqtt://broker.local"), "broker.local");
        assert_eq!(normalize_host("mqtts://broker.local/"), "broker.local");
        assert_eq!(normalize_host("tcp://broker.local/path"), "broker.local");
        assert_eq!(normalize_host("broker.local"), "broker.local");
        assert_eq!(normalize_host("mqtt://"), "");
    }

    #[test]
    fn a_pasted_port_leaves_the_host_alone() {
        // The port field is sent next to the host, so a second one here would make
        // rumqttc look up `broker.local:1883:1883`.
        assert_eq!(normalize_host("mqtt://broker.local:1883/"), "broker.local");
        assert_eq!(normalize_host("broker.local:1884"), "broker.local");
        assert_eq!(normalize_host("[::1]:1883"), "[::1]");
        assert_eq!(normalize_host("[::1]"), "[::1]");
        assert_eq!(normalize_host("::1"), "::1");
        assert_eq!(
            normalize_host("broker.local:notaport"),
            "broker.local:notaport"
        );
    }

    #[test]
    fn a_secure_scheme_is_recognised_before_it_is_stripped() {
        assert!(secure_scheme("mqtts://broker.local"));
        assert!(secure_scheme("  ssl://broker.local:8883  "));
        assert!(!secure_scheme("mqtt://broker.local"));
        assert!(!secure_scheme("broker.local:8883"));
    }

    #[test]
    fn a_wildcard_prefix_is_rejected_and_never_reaches_a_topic() {
        for prefix in ["home/+", "home/#", "home\0"] {
            let settings = MqttSettings {
                topic_prefix: prefix.to_owned(),
                ..MqttSettings::default()
            };
            assert!(!settings.has_valid_topic_prefix(), "{prefix:?}");
            assert_eq!(
                settings.topics(None).state,
                "rusty-teams/rusty_teams/state",
                "{prefix:?}"
            );
        }
        let settings = MqttSettings {
            topic_prefix: "home/teams".to_owned(),
            ..MqttSettings::default()
        };
        assert!(settings.has_valid_topic_prefix());
    }

    #[test]
    fn an_empty_prefix_falls_back_to_the_product_name() {
        let topics = MqttSettings {
            topic_prefix: String::new(),
            ..MqttSettings::default()
        }
        .topics(None);
        assert_eq!(topics.state, "rusty-teams/rusty_teams/state");
    }
}
