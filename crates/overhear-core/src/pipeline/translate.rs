//! Translation queueing, pause-triggered translation, and translator preferences.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;

use super::Overhear;
use crate::model::{Segment, SegmentId, SegmentStatus, Translation};
use crate::sync::{MutexExt, RwLockExt};
use crate::translate::TranslateRequest;

/// Speech pause duration after which the latest finalized line is queued for automatic translation.
const PAUSE_TRANSLATE_MS: u64 = 1500;

impl Overhear {
    /// Enqueue a segment for asynchronous translation; updates arrive over `segmentUpdates`.
    ///
    /// Clears any previous `translation_error` immediately so the UI transitions back to pending.
    pub fn request_translation(&self, id: SegmentId) {
        if self
            .edit_segment(id, None, |segment| {
                segment.translation_error.take().is_some()
            })
            .is_some()
        {
            self.translate_queue.push(id);
        }
    }

    /// Number of segments currently queued for translation.
    pub fn translation_backlog(&self) -> usize {
        self.translate_queue.len()
    }

    /// Queue the latest finalized segment for translation after speech pauses,
    /// waiting for any pending Whisper refinement so translation sees punctuated text.
    pub(super) async fn run_pause_watcher(self: Arc<Self>) {
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        loop {
            tick.tick().await;
            let paused = self.last_speech.lock_recover().elapsed()
                >= Duration::from_millis(PAUSE_TRANSLATE_MS);
            let refined = self.refine_queue.len() == 0 && !self.refining.load(Ordering::Relaxed);
            if !paused || !refined {
                continue;
            }
            let latest = self.segments.read_recover().back().cloned();
            let Some(latest) = latest else { continue };
            if latest.status != SegmentStatus::Final
                || !latest.translations.is_empty()
                || self.last_pause_translated.load(Ordering::Relaxed) == latest.id
            {
                continue;
            }
            self.last_pause_translated
                .store(latest.id, Ordering::Relaxed);
            // Skip queueing when automatic translation is set to "none".
            if self.translators.default_id() == "none" {
                continue;
            }
            self.translate_queue.push(latest.id);
        }
    }

    /// Translate queued segments one at a time, newest first, so visible captions take priority.
    pub(super) async fn run_translation_worker(self: Arc<Self>) {
        loop {
            let id = self.translate_queue.pop().await;
            // Skip evicted segments, already-translated segments, and non-speech markers like `[BLANK_AUDIO]`.
            let needs_translation = self.segment(id).is_some_and(|s| {
                s.translations.is_empty() && !crate::asr::whisper::is_non_speech(&s.source_text)
            });
            if needs_translation {
                self.translate_segment(id, None).await;
            }
        }
    }

    pub fn target_lang(&self) -> String {
        self.target_lang.read_recover().clone()
    }

    /// Change the translation target language and persist it for future launches.
    pub fn set_target_lang(&self, lang: &str) -> Result<()> {
        let lang = lang.trim();
        if lang.is_empty() {
            anyhow::bail!("the language is empty");
        }
        *self.target_lang.write_recover() = lang.to_string();
        self.settings
            .update(|s| s.target_lang = Some(lang.to_string()))
    }

    /// Change the active Ollama model and persist it for future launches.
    pub fn set_ollama_model(&self, model: &str) -> Result<()> {
        self.translators.ollama().set_model(model)?;
        self.settings
            .update(|s| s.ollama_model = Some(model.to_string()))
    }

    /// Save an API key in the Secret Service keyring (`None` removes it).
    pub fn set_api_key(&self, engine_id: &str, key: Option<&str>) -> Result<()> {
        self.api_keys.set(engine_id, key)
    }

    pub fn has_api_key(&self, engine_id: &str) -> bool {
        self.api_keys.get(engine_id).is_some()
    }

    /// Switch the default translation engine and persist it for future launches.
    pub fn set_default_translator(&self, id: &str) -> Result<()> {
        self.translators.set_default(id)?;
        self.settings
            .update(|s| s.translator = Some(id.to_string()))
    }

    /// Translate a segment with the requested (or default) engine and broadcast the update.
    pub async fn translate_segment(
        self: &Arc<Self>,
        id: SegmentId,
        engine_id: Option<&str>,
    ) -> Option<Segment> {
        let segment = self.segment(id)?;
        let req = TranslateRequest {
            text: segment.source_text.clone(),
            source_lang: None,
            target_lang: self.target_lang(),
        };
        let result = match self.translators.translate(engine_id, &req).await {
            Ok(translation) if translation.text.is_empty() => {
                Err(format!("{} returned no translation", translation.engine_id))
            }
            other => other,
        };

        // Broadcast failures as segment updates so the UI does not remain stuck in pending state.
        let updated = if self.target_lang() == req.target_lang {
            self.edit_segment(id, Some(&req.text), |current| {
                apply_translation(current, result);
                true
            })
        } else {
            None
        };
        if updated.is_none() && engine_id.is_none() && self.segment(id).is_some() {
            // The request was for an older source/target. Retry queued work on the
            // current revision; an evicted row should never be put back.
            self.translate_queue.push(id);
        }
        updated
    }
}

pub(super) fn apply_translation(segment: &mut Segment, result: Result<Translation, String>) {
    match result {
        Ok(translation) => {
            // The UI keys and labels translations by engine. Replace in place
            // logically, but keep the most recently translated result last for Anki.
            segment
                .translations
                .retain(|t| t.engine_id != translation.engine_id);
            segment.translations.push(translation);
            segment.translation_error = None;
        }
        Err(reason) => segment.translation_error = Some(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::tests::{example_segment, translation};

    #[test]
    fn retry_replaces_the_same_engine_and_clears_the_error() {
        let mut segment = example_segment(1, "Example");
        apply_translation(&mut segment, Ok(translation("mock-a", "old")));
        apply_translation(&mut segment, Ok(translation("mock-b", "other")));
        apply_translation(&mut segment, Err("temporary error".into()));
        apply_translation(&mut segment, Ok(translation("mock-a", "new")));
        assert_eq!(
            segment
                .translations
                .iter()
                .map(|t| t.text.as_str())
                .collect::<Vec<_>>(),
            ["other", "new"]
        );
        assert!(segment.translation_error.is_none());
    }
}
