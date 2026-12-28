use super::*;

#[test]
fn native_option_values_that_look_like_trm_flags_are_kept() {
    let dir = temp_dir("slice_flag_values");
    fs::write(dir.join("--no-stats"), "1p\n").unwrap();
    fs::write(dir.join("input"), "first\nsecond\n").unwrap();
    for (tool, args) in [
        ("sed", &["-n", "-f", "--no-stats", "input"][..]),
        ("head", &["-n", "--raw", "input"]),
        ("tail", &["-c", "--all", "input"]),
    ] {
        let real = Command::new(tool)
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        let ours = trm_command()
            .arg(tool)
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(ours.stdout, real.stdout, "stdout: {tool} {args:?}");
        assert_eq!(ours.stderr, real.stderr, "stderr: {tool} {args:?}");
        assert_eq!(ours.status.code(), real.status.code(), "{tool} {args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// Run trm with stdout redirected to a file, as `trm … > file` does.
#[cfg(unix)]
fn saved(dir: &std::path::Path, args: &[&str]) -> Vec<u8> {
    let path = dir.join("saved.out");
    let out = trm_command()
        .args(args)
        .current_dir(dir)
        .stdout(fs::File::create(&path).unwrap())
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    fs::read(path).unwrap()
}

#[cfg(unix)]
#[test]
fn saved_files_get_exact_bytes_and_pipes_stay_trimmed() {
    let dir = temp_dir("saved_output");
    let repo = dir.join("repo");
    fs::create_dir_all(&repo).unwrap();
    let source: String = (0..120)
        .map(|i| {
            format!("// note {i}\nfn f{i}() {{\n    let a = {i};\n    println!(\"{{a}}\");\n}}\n")
        })
        .collect();
    let mut bytes = b"bin\0\xff\r\n".repeat(50);
    bytes.extend_from_slice(b"unterminated");
    fs::write(repo.join("c.rs"), &source).unwrap();
    fs::write(repo.join("bytes"), &bytes).unwrap();

    assert_eq!(saved(&repo, &["cat", "c.rs"]), source.as_bytes());
    assert_eq!(saved(&repo, &["cat", "bytes"]), bytes);
    assert_eq!(saved(&repo, &["read", "bytes"]), bytes);
    assert_eq!(saved(&repo, &["read", "--raw", "c.rs"]), source.as_bytes());
    assert_eq!(
        saved(&repo, &["cat", "bytes", "c.rs"]),
        [bytes.clone(), source.clone().into_bytes()].concat()
    );
    for args in [
        &["cat", "-n", "bytes"][..],
        &["cat", "--no-stats", "-s", "bytes"],
    ] {
        let real: Vec<&str> = args[1..]
            .iter()
            .copied()
            .filter(|a| *a != "--no-stats")
            .collect();
        assert_eq!(saved(&repo, args), native(&repo, "cat", &real), "{args:?}");
    }
    // Explicit selections are still honored
    let slice = saved(&repo, &["read", "-r", "10-20", "c.rs"]);
    assert_eq!(
        String::from_utf8(slice).unwrap(),
        source
            .lines()
            .skip(9)
            .take(11)
            .map(|l| format!("{l}\n"))
            .collect::<String>()
    );
    assert!(saved(&repo, &["read", "--outline", "c.rs"]).len() < source.len());

    // A redirected patch is the native one and applies cleanly, binary files included
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "a@b"],
        &["config", "user.name", "a"],
        &["config", "commit.gpgsign", "false"],
        &["add", "c.rs", "bytes"],
        &["commit", "-qm", "base"],
    ] {
        native(&repo, "git", args);
    }
    let changed = source.replace("let a", "let b");
    fs::write(repo.join("c.rs"), &changed).unwrap();
    let mut changed_bytes = bytes.clone();
    changed_bytes.extend_from_slice(b"\0more\xfe");
    fs::write(repo.join("bytes"), &changed_bytes).unwrap();
    let patch = saved(&repo, &["git", "diff", "--binary"]);
    assert_eq!(patch, native(&repo, "git", &["diff", "--binary"]));
    fs::write(dir.join("p.patch"), &patch).unwrap();
    native(&repo, "git", &["checkout", "-q", "c.rs", "bytes"]);
    assert_eq!(fs::read(repo.join("bytes")).unwrap(), bytes);
    native(&repo, "git", &["apply", "../p.patch"]);
    assert_eq!(fs::read_to_string(repo.join("c.rs")).unwrap(), changed);
    assert_eq!(fs::read(repo.join("bytes")).unwrap(), changed_bytes);

    for (program, args) in [
        ("git", &["status"][..]),
        ("git", &["log"]),
        ("ls", &["-l"]),
        ("find", &[".", "-name", "c.rs"]),
        ("rg", &["let", "c.rs"]),
        ("grep", &["let", "c.rs"]),
    ] {
        let mut ours = vec![program];
        ours.extend_from_slice(args);
        // saved.out must exist before listing, for both sides to see it
        fs::write(repo.join("saved.out"), "").unwrap();
        let got = saved(&repo, &ours);
        if program != "ls" {
            assert_eq!(got, native(&repo, program, args), "{ours:?}");
        } else {
            assert!(
                got.starts_with(b"total "),
                "{}",
                String::from_utf8_lossy(&got)
            );
        }
    }

    // Through a pipe, trimming still happens
    let piped = trm_command()
        .args(["read", "c.rs"])
        .current_dir(&repo)
        .output()
        .unwrap();
    let piped = String::from_utf8(piped.stdout).unwrap();
    assert!(piped.len() < changed.len(), "{piped}");
    assert!(piped.contains("[trm: outline"), "{piped}");

    // Every redirect to a file is a save, `>> f 2>&1` included. The one exception
    // is the capture file Claude Code names after its session.
    let session = "11111111-2222-3333-4444-555555555555";
    let uid = String::from_utf8(native(&dir, "id", &["-u"])).unwrap();
    let uid = uid.trim();
    // Claude's own layout, under the real temporary folder with a test-only project
    let project =
        std::path::PathBuf::from(format!("/tmp/claude-{uid}/trm-test-{}", std::process::id()));
    let tasks = project.join(session).join("tasks");
    let nested = project.join("extra").join(session).join("tasks");
    // The same names anywhere else are the user's files
    let lookalike = dir.join(format!("tmp/claude-{uid}/p/{session}/tasks"));
    let bare = dir.join(session).join("tasks");
    for folder in [&tasks, &nested, &lookalike, &bare] {
        fs::create_dir_all(folder).unwrap();
    }
    for (path, env, append, shared, exact) in [
        (dir.join("redirect.out"), Some(session), false, false, true),
        (dir.join("redirect.out"), Some(session), false, true, true),
        (dir.join("redirect.out"), Some(session), true, false, true),
        (dir.join("redirect.out"), Some(session), true, true, true),
        (dir.join("redirect.out"), None, true, true, true),
        (bare.join("b1.output"), Some(session), true, true, true),
        (lookalike.join("b1.output"), Some(session), true, true, true),
        (nested.join("b1.output"), Some(session), true, true, true),
        (tasks.join("b1.log"), Some(session), true, true, true),
        (tasks.join("b1.output"), None, true, true, true),
        (tasks.join("b1.output"), Some("another"), true, true, true),
        (tasks.join("b1.output"), Some(session), true, true, false),
    ] {
        let _ = fs::remove_file(&path);
        let file = fs::OpenOptions::new()
            .create(true)
            .append(append)
            .write(!append)
            .open(&path)
            .unwrap();
        let mut command = trm_command();
        command.args(["read", "c.rs"]).current_dir(&repo);
        match env {
            Some(id) => command.env("CLAUDE_CODE_SESSION_ID", id),
            None => command.env_remove("CLAUDE_CODE_SESSION_ID"),
        };
        if shared {
            command.stderr(file.try_clone().unwrap());
        } else {
            command.stderr(std::process::Stdio::null());
        }
        assert!(command.stdout(file).status().unwrap().success());
        let got = fs::read(&path).unwrap();
        assert_eq!(
            got == changed.as_bytes(),
            exact,
            "{path:?} env={env:?} append={append} shared={shared}"
        );
    }

    let _ = fs::remove_dir_all(&project);

    // `cat --raw` is exact through a pipe too
    for args in [
        &["cat", "--raw", "bytes"][..],
        &["cat", "bytes", "--raw"],
        &["cat", "--all", "--no-stats", "bytes"],
    ] {
        let out = trm_command()
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert_eq!(out.stdout, changed_bytes, "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn hint_appears_only_when_the_tool_rejects_a_passed_through_trm_flag() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("flag_hint");
    // Stand-ins printing the messages the real cargo and swift print
    for (tool, script) in [
        (
            "cargo",
            "case $1 in check) echo \"error: unexpected argument '--raw' found\" >&2;; *) echo oops >&2;; esac",
        ),
        (
            "swift",
            "case $1 in build) echo \"error: Unknown option '--no-stats'\" >&2;; *) echo \"error: no such file: --raw.swift\" >&2;; esac",
        ),
    ] {
        let path = dir.join(tool);
        fs::write(&path, format!("#!/bin/sh\n{script}\nexit 7\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "a@b"],
        &["config", "user.name", "a"],
        &["config", "commit.gpgsign", "false"],
    ] {
        native(&dir, "git", args);
    }
    fs::write(dir.join("f"), "one\n").unwrap();
    native(&dir, "git", &["add", "f"]);
    native(&dir, "git", &["commit", "-qm", "base"]);
    fs::write(dir.join("f"), "two\n").unwrap();

    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let real = |args: &[&str]| {
        Command::new(args[0])
            .args(&args[1..])
            .current_dir(&dir)
            .env("PATH", &path)
            .output()
            .unwrap()
    };
    let ours = |args: &[&str]| {
        trm_command()
            .args(args)
            .current_dir(&dir)
            .env("PATH", &path)
            .output()
            .unwrap()
    };

    for (args, flag) in [
        (&["git", "show", "-i", "--no-stats"][..], "--no-stats"),
        (&["git", "diff", "-R", "--no-stats"], "--no-stats"),
        (&["find", ".", "-empty", "--all"], "--all"),
        (&["cargo", "check", "--frobnicate", "--raw"], "--raw"),
        (&["swift", "build", "-Xfoo", "--no-stats"], "--no-stats"),
    ] {
        let expected = real(args);
        assert!(!expected.status.success(), "{args:?}");
        let got = ours(args);
        assert_eq!(got.status.code(), expected.status.code(), "{args:?}");
        let hint = format!(
            "trm: if {flag} was meant for trm, put it first: trm {} {flag} …\n",
            args[0]
        );
        let mut stderr = expected.stderr.clone();
        stderr.extend_from_slice(hint.as_bytes());
        assert_eq!(
            String::from_utf8_lossy(&got.stderr),
            String::from_utf8_lossy(&stderr),
            "{args:?}"
        );
    }

    // The flag is accepted, or the failure is about something else
    for args in [
        &["git", "diff", "--exit-code", "--raw"][..],
        &["git", "log", "--bogus-switch", "--no-stats"],
        &["git", "status", "-M", "--raw"],
        &["cargo", "run", "tool", "--raw"],
        &["swift", "run", "tool", "--raw"],
        &["ls", "-v", "missing-file"],
    ] {
        let expected = real(args);
        assert!(!expected.status.success(), "{args:?}");
        let got = ours(args);
        assert_eq!(got.status.code(), expected.status.code(), "{args:?}");
        let err = String::from_utf8_lossy(&got.stderr);
        assert!(!err.contains("meant for trm"), "{args:?}: {err}");
    }

    // Saved output runs the tool directly: its own error and nothing else
    let args = ["git", "log", "-i", "--no-stats"];
    let saved_out = trm_command()
        .args(args)
        .current_dir(&dir)
        .stdout(fs::File::create(dir.join("saved.out")).unwrap())
        .stderr(std::process::Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(saved_out.stderr, real(&args).stderr);
    let _ = fs::remove_dir_all(&dir);
}

/// Spawn `cmd`, read a single line, then close the read end while the child
/// still has output to write. Asserts the child itself exits 0 with no stderr.
/// Checking only the pipeline status would hide this when `pipefail` is off.
fn assert_closes_cleanly(mut cmd: Command) {
    use std::io::{BufRead, BufReader, Read};

    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdout = child.stdout.take().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert!(!line.is_empty(), "expected at least one line of output");
        // Dropping `reader` closes the pipe; the next write gets EPIPE.
    }

    let status = child.wait().unwrap();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();

    assert!(
        status.success(),
        "trm must exit 0 after the reader closes the pipe, got {status:?} (stderr: {stderr:?})"
    );
    assert!(
        stderr.is_empty(),
        "trm must not report a broken pipe, got stderr: {stderr:?}"
    );
}

/// `trm … | wc -l` counts what trm prints. It has to be what the tool itself prints.
#[cfg(unix)]
#[test]
fn another_command_reads_exact_output() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("piped_exact");
    let (repo, bin) = (dir.join("repo"), dir.join("bin"));
    fs::create_dir_all(repo.join("target")).unwrap();
    fs::create_dir_all(&bin).unwrap();
    let source: String = (0..400)
        .map(|i| {
            format!("// note {i}\nfn f{i}() {{\n    let a = {i};\n    println!(\"{{a}}\");\n}}\n")
        })
        .collect();
    fs::write(repo.join("c.rs"), &source).unwrap();
    for i in 0..30 {
        fs::write(repo.join(format!("target/built{i}.rs")), "let x = 1;\n").unwrap();
    }
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "a@b"],
        &["config", "user.name", "a"],
        &["config", "commit.gpgsign", "false"],
        &["add", "c.rs"],
        &["commit", "-qm", "base"],
    ] {
        native(&repo, "git", args);
    }
    for i in 0..25 {
        let message = format!("change {i}\n\nWhy it was made.");
        native(
            &repo,
            "git",
            &["commit", "-q", "--allow-empty", "-m", &message],
        );
    }
    fs::write(repo.join("c.rs"), source.replace("let a", "let b")).unwrap();
    // Builds print more than trm shows, and fail with their own status
    for (tool, passed, total) in [
        (
            "cargo",
            "test t$i ... ok",
            "test result: ok. 5 passed; 0 failed",
        ),
        (
            "swift",
            "✔ Test t$i() passed after 0.001 seconds.",
            "✔ Test run with 5 tests in 0 suites passed after 0.005 seconds.",
        ),
    ] {
        let path = bin.join(tool);
        let body = format!(
            "echo 'running 5 tests'\nfor i in 1 2 3 4 5; do echo \"{passed}\"; done\necho 'Building' >&2\n\
             echo '{total}'\nexit 3\n"
        );
        fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let run = |shell: &str, script: &str| {
        let out = common::test_command(shell)
            .env("PATH", &path)
            .env("T", env!("CARGO_BIN_EXE_trm"))
            .current_dir(&repo)
            .args(["-c", script])
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let shells: Vec<&str> = ["sh", "bash", "zsh"]
        .into_iter()
        .filter(|shell| Command::new(shell).args(["-c", ":"]).output().is_ok())
        .collect();
    for shell in shells {
        for (ours, native) in [
            ("rg -nH let c.rs", "rg -nH let c.rs"),
            ("rg --all -nH let c.rs", "rg -nH let c.rs"),
            ("rg -nH -C1 'note 7' c.rs", "rg -nH -C1 'note 7' c.rs"),
            ("read c.rs", "cat c.rs"),
            ("git log", "git log"),
            ("git show HEAD~25", "git show HEAD~25"),
            ("git diff", "git diff"),
            ("git status", "git status"),
            ("find . -name '*.rs'", "find . -name '*.rs'"),
            ("ls -la", "ls -la"),
            ("cargo test", "cargo test"),
            ("swift test", "swift test"),
        ] {
            let trimmed = run(shell, &format!("\"$T\" {ours}")).1;
            let exact = run(shell, &format!("command {native}")).1;
            assert!(
                trimmed.len() < exact.len(),
                "{shell}: {ours}: {trimmed:.200}"
            );
            // The way output reaches a command is the same for every tool: one tries them all
            let forms = [
                "@ | cat",
                "@ 2>&1 | cat",
                "x=$(@); echo $?; printf '%s\n' \"$x\"",
                "@ | wc -l",
                "@ | grep -c let",
                "@ | tail -3 | sort",
                "(@) | cat",
                "{ :; @; } | cat; :",
                "for i in 1 2; do @; done | cat",
                "@ | (cat; echo end)",
            ];
            let tried = if ours.starts_with("rg -nH let") {
                &forms[..]
            } else {
                &forms[..3]
            };
            for form in tried {
                let got = run(shell, &form.replace('@', &format!("\"$T\" {ours}")));
                let exact = run(shell, &form.replace('@', &format!("command {native}")));
                assert!(
                    got == exact,
                    "{shell}: {ours}: {form}: {:?} {:?} instead of {:?} {:?}: {:.200?} instead of {:.200?}",
                    got.0,
                    got.2,
                    exact.0,
                    exact.2,
                    got.1,
                    exact.1
                );
            }
        }
        // A program that opens the output as a file reads it like any other command
        if shell != "sh" {
            for form in [
                "cat <(@) | cat",
                "cat <(@)",
                "wc -c < <(@)",
                "cmp <(@) c.diff && echo same",
                "env cat <(@)",
                "cat <(env @)",
                "diff <(command git diff) <(@) && echo same",
                "@ > >(cat; echo end)",
                "env @ > >(cat)",
                "@ 2>&1 > >(cat | cat)",
                "python3 -c 'import sys; print(open(sys.argv[1]).read())' <(@)",
            ] {
                // The shell can still be itself, or already be the program that reads
                for _ in 0..5 {
                    let script = |tool: &str| {
                        format!("command git diff > c.diff; {}", form.replace('@', tool))
                    };
                    let got = run(shell, &script("\"$T\" git diff"));
                    let exact = run(shell, &script("git diff"));
                    assert!(got == exact, "{shell}: {form}: {:.200}", format!("{got:?}"));
                }
            }
            // The agent reads this one, whatever else runs
            for script in ["sleep 1 & \"$T\" git diff", "cat <(:); \"$T\" git diff"] {
                let ours = run(shell, script).1;
                assert!(
                    ours.contains("more diff lines"),
                    "{shell}: {script}: {ours:.200}"
                );
            }
        }
        // zsh copies the output to each of two files
        if shell == "zsh" {
            run(shell, "\"$T\" git diff > one > two; :");
            run(
                shell,
                "command git diff > exact; exec \"$T\" git diff > one > two",
            );
            let read = |name| fs::read(repo.join(name)).unwrap();
            // It goes on writing them after the command has ended
            let copied = || read("one") == read("exact") && read("two") == read("exact");
            let start = std::time::Instant::now();
            while !copied() && start.elapsed().as_secs() < 10 {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(copied());
        }
        // What was asked for is kept, and the agent's own output is still short
        for (script, lines) in [
            (r#""$T" rg --max 3 let c.rs | grep -c let"#, "3\n"),
            (r#""$T" read c.rs -r 1-7 | grep -c ''"#, "7\n"),
            (r#""$T" read c.rs --head 4 | grep -c ''"#, "4\n"),
        ] {
            assert_eq!(run(shell, script).1, lines, "{shell}: {script}");
        }
        let outline = run(shell, r#""$T" read --outline c.rs | cat"#).1;
        assert!(outline.contains("[trm: outline"), "{shell}: {outline}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn broken_pipe_stops_silently_with_success_status() {
    let dir = temp_dir("broken_pipe");
    let big = dir.join("big.log");
    let mut content = String::with_capacity(2 * 1024 * 1024);
    for i in 0..120_000 {
        content.push_str(&format!(
            "log line {i} with some padding to grow the file\n"
        ));
    }
    fs::write(&big, &content).unwrap();

    // Explicit write + flush path (`emit_and_log`).
    let mut read_cmd = trm_command();
    read_cmd.env("TRM_NO_TELEMETRY", "1").args([
        "read",
        big.to_str().unwrap(),
        "--raw",
        "--no-stats",
    ]);
    assert_closes_cleanly(read_cmd);

    // Raw stdin passthrough path.
    let mut pipe_cmd = trm_command();
    pipe_cmd
        .env("TRM_NO_TELEMETRY", "1")
        .arg("pipe")
        .stdin(std::process::Stdio::from(fs::File::open(&big).unwrap()));
    assert_closes_cleanly(pipe_cmd);

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_tool_killed_by_a_signal_gives_the_exit_status_a_shell_would() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("signal_status");
    fs::write(dir.join("f"), "x\n").unwrap();
    // `kill $$` ends the script itself: it exits by signal, not with a code
    let stand_in = |name: &str, body: &str| {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    // Each way a child's status is read: buffered, streamed, and the search and read runners
    let forms: [(&str, &[&str]); 5] = [
        ("git", &["git", "diff"]),
        ("cargo", &["cargo", "test"]),
        ("rg", &["rg", "x", "f"]),
        ("grep", &["grep", "--max", "5", "-n", "x", "f"]),
        ("head", &["head", "-n", "1", "f"]),
    ];
    for (tool, args) in forms {
        for (body, expected) in [
            ("kill -TERM $$", 143),
            ("kill -KILL $$", 137),
            // Not SIGINT: a shell makes its background jobs ignore it, this test included
            ("kill -ALRM $$", 142),
            ("exit 3", 3),
            ("exit 0", 0),
        ] {
            stand_in(tool, &format!("echo out\n{body}"));
            let out = trm_command()
                .args(args)
                .current_dir(&dir)
                .env("PATH", &path)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(expected), "{args:?} {body}");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

/// A signal sent to trm alone means the tool too.
#[cfg(unix)]
#[test]
fn a_stop_signal_reaches_the_tool() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::ExitStatusExt;
    let dir = temp_dir("stop_signal");
    fs::write(dir.join("f"), "x\n").unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    // Runs a stand-in for the tool, signals trm once it is up, and gives the tool's pid
    let stopped = |args: &[&str], body: &str, signal: &str| {
        let tool = dir.join(args[0]);
        fs::write(&tool, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        let pid = dir.join("pid");
        let _ = fs::remove_file(&pid);
        // As under `nohup`, a hangup is ignored from the start
        let child = common::test_command("sh")
            .args(["-c", "trap '' HUP; exec \"$0\" \"$@\"", trm_bin()])
            .args(args)
            .current_dir(&dir)
            .env("PATH", &path)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        let tool = loop {
            match fs::read_to_string(&pid) {
                Ok(pid) if pid.ends_with('\n') => break pid.trim().to_string(),
                _ => assert!(start.elapsed().as_secs() < 10, "{args:?}"),
            }
            thread::sleep(std::time::Duration::from_millis(20));
        };
        let kill = |signal: &str, pid: &str| {
            let out = Command::new("kill").args([signal, pid]).output().unwrap();
            out.status.success()
        };
        assert!(kill(signal, &child.id().to_string()));
        let out = child.wait_with_output().unwrap();
        // trm does not wait for it
        let start = std::time::Instant::now();
        while kill("-0", &tool) {
            assert!(start.elapsed().as_secs() < 10, "{args:?} still runs");
            thread::sleep(std::time::Duration::from_millis(20));
        }
        out
    };
    for args in [
        &["git", "diff"][..],
        &["cargo", "test"],
        &["swift", "build"],
        &["rg", "x", "f"],
        &["grep", "--max", "5", "x", "f"],
        &["cat", "f"],
        &["find", ".", "-name", "f"],
    ] {
        let out = stopped(args, "echo $$ > pid; exec sleep 30", "-TERM");
        assert_eq!(out.status.signal(), Some(15), "{args:?}");
    }
    // A signal that trm was started to ignore stays ignored
    let out = stopped(
        &["cargo", "build"],
        "echo $$ > pid; sleep 1; echo done",
        "-HUP",
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "done\n");
    let _ = fs::remove_dir_all(&dir);
}

/// trm can be writing to a reader that has stopped reading.
#[cfg(unix)]
#[test]
fn a_stop_signal_ends_trm_while_nobody_reads() {
    use std::os::unix::process::ExitStatusExt;
    let dir = temp_dir("stop_unread");
    fs::write(dir.join("big"), "a line\n".repeat(200_000)).unwrap();
    for args in [
        &["cat", "big"][..],
        &["grep", "--max", "150000", "a", "big"],
    ] {
        let mut child = trm_command()
            .args(args)
            .current_dir(&dir)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        thread::sleep(std::time::Duration::from_millis(500));
        let kill = Command::new("kill").arg(child.id().to_string()).status();
        assert!(kill.unwrap().success());
        let start = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(start.elapsed().as_secs() < 10, "{args:?}");
            thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(status.signal(), Some(15), "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// The terminal sends Ctrl-C to the tool too, and a second one would cut its clean-up short.
#[cfg(unix)]
#[test]
fn the_tool_gets_one_ctrl_c() {
    let (dir, path) = builds::fake_build_tools(
        "one_ctrl_c",
        "exec python3 -c \"\n\
         import time\n\
         log = open('log', 'w', buffering=1)\n\
         open('up', 'w')\n\
         try: time.sleep(20)\n\
         except KeyboardInterrupt:\n \
          for i in range(50): time.sleep(0.01)\n \
          print('cleaned', file=log)\"\n",
    );
    // A shell owns the terminal, as it does for a person, and outlives trm
    let shell = "trap : INT; \"$0\" cargo build; echo $? > code; \
                 while [ ! -e end ]; do sleep 0.05; done";
    let script = "import os, pty, signal, sys, threading, time\n\
        signal.signal(signal.SIGINT, signal.SIG_DFL)\n\
        signal.alarm(20)\n\
        pid, tty = pty.fork()\n\
        if pid == 0: os.execvp('sh', ['sh', '-c', sys.argv[2], sys.argv[1]])\n\
        def drain():\n \
         while os.read(tty, 1000): pass\n\
        threading.Thread(target=drain, daemon=True).start()\n\
        while not os.path.exists('up'): time.sleep(0.02)\n\
        time.sleep(0.2)\n\
        os.write(tty, b'\\x03')\n\
        end = time.time() + 10\n\
        read = lambda name: os.path.exists(name) and open(name).read()\n\
        while time.time() < end and not (read('code') and read('log')): time.sleep(0.02)\n\
        print(open('code').read() + open('log').read(), end='')\n\
        open('end', 'w')\n";
    let out = common::test_command("python3")
        .args(["-c", script, trm_bin(), shell])
        .current_dir(&dir)
        .env("PATH", &path)
        .output()
        .unwrap();
    // Ended by SIGINT, and the tool saw one
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "130\ncleaned\n",
        "{out:?}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn arguments_that_are_not_utf8_reach_the_tool() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let dir = temp_dir("not_utf8_arguments");
    fs::write(dir.join("f"), "x\n").unwrap();
    let run = |mut command: Command, args: &[&[u8]]| {
        let out = command
            .args(args.iter().map(|arg| OsStr::from_bytes(arg)))
            .current_dir(&dir)
            .output()
            .unwrap();
        (out.status.code(), out.stdout, out.stderr)
    };
    for args in [
        &[&b"find"[..], b".", b"-name", b"\xe9*"][..],
        &[b"rg", b"caf\xe9", b"."],
        &[b"grep", b"-a", b"caf\xe9", b"f"],
        &[b"cat", b"f", b"\xff.txt"],
        &[b"ls", b"\xff"],
        &[b"git", b"show", b"\xff"],
    ] {
        let tool = std::str::from_utf8(args[0]).unwrap();
        let native = run(common::test_command(tool), &args[1..]);
        assert_eq!(run(trm_command(), args), native, "{tool}");
        let own = [&args[..1], &[b"--no-stats", b"--raw"], &args[1..]].concat();
        assert_eq!(run(trm_command(), &own), native, "{tool}");
    }
    for args in [
        &[&b"read"[..], b"\xff"][..],
        &[b"\xff"],
        // grep would take it for its own limit
        &[b"grep", b"--max", b"1", b"\xff", b"f"],
    ] {
        let (code, stdout, stderr) = run(trm_command(), args);
        let error = String::from_utf8(stderr).unwrap();
        assert_eq!((code, stdout.len()), (Some(2), 0), "{error}");
        assert!(
            error.starts_with("trm: ") && error.contains("valid UTF-8"),
            "{error}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_command_in_csh_reads_exact_output() {
    let dir = temp_dir("piped_csh");
    let names: String = (0..200).map(|i| format!("file{i:03}\n")).collect();
    for name in names.lines() {
        fs::write(dir.join(name), "").unwrap();
    }
    for shell in ["csh", "tcsh"] {
        for form in ["@ | cat", "set x=`@`; echo $x | tr ' ' '\\n'"] {
            let script = form.replace('@', &format!("{} ls", trm_bin()));
            let Ok(out) = common::test_command(shell)
                .args(["-fc", &script])
                .current_dir(&dir)
                .output()
            else {
                continue; // Not installed
            };
            assert_eq!(
                String::from_utf8(out.stdout).unwrap(),
                names,
                "{shell}: {form}"
            );
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_wrapped_tool_without_arguments_is_the_tool() {
    let dir = temp_dir("no_arguments");
    for tool in ["git", "cargo"] {
        let native = common::test_command(tool)
            .current_dir(&dir)
            .output()
            .unwrap();
        let ours = trm_command().arg(tool).current_dir(&dir).output().unwrap();
        assert_eq!(ours.status, native.status, "{tool}");
        assert_eq!(ours.stdout, native.stdout, "{tool}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_tool_is_named() {
    let dir = temp_dir("missing_tool");
    for (args, error) in [
        (
            &["grep", "--max", "1", "x", "f"][..],
            "trm grep: 'grep' not found in PATH\n",
        ),
        (&["grep", "x", "f"], "trm grep: 'grep' not found in PATH\n"),
        (
            &["rg", "x", "f"],
            "trm rg: ripgrep ('rg') not found in PATH\n",
        ),
    ] {
        let out = trm_command().args(args).env("PATH", &dir).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), error, "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}
