//! Translation API key storage backed by the OS Secret Service keyring.
//!
//! Stores credentials under service name `overhear` (for example in `gnome-keyring`),
//! caching loaded keys in memory at startup to avoid repeated D-Bus round-trips.

use std::collections::HashMap;
use std::sync::{Mutex, RwLock};

use anyhow::{Context, Result};

const SERVICE: &str = "overhear";

/// Pluggable secret storage backend; tests use [`MemoryBackend`].
pub trait KeyBackend: Send + Sync {
    fn get(&self, account: &str) -> Result<Option<String>>;
    fn set(&self, account: &str, key: &str) -> Result<()>;
    fn delete(&self, account: &str) -> Result<()>;
}

/// OS Secret Service backend via `keyring`.
pub struct KeyringBackend;

impl KeyBackend for KeyringBackend {
    fn get(&self, account: &str) -> Result<Option<String>> {
        let entry = keyring::Entry::new(SERVICE, account)?;
        match entry.get_password() {
            Ok(key) => Ok(Some(key)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(err).with_context(|| format!("{account} のキーを読めない")),
        }
    }

    fn set(&self, account: &str, key: &str) -> Result<()> {
        keyring::Entry::new(SERVICE, account)?
            .set_password(key)
            .with_context(|| format!("{account} のキーを保存できない"))
    }

    fn delete(&self, account: &str) -> Result<()> {
        match keyring::Entry::new(SERVICE, account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(err).with_context(|| format!("{account} のキーを消せない")),
        }
    }
}

/// Ephemeral in-memory [`KeyBackend`] for tests and headless environments.
#[derive(Default)]
pub struct MemoryBackend(pub Mutex<HashMap<String, String>>);

impl KeyBackend for MemoryBackend {
    fn get(&self, account: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?
            .get(account)
            .cloned())
    }

    fn set(&self, account: &str, key: &str) -> Result<()> {
        self.0
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?
            .insert(account.into(), key.into());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<()> {
        self.0
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?
            .remove(account);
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
        self.cache.read().ok()?.get(account).cloned()
    }

    /// Store or delete (`None` or blank string) an API key.
    pub fn set(&self, account: &str, key: Option<&str>) -> Result<()> {
        let key = key.map(str::trim).filter(|k| !k.is_empty());
        match key {
            Some(key) => self.backend.set(account, key)?,
            None => self.backend.delete(account)?,
        }
        let mut cache = self
            .cache
            .write()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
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
