//! The API keys of AI providers are in the keyring of the system. The database keeps one only
//! where there is no keyring.

use agents::AgentProfile;
use app_base::ui_locale::tr;

/// The profile with its key, read from the keyring when it is there.
pub async fn with_api_key(mut profile: AgentProfile) -> Result<AgentProfile, String> {
    if profile.api_key().is_empty() && !profile.key_id.is_empty() {
        let key_id = profile.key_id.clone();
        let key = tokio::task::spawn_blocking(move || vault::load(&key_id))
            .await
            .ok()
            .flatten()
            .ok_or_else(|| tr("agents.settings.api_key_unreadable"))?;
        profile.set_api_key(key);
    }
    Ok(profile)
}

/// Waits for the keyring, so never on the UI thread.
pub fn delete(key_id: &str) -> Result<(), String> {
    vault::delete(key_id)
}

/// Waits for the keyring, so never on the UI thread.
pub(super) fn save(key_id: &str, key: &str) -> Result<(), String> {
    vault::save(key_id, key)
}

#[cfg(not(any(test, feature = "test-support")))]
mod vault {
    use store::{KeyringError, keyring_entry, keyring_lock};

    const SERVICE: &str = "rusty-teams.ai-provider";

    pub fn load(key_id: &str) -> Option<String> {
        let _turn = keyring_lock();
        keyring_entry(SERVICE, key_id).ok()?.get_password().ok()
    }

    pub fn save(key_id: &str, key: &str) -> Result<(), String> {
        let _turn = keyring_lock();
        keyring_entry(SERVICE, key_id)
            .and_then(|entry| entry.set_password(key))
            .map_err(|error| error.to_string())
    }

    pub fn delete(key_id: &str) -> Result<(), String> {
        let _turn = keyring_lock();
        match keyring_entry(SERVICE, key_id).and_then(|entry| entry.delete_credential()) {
            Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
mod vault {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    static ENTRIES: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

    pub fn load(key_id: &str) -> Option<String> {
        ENTRIES.lock().unwrap().get(key_id).cloned()
    }

    pub fn save(key_id: &str, key: &str) -> Result<(), String> {
        if key.starts_with(super::REFUSED_KEY) {
            return Err("no keyring".to_owned());
        }
        let mut entries = ENTRIES.lock().unwrap();
        entries.insert(key_id.to_owned(), key.to_owned());
        Ok(())
    }

    pub fn delete(key_id: &str) -> Result<(), String> {
        ENTRIES.lock().unwrap().remove(key_id);
        Ok(())
    }
}

/// The keyring of the tests refuses a key that starts like this.
#[cfg(any(test, feature = "test-support"))]
pub const REFUSED_KEY: &str = "refused";
