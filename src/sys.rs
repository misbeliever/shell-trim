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

/// Whether files may be made in and removed from this folder. Nothing is written.
pub(crate) fn check_folder_access(folder: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        const W_OK_AND_X_OK: i32 = 2 | 1;
        unsafe extern "C" {
            fn access(path: *const std::ffi::c_char, mode: i32) -> i32;
        }
        let path = std::ffi::CString::new(folder.as_os_str().as_bytes())?;
        // SAFETY: the path ends with a zero byte and outlives the call.
        if unsafe { access(path.as_ptr(), W_OK_AND_X_OK) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    let _ = folder;
    Ok(())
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
use std::{
    fs::File,
    os::fd::AsRawFd,
    path::PathBuf,
    sync::atomic::{AtomicI32, Ordering},
};

#[cfg(unix)]
unsafe extern "C" {
    fn geteuid() -> u32;
    fn flock(fd: i32, operation: i32) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
    fn signal(sig: i32, action: usize) -> usize;
    fn raise(sig: i32) -> i32;
}

/// The signals that ask a program to stop, with the same numbers on every Unix: a terminal
/// that closes, Ctrl-C, and `kill`.
#[cfg(unix)]
const STOP_SIGNALS: [i32; 3] = [1, 2, 15];
#[cfg(unix)]
const SIG_DFL: usize = 0;
/// The process that stop signals are passed on to, or 0.
#[cfg(unix)]
static CHILD: AtomicI32 = AtomicI32::new(0);
/// A stop signal that came while the child was being started, or 0.
#[cfg(unix)]
static EARLY: AtomicI32 = AtomicI32::new(0);

/// Passes a signal on and ends trm by it. Waiting for the child instead could last: trm can
/// be writing to a reader that has stopped reading.
#[cfg(unix)]
extern "C" fn pass_on(sig: i32) {
    let child = CHILD.load(Ordering::SeqCst);
    if child == 0 {
        return EARLY.store(sig, Ordering::SeqCst);
    }
    if !sent_by_terminal(sig) {
        // SAFETY: kill takes plain integers, and the child is not waited for yet.
        unsafe { kill(child, sig) };
    }
    end_by_signal(sig);
}

/// Whether a signal went to the child as well: a terminal sends Ctrl-C and the hangup to
/// every process in the foreground. A second one makes many tools leave their clean-up.
/// Only calls that a signal handler may make.
#[cfg(unix)]
fn sent_by_terminal(sig: i32) -> bool {
    const SIGTERM: i32 = 15;
    unsafe extern "C" {
        fn open(path: *const std::ffi::c_char, flags: i32, ...) -> i32;
        fn tcgetpgrp(fd: i32) -> i32;
        fn getpgrp() -> i32;
    }
    // SAFETY: the path ends with a zero byte, and the rest takes plain integers. The file is
    // closed when the process ends, which is next.
    sig != SIGTERM && unsafe { tcgetpgrp(open(c"/dev/tty".as_ptr(), 0)) == getpgrp() }
}

#[cfg(unix)]
fn on_stop_signals(action: usize) {
    const SIG_IGN: usize = 1;
    for sig in STOP_SIGNALS {
        // SAFETY: the action is the default, `pass_on`, or a function that stores a number.
        unsafe {
            // Ignored since before trm started, as by `nohup`: the child ignores it too
            if signal(sig, action) == SIG_IGN {
                signal(sig, SIG_IGN);
            }
        }
    }
}

/// Holds stop signals back until the child they are passed on to has started.
#[cfg(unix)]
pub(crate) fn catch_signals() {
    on_stop_signals(pass_on as extern "C" fn(i32) as usize);
}

#[cfg(unix)]
pub(crate) fn pass_signals_to(child: u32) {
    CHILD.store(child as i32, Ordering::SeqCst);
    let early = EARLY.swap(0, Ordering::SeqCst);
    if early != 0 {
        pass_on(early);
    }
}

/// Without a child, a stop signal ends trm alone.
#[cfg(unix)]
pub(crate) fn release_signals() {
    on_stop_signals(SIG_DFL);
    CHILD.store(0, Ordering::SeqCst);
    let early = EARLY.swap(0, Ordering::SeqCst);
    if early != 0 {
        end_by_signal(early);
    }
}

/// Which of the pipes has something to read or has ended, `first` before the other, or
/// `None` if there is nothing for as long as `wait`.
#[cfg(unix)]
pub(crate) fn readable(
    pipes: &[Option<File>; 2],
    first: usize,
    wait: std::time::Duration,
) -> std::io::Result<Option<usize>> {
    poll_readable(
        pipes
            .each_ref()
            .map(|p| p.as_ref().map_or(-1, AsRawFd::as_raw_fd)),
        first,
        wait,
    )
}

/// Let a key wake the dashboard immediately, even when refreshes are suspended. True when
/// input is reported: a closed terminal, and `/dev/tty` on macOS, report it without a key.
pub(crate) fn wait_for_key(wait: std::time::Duration) -> bool {
    #[cfg(unix)]
    if let Ok(ready) = poll_readable([0, -1], 0, wait) {
        return ready.is_some();
    }
    std::thread::sleep(wait.min(std::time::Duration::from_millis(50)));
    false
}

#[cfg(unix)]
fn poll_readable(
    descriptors: [i32; 2],
    first: usize,
    wait: std::time::Duration,
) -> std::io::Result<Option<usize>> {
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    #[cfg(target_os = "linux")]
    type Count = std::ffi::c_ulong;
    #[cfg(not(target_os = "linux"))]
    type Count = std::ffi::c_uint;
    unsafe extern "C" {
        fn poll(fds: *mut PollFd, count: Count, timeout_ms: i32) -> i32;
    }
    const POLLIN: i16 = 1;
    // A negative descriptor is left out
    let mut fds = descriptors.map(|fd| PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    });
    // SAFETY: the array holds two entries. Invalid descriptors are reported by poll.
    while unsafe { poll(fds.as_mut_ptr(), 2, wait.as_millis() as i32) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() != std::io::ErrorKind::Interrupted {
            return Err(error);
        }
        if ending_signal().is_some() {
            return Ok(None);
        }
    }
    Ok([first, 1 - first]
        .into_iter()
        .find(|&stream| fds[stream].revents != 0))
}

/// Read the terminal size without launching stty for each resize check.
pub(crate) fn terminal_size() -> Option<(usize, usize)> {
    #[cfg(any(
        target_vendor = "apple",
        all(
            target_os = "linux",
            any(target_arch = "aarch64", target_arch = "x86_64")
        )
    ))]
    {
        unsafe extern "C" {
            fn ioctl(fd: i32, request: std::ffi::c_ulong, ...) -> i32;
        }
        let tiocgwinsz = if cfg!(target_vendor = "apple") {
            0x40087468
        } else {
            0x5413
        };
        let mut size = [0u16; 4];
        // SAFETY: winsize is four unsigned shorts (rows, cols, xpixel, ypixel).
        if unsafe { ioctl(0, tiocgwinsz, size.as_mut_ptr()) } == 0 && size[0] != 0 && size[1] != 0 {
            return Some((size[1] as usize, size[0] as usize));
        }
    }
    None
}

/// The stop signal that was only noted, or 0.
#[cfg(unix)]
static ENDING_SIGNAL: AtomicI32 = AtomicI32::new(0);

/// From now on, note a signal that asks the program to end instead of ending at once, so
/// that it can restore the terminal first.
#[cfg(unix)]
pub(crate) fn note_ending_signals() {
    extern "C" fn note(sig: i32) {
        ENDING_SIGNAL.store(sig, Ordering::SeqCst);
    }
    on_stop_signals(note as extern "C" fn(i32) as usize);
}

/// The signal noted since [`note_ending_signals`], if one came.
#[cfg(unix)]
pub(crate) fn ending_signal() -> Option<i32> {
    let sig = ENDING_SIGNAL.load(Ordering::SeqCst);
    (sig != 0).then_some(sig)
}

/// End by a signal that was caught, so that whoever sent or waits for it sees that.
#[cfg(unix)]
pub(crate) fn end_by_signal(sig: i32) {
    // SAFETY: both calls take plain integers.
    unsafe {
        signal(sig, SIG_DFL);
        raise(sig);
    }
}

#[cfg(not(unix))]
pub(crate) fn note_ending_signals() {}

#[cfg(not(unix))]
pub(crate) fn ending_signal() -> Option<i32> {
    None
}

#[cfg(not(unix))]
pub(crate) fn end_by_signal(_: i32) {}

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

/// Without `wait`, a lock that another process holds is an error of the kind `WouldBlock`.
#[cfg(unix)]
pub(crate) fn lock_file(file: &File, shared: bool, wait: bool) -> std::io::Result<()> {
    const LOCK_SH: i32 = 1;
    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    let kind = if shared { LOCK_SH } else { LOCK_EX };
    if file_lock(file, if wait { kind } else { kind | LOCK_NB }) {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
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

/// Whether a process can read the pipe whose writing end is `ours`. In doubt, it can.
#[cfg(target_os = "linux")]
pub(crate) fn reads_pipe(pid: u32, ours: Pipe) -> bool {
    use std::io::ErrorKind::PermissionDenied;

    // While it becomes another program, a process lets nobody look for a moment
    for _ in 0..20 {
        match has_reading_end(pid, ours) {
            Ok(reads) => return reads,
            Err(error) if error.kind() == PermissionDenied && !has_ended(pid) => {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            Err(_) => return false,
        }
    }
    true
}

#[cfg(target_os = "linux")]
fn has_reading_end(pid: u32, ours: Pipe) -> std::io::Result<bool> {
    use std::io::ErrorKind::NotFound;

    let name = format!("pipe:[{}]", ours.1);
    // A descriptor can be closed since it was listed
    let is_ours = |fd: &str| match std::fs::read_link(format!("/proc/{pid}/fd/{fd}")) {
        Ok(link) => Ok(link.as_os_str() == name.as_str()),
        Err(error) if error.kind() == NotFound => Ok(false),
        Err(error) => Err(error),
    };
    for entry in std::fs::read_dir(format!("/proc/{pid}/fd"))? {
        let fd = entry?.file_name().to_string_lossy().into_owned();
        if !is_ours(&fd)? {
            continue;
        }
        // Both ends have one name. The last octal digit of the flags is 1 for writing only
        match std::fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}")) {
            Ok(info) => {
                let mut lines = info.lines();
                if lines.any(|line| line.starts_with("flags:") && !line.ends_with('1')) {
                    return Ok(true);
                }
            }
            Err(error) if error.kind() == NotFound => {}
            Err(error) => return Err(error),
        }
    }
    // It can move the pipe to its standard input while we look
    is_ours("0")
}

/// Whether a process is over and only waits for its parent to notice.
#[cfg(target_os = "linux")]
fn has_ended(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
        stat.rsplit_once(") ")
            .is_some_and(|(_, state)| state.starts_with(['Z', 'X']))
    })
}

/// The descriptors named in a process's [`arguments`] as files: `/dev/fd/63` for the `<(…)`
/// of a shell, or `/proc/self/fd/63`.
pub(crate) fn fds_named_in(arguments: &[u8]) -> impl Iterator<Item = u32> {
    arguments
        .windows(4)
        .enumerate()
        .filter(|(_, part)| part == b"/fd/")
        .filter_map(|(at, _)| {
            let number = &arguments[at + 4..];
            let digits = number.iter().take_while(|b| b.is_ascii_digit()).count();
            std::str::from_utf8(&number[..digits]).ok()?.parse().ok()
        })
}

/// The arguments of a process, `None` while it is becoming another program and has none yet.
#[cfg(target_os = "linux")]
pub(crate) fn arguments(pid: u32) -> Option<Vec<u8>> {
    let arguments = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or(vec![0]);
    (!arguments.is_empty()).then_some(arguments)
}

/// The arguments of a process, with its path before them and its environment after them.
#[cfg(target_os = "macos")]
pub(crate) fn arguments(pid: u32) -> Option<Vec<u8>> {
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
        .map(|&[fd, _]| fd)
        // It can move the pipe to its standard input while we look
        .chain([0])
        .any(|fd| pipe_at(pid, fd).is_some_and(|pipe| pipe.0 == ours.1))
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
pub(crate) fn arguments(_: u32) -> Option<Vec<u8>> {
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

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_that_lets_nobody_look_may_read_the_pipe() {
        use std::process::{Command, Stdio};

        let none = (u64::MAX, u64::MAX);
        let mut cat = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
        let ours = super::pipe_at(cat.id(), 0).unwrap();
        assert!(super::reads_pipe(cat.id(), ours));
        assert!(!super::reads_pipe(cat.id(), none));

        // Ended, but not yet waited for: refuses too, and reads nothing
        cat.kill().unwrap();
        while !super::has_ended(cat.id()) {
            std::thread::yield_now();
        }
        assert!(!super::reads_pipe(cat.id(), ours));
        cat.wait().unwrap();
        assert!(!super::reads_pipe(cat.id(), ours));

        // The first process belongs to root
        let refused = std::fs::read_dir("/proc/1/fd").is_err();
        assert_eq!(super::reads_pipe(1, none), refused);
    }
}
