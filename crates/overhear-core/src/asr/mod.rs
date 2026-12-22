//! Speech recognition engine abstraction.
//!
//! Uses a strategy pattern like translation so two-pass ASR (immediate hypotheses
//! from `april-asr` followed by finalized replacements from `whisper.cpp`) hides
//! concrete engines behind a common trait.

use anyhow::Result;

#[cfg(feature = "april")]
pub mod april;
pub mod mock;
pub mod whisper;

/// Average delay between spoken audio onset and `april-asr` token timestamps.
///
/// Subtracted after `ClockMap::to_absolute_ms` so whisper audio slices do not
/// clip the start of an utterance or bleed into the next sentence.
pub const APRIL_TOKEN_LATENCY_MS: u64 = 400;

#[derive(Debug, Clone)]
pub struct AsrToken {
    /// Raw token returned by the engine (`april-asr` marks word starts with a leading space).
    pub raw: String,
    /// Trimmed token surface used for display and dictionary lookup.
    pub surface: String,
    pub logprob: f32,
    pub word_boundary: bool,
    pub sentence_end: bool,
    /// Cumulative milliseconds of audio fed into the ASR session when this token occurred.
    pub time_ms: u64,
}

#[derive(Debug, Clone)]
pub enum AsrEvent {
    /// Interim hypothesis; subsequent `Partial` or `Final` events overwrite the same utterance.
    Partial { text: String, tokens: Vec<AsrToken> },
    /// Finalized utterance; the next `Partial` starts a new segment id.
    Final { text: String, tokens: Vec<AsrToken> },
    /// Silence detected by the engine.
    Silence,
    /// Engine could not keep up with real-time input.
    CantKeepUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fed {
    Accepted,
    Dropped,
}

pub trait Recognizer: Send {
    fn id(&self) -> &'static str;
    fn sample_rate(&self) -> u32;
    /// Feed mono PCM16 samples; recognition events are emitted to the channel passed at creation.
    ///
    /// Returns `Fed::Dropped` when the engine discards audio due to backpressure.
    /// Dropped audio does not advance the engine's internal clock, so callers account
    /// for the offset externally.
    fn feed(&mut self, pcm: &[i16]) -> Result<Fed>;
    /// Flush any buffered audio and emit final recognition results.
    fn flush(&mut self) -> Result<()>;
}

/// Join raw tokens into display text.
pub fn tokens_to_text(tokens: &[AsrToken]) -> String {
    let joined: String = tokens.iter().map(|t| t.raw.as_str()).collect();
    joined.trim().to_string()
}
