//! Translation API key storage backed by the OS Secret Service keyring.
//!
//! Stores credentials under service name `overhear` (for example in `gnome-keyring`),
//! caching loaded keys in memory at startup to avoid repeated D-Bus round-trips.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, RwLock};

use anyhow::{Context, Result};
use keyring_core::{CredentialStore, Entry, Error};

use crate::sync::{MutexExt, RwLockExt};

const SERVICE: &str = "overhear";

static STORE: LazyLock<std::result::Result<Arc<CredentialStore>, String>> = LazyLock::new(|| {
    let store = zbus_secret_service_keyring_store::Store::new()
        .map_err(|err| format!("failed to initialize the Secret Service keyring: {err}"))?;
    let store: Arc<CredentialStore> = store;
    Ok(store)
});

fn entry(account: &str) -> Result<Entry> {
    let store = STORE.as_ref().map_err(|err| anyhow::anyhow!("{err}"))?;
    Entry::new_in_store(store, SERVICE, account)
        .with_context(|| format!("failed to open the {account} keyring entry"))
}

/// Pluggable secret storage backend; tests use [`MemoryBackend`].
pub trait KeyBackend: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>>;
    fn set(&self, account: &str, key: &str) -> Result<()>;
    fn delete(&self, account: &str) -> Result<()>;
}

/// OS Secret Service backend via the keyring Secret Service store.
pub struct KeyringBackend;

impl KeyBackend for KeyringBackend {
    fn get(&self, account: &str) -> Result<Option<String>> {
        match entry(account)?.get_password() {
            Ok(key) => Ok(Some(key)),
            Err(Error::NoEntry) => Ok(None),
            Err(err) => Err(err).with_context(|| format!("failed to read the {account} key")),
        }
    }

    fn set(&self, account: &str, key: &str) -> Result<()> {
        entry(account)?
            .set_password(key)
            .with_context(|| format!("failed to save the {account} key"))
    }

    fn delete(&self, account: &str) -> Result<()> {
        match entry(account)?.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(err) => Err(err).with_context(|| format!("failed to delete the {account} key")),
        }
    }
}

/// Ephemeral in-memory [`KeyBackend`] for tests and headless environments.
#[derive(Default)]
pub struct MemoryBackend(pub Mutex<HashMap<String, String>>);

impl KeyBackend for MemoryBackend {
    fn get(&self, account: &str) -> Result<Option<String>> {
        Ok(self.0.lock_recover().get(account).cloned())
    }

    fn set(&self, account: &str, key: &str) -> Result<()> {
        self.0.lock_recover().insert(account.into(), key.into());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<()> {
        self.0.lock_recover().remove(account);
        Ok(())
    }
}

pub struct ApiKeys {
    backend: Box<dyn KeyBackend>,
    cache: RwLock<HashMap<String, String>>,
}

impl ApiKeys {
    /// Preload keys for `accounts` into the in-memory cache.
    pub fn load(backend: Box<dyn KeyBackend>, accounts: &[&str]) -> Result<Self> {
        let mut cache = HashMap::new();
        for account in accounts {
            if let Some(key) = backend.get(account)? {
                cache.insert(account.to_string(), key);
            }
        }
        Ok(Self {
            backend,
            cache: RwLock::new(cache),
        })
    }

    pub fn get(&self, account: &str) -> Option<String> {
        self.cache.read_recover().get(account).cloned()
    }

    /// Store or delete (`None` or blank string) an API key.
    pub fn set(&self, account: &str, key: Option<&str>) -> Result<()> {
        let key = key.map(str::trim).filter(|k| !k.is_empty());
        match key {
            Some(key) => self.backend.set(account, key)?,
            None => self.backend.delete(account)?,
        }
        let mut cache = self.cache.write_recover();
        match key {
            Some(key) => cache.insert(account.to_string(), key.to_string()),
            None => cache.remove(account),
        };
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    pub use super::MemoryBackend;
    use super::*;

    #[test]
    fn loads_sets_and_deletes() {
        let backend = MemoryBackend::default();
        backend.set("deepl", "k1").unwrap();
        let keys = ApiKeys::load(Box::new(backend), &["deepl", "google"]).unwrap();
        assert_eq!(keys.get("deepl").as_deref(), Some("k1"));
        assert_eq!(keys.get("google"), None);

        keys.set("google", Some("  k2 ")).unwrap();
        assert_eq!(keys.get("google").as_deref(), Some("k2"));
        keys.set("deepl", Some("")).unwrap();
        assert_eq!(keys.get("deepl"), None);
    }
}
