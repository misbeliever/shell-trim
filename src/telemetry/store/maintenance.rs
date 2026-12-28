//! Collect fallback logs, remove old search text, and limit logs that cannot be filed.

use super::super::stats::model_cache_path;
use super::{
    Unlocked, Wait, claimed_fallback_paths, fallback_log_path, filing_locks, history,
    legacy_fallback_log_path, migrated_log_paths, named_log, open_log_readonly, owned_regular_file,
    parse_event, primary_log_path, primary_telemetry_lock, read_log, serialize_event,
    telemetry_lock, write_private_new,
};
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Every log whose records are not filed under a day yet. The fallback logs are left out
/// without their lock, so that a concurrent move cannot count them twice.
pub(super) fn unfiled_logs(include_fallback: bool) -> Vec<PathBuf> {
    let mut paths = vec![primary_log_path()];
    paths.extend(migrated_log_paths());
    if include_fallback {
        paths.extend(fallback_logs());
    }
    paths
}

fn fallback_logs() -> Vec<PathBuf> {
    [fallback_log_path(), legacy_fallback_log_path()]
        .into_iter()
        .flatten()
        .chain(claimed_fallback_paths())
        .collect()
}

/// Delete every local log copy and return the main log's path.
pub(in crate::telemetry) fn reset_logs() -> Result<PathBuf, String> {
    let primary = primary_log_path();
    // Writers that cannot reach the shared lock hold only the main log's. A named log has one
    let _locks = match fallback_log_path() {
        Some(_) => filing_locks().map(Vec::from),
        None => telemetry_lock(false, Wait::UntilFree)
            .ok()
            .map(|lock| vec![lock]),
    }
    .ok_or("could not lock telemetry logs for reset")?;
    reset_telemetry_files(&primary, fallback_log_path().as_deref())?;
    // Which session used which model, as `trm stats` read it from the transcripts
    remove_if_present(&model_cache_path())?;
    Ok(primary)
}

pub(in crate::telemetry) fn move_fallback(fallback: &Path, dir: &Path) -> bool {
    if !owned_regular_file(fallback) {
        return false;
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    // Two moves in the same clock tick must not replace each other
    let Some(migrated) = (nonce..nonce + 1000)
        .map(|n| dir.join(format!("events.migrated-{}-{n}.jsonl", std::process::id())))
        .find(|path| fs::symlink_metadata(path).is_err())
    else {
        return false;
    };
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

/// A log named by `TRM_LOG_PATH` stays one file, so its oldest records go first.
pub(super) const MAX_NAMED_LOG_BYTES: u64 = 10 * 1024 * 1024;
/// Records that cannot be filed, as in a sandbox, stay under this size together.
pub(super) const MAX_UNFILED_BYTES: u64 = 50 * 1024 * 1024;
/// A command files the main log once it is this large; reports file it earlier.
pub(super) const FILE_ON_WRITE_BYTES: u64 = 4 * 1024 * 1024;
const FILE_ON_READ_BYTES: u64 = 1024 * 1024;
const FILE_ON_READ_LOGS: usize = 32;
/// Versions up to 0.3.35 merged old logs through this file.
const COMPACTION_PENDING: &str = ".events-compaction.pending";
const COMPACTION_STAGE: &str = ".events-compaction.tmp";
const COMPACTION_HEADER: &str = "# trm compacted sources:";

/// Finish a merge that an older version left halfway: its result holds every record of
/// the files it names, some of which may already be gone.
fn finish_old_compaction(dir: &Path) -> bool {
    let pending = dir.join(COMPACTION_PENDING);
    if fs::symlink_metadata(&pending).is_err() {
        return true;
    }
    let Some(text) = read_log(&pending) else {
        return false;
    };
    let Some(names) = text
        .lines()
        .next()
        .and_then(|line| line.strip_prefix(COMPACTION_HEADER))
    else {
        return false;
    };
    let names: Vec<&str> = names.split(' ').collect();
    if names
        .iter()
        .any(|name| !name.starts_with("events.migrated-") || name.contains('/'))
    {
        return false;
    }
    names
        .iter()
        .all(|name| remove_if_present(&dir.join(name)).is_ok())
        && move_fallback(&pending, dir)
}

/// Move records into day files when it is time, remove search text that older versions
/// stored, and limit logs that cannot be filed.
/// `true` only if every existing copy was reached and is now clean.
pub(in crate::telemetry) fn maintain_logs(wait: Wait) -> bool {
    // The same locks writers use. Without a fallback both names are one file.
    let shared_lock = telemetry_lock(false, wait);
    let primary = primary_log_path();
    if fallback_log_path().is_none() {
        return shared_lock.is_ok()
            && listable(&primary)
            && prune_logs(&[primary], MAX_NAMED_LOG_BYTES as usize);
    }
    let primary_lock = primary_telemetry_lock(false, wait);
    let taken = |lock: &Result<_, Unlocked>| matches!(lock, Err(Unlocked::Taken));
    if (shared_lock.is_err() && primary_lock.is_err())
        || taken(&shared_lock)
        || taken(&primary_lock)
    {
        return false;
    }
    let mut ready = shared_lock.is_ok() && primary_lock.is_ok();
    if ready && let Some(logs) = primary.parent() {
        ready = finish_old_compaction(logs);
        let today = history::today();
        let unfiled = unfiled_logs(true);
        let size: u64 = unfiled
            .iter()
            .filter_map(|path| fs::symlink_metadata(path).ok())
            .map(|meta| meta.len())
            .sum();
        if ready
            && (!history::filed_today(logs, today)
                || size >= FILE_ON_READ_BYTES
                || unfiled.len() >= FILE_ON_READ_LOGS)
        {
            history::file_records(logs, &fallback_logs(), today);
        } else {
            // `/tmp` does not survive a restart: keep those records safe in the meantime
            for log in fallback_logs() {
                move_fallback(&log, logs);
            }
        }
    }
    // A folder that cannot be listed may hide older copies
    let listed = listable(&primary) && fallback_log_path().is_none_or(|log| listable(&log));
    let logs = unfiled_logs(shared_lock.is_ok());
    prune_logs(&logs, MAX_UNFILED_BYTES as usize) && ready && listed
}

fn listable(log: &Path) -> bool {
    log.parent().is_none_or(|dir| match fs::read_dir(dir) {
        Ok(_) => true,
        Err(e) => e.kind() == ErrorKind::NotFound,
    })
}

/// A record without its search text; `None` drops a record that cannot be cleaned.
pub(super) fn without_search_text(line: &str) -> Option<String> {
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
pub(in crate::telemetry) fn prune_logs(paths: &[PathBuf], limit: usize) -> bool {
    let mut complete = true;
    let mut logs = Vec::new();
    for path in paths {
        let mut bytes = Vec::new();
        match fs::symlink_metadata(path) {
            Err(e) => {
                complete &= e.kind() == ErrorKind::NotFound;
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

pub(in crate::telemetry) fn reset_telemetry_files(
    primary: &Path,
    fallback: Option<&Path>,
) -> Result<(), String> {
    remove_if_present(primary)?;
    if fallback.is_none() {
        return Ok(());
    }
    if named_log().is_none()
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
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("could not list telemetry logs: {e}")),
        }
        history::reset_history(dir)?;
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

pub(super) fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(_) => fs::remove_file(path)
            .map_err(|e| format!("could not remove telemetry log {}: {e}", path.display())),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(()),
        Err(e) => Err(format!(
            "could not inspect telemetry log {}: {e}",
            path.display()
        )),
    }
}
