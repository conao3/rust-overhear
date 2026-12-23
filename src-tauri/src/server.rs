//! Spawning and supervising `overhear-server`.
//!
//! When the server exits unexpectedly, the supervisor restarts it with
//! exponential backoff and reloads open webviews with the new endpoint.

use std::collections::VecDeque;
use std::io;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use overhear_core::child::die_with_parent;
use serde::Deserialize;

/// Stop restarting after this many crashes inside `RESTART_WINDOW`.
const RESTART_WINDOW: Duration = Duration::from_secs(60);
const MAX_RESTARTS_IN_WINDOW: usize = 5;
const ANNOUNCE_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// `sessionStorage` key so the endpoint survives reloads.
const ENDPOINT_KEY: &str = "overhear-endpoint";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Announce {
    pub graphql_url: String,
    pub websocket_url: String,
    pub token: Option<String>,
}

impl Announce {
    fn payload(&self) -> serde_json::Value {
        serde_json::json!({
            "graphql": self.graphql_url,
            "websocket": self.websocket_url,
            "token": self.token,
        })
    }

    /// The frontend reads its initial endpoint and token from `window.__OVERHEAR__`.
    /// After a restart, `sessionStorage` holds the newer endpoint.
    pub fn init_script(&self) -> String {
        format!(
            "window.__OVERHEAR__ = JSON.parse(sessionStorage.getItem({key}) ?? 'null') ?? {payload};",
            key = serde_json::Value::from(ENDPOINT_KEY),
            payload = self.payload()
        )
    }

    /// JavaScript executed in webviews to reconnect to a restarted server.
    pub fn reconnect_script(&self) -> String {
        format!(
            "sessionStorage.setItem({key}, {value}); location.reload();",
            key = serde_json::Value::from(ENDPOINT_KEY),
            value = serde_json::Value::from(self.payload().to_string())
        )
    }
}

fn kill_and_wait(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn restart_backoff(attempt: usize) -> Duration {
    let secs = 1u64.checked_shl(attempt.min(5) as u32).unwrap_or(30);
    Duration::from_secs(secs).min(MAX_BACKOFF)
}

/// Locate the sibling `overhear-server` binary next to the current executable.
fn server_binary() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("current_exe")?;
    let sibling = exe
        .parent()
        .map(|dir| dir.join("overhear-server"))
        .filter(|p| p.exists());
    sibling.ok_or_else(|| anyhow!("overhear-server not found (run cargo build first)"))
}

fn spawn_command(mut command: Command, timeout: Duration) -> Result<(Announce, Child)> {
    command.stdout(Stdio::piped()).stderr(Stdio::inherit());
    let mut child = die_with_parent(&mut command)
        .spawn()
        .context("failed to spawn child process")?;

    let mut stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            kill_and_wait(&mut child);
            return Err(anyhow!("failed to capture server stdout"));
        }
    };

    // Read the announce JSON on a separate thread and then drain stdout to sink
    // so the server never hits SIGPIPE if anything writes to stdout later.
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut de = serde_json::Deserializer::from_reader(&mut stdout);
        let result = Announce::deserialize(&mut de);
        let _ = tx.send(result);
        let _ = io::copy(&mut stdout, &mut io::sink());
    });

    match rx.recv_timeout(timeout) {
        Ok(Ok(announce)) => Ok((announce, child)),
        Ok(Err(err)) => {
            kill_and_wait(&mut child);
            Err(anyhow!("failed to parse server announce JSON: {err}"))
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            kill_and_wait(&mut child);
            Err(anyhow!(
                "timed out waiting for server announce JSON after {timeout:?}"
            ))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            kill_and_wait(&mut child);
            Err(anyhow!("server closed stdout before announcing endpoint"))
        }
    }
}

/// Spawn `overhear-server` and read its leading announce JSON from stdout.
fn spawn() -> Result<(Announce, Child)> {
    let bin = server_binary()?;
    let mut command = Command::new(&bin);
    command.args(["server", "start-server", "--output", "json"]);
    spawn_command(command, ANNOUNCE_TIMEOUT)
        .with_context(|| format!("failed to start {}", bin.display()))
}

/// Owns the `overhear-server` child process and restarts it on unexpected exit.
pub struct Supervisor {
    child: Mutex<Option<Child>>,
    stopping: AtomicBool,
}

impl Supervisor {
    pub fn start() -> Result<(Arc<Self>, Announce)> {
        let (announce, child) = spawn()?;
        let supervisor = Arc::new(Self {
            child: Mutex::new(Some(child)),
            stopping: AtomicBool::new(false),
        });
        Ok((supervisor, announce))
    }

    /// Watch the server child process and invoke `on_restart` on each restart
    /// or `on_give_up` when the restart limit is exceeded.
    pub fn watch(
        self: &Arc<Self>,
        on_restart: impl Fn(&Announce) + Send + 'static,
        on_give_up: impl Fn(&str) + Send + 'static,
    ) {
        self.watch_with(
            Duration::from_secs(1),
            restart_backoff,
            spawn,
            on_restart,
            on_give_up,
        );
    }

    fn watch_with(
        self: &Arc<Self>,
        poll_interval: Duration,
        backoff_fn: impl Fn(usize) -> Duration + Send + 'static,
        spawner: impl Fn() -> Result<(Announce, Child)> + Send + 'static,
        on_restart: impl Fn(&Announce) + Send + 'static,
        on_give_up: impl Fn(&str) + Send + 'static,
    ) -> std::thread::JoinHandle<()> {
        let this = Arc::clone(self);
        std::thread::spawn(move || {
            let mut restarts: VecDeque<Instant> = VecDeque::new();
            loop {
                std::thread::sleep(poll_interval);
                if this.stopping.load(Ordering::Relaxed) {
                    return;
                }
                let exited = {
                    let Ok(mut slot) = this.child.lock() else {
                        return;
                    };
                    match slot.as_mut() {
                        Some(child) => match child.try_wait() {
                            Ok(Some(status)) => {
                                slot.take();
                                Some(Some(status))
                            }
                            _ => None,
                        },
                        None => Some(None),
                    }
                };
                let Some(maybe_status) = exited else {
                    continue;
                };
                if let Some(status) = maybe_status {
                    tracing::warn!(%status, "overhear-server exited");
                }

                let now = Instant::now();
                restarts.retain(|t| now.duration_since(*t) < RESTART_WINDOW);
                if restarts.len() >= MAX_RESTARTS_IN_WINDOW {
                    let msg = "overhear-server crashed repeatedly; giving up restarts";
                    tracing::error!("{msg}");
                    on_give_up(msg);
                    return;
                }
                let backoff = backoff_fn(restarts.len());
                restarts.push_back(now);
                std::thread::sleep(backoff);
                if this.stopping.load(Ordering::Relaxed) {
                    return;
                }

                match spawner() {
                    Ok((announce, mut child)) => {
                        if this.stopping.load(Ordering::Relaxed) {
                            kill_and_wait(&mut child);
                            return;
                        }
                        if let Ok(mut slot) = this.child.lock() {
                            if this.stopping.load(Ordering::Relaxed) {
                                kill_and_wait(&mut child);
                                return;
                            }
                            *slot = Some(child);
                        }
                        tracing::info!(endpoint = %announce.graphql_url, "restarted overhear-server");
                        on_restart(&announce);
                    }
                    Err(err) => tracing::warn!(%err, "failed to restart overhear-server"),
                }
            }
        })
    }

    /// Stop the server and prevent further restarts.
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Relaxed);
        if let Ok(mut slot) = self.child.lock() {
            if let Some(mut child) = slot.take() {
                kill_and_wait(&mut child);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_carry_the_endpoint() {
        let announce = Announce {
            graphql_url: "http://127.0.0.1:1/graphql".into(),
            websocket_url: "ws://127.0.0.1:1/graphql".into(),
            token: Some("t".into()),
        };
        let init = announce.init_script();
        assert!(init.starts_with(
            "window.__OVERHEAR__ = JSON.parse(sessionStorage.getItem(\"overhear-endpoint\")"
        ));
        assert!(init.contains("\"token\":\"t\""));
        let reconnect = announce.reconnect_script();
        assert!(reconnect.contains(r#"sessionStorage.setItem("overhear-endpoint", "{\"graphql\""#));
        assert!(reconnect.ends_with("location.reload();"));
    }

    #[test]
    fn spawn_command_times_out_and_reaps_child() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 10"]);
        let started = Instant::now();
        let err = spawn_command(cmd, Duration::from_millis(200)).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(err.to_string().contains("timed out"));
    }

    #[test]
    fn spawn_command_rejects_invalid_json() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo not-json"]);
        let err = spawn_command(cmd, Duration::from_secs(2)).unwrap_err();
        assert!(err.to_string().contains("parse"));
    }

    #[test]
    fn spawn_command_handles_immediate_exit() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "exit 1"]);
        let err = spawn_command(cmd, Duration::from_secs(2)).unwrap_err();
        assert!(err.to_string().contains("parse") || err.to_string().contains("closed"));
    }

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(restart_backoff(0), Duration::from_secs(1));
        assert_eq!(restart_backoff(1), Duration::from_secs(2));
        assert_eq!(restart_backoff(2), Duration::from_secs(4));
        assert_eq!(restart_backoff(5), Duration::from_secs(30));
        assert_eq!(restart_backoff(10), Duration::from_secs(30));
    }

    #[test]
    fn watch_clears_exited_slot_and_invokes_on_give_up() {
        let child = Command::new("sh").args(["-c", "exit 1"]).spawn().unwrap();
        let supervisor = Arc::new(Supervisor {
            child: Mutex::new(Some(child)),
            stopping: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::channel();
        let handle = supervisor.watch_with(
            Duration::from_millis(5),
            |_| Duration::from_millis(1),
            || Err(anyhow!("simulated spawn failure")),
            |_| {},
            move |msg| {
                let _ = tx.send(msg.to_string());
            },
        );
        let msg = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(msg.contains("giving up"));
        handle.join().unwrap();
        assert!(supervisor.child.lock().unwrap().is_none());
    }
}
