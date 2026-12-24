//! Persistence for user preferences modified from the UI.
//!
//! Stores sticky choices (translator, audio device, target language, Ollama model,
//! ruby settings, and refinement toggle) in `settings.json` under the data directory.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::sync::MutexExt;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// Default translation engine ID.
    pub translator: Option<String>,
    /// Selected PipeWire capture node (`None` follows the default sink).
    pub capture_target: Option<String>,
    /// Target translation language code (for example `"ja"`).
    pub target_lang: Option<String>,
    /// Preferred Ollama model tag.
    pub ollama_model: Option<String>,
    pub refinement_enabled: bool,
    pub ruby: RubySettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RubySettings {
    pub enabled: bool,
    pub known_words: i32,
    pub size: i32,
}

impl Default for RubySettings {
    fn default() -> Self {
        Self {
            enabled: true,
            known_words: 1000,
            size: 75,
        }
    }
}

impl RubySettings {
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            (0..=10000).contains(&self.known_words),
            "the word level must be between 0 and 10000"
        );
        anyhow::ensure!(
            (40..=150).contains(&self.size),
            "the ruby size must be between 40% and 150%"
        );
        Ok(())
    }
}

fn parse(bytes: &[u8]) -> Result<Settings> {
    let settings: Settings = serde_json::from_slice(bytes)?;
    settings.ruby.validate()?;
    Ok(settings)
}

/// Move an unusable settings file to `settings.json.broken-<unix-seconds>` without
/// overwriting an earlier backup, and return the new path.
fn quarantine(path: &Path) -> Result<PathBuf> {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let base = format!("{}.broken-{timestamp}", path.display());
    let mut backup = PathBuf::from(&base);
    let mut suffix = 1;
    while backup.exists() {
        backup = PathBuf::from(format!("{base}-{suffix}"));
        suffix += 1;
    }
    std::fs::rename(path, &backup)
        .with_context(|| format!("failed to move {} aside", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o600));
    }
    Ok(backup)
}

pub struct SettingsStore {
    path: PathBuf,
    current: Mutex<Settings>,
}

impl SettingsStore {
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self> {
        let data_dir = data_dir.as_ref();
        std::fs::create_dir_all(data_dir).context("create data directory")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(data_dir, std::fs::Permissions::from_mode(0o700));
        }
        let path = data_dir.join("settings.json");
        let current = match std::fs::read(&path) {
            Ok(bytes) => parse(&bytes).or_else(|err| {
                let backup = quarantine(&path)?;
                tracing::warn!(
                    err = format!("{err:#}"),
                    backup = %backup.display(),
                    "settings.json is invalid; moved it aside and continuing with defaults"
                );
                anyhow::Ok(Settings::default())
            })?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(err) => {
                return Err(err).with_context(|| format!("failed to read {}", path.display()));
            }
        };
        Ok(Self {
            path,
            current: Mutex::new(current),
        })
    }

    pub fn get(&self) -> Settings {
        self.current.lock_recover().clone()
    }

    /// Mutate in-memory settings and atomically persist `settings.json`.
    pub fn update(&self, change: impl FnOnce(&mut Settings)) -> Result<()> {
        let mut current = self.current.lock_recover();
        let mut updated = current.clone();
        change(&mut updated);
        updated.ruby.validate()?;
        let text = serde_json::to_string_pretty(&updated)?;
        let tmp = self.path.with_extension("json.tmp");
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .with_context(|| format!("failed to open {}", tmp.display()))?;
        {
            use std::io::Write;
            file.write_all(text.as_bytes())
                .and_then(|_| file.write_all(b"\n"))
                .and_then(|_| file.sync_all())
                .with_context(|| format!("failed to write {}", tmp.display()))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("failed to replace {}", self.path.display()))?;
        *current = updated;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_across_reopen() {
        let dir = tempfile::Builder::new()
            .prefix("overhear-settings")
            .tempdir()
            .unwrap();
        let store = SettingsStore::open(dir.path()).unwrap();
        assert_eq!(store.get(), Settings::default());
        store
            .update(|s| {
                s.translator = Some("deepl".into());
                s.capture_target = Some("alsa_output.usb".into());
            })
            .unwrap();

        let reopened = SettingsStore::open(dir.path()).unwrap();
        assert_eq!(reopened.get().translator.as_deref(), Some("deepl"));
        assert_eq!(
            reopened.get().capture_target.as_deref(),
            Some("alsa_output.usb")
        );
    }

    #[test]
    fn ruby_settings_persist_and_reject_invalid_ranges() {
        let dir = tempfile::Builder::new()
            .prefix("overhear-ruby-settings")
            .tempdir()
            .unwrap();
        std::fs::write(dir.path().join("settings.json"), r#"{"translator":"none"}"#).unwrap();
        let store = SettingsStore::open(dir.path()).unwrap();
        assert_eq!(store.get().ruby, RubySettings::default());
        let ruby = RubySettings {
            enabled: false,
            known_words: 5000,
            size: 110,
        };
        store.update(|s| s.ruby = ruby).unwrap();
        assert_eq!(SettingsStore::open(dir.path()).unwrap().get().ruby, ruby);
        for size in [39, 151] {
            assert!(store.update(|s| s.ruby.size = size).is_err());
        }
        for known_words in [-1, 10001] {
            assert!(store.update(|s| s.ruby.known_words = known_words).is_err());
        }
        assert_eq!(store.get().ruby, ruby);
        assert_eq!(SettingsStore::open(dir.path()).unwrap().get().ruby, ruby);
    }

    #[test]
    fn unusable_files_are_moved_aside_and_defaults_are_used() {
        let broken: [&[u8]; 3] = [
            b"{ not json",
            br#"{"ruby":{"enabled":true,"knownWords":-1,"size":75}}"#,
            b"\xff\xfe",
        ];
        let dir = tempfile::Builder::new()
            .prefix("overhear-settings")
            .tempdir()
            .unwrap();
        let path = dir.path().join("settings.json");
        for content in broken {
            std::fs::write(&path, content).unwrap();
            let store = SettingsStore::open(dir.path()).unwrap();
            assert_eq!(store.get(), Settings::default());
            assert!(!path.exists());
        }
        let mut backups: Vec<Vec<u8>> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("settings.json.broken-")
            })
            .map(|path| std::fs::read(path).unwrap())
            .collect();
        backups.sort();
        let mut expected = broken.map(<[u8]>::to_vec).to_vec();
        expected.sort();
        assert_eq!(backups, expected);

        let store = SettingsStore::open(dir.path()).unwrap();
        store
            .update(|s| s.translator = Some("none".into()))
            .unwrap();
        let reopened = SettingsStore::open(dir.path()).unwrap();
        assert_eq!(reopened.get().translator.as_deref(), Some("none"));
    }

    #[cfg(unix)]
    #[test]
    fn backups_are_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, "{ not json").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let backup = quarantine(&path).unwrap();
        let mode = std::fs::metadata(backup).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn refinement_defaults_off_and_persists_both_choices() {
        let dir = tempfile::Builder::new()
            .prefix("overhear-refinement")
            .tempdir()
            .unwrap();
        std::fs::write(dir.path().join("settings.json"), r#"{"translator":"none"}"#).unwrap();
        let store = SettingsStore::open(dir.path()).unwrap();
        assert!(!store.get().refinement_enabled);
        for enabled in [true, false] {
            store.update(|s| s.refinement_enabled = enabled).unwrap();
            let reopened = SettingsStore::open(dir.path()).unwrap();
            assert_eq!(reopened.get().refinement_enabled, enabled);
            assert_eq!(reopened.get().translator.as_deref(), Some("none"));
        }
    }

    #[test]
    fn failed_save_preserves_current_settings() {
        let dir = tempfile::Builder::new()
            .prefix("overhear-settings-failure")
            .tempdir()
            .unwrap();
        let store = SettingsStore::open(dir.path()).unwrap();
        std::fs::create_dir(dir.path().join("settings.json.tmp")).unwrap();
        assert!(store.update(|s| s.refinement_enabled = true).is_err());
        assert!(!store.get().refinement_enabled);
    }
}
