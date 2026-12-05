//! Safe wrappers around the platform calls TRM uses directly.

pub(crate) fn is_executable_file(path: &std::path::Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.is_file() && meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        meta.is_file()
    })
}

#[cfg(unix)]
use std::{fs::File, os::fd::AsRawFd, path::PathBuf};

#[cfg(unix)]
unsafe extern "C" {
    fn geteuid() -> u32;
    fn flock(fd: i32, operation: i32) -> i32;
}

#[cfg(unix)]
pub(crate) fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and does not access memory.
    unsafe { geteuid() }
}

#[cfg(not(unix))]
pub(crate) fn effective_uid() -> u32 {
    0
}

#[cfg(unix)]
pub(crate) fn lock_file(file: &File, shared: bool) -> bool {
    const LOCK_SH: i32 = 1;
    const LOCK_EX: i32 = 2;
    file_lock(file, if shared { LOCK_SH } else { LOCK_EX })
}

#[cfg(unix)]
pub(crate) fn unlock_file(file: &File) {
    const LOCK_UN: i32 = 8;
    let _ = file_lock(file, LOCK_UN);
}

#[cfg(unix)]
fn file_lock(file: &File, operation: i32) -> bool {
    // SAFETY: the borrowed File keeps the descriptor open, and callers supply a flock operation.
    unsafe { flock(file.as_raw_fd(), operation) == 0 }
}

#[cfg(target_os = "linux")]
pub(crate) fn file_path(file: &File) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()
}

#[cfg(target_os = "macos")]
pub(crate) fn file_path(file: &File) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;

    unsafe extern "C" {
        fn fcntl(fd: i32, command: i32, ...) -> i32;
    }
    const F_GETPATH: i32 = 50;
    let mut buffer = vec![0u8; 1024]; // MAXPATHLEN
    // SAFETY: the borrowed File keeps the descriptor open. F_GETPATH takes a
    // writable buffer of at least MAXPATHLEN bytes.
    if unsafe { fcntl(file.as_raw_fd(), F_GETPATH, buffer.as_mut_ptr()) } != 0 {
        return None;
    }
    buffer.truncate(buffer.iter().position(|&b| b == 0)?);
    Some(std::ffi::OsString::from_vec(buffer).into())
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub(crate) fn file_path(_: &File) -> Option<PathBuf> {
    None
}
