//! The one secret the phone keeps, in the platform's key store and nowhere else: the paired hubs
//! and the private key for each.
//!
//! - iOS: a Keychain item of the data protection keychain, `WhenUnlockedThisDeviceOnly`: not in
//!   iCloud Keychain, and it opens on no other device.
//! - Android: encrypted with an AES-GCM key that stays in the Android Keystore.
//! - Anywhere else there is no store: [`platform_entry`] refuses rather than write a file.

use std::fmt;

use keyring_core::Entry;
use zeroize::Zeroizing;

/// Why the key store did not do it. It never carries what the store holds: `keyring_core::Error`
/// can, so none of its values leaves this module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultError {
    /// This system has no key store the app uses.
    NoStore,
    /// The key store refused or failed, a locked phone included.
    Unavailable,
    /// What it holds does not read. It is left as it is.
    Damaged,
}

impl fmt::Display for VaultError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            VaultError::NoStore => "this system has no key store the app can use",
            VaultError::Unavailable => "the phone's key store did not answer: unlock the phone",
            VaultError::Damaged => "the paired hubs cannot be read from the phone's key store",
        })
    }
}

impl std::error::Error for VaultError {}

/// What the store holds, `None` when nothing was ever written.
pub(crate) fn read(entry: &Entry) -> Result<Option<Zeroizing<Vec<u8>>>, VaultError> {
    match entry.get_secret() {
        Ok(secret) => Ok(Some(Zeroizing::new(secret))),
        Err(keyring_core::Error::NoEntry) => Ok(None),
        Err(e) => Err(redacted(e)),
    }
}

pub(crate) fn write(entry: &Entry, secret: &[u8]) -> Result<(), VaultError> {
    entry.set_secret(secret).map_err(redacted)
}

fn redacted(e: keyring_core::Error) -> VaultError {
    match e {
        keyring_core::Error::BadEncoding(_)
        | keyring_core::Error::BadDataFormat(..)
        | keyring_core::Error::BadStoreFormat(_) => VaultError::Damaged,
        _ => VaultError::Unavailable,
    }
}

#[cfg(any(target_os = "ios", target_os = "android"))]
const SERVICE: &str = "agent-fleet";
#[cfg(any(target_os = "ios", target_os = "android"))]
const ACCOUNT: &str = "hubs";

/// The place in this phone's key store that [`crate::Hubs`] keeps everything in.
#[cfg(target_os = "ios")]
pub fn platform_entry() -> Result<Entry, VaultError> {
    use keyring_core::api::CredentialStoreApi as _;
    let policy =
        std::collections::HashMap::from([("access-policy", "when-unlocked-this-device-only")]);
    apple_native_keyring_store::protected::Store::new()
        .and_then(|store| store.build(SERVICE, ACCOUNT, Some(&policy)))
        .map_err(redacted)
}

/// The place in this phone's key store that [`crate::Hubs`] keeps everything in. The app's
/// Android context must be set up (`ndk-context`), which Tauri does.
#[cfg(target_os = "android")]
pub fn platform_entry() -> Result<Entry, VaultError> {
    use keyring_core::api::CredentialStoreApi as _;
    let named = std::collections::HashMap::from([("name", "agent-fleet")]);
    android_native_keyring_store::Store::new_with_configuration(&named)
        .and_then(|store| store.build(SERVICE, ACCOUNT, None))
        .map_err(redacted)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub fn platform_entry() -> Result<Entry, VaultError> {
    Err(VaultError::NoStore)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[test]
    fn a_system_without_a_key_store_is_refused() {
        assert_eq!(platform_entry().err(), Some(VaultError::NoStore));
    }

    #[test]
    fn an_error_of_the_store_keeps_nothing_it_held() {
        let secret = b"hunter2".to_vec();
        let why = redacted(keyring_core::Error::BadEncoding(secret));
        assert_eq!(why, VaultError::Damaged);
        assert!(!format!("{why} {why:?}").contains("hunter2"));
    }
}
