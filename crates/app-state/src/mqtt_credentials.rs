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

pub fn delete_password(key: &str) -> Result<(), String> {
    let _turn = store::try_keyring_lock();
    let entry = keyring::Entry::new(SERVICE, key).map_err(|error| error.to_string())?;
    match entry.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}
