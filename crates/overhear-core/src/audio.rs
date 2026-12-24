//! System audio capture from PipeWire.
//!
//! Spawns `pw-record` as a child process and reads raw PCM16 samples from stdout.
//! Passing `stream.capture.sink=true` attaches to the sink monitor so audio from
//! browsers, media players, and meeting apps is captured uniformly.

use std::io::{ErrorKind, Read};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};

use crate::child::die_with_parent;
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct CaptureConfig {
    pub sample_rate: u32,
    /// Optional `pw-record --target` node name (`None` uses the default sink or source).
    pub target: Option<String>,
    /// When `true`, capture from a sink monitor (system audio); when `false`, capture from an input source.
    pub capture_sink: bool,
    pub latency: String,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            sample_rate: 16_000,
            target: None,
            capture_sink: true,
            latency: "10ms".to_string(),
        }
    }
}

pub struct CaptureHandle {
    child: Child,
    /// Tracks whether the reader thread is still active (`false` once `pw-record` exits).
    alive: Arc<AtomicBool>,
}

impl CaptureHandle {
    /// Report whether PCM capture is still active (`pw-record` exits if the device disconnects
    /// or PipeWire restarts).
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for CaptureHandle {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Spawn `pw-record` and stream mono PCM16 chunks into `tx`.
pub fn spawn(cfg: &CaptureConfig, tx: mpsc::UnboundedSender<Vec<i16>>) -> Result<CaptureHandle> {
    let mut cmd = Command::new("pw-record");
    cmd.arg("--rate")
        .arg(cfg.sample_rate.to_string())
        .arg("--channels")
        .arg("1")
        .arg("--format")
        .arg("s16")
        .arg("--container")
        .arg("raw")
        .arg("--latency")
        .arg(&cfg.latency);

    if cfg.capture_sink {
        cmd.arg("-P").arg("stream.capture.sink=true");
    }
    if let Some(target) = &cfg.target {
        cmd.arg("--target").arg(target);
    }
    cmd.arg("-");

    cmd.stdout(Stdio::piped()).stderr(Stdio::null());
    // Ensure pw-record never outlives the parent process.
    let mut child = die_with_parent(&mut cmd)
        .spawn()
        .context("failed to start pw-record (is PipeWire running?)")?;

    let mut stdout = child
        .stdout
        .take()
        .context("failed to capture pw-record stdout")?;

    // Read up to ~128ms per call; `read` returns as soon as buffered samples arrive.
    let chunk_samples = (cfg.sample_rate as usize / 1000) * 128;
    let alive = Arc::new(AtomicBool::new(true));
    let reader_alive = Arc::clone(&alive);
    std::thread::spawn(move || {
        let mut raw = vec![0u8; chunk_samples * 2];
        let mut pending = None;
        loop {
            match stdout.read(&mut raw) {
                Ok(0) => break,
                Ok(n) => {
                    let samples = decode_pcm(&raw[..n], &mut pending);
                    if !samples.is_empty() && tx.send(samples).is_err() {
                        break; // Receiver dropped.
                    }
                }
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => {
                    tracing::warn!(?err, "failed to read from pw-record");
                    break;
                }
            }
        }
        reader_alive.store(false, Ordering::Relaxed);
        tracing::info!("audio capture stream ended");
    });

    Ok(CaptureHandle { child, alive })
}

fn decode_pcm(bytes: &[u8], pending: &mut Option<u8>) -> Vec<i16> {
    let mut samples = Vec::with_capacity((bytes.len() + usize::from(pending.is_some())) / 2);
    let mut bytes = bytes.iter().copied();
    while let Some(byte) = bytes.next() {
        if let Some(first) = pending.take() {
            samples.push(i16::from_le_bytes([first, byte]));
        } else if let Some(second) = bytes.next() {
            samples.push(i16::from_le_bytes([byte, second]));
        } else {
            *pending = Some(byte);
        }
    }
    samples
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_survives_reads_split_inside_a_sample() {
        let expected = [-32768i16, -1, 0, 1, 32767];
        let bytes: Vec<_> = expected.iter().flat_map(|s| s.to_le_bytes()).collect();
        for size in 1..=bytes.len() {
            let mut pending = None;
            let actual: Vec<_> = bytes
                .chunks(size)
                .flat_map(|part| decode_pcm(part, &mut pending))
                .collect();
            assert_eq!(actual, expected);
            assert_eq!(pending, None);
        }
    }
}
