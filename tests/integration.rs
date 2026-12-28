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
#[path = "integration/invariants.rs"]
mod invariants;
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
#[cfg(unix)]
#[path = "integration/ui.rs"]
mod ui;

mod common;
use common::{trm_bin, trm_command};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::thread;

fn telemetry_command(log: &std::path::Path) -> Command {
    let mut command = trm_command();
    command
        .env("TRM_LOG_PATH", log)
        .env_remove("TRM_NO_TELEMETRY");
    command
}

fn temp_dir(name: &str) -> PathBuf {
    // Tests that run side by side can ask for the same name
    static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("trm_test_{}_{made}_{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(unix)]
fn native(dir: &std::path::Path, program: &str, args: &[&str]) -> Vec<u8> {
    let out = common::test_command(program)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{program} {args:?}");
    out.stdout
}
