//! The one run–trim–print–log path shared by the `git`, `ls`, `find`, `cargo` and
//! `swift` wrappers. Each wrapper only decides how to shorten the output.

use std::io::{self, Write};
use std::process::{Command, ExitCode, Output};

use crate::cli::ExecTrimOptions;
use crate::telemetry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Trim stdout; stderr passes through as it is
    Stdout,
    /// Like `Stdout`, for a tool asked to end each record with NUL instead of a
    /// newline: `trim` gets the records, and the tool's own output has newlines
    Records,
}

pub(crate) struct Tool<'a> {
    pub program: &'a str,
    pub command: Command,
    pub opts: &'a ExecTrimOptions,
    /// `(cmd, key, lang)` to record, or `None` for a command statistics ignore
    pub event: Option<(&'a str, String, &'a str)>,
}

impl Tool<'_> {
    pub(crate) fn log(&self, req_mode: &str, eff_mode: &str, lines: usize, raw: usize, out: usize) {
        if self.opts.log_stats
            && let Some((cmd, key, lang)) = &self.event
        {
            telemetry::CommandEvent {
                cmd,
                path: key,
                fp: telemetry::command_fingerprint(self.program, &self.opts.args),
                location: telemetry::command_location(cmd, &self.opts.args),
                lang,
                req_mode,
                eff_mode,
                total_lines: lines,
                raw_bytes: raw,
                out_bytes: out,
            }
            .log();
        }
    }

    /// Nothing to trim: become the real tool, with its own streams, input and exit
    /// status. Sizes are unknown, so the use is recorded without them.
    pub(crate) fn passthrough(self) -> Result<ExitCode, String> {
        let req_mode = if self.opts.raw { "raw" } else { "auto" };
        self.log(req_mode, "raw", 0, 0, 0);
        crate::output::exec_native(self.command)
    }

    /// Print the tool's output as it arrives, leaving out the lines `filter` hides.
    pub(crate) fn stream(
        mut self,
        filter: &mut dyn crate::stream::Filter,
    ) -> Result<ExitCode, String> {
        let program = self.program;
        let args = &self.opts.args;
        // Only which flag was rejected is kept, however much the tool prints
        let mut rejected: Option<usize> = None;
        let mut watch = |line: &str| {
            if let Some(found) = crate::cli::rejected_flag(args, line) {
                rejected = Some(rejected.map_or(found, |first| first.min(found)));
            }
        };
        let run = crate::stream::run(&mut self.command, filter, &mut watch)
            .map_err(|e| run_error(program, e))?;
        let code = i32::from(crate::output::exit_status(run.status));
        let flag = rejected.map(|at| args[at].as_str());
        crate::cli::hint_after_failure(program, flag, code);
        if let Some(e) = run.write_error {
            return Err(format!("write failed: {e}"));
        }
        if run.raw_bytes > 0 {
            let eff_mode = if run.out_bytes < run.raw_bytes {
                "trimmed"
            } else {
                "raw"
            };
            self.log(
                "auto",
                eff_mode,
                run.raw_lines.max(1),
                run.raw_bytes,
                run.out_bytes,
            );
        }
        Ok(ExitCode::from(code as u8))
    }

    /// Run the tool and print what `trim` returns, if that is shorter than the tool's
    /// own output; otherwise print that output unchanged.
    pub(crate) fn run(
        mut self,
        mode: Mode,
        trim: impl FnOnce(&Output) -> Option<String>,
    ) -> Result<ExitCode, String> {
        let program = self.program;
        let mut output =
            crate::child::output(&mut self.command).map_err(|e| run_error(program, e))?;
        let code = i32::from(crate::output::exit_status(output.status));
        let exit = ExitCode::from(code as u8);
        if !output.stderr.is_empty() {
            let _ = io::stderr().write_all(&output.stderr);
        }
        let args = &self.opts.args;
        let stderr = String::from_utf8_lossy(&output.stderr);
        let flag = crate::cli::rejected_flag(args, &stderr).map(|at| args[at].as_str());
        crate::cli::hint_after_failure(program, flag, code);
        if output.stdout.is_empty() {
            return Ok(exit);
        }

        let trimmed = trim(&output).filter(|trimmed| trimmed.len() < output.stdout.len());
        if mode == Mode::Records {
            for byte in output.stdout.iter_mut().filter(|byte| **byte == 0) {
                *byte = b'\n';
            }
        }
        let raw = &output.stdout;
        let bytes = trimmed.as_ref().map_or(raw.as_slice(), |t| t.as_bytes());
        crate::output::write(bytes)?;

        let req_mode = if self.opts.raw {
            "raw"
        } else if self.opts.all {
            "all"
        } else {
            "auto"
        };
        let eff_mode = match trimmed {
            None => "raw",
            Some(_) if self.opts.all => "all",
            Some(_) => "trimmed",
        };
        let lines = String::from_utf8_lossy(raw).lines().count().max(1);
        self.log(req_mode, eff_mode, lines, raw.len(), bytes.len());
        Ok(exit)
    }
}

pub(crate) fn run_error(program: &str, e: io::Error) -> String {
    if e.kind() == io::ErrorKind::NotFound {
        format!("'{program}' not found in PATH")
    } else {
        format!("failed to run {program}: {e}")
    }
}
