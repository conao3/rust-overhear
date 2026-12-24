//! Single-instance lock and wakeup socket.
//!
//! Whichever process acquires `flock` on `$XDG_RUNTIME_DIR/overhear.lock` becomes the
//! primary instance and listens on `overhear.sock`. Subsequent launches connect to the
//! socket to ask the primary instance to focus the studio window, then exit.

use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use anyhow::{Context, Result};

pub enum Instance {
    /// Primary instance holding the file lock and listening for wakeup connections.
    Primary { lock: File, listener: UnixListener },
    /// Another primary instance is already running.
    Secondary,
}

fn runtime_dir() -> Result<PathBuf> {
    std::env::var("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .context("XDG_RUNTIME_DIR is not set")
}

pub fn acquire() -> Result<Instance> {
    let dir = runtime_dir()?;
    let lock_path = dir.join("overhear.lock");
    let socket_path = dir.join("overhear.sock");
    let lock = File::create(&lock_path)
        .with_context(|| format!("failed to create {}", lock_path.display()))?;
    let locked = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    if !locked {
        // Ignore connection failure if the primary has not bound the socket yet.
        if let Ok(mut stream) = UnixStream::connect(&socket_path) {
            let _ = stream.write_all(b"show\n");
        }
        return Ok(Instance::Secondary);
    }
    // Holding the lock guarantees any leftover socket file belongs to a dead instance.
    let _ = std::fs::remove_file(&socket_path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&lock_path, std::fs::Permissions::from_mode(0o600));
    }
    let listener = UnixListener::bind(&socket_path)
        .with_context(|| format!("failed to bind {}", socket_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(Instance::Primary { lock, listener })
}

/// Invoke `on_show` each time a secondary launch pings the wakeup socket.
pub fn serve(listener: UnixListener, on_show: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if stream.is_ok() {
                on_show();
            }
        }
    });
}
