//! Runs a tool as a child, for every wrapper that reads its output. The tool and the caller
//! should not notice trm between them: a signal sent to trm reaches the tool, and trm ends
//! when the tool does, not when the last process it left behind does.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

/// How often to look whether the tool has ended.
const LOOK: Duration = Duration::from_millis(100);
/// Silence, once the tool has ended, after which a process it left behind is not waited for.
const LINGER: Duration = Duration::from_millis(200);
/// After this long, trm stops as soon as the pipes are empty: that process can print
/// without a pause.
const LINGER_MAX: Duration = Duration::from_secs(1);
/// It can also keep them full. The tool's own output came first, so it is within the most
/// that both pipes can hold: 1 MiB each on Linux.
const PIPES_HOLD: usize = 2 * 1024 * 1024;

/// Its later output is not shown, which a reader of a pipe would not expect.
pub(crate) const LEFT_RUNNING: &str =
    "[trm: did not wait for a process that this command left running]\n";

pub(crate) enum Event {
    /// This many bytes from stdout (0) or stderr (1)
    Output(usize, usize),
    /// Nothing for as long as was asked for
    Silence,
    /// All output of the tool has been read
    End,
}

pub(crate) struct Running {
    child: Child,
    pipes: [Option<File>; 2],
    /// The stream read last: the other one goes first, so neither has to wait for long
    last: usize,
    looked: Instant,
    /// When the tool was seen to have ended, and the bytes read since
    ended: Option<Instant>,
    since: usize,
}

impl Running {
    /// Reads the streams the command has as `Stdio::piped()`, or both from one pipe, as
    /// stdout, in the order the tool writes them.
    pub(crate) fn start(command: &mut Command, one_pipe: bool) -> io::Result<Self> {
        let shared = if one_pipe {
            let (reader, writer) = io::pipe()?;
            command.stdout(writer.try_clone()?).stderr(writer);
            Some(reader)
        } else {
            None
        };
        crate::sys::catch_signals();
        let child = command.spawn();
        if one_pipe {
            // The command keeps its copies of the pipe's writing end: dropped, so the
            // reader sees the end once the tool exits
            command.stdout(Stdio::null()).stderr(Stdio::null());
        }
        let mut child = child.inspect_err(|_| crate::sys::release_signals())?;
        crate::sys::pass_signals_to(child.id());
        let stdout = shared
            .map(OwnedFd::from)
            .or(child.stdout.take().map(OwnedFd::from));
        let stderr = child.stderr.take().map(OwnedFd::from);
        Ok(Self {
            child,
            pipes: [stdout.map(File::from), stderr.map(File::from)],
            last: 1,
            looked: Instant::now(),
            ended: None,
            since: 0,
        })
    }

    /// Waits for the next output and puts it into `buffer`.
    pub(crate) fn next(
        &mut self,
        buffer: &mut [u8],
        silence: Option<Duration>,
    ) -> io::Result<Event> {
        let start = Instant::now();
        while self.pipes.iter().any(Option::is_some) {
            if self.ended.is_none() && self.looked.elapsed() >= LOOK {
                self.looked = Instant::now();
                self.ended = self.child.try_wait()?.map(|_| self.looked);
            }
            let wait = match self.ended {
                Some(at) if at.elapsed() < LINGER_MAX => LINGER,
                Some(_) if self.since > PIPES_HOLD => break,
                Some(_) => Duration::ZERO,
                None => silence.map_or(LOOK, |silence| {
                    LOOK.min(silence.saturating_sub(start.elapsed()))
                }),
            };
            let Some(stream) = crate::sys::readable(&self.pipes, 1 - self.last, wait)? else {
                if self.ended.is_some() {
                    break;
                }
                if silence.is_some_and(|silence| start.elapsed() >= silence) {
                    return Ok(Event::Silence);
                }
                continue;
            };
            self.last = stream;
            let read = self.pipes[stream]
                .as_mut()
                .map_or(Ok(0), |pipe| pipe.read(buffer));
            match read {
                Ok(0) => self.pipes[stream] = None,
                Ok(n) => {
                    if self.ended.is_some() {
                        self.since += n;
                    }
                    return Ok(Event::Output(stream, n));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(Event::End)
    }

    /// Whether a process that the tool started still holds a pipe it no longer reads from.
    pub(crate) fn left_one_running(&self) -> bool {
        self.ended.is_some() && self.pipes.iter().any(Option::is_some)
    }

    pub(crate) fn kill(&mut self) {
        let _ = self.child.kill();
    }

    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait()?;
        crate::sys::release_signals();
        crate::sys::note_end(status);
        Ok(status)
    }
}

/// For a command with one stream to read.
impl Read for Running {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.next(buffer, None)? {
                Event::Output(_, n) => return Ok(n),
                Event::Silence => {}
                Event::End => return Ok(0),
            }
        }
    }
}

/// `Command::output`, with the caller's input unless the command has another. What trm has
/// to say follows the tool's own stderr.
pub(crate) fn output(command: &mut Command) -> io::Result<Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut running = Running::start(command, false)?;
    let mut streams = [Vec::new(), Vec::new()];
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        match running.next(&mut buffer, None)? {
            Event::Output(stream, n) => streams[stream].extend_from_slice(&buffer[..n]),
            Event::Silence => {}
            Event::End => break,
        }
    }
    let [stdout, mut stderr] = streams;
    if running.left_one_running() {
        if !stderr.is_empty() && !stderr.ends_with(b"\n") {
            stderr.push(b'\n');
        }
        stderr.extend_from_slice(LEFT_RUNNING.as_bytes());
    }
    Ok(Output {
        status: running.wait()?,
        stdout,
        stderr,
    })
}
