//! Runs a build tool and prints its output as it arrives, so a stalled or killed run
//! has already shown what it produced. Each stream stays on its own stream, unless the
//! filter reads both from one pipe, in the order the tool wrote them.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::Duration;

/// Silence after which the last hidden progress lines are shown.
const QUIET: Duration = Duration::from_secs(30);
const PROGRESS_KEPT: usize = 5;
/// A longer line is printed as it comes, unfiltered, instead of being collected.
const LINE_LIMIT: usize = 64 * 1024;

pub(crate) enum Keep {
    Show,
    Hide,
    /// Hidden, but worth showing if the tool goes quiet
    Progress,
}

pub(crate) trait Filter {
    fn line(&mut self, stderr: bool, line: &str) -> Keep;
    /// Text for stdout once the tool has exited.
    fn summary(&mut self, success: bool, shown_stdout: bool) -> Option<String>;
    /// Whether the tool writes both streams into one pipe, read as stdout. Which stream
    /// a line came from is then unknown.
    fn merged(&self) -> bool {
        false
    }
}

/// Whether stdout and stderr are the same file or pipe, as in an agent's capture or
/// after `2>&1`: printing both streams to stdout then changes nothing for the reader.
/// A terminal is left out, so a person sees what they saw before.
#[cfg(unix)]
pub(crate) fn same_destination() -> bool {
    use std::os::fd::AsFd;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    let id = |fd: std::os::fd::BorrowedFd<'_>| {
        let file = std::fs::File::from(fd.try_clone_to_owned().ok()?);
        let meta = file.metadata().ok()?;
        (!meta.file_type().is_char_device()).then(|| (meta.dev(), meta.ino()))
    };
    let out = id(io::stdout().as_fd());
    out.is_some() && out == id(io::stderr().as_fd())
}

#[cfg(not(unix))]
pub(crate) fn same_destination() -> bool {
    false
}

pub(crate) struct Run {
    pub status: ExitStatus,
    pub raw_bytes: usize,
    pub raw_lines: usize,
    pub out_bytes: usize,
    pub write_error: Option<io::Error>,
}

/// What has been written. Index 0 is stdout, 1 is stderr.
#[derive(Default)]
struct Printed {
    closed: [bool; 2],
    mid_line: [bool; 2],
    stdout_used: bool,
    bytes: usize,
    error: Option<io::Error>,
}

impl Printed {
    /// A reader that has gone away stops the printing, never the tool.
    fn write(&mut self, stream: usize, bytes: &[u8]) {
        if self.closed[stream] || bytes.is_empty() {
            return;
        }
        let result = if stream == 0 {
            let mut out = io::stdout().lock();
            out.write_all(bytes).and_then(|()| out.flush())
        } else {
            io::stderr().lock().write_all(bytes)
        };
        match result {
            Ok(()) => {
                self.bytes += bytes.len();
                self.mid_line[stream] = !bytes.ends_with(b"\n");
                self.stdout_used |= stream == 0;
            }
            Err(e) => {
                self.closed[stream] = true;
                if e.kind() != io::ErrorKind::BrokenPipe {
                    self.error = Some(e);
                }
            }
        }
    }
}

struct Lines<'a> {
    filter: &'a mut dyn Filter,
    /// Sees each stderr line; one over the limit arrives in parts
    on_stderr: &'a mut dyn FnMut(&str),
    printed: Printed,
    /// The unfinished line of each stream
    partial: [Vec<u8>; 2],
    /// The start of this line is already printed, so the rest follows it
    open: [bool; 2],
    progress: VecDeque<String>,
    /// Both streams arrive as stdout
    merged: bool,
}

impl Lines<'_> {
    fn feed(&mut self, stream: usize, chunk: &[u8]) {
        for piece in chunk.split_inclusive(|&b| b == b'\n') {
            self.partial[stream].extend_from_slice(piece);
            if self.open[stream] {
                self.printed.write(stream, piece);
            }
            if piece.ends_with(b"\n") {
                self.finish_line(stream);
            } else if self.partial[stream].len() > LINE_LIMIT {
                self.show_partial(stream);
                self.see(stream);
                self.partial[stream].clear();
            }
        }
    }

    /// Print the start of a line now; the rest of it will follow as it arrives.
    fn show_partial(&mut self, stream: usize) {
        if self.open[stream] || self.partial[stream].is_empty() {
            return;
        }
        self.printed.write(stream, &self.partial[stream]);
        self.open[stream] = true;
    }

    fn see(&mut self, stream: usize) {
        if stream == 1 || self.merged {
            (self.on_stderr)(&String::from_utf8_lossy(&self.partial[stream]));
        }
    }

    fn finish_line(&mut self, stream: usize) {
        self.see(stream);
        // An open line is already printed
        if !std::mem::take(&mut self.open[stream]) && !self.partial[stream].is_empty() {
            let bytes = &self.partial[stream];
            let text = String::from_utf8_lossy(bytes);
            let text = text.trim_end_matches(['\n', '\r']);
            match self.filter.line(stream == 1, text) {
                Keep::Show => self.printed.write(stream, bytes),
                Keep::Hide => {}
                Keep::Progress => {
                    if self.progress.len() == PROGRESS_KEPT {
                        self.progress.pop_front();
                    }
                    self.progress.push_back(text.to_string());
                }
            }
        }
        // Cleared, not replaced: the next line reuses the buffer
        self.partial[stream].clear();
    }

    /// Show what is being held back. Says nothing again until there is something new.
    fn quiet(&mut self, after: Duration) {
        for stream in 0..2 {
            self.show_partial(stream);
        }
        // The streams may share a destination (`2>&1`): wait for both lines to end
        if self.open.contains(&true) || self.progress.is_empty() {
            return;
        }
        let secs = after.as_secs();
        let mut notice = format!("[trm: no output for {secs}s; last hidden lines:]\n");
        for line in self.progress.drain(..) {
            notice.push_str(&line);
            notice.push('\n');
        }
        self.printed.write(1, notice.as_bytes());
    }
}

fn read_into(mut from: impl Read, stream: usize, to: SyncSender<(usize, Vec<u8>)>) {
    let mut chunk = [0u8; 32 * 1024];
    loop {
        match from.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if to.send((stream, chunk[..n].to_vec())).is_err() {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

pub(crate) fn run(
    command: &mut Command,
    filter: &mut dyn Filter,
    on_stderr: &mut dyn FnMut(&str),
) -> io::Result<Run> {
    // `TRM_QUIET_MS` lets tests shorten the wait
    let quiet = std::env::var("TRM_QUIET_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(QUIET, Duration::from_millis);
    let merged = filter.merged();
    command.stdin(Stdio::null());
    let shared = if merged {
        let (reader, writer) = io::pipe()?;
        command.stdout(writer.try_clone()?).stderr(writer);
        Some(reader)
    } else {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        None
    };
    let child = command.spawn();
    // The command keeps its copies of the pipe's writing end: dropped, so the reader
    // sees the end once the tool exits
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = child?;
    // Both pipes are read at once: a full one must not stall the tool
    let (tx, rx) = mpsc::sync_channel(64);
    if let Some(pipe) = shared {
        let tx = tx.clone();
        thread::spawn(move || read_into(pipe, 0, tx));
    }
    if let Some(pipe) = child.stdout.take() {
        let tx = tx.clone();
        thread::spawn(move || read_into(pipe, 0, tx));
    }
    if let Some(pipe) = child.stderr.take() {
        thread::spawn(move || read_into(pipe, 1, tx));
    } else {
        drop(tx);
    }

    let mut lines = Lines {
        filter,
        on_stderr,
        printed: Printed::default(),
        partial: Default::default(),
        open: [false; 2],
        progress: VecDeque::new(),
        merged,
    };
    let (mut raw_bytes, mut raw_lines) = (0usize, 0usize);
    loop {
        match rx.recv_timeout(quiet) {
            Ok((stream, chunk)) => {
                raw_bytes += chunk.len();
                raw_lines += chunk.iter().filter(|&&b| b == b'\n').count();
                lines.feed(stream, &chunk);
            }
            Err(RecvTimeoutError::Timeout) => lines.quiet(quiet),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait()?;
    lines.finish_line(0);
    lines.finish_line(1);
    let shown_stdout = lines.printed.stdout_used;
    let summary = lines.filter.summary(status.success(), shown_stdout);
    // What trm adds after the tool, totals or a failure hint, starts on a new line
    if summary.is_some() || !status.success() {
        for stream in 0..2 {
            if lines.printed.mid_line[stream] {
                lines.printed.write(stream, b"\n");
            }
        }
    }
    if let Some(summary) = summary {
        lines.printed.write(0, summary.as_bytes());
    }
    Ok(Run {
        status,
        raw_bytes,
        raw_lines,
        out_bytes: lines.printed.bytes,
        write_error: lines.printed.error,
    })
}

// A compiler diagnostic may follow a progress prefix on the same line.
pub(crate) fn diagnostic(line: &str) -> bool {
    line.contains(':')
        && line.split_ascii_whitespace().any(|word| {
            word.split_once(':').is_some_and(|(key, _)| {
                ["warning", "error", "note", "remark", "fatal", "help"]
                    .iter()
                    .any(|label| key.eq_ignore_ascii_case(label))
            })
        })
}

/// What a filter prints for `(stderr, text)` pieces: shown lines, then the summary.
#[cfg(test)]
pub(crate) fn filtered(filter: &mut dyn Filter, pieces: &[(bool, &str)], success: bool) -> String {
    let mut out = String::new();
    let mut shown_stdout = false;
    for (stderr, text) in pieces {
        for line in text.split_inclusive('\n') {
            if matches!(filter.line(*stderr, line.trim_end()), Keep::Show) {
                out.push_str(line);
                shown_stdout |= !stderr;
            }
        }
    }
    out.push_str(&filter.summary(success, shown_stdout).unwrap_or_default());
    out
}
