use std::env;
use std::fs::{self, DirBuilder, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::{config::Config, telemetry};

pub(crate) const TTL_SECS: u64 = 15 * 60;
const CACHE_SLOTS: u64 = 256;

pub(crate) struct DeltaRead {
    slot: PathBuf,
    fallback: Option<PathBuf>,
    key: u64,
    content: u64,
    previous: Option<(u64, u64)>,
}

impl DeltaRead {
    /// `content` is a `DefaultHasher` over the file's bytes, fed in one or more pieces.
    pub(crate) fn load(path: &str, content: u64, enabled: bool) -> Option<Self> {
        let dir = Config::home_dir().join(".cache/trm/read-delta-v1");
        let session = telemetry::detect_session()?;
        let path = fs::canonicalize(path).ok()?;
        if path.to_str().is_some_and(crate::read::is_agent_instruction) {
            return None;
        }
        let key = hash((telemetry::detect_agent(), session, path));
        let name = format!("{:02x}", key % CACHE_SLOTS);
        let slot = dir.join(&name);
        let fallback = fallback_dir().map(|dir| dir.join(&name));
        let previous = read_slot(&slot, key);
        let fallback_record = fallback
            .as_deref()
            .filter(|slot| slot.parent().is_some_and(is_private_dir))
            .and_then(|slot| read_slot(slot, key));
        let previous = [fallback_record, previous]
            .into_iter()
            .flatten()
            .max_by_key(|&(_, timestamp)| timestamp);
        if !enabled && previous.is_none() {
            return None;
        }
        Some(Self {
            slot,
            fallback,
            key,
            content,
            previous,
        })
    }

    pub(crate) fn unchanged_since(&self, now: u64) -> Option<u64> {
        let (hash, ts) = self.previous?;
        let age = now.checked_sub(ts)?;
        (hash == self.content && age <= TTL_SECS).then_some(ts)
    }

    pub(crate) fn remember(&self, now: u64) {
        if !self.write_slot(&self.slot, now, false)
            && let Some(slot) = &self.fallback
        {
            self.write_slot(slot, now, true);
        }
    }

    fn write_slot(&self, slot: &Path, now: u64, private: bool) -> bool {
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
        if writeln!(file, "{} {} {now}", self.key, self.content).is_ok()
            && fs::rename(&tmp, slot).is_ok()
        {
            return true;
        }
        let _ = fs::remove_file(tmp);
        false
    }
}

fn read_slot(path: &Path, key: u64) -> Option<(u64, u64)> {
    let record = fs::read_to_string(path).ok()?;
    let mut fields = record.split_ascii_whitespace();
    if fields.next()?.parse::<u64>().ok()? != key {
        return None;
    }
    Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
}

fn fallback_dir() -> Option<PathBuf> {
    let user = env::var("USER").ok()?;
    if user.is_empty()
        || !user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return None;
    }
    Some(PathBuf::from(format!("/tmp/trm-read-delta-v1-{user}")))
}

fn is_private_dir(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        unsafe extern "C" {
            fn geteuid() -> u32;
        }
        // SAFETY: geteuid takes no arguments and returns the process's effective user ID.
        let uid = unsafe { geteuid() };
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

fn hash(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}
