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

/// The two ends of a pipe: the one looked at, then the other. Linux has one name for both.
pub(crate) type Pipe = (u64, u64);

/// The pipe a process of this user has open as `fd`, if it is one.
#[cfg(target_os = "linux")]
pub(crate) fn pipe_at(pid: u32, fd: u32) -> Option<Pipe> {
    let link = std::fs::read_link(format!("/proc/{pid}/fd/{fd}")).ok()?;
    let pipe = link.to_str()?.strip_prefix("pipe:[")?.strip_suffix(']')?;
    let pipe = pipe.parse().ok()?;
    Some((pipe, pipe))
}

/// A process's parent and the name of its program.
#[cfg(target_os = "linux")]
pub(crate) fn process(pid: u32) -> Option<(u32, String)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // `pid (name) state parent …`; a name may hold spaces and brackets
    let (start, rest) = stat.rsplit_once(") ")?;
    let (_, name) = start.split_once(" (")?;
    Some((rest.split(' ').nth(1)?.parse().ok()?, name.to_string()))
}

/// The processes a process has started and that still run.
#[cfg(target_os = "linux")]
pub(crate) fn children(pid: u32) -> Vec<u32> {
    std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
        .unwrap_or_default()
        .split_ascii_whitespace()
        .filter_map(|child| child.parse().ok())
        .collect()
}

/// Whether a process can read the pipe whose writing end is `ours`.
#[cfg(target_os = "linux")]
pub(crate) fn reads_pipe(pid: u32, ours: Pipe) -> bool {
    let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else {
        return false;
    };
    fds.flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter(|&fd| pipe_at(pid, fd).is_some_and(|pipe| pipe.0 == ours.1))
        // Both ends have one name. The last octal digit of the flags is 1 for writing only
        .any(|fd: u32| {
            std::fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}")).is_ok_and(|info| {
                info.lines()
                    .any(|line| line.starts_with("flags:") && !line.ends_with('1'))
            })
        })
}

/// The descriptors a process was given as files: `/dev/fd/63` for the `<(…)` of a shell.
/// `None` while it is becoming another program and has no arguments yet.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn fd_arguments(pid: u32) -> Option<Vec<u32>> {
    let arguments = arguments(pid)?;
    // `/dev/fd/63`, or `/proc/self/fd/63`
    let fds = arguments
        .windows(4)
        .enumerate()
        .filter(|(_, part)| part == b"/fd/")
        .filter_map(|(at, _)| {
            let number = &arguments[at + 4..];
            let digits = number.iter().take_while(|b| b.is_ascii_digit()).count();
            std::str::from_utf8(&number[..digits]).ok()?.parse().ok()
        })
        .collect();
    Some(fds)
}

#[cfg(target_os = "linux")]
fn arguments(pid: u32) -> Option<Vec<u8>> {
    let arguments = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or(vec![0]);
    (!arguments.is_empty()).then_some(arguments)
}

/// The arguments of a process, with its path before them and its environment after them.
#[cfg(target_os = "macos")]
fn arguments(pid: u32) -> Option<Vec<u8>> {
    unsafe extern "C" {
        fn sysctl(
            name: *mut i32,
            name_len: u32,
            old: *mut u8,
            old_len: *mut usize,
            new: *mut u8,
            new_len: usize,
        ) -> i32;
    }
    const CTL_KERN: i32 = 1;
    const KERN_PROCARGS2: i32 = 49;
    const ARG_MAX: usize = 1024 * 1024;
    const EIO: i32 = 5;
    let mut name = [CTL_KERN, KERN_PROCARGS2, pid as i32];
    let mut buffer = vec![0u8; ARG_MAX];
    let mut size = buffer.len();
    // SAFETY: the name holds the length given, the buffer is writable for `size` bytes, and
    // nothing is set.
    let status = unsafe {
        sysctl(
            name.as_mut_ptr(),
            name.len() as u32,
            buffer.as_mut_ptr(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        // Any other error, such as a refusal, says nothing about the process
        let becoming_another = std::io::Error::last_os_error().raw_os_error() == Some(EIO);
        return (!becoming_another).then(Vec::new);
    }
    buffer.truncate(size);
    Some(buffer)
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn proc_listpids(kind: u32, info: u32, buffer: *mut u32, size: i32) -> i32;
    fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut u8, size: i32) -> i32;
    fn proc_pidfdinfo(pid: i32, fd: i32, flavor: i32, buffer: *mut u8, size: i32) -> i32;
}

#[cfg(target_os = "macos")]
pub(crate) fn children(pid: u32) -> Vec<u32> {
    const PROC_PPID_ONLY: u32 = 6;
    let mut pids = [0u32; 256];
    // SAFETY: the buffer is writable and its size in bytes is passed.
    let bytes = unsafe {
        proc_listpids(
            PROC_PPID_ONLY,
            pid,
            pids.as_mut_ptr(),
            size_of_val(&pids) as i32,
        )
    };
    let count = usize::try_from(bytes).unwrap_or(0) / size_of::<u32>();
    pids.into_iter()
        .take(count)
        .filter(|&pid| pid > 0)
        .collect()
}

#[cfg(target_os = "macos")]
pub(crate) fn reads_pipe(pid: u32, ours: Pipe) -> bool {
    const PROC_PIDLISTFDS: i32 = 1;
    const PROX_FDTYPE_PIPE: u32 = 6;
    // struct proc_fdinfo: a descriptor and its type
    let mut fds = [[0u32; 2]; 1024];
    let Ok(id) = pid.try_into() else {
        return false;
    };
    // SAFETY: the buffer is writable, aligned for the struct, and its size is passed.
    let bytes = unsafe {
        proc_pidinfo(
            id,
            PROC_PIDLISTFDS,
            0,
            fds.as_mut_ptr().cast(),
            size_of_val(&fds) as i32,
        )
    };
    let count = usize::try_from(bytes).unwrap_or(0) / size_of::<[u32; 2]>();
    fds.iter()
        .take(count)
        .filter(|[_, kind]| *kind == PROX_FDTYPE_PIPE)
        .any(|&[fd, _]| pipe_at(pid, fd).is_some_and(|pipe| pipe.0 == ours.1))
}

#[cfg(target_os = "macos")]
pub(crate) fn pipe_at(pid: u32, fd: u32) -> Option<Pipe> {
    const PROC_PIDFDPIPEINFO: i32 = 6;
    // struct pipe_fdinfo: two u64 handles at byte 160
    let mut info = [0u64; 23];
    let size = size_of_val(&info) as i32;
    // SAFETY: the buffer is writable, aligned for the struct, and its size is passed.
    let read = unsafe {
        proc_pidfdinfo(
            pid.try_into().ok()?,
            fd.try_into().ok()?,
            PROC_PIDFDPIPEINFO,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    (read == size && info[20] != 0).then_some((info[20], info[21]))
}

#[cfg(target_os = "macos")]
pub(crate) fn process(pid: u32) -> Option<(u32, String)> {
    const PROC_PIDTBSDINFO: i32 = 3;
    // struct proc_bsdinfo: a u32 parent at byte 16, 16 bytes of name at byte 48
    let mut info = [0u64; 17];
    let size = size_of_val(&info) as i32;
    // SAFETY: the buffer is writable, aligned for the struct, and its size is passed.
    let read = unsafe {
        proc_pidinfo(
            pid.try_into().ok()?,
            PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    let name: Vec<u8> = info[6..8]
        .iter()
        .flat_map(|word| word.to_ne_bytes())
        .take_while(|&byte| byte != 0)
        .collect();
    let parent = u32::from_ne_bytes(info[2].to_ne_bytes()[..4].try_into().ok()?);
    Some((parent, String::from_utf8_lossy(&name).into_owned()))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn pipe_at(_: u32, _: u32) -> Option<Pipe> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn children(_: u32) -> Vec<u32> {
    Vec::new()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn reads_pipe(_: u32, _: Pipe) -> bool {
    false
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn fd_arguments(_: u32) -> Option<Vec<u32>> {
    Some(Vec::new())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn process(_: u32) -> Option<(u32, String)> {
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
