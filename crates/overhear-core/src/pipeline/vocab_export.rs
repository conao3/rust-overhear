//! Vocabulary snapshots and AnkiConnect export.

use std::collections::HashSet;

use anyhow::Result;

use super::Overhear;
use crate::anki::{AnkiNote, DEFAULT_DECK, DEFAULT_MODEL, escape_field};
use crate::dict::normalize_surface;
use crate::model::{Segment, SegmentId, Token};
use crate::sync::MutexExt;
use crate::vocab::{NewVocab, VocabItem};

#[derive(Debug, Clone, serde::Serialize)]
pub struct AnkiExportFailure {
    pub vocab_id: i64,
    pub reason: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct AnkiExportResult {
    pub exported: Vec<i64>,
    pub failures: Vec<AnkiExportFailure>,
}

impl Overhear {
    /// Snapshot and save a word from a segment into the SQLite vocabulary store,
    /// persisting its sentence, translation, gloss, and audio clip independently of ring eviction.
    pub fn save_vocab(
        &self,
        segment_id: SegmentId,
        token_index: usize,
        source_text: &str,
        surface: &str,
    ) -> Result<VocabItem> {
        let segment = self
            .segment(segment_id)
            .ok_or_else(|| anyhow::anyhow!("segment {segment_id} not found"))?;
        let token = selected_token(&segment, token_index, source_text, surface)?;

        let entries = self.dictionaries.lookup(&token.surface);
        let lemma = entries
            .first()
            .map(|e| e.lemma.clone())
            .unwrap_or_else(|| normalize_surface(&token.surface));
        let definition = entries
            .first()
            .and_then(|e| e.senses.first())
            .map(|s| s.definition.clone());

        self.vocab.save(NewVocab {
            lemma,
            surface: token.surface.clone(),
            sentence: segment.source_text.clone(),
            translation: segment.translations.last().map(|t| t.text.clone()),
            definition,
            audio: self
                .ring
                .lock_recover()
                .slice_ms(segment.start_ms, segment.end_ms),
            sample_rate: self.config.sample_rate,
        })
    }

    /// Export saved vocabulary items to Anki via AnkiConnect, reporting per-item failures.
    pub async fn export_to_anki(&self, ids: &[i64], deck: Option<&str>) -> AnkiExportResult {
        let deck = deck.unwrap_or(DEFAULT_DECK);
        let mut seen = HashSet::new();
        let ids: Vec<_> = ids.iter().copied().filter(|id| seen.insert(*id)).collect();
        let mut result = AnkiExportResult {
            exported: Vec::new(),
            failures: Vec::new(),
        };

        if ids.is_empty() {
            return result;
        }
        if let Err(err) = self.anki.ensure_deck(deck).await {
            for id in ids {
                result.failures.push(AnkiExportFailure {
                    vocab_id: id,
                    reason: err.to_string(),
                });
            }
            return result;
        }

        for id in ids {
            let item = match self.vocab.get(id) {
                Ok(Some(item)) => item,
                Ok(None) => {
                    result.failures.push(AnkiExportFailure {
                        vocab_id: id,
                        reason: "vocabulary item not found".into(),
                    });
                    continue;
                }
                Err(err) => {
                    result.failures.push(AnkiExportFailure {
                        vocab_id: id,
                        reason: err.to_string(),
                    });
                    continue;
                }
            };

            let note = AnkiNote {
                deck: deck.to_string(),
                model: DEFAULT_MODEL.to_string(),
                front: escape_field(&item.lemma),
                back: build_back(&item),
                audio_path: item.audio_path.clone(),
                tags: vec!["overhear".to_string()],
            };

            match self.anki.add_note(&note).await {
                Ok(note_id) => {
                    let _ = self.vocab.mark_anki(item.id, note_id);
                    result.exported.push(item.id);
                }
                Err(err) => result.failures.push(AnkiExportFailure {
                    vocab_id: item.id,
                    reason: err.to_string(),
                }),
            }
        }
        result
    }
}

fn selected_token<'a>(
    segment: &'a Segment,
    token_index: usize,
    source_text: &str,
    surface: &str,
) -> Result<&'a Token> {
    let token = segment
        .tokens
        .get(token_index)
        .filter(|token| segment.source_text == source_text && token.surface == surface);
    token.ok_or_else(|| {
        anyhow::anyhow!("The subtitle has changed. Reopen the word and save it again.")
    })
}

/// Build the HTML back field of an Anki card (`definition`, `sentence`, `translation`).
fn build_back(item: &VocabItem) -> String {
    let mut back = String::new();
    if let Some(definition) = item.definition.as_deref().filter(|text| !text.is_empty()) {
        back.push_str(&escape_field(definition));
        back.push_str("<br><br>");
    }
    back.push_str(&escape_field(&item.sentence));
    if let Some(translation) = item.translation.as_deref().filter(|text| !text.is_empty()) {
        back.push_str("<br>");
        back.push_str(&escape_field(translation));
    }
    back
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asr::AsrEvent;
    use crate::pipeline::capture::{SegmentBuilder, tests::tok};

    #[test]
    fn anki_back_escapes_each_field_and_avoids_a_blank_intro() {
        let mut item = VocabItem {
            id: 1,
            lemma: "sound".into(),
            surface: "Sound".into(),
            sentence: "A & B".into(),
            translation: Some("A < B".into()),
            definition: Some("what you hear".into()),
            audio_path: None,
            created_at: String::new(),
            anki_note_id: None,
        };
        assert_eq!(
            build_back(&item),
            "what you hear<br><br>A &amp; B<br>A &lt; B"
        );
        item.definition = None;
        assert_eq!(build_back(&item), "A &amp; B<br>A &lt; B");
    }

    #[test]
    fn saving_checks_the_displayed_sentence_and_word() {
        let mut builder = SegmentBuilder::new("april");
        let segment = builder
            .apply(
                AsrEvent::Final {
                    text: "RUN HOME".into(),
                    tokens: vec![tok("RUN", true, 1000), tok(" HOME", true, 1500)],
                },
                |ms| ms,
            )
            .unwrap();
        assert_eq!(
            selected_token(&segment, 0, "RUN HOME", "RUN")
                .unwrap()
                .surface,
            "RUN"
        );
        assert!(selected_token(&segment, 0, "RUN HOME", "WALK").is_err());
        assert!(selected_token(&segment, 1, "RUN HOME", "RUN").is_err());
        assert!(selected_token(&segment, 0, "RUN AWAY", "RUN").is_err());
        assert!(selected_token(&segment, usize::MAX, "RUN HOME", "RUN").is_err());
    }
}
