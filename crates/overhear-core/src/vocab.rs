//! Persistent SQLite vocabulary store.
//!
//! Live subtitles are ephemeral, whereas explicitly saved vocabulary entries
//! bake a self-contained snapshot of the sentence, translation, dictionary
//! gloss, and WAV audio clip onto disk so entries survive history and ring eviction.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VocabItem {
    pub id: i64,
    pub lemma: String,
    pub surface: String,
    /// Snapshot of the source sentence at save time.
    pub sentence: String,
    pub translation: Option<String>,
    pub definition: Option<String>,
    /// Absolute filesystem path to the saved WAV audio clip, if available.
    pub audio_path: Option<String>,
    pub created_at: String,
    pub anki_note_id: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct NewVocab {
    pub lemma: String,
    pub surface: String,
    pub sentence: String,
    pub translation: Option<String>,
    pub definition: Option<String>,
    pub audio: Option<Vec<i16>>,
    pub sample_rate: u32,
}

pub struct VocabStore {
    conn: Mutex<Connection>,
    data_dir: PathBuf,
}

impl VocabStore {
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        let audio_dir = data_dir.join("audio");
        std::fs::create_dir_all(&audio_dir).context("create data directory")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o700));
            let _ = std::fs::set_permissions(&audio_dir, std::fs::Permissions::from_mode(0o700));
        }
        let data_dir = data_dir
            .canonicalize()
            .context("Resolve vocabulary data directory")?;
        let db_path = data_dir.join("db.sqlite");
        let conn = Connection::open(&db_path).context("open SQLite database")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600));
        }
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            CREATE TABLE IF NOT EXISTS vocab (
              id           INTEGER PRIMARY KEY AUTOINCREMENT,
              lemma        TEXT NOT NULL,
              surface      TEXT NOT NULL,
              sentence     TEXT NOT NULL,
              translation  TEXT,
              definition   TEXT,
              audio_path   TEXT,
              created_at   TEXT NOT NULL,
              anki_note_id INTEGER
            );
            CREATE INDEX IF NOT EXISTS vocab_lemma_idx ON vocab(lemma);
            "#,
        )
        .context("スキーマの作成")?;

        tracing::info!(dir = %data_dir.display(), "語彙ストアを開いた");
        Ok(Self {
            conn: Mutex::new(conn),
            data_dir,
        })
    }

    pub fn save(&self, item: NewVocab) -> Result<VocabItem> {
        let created_at = chrono::Local::now().to_rfc3339();

        // Stage audio in a uniquely named file. Identical words saved in quick
        // succession must never share or overwrite each other's audio.
        let mut clip = None;
        if let Some(samples) = item.audio.as_deref().filter(|samples| !samples.is_empty()) {
            let mut file = tempfile::Builder::new()
                .prefix("clip-")
                .suffix(".wav")
                .tempfile_in(self.data_dir.join("audio"))
                .context("Create vocabulary audio file")?;
            file.write_all(&crate::ring::encode_wav(samples, item.sample_rate))
                .context("Write vocabulary audio")?;
            clip = Some(file);
        }
        let audio_path = clip
            .as_ref()
            .map(|file| file.path().to_string_lossy().into_owned());

        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO vocab (lemma, surface, sentence, translation, definition, audio_path, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                item.lemma,
                item.surface,
                item.sentence,
                item.translation,
                item.definition,
                audio_path,
                created_at,
            ],
        )?;
        let id = tx.last_insert_rowid();
        let kept = clip
            .map(|file| file.keep())
            .transpose()
            .context("Keep saved vocabulary audio")?;
        if let Err(err) = tx.commit() {
            if let Some((file, path)) = kept {
                drop(file);
                let _ = std::fs::remove_file(path);
            }
            return Err(err.into());
        }

        Ok(VocabItem {
            id,
            lemma: item.lemma,
            surface: item.surface,
            sentence: item.sentence,
            translation: item.translation,
            definition: item.definition,
            audio_path,
            created_at,
            anki_note_id: None,
        })
    }

    pub fn list(&self, limit: usize, offset: usize) -> Result<Vec<VocabItem>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT id, lemma, surface, sentence, translation, definition, audio_path, created_at, anki_note_id
             FROM vocab ORDER BY id DESC LIMIT ?1 OFFSET ?2",
        )?;
        let rows = stmt.query_map(params![limit as i64, offset as i64], vocab_row)?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn get(&self, id: i64) -> Result<Option<VocabItem>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        Ok(conn
            .query_row(
                "SELECT id, lemma, surface, sentence, translation, definition, audio_path, created_at, anki_note_id
                 FROM vocab WHERE id = ?1",
                [id],
                vocab_row,
            )
            .optional()?)
    }

    pub fn remove(&self, id: i64) -> Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        let deleted: Option<Option<String>> = conn
            .query_row(
                "DELETE FROM vocab WHERE id = ?1 RETURNING audio_path",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        match deleted {
            Some(Some(path)) => {
                if let Err(err) = std::fs::remove_file(&path) {
                    if err.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!(%err, %path, "failed to remove vocab audio file");
                    }
                }
                Ok(true)
            }
            Some(None) => Ok(true),
            None => Ok(false),
        }
    }

    pub fn mark_anki(&self, id: i64, note_id: i64) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        conn.execute(
            "UPDATE vocab SET anki_note_id = ?1 WHERE id = ?2",
            params![note_id, id],
        )?;
        Ok(())
    }

    pub fn count(&self) -> Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        Ok(conn.query_row("SELECT COUNT(*) FROM vocab", [], |row| row.get(0))?)
    }
}

fn vocab_row(row: &Row<'_>) -> rusqlite::Result<VocabItem> {
    Ok(VocabItem {
        id: row.get(0)?,
        lemma: row.get(1)?,
        surface: row.get(2)?,
        sentence: row.get(3)?,
        translation: row.get(4)?,
        definition: row.get(5)?,
        audio_path: row.get(6)?,
        created_at: row.get(7)?,
        anki_note_id: row.get(8)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (VocabStore, tempfile::TempDir) {
        let dir = tempfile::Builder::new()
            .prefix("overhear-vocab")
            .tempdir()
            .unwrap();
        (VocabStore::open(dir.path()).unwrap(), dir)
    }

    fn sample(lemma: &str) -> NewVocab {
        NewVocab {
            lemma: lemma.to_string(),
            surface: lemma.to_uppercase(),
            sentence: format!("THIS IS A {} SENTENCE.", lemma.to_uppercase()),
            translation: Some("これはテストの文です。".to_string()),
            definition: Some("a test".to_string()),
            audio: Some(vec![0i16; 1600]),
            sample_rate: 16_000,
        }
    }

    #[test]
    fn saves_and_lists() {
        let (store, _dir) = store();
        let saved = store.save(sample("dog")).unwrap();
        assert_eq!(saved.lemma, "dog");
        // WAV clip is baked to disk.
        let path = saved.audio_path.clone().unwrap();
        assert!(std::path::Path::new(&path).exists());

        store.save(sample("cat")).unwrap();
        let list = store.list(10, 0).unwrap();
        assert_eq!(list.len(), 2);
        // Returned newest first.
        assert_eq!(list[0].lemma, "cat");
        assert_eq!(store.count().unwrap(), 2);
    }

    #[test]
    fn removes_with_audio() {
        let (store, _dir) = store();
        let saved = store.save(sample("dog")).unwrap();
        let path = saved.audio_path.clone().unwrap();
        assert!(store.remove(saved.id).unwrap());
        assert!(
            !std::path::Path::new(&path).exists(),
            "audio clip still exists"
        );
        assert_eq!(store.count().unwrap(), 0);
    }

    #[test]
    fn failed_remove_on_readonly_db_preserves_audio_file() {
        let (store, _dir) = store();
        let saved = store.save(sample("dog")).unwrap();
        let path = saved.audio_path.clone().unwrap();
        store
            .conn
            .lock()
            .unwrap()
            .execute_batch("PRAGMA query_only = ON;")
            .unwrap();
        assert!(store.remove(saved.id).is_err());
        assert!(
            std::path::Path::new(&path).exists(),
            "audio clip must not be deleted when SQLite DELETE fails"
        );
        store
            .conn
            .lock()
            .unwrap()
            .execute_batch("PRAGMA query_only = OFF;")
            .unwrap();
        assert!(store.get(saved.id).unwrap().is_some());
    }

    #[test]
    fn same_lemma_keeps_separate_audio_files() {
        let (store, _dir) = store();
        let first = store.save(sample("dog")).unwrap();
        let mut next = sample("dog");
        next.audio = Some(vec![7]);
        let second = store.save(next).unwrap();
        assert_ne!(first.audio_path, second.audio_path);
        assert_eq!(
            store.get(first.id).unwrap().unwrap().audio_path,
            first.audio_path
        );
        assert_eq!(store.get(-1).unwrap().map(|item| item.id), None);
        store.remove(first.id).unwrap();
        let wav = std::fs::read(second.audio_path.unwrap()).unwrap();
        assert_eq!(&wav[44..], &7i16.to_le_bytes());
    }

    #[test]
    fn finds_early_entries_beyond_the_first_ten_thousand() {
        let (store, _dir) = store();
        let first = store.save(sample("first")).unwrap();
        store
            .conn
            .lock()
            .unwrap()
            .execute_batch(
                "WITH RECURSIVE ids(n) AS (
                 VALUES (1) UNION ALL SELECT n + 1 FROM ids WHERE n < 10000
             )
             INSERT INTO vocab (lemma, surface, sentence, created_at)
             SELECT 'later', 'later', 'later', '' FROM ids;",
            )
            .unwrap();
        assert_eq!(store.get(first.id).unwrap().unwrap().lemma, "first");
    }

    #[test]
    fn marks_anki_note() {
        let (store, _dir) = store();
        let saved = store.save(sample("dog")).unwrap();
        store.mark_anki(saved.id, 1234567890).unwrap();
        assert_eq!(store.list(1, 0).unwrap()[0].anki_note_id, Some(1234567890));
    }
}
