//! Recording events: the local logs, their locks, privacy, history and size limits.

mod event;
mod fingerprint;
mod history;
mod identity;
mod location;
mod maintenance;

pub use event::*;
pub use fingerprint::command_fingerprint;
pub(crate) use fingerprint::logged_search_fingerprint;
use fingerprint::{fingerprint_key, search_fingerprint};
pub(crate) use history::recorded_events;
pub(super) use history::{
    Counts, DAY_SECS, Group, Query, Rows, day_with_next, days, expire_records, outdated_totals,
    read_history, write_totals,
};
use identity::detect_provider_and_model;
pub(super) use identity::infer_provider;
pub(crate) use identity::{detect_agent, detect_session};
pub(crate) use location::command_location;
use location::{grep_location, rg_location};
use maintenance::{FILE_ON_WRITE_BYTES, MAX_NAMED_LOG_BYTES, MAX_UNFILED_BYTES};
pub(super) use maintenance::{maintain_logs, move_fallback, reset_logs};
#[cfg(test)]
pub(super) use maintenance::{prune_logs, reset_telemetry_files};

use crate::config::{Config, ConfigSnapshot, env_path};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Files that can change dashboard counts without a new transcript. Include both
/// sides of log migration, as a second process can file records between polls.
pub(crate) fn dashboard_inputs() -> Vec<(PathBuf, u64, Option<SystemTime>)> {
    let mut paths = maintenance::unfiled_logs(true);
    paths.extend(fingerprint::fingerprint_key_paths());
    paths.push(Config::path());
    if let Some(dir) = history::history_dir()
        && let Ok(entries) = fs::read_dir(dir)
    {
        paths.extend(entries.flatten().map(|e| e.path()));
    }
    paths.sort_unstable();
    paths
        .into_iter()
        .filter_map(|path| {
            let meta = fs::metadata(&path).ok()?;
            Some((path, meta.len(), meta.modified().ok()))
        })
        .collect()
}

/// Index of logged `trm` executions keyed by `(session_id, cmd)` -> sorted `(ts, identity)`
/// entries: the search fingerprint for `rg`, otherwise the logged path.
/// Used by `audit` to recognize pre-hook raw commands that `trm hook` rewrote at runtime.
/// Reads whole days, from the one that holds `since`.
pub(crate) fn load_session_cmd_timestamps(
    since: u64,
) -> std::collections::HashMap<(String, String), Vec<(u64, String)>> {
    maintain_logs(Wait::UntilFree);
    let history = read_history(Query {
        cutoff: Some(since),
        detail_from: 0,
        lookback: 0,
    });
    let mut index: std::collections::HashMap<(String, String), Vec<(u64, String)>> =
        std::collections::HashMap::new();
    for ev in history.events.iter().flat_map(|events| events.iter()) {
        // A search is identified by its fingerprint; without one it matches no call
        let identity = if ev.cmd == "rg" {
            ev.fp.as_ref()
        } else {
            Some(&ev.path)
        };
        if let (Some(sid), Some(identity)) = (&ev.session, identity) {
            index
                .entry((sid.clone(), ev.cmd.clone()))
                .or_default()
                .push((ev.ts, identity.clone()));
        }
    }
    for v in index.values_mut() {
        v.sort_by_key(|(ts, _)| *ts);
    }
    index
}

/// The single log that `TRM_LOG_PATH` names, if it does.
fn named_log() -> Option<PathBuf> {
    env_path("TRM_LOG_PATH")
}

/// The user does not want records, or no place for them is known.
fn records_nothing() -> bool {
    env::var("TRM_NO_TELEMETRY").as_deref() == Ok("1")
        || (named_log().is_none() && env_path("TRM_TELEMETRY_DIR").is_none() && !Config::has_home())
}

pub(crate) fn primary_log_path() -> PathBuf {
    if let Some(path) = named_log() {
        return path;
    }
    if let Some(dir) = env_path("TRM_TELEMETRY_DIR") {
        return dir.join("primary/events.jsonl");
    }
    Config::home_dir()
        .join(".local")
        .join("share")
        .join("trm")
        .join("events.jsonl")
}

fn fallback_log_path() -> Option<PathBuf> {
    if named_log().is_some() {
        return None;
    }
    if let Some(dir) = env_path("TRM_TELEMETRY_DIR") {
        return Some(dir.join("fallback/events.jsonl"));
    }
    // The shared folder holds the events of the user's own home
    if env_path("TRM_HOME").is_some() {
        return Some(Config::home_dir().join(".local/share/trm-fallback/events.jsonl"));
    }
    Some(
        PathBuf::from(format!(
            "/tmp/trm-telemetry-{}",
            crate::sys::effective_uid()
        ))
        .join("events.jsonl"),
    )
}

fn legacy_fallback_log_path() -> Option<PathBuf> {
    if ["TRM_LOG_PATH", "TRM_TELEMETRY_DIR", "TRM_HOME"]
        .iter()
        .any(|key| env_path(key).is_some())
    {
        return None;
    }
    let user = env::var("USER").unwrap_or_else(|_| "default".into());
    Some(PathBuf::from(format!("/tmp/trm-events-{user}.jsonl")))
}

fn claimed_fallback_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let Some(fallback) = fallback_log_path() else {
        return paths;
    };
    if let Some(parent) = fallback.parent()
        && let Ok(entries) = fs::read_dir(parent)
    {
        paths.extend(entries.flatten().map(|entry| entry.path()).filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with("events.jsonl.")
                    && name.to_string_lossy().ends_with(".flushing")
            })
        }));
    }
    if let Some(legacy) = legacy_fallback_log_path()
        && let Some(parent) = legacy.parent()
        && let Ok(entries) = fs::read_dir(parent)
    {
        let prefix = format!(
            "{}.",
            legacy.file_name().unwrap_or_default().to_string_lossy()
        );
        paths.extend(entries.flatten().map(|entry| entry.path()).filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with(&prefix)
                    && name.to_string_lossy().ends_with(".flushing")
            })
        }));
    }
    paths
}

fn migrated_log_paths() -> Vec<PathBuf> {
    migrated_log_paths_for(primary_log_path().parent(), named_log().is_none())
}

pub(super) fn migrated_log_paths_for(dir: Option<&Path>, enabled: bool) -> Vec<PathBuf> {
    if !enabled {
        return Vec::new();
    }
    dir.map_or_else(Vec::new, migrated_log_paths_in)
}

pub(super) fn migrated_log_paths_in(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with("events.migrated-")
                    && name.to_string_lossy().ends_with(".jsonl")
            })
        })
        .collect()
}

fn prepare_log_path(path: &Path) -> bool {
    if named_log().is_none()
        && path == primary_log_path()
        && let Some(default_dir) = path.parent()
    {
        return prepare_private_dir(default_dir);
    }
    if fallback_log_path().as_deref() == Some(path) {
        return path.parent().is_some_and(prepare_private_dir);
    }
    if named_log().is_some()
        && let Some(parent) = path.parent()
        && create_missing_dirs(parent).is_err()
    {
        return false;
    }
    true
}

/// Make the folders on the way to a named log that do not exist yet, private (0700).
/// Folders that exist keep their mode: they may hold other files and other users.
fn create_missing_dirs(path: &Path) -> std::io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

pub(super) fn prepare_private_dir(path: &Path) -> bool {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    if builder.create(path).is_err() && !path.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let Ok(meta) = fs::symlink_metadata(path) else {
            return false;
        };
        if !meta.is_dir() || meta.uid() != crate::sys::effective_uid() {
            return false;
        }
        if meta.mode() & 0o777 != 0o700
            && fs::set_permissions(path, fs::Permissions::from_mode(0o700)).is_err()
        {
            return false;
        }
    }
    true
}

pub(super) fn open_log(path: &Path) -> Option<File> {
    if !prepare_log_path(path) {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(crate::sys::O_NOFOLLOW);
    }
    let file = options.open(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.uid() != crate::sys::effective_uid() {
            return None;
        }
        if meta.mode() & 0o777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .ok()?;
        }
    }
    Some(file)
}

fn open_log_readonly(path: &Path) -> Option<File> {
    if !prepare_log_path(path)
        || !fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
    {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(crate::sys::O_NOFOLLOW | crate::sys::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.uid() != crate::sys::effective_uid() {
            return None;
        }
        if meta.mode() & 0o777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .ok()?;
        }
    }
    Some(file)
}

fn read_log(path: &Path) -> Option<String> {
    let mut file = open_log_readonly(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8(bytes).unwrap_or_else(|e| {
        // One damaged record must not hide the rest of the log
        String::from_utf8_lossy(e.as_bytes()).into_owned()
    }))
}

#[cfg(unix)]
fn owned_regular_file(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.file_type().is_file() && meta.uid() == crate::sys::effective_uid())
}

#[cfg(not(unix))]
fn owned_regular_file(path: &Path) -> bool {
    path.is_file()
}

pub(super) fn append_line(path: &Path, line: &str) -> bool {
    let shared_lock = telemetry_lock(false, Wait::Briefly);
    // A process that cannot reach the shared lock prunes the main log under the main
    // log's own lock alone, so every writer of the main log takes that one too
    let primary_lock =
        if path == primary_log_path() && (shared_lock.is_err() || fallback_log_path().is_some()) {
            primary_telemetry_lock(false, Wait::Briefly)
        } else {
            Err(Unlocked::Unreachable)
        };
    // With a lock that stays taken, write all the same: a stopped report must not stop every
    // command. One write appends the whole record, which at worst is lost if the log is moved
    // or shortened at that moment
    let taken = [&shared_lock, &primary_lock].map(|lock| matches!(lock, Err(Unlocked::Taken)));
    let (shared_lock, primary_lock) = (shared_lock.ok(), primary_lock.ok());
    if shared_lock.is_none() && primary_lock.is_none() && taken == [false; 2] {
        return false;
    }
    // Keep the JSON and its delimiter together even when writers use different locks.
    let mut record = String::with_capacity(line.len() + 1);
    record.push_str(line);
    record.push('\n');
    let Some(mut file) = open_log(path) else {
        return false;
    };
    if file.write_all(record.as_bytes()).is_err() {
        return false;
    }
    let limit = if fallback_log_path().is_none() {
        MAX_NAMED_LOG_BYTES
    } else if path == primary_log_path() && shared_lock.is_some() && primary_lock.is_some() {
        FILE_ON_WRITE_BYTES
    } else {
        // Filing needs both locks. Trying again on every command would only cost time
        MAX_UNFILED_BYTES
    };
    let oversized = file.metadata().is_ok_and(|meta| meta.len() > limit);
    drop((shared_lock, primary_lock));
    if oversized {
        maintain_logs(Wait::Briefly);
    }
    true
}

pub(super) struct TelemetryLock(File);

impl Drop for TelemetryLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        crate::sys::unlock_file(&self.0);
    }
}

/// Why a lock was not given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unlocked {
    /// Its folder is missing, belongs to someone else or cannot be written, as in a sandbox
    Unreachable,
    /// Another trm holds it
    Taken,
}

/// How long to wait for a lock that another trm holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Wait {
    /// For a command: [`COMMAND_WAIT`] in all, however many locks it asks for
    Briefly,
    /// For a report, whose figures must not miss records
    UntilFree,
}

/// Locks are held for milliseconds, unless the holder was stopped with Ctrl+Z.
const COMMAND_WAIT: Duration = Duration::from_millis(200);

fn telemetry_lock(shared: bool, wait: Wait) -> Result<TelemetryLock, Unlocked> {
    let Some(fallback) = fallback_log_path() else {
        return primary_telemetry_lock(shared, wait);
    };
    let dir = fallback.parent().ok_or(Unlocked::Unreachable)?;
    if !prepare_private_dir(dir) {
        return Err(Unlocked::Unreachable);
    }
    lock_file(dir.join(".telemetry.lock"), shared, wait)
}

/// For a report: every lock it can reach, or `None` without one.
fn report_lock() -> Option<TelemetryLock> {
    telemetry_lock(true, Wait::UntilFree)
        .or_else(|_| primary_telemetry_lock(true, Wait::UntilFree))
        .ok()
}

/// Both locks, to change what is filed.
fn filing_locks() -> Option<[TelemetryLock; 2]> {
    let shared = telemetry_lock(false, Wait::UntilFree).ok()?;
    Some([shared, primary_telemetry_lock(false, Wait::UntilFree).ok()?])
}

fn primary_telemetry_lock(shared: bool, wait: Wait) -> Result<TelemetryLock, Unlocked> {
    primary_telemetry_lock_for(&primary_log_path(), named_log().is_none(), shared, wait)
}

pub(super) fn primary_telemetry_lock_for(
    primary: &Path,
    private_default_dir: bool,
    shared: bool,
    wait: Wait,
) -> Result<TelemetryLock, Unlocked> {
    let parent = primary.parent().ok_or(Unlocked::Unreachable)?;
    let ready = if private_default_dir {
        prepare_private_dir(parent)
    } else {
        create_missing_dirs(parent).is_ok()
    };
    if !ready {
        return Err(Unlocked::Unreachable);
    }
    lock_file(parent.join(".events.lock"), shared, wait)
}

fn lock_file(path: PathBuf, shared: bool, wait: Wait) -> Result<TelemetryLock, Unlocked> {
    let file = if shared {
        open_log_readonly(&path).or_else(|| open_log(&path))
    } else {
        open_log(&path)
    };
    let file = file.ok_or(Unlocked::Unreachable)?;
    #[cfg(unix)]
    {
        static WAITING_SINCE: OnceLock<Instant> = OnceLock::new();
        loop {
            match crate::sys::lock_file(&file, shared, wait == Wait::UntilFree) {
                Ok(()) => break,
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if WAITING_SINCE.get_or_init(Instant::now).elapsed() >= COMMAND_WAIT {
                        return Err(Unlocked::Taken);
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => return Err(Unlocked::Unreachable),
            }
        }
    }
    Ok(TelemetryLock(file))
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub struct ReadEvent<'a> {
    pub path: &'a str,
    pub lang: &'a str,
    pub req_mode: &'a str,
    pub eff_mode: &'a str,
    pub range: Option<String>,
    pub total_lines: usize,
    pub raw_bytes: usize,
    pub out_bytes: usize,
    pub config: Option<&'a ConfigSnapshot>,
}

impl ReadEvent<'_> {
    pub fn log(self) {
        if records_nothing() {
            return;
        }
        let (provider, model) = detect_provider_and_model();
        let ev = Event {
            ts: now_secs(),
            cmd: "read".into(),
            agent: detect_agent(),
            session: detect_session(),
            provider,
            model,
            path: self.path.into(),
            fp: None,
            lang: self.lang.into(),
            req_mode: self.req_mode.into(),
            eff_mode: self.eff_mode.into(),
            range: self.range,
            total_lines: self.total_lines,
            raw_bytes: self.raw_bytes,
            out_bytes: self.out_bytes,
            raw_tokens: estimate_tokens_for_lang(self.raw_bytes, self.lang),
            out_tokens: estimate_tokens_for_lang(self.out_bytes, self.lang),
            map_output_tokens: None,
            search_tuning: 0,
            config_profile: self.config.and_then(|cfg| cfg.trial_profile("outline")),
            location: None,
        };

        append_event(&ev);
    }
}

fn write_private_new(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

pub struct SearchEvent<'a> {
    pub engine: &'a str,
    pub args: &'a [String],
    pub req_mode: &'a str,
    pub eff_mode: &'a str,
    pub total_lines: usize,
    pub raw_bytes: usize,
    pub out_bytes: usize,
    pub search_tuning: u8,
    pub config: Option<&'a ConfigSnapshot>,
    pub stdin_rows: Option<&'a [u8]>,
}

impl SearchEvent<'_> {
    pub fn log(self) {
        if records_nothing() {
            return;
        }
        let key = fingerprint_key();
        let cwd = env::current_dir().ok();
        let target = cwd.as_deref().and_then(|cwd| match self.engine {
            "rg" => rg_location(cwd, self.args),
            "grep" => grep_location(cwd, self.args),
            _ => None,
        });
        let search_tuning = if target.as_ref().is_some_and(|(_, single_file)| *single_file) {
            self.search_tuning | SEARCH_SINGLE_FILE
        } else {
            self.search_tuning
        };
        let location = target.map(|(label, _)| label);
        // grep streams directly to stdout on retries, so we cannot compare piped results.
        let key = key.filter(|_| self.engine != "grep" || location.as_deref() != Some("stdin"));
        // Until one cleanup of older search text has fully succeeded, every search retries.
        // The marker is separate from the key: an interrupted cleanup leaves it missing.
        // Named after the log: several custom logs may share one folder
        let mut marker = primary_log_path().into_os_string();
        marker.push(".search-text-removed");
        let marker = PathBuf::from(marker);
        if !marker.exists() && maintain_logs(Wait::Briefly) {
            let _ = write_private_new(&marker, b"");
        }
        // The search text is never written: the engine labels the event, and retries are
        // matched by a keyed hash that cannot be guessed against without the local key
        CommandEvent {
            cmd: "rg",
            path: self.engine,
            fp: key.zip(cwd).map(|(key, cwd)| {
                search_fingerprint(&key, &cwd, self.engine, self.args, self.stdin_rows)
            }),
            location,
            lang: "search",
            req_mode: self.req_mode,
            eff_mode: self.eff_mode,
            total_lines: self.total_lines,
            raw_bytes: self.raw_bytes,
            out_bytes: self.out_bytes,
        }
        .log_with_tuning(
            search_tuning,
            self.config
                .and_then(|cfg| cfg.trial_profile("search-limits")),
        );
    }
}

pub struct CommandEvent<'a> {
    pub cmd: &'a str,
    pub path: &'a str,
    pub fp: Option<String>,
    pub location: Option<String>,
    pub lang: &'a str,
    pub req_mode: &'a str,
    pub eff_mode: &'a str,
    pub total_lines: usize,
    pub raw_bytes: usize,
    pub out_bytes: usize,
}

impl CommandEvent<'_> {
    pub fn log(self) {
        self.log_with_tuning(0, None);
    }

    fn log_with_tuning(self, search_tuning: u8, config_profile: Option<String>) {
        if records_nothing() {
            return;
        }
        let (provider, model) = detect_provider_and_model();
        // Map output is orientation overhead and has no untrimmed baseline.
        let map_output_tokens =
            (self.cmd == "map").then(|| estimate_tokens_for_lang(self.out_bytes, self.lang));
        let out_bytes = if map_output_tokens.is_some() {
            0
        } else {
            self.out_bytes
        };
        let ev = Event {
            ts: now_secs(),
            cmd: self.cmd.into(),
            agent: detect_agent(),
            session: detect_session(),
            provider,
            model,
            path: self.path.into(),
            location: self.location,
            fp: self.fp,
            lang: self.lang.into(),
            req_mode: self.req_mode.into(),
            eff_mode: self.eff_mode.into(),
            range: None,
            total_lines: self.total_lines,
            raw_bytes: self.raw_bytes,
            out_bytes,
            raw_tokens: estimate_tokens_for_lang(self.raw_bytes, self.lang),
            out_tokens: estimate_tokens_for_lang(out_bytes, self.lang),
            map_output_tokens,
            search_tuning,
            config_profile,
        };

        append_event(&ev);
    }
}

fn append_event(ev: &Event) {
    let line = serialize_event(ev);
    let primary = primary_log_path();
    if !append_line(&primary, &line)
        && let Some(fb) = fallback_log_path()
    {
        let _ = append_line(&fb, &line);
    }
}
