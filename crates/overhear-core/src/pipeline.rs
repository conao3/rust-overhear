//! Wiring for capture -> ASR -> segmentation -> translation.
//!
//! Partial and final ASR hypotheses are emitted as updates to the same segment id,
//! allowing two-pass Whisper replacements to flow through the same GraphQL
//! subscription and normalized frontend cache.

use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::sync::{broadcast, mpsc, watch};

use crate::anki::{AnkiConnect, AnkiNote, DEFAULT_DECK, DEFAULT_MODEL, escape_field};
use crate::asr::whisper::WhisperRefiner;
use crate::asr::{APRIL_TOKEN_LATENCY_MS, AsrEvent, AsrToken, Fed, Recognizer};
use crate::audio::{self, CaptureConfig, CaptureHandle};
use crate::devices::{self, AudioDevice, DeviceKind};
use crate::dict::{DictEntry, DictionaryRegistry, normalize_surface};
use crate::gate::{ClockMap, SilenceGate};
use crate::model::{Segment, SegmentId, SegmentStatus, Token};
use crate::ring::RingBuffer;
use crate::settings::{RubySettings, SettingsStore};
use crate::translate::{TranslateRequest, TranslatorRegistry};
use crate::vocab::{NewVocab, VocabItem, VocabStore};

/// Padding added after the end of a finalized segment so trailing speech is not clipped.
const TAIL_MARGIN_MS: u64 = 500;

/// Minimum segment duration eligible for Whisper refinement; shorter clips are mostly noise or backchannels.
const MIN_REFINE_MS: u64 = 600;

/// Delay bounds before restarting `pw-record`, growing exponentially on repeated failures.
const CAPTURE_RETRY_MIN: Duration = Duration::from_secs(1);
const CAPTURE_RETRY_MAX: Duration = Duration::from_secs(30);

/// Skip Whisper refinement for segments older than this age so CPU load does not lag behind live captions.
const REFINE_MAX_AGE_MS: u64 = 30_000;

/// Speech pause duration after which the latest finalized line is queued for automatic translation.
const PAUSE_TRANSLATE_MS: u64 = 1500;

/// Interval for polling `whisper-server` child health while the refinement queue is idle.
const REFINE_HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(250);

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
        if config.spawn_capture {
            if let Some(saved) = services.settings.get().capture_target {
                match resolve_capture(&config.capture, Some(&saved)) {
                    Ok(capture) => config.capture = capture,
                    Err(err) => tracing::warn!(%err, "保存した音源が無いので既定シンクで起動する"),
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
                anyhow::bail!("april フィーチャが無効なビルドです")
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
            Some(audio::spawn(&config.capture, audio_tx.clone()).context("音声キャプチャの起動")?)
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
                        .lock()
                        .ok()
                        .and_then(|g| *g)
                        .is_some_and(|until| Instant::now() < until);
                    // Keep the clock running without retaining the playback audio.
                    if muted {
                        chunk.fill(0);
                    }
                    if let Ok(mut ring) = ring.lock() {
                        ring.push(&chunk);
                    }

                    // Pause ASR feeding during silence and playback mutes to keep idle CPU near zero.
                    // When the gate is disabled, zeroed samples still advance the ASR clock while muted.
                    let pieces = if gate_enabled {
                        gate.admit(&chunk, muted)
                    } else {
                        vec![chunk]
                    };
                    let Ok(mut clock) = clock.lock() else { break };
                    if let Err(err) = feed_pieces(
                        recognizer.as_mut(),
                        pieces,
                        gate.skipped_samples(),
                        &mut counters,
                        &mut clock,
                    ) {
                        tracing::warn!(?err, "ASR への供給に失敗した");
                        break;
                    }
                }
                let _ = recognizer.flush();
                tracing::info!("ASR スレッドを終了した");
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
                        let Ok(clock) = clock.lock() else { break };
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
                tracing::info!("ASR イベントの購読を終了した");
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
    fn publish(self: &Arc<Self>, segment: Segment) {
        let is_final = segment.status == SegmentStatus::Final;
        if let Ok(mut last) = self.last_speech.lock() {
            *last = Instant::now();
        }
        let id = segment.id;
        let has_text = !segment.source_text.is_empty();
        if let Ok(mut history) = self.segments.write() {
            publish_recognition(
                &mut history,
                segment,
                self.config.history_limit,
                &self.updates,
            );
        }

        if is_final && has_text {
            self.refine_queue.push_if(id, || {
                self.refinement_enabled() && self.refinement_error().is_none()
            });
        }
    }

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

    /// Process Whisper refinements serially, prioritizing the newest segment first
    /// so currently visible captions are refined before older backlog entries.
    async fn run_refine_worker(self: Arc<Self>, threads: usize) -> Result<()> {
        let whisper = WhisperRefiner::spawn_from_env(threads)?;
        self.run_refine_worker_with(whisper).await
    }

    async fn run_refine_worker_with(self: Arc<Self>, mut whisper: WhisperRefiner) -> Result<()> {
        whisper.wait_ready(Duration::from_secs(60)).await?;
        self.refinement_ready.store(true, Ordering::Relaxed);
        let mut health_tick = tokio::time::interval(REFINE_HEALTH_POLL_INTERVAL);
        health_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let id = tokio::select! {
                id = self.refine_queue.pop() => id,
                _ = health_tick.tick() => {
                    whisper.check_alive()?;
                    continue;
                }
            };
            whisper.check_alive()?;
            self.refining.store(true, Ordering::Relaxed);
            let outcome = self.refine_segment(id, &mut whisper).await;
            self.refining.store(false, Ordering::Relaxed);
            outcome?;
            whisper.check_alive()?;
        }
    }

    fn spawn_managed_refine_worker<F>(
        self: &Arc<Self>,
        make_future: impl FnOnce(Arc<Self>) -> F,
    ) -> tokio::task::JoinHandle<()>
    where
        F: Future<Output = Result<()>> + Send + 'static,
    {
        let this = Arc::clone(self);
        let fut = make_future(Arc::clone(&this));
        tokio::spawn(async move {
            if let Err(err) = fut.await {
                tracing::warn!(%err, "failed to run whisper refinement worker");
                if let Ok(mut error) = this.refinement_error.write() {
                    *error = Some(err.to_string());
                }
                this.refining.store(false, Ordering::Relaxed);
                this.refinement_ready.store(false, Ordering::Relaxed);
                this.refinement_enabled.store(false, Ordering::Relaxed);
                this.refine_queue.clear();
            }
        })
    }

    pub fn refinement_enabled(&self) -> bool {
        self.refinement_enabled.load(Ordering::Relaxed)
    }

    pub fn refinement_available(&self) -> bool {
        self.whisper_threads.is_some()
    }

    pub fn refinement_ready(&self) -> bool {
        self.refinement_ready.load(Ordering::Relaxed)
    }

    pub fn refinement_error(&self) -> Option<String> {
        self.refinement_error
            .read()
            .ok()
            .and_then(|error| error.clone())
    }

    pub async fn set_refinement_enabled(self: &Arc<Self>, enabled: bool) -> Result<()> {
        let mut task = self.refine_task.lock().await;
        if enabled && !self.refinement_available() {
            anyhow::bail!("この起動設定では字幕の精度補正を利用できません");
        }
        self.settings.update(|s| s.refinement_enabled = enabled)?;
        if enabled == self.refinement_enabled() {
            return Ok(());
        }
        self.refinement_enabled.store(false, Ordering::Relaxed);
        if let Some(worker) = task.take() {
            worker.abort();
            let _ = worker.await;
        }
        self.refine_queue.clear();
        self.refining.store(false, Ordering::Relaxed);
        self.refinement_ready.store(false, Ordering::Relaxed);
        *self
            .refinement_error
            .write()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))? = None;
        if let Some(threads) = self.whisper_threads.filter(|_| enabled) {
            self.refinement_enabled.store(true, Ordering::Relaxed);
            *task =
                Some(self.spawn_managed_refine_worker(move |this| this.run_refine_worker(threads)));
        }
        Ok(())
    }

    /// Return true while the capture subprocess is alive.
    pub fn is_capturing(&self) -> bool {
        self.capture
            .lock()
            .ok()
            .is_some_and(|slot| slot.as_ref().is_some_and(|c| c.is_alive()))
    }

    /// Restart `pw-record` automatically when the default audio device disconnects or PipeWire restarts.
    async fn run_capture_supervisor(self: Arc<Self>) {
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
            let config = match self.capture_config.lock() {
                Ok(config) => config.clone(),
                Err(_) => return,
            };
            match audio::spawn(&config, self.audio_tx.clone()) {
                Ok(capture) => {
                    tracing::info!(target = ?config.target, "音声キャプチャを起動し直した");
                    if let Ok(mut slot) = self.capture.lock() {
                        if let Some(old) = slot.replace(capture) {
                            old.stop();
                        }
                    }
                }
                Err(err) => tracing::warn!(%err, "音声キャプチャを起動し直せなかった"),
            }
            // Back off exponentially when capture exits immediately (for example, when no audio device exists).
            next_attempt = Instant::now() + wait;
            wait = (wait * 2).min(CAPTURE_RETRY_MAX);
        }
    }

    /// Queue the latest finalized segment for translation after speech pauses,
    /// waiting for any pending Whisper refinement so translation sees punctuated text.
    async fn run_pause_watcher(self: Arc<Self>) {
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        loop {
            tick.tick().await;
            let paused = self
                .last_speech
                .lock()
                .is_ok_and(|last| last.elapsed() >= Duration::from_millis(PAUSE_TRANSLATE_MS));
            let refined = self.refine_queue.len() == 0 && !self.refining.load(Ordering::Relaxed);
            if !paused || !refined {
                continue;
            }
            let latest = self
                .segments
                .read()
                .ok()
                .and_then(|segments| segments.back().cloned());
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
    async fn run_translation_worker(self: Arc<Self>) {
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

    // Serialize changes and broadcasts under the same lock. A worker holding an
    // old snapshot must never overwrite a newer revision or reinsert an evicted row.
    fn edit_segment(
        &self,
        id: SegmentId,
        expected_text: Option<&str>,
        edit: impl FnOnce(&mut Segment) -> bool,
    ) -> Option<Segment> {
        let mut history = self.segments.write().ok()?;
        let segment = matching_segment(&mut history, id, expected_text)?;
        if edit(segment) {
            let _ = self.updates.send(segment.clone());
        }
        Some(segment.clone())
    }

    /// List available PipeWire audio sinks and sources.
    pub fn audio_devices(&self) -> Vec<AudioDevice> {
        devices::list().unwrap_or_else(|err| {
            tracing::warn!(%err, "音声デバイスを列挙できなかった");
            Vec::new()
        })
    }

    /// Currently configured capture node id, or `None` for the default sink monitor.
    pub fn capture_target(&self) -> Option<String> {
        self.capture_config
            .lock()
            .ok()
            .and_then(|c| c.target.clone())
    }

    /// Switch the active audio capture node (`None` restores the default sink monitor).
    ///
    /// Replaces only the `pw-record` child process while preserving the ASR session and ring buffer.
    pub fn set_capture_device(&self, device_id: Option<&str>) -> Result<()> {
        let mut config = self
            .capture_config
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        *config = resolve_capture(&config, device_id)?;

        let new_capture =
            audio::spawn(&config, self.audio_tx.clone()).context("音声キャプチャの切り替え")?;
        if let Ok(mut slot) = self.capture.lock() {
            // Start the replacement capture before stopping the previous process.
            if let Some(old) = slot.replace(new_capture) {
                old.stop();
            }
        }
        tracing::info!(target = ?config.target, "キャプチャ先を切り替えた");
        let target = config.target.clone();
        self.settings.update(|s| s.capture_target = target)
    }

    pub fn set_ruby_settings(&self, ruby: RubySettings) -> Result<()> {
        ruby.validate()?;
        self.settings.update(|s| {
            s.ruby = ruby;
        })?;
        self.ruby_updates.send_replace(ruby);
        Ok(())
    }

    pub fn target_lang(&self) -> String {
        self.target_lang
            .read()
            .map(|l| l.clone())
            .unwrap_or_default()
    }

    /// Change the translation target language and persist it for future launches.
    pub fn set_target_lang(&self, lang: &str) -> Result<()> {
        let lang = lang.trim();
        if lang.is_empty() {
            anyhow::bail!("言語が空");
        }
        *self
            .target_lang
            .write()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))? = lang.to_string();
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

    /// Zero out captured audio for `ms` milliseconds so audio replay on the default sink
    /// monitor does not re-transcribe itself into subtitle history.
    pub fn mute_for(&self, ms: u64) {
        if let Ok(mut guard) = self.mute_until.lock() {
            let until = Instant::now() + Duration::from_millis(ms);
            *guard = Some(guard.map_or(until, |previous| previous.max(until)));
        }
    }

    pub fn is_muted(&self) -> bool {
        self.mute_until
            .lock()
            .ok()
            .and_then(|g| *g)
            .is_some_and(|until| Instant::now() < until)
    }

    pub fn segment(&self, id: SegmentId) -> Option<Segment> {
        self.segments
            .read()
            .ok()?
            .iter()
            .find(|s| s.id == id)
            .cloned()
    }

    pub fn recent(&self, limit: usize) -> Vec<Segment> {
        let Ok(segments) = self.segments.read() else {
            return Vec::new();
        };
        segments.iter().rev().take(limit).rev().cloned().collect()
    }

    /// Slice PCM samples for `id` from the ring buffer, or `None` if already evicted.
    pub fn segment_audio(&self, id: SegmentId) -> Option<Vec<i16>> {
        let segment = self.segment(id)?;
        let ring = self.ring.lock().ok()?;
        ring.slice_ms(segment.start_ms, segment.end_ms)
    }

    /// Refine a finalized segment with `whisper.cpp` (second pass of two-pass ASR)
    /// and broadcast the punctuated replacement under the same segment id.
    ///
    /// Returns `Err` only when the `whisper-server` child process itself has died so
    /// the supervisor task can shut down cleanly and surface `refinement_error`.
    async fn refine_segment(
        self: &Arc<Self>,
        id: SegmentId,
        whisper: &mut WhisperRefiner,
    ) -> Result<Option<Segment>> {
        let Some(segment) = self.segment(id) else {
            return Ok(None);
        };
        if segment.asr_engine.contains("whisper") {
            return Ok(None); // Avoid refining the same segment twice.
        }
        if segment.duration_ms() < MIN_REFINE_MS {
            return Ok(None); // Skip very short segments.
        }
        let Ok(now_ms) = self.ring.lock().map(|r| r.total_ms()) else {
            return Ok(None);
        };
        if segment.end_ms + REFINE_MAX_AGE_MS < now_ms {
            return Ok(None); // Segment has already scrolled past the active window.
        }

        let (start_ms, end_ms) = self.refine_span(&segment);
        let Some(audio) = self
            .ring
            .lock()
            .ok()
            .and_then(|ring| ring.slice_ms(start_ms, end_ms))
        else {
            return Ok(None);
        };
        let text = match whisper.refine(&audio, self.config.sample_rate).await {
            Ok(text) if !text.is_empty() => text,
            Ok(_) => return Ok(None),
            Err(err) => {
                // Check whether the failure was caused by `whisper-server` crashing.
                // Re-check after a short delay in case the socket closed just before
                // the kernel transitioned the child process to zombie state.
                whisper.check_alive()?;
                tokio::time::sleep(Duration::from_millis(50)).await;
                whisper.check_alive()?;
                // Child is still alive; keep the first-pass transcript and continue.
                tracing::warn!(%err, "whisper での差し替えに失敗した");
                return Ok(None);
            }
        };

        let mut needs_translation = false;
        let updated = self.edit_segment(id, Some(&segment.source_text), |current| {
            if current.source_text != text {
                needs_translation = !current.translations.is_empty();
                current.translations.clear();
                current.translation_error = None;
                current.tokens = words_from_text(&text, current.start_ms, current.end_ms);
                current.source_text = text;
            }
            current.asr_engine = format!("{}+whisper", current.asr_engine);
            true
        });
        if needs_translation && self.translators.default_id() != "none" {
            self.translate_queue.push(id);
        }
        Ok(updated)
    }

    /// Compute the audio span passed to Whisper, adding lead-in/tail padding while
    /// clamping against adjacent segments so neighboring utterances do not bleed in.
    fn refine_span(&self, segment: &Segment) -> (u64, u64) {
        let mut start = WhisperRefiner::lead_in(segment.start_ms);
        let mut end = segment.end_ms;
        if let Ok(segments) = self.segments.read() {
            if let Some(prev) = segments.iter().rev().find(|s| s.id < segment.id) {
                start = start.max(prev.end_ms.saturating_sub(TAIL_MARGIN_MS));
            }
            if let Some(next) = segments.iter().find(|s| s.id > segment.id) {
                end = end.min(next.start_ms);
            }
        }
        (start.min(segment.start_ms), end.max(segment.start_ms + 1))
    }

    /// Look up a word across registered dictionaries.
    pub fn lookup(&self, word: &str) -> Vec<DictEntry> {
        self.dictionaries.lookup(word)
    }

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
            .ok_or_else(|| anyhow::anyhow!("segment {segment_id} が見つからない"))?;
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
                .lock()
                .ok()
                .and_then(|ring| ring.slice_ms(segment.start_ms, segment.end_ms)),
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
                        reason: "語彙が見つからない".into(),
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
                Err(format!("{} は訳文を返さなかった", translation.engine_id))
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

fn apply_translation(segment: &mut Segment, result: Result<crate::model::Translation, String>) {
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
    token.ok_or_else(|| anyhow::anyhow!("字幕が更新されたため、単語を開き直して保存してください"))
}

/// Counts of samples accepted vs. dropped by the ASR engine.
#[derive(Debug, Default)]
struct FeedCounters {
    /// Cumulative samples accepted by ASR (advances the ASR internal clock).
    fed: u64,
    /// Cumulative samples dropped by ASR due to backpressure.
    dropped: u64,
}

/// Feed gated audio pieces into the ASR engine and record clock offsets.
///
/// Both silence-skipped samples and backpressure-dropped samples leave the ASR clock
/// unchanged, so their sum is recorded in `clock` to shift later token timestamps back.
fn feed_pieces(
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
fn resolve_capture(base: &CaptureConfig, device_id: Option<&str>) -> Result<CaptureConfig> {
    let mut config = base.clone();
    match device_id {
        Some(id) => {
            let device = devices::list()?
                .into_iter()
                .find(|d| d.id == id)
                .ok_or_else(|| anyhow::anyhow!("音声デバイスが見つからない: {id}"))?;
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
        if let Ok(mut pending) = self.pending.lock() {
            if enabled() {
                pending.push(id);
                self.wake.notify_one();
            }
        }
    }

    fn clear(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.pending.clear();
        }
    }

    async fn pop(&self) -> SegmentId {
        loop {
            let next = self.pending.lock().ok().and_then(|mut p| p.pop_newest());
            if let Some(id) = next {
                return id;
            }
            self.wake.notified().await;
        }
    }

    fn len(&self) -> usize {
        self.pending.lock().map(|p| p.len()).unwrap_or(0)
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

/// Split Whisper's refined sentence into word tokens distributed evenly across `[start_ms, end_ms]`.
fn words_from_text(text: &str, start_ms: u64, end_ms: u64) -> Vec<Token> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let span = end_ms.saturating_sub(start_ms);
    let step = span / words.len().max(1) as u64;
    words
        .iter()
        .enumerate()
        .map(|(index, word)| Token {
            index,
            surface: (*word).to_string(),
            start_ms: start_ms + step * index as u64,
            word_boundary: true,
            sentence_end: word.ends_with(['.', '!', '?']),
        })
        .collect()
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

/// State machine folding ASR token events into `Segment` revisions.
struct SegmentBuilder {
    next_id: SegmentId,
    asr_engine: &'static str,
    cant_keep_up_logged: Option<Instant>,
    cant_keep_up_suppressed: u64,
}

const CANT_KEEP_UP_LOG_INTERVAL: Duration = Duration::from_secs(10);

impl SegmentBuilder {
    fn new(asr_engine: &'static str) -> Self {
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
            "ASR が実時間に追いつけていない"
        );
        self.cant_keep_up_logged = Some(now);
        self.cant_keep_up_suppressed = 0;
    }

    /// `to_abs` converts ASR session timestamps to ring-buffer wall timestamps.
    fn apply(&mut self, event: AsrEvent, to_abs: impl Fn(u64) -> u64) -> Option<Segment> {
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
mod tests {
    use super::*;

    fn tok(raw: &str, boundary: bool, time_ms: u64) -> AsrToken {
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

    fn example_segment(id: SegmentId, text: &str) -> Segment {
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

    fn translation(engine_id: &str, text: &str) -> crate::model::Translation {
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

#[cfg(test)]
mod refine_tests {
    use super::*;
    use std::process::{Command, Stdio};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn headless_overhear() -> (Arc<Overhear>, tempfile::TempDir) {
        let dir = tempfile::TempDir::new().unwrap();
        let settings = Arc::new(SettingsStore::open(dir.path()).unwrap());
        let vocab = Arc::new(VocabStore::open(dir.path()).unwrap());
        let api_keys = Arc::new(
            crate::secrets::ApiKeys::load(
                Box::new(crate::secrets::tests::MemoryBackend::default()),
                &[],
            )
            .unwrap(),
        );
        let translators =
            Arc::new(TranslatorRegistry::with_defaults(Arc::clone(&api_keys)).unwrap());
        translators.set_default("none").unwrap();
        let services = Services {
            translators,
            whisper_threads: Some(1),
            dictionaries: Arc::new(DictionaryRegistry::new(Vec::new())),
            vocab,
            anki: Arc::new(AnkiConnect::new("http://127.0.0.1:1")),
            settings,
            api_keys,
        };
        let config = RuntimeConfig {
            engine: EngineChoice::Mock,
            spawn_capture: false,
            silence_threshold: 0,
            ..RuntimeConfig::default()
        };
        (Overhear::start(config, services).unwrap(), dir)
    }

    #[test]
    fn distributes_word_timings_over_the_segment() {
        let tokens = words_from_text("I have to go now.", 1000, 3000);
        assert_eq!(tokens.len(), 5);
        assert_eq!(tokens[0].surface, "I");
        assert_eq!(tokens[0].start_ms, 1000);
        // 5 words spread evenly across 2000ms -> 400ms step.
        assert_eq!(tokens[1].start_ms, 1400);
        assert_eq!(tokens[4].start_ms, 2600);
        // Only the sentence-final word sets `sentence_end`.
        assert!(tokens[4].sentence_end);
        assert!(!tokens[0].sentence_end);
        // Sequential 0-based indices.
        assert_eq!(tokens[4].index, 4);
    }

    #[test]
    fn empty_text_yields_no_tokens() {
        assert!(words_from_text("   ", 0, 1000).is_empty());
    }

    #[tokio::test]
    async fn whisper_runtime_crash_resets_flags_and_records_error() {
        let (overhear, _dir) = headless_overhear();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
        });

        let child = Command::new("sh")
            .args(["-c", "sleep 0.3; exit 7"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let refiner = WhisperRefiner::for_test(format!("http://{addr}"), child);

        overhear.refinement_enabled.store(true, Ordering::Relaxed);
        let handle =
            overhear.spawn_managed_refine_worker(move |this| this.run_refine_worker_with(refiner));

        server.await.unwrap();
        let ready_deadline = Instant::now() + Duration::from_secs(2);
        while !overhear.refinement_ready() && Instant::now() < ready_deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(overhear.refinement_ready());

        tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .expect("refine worker did not terminate after whisper crash")
            .unwrap();

        assert!(!overhear.refinement_enabled());
        assert!(!overhear.refinement_ready());
        let err = overhear
            .refinement_error()
            .expect("refinement_error must be recorded");
        assert!(err.contains("exited unexpectedly"), "{err}");
    }

    #[tokio::test]
    async fn whisper_crash_during_inference_resets_flags_and_records_error() {
        let (overhear, _dir) = headless_overhear();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let child = Command::new("sh")
            .args(["-c", "sleep 10"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let refiner = WhisperRefiner::for_test(format!("http://{addr}"), child);

        let server = tokio::spawn(async move {
            // First request: `wait_ready` GET /.
            let (mut ready_stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let _ = ready_stream.read(&mut buf).await;
            let _ = ready_stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;

            // Second request: `/inference` POST; kill the child mid-request and drop socket.
            let (infer_stream, _) = listener.accept().await.unwrap();
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            drop(infer_stream);
        });

        overhear.refinement_enabled.store(true, Ordering::Relaxed);
        let handle =
            overhear.spawn_managed_refine_worker(move |this| this.run_refine_worker_with(refiner));

        // Wait until ready, then push buffered audio and publish a finalized segment >= 600ms.
        let ready_deadline = Instant::now() + Duration::from_secs(2);
        while !overhear.refinement_ready() && Instant::now() < ready_deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(overhear.refinement_ready());

        overhear.ring.lock().unwrap().push(&vec![500i16; 32_000]);
        overhear.publish(Segment {
            id: 1,
            start_ms: 0,
            end_ms: 1_500,
            status: SegmentStatus::Final,
            source_text: "THE QUICK BROWN FOX".into(),
            tokens: words_from_text("THE QUICK BROWN FOX", 0, 1_500),
            translations: Vec::new(),
            translation_error: None,
            asr_engine: "mock".into(),
        });

        server.await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), handle)
            .await
            .expect("refine worker did not exit after crash during inference")
            .unwrap();

        assert!(!overhear.refinement_enabled());
        assert!(!overhear.refinement_ready());
        let err = overhear
            .refinement_error()
            .expect("refinement_error must be recorded");
        assert!(err.contains("exited unexpectedly"), "{err}");
    }

    #[tokio::test]
    async fn segments_finalized_while_whisper_is_starting_are_refined_when_ready() {
        let (overhear, _dir) = headless_overhear();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (allow_ready_tx, allow_ready_rx) = tokio::sync::oneshot::channel::<()>();

        let server = tokio::spawn(async move {
            // Hold readiness until the test has published a finalized segment.
            let _ = allow_ready_rx.await;
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut req = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = stream.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&chunk[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let headers = String::from_utf8_lossy(&req[..pos]);
                            for line in headers.lines() {
                                if let Some(v) =
                                    line.to_ascii_lowercase().strip_prefix("content-length:")
                                {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if req.len() >= end + content_len {
                            break;
                        }
                    }
                }
                if req.starts_with(b"GET ") {
                    let _ = stream
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                } else if req.starts_with(b"POST ") {
                    let body = r#"{"text":"The quick brown fox."}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.flush().await;
                    break;
                }
            }
        });

        let child = Command::new("sh")
            .args(["-c", "sleep 10"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let refiner = WhisperRefiner::for_test(format!("http://{addr}"), child);

        overhear.refinement_enabled.store(true, Ordering::Relaxed);
        let handle =
            overhear.spawn_managed_refine_worker(move |this| this.run_refine_worker_with(refiner));
        assert!(overhear.refinement_enabled());
        assert!(!overhear.refinement_ready());

        // Publish a finalized segment before `refinement_ready` becomes true.
        overhear.ring.lock().unwrap().push(&vec![500i16; 32_000]);
        overhear.publish(Segment {
            id: 1,
            start_ms: 0,
            end_ms: 1_500,
            status: SegmentStatus::Final,
            source_text: "THE QUICK BROWN FOX".into(),
            tokens: words_from_text("THE QUICK BROWN FOX", 0, 1_500),
            translations: Vec::new(),
            translation_error: None,
            asr_engine: "mock".into(),
        });

        let _ = allow_ready_tx.send(());
        server.await.unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        while overhear.segment(1).unwrap().source_text != "The quick brown fox."
            && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let refined = overhear.segment(1).unwrap();
        assert_eq!(refined.source_text, "The quick brown fox.");
        assert_eq!(refined.asr_engine, "mock+whisper");

        handle.abort();
        let _ = handle.await;
    }

    #[tokio::test]
    async fn whisper_startup_failure_resets_refinement_enabled() {
        let (overhear, _dir) = headless_overhear();
        overhear.refinement_enabled.store(true, Ordering::Relaxed);
        let handle = overhear.spawn_managed_refine_worker(|_this| async {
            let _ = WhisperRefiner::spawn("/nonexistent/whisper-model.bin", 1)?;
            Ok(())
        });
        handle.await.unwrap();
        assert!(!overhear.refinement_enabled());
        assert!(!overhear.refinement_ready());
        assert!(overhear.refinement_error().is_some());
    }
}

#[cfg(test)]
mod newest_first_tests {
    use super::*;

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

#[cfg(test)]
mod feed_tests {
    use super::*;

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
