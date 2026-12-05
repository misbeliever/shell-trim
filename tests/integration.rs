#[path = "integration/aliases.rs"]
mod aliases;
#[path = "integration/audit.rs"]
mod audit;
#[path = "integration/builds.rs"]
mod builds;
#[path = "integration/context.rs"]
mod context;
#[path = "integration/export.rs"]
mod export;
#[path = "integration/git.rs"]
mod git;
#[path = "integration/install.rs"]
mod install;
#[path = "integration/listing.rs"]
mod listing;
#[path = "integration/map.rs"]
mod map;
#[path = "integration/passthrough.rs"]
mod passthrough;
#[path = "integration/pipe.rs"]
mod pipe;
#[path = "integration/read.rs"]
mod read;
#[path = "integration/scripts.rs"]
mod scripts;
#[path = "integration/search.rs"]
mod search;
#[path = "integration/telemetry.rs"]
mod telemetry;

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::thread;

fn trm_bin() -> &'static str {
    env!("CARGO_BIN_EXE_trm")
}

/// An empty home for commands that name no other: tests never read the user's
/// transcripts, configuration or telemetry.
fn isolated_command() -> Command {
    let home = std::env::temp_dir().join(format!("trm_test_{}_home", std::process::id()));
    let mut command = Command::new(trm_bin());
    command.env("TRM_HOME", home).env_remove("TRM_AUDIT_DIR");
    command
}

fn trm_command() -> Command {
    let mut command = isolated_command();
    command.env("TRM_NO_TELEMETRY", "1").env(
        "TRM_LOG_PATH",
        std::env::temp_dir().join(format!(
            "trm_test_{}_unused/events.jsonl",
            std::process::id()
        )),
    );
    command
}

fn telemetry_command(log: &std::path::Path) -> Command {
    let mut command = isolated_command();
    command
        .env("TRM_LOG_PATH", log)
        .env_remove("TRM_NO_TELEMETRY");
    command
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("trm_test_{}_{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(unix)]
fn native(dir: &std::path::Path, program: &str, args: &[&str]) -> Vec<u8> {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{program} {args:?}");
    out.stdout
}
