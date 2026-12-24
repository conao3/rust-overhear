//! Second pass of two-pass ASR: replaces immediate `april-asr` output with
//! punctuated `whisper.cpp` transcription.
//!
//! Spawns `whisper-server` once as a child process and sends finalized segment
//! audio to `/inference`. Keeping the model resident avoids reloading weights on
//! every utterance while isolating native inference inside a subprocess.

use std::net::TcpListener;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;

use crate::child::die_with_parent;
use crate::ring::encode_wav;

/// Include a short lead-in before speech onset so initial consonants are not clipped.
const LEAD_IN_MS: u64 = 200;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
struct InferenceResponse {
    text: String,
}

pub struct WhisperRefiner {
    endpoint: String,
    client: reqwest::Client,
    /// Terminated and reaped when `WhisperRefiner` is dropped.
    child: Child,
}

impl Drop for WhisperRefiner {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Pick an ephemeral localhost port; `whisper-server` does not interpret `--port 0`.
fn pick_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").context("failed to reserve a free port")?;
    Ok(listener.local_addr()?.port())
}

impl WhisperRefiner {
    /// Spawn `whisper-server` with the model path from `WHISPER_MODEL_PATH`.
    pub fn spawn_from_env(threads: usize) -> Result<Self> {
        let model = std::env::var("WHISPER_MODEL_PATH")
            .context("WHISPER_MODEL_PATH is not set (run inside nix develop)")?;
        Self::spawn(&model, threads)
    }

    pub fn spawn(model_path: &str, threads: usize) -> Result<Self> {
        if !std::path::Path::new(model_path).exists() {
            return Err(anyhow!("whisper model not found: {model_path}"));
        }
        let port = pick_port()?;
        let mut command = Command::new("whisper-server");
        command
            .arg("-m")
            .arg(model_path)
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg(port.to_string())
            .arg("-t")
            .arg(threads.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unsafe {
            command.pre_exec(|| {
                // Best-effort nice adjustment; do not fail spawn if disallowed.
                let _ = libc::setpriority(libc::PRIO_PROCESS, 0, 10);
                Ok(())
            });
        }
        // Ensure `whisper-server` is killed if the parent exits abruptly.
        let child = die_with_parent(&mut command)
            .spawn()
            .context("failed to start whisper-server (is it on PATH?)")?;

        tracing::info!(port, model = %model_path, "started whisper-server");
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Ok(Self {
            endpoint: format!("http://127.0.0.1:{port}"),
            client,
            child,
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test(endpoint: String, child: Child) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(500))
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        Self {
            endpoint,
            client,
            child,
        }
    }

    /// Verify that the `whisper-server` child process is still running.
    pub fn check_alive(&mut self) -> Result<()> {
        if let Some(status) = self.child.try_wait()? {
            return Err(anyhow!(
                "whisper-server exited unexpectedly with status {status}"
            ));
        }
        Ok(())
    }

    /// Wait until the server responds or exit early if the child process dies.
    pub async fn wait_ready(&mut self, timeout: Duration) -> Result<()> {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if let Some(status) = self.child.try_wait()? {
                return Err(anyhow!("whisper-server exited early with status {status}"));
            }
            if self.client.get(&self.endpoint).send().await.is_ok() {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Err(anyhow!("whisper-server did not become ready in time"))
    }

    /// Send mono PCM16 audio to `/inference` and return normalized refined text.
    pub async fn refine(&self, pcm: &[i16], sample_rate: u32) -> Result<String> {
        if pcm.is_empty() {
            return Err(anyhow!("audio is empty"));
        }
        let wav = encode_wav(pcm, sample_rate);
        let part = reqwest::multipart::Part::bytes(wav)
            .file_name("segment.wav")
            .mime_str("audio/wav")?;
        let form = reqwest::multipart::Form::new()
            .part("file", part)
            .text("response_format", "json");

        let resp = self
            .client
            .post(format!("{}/inference", self.endpoint))
            .multipart(form)
            .send()
            .await
            .context("failed to send audio to whisper-server")?;
        if !resp.status().is_success() {
            return Err(anyhow!("whisper-server returned {}", resp.status()));
        }
        let parsed: InferenceResponse = resp
            .json()
            .await
            .context("failed to parse the whisper-server response")?;
        Ok(strip_non_speech(&normalize(&parsed.text)))
    }

    /// Start timestamp for slicing audio, including a short pre-speech lead-in.
    pub fn lead_in(start_ms: u64) -> u64 {
        start_ms.saturating_sub(LEAD_IN_MS)
    }
}

/// Collapse leading spaces and line breaks returned by whisper into a single line.
fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Strip non-speech markers (`[MUSIC PLAYING]`, `(upbeat music)`) when mixed with speech.
///
/// Marker-only segments are preserved verbatim so subtitles still indicate non-speech audio.
fn strip_non_speech(text: &str) -> String {
    let stripped = remove_markers(text);
    if stripped.is_empty() {
        text.to_string()
    } else {
        stripped
    }
}

/// Return true if the text consists solely of non-speech markers (such as `[BLANK_AUDIO]`).
pub fn is_non_speech(text: &str) -> bool {
    remove_markers(text).is_empty()
}

fn remove_markers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut depth_square = 0usize;
    let mut depth_paren = 0usize;
    for ch in text.chars() {
        match ch {
            '[' => depth_square += 1,
            ']' => depth_square = depth_square.saturating_sub(1),
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            _ if depth_square == 0 && depth_paren == 0 => out.push(ch),
            _ => {}
        }
    }
    normalize(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_multiline_output() {
        let raw = " If I have to spend another second waiting around doing\n nothing, I'm gonna lose my mind.\n";
        assert_eq!(
            normalize(raw),
            "If I have to spend another second waiting around doing nothing, I'm gonna lose my mind."
        );
    }

    #[test]
    fn detects_marker_only_text() {
        assert!(is_non_speech("[BLANK_AUDIO]"));
        assert!(is_non_speech(" (upbeat music) [MUSIC PLAYING] "));
        assert!(!is_non_speech("[MUSIC] Hello."));
    }

    #[test]
    fn strips_markers_only_when_speech_remains() {
        // Drop markers mixed with spoken dialogue.
        assert_eq!(
            strip_non_speech("[MUSIC PLAYING] I have to go now."),
            "I have to go now."
        );
        assert_eq!(
            strip_non_speech("Well (laughs) that is fine."),
            "Well that is fine."
        );
        // Preserve marker-only output so captions reflect non-dialogue audio.
        assert_eq!(strip_non_speech("(upbeat music)"), "(upbeat music)");
        assert_eq!(strip_non_speech("[MUSIC PLAYING]"), "[MUSIC PLAYING]");
    }

    #[test]
    fn lead_in_does_not_underflow() {
        assert_eq!(WhisperRefiner::lead_in(50), 0);
        assert_eq!(WhisperRefiner::lead_in(1000), 800);
    }

    #[tokio::test]
    async fn wait_ready_fails_fast_when_child_exits() {
        let child = Command::new("sh")
            .args(["-c", "exit 1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut refiner = WhisperRefiner {
            endpoint: "http://127.0.0.1:1".into(),
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_millis(200))
                .timeout(Duration::from_millis(200))
                .build()
                .unwrap(),
            child,
        };
        let started = std::time::Instant::now();
        let err = refiner
            .wait_ready(Duration::from_secs(10))
            .await
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(err.to_string().contains("exited early"));
    }

    #[tokio::test]
    async fn check_alive_detects_runtime_exit() {
        let child = Command::new("sh")
            .args(["-c", "sleep 0.05; exit 2"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut refiner = WhisperRefiner::for_test("http://127.0.0.1:1".into(), child);
        tokio::time::sleep(Duration::from_millis(120)).await;
        let err = refiner.check_alive().unwrap_err();
        assert!(err.to_string().contains("exited unexpectedly"));
    }
}
