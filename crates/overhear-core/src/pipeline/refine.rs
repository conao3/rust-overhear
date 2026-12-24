//! Second-pass Whisper refinement of finalized segments.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;

use super::{Overhear, TAIL_MARGIN_MS};
use crate::asr::whisper::WhisperRefiner;
use crate::model::{Segment, SegmentId, Token};
use crate::sync::{MutexExt, RwLockExt};

/// Minimum segment duration eligible for Whisper refinement; shorter clips are mostly noise or backchannels.
const MIN_REFINE_MS: u64 = 600;

/// Skip Whisper refinement for segments older than this age so CPU load does not lag behind live captions.
const REFINE_MAX_AGE_MS: u64 = 30_000;

/// Interval for polling `whisper-server` child health while the refinement queue is idle.
const REFINE_HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(250);

impl Overhear {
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
                *this.refinement_error.write_recover() = Some(err.to_string());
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
        self.refinement_error.read_recover().clone()
    }

    pub async fn set_refinement_enabled(self: &Arc<Self>, enabled: bool) -> Result<()> {
        let mut task = self.refine_task.lock().await;
        if enabled && !self.refinement_available() {
            anyhow::bail!("subtitle refinement is unavailable with the current launch options");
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
        *self.refinement_error.write_recover() = None;
        if let Some(threads) = self.whisper_threads.filter(|_| enabled) {
            self.refinement_enabled.store(true, Ordering::Relaxed);
            *task =
                Some(self.spawn_managed_refine_worker(move |this| this.run_refine_worker(threads)));
        }
        Ok(())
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
        let now_ms = self.ring.lock_recover().total_ms();
        if segment.end_ms + REFINE_MAX_AGE_MS < now_ms {
            return Ok(None); // Segment has already scrolled past the active window.
        }

        let (start_ms, end_ms) = self.refine_span(&segment);
        let Some(audio) = self.ring.lock_recover().slice_ms(start_ms, end_ms) else {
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
                tracing::warn!(%err, "failed to refine a segment with whisper");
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
        let segments = self.segments.read_recover();
        if let Some(prev) = segments.iter().rev().find(|s| s.id < segment.id) {
            start = start.max(prev.end_ms.saturating_sub(TAIL_MARGIN_MS));
        }
        if let Some(next) = segments.iter().find(|s| s.id > segment.id) {
            end = end.min(next.start_ms);
        }
        (start.min(segment.start_ms), end.max(segment.start_ms + 1))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anki::AnkiConnect;
    use crate::dict::DictionaryRegistry;
    use crate::model::SegmentStatus;
    use crate::pipeline::{EngineChoice, RuntimeConfig, Services};
    use crate::settings::SettingsStore;
    use crate::translate::TranslatorRegistry;
    use crate::vocab::VocabStore;
    use std::process::{Command, Stdio};
    use std::time::Instant;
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
                    if header_end.is_none()
                        && let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n")
                    {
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
                    if let Some(end) = header_end
                        && req.len() >= end + content_len
                    {
                        break;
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
