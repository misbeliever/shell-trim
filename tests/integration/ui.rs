use super::*;
use std::ffi::{CStr, OsStr, c_char};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

unsafe extern "C" {
    fn posix_openpt(flags: i32) -> i32;
    fn grantpt(fd: i32) -> i32;
    fn unlockpt(fd: i32) -> i32;
    fn ptsname(fd: i32) -> *const c_char;
    fn kill(pid: i32, sig: i32) -> i32;
}

/// `trm ui` in a terminal of its own.
struct Ui {
    child: Child,
    keys: File,
    terminal: File,
    /// The modes of the terminal before the dashboard changed them
    before: String,
    printed: Arc<Mutex<Vec<u8>>>,
}

impl Ui {
    /// Only one test may call this: `ptsname` answers in memory that all threads share.
    fn start(home: &Path, cols: u16, rows: u16, no_color: bool) -> Self {
        const O_RDWR: i32 = 2;
        // SAFETY: the calls take the descriptor that the first one returned, and the name is
        // copied before the next call.
        let (keys, name) = unsafe {
            let fd = posix_openpt(O_RDWR);
            assert!(fd >= 0 && grantpt(fd) == 0 && unlockpt(fd) == 0);
            let name = CStr::from_ptr(ptsname(fd)).to_bytes().to_vec();
            (File::from_raw_fd(fd), name)
        };
        let terminal = OpenOptions::new()
            .read(true)
            .write(true)
            .open(OsStr::from_bytes(&name))
            .unwrap();
        let size = Command::new("stty")
            .args(["rows", &rows.to_string(), "cols", &cols.to_string()])
            .stdin(terminal.try_clone().unwrap())
            .status();
        assert!(size.unwrap().success());
        let before = modes(&terminal);
        let mut command = trm_command();
        command
            .env("HOME", home)
            .env("TRM_HOME", home)
            .env("TRM_TELEMETRY_DIR", home.join("telemetry"))
            .env_remove("NO_COLOR")
            .env_remove("TRM_COLOR");
        if no_color {
            command.env("NO_COLOR", "1");
        }
        let child = command
            .arg("ui")
            .stdin(terminal.try_clone().unwrap())
            .stdout(terminal.try_clone().unwrap())
            .stderr(terminal.try_clone().unwrap())
            .spawn()
            .unwrap();
        let printed = Arc::new(Mutex::new(Vec::new()));
        let (mut screen, all) = (keys.try_clone().unwrap(), printed.clone());
        thread::spawn(move || {
            let mut buf = [0; 4096];
            while let Ok(n @ 1..) = screen.read(&mut buf) {
                all.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        Self {
            child,
            keys,
            terminal,
            before,
            printed,
        }
    }

    fn printed(&self) -> String {
        String::from_utf8_lossy(&self.printed.lock().unwrap()).into_owned()
    }

    /// The last frame, once it holds `text`.
    fn frame_with(&self, text: &str) -> String {
        let started = Instant::now();
        loop {
            let printed = self.printed();
            let frame = printed.rsplit("\u{1b}[?2026h").next().unwrap_or_default();
            if frame.contains(text) {
                return frame.to_string();
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "no {text:?} in {frame}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn press(&mut self, keys: &[u8]) {
        self.keys.write_all(keys).unwrap();
    }
}

fn modes(terminal: &File) -> String {
    let out = Command::new("stty")
        .arg("-a")
        .stdin(terminal.try_clone().unwrap())
        .output()
        .unwrap();
    // macOS sets `pendin` by itself until the next read
    String::from_utf8(out.stdout)
        .unwrap()
        .split_whitespace()
        .filter(|word| !word.ends_with("pendin"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A failed test leaves no dashboard running.
impl Drop for Ui {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Keys that arrive together all count, the view stops at its end, and a signal leaves the
/// terminal as it was.
#[test]
fn the_dashboard_takes_every_key_and_gives_the_terminal_back() {
    let home = temp_dir("ui_terminal");
    let logs = home.join("telemetry/primary");
    fs::create_dir_all(&logs).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let records: String = (0..60)
        .map(|id| {
            format!(
                "{{\"ts\":{},\"cmd\":\"read\",\"path\":\"/file-{id:02}.rs\",\"lang\":\"rust\",\"req_mode\":\"auto\",\"eff_mode\":\"outline\",\"raw_bytes\":400,\"out_bytes\":100,\"raw_tokens\":100,\"out_tokens\":25,\"total_lines\":300}}\n",
                now - 100 + id
            )
        })
        .collect();
    fs::write(logs.join("events.jsonl"), records).unwrap();

    let mut ui = Ui::start(&home, 80, 24, false);
    ui.frame_with("Est. net reduction");
    assert!(ui.printed().contains("\u{1b}[1;30;48;5;208m"));
    assert!(ui.printed().contains("\x1b[?1004h"));
    ui.press(b"4");
    // One heading, then the newest first
    let live = ui.frame_with("1-16/61");
    assert!(live.contains("file-59") && live.contains("[24h]"), "{live}");
    assert!(live.contains("[q] quit"), "{live}");
    ui.press(b"jj\x1b[B\x1b[B\x1b[B");
    ui.frame_with("6-21/61");
    ui.press("\u{1b}[6~".repeat(30).as_bytes());
    let end = ui.frame_with("46-61/61");
    assert!(end.contains("file-00"), "{end}");
    ui.press(b"\x1b[5~");
    ui.frame_with("36-51/61");
    // An arrow key can come in two parts: its first byte alone is Esc, which quits
    ui.press(b"\x1b");
    ui.press(b"[A");
    ui.frame_with("35-50/61");

    // A hidden dashboard leaves new records alone, then catches up on focus.
    ui.press(b"\x1b[O");
    thread::sleep(Duration::from_millis(100));
    let before = ui.printed();
    OpenOptions::new().create(true).append(true).open(logs.join("events.jsonl")).unwrap()
        .write_all(format!(r#"{{"ts":{now},"cmd":"read","path":"/focus.rs","lang":"rust","req_mode":"auto","eff_mode":"outline","raw_bytes":400,"out_bytes":100,"raw_tokens":100,"out_tokens":25,"total_lines":300}}
"#).as_bytes()).unwrap();
    thread::sleep(Duration::from_millis(2300));
    assert_eq!(ui.printed().len(), before.len());
    ui.press(b"\x1b[I");
    ui.frame_with("/62");
    ui.press(b"p\x1b[O\x1b[I");
    ui.frame_with("[PAUSED]");
    assert_ne!(modes(&ui.terminal), ui.before);
    // SAFETY: the child has not been waited for, so its id is still its own.
    unsafe { kill(ui.child.id() as i32, 15) };
    let status = ui.child.wait().unwrap();
    assert_eq!(status.signal(), Some(15), "{status:?}");
    assert_eq!(modes(&ui.terminal), ui.before);
    let started = Instant::now();
    while !ui.printed().ends_with("\u{1b}[?25h\u{1b}[?1049l") {
        assert!(started.elapsed() < Duration::from_secs(20));
        thread::sleep(Duration::from_millis(10));
    }

    assert!(ui.printed().contains("\x1b[?1004l"));

    let mut plain = Ui::start(&home, 160, 36, true);
    let initial = plain.frame_with("Non-piped adoption: 0/0");
    assert!(!initial.contains("Recommendations:"));
    plain.press(b"4");
    plain.frame_with("[4 Live]");

    // An audit on entering Overview, Misses, returning to the terminal or
    // pressing r must notice new session data even without a telemetry write.
    let sessions = home.join(".codex/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let mut log = fs::File::create(sessions.join("events.jsonl")).unwrap();
    let command = r#"{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"trm git status\"}"}"#;
    for (count, key) in [
        (1, b"1".as_slice()),
        (2, b"3"),
        (3, b"\x1b[O\x1b[I"),
        (4, b"r"),
    ] {
        writeln!(log, "{command}").unwrap();
        plain.press(key);
        plain.frame_with(&format!("Non-piped adoption: {count}/{count}"));
    }
    fs::write(
        home.join(".codex/config.toml"),
        "[mcp_servers.changed_server]\ncommand = 'tool'\n",
    )
    .unwrap();
    plain.press(b"5");
    plain.frame_with("changed_server");
    let printed = plain.printed();
    assert!(!printed.contains("\u{1b}[1;") && !printed.contains("\u{1b}[0m"));
    plain.press(b"\x1b");
    assert!(plain.child.wait().unwrap().success());

    // A pasted Enter must not edit files; one pressed on its own does
    let repo = home.join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let discovery: String = (0..12)
        .map(|id| {
            format!(
                "{{\"ts\":{now},\"agent\":\"codex\",\"session\":\"s{}\",\"cmd\":\"read\",\"path\":\"{}/f{}.rs\",\"lang\":\"rust\",\"req_mode\":\"auto\",\"eff_mode\":\"raw\",\"raw_bytes\":4,\"out_bytes\":4,\"raw_tokens\":1,\"out_tokens\":1,\"total_lines\":3}}\n",
                id / 4,
                repo.display(),
                id % 4
            )
        })
        .collect();
    fs::write(logs.join("events.jsonl"), discovery).unwrap();
    let mut ui = Ui::start(&home, 120, 30, false);
    ui.frame_with("NET REDUCTION");
    ui.press(b"6\r");
    ui.frame_with("Press the key again to apply.");
    let notes = ["CLAUDE.md", "AGENTS.md"].map(|name| repo.join(name));
    assert!(notes.iter().all(|note| !note.exists()));
    ui.press(b"\r");
    ui.frame_with("Applied.");
    assert!(notes.iter().all(|note| note.exists()));
    let _ = fs::remove_dir_all(&home);
}
