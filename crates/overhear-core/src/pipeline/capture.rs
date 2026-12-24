//! Audio capture supervision, ASR feeding, and folding of ASR events into segments.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::{Overhear, TAIL_MARGIN_MS};
use crate::asr::{AsrEvent, AsrToken, Fed, Recognizer};
use crate::audio::{self, CaptureConfig};
use crate::devices::{self, AudioDevice, DeviceKind};
use crate::gate::ClockMap;
use crate::model::{Segment, SegmentId, SegmentStatus, Token};
use crate::sync::MutexExt;

/// Delay bounds before restarting `pw-record`, growing exponentially on repeated failures.
const CAPTURE_RETRY_MIN: Duration = Duration::from_secs(1);
const CAPTURE_RETRY_MAX: Duration = Duration::from_secs(30);

impl Overhear {
    /// Return true while the capture subprocess is alive.
    pub fn is_capturing(&self) -> bool {
        self.capture
            .lock_recover()
            .as_ref()
            .is_some_and(|capture| capture.is_alive())
    }

    /// Restart `pw-record` automatically when the default audio device disconnects or PipeWire restarts.
    pub(super) async fn run_capture_supervisor(self: Arc<Self>) {
        let mut tick = tokio::time::interval(CAPTURE_RETRY_MIN);
        let mut wait = CAPTURE_RETRY_MIN;
        let mut next_attempt = Instant::now();
        loop {
            tick.tick().await;
            if self.is_capturing() {
                wait = CAPTURE_RETRY_MIN;
                continue;
            }
            if Instant::now() < next_attempt {
                continue;
            }
            let config = self.capture_config.lock_recover().clone();
            match audio::spawn(&config, self.audio_tx.clone()) {
                Ok(capture) => {
                    tracing::info!(target = ?config.target, "restarted audio capture");
                    let old = self.capture.lock_recover().replace(capture);
                    if let Some(old) = old {
                        old.stop();
                    }
                }
                Err(err) => tracing::warn!(%err, "failed to restart audio capture"),
            }
            // Back off exponentially when capture exits immediately (for example, when no audio device exists).
            next_attempt = Instant::now() + wait;
            wait = (wait * 2).min(CAPTURE_RETRY_MAX);
        }
    }

    /// List available PipeWire audio sinks and sources.
    pub fn audio_devices(&self) -> Vec<AudioDevice> {
        devices::list().unwrap_or_else(|err| {
            tracing::warn!(%err, "failed to list audio devices");
            Vec::new()
        })
    }

    /// Currently configured capture node id, or `None` for the default sink monitor.
    pub fn capture_target(&self) -> Option<String> {
        self.capture_config.lock_recover().target.clone()
    }

    /// Switch the active audio capture node (`None` restores the default sink monitor).
    ///
    /// Replaces only the `pw-record` child process while preserving the ASR session and ring buffer.
    pub fn set_capture_device(&self, device_id: Option<&str>) -> Result<()> {
        let mut config = self.capture_config.lock_recover();
        *config = resolve_capture(&config, device_id)?;

        let new_capture = audio::spawn(&config, self.audio_tx.clone())
            .context("failed to switch audio capture")?;
        // The replacement capture is already running before the previous process stops.
        let old = self.capture.lock_recover().replace(new_capture);
        if let Some(old) = old {
            old.stop();
        }
        tracing::info!(target = ?config.target, "switched the capture target");
        let target = config.target.clone();
        self.settings.update(|s| s.capture_target = target)
    }

    /// Zero out captured audio for `ms` milliseconds so audio replay on the default sink
    /// monitor does not re-transcribe itself into subtitle history.
    pub fn mute_for(&self, ms: u64) {
        let until = Instant::now() + Duration::from_millis(ms);
        let mut guard = self.mute_until.lock_recover();
        *guard = Some(guard.map_or(until, |previous| previous.max(until)));
    }

    pub fn is_muted(&self) -> bool {
        self.mute_until
            .lock_recover()
            .is_some_and(|until| Instant::now() < until)
    }
}

/// Counts of samples accepted vs. dropped by the ASR engine.
#[derive(Debug, Default)]
pub(super) struct FeedCounters {
    /// Cumulative samples accepted by ASR (advances the ASR internal clock).
    fed: u64,
    /// Cumulative samples dropped by ASR due to backpressure.
    dropped: u64,
}

/// Feed gated audio pieces into the ASR engine and record clock offsets.
///
/// Both silence-skipped samples and backpressure-dropped samples leave the ASR clock
/// unchanged, so their sum is recorded in `clock` to shift later token timestamps back.
pub(super) fn feed_pieces(
    recognizer: &mut dyn Recognizer,
    pieces: Vec<Vec<i16>>,
    skipped: u64,
    counters: &mut FeedCounters,
    clock: &mut ClockMap,
) -> Result<()> {
    if pieces.is_empty() {
        return Ok(());
    }
    clock.record(counters.fed, skipped + counters.dropped);
    for piece in pieces {
        match recognizer.feed(&piece)? {
            Fed::Accepted => counters.fed += piece.len() as u64,
            Fed::Dropped => {
                counters.dropped += piece.len() as u64;
                clock.record(counters.fed, skipped + counters.dropped);
            }
        }
    }
    Ok(())
}

/// Resolve a `CaptureConfig` for `device_id` (`None` selects the default sink monitor).
///
/// Sinks capture their monitor stream; sources capture directly.
pub(super) fn resolve_capture(
    base: &CaptureConfig,
    device_id: Option<&str>,
) -> Result<CaptureConfig> {
    let mut config = base.clone();
    match device_id {
        Some(id) => {
            let device = devices::list()?
                .into_iter()
                .find(|d| d.id == id)
                .ok_or_else(|| anyhow::anyhow!("audio device not found: {id}"))?;
            config.capture_sink = matches!(device.kind, DeviceKind::Sink);
            config.target = Some(device.id);
        }
        None => {
            config.capture_sink = true;
            config.target = None;
        }
    }
    Ok(config)
}

/// State machine folding ASR token events into `Segment` revisions.
pub(super) struct SegmentBuilder {
    next_id: SegmentId,
    asr_engine: &'static str,
    cant_keep_up_logged: Option<Instant>,
    cant_keep_up_suppressed: u64,
}

const CANT_KEEP_UP_LOG_INTERVAL: Duration = Duration::from_secs(10);

impl SegmentBuilder {
    pub(super) fn new(asr_engine: &'static str) -> Self {
        Self {
            next_id: 1,
            asr_engine,
            cant_keep_up_logged: None,
            cant_keep_up_suppressed: 0,
        }
    }

    fn log_cant_keep_up(&mut self) {
        let now = Instant::now();
        if self
            .cant_keep_up_logged
            .is_some_and(|at| now.duration_since(at) < CANT_KEEP_UP_LOG_INTERVAL)
        {
            self.cant_keep_up_suppressed += 1;
            return;
        }
        tracing::warn!(
            suppressed = self.cant_keep_up_suppressed,
            "ASR cannot keep up with real time"
        );
        self.cant_keep_up_logged = Some(now);
        self.cant_keep_up_suppressed = 0;
    }

    /// `to_abs` converts ASR session timestamps to ring-buffer wall timestamps.
    pub(super) fn apply(
        &mut self,
        event: AsrEvent,
        to_abs: impl Fn(u64) -> u64,
    ) -> Option<Segment> {
        match event {
            AsrEvent::Partial { text, tokens } => {
                if text.is_empty() {
                    return None;
                }
                Some(self.build(text, &tokens, SegmentStatus::Interim, &to_abs))
            }
            AsrEvent::Final { text, tokens } => {
                if text.is_empty() {
                    return None;
                }
                let segment = self.build(text, &tokens, SegmentStatus::Final, &to_abs);
                // Subsequent Partial events start a new segment id.
                self.next_id += 1;
                Some(segment)
            }
            AsrEvent::Silence => None,
            AsrEvent::CantKeepUp => {
                self.log_cant_keep_up();
                None
            }
        }
    }

    fn build(
        &self,
        text: String,
        tokens: &[AsrToken],
        status: SegmentStatus,
        to_abs: &impl Fn(u64) -> u64,
    ) -> Segment {
        let start_ms = to_abs(tokens.first().map(|t| t.time_ms).unwrap_or(0));
        let last_ms = tokens.last().map(|t| to_abs(t.time_ms)).unwrap_or(start_ms);
        let end_ms = if status == SegmentStatus::Final {
            last_ms + TAIL_MARGIN_MS
        } else {
            last_ms
        };

        Segment {
            id: self.next_id,
            start_ms,
            end_ms,
            status,
            source_text: text,
            tokens: merge_words(tokens, to_abs),
            translations: Vec::new(),
            translation_error: None,
            asr_engine: self.asr_engine.to_string(),
        }
    }
}

/// Merge subword ASR tokens (such as `" T"`, `"RA"`, `"N"`, `"S"`) into whole-word tokens
/// using word-boundary flags or leading whitespace so dictionary word clicks operate on full words.
fn merge_words(tokens: &[AsrToken], to_abs: &impl Fn(u64) -> u64) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::new();
    for t in tokens {
        let starts_word = t.word_boundary || t.raw.starts_with(' ');
        if starts_word || out.is_empty() {
            out.push(Token {
                index: 0, // Re-numbered after filtering empty tokens.
                surface: t.surface.clone(),
                start_ms: to_abs(t.time_ms),
                word_boundary: true,
                sentence_end: t.sentence_end,
            });
        } else if let Some(last) = out.last_mut() {
            last.surface.push_str(&t.surface);
            last.sentence_end |= t.sentence_end;
        }
    }
    // Drop whitespace-only boundary tokens before assigning sequential indices.
    out.retain(|t| !t.surface.is_empty());
    for (index, token) in out.iter_mut().enumerate() {
        token.index = index;
    }
    out
}

#[cfg(test)]
pub(in crate::pipeline) mod tests {
    use super::*;

    pub(in crate::pipeline) fn tok(raw: &str, boundary: bool, time_ms: u64) -> AsrToken {
        AsrToken {
            raw: raw.to_string(),
            surface: raw.trim().to_string(),
            logprob: -0.1,
            word_boundary: boundary,
            sentence_end: false,
            time_ms,
        }
    }

    #[test]
    fn subword_tokens_are_merged_into_words() {
        // `april-asr` emits subwords such as `" T"`, `"RA"`, `"N"`, `"S"`.
        let tokens = vec![
            tok(" WELL", true, 1680),
            tok(",", false, 1760),
            tok(" ", true, 2480),
            tok("T", false, 2480),
            tok("RA", false, 2520),
            tok("N", false, 2560),
            tok("S", false, 2640),
        ];
        let words = merge_words(&tokens, &|ms| ms);
        let surfaces: Vec<&str> = words.iter().map(|t| t.surface.as_str()).collect();
        assert_eq!(surfaces, vec!["WELL,", "TRANS"]);
        assert_eq!(words[0].start_ms, 1680);
        assert_eq!(words[1].start_ms, 2480);
        assert_eq!(words[1].index, 1);
    }

    /// Mock recognizer that drops every third audio chunk.
    struct Flaky {
        calls: usize,
    }

    impl Recognizer for Flaky {
        fn id(&self) -> &'static str {
            "flaky"
        }
        fn sample_rate(&self) -> u32 {
            16_000
        }
        fn feed(&mut self, _pcm: &[i16]) -> Result<Fed> {
            self.calls += 1;
            Ok(if self.calls.is_multiple_of(3) {
                Fed::Dropped
            } else {
                Fed::Accepted
            })
        }
        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn dropped_audio_shifts_later_tokens_back() {
        let mut asr = Flaky { calls: 0 };
        let mut counters = FeedCounters::default();
        let mut clock = ClockMap::default();
        // Six 100ms chunks (1600 samples each); chunks 3 and 6 are dropped.
        for _ in 0..6 {
            feed_pieces(&mut asr, vec![vec![0; 1600]], 0, &mut counters, &mut clock).unwrap();
        }
        assert_eq!(counters.fed, 1600 * 4);
        assert_eq!(counters.dropped, 1600 * 2);
        // 150ms in ASR time precedes the first drop and stays at 150ms wall time.
        assert_eq!(clock.to_absolute_ms(150, 16_000), 150);
        // 250ms in ASR time falls inside the fourth chunk (300ms..400ms wall time).
        assert_eq!(clock.to_absolute_ms(250, 16_000), 350);
    }
}
