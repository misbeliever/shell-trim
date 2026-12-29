use super::*;

#[test]
fn pipe_all_and_raw_return_every_byte_and_logs_are_opt_in() {
    use std::io::Write;
    use std::process::Stdio;

    let run = |args: &[&str], input: &[u8]| {
        let mut child = trm_command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        let writer = std::thread::spawn(move || stdin.write_all(&input).unwrap());
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        assert!(out.status.success(), "{args:?}");
        out.stdout
    };
    let items: Vec<String> = (0..80)
        .map(|i| format!(r#"{{"id":{i},"payload":"abcdefghijklmnopqrstuvwxyz"}}"#))
        .collect();
    let json = format!("[{}]\n", items.join(","));
    let rows: String = (0..40).map(|i| format!("| {i:<2} |\n")).collect();
    let table = format!("+----+\n| id |\n+----+\n{rows}+----+\n");
    let log = "INFO tick\n".repeat(200);
    let binary = b"a\0b\xff\n".to_vec();
    for input in [json.as_bytes(), table.as_bytes(), log.as_bytes(), &binary] {
        for args in [
            &["pipe", "--all"][..],
            &["pipe", "--raw"],
            &["pipe", "--logs", "--all"],
            &["pipe", "--max-lines", "5", "--all"],
        ] {
            assert_eq!(run(args, input), input, "{args:?}");
        }
    }
    // Log handling only on request; JSON and box tables identify themselves
    assert_eq!(run(&["pipe"], log.as_bytes()), log.as_bytes());
    let merged = String::from_utf8(run(&["pipe", "--logs"], log.as_bytes())).unwrap();
    assert!(merged.contains("INFO tick (x200)"), "{merged}");
    let distinct: String = (0..50).map(|i| format!("event {i}\n")).collect();
    let capped = String::from_utf8(run(&["pipe", "-n", "10"], distinct.as_bytes())).unwrap();
    assert!(capped.contains("40 of 50 lines omitted"), "{capped}");
    assert_eq!(run(&["pipe"], json.as_bytes()), json.as_bytes());
    assert!(run(&["pipe", "--summary"], json.as_bytes()).len() < json.len());
    assert_eq!(run(&["pipe"], table.as_bytes()), table.as_bytes());
    assert!(run(&["pipe", "--summary"], table.as_bytes()).len() < table.len());
}

#[test]
fn equal_lines_of_a_log_merge_whatever_the_file_is_called() {
    let dir = temp_dir("log_names");
    let waiting = "waiting for the database\n".repeat(300);
    for (name, merges) in [
        ("server.log", true),
        ("server.err", true),
        ("task.stdout", true),
        ("server.log.old", true),
        ("server.log.2026-12-28", true),
        ("server.log-20261228", true),
        ("server.log.bak", true),
        ("server.log.py", false),
        ("server.log.rb", false),
        ("server.log.conf", false),
        ("table.csv", false),
        ("app.log.d/table.csv", false),
        ("app.log-1/table.css", false),
    ] {
        fs::create_dir_all(dir.join(name).parent().unwrap()).unwrap();
        fs::write(dir.join(name), format!("start\n{waiting}end\n")).unwrap();
        let out = trm_command()
            .arg("read")
            .arg(dir.join(name))
            .output()
            .unwrap();
        let out = String::from_utf8(out.stdout).unwrap();
        assert_eq!(out.lines().count() < 10, merges, "{name}: {out}");
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn plain_log_deduplicates_consecutive_identical_lines() {
    let dir = temp_dir("log_dedup");
    let log_file = dir.join("server.log");
    let mut content = String::from("INFO server started\n");
    for _ in 0..15 {
        content.push_str("WARN retrying connection to 127.0.0.1:5432\n");
    }
    content.push_str("INFO connected\n");
    fs::write(&log_file, &content).unwrap();

    let out = trm_command()
        .args([
            "read",
            log_file.to_str().unwrap(),
            "--minimal",
            "--no-stats",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.contains("INFO server started"), "got: {s}");
    assert!(
        s.contains("WARN retrying connection to 127.0.0.1:5432  [×15]"),
        "got: {s}"
    );
    assert!(s.contains("INFO connected"), "got: {s}");
    assert_eq!(
        s.lines().count(),
        3,
        "expected 3 lines after dedup, got: {s}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pipe_summarizes_json_and_collapses_logs() {
    let dir = temp_dir("pipe_mode");
    let log = dir.join("events.jsonl");

    // 1. Bare `trm` with piped JSON stdin
    let items: Vec<String> = (0..60)
        .map(|i| format!(r#"{{"id":{i},"token":"value_payload_{i}"}}"#))
        .collect();
    let json_input = format!("[{}]", items.join(","));

    for (args, summarized) in [(&[][..], false), (&["pipe", "--summary"], true)] {
        let mut child = telemetry_command(&log)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(json_input.as_bytes())
                .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let stdout = String::from_utf8(out.stdout).unwrap();
        if summarized {
            assert!(stdout.contains("array[60 items]"), "got: {stdout}");
            assert!(stdout.contains("[trm: json summary"), "got: {stdout}");
        } else {
            // JSON is the caller's data: bare `trm` hands it back as it came
            assert_eq!(stdout, json_input);
        }
    }

    // 2. `trm pipe` on repeated log lines
    let mut logs = String::new();
    for _ in 0..80 {
        logs.push_str("2026-11-27T12:00:00 INFO tick\n");
    }
    logs.push_str("2026-11-27T12:02:00 ERROR fatal failure\n");
    let mut child2 = telemetry_command(&log)
        .args(["pipe", "--logs"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        child2
            .stdin
            .as_mut()
            .unwrap()
            .write_all(logs.as_bytes())
            .unwrap();
    }
    let out2 = child2.wait_with_output().unwrap();
    assert!(out2.status.success());
    let stdout2 = String::from_utf8(out2.stdout).unwrap();
    assert!(stdout2.contains("(x80)"), "got: {stdout2}");
    assert!(stdout2.contains("ERROR fatal failure"), "got: {stdout2}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pipe_preserves_binary_and_non_utf8_bytes() {
    let log = [b"error: disk full \0\n".to_vec(), b"tick\n".repeat(200)].concat();
    let image = [b"\x89PNG\0\xff\n".to_vec(), b"tick\n".repeat(200)].concat();
    for payload in [b"A\0B".as_slice(), b"A\xffB", &image, &log] {
        for flag in ["--raw", "--no-stats", "--logs", "--summary"] {
            if payload != log || flag != "--logs" {
                assert_eq!(pipe(&[flag], payload), payload, "{flag}");
            }
        }
    }
    // A log with one stray NUL is still a log
    assert!(pipe(&["--logs"], &log).starts_with(b"error: disk full \0\ntick (x200)\n"));
}

#[test]
fn passthrough_pipes_stream_before_input_ends() {
    use std::io::{Read, Write};
    use std::process::Stdio;
    for args in [
        &["pipe", "--no-stats"][..],
        &["pipe", "--raw", "--no-stats"],
    ] {
        let mut child = trm_command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let chunk = "streamed line\n".repeat(1024);
        stdin.write_all(chunk.as_bytes()).unwrap();
        stdin.flush().unwrap();
        // Read the first output while stdin is still open
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut first = vec![0u8; 14];
            let got = stdout.read_exact(&mut first).map(|()| first);
            let _ = tx.send(got);
        });
        let first = rx.recv_timeout(std::time::Duration::from_secs(5));
        drop(stdin);
        let _ = child.wait();
        assert_eq!(
            first.ok().and_then(Result::ok).as_deref(),
            Some(&b"streamed line\n"[..]),
            "{args:?} waited for the end of input"
        );
    }
}

#[test]
fn json_passes_through_unless_a_summary_is_asked_for() {
    use std::io::Write;
    use std::process::Stdio;
    let run = |args: &[&str], input: &[u8]| {
        let mut child = trm_command()
            .args(args)
            .arg("--no-stats")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        let writer = std::thread::spawn(move || stdin.write_all(&input).unwrap());
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    // One failure near the end of 100 rows: the row a summary would not show
    let rows: Vec<String> = (0..100)
        .map(|i| {
            let status = if i == 93 { "FAILED" } else { "ok" };
            format!(r#"{{"id":{i},"status":"{status}","detail":"row number {i}"}}"#)
        })
        .collect();
    let json = format!("{{\"error\":null,\"rows\":[{}]}}\n", rows.join(",\n"));
    assert!(json.len() > 2048);
    for args in [&["pipe"][..], &["pipe", "--logs"]] {
        assert_eq!(run(args, json.as_bytes()), json, "{args:?}");
    }
    let summary = run(&["pipe", "--summary"], json.as_bytes());
    assert!(!summary.contains("FAILED"), "{summary}");
    assert!(summary.contains("sample"), "{summary}");
    assert!(summary.contains("not every row"), "{summary}");
    assert!(summary.contains("without --summary"), "{summary}");
    // Asking for everything wins
    for args in [
        &["pipe", "--summary", "--raw"][..],
        &["pipe", "--summary", "--all"],
    ] {
        assert_eq!(run(args, json.as_bytes()), json, "{args:?}");
    }
}

#[test]
fn a_table_is_previewed_only_when_a_summary_is_asked_for() {
    use std::io::Write;
    use std::process::Stdio;
    let run = |args: &[&str], input: &[u8]| {
        let mut child = trm_command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        let writer = std::thread::spawn(move || stdin.write_all(&input).unwrap());
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    // One failing row after the rows a preview shows (the first ten and the last three)
    let rows: String = (0..40)
        .map(|i| {
            format!(
                "| {i:<2} | {:<6} |\n",
                if i == 20 { "FAILED" } else { "ok" }
            )
        })
        .collect();
    let table = format!(
        "+----+--------+\n| id | status |\n+----+--------+\n{rows}+----+--------+\n40 rows in set\n"
    );
    // Bare `trm` reads standard input too
    for args in [&[][..], &["pipe"], &["pipe", "--logs"]] {
        assert_eq!(run(args, table.as_bytes()), table, "{args:?}");
    }
    let preview = run(&["pipe", "--summary"], table.as_bytes());
    assert!(!preview.contains("FAILED"), "{preview}");
    assert!(preview.contains("lines omitted"), "{preview}");
    assert!(preview.contains("a preview, not every line"), "{preview}");
    assert!(preview.contains("without --summary"), "{preview}");
    for args in [
        &["pipe", "--summary", "--raw"][..],
        &["pipe", "--summary", "--all"],
    ] {
        assert_eq!(run(args, table.as_bytes()), table, "{args:?}");
    }
}

#[test]
fn logs_that_are_not_utf8_keep_lines_that_differ_apart() {
    let mut input = b"start\n".to_vec();
    for _ in 0..20 {
        input.extend(b"open caf\xe9.txt\nopen caf\xe8.txt\nopen caf\xea.txt\n");
    }
    input.extend(b"end\n");
    assert_eq!(pipe(&["--logs"], &input), input);
    // Equal ones merge, and every byte of a line that is shown is as it was
    let same = [b"a\n".to_vec(), b"open caf\xe9.txt\n".repeat(20)].concat();
    let out = pipe(&["--logs"], &same);
    assert!(out.starts_with(b"a\nopen caf\xe9.txt (x20)\n[trm: "));
}

#[test]
fn the_limits_hold_for_input_that_is_not_utf8() {
    let mut input: Vec<u8> = (0..500)
        .flat_map(|i| format!("line {i}\n").into_bytes())
        .collect();
    input.extend(b"bad \xe9\n");
    input.extend(b"line\n".repeat(20));
    input.extend(b"last \xff\n");
    let out = pipe(&["--max-lines", "4"], &input);
    let shown = b"line 0\nline 1\n[trm: 499 of 522 lines omitted here \xe2\x80\x94 use --raw for all]\nline (x20)\nlast \xff\n";
    assert!(out == shown, "{}", String::from_utf8_lossy(&out));

    let table = [
        b"+----+\n|id|\n+----+\n".to_vec(),
        b"|\xe9 |\n".repeat(100),
        b"+----+\n".to_vec(),
    ]
    .concat();
    let out = pipe(&["--summary"], &table);
    assert!(out.starts_with(b"+----+\n|id|\n+----+\n|\xe9 |\n") && out.len() < table.len());
    assert!(String::from_utf8_lossy(&out).contains("(+87 lines omitted)"));
}

/// An app that shows the output, such as FreePaw, has no `--raw` to offer: it cuts the advice
/// off behind the word `omitted`.
#[test]
fn the_notices_of_a_shortened_log_keep_their_advice_behind_the_word_omitted() {
    let steps: String = (0..3000).map(|i| format!("step {i}\n")).collect();
    let failing = steps.replace("step 1200\n", "ERROR: boom\n");
    let repeated = "INFO tick\n".repeat(200);
    for input in [&steps, &failing, &repeated] {
        let out = String::from_utf8(pipe(&["--logs", "--no-stats"], input.as_bytes())).unwrap();
        let notices: Vec<_> = out.lines().filter(|line| line.contains("trm")).collect();
        assert!(notices.last().unwrap().ends_with(" — use --raw for all]"));
        for notice in notices {
            let before = notice.split(" — use --raw").next().unwrap();
            assert!(before.contains("omitted"), "{notice}");
        }
        assert_eq!(out.contains("ERROR: boom\n"), input.contains("ERROR"));
    }
}

fn pipe(args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut child = trm_command()
        .arg("pipe")
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), input).unwrap();
    child.wait_with_output().unwrap().stdout
}
