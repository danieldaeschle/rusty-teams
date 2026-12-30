//! One saved secret in the keyring of the system: Keychain, Credential Manager or
//! Secret Service. Entries that keyring 3 wrote are found under the same service and user.

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
use std::collections::HashMap;

#[cfg(not(target_os = "android"))]
use keyring_core::api::CredentialStoreApi as _;
pub use keyring_core::{Entry as KeyringEntry, Error as KeyringError};

#[cfg(target_os = "macos")]
use apple_native_keyring_store::keychain::Store;
#[cfg(windows)]
use windows_native_keyring_store::Store;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
use zbus_secret_service_keyring_store::Store;

/// The entry for `user` under `service`. On Linux this connects to the Secret Service,
/// so call it where a blocking D-Bus call is fine.
#[cfg(not(target_os = "android"))]
pub fn keyring_entry(service: &str, user: &str) -> Result<KeyringEntry, KeyringError> {
    // keyring 3 saves and searches with this attribute, so both versions of the app use the
    // same item.
    let secret_service = cfg!(all(unix, not(target_os = "macos")));
    let modifiers = secret_service.then(|| HashMap::from([("target", "default")]));
    // A store of its own for each access: on Linux it keeps one session, which is gone once
    // the keyring daemon restarts.
    Store::new()?.build(service, user, modifiers.as_ref())
}

#[cfg(target_os = "android")]
pub fn keyring_entry(_service: &str, _user: &str) -> Result<KeyringEntry, KeyringError> {
    Err(KeyringError::NoStorageAccess(
        "Android Keystore integration is not wired yet".into(),
    ))
}
