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
        Self::load_slot(path, true, "read-delta-range-v1")
    }

    fn load_slot(path: &str, enabled: bool, namespace: &str) -> Option<Self> {
        let dir = Config::home_dir().join(".cache/trm").join(namespace);
        let session = telemetry::detect_session()?;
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
            .max_by_key(|&(_, timestamp, _)| timestamp);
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
        let (hash, ts, _) = self.previous?;
        let age = now.checked_sub(ts)?;
        (hash == content && age <= TTL_SECS).then_some(ts)
    }

    pub(crate) fn remember(&self, content: u64, now: u64) {
        self.remember_range(content, now, None);
    }

    pub(crate) fn previous_range(&self, content: u64, now: u64) -> Option<(usize, usize, u64)> {
        let since = self.unchanged_since(content, now)?;
        let (start, end) = self.previous?.2?;
        Some((start, end, since))
    }

    pub(crate) fn remember_range(&self, content: u64, now: u64, range: Option<(usize, usize)>) {
        let mut record = format!("{} {content} {now}", self.key);
        if let Some((start, end)) = range {
            record.push_str(&format!(" {start} {end}"));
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

type SlotRecord = (u64, u64, Option<(usize, usize)>);

fn read_slot(path: &Path, key: u64) -> Option<SlotRecord> {
    // Three decimal u64s and two optional line numbers.
    const MAX_RECORD_BYTES: u64 = 105;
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
        const O_NOFOLLOW: i32 = if cfg!(target_os = "macos") {
            0x100
        } else {
            0x20000
        };
        const O_NONBLOCK: i32 = if cfg!(target_os = "macos") {
            0x4
        } else {
            0x800
        };
        options.custom_flags(O_NOFOLLOW | O_NONBLOCK);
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
    let range = match fields.next() {
        Some(start) => Some((start.parse().ok()?, fields.next()?.parse().ok()?)),
        None => None,
    };
    fields.next().is_none().then_some((content, ts, range))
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
        assert_eq!(read_slot(&slot, key), Some((123, 456, None)));
        assert_eq!(read_slot(&slot, other), None);
        fs::remove_dir_all(dir).unwrap();
    }
}
