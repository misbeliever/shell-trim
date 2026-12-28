//! Centralized stdout handling.
//!
//! A reader can close the pipe early — `trm read big.log | head` — and Rust
//! ignores `SIGPIPE`, so the next write surfaces as `ErrorKind::BrokenPipe`.
//! That is a normal end of output, not a failure: mark the pipe closed, return
//! an empty error so `?` unwinds immediately, and let `main` exit 0 silently.
//! Every other I/O error is still reported with its message.

use std::io::{self, Write};
#[cfg(unix)]
use std::os::fd::{AsFd, BorrowedFd};
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicBool, Ordering};

static PIPE_CLOSED: AtomicBool = AtomicBool::new(false);
static WRITE_FAILED: AtomicBool = AtomicBool::new(false);
static MID_LINE: AtomicBool = AtomicBool::new(false);

/// True once a write or flush observed a closed pipe.
pub fn pipe_closed() -> bool {
    PIPE_CLOSED.load(Ordering::Relaxed)
}

/// True once a write or flush failed for any reason, a closed pipe included.
pub fn write_failed() -> bool {
    WRITE_FAILED.load(Ordering::Relaxed)
}

fn is_broken_pipe(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::BrokenPipe
}

fn failed(err: &io::Error) -> String {
    WRITE_FAILED.store(true, Ordering::Relaxed);
    if is_broken_pipe(err) {
        PIPE_CLOSED.store(true, Ordering::Relaxed);
        return String::new();
    }
    format!("write failed: {err}")
}

/// Whether what [`write`] and [`write_flush`] printed last did not end its line.
pub fn mid_line() -> bool {
    MID_LINE.load(Ordering::Relaxed)
}

fn note_line_end(bytes: &[u8]) {
    if let Some(last) = bytes.last() {
        MID_LINE.store(*last != b'\n', Ordering::Relaxed);
    }
}

/// Write bytes to stdout, stopping immediately if the reader has gone away.
pub fn write(bytes: &[u8]) -> Result<(), String> {
    note_line_end(bytes);
    io::stdout().lock().write_all(bytes).map_err(|e| failed(&e))
}

/// Write bytes and flush, treating a closed pipe as a clean stop.
pub fn write_flush(bytes: &[u8]) -> Result<(), String> {
    note_line_end(bytes);
    let stdout = io::stdout();
    let mut out = stdout.lock();
    out.write_all(bytes)
        .and_then(|()| out.flush())
        .map_err(|e| failed(&e))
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

/// What a shell reports for a finished child: its exit code, or 128 plus the signal that
/// ended it (143 for SIGTERM, 137 for SIGKILL, 130 for SIGINT).
pub(crate) fn exit_status(status: std::process::ExitStatus) -> u8 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return (128 + signal) as u8;
        }
    }
    status.code().unwrap_or(1) as u8
}

/// Become the real tool, so streaming, signals and exit codes are exactly its own.
pub(crate) fn exec_native(mut cmd: Command) -> Result<ExitCode, String> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let error = cmd.exec();
        if error.kind() == io::ErrorKind::NotFound {
            let program = cmd.get_program().to_string_lossy();
            return Err(format!("'{program}' not found in PATH"));
        }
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

/// Whether stdout is a file the caller keeps (`> out`, `>> out 2>&1`, …), where
/// trimming would corrupt a copy or a patch. Only a file positively identified as an
/// agent's own capture is trimmed: an unknown one gets exact output.
#[cfg(unix)]
pub(crate) fn stdout_is_saved() -> bool {
    is_saved(io::stdout().as_fd())
}

/// Whether stdout is `/dev/null` or a device like it: nobody sees what is printed.
#[cfg(unix)]
pub(crate) fn stdout_is_discarded() -> bool {
    use std::io::IsTerminal;
    use std::os::unix::fs::FileTypeExt;

    let stdout = io::stdout();
    !stdout.is_terminal()
        && open_file(stdout.as_fd())
            .and_then(|file| file.metadata().ok())
            .is_some_and(|meta| meta.file_type().is_char_device())
}

#[cfg(not(unix))]
pub(crate) fn stdout_is_discarded() -> bool {
    false
}

/// Whether stdout is a pipe that the agent is not known to read itself: `trm … | grep`,
/// `x=$(trm …)`.
#[cfg(unix)]
pub(crate) fn stdout_feeds_a_command() -> bool {
    feeds_a_command(io::stdout().as_fd())
}

/// Whether stderr is saved or read by another command, as in `2> log` or
/// `2>&1 >/dev/null | grep`. Build tools print most of their output there.
#[cfg(unix)]
pub(crate) fn stderr_is_kept() -> bool {
    let stderr = io::stderr();
    is_saved(stderr.as_fd()) || feeds_a_command(stderr.as_fd())
}

#[cfg(not(unix))]
pub(crate) fn stderr_is_kept() -> bool {
    true
}

#[cfg(unix)]
fn open_file(stream: BorrowedFd<'_>) -> Option<std::fs::File> {
    stream.try_clone_to_owned().map(std::fs::File::from).ok()
}

#[cfg(unix)]
fn is_saved(stream: BorrowedFd<'_>) -> bool {
    open_file(stream).is_some_and(|file| {
        file.metadata().is_ok_and(|meta| meta.is_file()) && !is_agent_capture(&file)
    })
}

/// A shell gives a command whose output another one reads a different output than its own,
/// while a command the agent reads shares it with every shell above. In doubt, another
/// command reads it.
#[cfg(unix)]
fn feeds_a_command(stream: BorrowedFd<'_>) -> bool {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileTypeExt;

    let Some(file) = open_file(stream) else {
        return true;
    };
    if !file.metadata().is_ok_and(|meta| meta.file_type().is_fifo()) {
        return false;
    }
    let number = stream.as_raw_fd() as u32;
    let Some(ours) = crate::sys::pipe_at(std::process::id(), number) else {
        return true;
    };
    let reads_ours = |pid, fd| crate::sys::pipe_at(pid, fd).is_some_and(|pipe| pipe.0 == ours.1);
    let mut sharing = vec![std::process::id()];
    let mut pid = std::os::unix::process::parent_id();
    // More than any real chain of shells and wrappers
    for _ in 0..32 {
        let Some((parent, name)) = crate::sys::process(pid).filter(|_| pid > 1) else {
            return true;
        };
        // After `2>&1`, our stderr is the stdout of the shell
        let shares = (1..=number)
            .any(|fd| crate::sys::pipe_at(pid, fd).is_some_and(|pipe| pipe.0 == ours.0));
        let is_shell = matches!(
            name.trim_start_matches('-'),
            "sh" | "bash"
                | "zsh"
                | "dash"
                | "ash"
                | "ksh"
                | "mksh"
                | "yash"
                | "csh"
                | "tcsh"
                | "fish"
                | "nu"
                | "elvish"
                | "xonsh"
                | "pwsh"
                | "busybox"
        );
        if !shares {
            // A shell can become the last command it runs, and is then no longer above us:
            // the last one of a pipeline reads from us, `cat <(trm …)` was given our output
            // as a file, and in `trm … > >(cat)` the reader is a child of what became trm,
            // on any descriptor
            if is_shell {
                return true;
            }
            // Becoming another program, which an agent never does
            let Some(arguments) = crate::sys::arguments(pid) else {
                return true;
            };
            return reads_ours(pid, 0)
                || crate::sys::fds_named_in(&arguments).any(|fd| reads_ours(pid, fd))
                // Meanwhile it did, and what we saw of it is of no use
                || crate::sys::arguments(pid).is_none_or(|now| now != arguments)
                || sharing
                    .into_iter()
                    .flat_map(crate::sys::children)
                    .any(|child| crate::sys::reads_pipe(child, ours));
        }
        sharing.push(pid);
        pid = parent;
    }
    true
}

#[cfg(not(unix))]
pub(crate) fn stdout_feeds_a_command() -> bool {
    true
}

/// Claude Code captures each command in
/// `/tmp/claude-<uid>/<project>/<session>/tasks/<name>.output`. The whole path must
/// match: the same names elsewhere are the user's files.
// shortcut: relies on that layout; elsewhere, output is merely no longer trimmed.
#[cfg(unix)]
fn is_agent_capture(file: &std::fs::File) -> bool {
    let Ok(session) = std::env::var("CLAUDE_CODE_SESSION_ID") else {
        return false;
    };
    let Some(path) = crate::sys::file_path(file) else {
        return false;
    };
    // macOS reports /tmp as /private/tmp
    let Ok(rest) = path
        .strip_prefix("/private/tmp")
        .or_else(|_| path.strip_prefix("/tmp"))
    else {
        return false;
    };
    let parts: Vec<_> = rest.iter().collect();
    let user = format!("claude-{}", crate::sys::effective_uid());
    matches!(parts[..], [root, _project, id, tasks, _]
        if root == user.as_str() && id == session.as_str() && tasks == "tasks")
        && path.extension().is_some_and(|ext| ext == "output")
}

#[cfg(not(unix))]
pub(crate) fn stdout_is_saved() -> bool {
    false
}
