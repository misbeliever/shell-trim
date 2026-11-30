//! Centralized stdout handling.
//!
//! A reader can close the pipe early — `trm read big.log | head` — and Rust
//! ignores `SIGPIPE`, so the next write surfaces as `ErrorKind::BrokenPipe`.
//! That is a normal end of output, not a failure: mark the pipe closed, return
//! an empty error so `?` unwinds immediately, and let `main` exit 0 silently.
//! Every other I/O error is still reported with its message.

use std::io::{self, Write};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicBool, Ordering};

static PIPE_CLOSED: AtomicBool = AtomicBool::new(false);

/// True once a write or flush observed a closed pipe.
pub fn pipe_closed() -> bool {
    PIPE_CLOSED.load(Ordering::Relaxed)
}

fn is_broken_pipe(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::BrokenPipe
}

fn closed() -> String {
    PIPE_CLOSED.store(true, Ordering::Relaxed);
    String::new()
}

/// Write bytes to stdout, stopping immediately if the reader has gone away.
pub fn write(bytes: &[u8]) -> Result<(), String> {
    match io::stdout().lock().write_all(bytes) {
        Ok(()) => Ok(()),
        Err(e) if is_broken_pipe(&e) => Err(closed()),
        Err(e) => Err(format!("write failed: {e}")),
    }
}

/// Write bytes and flush, treating a closed pipe as a clean stop.
pub fn write_flush(bytes: &[u8]) -> Result<(), String> {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    match out.write_all(bytes).and_then(|()| out.flush()) {
        Ok(()) => Ok(()),
        Err(e) if is_broken_pipe(&e) => Err(closed()),
        Err(e) => Err(format!("write failed: {e}")),
    }
}

/// Write formatted output without a trailing newline.
pub fn text(args: std::fmt::Arguments<'_>) -> Result<(), String> {
    write(args.to_string().as_bytes())
}

/// Write formatted output followed by a newline.
pub fn line(args: std::fmt::Arguments<'_>) -> Result<(), String> {
    let mut out = args.to_string();
    out.push('\n');
    write(out.as_bytes())
}

/// Best-effort progress output for state-changing commands.
///
/// Progress is not the result: if stdout closes, stop printing and keep doing
/// the work. Unlike [`write`], this never sets the process-wide pipe flag, so a
/// later filesystem error is still reported and exits nonzero.
pub struct Progress {
    enabled: bool,
}

impl Progress {
    pub fn new() -> Self {
        Self { enabled: true }
    }

    /// Print one progress line. Silently disables itself after the first write
    /// failure so the operation finishes without repeated failed syscalls.
    pub fn line(&mut self, args: std::fmt::Arguments<'_>) {
        if !self.enabled {
            return;
        }
        let mut out = args.to_string();
        out.push('\n');
        if io::stdout().lock().write_all(out.as_bytes()).is_err() {
            self.enabled = false;
        }
    }
}

impl Default for Progress {
    fn default() -> Self {
        Self::new()
    }
}

/// `println!` for fallible stdout: expands to `?`, so it stops on a closed pipe.
macro_rules! outln {
    () => {
        $crate::output::line(format_args!(""))?
    };
    ($($arg:tt)*) => {
        $crate::output::line(format_args!($($arg)*))?
    };
}

/// Become the real tool, so streaming, signals and exit codes are exactly its own.
pub(crate) fn exec_native(mut cmd: Command) -> Result<ExitCode, String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = cmd.exec();
        Err(format!("failed to run {:?}: {error}", cmd.get_program()))
    }
    #[cfg(not(unix))]
    {
        let status = cmd
            .status()
            .map_err(|e| format!("failed to run {:?}: {e}", cmd.get_program()))?;
        Ok(ExitCode::from(status.code().unwrap_or(2) as u8))
    }
}
