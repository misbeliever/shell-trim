use std::env;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::{config::Config, telemetry};

pub(crate) const TTL_SECS: u64 = 15 * 60;
const CACHE_SLOTS: u64 = 4096;
const CACHE_NAMESPACE: &str = "read-delta-v2";

/// A stable FNV-1a fingerprint for cache keys and streamed file bytes.
pub(crate) struct Fingerprint(u64);

impl Fingerprint {
    pub(crate) fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    pub(crate) fn finish(self) -> u64 {
        self.0
    }
}

pub(crate) struct DeltaRead {
    slot: PathBuf,
    fallback: Option<PathBuf>,
    key: u64,
    previous: Option<SlotRecord>,
}

impl DeltaRead {
    pub(crate) fn load(path: &str, enabled: bool) -> Option<Self> {
        Self::load_slot(path, enabled, CACHE_NAMESPACE)
    }

    pub(crate) fn load_range(path: &str) -> Option<Self> {
        // v0.3.31's range cache, unread since v0.3.32. A link there is not trm's: left alone
        let old = Config::home_dir().join(".cache/trm/read-delta-range-v1");
        if fs::symlink_metadata(&old).is_ok_and(|meta| meta.is_dir()) {
            let _ = fs::remove_dir_all(old);
        }
        Self::load_slot(path, true, "read-delta-range-v2")
    }

    fn load_slot(path: &str, enabled: bool, namespace: &str) -> Option<Self> {
        let dir = Config::home_dir().join(".cache/trm").join(namespace);
        let mut session = telemetry::detect_session()?;
        if telemetry::session_is_shared() {
            // Kept apart from what was shown to an agent that started Claude Code
            session.push_str(" in Claude Code");
        }
        // Another command would take the note about left-out lines for data, and what it
        // reads, like what is saved or thrown away, was not shown to the agent
        if crate::output::stdout_is_discarded()
            || crate::output::stdout_is_saved()
            || crate::output::stdout_feeds_a_command()
        {
            return None;
        }
        let path = fs::canonicalize(path).ok()?;
        if path.to_str().is_some_and(crate::read::is_agent_instruction) {
            return None;
        }
        let key = cache_key(&telemetry::detect_agent(), &session, &path);
        let name = slot_name(key);
        let slot = dir.join(&name);
        let fallback = fallback_dir(namespace).map(|dir| dir.join(&name));
        let previous = read_slot(&slot, key);
        let fallback_record = fallback
            .as_deref()
            .filter(|slot| slot.parent().is_some_and(is_private_dir))
            .and_then(|slot| read_slot(slot, key));
        let previous = [fallback_record, previous]
            .into_iter()
            .flatten()
            .max_by_key(|record| record.ts);
        if !enabled && previous.is_none() {
            return None;
        }
        Some(Self {
            slot,
            fallback,
            key,
            previous,
        })
    }

    pub(crate) fn unchanged_since(&self, content: u64, now: u64) -> Option<u64> {
        let record = self.previous.as_ref()?;
        let age = now.checked_sub(record.ts)?;
        (record.content == content && age <= TTL_SECS).then_some(record.ts)
    }

    pub(crate) fn remember(&self, content: u64, now: u64) {
        self.remember_ranges(content, now, &[]);
    }

    /// Line ranges of this same content the session saw within the TTL, in line order.
    pub(crate) fn seen_ranges(&self, content: u64, now: u64) -> Vec<SeenRange> {
        let Some(record) = self.previous.as_ref().filter(|r| r.content == content) else {
            return Vec::new();
        };
        record
            .ranges
            .iter()
            .copied()
            .filter(|&(_, _, seen)| now.checked_sub(seen).is_some_and(|age| age <= TTL_SECS))
            .collect()
    }

    /// Keep `ranges` (sorted, disjoint) for `content`, the most recently seen first
    /// when there are more than a record holds.
    pub(crate) fn remember_ranges(&self, content: u64, now: u64, ranges: &[SeenRange]) {
        let mut kept = ranges.to_vec();
        if kept.len() > MAX_RANGES {
            kept.sort_by_key(|&(start, _, seen)| (std::cmp::Reverse(seen), start));
            kept.truncate(MAX_RANGES);
            kept.sort_unstable();
        }
        let mut record = format!("{} {content} {now}", self.key);
        for (start, end, seen) in kept {
            record.push_str(&format!(" {start} {end} {seen}"));
        }
        if !self.write_slot(&self.slot, &record, false)
            && let Some(slot) = &self.fallback
        {
            self.write_slot(slot, &record, true);
        }
    }

    fn write_slot(&self, slot: &Path, record: &str, private: bool) -> bool {
        let Some(dir) = slot.parent() else {
            return false;
        };
        if create_private_dir(dir).is_err() || (private && !is_private_dir(dir)) {
            return false;
        }
        let tmp = slot.with_extension(format!("{}.tmp", std::process::id()));
        let Ok(mut file) = OpenOptions::new().write(true).create_new(true).open(&tmp) else {
            return false;
        };
        if writeln!(file, "{record}").is_ok() && fs::rename(&tmp, slot).is_ok() {
            return true;
        }
        let _ = fs::remove_file(tmp);
        false
    }
}

/// Lines `start..=end` and when the session last saw them (Unix seconds)
pub(crate) type SeenRange = (usize, usize, u64);

/// Ranges kept per file and session: a few hundred bytes, read and written once per read
pub(crate) const MAX_RANGES: usize = 32;

#[derive(Debug, PartialEq)]
struct SlotRecord {
    content: u64,
    ts: u64,
    ranges: Vec<SeenRange>,
}

/// Record `start..=end` as seen at `at`, splitting the ranges it overlaps.
pub(crate) fn mark_seen(ranges: &mut Vec<SeenRange>, start: usize, end: usize, at: u64) {
    let mut out = Vec::with_capacity(ranges.len() + 2);
    for &(s, e, t) in ranges.iter() {
        if e < start || s > end {
            out.push((s, e, t));
            continue;
        }
        if s < start {
            out.push((s, start - 1, t));
        }
        if e > end {
            out.push((end + 1, e, t));
        }
    }
    out.push((start, end, at));
    out.sort_unstable();
    *ranges = out;
}

fn read_slot(path: &Path, key: u64) -> Option<SlotRecord> {
    // A key, content hash and time, then a line range and its time per seen range:
    // decimal u64s of up to 20 digits, each after a space.
    const MAX_RECORD_BYTES: u64 = 21 * (3 + 3 * MAX_RANGES as u64) + 1;
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_RECORD_BYTES {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A slot can be replaced after the metadata check.
        options.custom_flags(crate::sys::O_NOFOLLOW | crate::sys::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut record = String::new();
    file.take(MAX_RECORD_BYTES + 1)
        .read_to_string(&mut record)
        .ok()?;
    if record.len() as u64 > MAX_RECORD_BYTES {
        return None;
    }
    let mut fields = record.split_ascii_whitespace();
    if fields.next()?.parse::<u64>().ok()? != key {
        return None;
    }
    let content = fields.next()?.parse().ok()?;
    let ts = fields.next()?.parse().ok()?;
    let rest: Vec<&str> = fields.collect();
    if !rest.len().is_multiple_of(3) || rest.len() > 3 * MAX_RANGES {
        return None;
    }
    let mut ranges: Vec<SeenRange> = Vec::with_capacity(rest.len() / 3);
    for triple in rest.chunks(3) {
        let range = (
            triple[0].parse().ok()?,
            triple[1].parse().ok()?,
            triple[2].parse().ok()?,
        );
        // Sorted, disjoint ranges of 1-based lines; anything else is not a record we wrote
        if range.0 == 0 || range.0 > range.1 || ranges.last().is_some_and(|last| last.1 >= range.0)
        {
            return None;
        }
        ranges.push(range);
    }
    Some(SlotRecord {
        content,
        ts,
        ranges,
    })
}

fn fallback_dir(namespace: &str) -> Option<PathBuf> {
    let user = env::var("USER").ok()?;
    if user.is_empty()
        || !user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return None;
    }
    Some(PathBuf::from(format!("/tmp/trm-{namespace}-{user}")))
}

fn is_private_dir(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = crate::sys::effective_uid();
        fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn slot_name(key: u64) -> String {
    format!("{:03x}", key % CACHE_SLOTS)
}

fn cache_key(agent: &str, session: &str, path: &Path) -> u64 {
    let mut hash = Fingerprint::new();
    for field in [
        agent.as_bytes(),
        session.as_bytes(),
        path.as_os_str().as_encoded_bytes(),
    ] {
        // Length prefixes distinguish fields even when their bytes contain separators.
        hash.write(&(field.len() as u64).to_le_bytes());
        hash.write(field);
    }
    hash.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_matches_fnv1a_and_is_independent_of_chunk_boundaries() {
        let mut whole = Fingerprint::new();
        whole.write(b"hello");
        assert_eq!(whole.finish(), 0xa430_d846_80aa_bd0b);

        let mut streamed = Fingerprint::new();
        for chunk in [b"he".as_slice(), b"", b"l", b"lo"] {
            streamed.write(chunk);
        }
        assert_eq!(streamed.finish(), 0xa430_d846_80aa_bd0b);
    }

    #[test]
    fn colliding_delta_keys_do_not_reuse_other_records() {
        let dir = env::temp_dir().join(format!("trm_delta_collision_{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let key = cache_key("ab", "c", Path::new("file"));
        assert_ne!(key, cache_key("a", "bc", Path::new("file")));
        let other = key ^ CACHE_SLOTS;
        let name = slot_name(key);
        assert_eq!(name, slot_name(other));
        assert_eq!(name.len(), 3);
        let slot = dir.join(name);
        fs::write(&slot, format!("{key} 123 456\n")).unwrap();
        assert_eq!(
            read_slot(&slot, key),
            Some(SlotRecord {
                content: 123,
                ts: 456,
                ranges: Vec::new()
            })
        );
        assert_eq!(read_slot(&slot, other), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn seen_lines_take_the_time_they_were_last_shown() {
        let mut seen = vec![(1, 100, 10), (300, 400, 20)];
        mark_seen(&mut seen, 50, 150, 30);
        assert_eq!(seen, [(1, 49, 10), (50, 150, 30), (300, 400, 20)]);
        mark_seen(&mut seen, 20, 30, 5);
        assert_eq!(
            seen,
            [
                (1, 19, 10),
                (20, 30, 5),
                (31, 49, 10),
                (50, 150, 30),
                (300, 400, 20)
            ]
        );
        mark_seen(&mut seen, 1, 500, 40);
        assert_eq!(seen, [(1, 500, 40)]);
    }

    #[test]
    fn range_records_keep_every_recent_range_of_the_same_content() {
        let dir = env::temp_dir().join(format!("trm_delta_ranges_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir(&dir).unwrap();
        let slot = dir.join("abc");
        let cache = DeltaRead {
            slot: slot.clone(),
            fallback: None,
            key: 7,
            previous: None,
        };
        let now = 10_000;
        // More ranges than a record keeps: the most recently seen stay
        let ranges: Vec<SeenRange> = (0..40)
            .map(|i| (i * 10 + 1, i * 10 + 5, now - 40 + i as u64))
            .collect();
        cache.remember_ranges(99, now, &ranges);
        let record = read_slot(&slot, 7).unwrap();
        assert_eq!(record.ranges.len(), MAX_RANGES);
        assert_eq!(record.ranges.first(), Some(&(81, 85, now - 32)));
        assert_eq!(record.ranges.last(), Some(&(391, 395, now - 1)));

        let loaded = DeltaRead {
            previous: Some(record),
            ..cache
        };
        assert_eq!(loaded.seen_ranges(99, now).len(), MAX_RANGES);
        // Other content, or ranges past their time, are not seen
        assert!(loaded.seen_ranges(98, now).is_empty());
        let later = now - 33 + TTL_SECS + 5;
        assert_eq!(loaded.seen_ranges(99, later).len(), MAX_RANGES - 4);

        // A record from the one-range format, or a broken one, is ignored
        fs::write(&slot, "7 99 10000 1 5\n").unwrap();
        assert_eq!(read_slot(&slot, 7), None);
        fs::write(&slot, "7 99 10000 5 1 9999\n").unwrap();
        assert_eq!(read_slot(&slot, 7), None);
        fs::remove_dir_all(dir).unwrap();
    }
}
