use super::*;

#[cfg(unix)]
#[test]
fn head_and_tail_read_named_pipes() {
    let dir = temp_dir("named_pipe_slices");
    let fifo = dir.join("events.fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );

    for (args, expected) in [
        (vec!["head", "-n", "2"], "one\ntwo\n"),
        (vec!["tail", "-n", "2"], "two\nthree\n"),
    ] {
        let writer_path = fifo.clone();
        let writer = thread::spawn(move || {
            let mut pipe = fs::OpenOptions::new()
                .write(true)
                .open(writer_path)
                .unwrap();
            pipe.write_all(b"one\ntwo\nthree\n").unwrap();
        });
        let output = trm_command()
            .args(args)
            .arg(&fifo)
            .arg("--no-stats")
            .output()
            .unwrap();
        writer.join().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn tail_streams_procfs_files_that_reject_end_seek() {
    let output = trm_command()
        .args(["tail", "-n", "2", "/proc/self/status", "--no-stats"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap().lines().count(), 2);
}

#[test]
fn streaming_grep_and_tail_follow_print_before_input_ends() {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = temp_dir("streaming");
    fs::write(dir.join("log"), "x first\n").unwrap();
    for args in [
        &["grep", "--no-stats", "--max", "1", "--line-buffered", "x"][..],
        &["grep", "--no-stats", "--max", "5", "x"],
        &["tail", "-f", "log"],
    ] {
        let mut child = trm_command()
            .args(args)
            .current_dir(&dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"x first\n").unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut line = String::new();
            stdout.read_line(&mut line).unwrap();
            let _ = tx.send(line);
        });
        let line = rx.recv_timeout(Duration::from_secs(10));
        let running = child.try_wait().unwrap().is_none();
        child.kill().unwrap();
        child.wait().unwrap();
        reader.join().unwrap();
        assert_eq!(line.as_deref(), Ok("x first\n"), "{args:?}");
        assert!(running, "{args:?} exited early");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn file_aliases_treat_everything_after_double_dash_as_a_file() {
    let dir = temp_dir("double_dash");
    fs::write(dir.join("first.log"), "one\n").unwrap();
    fs::write(dir.join("--follow.log"), "two\n").unwrap();
    fs::write(dir.join("--no-stats"), "three\n").unwrap();
    for args in [
        &["tail", "--no-stats", "--"][..],
        &["head", "--no-stats", "--"],
        &["cat", "--no-stats", "--"],
    ] {
        let out = trm_command()
            .args(args)
            .args(["first.log", "--follow.log", "--no-stats"])
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        for expected in ["one", "two", "three"] {
            assert!(text.contains(expected), "{args:?}: {text}");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn head_tail_and_sed_match_the_real_tools_byte_for_byte() {
    let dir = temp_dir("slice_parity");
    let ten: String = (1..=10).map(|i| format!("{i}\n")).collect();
    fs::write(dir.join("f"), &ten).unwrap();
    fs::write(dir.join("g"), "a\nb\n").unwrap();
    // Invalid UTF-8 on an unterminated last line, and a NUL byte
    fs::write(dir.join("bytes"), b"ok\ncaf\xe9").unwrap();
    fs::write(dir.join("nul"), b"a\0b\n").unwrap();
    let log = dir.join("events.jsonl");
    for (tool, args) in [
        ("sed", &["-n", "9p", "g"][..]),
        ("sed", &["-n", "1,2p", "bytes"]),
        ("sed", &["-n", "1p", "missing"]),
        ("head", &["-n", "2", "bytes"]),
        ("head", &["nul"]),
        ("head", &["missing"]),
        ("tail", &["-n", "1", "bytes"]),
        ("tail", &["nul"]),
        ("tail", &["missing"]),
        ("head", &["f"]),
        ("head", &["-n", "3", "f"]),
        ("head", &["-2", "f"]),
        ("head", &["-c", "5", "f"]),
        ("head", &["-n", "0", "f"]),
        ("head", &["-q", "-n2", "f", "g"]),
        ("head", &["-n", "2", "f", "g"]),
        ("tail", &["f"]),
        ("tail", &["-n3", "f"]),
        ("tail", &["-n", "+8", "f"]),
        ("tail", &["-c", "5", "f"]),
        ("tail", &["-r", "f"]),
        ("sed", &["-n", "2,4p", "f"]),
        ("sed", &["-n", "7,$p", "f"]),
        ("sed", &["-n", "1p;9p", "f"]),
        ("sed", &["-n", "-e", "1p", "-e", "9p", "f"]),
        ("sed", &["-n", "5,3p", "f"]),
        ("sed", &["-n", "$p", "f"]),
        ("sed", &["-n", "/7/p", "f"]),
        ("sed", &["-n", "1p", "f", "g"]),
        ("sed", &["s/1/x/", "f"]),
    ] {
        let real = Command::new(tool)
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        // Recording statistics copies the output through trm; --no-stats does not
        for record in [false, true] {
            let mut command = if record {
                telemetry_command(&log)
            } else {
                trm_command()
            };
            command.arg(tool);
            if !record {
                command.arg("--no-stats");
            }
            command.args(args).current_dir(&dir);
            let ours = command.output().unwrap();
            assert_eq!(ours.stdout, real.stdout, "stdout: {tool} {args:?}");
            assert_eq!(ours.stderr, real.stderr, "stderr: {tool} {args:?}");
            assert_eq!(
                ours.status.code(),
                real.status.code(),
                "exit: {tool} {args:?}"
            );
        }
    }
    let events = fs::read_to_string(&log).unwrap();
    assert!(events.contains("\"range\":\"tail:1\""), "{events}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn head_tail_and_sed_expand_quoted_home_paths() {
    let dir = temp_dir("slice_home");
    fs::write(dir.join("input"), "first\n").unwrap();
    for args in [
        &["head", "-n", "1", "~/input"][..],
        &["head", "~/input", "~/input"],
        &["tail", "-n", "1", "--", "~/input"],
        &["sed", "-n", "1p", "~/input"],
    ] {
        let out = trm_command().args(args).env("HOME", &dir).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("first"));
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn plain_cat_is_the_real_cat_for_every_file_and_flag() {
    let dir = temp_dir("cat_exact");
    let log = dir.join("events.jsonl");
    let code: String = (0..150)
        .map(|i| format!("// WHY {i}\nlet v{i} = {i};\n"))
        .collect();
    fs::write(dir.join("large.rs"), &code).unwrap();
    fs::write(
        dir.join("rows.csv"),
        format!("name,n\n{}", "ann,5\n".repeat(150)),
    )
    .unwrap();
    fs::write(
        dir.join("big.json"),
        format!("{{\"k\": \"{}\"}}\n", "x".repeat(20_000)),
    )
    .unwrap();
    fs::write(dir.join("bytes"), b"a\0\tb\n\n\n\ncaf\xe9").unwrap();
    for args in [
        &["large.rs"][..],
        &["rows.csv"],
        &["big.json"],
        &["bytes"],
        &["large.rs", "rows.csv"],
        &["-n", "rows.csv"],
        &["-s", "bytes"],
        &["-t", "-e", "bytes"],
        &["missing"],
        &["--definitely-bad", "bytes"],
    ] {
        let real = Command::new("cat")
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        for record in [false, true] {
            let mut command = if record {
                telemetry_command(&log)
            } else {
                trm_command()
            };
            command.arg("cat");
            if !record {
                command.arg("--no-stats");
            }
            let ours = command.args(args).current_dir(&dir).output().unwrap();
            assert_eq!(ours.stdout, real.stdout, "{args:?} record={record}");
            assert_eq!(ours.stderr, real.stderr, "{args:?} record={record}");
            assert_eq!(ours.status.code(), real.status.code(), "{args:?}");
        }
    }
    // Single files are recorded, as an ordinary use rather than a raw retry
    let events = fs::read_to_string(&log).unwrap();
    let plain = events.lines().next().unwrap();
    assert!(
        plain.contains("large.rs") && plain.contains("\"req_mode\":\"auto\""),
        "{plain}"
    );
    fs::remove_file(&log).unwrap();
    let out = telemetry_command(&log)
        .args(["cat", "--raw", "large.rs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(out.stdout, code.as_bytes());
    assert!(
        fs::read_to_string(&log)
            .unwrap()
            .contains("\"req_mode\":\"raw\"")
    );
    // `read` still shortens
    let read = trm_command()
        .args(["read", "large.rs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(read.stdout.len() < code.len());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn hooked_cat_preserves_large_files() {
    use std::io::Write;
    use std::process::Stdio;

    let dir = temp_dir("hooked_cat");
    let source = "// Keep the comment and code exactly as written.\nfn f() {}\n".repeat(200);
    fs::write(dir.join("large.rs"), &source).unwrap();
    let hook = |command: &str| {
        let mut child = trm_command()
            .args(["hook", "claude"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        write!(
            child.stdin.take().unwrap(),
            r#"{{"tool_input":{{"command":"{command}"}}}}"#
        )
        .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let rewritten = hook("cat large.rs");
    assert!(
        rewritten.contains(r#""command":"trm cat large.rs""#),
        "{rewritten}"
    );
    assert!(hook("trm cat large.rs").trim().is_empty());
    let out = trm_command()
        .args(["cat", "large.rs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, source.as_bytes());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn prefix_aliases_cat_head_tail_sed_work() {
    let dir = temp_dir("prefix_aliases");
    let file = dir.join("lines.txt");
    fs::write(&file, "L1\nL2\nL3\nL4\nL5\n").unwrap();

    let sed = trm_command()
        .args(["sed", "-n", "2,4p", file.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(sed.status.success());
    assert_eq!(String::from_utf8(sed.stdout).unwrap(), "L2\nL3\nL4\n");

    let head = trm_command()
        .args(["head", "-n", "2", file.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(head.status.success());
    assert_eq!(String::from_utf8(head.stdout).unwrap(), "L1\nL2\n");

    let tail = trm_command()
        .args(["tail", "-n", "2", file.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(tail.status.success());
    assert_eq!(String::from_utf8(tail.stdout).unwrap(), "L4\nL5\n");

    let cat = trm_command()
        .args(["cat", file.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(cat.status.success());
    assert_eq!(
        String::from_utf8(cat.stdout).unwrap(),
        "L1\nL2\nL3\nL4\nL5\n"
    );

    let _ = fs::remove_dir_all(&dir);
}
