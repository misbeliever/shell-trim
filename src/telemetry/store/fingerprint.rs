//! Command and search fingerprints and the local search key.

use super::{
    create_missing_dirs, fallback_log_path, named_log, open_log_readonly, prepare_private_dir,
    primary_log_path, write_private_new,
};
use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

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

pub(super) fn search_fingerprint(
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

pub(super) fn fingerprint_key_paths() -> Vec<PathBuf> {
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
pub(super) fn fingerprint_key() -> Option<[u8; 16]> {
    if let Some(key) = read_fingerprint_key() {
        return Some(key);
    }
    let mut key = [0u8; 16];
    File::open("/dev/urandom").ok()?.read_exact(&mut key).ok()?;
    fingerprint_key_paths().iter().find_map(|path| {
        let ready = if named_log().is_some() {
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
