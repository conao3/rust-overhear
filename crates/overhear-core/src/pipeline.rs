//! キャプチャ → ASR → segment 化 → 翻訳 の配線。
//!
//! ASR の Partial / Final を「同じ id の segment の更新」として表現するのが
//! 肝で、two-pass ASR の差し替えもフロント側では通常の更新として扱える。

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::sync::{broadcast, mpsc, watch};

use crate::anki::{AnkiConnect, AnkiNote, DEFAULT_DECK, DEFAULT_MODEL, escape_field};
use crate::asr::whisper::WhisperRefiner;
use crate::asr::{AsrEvent, AsrToken, Fed, Recognizer};
use crate::audio::{self, CaptureConfig, CaptureHandle};
use crate::devices::{self, AudioDevice, DeviceKind};
use crate::dict::{DictEntry, DictionaryRegistry, normalize_surface};
use crate::gate::{ClockMap, SilenceGate};
use crate::model::{Segment, SegmentId, SegmentStatus, Token};
use crate::ring::RingBuffer;
use crate::settings::{RubySettings, SettingsStore};
use crate::translate::{TranslateRequest, TranslatorRegistry};
use crate::vocab::{NewVocab, VocabItem, VocabStore};

/// Final の末尾に足す余白。発話末が切れた音声を書き出さないため。
const TAIL_MARGIN_MS: u64 = 500;

/// これより短い区間は whisper に掛けない。
/// 相槌や物音の誤検出が大半で、CPU を使うわりに得るものが無い。
const MIN_REFINE_MS: u64 = 600;

/// キャプチャが止まってから起動し直すまでの待ち。失敗が続くと倍々に延ばす。
const CAPTURE_RETRY_MIN: Duration = Duration::from_secs(1);
const CAPTURE_RETRY_MAX: Duration = Duration::from_secs(30);

/// これより古い台詞は whisper に掛けない。CPU が詰まって差し替えが遅れても、
/// 画面から流れた台詞のために CPU を使い続けない。
const REFINE_MAX_AGE_MS: u64 = 30_000;

/// 台詞がこれだけ途切れたら、最新の台詞を訳す。
/// 動画を止めたときに、いま画面にある台詞の訳が出る。
const PAUSE_TRANSLATE_MS: u64 = 1500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineChoice {
    /// april-asr (既定)。低遅延/英語。
    April,
    /// モデル無しで動かす擬似エンジン。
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
    /// 無音とみなす振幅のしきい値。0 でゲートを無効にする。
    pub silence_threshold: u16,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            sample_rate: 16_000,
            ring_seconds: 600, // 10 分
            target_lang: "ja".to_string(),
            history_limit: 500,
            engine: EngineChoice::April,
            capture: CaptureConfig::default(),
            silence_threshold: crate::gate::DEFAULT_THRESHOLD,
        }
    }
}

/// パイプラインが使う外部サービス一式。
///
/// 翻訳/辞書/語彙ストア/Anki はいずれも差し替え可能な境界なので、
/// まとめて渡して `Overhear` 本体の引数が増えないようにしてある。
pub struct Services {
    pub translators: Arc<TranslatorRegistry>,
    /// two-pass ASR の後段。無ければ april の出力をそのまま確定とする。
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
    /// 訳す先の言語。設定から実行中に切り替えられる。
    target_lang: RwLock<String>,
    /// whisper での差し替え待ち。1 本の worker が新しいものから処理する。
    refine_queue: WorkQueue,
    /// 翻訳待ち。1 本の worker が新しいものから訳す。
    translate_queue: WorkQueue,
    /// whisper の worker が segment を処理している最中か。
    refining: AtomicBool,
    /// 最後に ASR が segment を出した時刻。台詞の途切れを測る。
    last_speech: Mutex<Instant>,
    /// 途切れで最後に訳へ回した segment。同じ台詞を二度積まない。
    last_pause_translated: AtomicU64,
    /// この時刻までは入力を無音として扱う。聞き直しの再生音を
    /// 自分の monitor から拾い直さないための窓。
    mute_until: Arc<Mutex<Option<Instant>>>,
    /// 差し替えられるよう、キャプチャの子プロセスと供給先を持っておく。
    capture: Mutex<Option<CaptureHandle>>,
    capture_config: Mutex<CaptureConfig>,
    audio_tx: mpsc::UnboundedSender<Vec<i16>>,
}

impl Overhear {
    /// キャプチャと ASR を起動する。tokio のランタイム上で呼ぶこと。
    pub fn start(mut config: RuntimeConfig, services: Services) -> Result<Arc<Self>> {
        // 前回選んだ音源に戻す。抜かれた USB 機器のように見つからなければ
        // 既定シンクで起動する (起動できないよりよい)。
        if let Some(saved) = services.settings.get().capture_target {
            match resolve_capture(&config.capture, Some(&saved)) {
                Ok(capture) => config.capture = capture,
                Err(err) => tracing::warn!(%err, "保存した音源が無いので既定シンクで起動する"),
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
        let capture =
            audio::spawn(&config.capture, audio_tx.clone()).context("音声キャプチャの起動")?;

        let ring = Arc::new(Mutex::new(RingBuffer::new(
            config.sample_rate,
            config.ring_seconds,
        )));
        let segments = Arc::new(RwLock::new(VecDeque::<Segment>::new()));
        let (updates, _) = broadcast::channel::<Segment>(256);

        let mute_until: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        // ASR へ供給しなかったぶん ASR の内部時計は遅れる。どこでどれだけ
        // 飛ばしたかを残し、segment を組むときにトークンごとに足し戻す。
        let clock = Arc::new(Mutex::new(ClockMap::default()));

        // 音声を ring に溜めつつ ASR へ供給する。ASR 側はブロッキング API
        // なので専用スレッドに置く。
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

                    // 静かな区間とミュート中は ASR を動かさない。ここが
                    // 待機時の CPU をほぼゼロにする。ゲート無効時も、ミュート中は
                    // 無音を送って時計を進める。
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
            capture: Mutex::new(Some(capture)),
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
        {
            let this = Arc::clone(&this);
            tokio::spawn(async move { this.run_capture_supervisor().await });
        }

        // ASR イベントを segment に畳む。
        {
            let this = Arc::clone(&this);
            let sample_rate = config.sample_rate;
            tokio::spawn(async move {
                let mut builder = SegmentBuilder::new(asr_engine);
                while let Some(event) = asr_rx.recv().await {
                    // ASR の時計は供給を止めたぶん遅れている。リングバッファと
                    // 同じ絶対時間に戻してから segment にする。
                    let segment = {
                        let Ok(clock) = clock.lock() else { break };
                        let latency_ms = if asr_engine == "april" { 400 } else { 0 };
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

    /// segment を履歴へ反映し、購読者へ流す。Final なら whisper の差し替えに積む。
    ///
    /// 翻訳は自動では掛けない。台詞が続く動画では CPU 推論の翻訳が追いつかず、
    /// 訳が出る前に次の台詞へ進んでしまう。訳すのは求められたとき
    /// ([`Self::request_translation`]) と、台詞が途切れたとき (最新の 1 行) だけ。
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

    /// segment の翻訳を待ち行列に積む。結果は subscription で届く。
    ///
    /// 前回の失敗の理由は消して配信する。画面はそれを見て「翻訳中」に戻る。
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

    /// 翻訳待ちの件数。
    pub fn translation_backlog(&self) -> usize {
        self.translate_queue.len()
    }

    /// whisper の差し替えを 1 本ずつ、新しい segment から順に流す。
    ///
    /// 古い順に処理すると、溜まった分を捌き終えるまで新しい文が差し替えも
    /// 翻訳もされない。翻訳と同じく、いま表示している文を先に処理する。
    async fn run_refine_worker(self: Arc<Self>, threads: usize) -> Result<()> {
        let mut whisper = WhisperRefiner::spawn_from_env(threads)?;
        whisper.wait_ready(Duration::from_secs(60)).await?;
        self.refinement_ready.store(true, Ordering::Relaxed);
        loop {
            let id = self.refine_queue.pop().await;
            self.refining.store(true, Ordering::Relaxed);
            self.refine_segment(id, &whisper).await;
            self.refining.store(false, Ordering::Relaxed);
        }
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
            let this = Arc::clone(self);
            *task = Some(tokio::spawn(async move {
                if let Err(err) = Arc::clone(&this).run_refine_worker(threads).await {
                    tracing::warn!(%err, "failed to run whisper refinement worker");
                    this.refinement_enabled.store(false, Ordering::Relaxed);
                    this.refinement_ready.store(false, Ordering::Relaxed);
                    this.refining.store(false, Ordering::Relaxed);
                    this.refine_queue.clear();
                    if let Ok(mut error) = this.refinement_error.write() {
                        *error = Some(err.to_string());
                    }
                }
            }));
        }
        Ok(())
    }

    /// キャプチャが動いているか。
    pub fn is_capturing(&self) -> bool {
        self.capture
            .lock()
            .ok()
            .is_some_and(|slot| slot.as_ref().is_some_and(|c| c.is_alive()))
    }

    /// pw-record が終了したら起動し直す。
    ///
    /// 既定のデバイスを抜く、PipeWire が再起動する、といったことで pw-record は
    /// 終了する。放っておくと字幕が黙って止まる。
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
            // 起動直後に落ちる (デバイスが無い等) ときに詰めて再試行しない。
            next_attempt = Instant::now() + wait;
            wait = (wait * 2).min(CAPTURE_RETRY_MAX);
        }
    }

    /// 台詞が途切れたら、最新の台詞を 1 行だけ訳へ回す。
    ///
    /// whisper の差し替えが済むのを待ってから積む。翻訳の入力を句読点つきの
    /// 読める文にするため。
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
            // 「翻訳しない」を選んでいるときは積まない。
            if self.translators.default_id() == "none" {
                continue;
            }
            self.translate_queue.push(latest.id);
        }
    }

    /// 翻訳を 1 本ずつ、新しい segment から順に流す。
    ///
    /// ローカル LLM の翻訳は 1 行に数秒かかる。続けて何行も求められたときは、
    /// いま表示している文を先に訳す。
    async fn run_translation_worker(self: Arc<Self>) {
        loop {
            let id = self.translate_queue.pop().await;
            // 履歴から溢れたもの、引き直しで既に訳があるもの、
            // `[BLANK_AUDIO]` のような台詞の無い区間は飛ばす。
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

    /// 音声の入出力ノードを列挙する。
    pub fn audio_devices(&self) -> Vec<AudioDevice> {
        devices::list().unwrap_or_else(|err| {
            tracing::warn!(%err, "音声デバイスを列挙できなかった");
            Vec::new()
        })
    }

    /// 現在キャプチャしているノード。None なら既定シンク。
    pub fn capture_target(&self) -> Option<String> {
        self.capture_config
            .lock()
            .ok()
            .and_then(|c| c.target.clone())
    }

    /// 拾う先を切り替える。`None` で既定シンクに戻す。
    ///
    /// pw-record の子プロセスだけを差し替え、ASR とリングバッファは
    /// そのまま使い続ける。時間軸は受け取ったサンプル数で進むので、
    /// 切り替えで生じる空白のぶん進まないだけで整合は崩れない。
    pub fn set_capture_device(&self, device_id: Option<&str>) -> Result<()> {
        let mut config = self
            .capture_config
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?;
        *config = resolve_capture(&config, device_id)?;

        let new_capture =
            audio::spawn(&config, self.audio_tx.clone()).context("音声キャプチャの切り替え")?;
        if let Ok(mut slot) = self.capture.lock() {
            // 先に新しいものを立ててから古いものを止める。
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

    /// 訳す先の言語を切り替え、次の起動にも持ち越す。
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

    /// Ollama のモデルを切り替え、次の起動にも持ち越す。
    pub fn set_ollama_model(&self, model: &str) -> Result<()> {
        self.translators.ollama().set_model(model)?;
        self.settings
            .update(|s| s.ollama_model = Some(model.to_string()))
    }

    /// API キーを Secret Service に保存する。`None` で消す。
    pub fn set_api_key(&self, engine_id: &str, key: Option<&str>) -> Result<()> {
        self.api_keys.set(engine_id, key)
    }

    pub fn has_api_key(&self, engine_id: &str) -> bool {
        self.api_keys.get(engine_id).is_some()
    }

    /// 自動翻訳に使うエンジンを切り替え、次の起動にも持ち越す。
    pub fn set_default_translator(&self, id: &str) -> Result<()> {
        self.translators.set_default(id)?;
        self.settings
            .update(|s| s.translator = Some(id.to_string()))
    }

    /// 指定時間だけ入力を無音として扱う。
    ///
    /// 既定シンクへ鳴らした音は自分の monitor に戻ってくるので、聞き直しの
    /// 間これを閉じておかないと、再生した音声がもう一度書き起こされて
    /// 履歴が汚れる。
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

    /// segment の音声をリングバッファから切り出す。溢れていれば None。
    pub fn segment_audio(&self, id: SegmentId) -> Option<Vec<i16>> {
        let segment = self.segment(id)?;
        let ring = self.ring.lock().ok()?;
        ring.slice_ms(segment.start_ms, segment.end_ms)
    }

    /// 確定した segment を whisper.cpp の出力で差し替える (two-pass の後段)。
    ///
    /// april は低遅延だが全部大文字で句読点が無い。文が閉じた後に
    /// リングバッファの該当区間を whisper へ投げ、同じ id の更新として
    /// 配信し直す。
    async fn refine_segment(
        self: &Arc<Self>,
        id: SegmentId,
        whisper: &WhisperRefiner,
    ) -> Option<Segment> {
        let segment = self.segment(id)?;
        if segment.asr_engine.contains("whisper") {
            return None; // 二重に掛けない
        }
        if segment.duration_ms() < MIN_REFINE_MS {
            return None; // 短すぎる区間は掛けるだけ無駄
        }
        let now_ms = self.ring.lock().ok()?.total_ms();
        if segment.end_ms + REFINE_MAX_AGE_MS < now_ms {
            return None; // 画面から流れた台詞
        }

        let (start_ms, end_ms) = self.refine_span(&segment);
        let audio = {
            let ring = self.ring.lock().ok()?;
            ring.slice_ms(start_ms, end_ms)?
        };
        let text = match whisper.refine(&audio, self.config.sample_rate).await {
            Ok(text) if !text.is_empty() => text,
            Ok(_) => return None,
            Err(err) => {
                // 後段が落ちても april の出力は残る。
                tracing::warn!(%err, "whisper での差し替えに失敗した");
                return None;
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
        updated
    }

    /// whisper に渡す区間。前後に余白を取り、隣の segment に食い込む分は削る。
    ///
    /// 台詞が詰まっていると、末尾の余白が次の台詞の頭を拾って whisper の文に
    /// 混ざる (`... the magic. See you!`)。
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

    /// 単語を辞書で引く。
    pub fn lookup(&self, word: &str) -> Vec<DictEntry> {
        self.dictionaries.lookup(word)
    }

    /// segment の 1 語を語彙ストアへ保存する。
    ///
    /// 保存時点の文/訳/語義/音声を焼き付けるので、後から segment が
    /// 履歴から溢れても、リングバッファから音声が消えても残る。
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

    /// 語彙を Anki へ送る。1 件ずつ失敗理由を返す。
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

    /// 指定エンジンで翻訳し、結果を segment に追加して再配信する。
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

        // 失敗も行の更新として配信する。画面は「翻訳中」のまま待たない。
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

/// ASR に供給した量と、ASR が捨てた量。
#[derive(Debug, Default)]
struct FeedCounters {
    /// ASR が受け取ったサンプル数。ASR の時計はこれで進む。
    fed: u64,
    /// ASR が処理に追いつけず捨てたサンプル数。
    dropped: u64,
}

/// ゲートを通った音声を ASR へ流し、時計の対応を記録する。
///
/// `skipped` はゲートが飛ばした累積量。ASR が捨てた音声も ASR の時計を
/// 進めないので、飛ばしたのと同じに数えて以降のトークンを後ろへ戻す。
fn feed_pieces(
    recognizer: &mut dyn Recognizer,
    pieces: Vec<Vec<i16>>,
    skipped: u64,
    counters: &mut FeedCounters,
    clock: &mut ClockMap,
) -> Result<()> {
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

/// 拾う先を決める。`None` で既定シンク。
///
/// 再生側 (シンク) なら monitor を、録音側 (ソース) ならそのまま掴む。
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

/// 新しい segment から取り出す待ち行列。worker は空のあいだ待つ。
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

/// segment id の集合。同じ id は 1 度だけ積み、大きい (新しい) 順に出す。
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

/// whisper の確定文を語トークンに割り付ける。
///
/// whisper-server は語ごとの時刻を返さないため、segment の区間に均等割りする。
/// 表示と辞書引きにはこれで足り、正確な語頭時刻が要るのは将来の機能。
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

/// Anki の裏面。語義/原文/訳をこの順で並べる。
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

/// ASR イベントを segment に畳む状態機械。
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

    /// `to_abs` は ASR の時刻をリングバッファの絶対時間へ直す。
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
                // 次の Partial は新しい id で始まる。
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

/// ASR のトークンを語にまとめる。
///
/// april-asr はサブワード単位で返す (`T` `RA` `N` `S` …) ため、そのままでは
/// 単語クリックの辞書引きに使えない。語境界フラグ (または先頭の空白) で
/// 区切り直して 1 語 1 トークンにする。
fn merge_words(tokens: &[AsrToken], to_abs: &impl Fn(u64) -> u64) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::new();
    for t in tokens {
        let starts_word = t.word_boundary || t.raw.starts_with(' ');
        if starts_word || out.is_empty() {
            out.push(Token {
                index: 0, // 後で振り直す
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
    // 空白だけのトークンが語頭として来るため、中身の無い語を落としてから採番する。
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
        // april-asr は " T" "RA" "N" "S" のようにサブワードで返す。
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

    #[test]
    fn distributes_word_timings_over_the_segment() {
        let tokens = words_from_text("I have to go now.", 1000, 3000);
        assert_eq!(tokens.len(), 5);
        assert_eq!(tokens[0].surface, "I");
        assert_eq!(tokens[0].start_ms, 1000);
        // 5 語を 2000ms に均等割り → 400ms 刻み
        assert_eq!(tokens[1].start_ms, 1400);
        assert_eq!(tokens[4].start_ms, 2600);
        // 文末の語だけ sentence_end が立つ
        assert!(tokens[4].sentence_end);
        assert!(!tokens[0].sentence_end);
        // 採番は 0 から連番
        assert_eq!(tokens[4].index, 4);
    }

    #[test]
    fn empty_text_yields_no_tokens() {
        assert!(words_from_text("   ", 0, 1000).is_empty());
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

    /// 3 回に 1 回、音声を捨てる ASR。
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
        // 100ms (1600 サンプル) ずつ 6 回。3 回目と 6 回目が捨てられる。
        for _ in 0..6 {
            feed_pieces(&mut asr, vec![vec![0; 1600]], 0, &mut counters, &mut clock).unwrap();
        }
        assert_eq!(counters.fed, 1600 * 4);
        assert_eq!(counters.dropped, 1600 * 2);
        // ASR の時計で 150ms は、捨てる前なので絶対時間でも 150ms。
        assert_eq!(clock.to_absolute_ms(150, 16_000), 150);
        // ASR の時計で 250ms は 4 回目の音声 (絶対 300〜400ms) の中にある。
        assert_eq!(clock.to_absolute_ms(250, 16_000), 350);
    }
}
