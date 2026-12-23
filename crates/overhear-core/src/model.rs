//! Core domain types flowing through the subtitle pipeline and projected by GraphQL.

use serde::{Deserialize, Serialize};

pub type SegmentId = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SegmentStatus {
    /// Interim recognition hypothesis; later replaced in-place under the same segment ID.
    Interim,
    /// Recognition has finalized. Optional refinement can still replace the text.
    Final,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Token {
    pub index: usize,
    /// Trimmed display word (`april-asr` encodes word boundaries via leading spaces).
    pub surface: String,
    pub start_ms: u64,
    pub word_boundary: bool,
    pub sentence_end: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Translation {
    pub engine_id: String,
    pub text: String,
    pub target_lang: String,
    /// Original engine ID when automatic fallback handled a failed primary translator.
    pub fallback_from: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Segment {
    pub id: SegmentId,
    pub start_ms: u64,
    pub end_ms: u64,
    pub status: SegmentStatus,
    pub source_text: String,
    pub tokens: Vec<Token>,
    /// At most one translation per engine, ordered by last successful update.
    pub translations: Vec<Translation>,
    /// Error message from the most recent failed translation attempt; cleared once translated.
    pub translation_error: Option<String>,
    pub asr_engine: String,
}

impl Segment {
    pub fn duration_ms(&self) -> u64 {
        self.end_ms.saturating_sub(self.start_ms)
    }
}
