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
        // Android's store says so too of a value it cannot decode, which the next write would
        // then replace: whether the item is there is asked apart.
        Err(keyring_core::Error::NoEntry) => match entry.get_credential() {
            Ok(_) => Err(VaultError::Damaged),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(e) => Err(redacted(e)),
        },
        Err(e) => Err(redacted(e)),
    }
}

/// Written and read back. On Android this does not show a failed write to disk: the app's process
/// keeps the value in memory, and the crate drops what `commit()` answers.
pub(crate) fn write(entry: &Entry, secret: &[u8]) -> Result<(), VaultError> {
    entry.set_secret(secret).map_err(redacted)?;
    match read(entry)? {
        Some(kept) if kept.as_slice() == secret => Ok(()),
        _ => Err(VaultError::Unavailable),
    }
}

/// Throws away every paired hub and its key, so that the phone can pair anew. Only when the
/// person asks, after [`VaultError::Damaged`]: on a phone that got the app's files from another
/// one, the store is there and its key is not, and nothing else gets past that.
pub fn platform_start_over() -> Result<(), VaultError> {
    match platform_entry() {
        Ok(entry) => clear(&entry),
        Err(VaultError::Damaged) => delete_store(),
        Err(e) => Err(e),
    }
}

fn clear(entry: &Entry) -> Result<(), VaultError> {
    match entry.delete_credential() {
        Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
        Err(e) => Err(redacted(e)),
    }
}

#[cfg(target_os = "android")]
fn delete_store() -> Result<(), VaultError> {
    match android_native_keyring_store::Store::delete(&android_store()) {
        Ok(true) => Ok(()),
        // Nothing was deleted, so the store that does not open is still there.
        Ok(false) => Err(VaultError::Damaged),
        Err(e) => Err(redacted(e)),
    }
}

/// Only Android's store can be too broken to open.
#[cfg(not(target_os = "android"))]
fn delete_store() -> Result<(), VaultError> {
    Err(VaultError::Damaged)
}

/// Its file is `keyring-agent-fleet`, which the app keeps out of backups.
#[cfg(target_os = "android")]
fn android_store() -> std::collections::HashMap<&'static str, &'static str> {
    std::collections::HashMap::from([("name", "agent-fleet")])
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
    android_native_keyring_store::Store::new_with_configuration(&android_store())
        .and_then(|store| store.build(SERVICE, ACCOUNT, None))
        .map_err(redacted)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub fn platform_entry() -> Result<Entry, VaultError> {
    Err(VaultError::NoStore)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use keyring_core::api::{CredentialApi, CredentialStoreApi as _};

    use super::*;

    /// A store that fails as Android's can: it takes a write and keeps none of it, and what is
    /// `there` reads as no entry.
    #[derive(Debug)]
    struct Faulty {
        there: bool,
    }

    impl CredentialApi for Faulty {
        fn set_secret(&self, _: &[u8]) -> keyring_core::Result<()> {
            Ok(())
        }
        fn get_secret(&self) -> keyring_core::Result<Vec<u8>> {
            Err(keyring_core::Error::NoEntry)
        }
        fn delete_credential(&self) -> keyring_core::Result<()> {
            Ok(())
        }
        fn get_credential(&self) -> keyring_core::Result<Option<Arc<keyring_core::Credential>>> {
            match self.there {
                true => Ok(None),
                false => Err(keyring_core::Error::NoEntry),
            }
        }
        fn get_specifiers(&self) -> Option<(String, String)> {
            None
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    fn faulty(there: bool) -> Entry {
        Entry::new_with_credential(Arc::new(Faulty { there }))
    }

    #[test]
    fn a_value_that_cannot_be_decoded_is_not_no_entry() {
        assert_eq!(read(&faulty(true)).err(), Some(VaultError::Damaged));
        assert!(read(&faulty(false)).unwrap().is_none());
    }

    #[test]
    fn a_write_that_does_not_read_back_is_an_error() {
        assert_eq!(write(&faulty(false), b"k"), Err(VaultError::Unavailable));
        assert_eq!(write(&faulty(true), b"k"), Err(VaultError::Damaged));
    }

    #[test]
    fn starting_over_leaves_nothing() {
        let store = keyring_core::mock::Store::new().unwrap();
        let entry = store.build("agent-fleet", "hubs", None).unwrap();
        clear(&entry).unwrap();
        write(&entry, b"hunter2").unwrap();
        clear(&entry).unwrap();
        assert!(read(&entry).unwrap().is_none());
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[test]
    fn a_system_without_a_key_store_is_refused() {
        assert_eq!(platform_entry().err(), Some(VaultError::NoStore));
        assert_eq!(platform_start_over(), Err(VaultError::NoStore));
    }

    #[test]
    fn an_error_of_the_store_keeps_nothing_it_held() {
        let secret = b"hunter2".to_vec();
        let why = redacted(keyring_core::Error::BadEncoding(secret));
        assert_eq!(why, VaultError::Damaged);
        assert!(!format!("{why} {why:?}").contains("hunter2"));
    }
}
