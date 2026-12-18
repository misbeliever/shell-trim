//! Migrate fallback logs, compact archives, remove old search text, and enforce size limits.

use super::{
    claimed_fallback_paths, fallback_log_path, legacy_fallback_log_path, migrated_log_paths,
    migrated_log_paths_in, open_log_readonly, owned_regular_file, parse_event, prepare_log_path,
    primary_log_path, primary_telemetry_lock, read_log, serialize_event, telemetry_lock,
    write_private_new,
};
use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Every local log copy as one text, after fallback logs are moved and old data pruned.
pub(in crate::telemetry) fn read_all_logs() -> String {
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
pub(in crate::telemetry) fn reset_logs() -> Result<PathBuf, String> {
    let primary = primary_log_path();
    let Some(_lock) = telemetry_lock(false) else {
        return Err("could not lock telemetry logs for reset".into());
    };
    // Writers that cannot reach the shared lock hold only the main log's
    let _primary_lock = match fallback_log_path() {
        Some(_) => {
            Some(primary_telemetry_lock(false).ok_or("could not lock telemetry logs for reset")?)
        }
        None => None,
    };
    reset_telemetry_files(&primary, fallback_log_path().as_deref())?;
    Ok(primary)
}

pub(in crate::telemetry) fn move_fallback(fallback: &Path, dir: &Path) -> bool {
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

/// All local logs together stay under this size; the oldest records go first.
pub(super) const MAX_LOG_BYTES: usize = 10 * 1024 * 1024;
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
pub(super) fn maintain_logs() -> bool {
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
pub(in crate::telemetry) fn prune_logs(paths: &[PathBuf], limit: usize) -> bool {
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

pub(in crate::telemetry) fn reset_telemetry_files(
    primary: &Path,
    fallback: Option<&Path>,
) -> Result<(), String> {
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
