#[macro_use]
mod output;
mod audit;
mod cargo_cmd;
mod child;
mod cli;
mod config;
mod context_audit;
mod doctor;
mod export;
mod filter;
mod fs_cmd;
mod git_cmd;
mod hook;
mod inspect;
mod install;
mod json;
mod lang;
mod map;
mod outline;
mod pipe;
mod read;
mod read_delta;
mod repo_preferences;
mod scanner;
mod search;
mod stream;
mod style;
mod swift;
mod sys;
mod telemetry;
mod tui;
mod turn_savings;
mod wrap;

use std::ffi::OsString;
use std::process::ExitCode;

fn main() -> ExitCode {
    let code = run(&std::env::args_os().skip(1).collect::<Vec<_>>());
    sys::end_like_child();
    code
}

fn run(args: &[OsString]) -> ExitCode {
    let decoded: Option<Vec<String>> = args
        .iter()
        .map(|arg| arg.to_str().map(String::from))
        .collect();
    let Some(args) = decoded else {
        return match cli::undecoded(args) {
            Ok((tool, command)) => {
                finish_code(output::exec_native(command), &format!("trm {tool}"), 2)
            }
            Err(e) => usage_error(&e),
        };
    };
    let command = cli::parse(&args).map(|command| {
        let builds = matches!(command, cli::Command::Cargo(_) | cli::Command::Swift(..));
        if output::stdout_is_saved()
            || output::stdout_feeds_a_command()
            || builds && output::stderr_is_kept()
        {
            cli::exact_output(command, &args)
        } else {
            command
        }
    });
    match command {
        Ok(cli::Command::Help) => {
            finish(output::text(format_args!("{}", cli::HELP_TEXT)), "trm", 1)
        }
        Ok(cli::Command::Version) => finish(
            output::line(format_args!("trm {}", env!("CARGO_PKG_VERSION"))),
            "trm",
            1,
        ),
        Ok(cli::Command::Read(opts)) => finish_code(read::run(&opts), "trm read", 1),
        Ok(cli::Command::Search(opts)) => {
            let label = if opts.grep { "trm grep" } else { "trm rg" };
            finish_code(search::run(&opts), label, 2)
        }
        Ok(cli::Command::Native(opts)) => {
            finish_code(read::run_native(&opts), &format!("trm {}", opts.program), 1)
        }
        Ok(cli::Command::Swift(bin, opts)) => {
            finish_code(swift::run(bin, &opts), &format!("trm {bin}"), 2)
        }
        Ok(cli::Command::Cargo(opts)) => finish_code(cargo_cmd::run(&opts), "trm cargo", 2),
        Ok(cli::Command::Git(opts)) => finish_code(git_cmd::run(&opts), "trm git", 2),
        Ok(cli::Command::Ls(opts)) => finish_code(fs_cmd::run_ls(&opts), "trm ls", 2),
        Ok(cli::Command::ReadModeSetting(mode, lang, dir)) => finish(
            repo_preferences::run_read_mode(&mode, &lang, &dir),
            "trm read-mode",
            1,
        ),
        Ok(cli::Command::MapSetting(setting, dir)) => {
            finish(map::run_setting(setting, &dir), "trm map", 1)
        }
        Ok(cli::Command::Map(opts)) => finish(map::run(&opts), "trm map", 1),
        Ok(cli::Command::Delta(enabled)) => finish(config::run_delta(enabled), "trm delta", 1),
        Ok(cli::Command::Find(opts)) => finish_code(fs_cmd::run_find(&opts), "trm find", 2),
        Ok(cli::Command::Pipe(opts)) => finish(pipe::run(&opts), "trm pipe", 1),
        Ok(cli::Command::Hook(target)) => finish(hook::run(target), "trm hook", 1),
        Ok(cli::Command::Ui(opts)) => finish(tui::run(&opts), "trm ui", 1),
        Ok(cli::Command::Stats(opts)) => finish(telemetry::run_stats(&opts), "trm stats", 1),
        Ok(cli::Command::Audit(opts)) => finish(audit::run_audit(&opts), "trm audit", 1),
        Ok(cli::Command::Export(opts)) => finish(export::run(&opts), "trm export", 1),
        Ok(cli::Command::Inspect(opts)) => finish(inspect::run(&opts), "trm inspect", 1),
        Ok(cli::Command::Install(opts)) => finish_fs(install::run_install(&opts), "trm install", 1),
        Ok(cli::Command::Uninstall(opts)) => {
            finish_fs(install::run_uninstall(&opts), "trm uninstall", 1)
        }
        Ok(cli::Command::Doctor) => finish(doctor::run(), "trm doctor", 1),
        Err(e) => usage_error(&e),
    }
}

fn usage_error(error: &str) -> ExitCode {
    eprintln!("trm: {error}\nRun 'trm --help' for usage.");
    ExitCode::from(2)
}

/// Map a unit-returning command to an exit code, exiting silently when the
/// reader closed the pipe (`trm ... | head`).
fn finish(result: Result<(), String>, label: &str, failure: u8) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) if output::pipe_closed() => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{label}: {e}");
            ExitCode::from(failure)
        }
    }
}

/// Same as [`finish`] for commands that forward a child process exit code.
fn finish_code(result: Result<ExitCode, String>, label: &str, failure: u8) -> ExitCode {
    match result {
        Ok(code) => code,
        Err(_) if output::pipe_closed() => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{label}: {e}");
            ExitCode::from(failure)
        }
    }
}

/// State-changing commands report success from their filesystem work, even if
/// stdout closed while progress was being printed. A real error still exits
/// nonzero and is written to stderr.
fn finish_fs(result: Result<(), String>, label: &str, failure: u8) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{label}: {e}");
            ExitCode::from(failure)
        }
    }
}
