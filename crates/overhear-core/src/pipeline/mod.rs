//! Wiring for capture -> ASR -> segmentation -> translation.
//!
//! Partial and final ASR hypotheses are emitted as updates to the same segment id,
//! allowing two-pass Whisper replacements to flow through the same GraphQL
//! subscription and normalized frontend cache.

mod capture;
mod refine;
mod translate;
mod vocab_export;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use anyhow::{Context, Result};
use tokio::sync::{broadcast, mpsc, watch};

use crate::anki::AnkiConnect;
use crate::asr::{APRIL_TOKEN_LATENCY_MS, AsrEvent, Recognizer};
use crate::audio::{self, CaptureConfig, CaptureHandle};
use crate::dict::{DictEntry, DictionaryRegistry};
use crate::gate::{ClockMap, SilenceGate};
use crate::model::{Segment, SegmentId, SegmentStatus};
use crate::ring::RingBuffer;
use crate::settings::{RubySettings, SettingsStore};
use crate::sync::{MutexExt, RwLockExt};
use crate::translate::TranslatorRegistry;
use crate::vocab::VocabStore;

use capture::{FeedCounters, SegmentBuilder, feed_pieces, resolve_capture};

pub use vocab_export::{AnkiExportFailure, AnkiExportResult};

/// Padding added after the end of a finalized segment so trailing speech is not clipped.
const TAIL_MARGIN_MS: u64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineChoice {
    /// Low-latency English recognition via `april-asr` (default).
    April,
    /// Deterministic mock recognizer that runs without external model files.
    Mock,
}

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub sample_rate: u32,
    pub ring_seconds: usize,
    pub target_lang: String,
    pub history_limit: usize,
    pub engine: EngineChoice,
    pub capture: CaptureConfig,
    /// Amplitude threshold below which audio is treated as silence (`0` disables the gate).
    pub silence_threshold: u16,
    /// Whether to spawn and supervise `pw-record` automatically (`false` for headless tests).
    pub spawn_capture: bool,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            sample_rate: 16_000,
            ring_seconds: 600, // 10 minutes
            target_lang: "ja".to_string(),
            history_limit: 500,
            engine: EngineChoice::April,
            capture: CaptureConfig::default(),
            silence_threshold: crate::gate::DEFAULT_THRESHOLD,
            spawn_capture: true,
        }
    }
}

/// Pluggable external services consumed by the `Overhear` pipeline.
pub struct Services {
    pub translators: Arc<TranslatorRegistry>,
    /// Thread count for the second-pass `whisper-server` refiner (`None` disables refinement support).
    pub whisper_threads: Option<usize>,
    pub dictionaries: Arc<DictionaryRegistry>,
    pub vocab: Arc<VocabStore>,
    pub anki: Arc<AnkiConnect>,
    pub settings: Arc<SettingsStore>,
    pub api_keys: Arc<crate::secrets::ApiKeys>,
}

pub struct Overhear {
    pub config: RuntimeConfig,
    pub ring: Arc<Mutex<RingBuffer>>,
    pub segments: Arc<RwLock<VecDeque<Segment>>>,
    pub updates: broadcast::Sender<Segment>,
    pub ruby_updates: watch::Sender<RubySettings>,
    pub translators: Arc<TranslatorRegistry>,
    whisper_threads: Option<usize>,
    refinement_enabled: AtomicBool,
    refinement_ready: AtomicBool,
    refinement_error: RwLock<Option<String>>,
    refine_task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub dictionaries: Arc<DictionaryRegistry>,
    pub vocab: Arc<VocabStore>,
    pub anki: Arc<AnkiConnect>,
    settings: Arc<SettingsStore>,
    api_keys: Arc<crate::secrets::ApiKeys>,
    /// Active translation target language, mutable at runtime from Settings.
    target_lang: RwLock<String>,
    /// Pending Whisper refinement queue; a single worker processes newest segments first.
    refine_queue: WorkQueue,
    /// Pending translation queue; a single worker processes newest segments first.
    translate_queue: WorkQueue,
    /// Whether the Whisper worker is currently refining a segment.
    refining: AtomicBool,
    /// Timestamp of the last published ASR event, used to detect speech pauses.
    last_speech: Mutex<Instant>,
    /// Last segment id queued by the pause watcher so the same line is not queued twice.
    last_pause_translated: AtomicU64,
    /// Deadline until which input is zeroed out so audio replay is not re-transcribed from the sink monitor.
    mute_until: Arc<Mutex<Option<Instant>>>,
    /// Active `pw-record` capture child and configuration, swappable at runtime.
    capture: Mutex<Option<CaptureHandle>>,
    capture_config: Mutex<CaptureConfig>,
    audio_tx: mpsc::UnboundedSender<Vec<i16>>,
}

impl Overhear {
    /// Start audio capture and ASR workers on the active Tokio runtime.
    pub fn start(mut config: RuntimeConfig, services: Services) -> Result<Arc<Self>> {
        // Restore the previously selected capture target; fall back to the default sink
        // if the saved device (such as an unplugged USB headset) is unavailable.
        if config.spawn_capture
            && let Some(saved) = services.settings.get().capture_target
        {
            match resolve_capture(&config.capture, Some(&saved)) {
                Ok(capture) => config.capture = capture,
                Err(err) => {
                    tracing::warn!(%err, "saved audio source is unavailable; starting with the default sink")
                }
            }
        }

        let (audio_tx, mut audio_rx) = mpsc::unbounded_channel::<Vec<i16>>();
        let (asr_tx, mut asr_rx) = mpsc::unbounded_channel::<AsrEvent>();

        let mut recognizer: Box<dyn Recognizer> = match config.engine {
            #[cfg(feature = "april")]
            EngineChoice::April => Box::new(crate::asr::april::AprilRecognizer::from_env(
                asr_tx.clone(),
            )?),
            #[cfg(not(feature = "april"))]
            EngineChoice::April => {
                anyhow::bail!("this build does not include the april feature")
            }
            EngineChoice::Mock => Box::new(crate::asr::mock::MockRecognizer::new(
                config.sample_rate,
                asr_tx.clone(),
            )),
        };
        if recognizer.sample_rate() != config.sample_rate {
            anyhow::bail!(
                "ASR sample rate ({} Hz) does not match configured sample rate ({} Hz)",
                recognizer.sample_rate(),
                config.sample_rate
            );
        }
        let asr_engine = recognizer.id();
        let capture = if config.spawn_capture {
            Some(
                audio::spawn(&config.capture, audio_tx.clone())
                    .context("failed to start audio capture")?,
            )
        } else {
            None
        };

        let ring = Arc::new(Mutex::new(RingBuffer::new(
            config.sample_rate,
            config.ring_seconds,
        )));
        let segments = Arc::new(RwLock::new(VecDeque::<Segment>::new()));
        let (updates, _) = broadcast::channel::<Segment>(256);

        let mute_until: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        // Track cumulative skipped samples whenever the gate withholds audio so ASR
        // token timestamps can be mapped back to ring-buffer wall time.
        let clock = Arc::new(Mutex::new(ClockMap::default()));

        // Buffer incoming audio into the ring and feed gated speech to the blocking ASR engine.
        {
            let ring = Arc::clone(&ring);
            let mute_until = Arc::clone(&mute_until);
            let clock = Arc::clone(&clock);
            let mut gate = SilenceGate::new(config.silence_threshold, config.sample_rate);
            let gate_enabled = config.silence_threshold > 0;

            tokio::task::spawn_blocking(move || {
                let mut counters = FeedCounters::default();
                while let Some(mut chunk) = audio_rx.blocking_recv() {
                    let muted = mute_until
                        .lock_recover()
                        .is_some_and(|until| Instant::now() < until);
                    // Keep the clock running without retaining the playback audio.
                    if muted {
                        chunk.fill(0);
                    }
                    ring.lock_recover().push(&chunk);

                    // Pause ASR feeding during silence and playback mutes to keep idle CPU near zero.
                    // When the gate is disabled, zeroed samples still advance the ASR clock while muted.
                    let pieces = if gate_enabled {
                        gate.admit(&chunk, muted)
                    } else {
                        vec![chunk]
                    };
                    let mut clock = clock.lock_recover();
                    if let Err(err) = feed_pieces(
                        recognizer.as_mut(),
                        pieces,
                        gate.skipped_samples(),
                        &mut counters,
                        &mut clock,
                    ) {
                        tracing::warn!(?err, "failed to feed audio to ASR");
                        break;
                    }
                }
                let _ = recognizer.flush();
                tracing::info!("ASR thread finished");
            });
        }

        let this = Arc::new(Self {
            config: config.clone(),
            ring,
            segments: Arc::clone(&segments),
            updates: updates.clone(),
            translators: services.translators,
            whisper_threads: services.whisper_threads,
            refinement_enabled: AtomicBool::new(false),
            refinement_ready: AtomicBool::new(false),
            refinement_error: RwLock::new(None),
            refine_task: tokio::sync::Mutex::new(None),
            dictionaries: services.dictionaries,
            vocab: services.vocab,
            anki: services.anki,
            ruby_updates: watch::channel(services.settings.get().ruby).0,
            settings: services.settings,
            api_keys: services.api_keys,
            target_lang: RwLock::new(config.target_lang.clone()),
            refine_queue: WorkQueue::default(),
            translate_queue: WorkQueue::default(),
            refining: AtomicBool::new(false),
            last_speech: Mutex::new(Instant::now()),
            last_pause_translated: AtomicU64::new(0),
            mute_until,
            capture: Mutex::new(capture),
            capture_config: Mutex::new(config.capture.clone()),
            audio_tx,
        });

        {
            let this = Arc::clone(&this);
            tokio::spawn(async move { this.run_translation_worker().await });
        }
        {
            let this = Arc::clone(&this);
            tokio::spawn(async move { this.run_pause_watcher().await });
        }
        if config.spawn_capture {
            let this = Arc::clone(&this);
            tokio::spawn(async move { this.run_capture_supervisor().await });
        }

        // Fold ASR events into segments.
        {
            let this = Arc::clone(&this);
            let sample_rate = config.sample_rate;
            tokio::spawn(async move {
                let mut builder = SegmentBuilder::new(asr_engine);
                while let Some(event) = asr_rx.recv().await {
                    // Convert ASR session time back to ring-buffer wall time before subtracting token latency.
                    let segment = {
                        let clock = clock.lock_recover();
                        let latency_ms = if asr_engine == "april" {
                            APRIL_TOKEN_LATENCY_MS
                        } else {
                            0
                        };
                        builder.apply(event, |ms| {
                            clock
                                .to_absolute_ms(ms, sample_rate)
                                .saturating_sub(latency_ms)
                        })
                    };
                    if let Some(segment) = segment {
                        this.publish(segment);
                    }
                }
                tracing::info!("ASR event stream finished");
            });
        }

        Ok(this)
    }

    /// Feed a chunk of mono PCM16 samples directly into the pipeline (used in headless tests).
    pub fn push_audio(&self, samples: &[i16]) {
        if !samples.is_empty() {
            let _ = self.audio_tx.send(samples.to_vec());
        }
    }

    /// Record a segment in history, broadcast it to subscribers, and enqueue finalized lines for Whisper.
    ///
    /// Automatic translation is not triggered on every segment because local CPU LLM inference
    /// cannot keep pace with continuous dialogue; translation runs only on manual requests
    /// ([`Self::request_translation`]) or when speech pauses on the latest finalized line.
    pub(in crate::pipeline) fn publish(self: &Arc<Self>, segment: Segment) {
        let is_final = segment.status == SegmentStatus::Final;
        *self.last_speech.lock_recover() = Instant::now();
        let id = segment.id;
        let has_text = !segment.source_text.is_empty();
        publish_recognition(
            &mut self.segments.write_recover(),
            segment,
            self.config.history_limit,
            &self.updates,
        );

        if is_final && has_text {
            self.refine_queue.push_if(id, || {
                self.refinement_enabled() && self.refinement_error().is_none()
            });
        }
    }

    // Serialize changes and broadcasts under the same lock. A worker holding an
    // old snapshot must never overwrite a newer revision or reinsert an evicted row.
    pub(in crate::pipeline) fn edit_segment(
        &self,
        id: SegmentId,
        expected_text: Option<&str>,
        edit: impl FnOnce(&mut Segment) -> bool,
    ) -> Option<Segment> {
        let mut history = self.segments.write_recover();
        let segment = matching_segment(&mut history, id, expected_text)?;
        if edit(segment) {
            let _ = self.updates.send(segment.clone());
        }
        Some(segment.clone())
    }

    pub fn set_ruby_settings(&self, ruby: RubySettings) -> Result<()> {
        ruby.validate()?;
        self.settings.update(|s| {
            s.ruby = ruby;
        })?;
        self.ruby_updates.send_replace(ruby);
        Ok(())
    }

    pub fn segment(&self, id: SegmentId) -> Option<Segment> {
        self.segments
            .read_recover()
            .iter()
            .find(|s| s.id == id)
            .cloned()
    }

    pub fn recent(&self, limit: usize) -> Vec<Segment> {
        let segments = self.segments.read_recover();
        segments.iter().rev().take(limit).rev().cloned().collect()
    }

    /// Slice PCM samples for `id` from the ring buffer, or `None` if already evicted.
    pub fn segment_audio(&self, id: SegmentId) -> Option<Vec<i16>> {
        let segment = self.segment(id)?;
        self.ring
            .lock_recover()
            .slice_ms(segment.start_ms, segment.end_ms)
    }

    /// Look up a word across registered dictionaries.
    pub fn lookup(&self, word: &str) -> Vec<DictEntry> {
        self.dictionaries.lookup(word)
    }
}

fn publish_recognition(
    history: &mut VecDeque<Segment>,
    mut segment: Segment,
    limit: usize,
    updates: &broadcast::Sender<Segment>,
) {
    if let Some(current) = matching_segment(history, segment.id, None) {
        if current.source_text == segment.source_text {
            segment.translations = std::mem::take(&mut current.translations);
            segment.translation_error = current.translation_error.take();
        }
        *current = segment.clone();
    } else {
        history.push_back(segment.clone());
        while history.len() > limit {
            history.pop_front();
        }
    }
    let _ = updates.send(segment);
}

fn matching_segment<'a>(
    history: &'a mut VecDeque<Segment>,
    id: SegmentId,
    expected_text: Option<&str>,
) -> Option<&'a mut Segment> {
    history.iter_mut().find(|segment| {
        segment.id == id && expected_text.is_none_or(|text| text == segment.source_text)
    })
}

/// Asynchronous work queue that pops newest segment ids first and parks while empty.
#[derive(Default)]
struct WorkQueue {
    pending: Mutex<NewestFirst>,
    wake: tokio::sync::Notify,
}

impl WorkQueue {
    fn push(&self, id: SegmentId) {
        self.push_if(id, || true);
    }

    fn push_if(&self, id: SegmentId, enabled: impl FnOnce() -> bool) {
        let mut pending = self.pending.lock_recover();
        if enabled() {
            pending.push(id);
            self.wake.notify_one();
        }
    }

    fn clear(&self) {
        self.pending.lock_recover().pending.clear();
    }

    async fn pop(&self) -> SegmentId {
        loop {
            let next = self.pending.lock_recover().pop_newest();
            if let Some(id) = next {
                return id;
            }
            self.wake.notified().await;
        }
    }

    fn len(&self) -> usize {
        self.pending.lock_recover().len()
    }
}

/// Deduplicated set of segment ids popped in descending (newest-first) order.
#[derive(Debug, Default)]
struct NewestFirst {
    pending: Vec<SegmentId>,
}

impl NewestFirst {
    fn push(&mut self, id: SegmentId) {
        if !self.pending.contains(&id) {
            self.pending.push(id);
        }
    }

    fn pop_newest(&mut self) -> Option<SegmentId> {
        let index = self
            .pending
            .iter()
            .enumerate()
            .max_by_key(|(_, id)| **id)
            .map(|(index, _)| index)?;
        Some(self.pending.swap_remove(index))
    }

    fn len(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
pub(in crate::pipeline) mod tests {
    use super::translate::apply_translation;
    use super::*;

    pub(in crate::pipeline) fn example_segment(id: SegmentId, text: &str) -> Segment {
        Segment {
            id,
            start_ms: 10,
            end_ms: 20,
            status: SegmentStatus::Final,
            source_text: text.into(),
            tokens: Vec::new(),
            translations: Vec::new(),
            translation_error: None,
            asr_engine: "mock".into(),
        }
    }

    pub(in crate::pipeline) fn translation(
        engine_id: &str,
        text: &str,
    ) -> crate::model::Translation {
        crate::model::Translation {
            engine_id: engine_id.into(),
            text: text.into(),
            target_lang: "ja".into(),
            fallback_from: None,
        }
    }

    #[test]
    fn unchanged_recognition_keeps_translations_but_stale_updates_are_rejected() {
        let (updates, mut subscriber) = broadcast::channel(8);
        let mut history = VecDeque::new();
        let mut original = example_segment(1, "First draft.");
        apply_translation(
            &mut original,
            Ok(translation("mock-a", "First translation.")),
        );
        publish_recognition(&mut history, original, 1, &updates);
        publish_recognition(
            &mut history,
            example_segment(1, "First draft."),
            1,
            &updates,
        );
        assert_eq!(history[0].translations[0].text, "First translation.");
        publish_recognition(
            &mut history,
            example_segment(1, "Corrected sentence."),
            1,
            &updates,
        );
        assert!(history[0].translations.is_empty());
        assert!(matching_segment(&mut history, 1, Some("First draft.")).is_none());
        assert!(matching_segment(&mut history, 1, Some("Corrected sentence.")).is_some());
        publish_recognition(
            &mut history,
            example_segment(2, "Next sentence."),
            1,
            &updates,
        );
        assert!(matching_segment(&mut history, 1, None).is_none());
        assert_eq!(subscriber.try_recv().unwrap().id, 1);
        assert_eq!(subscriber.try_recv().unwrap().translations.len(), 1);
        assert!(subscriber.try_recv().unwrap().translations.is_empty());
        assert_eq!(subscriber.try_recv().unwrap().id, 2);
    }

    #[test]
    fn pops_newest_first_and_ignores_duplicates() {
        let mut queue = NewestFirst::default();
        queue.push(1);
        queue.push(2);
        queue.push(2);
        queue.push(3);
        assert_eq!(queue.len(), 3);
        assert_eq!(queue.pop_newest(), Some(3));
        queue.push(4);
        assert_eq!(queue.pop_newest(), Some(4));
        assert_eq!(queue.pop_newest(), Some(2));
        assert_eq!(queue.pop_newest(), Some(1));
        assert_eq!(queue.pop_newest(), None);
    }
}
