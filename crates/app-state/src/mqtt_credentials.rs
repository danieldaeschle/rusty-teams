//! OS keyring storage for the MQTT broker password (ADR 0019, ADR 0044).

const SERVICE: &str = "rusty-teams.mqtt";

pub fn store_password(key: &str, password: &str) -> Result<(), String> {
    // The settings page and the launch path never wait out a prompt; a turn that is busy
    // means another secret access is in flight, so this one goes ahead.
    let _turn = store::try_keyring_lock();
    let entry = keyring::Entry::new(SERVICE, key).map_err(|error| error.to_string())?;
    entry
        .set_password(password)
        .map_err(|error| error.to_string())
}

pub fn load_password(key: &str) -> Result<String, String> {
    let _turn = store::try_keyring_lock();
    let entry = keyring::Entry::new(SERVICE, key).map_err(|error| error.to_string())?;
    entry.get_password().map_err(|error| error.to_string())
}

/// `Ok(None)` when the keyring holds no entry for this key, `Err` when it could not be
/// read at all. The difference matters: an unread password must not be treated as a
/// cleared one and deleted by an unrelated settings save.
pub fn load_password_optional(key: &str) -> Result<Option<String>, String> {
    let _turn = store::try_keyring_lock();
    let entry = keyring::Entry::new(SERVICE, key).map_err(|error| error.to_string())?;
    match entry.get_password() {
        Ok(password) => Ok(Some(password)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

pub fn delete_password(key: &str) -> Result<(), String> {
    let _turn = store::try_keyring_lock();
    let entry = keyring::Entry::new(SERVICE, key).map_err(|error| error.to_string())?;
    match entry.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}
