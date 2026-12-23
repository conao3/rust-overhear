//! Shared child-process lifecycle guard preventing orphaned subprocesses.
//!
//! Rust `Drop` handlers do not run when the parent receives `SIGKILL`, which would
//! otherwise leave orphaned `pw-record`, `whisper-server`, or `overhear-server`
//! processes burning CPU in the background. On Linux, `PR_SET_PDEATHSIG` asks the
//! kernel to deliver `SIGKILL` automatically whenever the parent exits.

use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;

/// Configure `cmd` so the child receives `SIGKILL` if its parent process dies.
///
/// `pre_exec` runs between `fork` and `exec`, so only async-signal-safe syscalls
/// such as `prctl` and `getppid` are permitted here.
pub fn die_with_parent(command: &mut Command) -> &mut Command {
    unsafe {
        command.pre_exec(|| {
            // PR_SET_PDEATHSIG = 1
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            // Guard against the race where the parent died right before `prctl`:
            // if reparented already, exit immediately.
            if libc::getppid() == 1 {
                libc::_exit(0);
            }
            Ok(())
        });
    }
    command
}
