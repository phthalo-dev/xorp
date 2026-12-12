//! Where API token secrets live: the macOS Keychain in the app, memory in
//! tests. Secrets never go in the settings file. Error messages never
//! contain a secret.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::client::Secret;

/// The Keychain service name every Xorp item is filed under; the account is
/// the server id.
pub const KEYCHAIN_SERVICE: &str = "Xorp";

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// The store failed (Keychain status text or similar; never the secret).
    #[error("secret store error: {0}")]
    Store(String),
    /// The stored bytes were not UTF-8.
    #[error("the stored secret is not valid UTF-8")]
    NotUtf8,
}

pub trait SecretStore: Send + Sync {
    /// `Ok(None)` when nothing is stored for `account`.
    fn get(&self, account: &str) -> Result<Option<Secret>, SecretError>;
    /// Creates or replaces.
    fn set(&self, account: &str, secret: &Secret) -> Result<(), SecretError>;
    /// Deleting something that is not there is not an error.
    fn delete(&self, account: &str) -> Result<(), SecretError>;
}

/// An in-process store, for tests.
#[derive(Default)]
pub struct MemorySecrets {
    items: Mutex<HashMap<String, String>>,
}

impl MemorySecrets {
    pub fn new() -> MemorySecrets {
        MemorySecrets::default()
    }
}

impl SecretStore for MemorySecrets {
    fn get(&self, account: &str) -> Result<Option<Secret>, SecretError> {
        let items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        Ok(items.get(account).map(|s| Secret::new(s.clone())))
    }

    fn set(&self, account: &str, secret: &Secret) -> Result<(), SecretError> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        items.insert(account.to_owned(), secret.expose().to_owned());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), SecretError> {
        let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
        items.remove(account);
        Ok(())
    }
}

/// The login Keychain: a generic password per server, service
/// [`KEYCHAIN_SERVICE`], account = server id, the secret as UTF-8.
#[cfg(target_os = "macos")]
#[derive(Debug, Default, Clone, Copy)]
pub struct KeychainSecrets;

#[cfg(target_os = "macos")]
impl KeychainSecrets {
    pub fn new() -> KeychainSecrets {
        KeychainSecrets
    }
}

#[cfg(target_os = "macos")]
fn store_error(e: security_framework::base::Error) -> SecretError {
    // `Error`'s Display is the OS status message and code; no item data.
    SecretError::Store(e.to_string())
}

#[cfg(target_os = "macos")]
impl SecretStore for KeychainSecrets {
    fn get(&self, account: &str) -> Result<Option<Secret>, SecretError> {
        use security_framework::passwords::get_generic_password;
        use security_framework_sys::base::errSecItemNotFound;
        match get_generic_password(KEYCHAIN_SERVICE, account) {
            Ok(bytes) => String::from_utf8(bytes)
                .map(|s| Some(Secret::new(s)))
                .map_err(|_| SecretError::NotUtf8),
            Err(e) if e.code() == errSecItemNotFound => Ok(None),
            Err(e) => Err(store_error(e)),
        }
    }

    fn set(&self, account: &str, secret: &Secret) -> Result<(), SecretError> {
        security_framework::passwords::set_generic_password(
            KEYCHAIN_SERVICE,
            account,
            secret.expose().as_bytes(),
        )
        .map_err(store_error)
    }

    fn delete(&self, account: &str) -> Result<(), SecretError> {
        use security_framework::passwords::delete_generic_password;
        use security_framework_sys::base::errSecItemNotFound;
        match delete_generic_password(KEYCHAIN_SERVICE, account) {
            Err(e) if e.code() != errSecItemNotFound => Err(store_error(e)),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_secrets_round_trip() {
        let store = MemorySecrets::new();
        assert!(store.get("a").unwrap().is_none());
        store.set("a", &Secret::new("one")).unwrap();
        store.set("b", &Secret::new("two")).unwrap();
        assert_eq!(store.get("a").unwrap().unwrap().expose(), "one");
        store.set("a", &Secret::new("three")).unwrap();
        assert_eq!(store.get("a").unwrap().unwrap().expose(), "three");
        store.delete("a").unwrap();
        assert!(store.get("a").unwrap().is_none());
        assert_eq!(store.get("b").unwrap().unwrap().expose(), "two");
        store.delete("a").unwrap();
    }

    /// Touches the real login Keychain: run by hand with `--ignored`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn keychain_round_trip() {
        let store = KeychainSecrets::new();
        let account = format!("xorp-test-{:016x}", rand::random::<u64>());
        let result = std::panic::catch_unwind(|| {
            assert!(store.get(&account).unwrap().is_none());
            store.set(&account, &Secret::new("s3cret-é")).unwrap();
            assert_eq!(store.get(&account).unwrap().unwrap().expose(), "s3cret-é");
            store.set(&account, &Secret::new("replaced")).unwrap();
            assert_eq!(store.get(&account).unwrap().unwrap().expose(), "replaced");
        });
        store.delete(&account).unwrap();
        assert!(store.get(&account).unwrap().is_none());
        if let Err(p) = result {
            std::panic::resume_unwind(p);
        }
    }
}
