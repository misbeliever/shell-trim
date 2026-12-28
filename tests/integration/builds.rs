use super::*;

#[cfg(unix)]
#[test]
fn untrimmed_and_raw_build_commands_are_the_native_tool() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = temp_dir("build_passthrough");
    // Writes to both streams, then waits for input before it can finish
    for tool in ["cargo", "swift", "swiftc"] {
        let path = dir.join(tool);
        fs::write(
            &path,
            "#!/bin/sh\necho \"out $*\"\necho err >&2\nread line\necho \"got $line\"\nexit 7\n",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let first_line = |stream: Box<dyn std::io::Read + Send>| {
        let (tx, rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let _ = tx.send(line);
            let mut rest = String::new();
            std::io::Read::read_to_string(&mut reader, &mut rest).unwrap();
            rest
        });
        (rx, reader)
    };

    for (args, forwarded) in [
        (&["cargo", "run"][..], "run"),
        (&["cargo", "run", "--", "--raw"], "run -- --raw"),
        (&["cargo", "fmt"], "fmt"),
        (&["cargo", "+nightly", "run"], "+nightly run"),
        (&["cargo", "test", "--raw"], "test"),
        (&["cargo", "--raw", "build"], "build"),
        (&["swift", "run", "tool"], "run tool"),
        (&["swift", "package", "describe"], "package describe"),
        (
            &["swift", "build", "--show-bin-path"],
            "build --show-bin-path",
        ),
        (&["swift", "test", "--raw"], "test"),
        (&["swiftc", "--raw", "a.swift"], "a.swift"),
    ] {
        let mut child = trm_command()
            .args(args)
            .current_dir(&dir)
            .env("PATH", &path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let (out, out_reader) = first_line(Box::new(child.stdout.take().unwrap()));
        let (err, err_reader) = first_line(Box::new(child.stderr.take().unwrap()));
        let wait = Duration::from_secs(10);
        let early = (out.recv_timeout(wait), err.recv_timeout(wait));
        let running = child.try_wait().unwrap().is_none();
        let _ = stdin.write_all(b"typed\n");
        drop(stdin);
        let status = child.wait().unwrap();
        assert_eq!(
            early,
            (Ok(format!("out {forwarded}\n")), Ok("err\n".to_string())),
            "{args:?}"
        );
        assert!(running, "{args:?} had already exited");
        assert_eq!(status.code(), Some(7), "{args:?}");
        assert_eq!(out_reader.join().unwrap(), "got typed\n", "{args:?}");
        assert_eq!(err_reader.join().unwrap(), "", "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn cargo_retries_match_only_the_previous_same_invocation() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("cargo_retry");
    let other_dir = dir.join("other");
    fs::create_dir_all(&other_dir).unwrap();
    let log = dir.join("events.jsonl");
    let cargo = dir.join("cargo");
    fs::write(
        &cargo,
        concat!(
            "#!/bin/sh\n",
            "printf '%s\\n' 'running 1 test' 'test example::one ... ok' ",
            "'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'\n",
        ),
    )
    .unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();

    let run = |cwd: &std::path::Path, args: &[&str]| {
        let out = telemetry_command(&log)
            .current_dir(cwd)
            .env("PATH", &dir)
            .env("TRM_AGENT", "codex")
            .env("TRM_SESSION", "cargo_retry")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };

    for _ in 0..3 {
        let trimmed = run(&dir, &["cargo", "test"]);
        assert!(!trimmed.contains("example::one"), "{trimmed}");
    }
    for (cwd, args) in [
        (&dir, &["cargo", "test", "--all", "--raw"][..]),
        (&other_dir, &["cargo", "test", "--raw"][..]),
    ] {
        let raw = run(cwd, args);
        assert!(raw.contains("example::one"), "{raw}");
    }
    let unmatched = run(&dir, &["stats", "--json"]);
    assert!(unmatched.contains(r#""trim_misses":0"#), "{unmatched}");

    for _ in 0..2 {
        run(&dir, &["cargo", "test", "--raw"]);
    }
    let matched = run(&dir, &["stats", "--json"]);
    assert!(matched.contains(r#""events":7"#), "{matched}");
    assert!(matched.contains(r#""trim_misses":1"#), "{matched}");

    let legacy_log = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| {
            let (before, fp_and_after) = line.split_once(r#","fp":"#).unwrap();
            let (_, after) = fp_and_after.split_once(r#","lang":"#).unwrap();
            format!(r#"{before},"lang":{after}"#) + "\n"
        })
        .collect::<String>();
    fs::write(&log, legacy_log).unwrap();
    let legacy = run(&dir, &["stats", "--json"]);
    assert!(legacy.contains(r#""events":7"#), "{legacy}");
    assert!(legacy.contains(r#""trim_misses":0"#), "{legacy}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cargo_test_trimming_works_live_and_preserves_summary() {
    let project = temp_dir("cargo_trim_fixture");
    fs::create_dir(project.join("src")).unwrap();
    fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"trim-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(
        project.join("src/lib.rs"),
        "#[test]\nfn fixture_passes() { assert_eq!(2 + 2, 4); }\n\
         #[test]\n#[ignore = \"needs network\"]\nfn fetches() {}\n\
         #[test]\n#[ignore = \"needs network\"]\nfn uploads() {}\n\
         #[test]\n#[ignore]\nfn waits() {}\n",
    )
    .unwrap();
    let out = trm_command()
        .current_dir(&project)
        .env("CARGO_TARGET_DIR", project.join("target"))
        .env_remove("TRM_QUIET_MS")
        .args(["cargo", "test", "--offline", "--lib"])
        .output()
        .unwrap();
    // A name that matches no test is said, not only `0 passed`
    let none = trm_command()
        .current_dir(&project)
        .env("CARGO_TARGET_DIR", project.join("target"))
        .args(["cargo", "test", "--offline", "--lib", "nosuchtest"])
        .output()
        .unwrap();
    fs::remove_dir_all(&project).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&none.stdout).trim(),
        "test result: ok. 0 passed; 0 failed; 4 filtered out"
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let diagnostics = format!(
        "status: {}\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status
    );
    assert!(out.status.success(), "{diagnostics}");
    assert_eq!(
        stdout.trim(),
        "test result: ok. 1 passed; 0 failed; 3 ignored\n  2 ignored: needs network",
        "{diagnostics}"
    );
    assert!(!stderr.contains("Compiling "), "{diagnostics}");
    assert!(!stderr.contains("fixture_passes"), "{diagnostics}");
}

#[cfg(unix)]
#[test]
fn a_failing_build_script_shows_all_its_output_live() {
    let project = temp_dir("cargo_build_script_fixture");
    fs::create_dir(project.join("src")).unwrap();
    fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"bs-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(project.join("src/main.rs"), "fn main() {}\n").unwrap();
    // Lines a configure step prints, each starting with a word Cargo uses
    let printed = [
        "Running `cc -c foo.c`",
        " Compiling demo v0.1.0 (/w)",
        "Downloaded libfoo v1.2.3",
        "Checking for libfoo... not found",
        "Compiling native code failed",
        "Updating config",
    ];
    let body: String = printed
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let print = if i < 3 { "println" } else { "eprintln" };
            format!("    {print}!({line:?});\n")
        })
        .collect();
    fs::write(
        project.join("build.rs"),
        format!("fn main() {{\n{body}    panic!(\"missing libfoo\");\n}}\n"),
    )
    .unwrap();
    let target = project.join("target");
    let separate = trm_command()
        .current_dir(&project)
        .env("CARGO_TARGET_DIR", &target)
        .args(["cargo", "build", "--offline"])
        .output()
        .unwrap();
    // Both streams through one pipe, as in an agent's capture
    let merged = common::test_command("sh")
        .current_dir(&project)
        .env("CARGO_TARGET_DIR", &target)
        .args(["-c", &format!("'{}' cargo build --offline 2>&1", trm_bin())])
        .output()
        .unwrap();
    fs::remove_dir_all(&project).unwrap();

    for (label, out, text) in [
        ("stderr", &separate, &separate.stderr),
        ("merged", &merged, &merged.stdout),
    ] {
        let text = String::from_utf8_lossy(text);
        assert_eq!(out.status.code(), Some(101), "{label}:\n{text}");
        for line in printed {
            assert!(
                text.contains(&format!("  {line}\n")),
                "{label}: {line}\n{text}"
            );
        }
        assert!(text.contains("missing libfoo"), "{label}:\n{text}");
        assert!(!text.contains("Compiling bs-fixture"), "{label}:\n{text}");
    }
}

/// A stand-in `cargo` and `swift`, run by `sh`, and the `PATH` that finds them.
#[cfg(unix)]
pub(super) fn fake_build_tools(label: &str, script: &str) -> (PathBuf, String) {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir(label);
    for tool in ["cargo", "swift"] {
        let path = dir.join(tool);
        fs::write(&path, format!("#!/bin/sh\n{script}")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    (dir, path)
}

/// Collect a stream in the background, so a test can look while the child runs.
#[cfg(unix)]
fn collect(
    mut stream: impl std::io::Read + Send + 'static,
) -> (
    std::sync::Arc<std::sync::Mutex<String>>,
    std::thread::JoinHandle<()>,
) {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let shared = seen.clone();
    let reader = std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(n @ 1..) = stream.read(&mut chunk) {
            let text = String::from_utf8_lossy(&chunk[..n]).into_owned();
            shared.lock().unwrap().push_str(&text);
        }
    });
    (seen, reader)
}

#[cfg(unix)]
fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    let start = std::time::Instant::now();
    while !done() {
        if start.elapsed() > std::time::Duration::from_secs(10) {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    true
}

#[cfg(unix)]
#[test]
fn a_stalled_build_has_already_shown_its_diagnostics() {
    use std::process::Stdio;
    // Progress, a diagnostic on stderr and a failure on stdout, then a stall
    let (dir, path) = fake_build_tools(
        "build_stall",
        "echo '   Compiling dep v1.0.0' >&2\necho '[1/2] Compiling Dep' >&2\n\
         echo 'error: broken here' >&2\necho '  --> src/lib.rs:1:1' >&2\n\
         echo 'running 2 tests'\necho 'test a ... ok'\necho 'test b ... FAILED'\n\
         while [ ! -e go ]; do sleep 0.05; done\nexit 7\n",
    );
    for args in [
        &["cargo", "build"][..],
        &["cargo", "test"],
        &["swift", "build"],
        &["swift", "test"],
    ] {
        let _ = fs::remove_file(dir.join("go"));
        let mut child = trm_command()
            .args(args)
            .current_dir(&dir)
            .env("PATH", &path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (out, out_reader) = collect(child.stdout.take().unwrap());
        let (err, err_reader) = collect(child.stderr.take().unwrap());
        let early = wait_until(|| {
            err.lock().unwrap().contains("--> src/lib.rs:1:1")
                && out.lock().unwrap().contains("test b ... FAILED")
        });
        let running = child.try_wait().unwrap().is_none();
        fs::write(dir.join("go"), "").unwrap();
        let status = child.wait().unwrap();
        out_reader.join().unwrap();
        err_reader.join().unwrap();
        assert!(early && running, "{args:?}");
        assert_eq!(status.code(), Some(7), "{args:?}");
        let (out, err) = (out.lock().unwrap(), err.lock().unwrap());
        assert!(err.contains("error: broken here"), "{args:?}: {err}");
        assert!(!out.contains("broken here"), "{args:?}: {out}");
        let progress = if args[0] == "cargo" {
            "Compiling dep"
        } else {
            "[1/2]"
        };
        assert!(!err.contains(progress), "{args:?}: {err}");
        assert_eq!(
            out.contains("test a ... ok"),
            args != ["cargo", "test"],
            "{args:?}: {out}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_quiet_build_shows_its_unfinished_line_then_its_last_progress() {
    use std::process::Stdio;
    let (dir, path) = fake_build_tools(
        "build_quiet",
        "echo '   Compiling stuck v1.0.0' >&2\nprintf 'test slow ... '\n\
         while [ ! -e go ]; do sleep 0.05; done\necho ok\n\
         while [ ! -e end ]; do sleep 0.05; done\n",
    );
    let mut child = trm_command()
        .args(["cargo", "test"])
        .current_dir(&dir)
        .env("PATH", &path)
        .env("TRM_QUIET_MS", "100")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (out, out_reader) = collect(child.stdout.take().unwrap());
    let (err, err_reader) = collect(child.stderr.take().unwrap());
    let partial = wait_until(|| out.lock().unwrap().contains("slow"));
    std::thread::sleep(std::time::Duration::from_millis(500));
    let held = err.lock().unwrap().is_empty();
    fs::write(dir.join("go"), "").unwrap();
    let noticed = wait_until(|| err.lock().unwrap().contains("Compiling stuck"));
    // Several more quiet periods must not repeat the notice
    std::thread::sleep(std::time::Duration::from_millis(500));
    let running = child.try_wait().unwrap().is_none();
    fs::write(dir.join("end"), "").unwrap();
    assert!(child.wait().unwrap().success());
    out_reader.join().unwrap();
    err_reader.join().unwrap();
    assert!(partial && held && noticed && running);
    assert_eq!(*out.lock().unwrap(), "test slow ... ok\n");
    let err = err.lock().unwrap();
    assert_eq!(err.matches("[trm: no output for").count(), 1, "{err}");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn build_streams_are_drained_together() {
    // Each stream alone overflows a pipe, one after the other
    let (dir, path) = fake_build_tools(
        "build_drain",
        "i=0; while [ $i -lt 4000 ]; do echo \"error: number $i padded padded padded\" >&2; i=$((i+1)); done\n\
         i=0; while [ $i -lt 4000 ]; do echo \"output number $i padded padded padded\"; i=$((i+1)); done\n",
    );
    let out = trm_command()
        .args(["cargo", "build"])
        .current_dir(&dir)
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(out.status.success());
    for stream in [out.stdout, out.stderr] {
        assert!(stream.len() > 100_000);
        assert_eq!(String::from_utf8(stream).unwrap().lines().count(), 4000);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_build_keeps_its_exit_status_when_the_reader_leaves() {
    use std::process::Stdio;
    let (dir, path) = fake_build_tools(
        "build_closed",
        "i=0; while [ $i -lt 4000 ]; do echo \"output number $i padded padded padded\"; i=$((i+1)); done\n\
         : > finished\nexit 7\n",
    );
    let mut child = trm_command()
        .args(["cargo", "build"])
        .current_dir(&dir)
        .env("PATH", &path)
        .stdout(Stdio::piped())
        // Not that of the test run, which can be a file
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    assert_eq!(child.wait().unwrap().code(), Some(7));
    assert!(dir.join("finished").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn the_quiet_notice_never_splits_a_stderr_line() {
    use std::process::Stdio;
    // Pauses in the middle of a line that also rejects a forwarded flag
    let (dir, path) = fake_build_tools(
        "build_split",
        "echo '   Compiling dep v1.0.0' >&2\nprintf \"error: unexpected argument '--no-sta\" >&2\n\
         while [ ! -e go ]; do sleep 0.05; done\necho \"ts' found\" >&2\n\
         while [ ! -e end ]; do sleep 0.05; done\nexit 1\n",
    );
    let mut child = trm_command()
        .args(["cargo", "build", "--frobnicate", "--no-stats"])
        .current_dir(&dir)
        .env("PATH", &path)
        .env("TRM_QUIET_MS", "100")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (err, err_reader) = collect(child.stderr.take().unwrap());
    let partial = wait_until(|| err.lock().unwrap().contains("--no-sta"));
    std::thread::sleep(std::time::Duration::from_millis(500));
    fs::write(dir.join("go"), "").unwrap();
    let noticed = wait_until(|| err.lock().unwrap().contains("Compiling dep"));
    fs::write(dir.join("end"), "").unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1));
    err_reader.join().unwrap();
    assert!(partial && noticed);
    assert_eq!(
        *err.lock().unwrap(),
        "error: unexpected argument '--no-stats' found\n\
         [trm: no output for 0s; last hidden lines:]\n   Compiling dep v1.0.0\n\
         trm: if --no-stats was meant for trm, put it first: trm cargo --no-stats …\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn the_totals_start_a_new_line_after_a_very_long_unfinished_one() {
    let (dir, path) = fake_build_tools(
        "build_totals",
        "printf 'running 1 test\\ntest a ... ok\\n\\ntest result: ok. 1 passed; 0 failed; 0 ignored\\n'\n\
         head -c 200000 /dev/zero | tr '\\0' x\n",
    );
    let out = trm_command()
        .args(["cargo", "test"])
        .current_dir(&dir)
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(out.status.success());
    let expected = format!(
        "{}\ntest result: ok. 1 passed; 0 failed\n",
        "x".repeat(200000)
    );
    assert!(out.stdout == expected.as_bytes());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn merged_output_keeps_an_unfinished_line_whole() {
    for redirect in ["", " >&2"] {
        // Progress, half a line, a pause, the rest, and an unfinished last line
        let (dir, path) = fake_build_tools(
            "build_merged",
            &format!(
                "echo '   Compiling dep v1.0.0' >&2\nprintf 'diagnostic: spl'{redirect}\n\
                 while [ ! -e go ]; do sleep 0.05; done\necho 'it message'{redirect}\n\
                 while [ ! -e end ]; do sleep 0.05; done\nprintf 'last words' >&2\nexit 1\n"
            ),
        );
        let (reader, writer) = std::io::pipe().unwrap();
        // The command holds the writers: drop it, or the reader never sees the end
        let mut child = {
            let mut command = trm_command();
            command
                .args(["cargo", "test"])
                .current_dir(&dir)
                .env("PATH", &path)
                .env("TRM_QUIET_MS", "100")
                .stdout(writer.try_clone().unwrap())
                .stderr(writer);
            command.spawn().unwrap()
        };
        let (seen, seen_reader) = collect(reader);
        let partial = wait_until(|| seen.lock().unwrap().contains("diagnostic: spl"));
        std::thread::sleep(std::time::Duration::from_millis(500));
        fs::write(dir.join("go"), "").unwrap();
        let noticed = wait_until(|| seen.lock().unwrap().contains("Compiling dep"));
        fs::write(dir.join("end"), "").unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(1));
        seen_reader.join().unwrap();
        assert!(partial && noticed, "{redirect:?}");
        assert_eq!(
            *seen.lock().unwrap(),
            "diagnostic: split message\n\
             [trm: no output for 0s; last hidden lines:]\n   Compiling dep v1.0.0\n\
             last words\n",
            "{redirect:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

/// A test can start a server and leave it running. It holds the pipe the tool wrote to.
#[cfg(unix)]
#[test]
fn a_build_ends_with_the_tool_and_not_with_what_it_left_running() {
    let own: String = (0..3000).map(|i| format!("own line {i}\n")).collect();
    for left in ["sleep 90", "while :; do echo more; sleep 0.05; done", "yes"] {
        let (dir, path) = fake_build_tools(
            "build_left_running",
            // The one left running comes second: two writers can split each other's lines
            &format!("cat own\n({left}) &\necho 'error: last' >&2\nexit 3\n"),
        );
        fs::write(dir.join("own"), &own).unwrap();
        for (tool, redirect) in [("cargo", ""), ("swift", ""), ("cargo", " 2>&1")] {
            let start = std::time::Instant::now();
            let out = common::test_command("sh")
                .args(["-c", &format!("'{}' {tool} test{redirect}", trm_bin())])
                .current_dir(&dir)
                .env("PATH", &path)
                .output()
                .unwrap();
            assert!(start.elapsed().as_secs() < 60, "{left}: {tool}{redirect}");
            assert_eq!(out.status.code(), Some(3), "{left}: {tool}{redirect}");
            let stdout = String::from_utf8(out.stdout).unwrap();
            let stderr = String::from_utf8(out.stderr).unwrap();
            let shown: String = stdout
                .split_inclusive('\n')
                .filter(|line| line.starts_with("own line"))
                .collect();
            assert!(shown == own, "{left}: {tool}{redirect}: {}", shown.len());
            let last = if redirect.is_empty() {
                &stderr
            } else {
                &stdout
            };
            assert!(last.contains("error: last\n"), "{left}: {last:.300}");
            assert!(
                last.ends_with(
                    "[trm: did not wait for a process that this command left running]\n"
                ),
                "{left}: {last:.300}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Such a line is printed as it comes, but what it ends with still counts.
#[cfg(unix)]
#[test]
fn a_very_long_line_ends_or_begins_a_test_run_like_any_other() {
    let long = "head -c 200000 /dev/zero | tr '\\0' x\n";
    for (script, lost) in [
        (
            format!(
                "echo '◇ Test run started.'\necho '◇ Test a() started.'\n{long}\
                 echo '✔ Test run with 1 test in 0 suites passed after 0.001 seconds.'\n"
            ),
            false,
        ),
        (
            format!(
                "{long}echo '◇ Test run started.'\necho '◇ Test a() started.'\n\
                 echo 'T.swift:6: Fatal error: t'\nexit 1\n"
            ),
            true,
        ),
    ] {
        let (dir, path) = fake_build_tools("build_long_line", &script);
        let out = trm_command()
            .args(["swift", "test"])
            .current_dir(&dir)
            .env("PATH", &path)
            .output()
            .unwrap();
        let shown = String::from_utf8(out.stdout).unwrap();
        assert_eq!(shown.matches('x').count(), 200000);
        assert_eq!(
            shown.contains("1 Swift Testing test began in a run without a total"),
            lost,
            "{}",
            shown.replace('x', "")
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

/// Build tools print most of their output on stderr, so a saved or counted stderr is
/// complete too.
#[cfg(unix)]
#[test]
fn a_saved_stderr_is_the_tools_own() {
    let progress = "   Compiling a v1.0.0\n   Compiling b v1.0.0\n";
    let (dir, path) = fake_build_tools(
        "build_saved_stderr",
        "printf '   Compiling a v1.0.0\\n   Compiling b v1.0.0\\n' >&2\n",
    );
    for (form, exact) in [
        ("@ 2> log; cat log", true),
        ("@ 2>> log >&2; cat log", true),
        ("@ 2>&1 >/dev/null | cat", true),
        ("x=$(@ 2>&1 >/dev/null); echo \"$x\"", true),
        ("@ 2>&1", false),
        ("@", false),
        ("@ 2>/dev/null", false),
        ("@ >/dev/null", false),
    ] {
        let _ = fs::remove_file(dir.join("log"));
        let out = common::test_command("sh")
            .args([
                "-c",
                &form.replace('@', &format!("'{}' cargo build", trm_bin())),
            ])
            .current_dir(&dir)
            .env("PATH", &path)
            .output()
            .unwrap();
        let shown = [out.stdout, out.stderr].concat();
        let expected = if exact { progress } else { "" };
        assert_eq!(String::from_utf8(shown).unwrap(), expected, "{form}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn cargo_forms_of_test_are_shortened_unless_the_tests_print_their_output() {
    let (dir, path) = fake_build_tools(
        "cargo_forms",
        "test \"$CARGO_TERM_QUIET\" = true && line=. || line='test a ... ok'\nprintf '\\nrunning 1 test\\n%s\\n\\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\\n\\n' \"$line\"\n",
    );
    let (project, home) = (dir.join("project/sub"), dir.join("home"));
    fs::create_dir_all(project.join("other")).unwrap();
    fs::create_dir_all(&home).unwrap();
    let run = |args: &[&str], quiet: &str| {
        let out = trm_command()
            .arg("cargo")
            .args(args)
            .current_dir(&project)
            .env("PATH", &path)
            .env("CARGO_HOME", &home)
            .env("CARGO_TERM_QUIET", quiet)
            .env_remove("RUST_TEST_NOCAPTURE")
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let stdout = |args: &[&str]| run(args, "false");
    let hook = |agent: &str, input: &str| {
        let file = dir.join("input.json");
        fs::write(&file, input).unwrap();
        let out = trm_command()
            .args(["hook", agent])
            .current_dir(&project)
            .env("CARGO_HOME", &home)
            .env_remove("RUST_TEST_NOCAPTURE")
            .stdin(fs::File::open(&file).unwrap())
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let total = "test result: ok. 1 passed; 0 failed\n";
    // As with `-q`, the tests have marks instead of names
    assert_eq!(run(&["test"], "true"), total);
    for args in [
        &["test"][..],
        &["t"],
        &["+nightly", "test"],
        &["--locked", "--color", "never", "test"],
        &["-C", "other", "t", "--", "--test-threads=1"],
    ] {
        assert_eq!(stdout(args), total, "{args:?}");
    }
    let native = stdout(&["--raw", "test"]);
    let extra = "env.RUST_TEST_NOCAPTURE = \"1\"\n";
    fs::write(project.join("extra.toml"), extra).unwrap();
    for args in [
        &["test", "--", "--fail-fast"][..],
        &["--config", "env.RUST_TEST_NOCAPTURE='1'", "test"],
        &["--unknown", "test"],
        &["--config", "extra.toml", "test"],
        &["--config=extra.toml", "test"],
        &["test", "--config", "../sub/extra.toml"],
        // Not a file that can be read twice
        &["test", "--config", "/dev/null"],
    ] {
        assert_eq!(stdout(args), native, "{args:?}");
    }
    // Cargo sets the variables of its configuration for the tests
    for (folder, args) in [
        (dir.join("project/.cargo"), &["test"][..]),
        (home.clone(), &["test"]),
        (project.join("other/.cargo"), &["-C", "other", "test"]),
    ] {
        for name in ["config.toml", "config"] {
            fs::create_dir_all(&folder).unwrap();
            let file = folder.join(name);
            fs::write(&file, "[env]\nRUST_TEST_NOCAPTURE = \"1\"\n").unwrap();
            assert_eq!(stdout(args), native, "{file:?}");
            // The hooks add `trm` in vain there, but not where that has a price
            let command = format!("cargo {}", args.join(" "));
            for (mode, rewrites) in [("default", true), ("auto", false)] {
                let input = format!(
                    r#"{{"permission_mode":"{mode}","tool_input":{{"command":"{command}"}}}}"#
                );
                assert_eq!(hook("claude", &input).contains("trm cargo"), rewrites);
            }
            let input = format!(
                r#"{{"toolCall":{{"name":"run_command","args":{{"CommandLine":"{command}"}}}}}}"#
            );
            assert!(!hook("agy", &input).contains("trm cargo"), "{file:?}");
            fs::remove_file(&file).unwrap();
            assert_eq!(stdout(args), total, "{file:?}");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn only_the_subcommand_of_a_build_tool_is_recorded() {
    let (dir, path) = fake_build_tools("build_event", "echo done\n");
    let log = dir.join("events.jsonl");
    for (args, key) in [
        (
            &["cargo", "--config=registries.x.token=\"SECRET\"", "build"][..],
            "cargo:build",
        ),
        (
            &["cargo", "--config", "x.token=\"SECRET\"", "+SECRET"],
            "cargo:other",
        ),
        (&["cargo", "+nightly", "--locked", "test"], "cargo:test"),
        (&["cargo", "--SECRET", "build"], "cargo:other"),
        (&["cargo", "my-tool", "SECRET"], "cargo:my-tool"),
        (&["swift", "-DSECRET"], "swift:other"),
        (&["swift", "build"], "swift:build"),
    ] {
        let _ = fs::remove_file(&log);
        let out = telemetry_command(&log)
            .args(args)
            .current_dir(&dir)
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        let event = fs::read_to_string(&log).unwrap();
        assert!(event.contains(&format!("\"path\":\"{key}\"")), "{event}");
        assert!(!event.contains("SECRET"), "{event}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// Tests that start their own program again, or print what looks like a run, with the real
/// Cargo, from two pipes and from one.
#[cfg(unix)]
#[test]
fn what_a_tests_child_prints_is_shown_and_not_counted_live() {
    let project = temp_dir("cargo_child_fixture");
    fs::create_dir_all(project.join("tests")).unwrap();
    fs::create_dir(project.join("src")).unwrap();
    fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"child-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(project.join("src/lib.rs"), "").unwrap();
    fs::write(
        project.join("tests/again.rs"),
        "#[test]\nfn a() {\n\
         \x20   if std::env::var(\"CHILD\").is_ok() { panic!(\"inner\") }\n\
         \x20   let program = std::env::current_exe().unwrap();\n\
         \x20   let out = std::process::Command::new(program).args([\"--exact\", \"a\"]).env(\"CHILD\", \"1\").output().unwrap();\n\
         \x20   panic!(\"child:\\n{}\\nline 1\\n\\nline 2\", String::from_utf8_lossy(&out.stdout));\n}\n",
    )
    .unwrap();
    let text = "running 3 tests\ntest result: FAILED. 0 passed; 1 failed\n....\n";
    fs::write(
        project.join("tests/print.rs"),
        format!("#[test]\nfn a() {{\n    assert!(std::process::Command::new(\"printf\").arg({text:?}).status().unwrap().success());\n}}\n"),
    )
    .unwrap();
    let run = |test: &str, merged: bool| {
        let redirect = if merged { " 2>&1" } else { "" };
        let out = common::test_command("sh")
            .current_dir(&project)
            .env("CARGO_TARGET_DIR", project.join("target"))
            .env_remove("RUST_TEST_NOCAPTURE")
            .args([
                "-c",
                &format!(
                    "'{}' cargo test --offline --test {test}{redirect}",
                    trm_bin()
                ),
            ])
            .output()
            .unwrap();
        (out.status.success(), String::from_utf8(out.stdout).unwrap())
    };
    let results: Vec<_> = [
        ("again", false),
        ("again", true),
        ("print", false),
        ("print", true),
    ]
    .map(|(test, merged)| run(test, merged))
    .into();
    fs::remove_dir_all(&project).unwrap();
    for (success, out) in &results[..2] {
        assert!(!success, "{out}");
        assert!(
            out.contains("    a\n\ntest result: FAILED. 0 passed; 1 failed; 0 ignored;"),
            "{out}"
        );
        assert!(out.contains("\nline 1\n\nline 2\n"), "{out}");
        assert!(
            out.ends_with("\ntest result: FAILED. 0 passed; 1 failed\n"),
            "{out}"
        );
    }
    for (success, out) in &results[2..] {
        assert!(success, "{out}");
        assert!(out.contains(text), "{out}");
        assert!(
            out.ends_with("\ntest result: ok. 1 passed; 0 failed\n"),
            "{out}"
        );
    }
}
