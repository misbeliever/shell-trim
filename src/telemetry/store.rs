//! Recording events: the local logs, their locks, privacy and size limits.

use crate::config::{Config, ConfigSnapshot};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

// Independent facts needed by ripgrep tuning recommendations.
pub(crate) const RG_DEFAULT_LIMITS: u8 = 1;
// Bit 2 in older records said only that some default cap was hit.
pub(crate) const RG_TOTAL_CAP_HIT: u8 = 8;
pub(crate) const RG_PER_FILE_CAP_HIT: u8 = 16;
pub(crate) const SEARCH_SINGLE_FILE: u8 = 32;
pub(crate) const RG_AUTO_BLOCK_ELIGIBLE: u8 = 4;

#[derive(Debug, Clone)]
pub struct Event {
    pub ts: u64,
    pub cmd: String,
    pub agent: String,
    pub session: Option<String>,
    pub provider: String,
    pub model: String,
    pub path: String,
    pub location: Option<String>,
    pub fp: Option<String>,
    pub lang: String,
    pub req_mode: String,
    pub eff_mode: String,
    pub range: Option<String>,
    pub total_lines: usize,
    pub raw_bytes: usize,
    pub out_bytes: usize,
    pub raw_tokens: usize,
    pub out_tokens: usize,
    pub overlap_bytes: usize,
    pub map_output_tokens: Option<usize>,
    pub search_tuning: u8,
    pub config_profiles: Option<[String; 2]>,
}

pub(super) fn config_profile<'a>(
    cmd: &str,
    key: &str,
    profiles: Option<&'a [String; 2]>,
) -> Option<&'a str> {
    let index = match (cmd, key) {
        ("read", "outline") | ("rg", "search-limits") => 0,
        ("read", "delta" | "delta-ranges") | ("rg", "auto-block") => 1,
        _ => return None,
    };
    Some(&profiles?[index])
}

impl Event {
    pub(super) fn config_profile(&self, key: &str) -> Option<&str> {
        config_profile(&self.cmd, key, self.config_profiles.as_ref())
    }

    pub(super) fn model_key(&self) -> String {
        if self.provider == "unknown" && self.model == "unknown" {
            match self.agent.trim() {
                "" => "unknown".to_string(),
                agent => agent.to_string(),
            }
        } else if self.provider == "unknown" {
            self.model.clone()
        } else if self.model == "unknown" {
            format!("{}/unknown", self.provider)
        } else {
            format!("{}/{}", self.provider, self.model)
        }
    }

    /// Distinguishes explicit `--raw` from ranged slices (`slice`) and auto
    /// small/never-expand passthroughs (`pass`) for display and `by_mode` rollups.
    pub fn display_mode(&self) -> &str {
        // Exact native reads (including older cat records) have no line count.
        if self.eff_mode == "raw" {
            if self.range.is_some() {
                "slice"
            } else if self.req_mode == "raw" || (self.cmd == "read" && self.total_lines == 0) {
                "raw"
            } else {
                "pass"
            }
        } else {
            &self.eff_mode
        }
    }
}

/// Every local log copy as one text, after fallback logs are moved and old data pruned.
pub(super) fn read_all_logs() -> String {
    flush_fallback_into_primary();
    maintain_logs();
    let fallback_lock = telemetry_lock(true);
    let include_fallback = fallback_lock.is_some();
    // Archived logs can be read without the fallback lock. Exclude live
    // fallback files in that case so a concurrent migration cannot double-count.
    let lock = fallback_lock.or_else(|| primary_telemetry_lock(true));
    let primary = primary_log_path();
    let mut raw = read_log(&primary).unwrap_or_default();
    if let Some(dir) = fallback_log_path().and_then(|_| primary.parent()) {
        if lock.is_some() {
            raw.push_str(&read_migrated_logs(dir, migrated_log_paths_in(dir)));
        } else {
            raw.push_str(&read_migrated_logs_unlocked(dir, read_migrated_logs));
        }
    }
    if include_fallback {
        for path in [fallback_log_path(), legacy_fallback_log_path()]
            .into_iter()
            .flatten()
            .chain(claimed_fallback_paths())
        {
            if let Some(records) = read_log(&path) {
                raw.push_str(&records);
            }
        }
    }
    raw
}

/// Delete every local log copy and return the main log's path.
pub(super) fn reset_logs() -> Result<PathBuf, String> {
    let primary = primary_log_path();
    let Some(_lock) = telemetry_lock(false) else {
        return Err("could not lock telemetry logs for reset".into());
    };
    reset_telemetry_files(&primary, fallback_log_path().as_deref())?;
    Ok(primary)
}

/// Index of logged `trm` executions keyed by `(session_id, cmd)` -> sorted `(ts, identity)`
/// entries: the search fingerprint for `rg`, otherwise the logged path.
/// Used by `audit` to recognize pre-hook raw commands that `trm hook` rewrote at runtime.
pub(crate) fn load_session_cmd_timestamps()
-> std::collections::HashMap<(String, String), Vec<(u64, String)>> {
    let raw = read_all_logs();
    let mut index: std::collections::HashMap<(String, String), Vec<(u64, String)>> =
        std::collections::HashMap::new();
    for ev in raw.lines().filter_map(parse_event) {
        // A search is identified by its fingerprint; without one it matches no call
        let identity = if ev.cmd == "rg" { ev.fp } else { Some(ev.path) };
        if let (Some(sid), Some(identity)) = (ev.session, identity) {
            index
                .entry((sid, ev.cmd))
                .or_default()
                .push((ev.ts, identity));
        }
    }
    for v in index.values_mut() {
        v.sort_by_key(|(ts, _)| *ts);
    }
    index
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub(crate) fn detect_agent() -> String {
    if let Some(a) = non_empty_env("TRM_AGENT") {
        let lower = a.to_lowercase();
        return if lower == "antigravity" {
            "agy".into()
        } else {
            lower
        };
    }
    if non_empty_env("ANTIGRAVITY_AGENT").is_some()
        || non_empty_env("ANTIGRAVITY_CONVERSATION_ID").is_some()
    {
        return "agy".into();
    }
    if non_empty_env("CODEX_THREAD_ID").is_some()
        || non_empty_env("CODEX_SANDBOX").is_some()
        || non_empty_env("CODEX_CI").is_some()
        || non_empty_env("CODEX_CLI").is_some()
    {
        return "codex".into();
    }
    if non_empty_env("CLAUDECODE").is_some() || non_empty_env("CLAUDE_CODE_ENTRYPOINT").is_some() {
        return "claude".into();
    }
    if non_empty_env("COPILOT_CLI").is_some()
        || non_empty_env("GITHUB_COPILOT_CLI").is_some()
        || non_empty_env("COPILOT_SESSION_ID").is_some()
    {
        return "copilot".into();
    }
    if non_empty_env("PI_CODING_AGENT").is_some()
        || non_empty_env("PI_SESSION_ID").is_some()
        || non_empty_env("PI_AGENT_DIR").is_some()
    {
        return "pi".into();
    }
    if non_empty_env("CURSOR_AGENT").is_some() || non_empty_env("CURSOR_TRACE_ID").is_some() {
        return "cursor".into();
    }
    if non_empty_env("OPENCODE_SESSION_ID").is_some() {
        return "opencode".into();
    }
    if non_empty_env("AIDER_MODEL").is_some() {
        return "aider".into();
    }
    if let Some(tp) = non_empty_env("TERM_PROGRAM") {
        return tp.to_lowercase();
    }
    "shell".into()
}

pub(crate) fn detect_session() -> Option<String> {
    non_empty_env("TRM_SESSION")
        .or_else(|| non_empty_env("ANTIGRAVITY_CONVERSATION_ID"))
        .or_else(|| non_empty_env("CODEX_THREAD_ID"))
        .or_else(|| non_empty_env("CLAUDE_SESSION_ID"))
        .or_else(|| non_empty_env("CLAUDE_CODE_SESSION_ID"))
        .or_else(|| non_empty_env("COPILOT_SESSION_ID"))
        .or_else(|| non_empty_env("PI_SESSION_ID"))
        .or_else(|| non_empty_env("OPENCODE_SESSION_ID"))
}

fn detect_provider_and_model() -> (String, String) {
    let explicit_provider = non_empty_env("TRM_PROVIDER").map(|s| s.to_lowercase());
    if let Some(m) = non_empty_env("TRM_MODEL") {
        if let Some((p, rest)) = m.split_once('/') {
            return (
                explicit_provider.unwrap_or_else(|| p.to_lowercase()),
                rest.to_string(),
            );
        }
        let prov = explicit_provider.unwrap_or_else(|| infer_provider(&m));
        return (prov, m);
    }

    let candidates: &[(&str, &str)] = &[
        ("CODEX_MODEL", "openai"),
        ("OPENAI_MODEL", "openai"),
        ("ANTHROPIC_MODEL", "anthropic"),
        ("CLAUDE_MODEL", "anthropic"),
        ("GEMINI_MODEL", "google"),
        ("GOOGLE_MODEL", "google"),
        ("AIDER_MODEL", "unknown"),
        ("OLLAMA_MODEL", "ollama"),
    ];
    for &(var, default_prov) in candidates {
        if let Some(m) = non_empty_env(var) {
            if let Some((p, rest)) = m.split_once('/') {
                return (
                    explicit_provider.unwrap_or_else(|| p.to_lowercase()),
                    rest.to_string(),
                );
            }
            let prov = explicit_provider.unwrap_or_else(|| {
                if default_prov == "unknown" {
                    infer_provider(&m)
                } else {
                    default_prov.to_string()
                }
            });
            return (prov, m);
        }
    }

    (
        explicit_provider.unwrap_or_else(|| "unknown".into()),
        "unknown".into(),
    )
}

pub(super) fn infer_provider(model: &str) -> String {
    let low = model.to_lowercase();
    if low.contains("claude")
        || low.contains("sonnet")
        || low.contains("opus")
        || low.contains("haiku")
    {
        "anthropic".into()
    } else if low.starts_with("gpt")
        || low.starts_with("o1")
        || low.starts_with("o3")
        || low.starts_with("o4")
        || low.contains("codex")
    {
        "openai".into()
    } else if low.contains("gemini") {
        "google".into()
    } else if low.contains("kimi") {
        "moonshot".into()
    } else if low.contains("deepseek") {
        "deepseek".into()
    } else if low.contains("qwen") {
        "qwen".into()
    } else {
        "unknown".into()
    }
}

pub(super) fn primary_log_path() -> PathBuf {
    if let Ok(p) = env::var("TRM_LOG_PATH") {
        return PathBuf::from(p);
    }
    if let Some(dir) = env::var_os("TRM_TELEMETRY_DIR") {
        return PathBuf::from(dir).join("primary/events.jsonl");
    }
    Config::home_dir()
        .join(".local")
        .join("share")
        .join("trm")
        .join("events.jsonl")
}

fn fallback_log_path() -> Option<PathBuf> {
    if env::var("TRM_LOG_PATH").is_ok() {
        return None;
    }
    if let Some(dir) = env::var_os("TRM_TELEMETRY_DIR") {
        return Some(PathBuf::from(dir).join("fallback/events.jsonl"));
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
    if env::var("TRM_LOG_PATH").is_ok() || env::var_os("TRM_TELEMETRY_DIR").is_some() {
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
    migrated_log_paths_for(
        primary_log_path().parent(),
        env::var("TRM_LOG_PATH").is_err(),
    )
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
    if env::var("TRM_LOG_PATH").is_err()
        && path == primary_log_path()
        && let Some(default_dir) = path.parent()
    {
        return prepare_private_dir(default_dir);
    }
    if fallback_log_path().as_deref() == Some(path) {
        return path.parent().is_some_and(prepare_private_dir);
    }
    if env::var("TRM_LOG_PATH").is_ok()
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
        options
            .mode(0o600)
            .custom_flags(if cfg!(target_os = "macos") {
                0x100
            } else {
                0x20000
            });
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
        options.custom_flags(if cfg!(target_os = "macos") {
            0x100 | 0x4
        } else {
            0x20000 | 0x800
        });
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
    let mut content = String::new();
    file.read_to_string(&mut content).ok()?;
    Some(content)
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
    let lock = if path == primary_log_path() {
        telemetry_lock(false).or_else(|| primary_telemetry_lock(false))
    } else {
        telemetry_lock(false)
    };
    let Some(_lock) = lock else {
        return false;
    };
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
    let oversized = file
        .metadata()
        .is_ok_and(|meta| meta.len() > MAX_LOG_BYTES as u64);
    drop(_lock);
    if oversized {
        maintain_logs();
    }
    true
}

pub(super) fn move_fallback(fallback: &Path, dir: &Path) -> bool {
    if !owned_regular_file(fallback) {
        return false;
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let migrated = dir.join(format!(
        "events.migrated-{}-{nonce}.jsonl",
        std::process::id()
    ));
    if fs::rename(fallback, &migrated).is_err() {
        return false;
    }
    if !owned_regular_file(&migrated) {
        let _ = fs::rename(&migrated, fallback);
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::set_permissions(&migrated, fs::Permissions::from_mode(0o600)).is_err() {
            let _ = fs::rename(&migrated, fallback);
            return false;
        }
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

fn telemetry_lock(shared: bool) -> Option<TelemetryLock> {
    let primary = primary_log_path();
    let Some(fallback) = fallback_log_path() else {
        return primary_telemetry_lock_for(&primary, env::var("TRM_LOG_PATH").is_err(), shared);
    };
    let dir = fallback.parent()?;
    if !prepare_private_dir(dir) {
        return None;
    }
    lock_file(dir.join(".telemetry.lock"), shared)
}

fn primary_telemetry_lock(shared: bool) -> Option<TelemetryLock> {
    let primary = primary_log_path();
    primary_telemetry_lock_for(&primary, env::var("TRM_LOG_PATH").is_err(), shared)
}

pub(super) fn primary_telemetry_lock_for(
    primary: &Path,
    private_default_dir: bool,
    shared: bool,
) -> Option<TelemetryLock> {
    let parent = primary.parent()?;
    let ready = if private_default_dir {
        prepare_private_dir(parent)
    } else {
        create_missing_dirs(parent).is_ok()
    };
    if !ready {
        return None;
    }
    lock_file(parent.join(".events.lock"), shared)
}

fn lock_file(path: PathBuf, shared: bool) -> Option<TelemetryLock> {
    let file = if shared {
        open_log_readonly(&path).or_else(|| open_log(&path))?
    } else {
        open_log(&path)?
    };
    #[cfg(unix)]
    if !crate::sys::lock_file(&file, shared) {
        return None;
    }
    Some(TelemetryLock(file))
}

/// Move fallback logs into separate permanent files. Readers use the same lock,
/// so each event is visible in exactly one location throughout the move.
fn flush_fallback_into_primary() {
    let Some(_) = fallback_log_path() else {
        return;
    };
    let primary = primary_log_path();
    let Some(_lock) = telemetry_lock(false) else {
        return;
    };
    if !prepare_log_path(&primary) {
        return;
    }
    let Some(dir) = primary.parent() else { return };
    for fallback in [fallback_log_path(), legacy_fallback_log_path()] {
        let Some(fallback) = fallback else { continue };
        // Legacy paths are verified before and after the rename; EXDEV leaves source intact.
        move_fallback(&fallback, dir);
    }
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Empirical bytes-per-token factor scaled by 10 for integer fixed-point math.
pub fn bytes_per_token_x10(lang: &str) -> usize {
    match lang {
        "json" => 32,
        "yaml" | "toml" | "sql" => 35,
        "git" | "search" | "fs" | "cargo" | "swiftc" => 37,
        "swift" | "rust" | "ts" | "js" | "go" | "c-like" | "python" | "shell" => 38,
        "markdown" | "text" => 42,
        _ => 40,
    }
}

pub fn estimate_tokens_for_lang(bytes: usize, lang: &str) -> usize {
    if bytes == 0 {
        return 0;
    }
    (bytes * 10).div_ceil(bytes_per_token_x10(lang))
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
    pub overlap_bytes: usize,
    pub config: Option<&'a ConfigSnapshot>,
}

impl ReadEvent<'_> {
    pub fn log(self) {
        if env::var("TRM_NO_TELEMETRY").as_deref() == Ok("1") {
            return;
        }
        let (provider, model) = detect_provider_and_model();
        let delta_key = if self.range.is_some() {
            "delta-ranges"
        } else {
            "delta"
        };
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
            overlap_bytes: self.overlap_bytes,
            map_output_tokens: None,
            search_tuning: 0,
            config_profiles: self
                .config
                .and_then(|cfg| cfg.trial_profiles(["outline", delta_key])),
            location: None,
        };

        append_event(&ev);
    }
}

// NUL separates cwd, program, and argv without ambiguity. OS paths and argv cannot contain it.
pub fn command_fingerprint(program: &str, args: &[String]) -> Option<String> {
    let cwd = env::current_dir().ok()?;
    let cwd = fs::canonicalize(&cwd).unwrap_or(cwd);
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for part in [cwd.as_os_str().as_encoded_bytes(), program.as_bytes()]
        .into_iter()
        .chain(args.iter().map(|arg| arg.as_bytes()))
    {
        for byte in part.iter().copied().chain([0]) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    Some(format!("{hash:016x}"))
}

fn search_fingerprint(
    key: &[u8; 16],
    cwd: &Path,
    engine: &str,
    args: &[String],
    stdin_rows: Option<&[u8]>,
) -> String {
    use std::hash::Hasher;

    // SipHash is a keyed hash; std offers no other way to choose the key
    #[allow(deprecated)]
    let mut hash = {
        let half = |at: usize| u64::from_le_bytes(key[at..at + 8].try_into().unwrap_or_default());
        std::hash::SipHasher::new_with_keys(half(0), half(8))
    };
    let cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    for part in [cwd.as_os_str().as_encoded_bytes(), engine.as_bytes()]
        .into_iter()
        .chain(args.iter().map(|arg| arg.as_bytes()))
    {
        hash.write(part);
        hash.write_u8(0);
    }
    if let Some(rows) = stdin_rows {
        // A separate domain from ordinary command arguments, which end in NUL.
        hash.write(rows);
        hash.write_u8(1);
    }
    format!("{:016x}", hash.finish())
}

/// The fingerprint a search run in `cwd` would have been logged with. Never creates
/// the key.
pub(crate) fn logged_search_fingerprint(
    cwd: &Path,
    engine: &str,
    args: &[String],
) -> Option<String> {
    Some(search_fingerprint(
        &read_fingerprint_key()?,
        cwd,
        engine,
        args,
        None,
    ))
}

fn fingerprint_key_paths() -> Vec<PathBuf> {
    [Some(primary_log_path()), fallback_log_path()]
        .into_iter()
        .flatten()
        .map(|log| log.with_file_name("fingerprint.key"))
        .collect()
}

fn read_key_file(path: &Path) -> Option<[u8; 16]> {
    let mut bytes = Vec::new();
    open_log_readonly(path)?.read_to_end(&mut bytes).ok()?;
    bytes.try_into().ok()
}

fn read_fingerprint_key() -> Option<[u8; 16]> {
    fingerprint_key_paths()
        .iter()
        .find_map(|path| read_key_file(path))
}

/// This user's random key beside the log, created on first use.
/// A sandbox that cannot write there uses the fallback directory.
fn fingerprint_key() -> Option<[u8; 16]> {
    if let Some(key) = read_fingerprint_key() {
        return Some(key);
    }
    let mut key = [0u8; 16];
    File::open("/dev/urandom").ok()?.read_exact(&mut key).ok()?;
    fingerprint_key_paths().iter().find_map(|path| {
        let ready = if env::var("TRM_LOG_PATH").is_ok() {
            create_missing_dirs(path.parent()?).is_ok()
        } else {
            prepare_private_dir(path.parent()?)
        };
        if !ready {
            return None;
        }
        // Linking a finished file is atomic and never replaces another process's key
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        if write_private_new(&temp, &key).is_ok() {
            let _ = fs::hard_link(&temp, path);
        }
        let _ = fs::remove_file(&temp);
        read_key_file(path)
    })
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

/// All local logs together stay under this size; the oldest records go first.
const MAX_LOG_BYTES: usize = 10 * 1024 * 1024;
const COMPACTION_PENDING: &str = ".events-compaction.pending";
const COMPACTION_STAGE: &str = ".events-compaction.tmp";
const COMPACTION_HEADER: &str = "# trm compacted sources:";
const COMPACTION_THRESHOLD: usize = 32;

fn read_migrated_logs_unlocked(
    dir: &Path,
    mut read: impl FnMut(&Path, Vec<PathBuf>) -> String,
) -> String {
    let layout = || {
        let pending = fs::symlink_metadata(dir.join(COMPACTION_PENDING)).is_ok();
        let mut paths = migrated_log_paths_in(dir);
        paths.sort_unstable();
        (pending, paths)
    };
    let mut before = layout();
    // Sandboxed readers can lack both locks. Keep the existing best-effort
    // behavior if the layout continues to change after bounded retries.
    for _ in 0..2 {
        let records = read(dir, before.1.clone());
        let after = layout();
        if before == after {
            return records;
        }
        before = after;
    }
    read(dir, before.1)
}

fn read_migrated_logs(dir: &Path, paths: Vec<PathBuf>) -> String {
    let pending = read_pending_compaction(dir);
    let mut records: String = paths
        .into_iter()
        .filter(|path| {
            pending
                .as_ref()
                .is_none_or(|(sources, _)| !sources.contains(path))
        })
        .filter_map(|path| {
            let mut records = read_log(&path)?;
            if records.starts_with(COMPACTION_HEADER) {
                let end = records.find('\n')?;
                records.drain(..=end);
            }
            Some(records)
        })
        .collect();
    if let Some((_, pending_records)) = pending {
        records.push_str(&pending_records);
    }
    records
}

fn read_pending_compaction(dir: &Path) -> Option<(std::collections::BTreeSet<PathBuf>, String)> {
    let text = read_log(&dir.join(COMPACTION_PENDING))?;
    let (header, records) = text.split_once('\n')?;
    let mut sources = std::collections::BTreeSet::new();
    for name in header.strip_prefix(COMPACTION_HEADER)?.split(' ') {
        if !name.starts_with("events.migrated-")
            || !name.ends_with(".jsonl")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        {
            return None;
        }
        sources.insert(dir.join(name));
    }
    Some((sources, records.to_owned()))
}

/// Both telemetry locks must be held. Publishing the pending file makes it the
/// sole readable copy of its listed sources, even if cleanup is interrupted.
fn compact_migrated_logs(dir: &Path) -> bool {
    let pending = dir.join(COMPACTION_PENDING);
    let stage = dir.join(COMPACTION_STAGE);
    let sources = match fs::symlink_metadata(&pending) {
        Ok(_) => match read_pending_compaction(dir) {
            Some((sources, _)) => sources,
            None => return false,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let paths = migrated_log_paths_in(dir);
            if paths.len() < COMPACTION_THRESHOLD {
                return true;
            }
            let mut names = Vec::new();
            let mut sources = std::collections::BTreeSet::new();
            let mut records = String::new();
            for path in &paths {
                let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                    continue;
                };
                if !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
                {
                    continue;
                }
                let Some(text) = read_log(path) else {
                    continue;
                };
                names.push(name);
                sources.insert(path.clone());
                for line in text
                    .lines()
                    .filter(|line| !line.starts_with(COMPACTION_HEADER))
                {
                    records.push_str(line);
                    records.push('\n');
                }
            }
            if names.len() < COMPACTION_THRESHOLD {
                return true;
            }
            let contents = format!("{COMPACTION_HEADER}{}\n{records}", names.join(" "));
            if remove_if_present(&stage).is_err()
                || write_private_new(&stage, contents.as_bytes()).is_err()
                || fs::rename(&stage, &pending).is_err()
            {
                return false;
            }
            sources
        }
        Err(_) => return false,
    };
    let Ok(directory) = File::open(dir) else {
        return false;
    };
    // Make the complete pending copy durable before removing any originals.
    if directory.sync_all().is_err() {
        return false;
    }
    for source in sources {
        if remove_if_present(&source).is_err() {
            return false;
        }
    }
    // Choose a fresh name so an unreadable older archive stays untouched.
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let archive = dir.join(format!(
        "events.migrated-compact-{}-{nonce}.jsonl",
        std::process::id()
    ));
    directory.sync_all().is_ok()
        && fs::symlink_metadata(&archive).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        && fs::rename(pending, archive).is_ok()
        && directory.sync_all().is_ok()
}

/// Remove stored search text and enforce the size limit across every log copy.
/// `true` only if every existing copy was reached and is now clean.
fn maintain_logs() -> bool {
    // The same locks writers use. Without a fallback both names are one file.
    let shared_lock = telemetry_lock(false);
    let primary_lock = fallback_log_path()
        .is_some()
        .then(|| primary_telemetry_lock(false))
        .flatten();
    if shared_lock.is_none() && primary_lock.is_none() {
        return false;
    }
    let all_locked =
        shared_lock.is_some() && (fallback_log_path().is_none() || primary_lock.is_some());
    // A folder that cannot be listed may hide older copies
    let listed = [Some(primary_log_path()), fallback_log_path()]
        .into_iter()
        .flatten()
        .filter_map(|log| log.parent().map(Path::to_path_buf))
        .all(|dir| match fs::read_dir(dir) {
            Ok(_) => true,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        });
    let mut paths = vec![primary_log_path()];
    if fallback_log_path().is_some()
        && let Some(dir) = paths[0].parent()
        && fs::symlink_metadata(dir.join(COMPACTION_PENDING)).is_ok()
        && (!all_locked || !compact_migrated_logs(dir))
    {
        return false;
    }
    paths.extend(migrated_log_paths());
    if shared_lock.is_some() {
        paths.extend(
            [fallback_log_path(), legacy_fallback_log_path()]
                .into_iter()
                .flatten(),
        );
        paths.extend(claimed_fallback_paths());
    }
    let pruned = prune_logs(&paths, MAX_LOG_BYTES);
    let clean = all_locked && listed && pruned;
    if all_locked
        && listed
        && fallback_log_path().is_some()
        && let Some(dir) = paths[0].parent()
    {
        compact_migrated_logs(dir);
    }
    clean
}

/// A record without its search text; `None` drops a record that cannot be cleaned.
fn without_search_text(line: &str) -> Option<String> {
    if line.starts_with(COMPACTION_HEADER) {
        return None;
    }
    if !line.contains("\"path\":\"rg:") {
        return Some(line.to_string());
    }
    let event = parse_event(line)?;
    Some(if event.cmd == "rg" {
        serialize_event(&event) // parsing already removed the text
    } else {
        line.to_string()
    })
}

/// Above `limit` bytes in total, keeps the newest records up to four fifths of it, so
/// that not every later append rewrites the logs. `false` if any existing log could
/// not be read or rewritten.
pub(super) fn prune_logs(paths: &[PathBuf], limit: usize) -> bool {
    let mut complete = true;
    let mut logs = Vec::new();
    for path in paths {
        let mut bytes = Vec::new();
        match fs::symlink_metadata(path) {
            Err(e) => {
                complete &= e.kind() == std::io::ErrorKind::NotFound;
                continue;
            }
            // A link or another user's file is not a log trm writes
            Ok(_) if !owned_regular_file(path) => continue,
            Ok(_) => {}
        }
        if !open_log_readonly(path).is_some_and(|mut file| file.read_to_end(&mut bytes).is_ok()) {
            complete = false;
            continue;
        }
        let lines: Vec<String> = String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(without_search_text)
            .collect();
        logs.push((path, bytes, lines));
    }

    let total: usize = logs.iter().flat_map(|l| &l.2).map(|l| l.len() + 1).sum();
    if total > limit {
        let mut newest: Vec<(u64, usize, usize)> = Vec::new();
        for (file, (_, _, lines)) in logs.iter().enumerate() {
            for (at, line) in lines.iter().enumerate() {
                let ts = parse_event(line).map_or(0, |e| e.ts);
                newest.push((ts, file, at));
            }
        }
        newest.sort_by(|a, b| b.cmp(a));
        let mut budget = limit / 5 * 4;
        let mut keep: Vec<Vec<bool>> = logs.iter().map(|l| vec![false; l.2.len()]).collect();
        for (_, file, at) in newest {
            let size = logs[file].2[at].len() + 1;
            if size > budget {
                break;
            }
            budget -= size;
            keep[file][at] = true;
        }
        for (log, keep) in logs.iter_mut().zip(keep) {
            let mut keep = keep.into_iter();
            log.2.retain(|_| keep.next() == Some(true));
        }
    }

    for (path, original, lines) in logs {
        let mut contents = lines.join("\n");
        if !contents.is_empty() {
            contents.push('\n');
        }
        if contents.as_bytes() == original {
            continue;
        }
        if contents.is_empty() {
            complete &= fs::remove_file(path).is_ok();
            continue;
        }
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        if write_private_new(&temp, contents.as_bytes()).is_err()
            || fs::rename(&temp, path).is_err()
        {
            let _ = fs::remove_file(&temp);
            complete = false;
        }
    }
    complete
}

/// Only record paths from search forms whose operands we can identify.
fn rg_location(cwd: &Path, args: &[String]) -> Option<(String, bool)> {
    let mut args = args.iter().map(String::as_str);
    let mut explicit_pattern = false;
    let mut positional = Vec::new();
    while let Some(arg) = args.next() {
        match arg {
            "--" => {
                positional.extend(args);
                break;
            }
            "-e" | "--regexp" => {
                args.next()?;
                explicit_pattern = true;
            }
            arg if arg.starts_with("--regexp=") => explicit_pattern = true,
            "-g" | "--glob" | "-t" | "--type" | "-T" | "--type-not" | "-A" | "-B" | "-C"
            | "--after-context" | "--before-context" | "--context" => {
                args.next()?;
            }
            "-n"
            | "--line-number"
            | "-i"
            | "--ignore-case"
            | "-F"
            | "--fixed-strings"
            | "-S"
            | "--smart-case"
            | "-w"
            | "--word-regexp"
            | "-U"
            | "--multiline"
            | "--hidden"
            | "--no-ignore"
            | "-l"
            | "--files-with-matches"
            | "-c"
            | "--count" => {}
            arg if arg.starts_with('-') && arg != "-" => return None,
            _ => positional.push(arg),
        }
    }
    let paths = positional.get(usize::from(!explicit_pattern)..)?;
    search_path_label(cwd, paths)
}

fn grep_location(cwd: &Path, args: &[String]) -> Option<(String, bool)> {
    let mut args = args.iter().map(String::as_str);
    let mut explicit_pattern = false;
    let mut recursive = false;
    let mut positional = Vec::new();
    while let Some(arg) = args.next() {
        // Native grep can stop interpreting flags at the first operand.
        if !positional.is_empty() && arg.starts_with('-') && arg != "-" {
            return None;
        }
        match arg {
            "--" => {
                positional.extend(args);
                break;
            }
            "--regexp" | "--file" => {
                args.next()?;
                explicit_pattern = true;
            }
            arg if arg.starts_with("--regexp=") || arg.starts_with("--file=") => {
                explicit_pattern = true;
            }
            "--include" | "--exclude" | "--exclude-dir" => {
                args.next()?;
            }
            arg if ["--include=", "--exclude=", "--exclude-dir="]
                .iter()
                .any(|prefix| arg.starts_with(prefix)) => {}
            "--recursive" => recursive = true,
            "--line-number" | "--ignore-case" | "--fixed-strings" | "--extended-regexp"
            | "--invert-match" | "--color=never" => {}
            arg if arg.starts_with('-') && arg != "-" => {
                for (offset, flag) in arg[1..].char_indices() {
                    recursive |= matches!(flag, 'r' | 'R');
                    if "efABCm".contains(flag) {
                        if offset + 2 == arg.len() {
                            args.next()?;
                        }
                        explicit_pattern |= matches!(flag, 'e' | 'f');
                        break;
                    }
                    if !"rRniwxEFHhIsvclLoqsa".contains(flag) {
                        return None;
                    }
                }
            }
            _ => positional.push(arg),
        }
    }
    let paths = positional.get(usize::from(!explicit_pattern)..)?;
    if (paths.is_empty() && !recursive) || paths.contains(&"-") {
        return Some(("stdin".into(), false));
    }
    search_path_label(cwd, paths)
}

fn search_path_label(cwd: &Path, paths: &[&str]) -> Option<(String, bool)> {
    let first = *paths.first()?;
    let (path, single_file) = if first == "-" {
        ("stdin".to_string(), false)
    } else {
        let path = cwd.join(first).canonicalize().ok()?;
        let single_file = paths.len() == 1 && path.is_file();
        (path.to_str()?.to_owned(), single_file)
    };
    let label = if paths.len() > 1 {
        format!("{path} +{} paths", paths.len() - 1)
    } else {
        path
    };
    Some((label, single_file))
}

pub(crate) fn command_location(cmd: &str, args: &[String]) -> Option<String> {
    if env::var("TRM_NO_TELEMETRY").as_deref() == Ok("1") {
        return None;
    }
    let cwd = match cmd {
        "git" | "cargo" => env::current_dir().ok()?,
        _ => return None,
    };
    let path = if cmd == "git" {
        if env::var_os("GIT_DIR").is_some() || env::var_os("GIT_WORK_TREE").is_some() {
            return None;
        }
        let mut dir = cwd;
        let (prefix, _) = args.split_at(crate::git_cmd::chdir_prefix_len(args));
        for pair in prefix.as_chunks::<2>().0 {
            if !pair[1].is_empty() {
                dir = dir.join(&pair[1]).canonicalize().ok()?;
            }
        }
        dir.ancestors()
            .find(|dir| dir.join(".git").exists())
            .unwrap_or(&dir)
            .to_path_buf()
    } else {
        let mut args = args
            .iter()
            .map(String::as_str)
            .take_while(|arg| *arg != "--");
        let manifest = args.find_map(|arg| {
            if arg == "--manifest-path" {
                Some(None)
            } else {
                arg.strip_prefix("--manifest-path=").map(Some)
            }
        });
        if let Some(manifest) = manifest {
            let path = cwd.join(manifest.or_else(|| args.next())?);
            if !path.is_file() {
                return None;
            }
            path.parent()?.canonicalize().ok()?
        } else {
            cwd.ancestors()
                .find(|dir| dir.join("Cargo.toml").is_file())
                .unwrap_or(&cwd)
                .to_path_buf()
        }
    };
    Some(path.to_str()?.to_string())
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
        if env::var("TRM_NO_TELEMETRY").as_deref() == Ok("1") {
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
        if !marker.exists() && maintain_logs() {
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
                .and_then(|cfg| cfg.trial_profiles(["search-limits", "auto-block"])),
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

    fn log_with_tuning(self, search_tuning: u8, config_profiles: Option<[String; 2]>) {
        if env::var("TRM_NO_TELEMETRY").as_deref() == Ok("1") {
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
            overlap_bytes: 0,
            map_output_tokens,
            search_tuning,
            config_profiles,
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

pub(super) fn reset_telemetry_files(primary: &Path, fallback: Option<&Path>) -> Result<(), String> {
    remove_if_present(primary)?;
    if fallback.is_none() {
        return Ok(());
    }
    if !env::var("TRM_LOG_PATH").is_ok()
        && let Some(dir) = primary.parent()
    {
        match fs::read_dir(dir) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry
                        .map_err(|e| format!("could not list telemetry logs: {e}"))?
                        .path();
                    if path.file_name().is_some_and(|name| {
                        name.to_string_lossy().starts_with("events.migrated-")
                            && name.to_string_lossy().ends_with(".jsonl")
                    }) {
                        remove_if_present(&path)?;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("could not list telemetry logs: {e}")),
        }
        remove_if_present(&dir.join(COMPACTION_PENDING))?;
        remove_if_present(&dir.join(COMPACTION_STAGE))?;
    }
    remove_if_present(fallback.unwrap())?;
    if let Some(legacy) = legacy_fallback_log_path() {
        remove_if_present(&legacy)?;
    }
    for claimed in claimed_fallback_paths() {
        if owned_regular_file(&claimed) {
            remove_if_present(&claimed)?;
        }
    }
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(_) => fs::remove_file(path)
            .map_err(|e| format!("could not remove telemetry log {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "could not inspect telemetry log {}: {e}",
            path.display()
        )),
    }
}

pub(super) fn serialize_event(e: &Event) -> String {
    let jstr = crate::json::json_string;
    let range_json = match &e.range {
        Some(r) => jstr(r),
        None => "null".to_string(),
    };
    let session_json = match &e.session {
        Some(s) => jstr(s),
        None => "null".to_string(),
    };
    let fp_json = e.fp.as_deref().map_or_else(|| "null".to_string(), jstr);
    let total_lines_json = if e.total_lines == 0 {
        "null".to_string()
    } else {
        e.total_lines.to_string()
    };
    let location_json = e
        .location
        .as_deref()
        .map_or_else(String::new, |path| format!(",\"location\":{}", jstr(path)));
    let overlap_json = if e.overlap_bytes > 0 {
        format!(",\"overlap_bytes\":{}", e.overlap_bytes)
    } else {
        String::new()
    };
    let map_cost_json = e.map_output_tokens.map_or_else(String::new, |tokens| {
        format!(",\"map_output_tokens\":{tokens}")
    });
    let search_tuning_json = if e.search_tuning == 0 {
        String::new()
    } else {
        format!(",\"search_tuning\":{}", e.search_tuning)
    };
    let config_profiles_json = e
        .config_profiles
        .as_ref()
        .map_or_else(String::new, |[first, second]| {
            format!(",\"config_profiles\":[{},{}]", jstr(first), jstr(second))
        });
    format!(
        "{{\"ts\":{},\"cmd\":{},\"agent\":{},\"session\":{},\"provider\":{},\"model\":{},\"path\":{},\"fp\":{fp_json},\"lang\":{},\"req_mode\":{},\"eff_mode\":{},\"range\":{},\"total_lines\":{},\"raw_bytes\":{},\"out_bytes\":{},\"raw_tokens\":{},\"out_tokens\":{}{overlap_json}{map_cost_json}{location_json}{search_tuning_json}{config_profiles_json}}}",
        e.ts,
        jstr(&e.cmd),
        jstr(&e.agent),
        session_json,
        jstr(&e.provider),
        jstr(&e.model),
        jstr(&e.path),
        jstr(&e.lang),
        jstr(&e.req_mode),
        jstr(&e.eff_mode),
        range_json,
        total_lines_json,
        e.raw_bytes,
        e.out_bytes,
        e.raw_tokens,
        e.out_tokens
    )
}

pub(super) fn parse_event(line: &str) -> Option<Event> {
    use crate::json::{JsonParser, JsonValue};
    let obj = JsonParser::parse(line.trim()).ok()?;
    let mut event = Event {
        ts: obj.get("ts").and_then(JsonValue::as_u64)?,
        cmd: obj.get("cmd").and_then(JsonValue::as_str)?.to_string(),
        agent: match obj
            .get("agent")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
        {
            "antigravity" => "agy".to_string(),
            other => other.to_string(),
        },
        session: obj
            .get("session")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        provider: obj
            .get("provider")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
            .to_string(),
        model: obj
            .get("model")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
            .to_string(),
        path: obj.get("path").and_then(JsonValue::as_str)?.to_string(),
        location: obj
            .get("location")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        fp: obj
            .get("fp")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        lang: obj.get("lang").and_then(JsonValue::as_str)?.to_string(),
        req_mode: obj.get("req_mode").and_then(JsonValue::as_str)?.to_string(),
        eff_mode: obj.get("eff_mode").and_then(JsonValue::as_str)?.to_string(),
        range: obj
            .get("range")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        total_lines: obj
            .get("total_lines")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0) as usize,
        raw_bytes: obj.get("raw_bytes").and_then(JsonValue::as_u64)? as usize,
        out_bytes: obj.get("out_bytes").and_then(JsonValue::as_u64)? as usize,
        raw_tokens: obj.get("raw_tokens").and_then(JsonValue::as_u64)? as usize,
        out_tokens: obj.get("out_tokens").and_then(JsonValue::as_u64)? as usize,
        config_profiles: obj
            .get("config_profiles")
            .and_then(JsonValue::as_array)
            .and_then(|values| {
                let [first, second] = values else { return None };
                Some([first.as_str()?.into(), second.as_str()?.into()])
            }),
        search_tuning: obj
            .get("search_tuning")
            .and_then(JsonValue::as_u64)
            .and_then(|flags| u8::try_from(flags).ok())
            .unwrap_or_default(),
        overlap_bytes: obj
            .get("overlap_bytes")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize,
        map_output_tokens: obj
            .get("map_output_tokens")
            .and_then(JsonValue::as_u64)
            .and_then(|tokens| usize::try_from(tokens).ok()),
    };
    // `status` and `log` never captured the full output: older versions guessed its
    // size, so such savings are dropped while the use still counts
    if event.cmd == "git" && matches!(event.path.as_str(), "git:status" | "git:log") {
        event.raw_bytes = event.out_bytes;
        event.raw_tokens = event.out_tokens;
    }
    // Older versions stored `rg:<pattern>` and an unkeyed fingerprint of it
    if event.cmd == "rg" && event.path.starts_with("rg:") {
        event.path = "rg".to_string();
        event.fp = None;
    }
    Some(event)
}

#[cfg(unix)]
#[cfg(test)]
mod compaction_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn compaction_preserves_records_and_resumes_after_partial_cleanup() {
        let dir = env::temp_dir().join(format!("trm_compaction_test_{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let mut expected = Vec::new();
        for i in 0..COMPACTION_THRESHOLD {
            let record = format!(r#"{{"ts":{i},"cmd":"read"}}"#);
            write_private_new(
                &dir.join(format!("events.migrated-{i}.jsonl")),
                record.as_bytes(),
            )
            .unwrap();
            expected.push(record);
        }
        write_private_new(&dir.join(COMPACTION_STAGE), b"interrupted staging write").unwrap();
        let mut reads = 0;
        let raw = read_migrated_logs_unlocked(&dir, |dir, paths| {
            reads += 1;
            if reads == 1 {
                assert!(compact_migrated_logs(dir));
            }
            read_migrated_logs(dir, paths)
        });
        assert_eq!(reads, 2);
        let archives = migrated_log_paths_in(&dir);
        assert_eq!(archives.len(), 1);
        let archive = &archives[0];
        let archive_name = archive.file_name().unwrap().to_str().unwrap();
        let mut actual: Vec<_> = raw.lines().map(str::to_owned).collect();
        actual.sort();
        expected.sort();
        assert_eq!(actual, expected);
        assert_eq!(
            fs::metadata(archive).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(compact_migrated_logs(&dir));

        let old_archive = read_migrated_logs(&dir, migrated_log_paths_in(&dir));
        let remaining = "events.migrated-remaining.jsonl";
        let removed = "events.migrated-removed.jsonl";
        let later = "events.migrated-later.jsonl";
        let remaining_record = "{\"ts\":100,\"cmd\":\"read\"}\n";
        let removed_record = "{\"ts\":101,\"cmd\":\"read\"}\n";
        let later_record = "{\"ts\":102,\"cmd\":\"read\"}\n";
        write_private_new(&dir.join(remaining), remaining_record.as_bytes()).unwrap();
        write_private_new(&dir.join(later), later_record.as_bytes()).unwrap();
        // The pending bundle was published and one source removed before interruption.
        let pending = format!(
            "{COMPACTION_HEADER}{archive_name} {remaining} {removed}\n{old_archive}{remaining_record}{removed_record}"
        );
        write_private_new(&dir.join(COMPACTION_PENDING), pending.as_bytes()).unwrap();
        let before = read_migrated_logs(&dir, migrated_log_paths_in(&dir));
        assert_eq!(
            before,
            format!("{later_record}{old_archive}{remaining_record}{removed_record}")
        );
        assert!(compact_migrated_logs(&dir));
        assert!(!archive.exists());
        assert!(!dir.join(remaining).exists());
        assert!(!dir.join(COMPACTION_PENDING).exists());
        let after = read_migrated_logs(&dir, migrated_log_paths_in(&dir));
        let sorted = |text: &str| {
            let mut lines: Vec<_> = text.lines().map(str::to_owned).collect();
            lines.sort();
            lines
        };
        assert_eq!(sorted(&before), sorted(&after));
        fs::remove_dir_all(&dir).unwrap();
    }
}
