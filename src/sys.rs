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

/// Open flags passed as raw numbers, since the crate has no libc dependency.
/// The BSDs share Apple's values; Linux on Arm uses its own `O_NOFOLLOW`.
#[cfg(unix)]
const BSD_FLAGS: bool = cfg!(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
));
#[cfg(unix)]
pub(crate) const O_NOFOLLOW: i32 = if BSD_FLAGS {
    0x100
} else if cfg!(any(target_arch = "aarch64", target_arch = "arm")) {
    0x8000
} else {
    0x20000
};
#[cfg(unix)]
pub(crate) const O_NONBLOCK: i32 = if BSD_FLAGS { 0x4 } else { 0x800 };

#[cfg(unix)]
use std::{fs::File, os::fd::AsRawFd, path::PathBuf};

#[cfg(unix)]
unsafe extern "C" {
    fn geteuid() -> u32;
    fn flock(fd: i32, operation: i32) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Kill every process in the group a child led, such as a server an `npx` wrapper started.
#[cfg(unix)]
pub(crate) fn kill_process_group(leader: u32) {
    const SIGKILL: i32 = 9;
    if let Ok(pid) = i32::try_from(leader)
        && pid > 0
    {
        // SAFETY: kill takes plain integers; a negative pid names the process group.
        unsafe { kill(-pid, SIGKILL) };
    }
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

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn nofollow_flag_refuses_symlinks_on_this_platform() {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("trm_nofollow_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (target, link) = (dir.join("target"), dir.join("link"));
        std::fs::write(&target, "x").unwrap();
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let open = |flags| {
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(flags)
                .open(&link)
        };
        assert!(open(0).is_ok());
        assert!(open(super::O_NOFOLLOW).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
