use super::*;

#[test]
fn compact_status_and_log_count_as_use_but_claim_no_savings() {
    let dir = temp_dir("git_no_guesses");
    let log = dir.join("events.jsonl");
    let repo = dir.join("repo");
    fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "a@b"]);
    git(&["config", "user.name", "a"]);
    git(&["config", "commit.gpgsign", "false"]);
    let lines = |word: &str| -> String { (0..300).map(|i| format!("{word} {i}\n")).collect() };
    fs::write(repo.join("f"), lines("old")).unwrap();
    git(&["add", "f"]);
    git(&["commit", "-qm", "base"]);
    fs::write(repo.join("f"), lines("new")).unwrap();
    // Recorded by an older version with guessed original sizes
    let guessed = |path: &str| {
        format!(
            "{{\"ts\":5,\"cmd\":\"git\",\"path\":\"{path}\",\"lang\":\"git\",\"req_mode\":\"auto\",\"eff_mode\":\"trimmed\",\"total_lines\":10,\"raw_bytes\":5000,\"out_bytes\":100,\"raw_tokens\":1352,\"out_tokens\":28}}\n"
        )
    };
    fs::write(&log, guessed("git:status") + &guessed("git:log")).unwrap();
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let stats = || run(&["stats", "--json"]);
    let old = stats();
    assert!(old.contains(r#""events":2"#), "{old}");
    assert!(old.contains(r#""gross_saved_tokens":0"#), "{old}");

    run(&["git", "status"]);
    run(&["git", "log"]);
    let summaries = stats();
    assert!(summaries.contains(r#""events":4"#), "{summaries}");
    assert!(
        summaries.contains(r#""gross_saved_tokens":0"#),
        "{summaries}"
    );
    let stored = fs::read_to_string(&log).unwrap();
    for line in stored.lines().skip(2) {
        let field = |name: &str| {
            let rest = line.split(&format!("\"{name}\":")).nth(1).unwrap();
            rest.split([',', '}']).next().unwrap().to_string()
        };
        assert_eq!(field("raw_bytes"), field("out_bytes"), "{line}");
        // The log leaves something out, and a raw one after it says that it was missed
        if field("path") == "\"git:log\"" {
            assert_eq!(field("eff_mode"), "\"trimmed\"", "{line}");
        }
    }

    // The diff is compared with the output git really produced
    run(&["git", "diff"]);
    let diffed = stats();
    assert!(diffed.contains(r#""events":5"#), "{diffed}");
    assert!(!diffed.contains(r#""gross_saved_tokens":0"#), "{diffed}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn git_diff_trailing_all_and_raw_return_full_diff() {
    let dir = temp_dir("git_diff_flags");
    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    run_git(&["init", "-q"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test"]);

    let file = dir.join("big.txt");
    fs::write(&file, "line0\n").unwrap();
    run_git(&["add", "big.txt"]);
    run_git(&["commit", "-q", "-m", "init"]);

    // Modify with >120 added lines so default `trm git diff` caps it
    let mut updated = String::from("line0\n");
    for i in 1..=150 {
        updated.push_str(&format!("added_line_{i}\n"));
    }
    fs::write(&file, &updated).unwrap();

    let capped = trm_command()
        .current_dir(&dir)
        .args(["git", "diff", "--no-stats"])
        .output()
        .unwrap();
    assert!(capped.status.success());
    let capped_s = String::from_utf8(capped.stdout).unwrap();
    assert!(
        capped_s
            .ends_with("[trm: diff cut — full: `trm git --all diff -- ':(top,literal)big.txt'`]\n"),
        "expected cap hint: {capped_s}"
    );
    assert!(!capped_s.contains("added_line_150"));

    // Following the hint: `trm git diff --all` must NOT return empty output
    let all = trm_command()
        .current_dir(&dir)
        .args(["git", "diff", "--all", "--no-stats"])
        .output()
        .unwrap();
    assert!(all.status.success());
    let all_s = String::from_utf8(all.stdout).unwrap();
    assert!(
        all_s.contains("+added_line_150"),
        "git diff --all missing changes: {all_s}"
    );

    // Following the hint: `trm git diff --raw` must return full unified diff, not git --raw format
    let raw = trm_command()
        .current_dir(&dir)
        .args(["git", "diff", "--raw", "--no-stats"])
        .output()
        .unwrap();
    assert!(raw.status.success());
    let raw_s = String::from_utf8(raw.stdout).unwrap();
    assert!(
        raw_s.contains("diff --git"),
        "git diff --raw should be raw unified diff: {raw_s}"
    );
    assert!(
        raw_s.contains("+added_line_150"),
        "git diff --raw missing changes: {raw_s}"
    );

    // From another folder, `-C dir` gets the same trimmed diff, and `--raw` the whole one
    let outside = dir.parent().unwrap();
    let repo = dir.to_str().unwrap();
    let elsewhere = |extra: &[&str]| {
        let out = trm_command()
            .current_dir(outside)
            .args(["git"])
            .args(extra)
            .args(["-C", repo, "diff", "--no-stats"])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let command = format!("trm git --all -C {repo} diff");
    assert_eq!(
        elsewhere(&[]),
        capped_s.replace("trm git --all diff", &command)
    );
    assert_eq!(elsewhere(&["--raw"]), raw_s);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn git_show_trims_commit_diff_and_passes_blob_raw() {
    let dir = temp_dir("git_show");
    let log = dir.join("events.jsonl");

    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    run_git(&["init"]);
    run_git(&["config", "user.name", "Tester"]);
    run_git(&["config", "user.email", "tester@example.com"]);
    fs::write(
        dir.join("main.rs"),
        "fn main() {\n    println!(\"v1\");\n}\n",
    )
    .unwrap();
    fs::write(dir.join("Cargo.lock"), "line1\nline2\nline3\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "init"]);

    fs::write(
        dir.join("main.rs"),
        "fn main() {\n    println!(\"v2\");\n}\n",
    )
    .unwrap();
    fs::write(dir.join("Cargo.lock"), "line1\nchanged\nline3\nchanged2\n").unwrap();
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "update"]);

    let show_out = telemetry_command(&log)
        .current_dir(&dir)
        .args(["git", "show", "HEAD"])
        .output()
        .unwrap();
    assert!(show_out.status.success());
    let show_str = String::from_utf8_lossy(&show_out.stdout);
    assert!(show_str.contains("=== main.rs ==="), "got: {show_str}");
    assert!(
        show_str.contains("+    println!(\"v2\");"),
        "got: {show_str}"
    );
    assert!(show_str.contains("Cargo.lock (skipped"), "got: {show_str}");
    assert!(
        !show_str.contains("+changed2"),
        "lockfile diff must be skipped: {show_str}"
    );

    let blob_out = telemetry_command(&log)
        .current_dir(&dir)
        .args(["git", "show", "HEAD:main.rs"])
        .output()
        .unwrap();
    assert!(blob_out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&blob_out.stdout),
        "fn main() {\n    println!(\"v2\");\n}\n"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn git_diffs_keep_line_endings_and_bytes_that_are_not_utf8() {
    let dir = temp_dir("git_diff_bytes");
    let git = |args: &[&str]| native(&dir, "git", args);
    let trm = |args: &[&str]| native(&dir, trm_bin(), &[&["git"], args].concat());
    git(&["init", "-q"]);
    git(&["config", "user.name", "Test"]);
    git(&["config", "user.email", "test@example.com"]);
    // Git must not convert, or refuse, the line endings this test is about
    git(&["config", "core.autocrlf", "false"]);
    git(&["config", "core.safecrlf", "false"]);
    fs::write(dir.join("crlf.txt"), "one\ntwo\n").unwrap();
    fs::write(dir.join("latin1.txt"), b"caf\xe9 1\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "init"]);

    // Without its `\r`, a changed line reads the same as the line it replaces
    fs::write(dir.join("crlf.txt"), "one\r\ntwo\r\n").unwrap();
    let crlf = b"=== crlf.txt ===\n@@ -1,2 +1,2 @@\n-one\n-two\n+one\r\n+two\r\n";
    for args in [&["diff"][..], &["diff", "--all"]] {
        assert_eq!(trm(args), crlf, "{args:?}");
    }
    git(&["commit", "-q", "-a", "-m", "crlf"]);
    assert!(trm(&["show"]).ends_with(crlf));

    // Decoding would replace the byte: the diff is git's own
    fs::write(dir.join("latin1.txt"), b"caf\xe9 2\n").unwrap();
    let diff = trm(&["diff"]);
    assert!(diff.ends_with(b"-caf\xe9 1\n+caf\xe9 2\n"));
    assert_eq!(diff, git(&["diff"]));
    git(&["commit", "-q", "-a", "-m", "latin1"]);
    assert_eq!(trm(&["show"]), git(&["show"]));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn git_status_z_passes_through_nul_delimited_bytes() {
    let dir = temp_dir("git_status_z");
    let init = Command::new("git")
        .current_dir(&dir)
        .args(["init", "-q"])
        .status()
        .unwrap();
    assert!(init.success());
    fs::write(dir.join("hello.txt"), "hi\n").unwrap();

    let git_out = Command::new("git")
        .current_dir(&dir)
        .args(["status", "-z"])
        .output()
        .unwrap();
    assert!(git_out.status.success());

    let trm_out = trm_command()
        .current_dir(&dir)
        .args(["git", "--no-stats", "status", "-z"])
        .output()
        .unwrap();
    assert!(trm_out.status.success());
    assert_eq!(
        trm_out.stdout, git_out.stdout,
        "trm git status -z must match git status -z byte-for-byte"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn git_logs_that_are_not_shortened_become_git_itself() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    let dir = temp_dir("git_log_exec");
    // Becoming git keeps the caller's terminal, so color, decoration and pager are git's
    let git = dir.join("git");
    fs::write(&git, "#!/bin/sh\necho $$\n").unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let log = dir.join("events.jsonl");
    for args in [
        &["git", "log", "--color=auto", "--oneline", "-1"][..],
        &["git", "log", "main..HEAD"],
        &["git", "log", "-5"],
        &["git", "--raw", "log"],
        &["git", "--all", "log"],
        &["git", "-C", ".", "log"],
        &["git", "--no-pager", "log", "-1"],
        &["git", "-c", "color.ui=auto", "log"],
        &["git", "--namespace", "ns", "log"],
        &["git", "--config-env", "core.abbrev=TRM_ABBREV", "log"],
        &["git", "--attr-source", "HEAD", "log"],
    ] {
        let child = telemetry_command(&log)
            .args(args)
            .current_dir(&dir)
            .env("PATH", &path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("{pid}\n"),
            "{args:?}"
        );
    }
    // Usage is recorded, without sizes
    let events = fs::read_to_string(&log).unwrap();
    assert_eq!(events.lines().count(), 11, "{events}");
    for event in events.lines() {
        assert!(event.contains("\"path\":\"git:log\""), "{event}");
        assert!(event.contains("\"raw_bytes\":0,\"out_bytes\":0"), "{event}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn git_forms_that_are_not_shortened_become_git_itself() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    let dir = temp_dir("git_exec");
    let git = dir.join("git");
    fs::write(&git, "#!/bin/sh\necho $$\n").unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    for args in [
        &["git", "branch"][..],
        &["git", "branch", "--color=auto"],
        &["git", "remote", "-v"],
        &["git", "tag", "-l"],
        &["git", "stash", "list"],
        &["git", "commit", "--help"],
        &["git", "-C", ".", "status"],
        &["git", "-C", ".", "log"],
        &["git", "--raw", "diff"],
        &["git", "--raw", "status"],
        &["git", "--raw", "show"],
        &["git", "diff", "--stat"],
        &["git", "show", "-s"],
        &["git", "status", "-sb"],
        // Git leaves out its hints itself
        &["git", "status"],
    ] {
        let child = trm_command()
            .args(args)
            .current_dir(&dir)
            .env("PATH", &path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            format!("{pid}\n"),
            "{args:?}"
        );
    }
    // What is shortened is still captured, and printed through `trm`
    for args in [
        &["git", "diff"][..],
        &["git", "show"],
        &["git", "-C", ".", "diff"],
    ] {
        let out = trm_command()
            .args(args)
            .current_dir(&dir)
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// The command a cut diff names, run by a shell as written.
#[cfg(unix)]
#[test]
fn a_cut_diff_names_the_command_that_shows_it_whole() {
    let dir = temp_dir("git_cut_hint");
    let git = |args: &[&str]| String::from_utf8(native(&dir, "git", args)).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "a@b"],
        &["config", "user.name", "a"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git(args);
    }
    let long = |word: &str| -> String { (0..200).map(|i| format!("{word} {i}\n")).collect() };
    fs::create_dir_all(dir.join("web/a b")).unwrap();
    let files = ["web/x.ts", "web/a b/y.ts", "top.txt", "Cargo.lock"];
    for word in ["zero", "one", "two"] {
        for file in files {
            fs::write(dir.join(file), long(word)).unwrap();
        }
        fs::write(dir.join("small"), word).unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", word]);
    }
    for file in files {
        fs::write(dir.join(file), long("three")).unwrap();
    }
    let bin = std::path::Path::new(trm_bin()).parent().unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let shell = |folder: &str, script: &str| {
        let out = common::test_command("sh")
            .env("PATH", &path)
            .current_dir(dir.join(folder))
            .args(["-c", script])
            .output()
            .unwrap();
        assert!(out.status.success(), "{script}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let named = |out: &str| {
        let (_, rest) = out.rsplit_once(": `").unwrap_or_else(|| panic!("{out}"));
        rest.split_once("`]\n")
            .unwrap_or_else(|| panic!("{out}"))
            .0
            .to_string()
    };
    for (folder, args, file, word) in [
        ("", "diff -- web/x.ts", "web/x.ts", "three"),
        ("web", "diff -- x.ts", "web/x.ts", "three"),
        ("web", "diff x.ts", "web/x.ts", "three"),
        ("", "diff HEAD~1 -- top.txt small", "top.txt", "three"),
        ("", "diff HEAD~1 HEAD top.txt small", "top.txt", "two"),
        (
            "",
            "diff HEAD~2 HEAD~1 -- web/x.ts small",
            "web/x.ts",
            "one",
        ),
        ("", "diff -- 'web/a b'", "web/a b/y.ts", "three"),
        ("web", "diff HEAD^ HEAD -- '*y.ts'", "web/a b/y.ts", "two"),
        ("", "diff -- Cargo.lock", "Cargo.lock", "three"),
        ("", "show HEAD~1 -- top.txt small", "top.txt", "one"),
        ("web", "show HEAD~1 -- ../Cargo.lock", "Cargo.lock", "one"),
        ("web", "diff --relative -- x.ts", "x.ts", "three"),
        ("", "-C web diff HEAD -- x.ts", "web/x.ts", "three"),
        ("", "diff --no-prefix -- top.txt", "top.txt", "three"),
    ] {
        let cut = shell(folder, &format!("trm git {args}"));
        assert!(!cut.contains(&format!("+{word} 199")), "{args}: {cut}");
        assert!(!cut.contains("pass --all"), "{args}: {cut}");
        let command = named(&cut);
        let whole = shell(folder, &command);
        assert!(whole.contains(file), "{args}: {command}: {whole:.300}");
        for i in [0, 199] {
            let line = format!("\n+{word} {i}\n");
            assert!(whole.contains(&line), "{args}: {command}: {whole:.300}");
        }
        assert!(!whole.contains("[trm:"), "{command}: {whole}");
    }
    // Only the file that was cut
    let one = named(&shell("", "trm git show HEAD~1 -- top.txt small"));
    assert_eq!(one, "trm git --all show HEAD~1 -- ':(top,literal)top.txt'");
    // Several: one that is worth reading, which works as it stands
    let cut = shell("web", "trm git show HEAD~1");
    assert!(cut.contains("[trm: diff cut in 4 files — "), "{cut}");
    let several = named(&cut);
    assert_eq!(
        several,
        "trm git --all show HEAD~1 -- ':(top,literal)top.txt'"
    );
    assert!(shell("web", &several).contains("+one 199"));
    let other = several.replace("top.txt", "web/x.ts");
    assert!(shell("web", &other).contains("+one 199"));
    // The same file in two commits is one file
    let twice = shell("", "trm git show HEAD HEAD~1 -- top.txt");
    assert!(twice.contains("[trm: diff cut — full: "), "{twice}");
    // Nothing but lockfiles
    fs::create_dir(dir.join("locks")).unwrap();
    for name in ["Cargo.lock", "yarn.lock"] {
        fs::write(dir.join("locks").join(name), long("a")).unwrap();
    }
    git(&["add", "-N", "locks"]);
    let locks = named(&shell("", "trm git diff -- locks"));
    assert_eq!(
        locks,
        "trm git --all diff -- ':(top,literal)locks/Cargo.lock'"
    );
    git(&["rm", "-rfq", "locks"]);

    // `diff.relative` names files from the folder, where `:/` would find nothing
    git(&["config", "diff.relative", "true"]);
    let command = named(&shell("web", "trm git diff -- x.ts"));
    assert!(shell("web", &command).contains("+three 199"), "{command}");
    git(&["config", "--unset", "diff.relative"]);

    // A renamed file on its own would be shown as a new one
    git(&["checkout", "-q", "."]);
    git(&["mv", "top.txt", "moved.txt"]);
    let changed: String = (0..200)
        .map(|i| format!("two {i}{}\n", if i < 80 { "!" } else { "" }))
        .collect();
    fs::write(dir.join("moved.txt"), changed).unwrap();
    git(&["add", "."]);
    let command = named(&shell("", "trm git diff --cached"));
    let whole = shell("", &command);
    assert!(
        whole.contains("rename from top.txt") && whole.contains("+two 79!"),
        "{command}: {whole}"
    );
    // Nor beside another cut file
    fs::write(dir.join("web/x.ts"), long("four")).unwrap();
    git(&["add", "."]);
    let command = named(&shell("", "trm git diff --cached"));
    assert_eq!(command, "trm git --all diff --cached");
    git(&["reset", "-q", "--hard"]);

    // Names git's short `:/` would misread, some of them common at the root
    let odd = [
        "__init__.py",
        "@types",
        "!x",
        "^car",
        ":col",
        "[id].ts",
        "it's",
        "-dash",
    ];
    for name in odd {
        fs::write(dir.join(name), long("old")).unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "-qm", "odd"]);
    for name in odd {
        fs::write(dir.join(name), long("new")).unwrap();
        let command = named(&shell("web", "trm git diff"));
        let whole = shell("web", &command);
        assert!(
            whole.starts_with(&format!("=== {name} ===\n")),
            "{command}: {whole:.200}"
        );
        assert!(whole.contains("+new 199"), "{command}");
        assert_eq!(whole.matches("=== ").count(), 1, "{command}");
        git(&["checkout", "-q", "--", "."]);
    }

    // Git picks the commits of a `show` by its files, so these name the same command
    fs::write(dir.join("other"), "x").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "other"]);
    fs::write(dir.join("web/x.ts"), long("late")).unwrap();
    git(&["commit", "-qam", "late"]);
    git(&["commit", "-q", "--allow-empty", "-m", "empty"]);
    for args in [
        "-1 --skip=1",
        "-2",
        "-n 2",
        "--max-count=2",
        "HEAD~2..HEAD",
        "HEAD^^..",
        "HEAD~1^!",
    ] {
        let command = named(&shell("", &format!("trm git show {args}")));
        assert!(!command.contains(" -- "), "{args}: {command}");
        let whole = shell("", &command);
        assert!(
            whole.contains("+late 199") && !whole.contains("+two"),
            "{args}: {command}"
        );
    }
    let range = named(&shell("", "trm git show -L1,190:web/x.ts HEAD~1"));
    assert!(shell("", &range).contains("+late 189"), "{range}");
    // A merge that kept its own side of a file: with that file named, git would leave out
    // the commit that changed it
    git(&["checkout", "-q", "-b", "side", "HEAD~1"]);
    fs::write(dir.join("top.txt"), long("side")).unwrap();
    git(&["commit", "-qam", "side"]);
    git(&["checkout", "-q", "-"]);
    git(&["merge", "-q", "-s", "ours", "-m", "ours", "side"]);
    let merged = named(&shell("", "trm git show HEAD '^HEAD^^'"));
    assert!(shell("", &merged).contains("+side 199"), "{merged}");
    git(&["reset", "-q", "--hard", "HEAD^"]);

    // Names git may not take back as it printed them
    fs::write(dir.join("top.txt"), long("last")).unwrap();
    let literal = "GIT_LITERAL_PATHSPECS=1; export GIT_LITERAL_PATHSPECS; ";
    let command = named(&shell("", &format!("{literal}trm git diff")));
    assert!(
        shell("", &format!("{literal}{command}")).contains("+last 199"),
        "{command}"
    );
    git(&["checkout", "-q", "--", "."]);
    git(&["config", "core.quotePath", "false"]);
    fs::write(dir.join("caf\u{e9}"), long("old")).unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "accent"]);
    let command = named(&shell("", "trm git show"));
    assert_eq!(command, "trm git --all show");

    // Input that can be read once is not in a command that could be run again
    let once = shell(
        "",
        "cat web/x.ts | trm git diff --no-index - top.txt || true",
    );
    assert!(
        once.ends_with("run the same line again with git written as `trm git --all`]\n"),
        "{once}"
    );
    fs::write(dir.join("top.txt"), long("last")).unwrap();
    let once = shell("", "echo top.txt | trm git diff -O/dev/stdin");
    assert!(
        once.ends_with("run the same line again with git written as `trm git --all`]\n"),
        "{once}"
    );
    git(&["checkout", "-q", "--", "."]);

    // A submodule's file has no path here
    let sub = dir.join("lib");
    fs::create_dir(&sub).unwrap();
    let in_sub = |args: &[&str]| native(&sub, "git", args);
    in_sub(&["init", "-q"]);
    in_sub(&["config", "user.email", "a@b"]);
    in_sub(&["config", "user.name", "a"]);
    in_sub(&["config", "commit.gpgsign", "false"]);
    for word in ["first", "second"] {
        fs::write(sub.join("lib.c"), long(word)).unwrap();
        in_sub(&["add", "."]);
        in_sub(&["commit", "-qm", word]);
        if word == "first" {
            git(&["-c", "advice.addEmbeddedRepo=false", "add", "lib"]);
            git(&["commit", "-qm", "lib"]);
        }
    }
    git(&["config", "diff.submodule", "diff"]);
    let command = named(&shell("", "trm git diff"));
    assert!(shell("", &command).contains("+second 199"), "{command}");

    // Without prefixes, `a/m b/m` is a move between two folders
    fs::create_dir(dir.join("a")).unwrap();
    fs::write(dir.join("a/m"), long("move")).unwrap();
    git(&["add", "a"]);
    git(&["commit", "-qm", "a"]);
    fs::create_dir(dir.join("b")).unwrap();
    git(&["mv", "a/m", "b/m"]);
    let body = long("move").replacen("move", "moved", 80);
    fs::write(dir.join("b/m"), body).unwrap();
    git(&["add", "b"]);
    git(&["config", "diff.noprefix", "true"]);
    let command = named(&shell("", "trm git diff --cached"));
    assert!(shell("", &command).contains("+moved 79"), "{command}");
    git(&["config", "--unset", "diff.noprefix"]);
    // Nothing cut, nothing said
    assert!(!shell("", "trm git diff HEAD~1 -- small").contains("full:"));
    let _ = fs::remove_dir_all(&dir);
}

/// A repository of a test, where `git`, and `trm` as a shell finds it, run on their own.
#[cfg(unix)]
struct Repo(PathBuf);

#[cfg(unix)]
impl Repo {
    fn new(label: &str) -> Self {
        let repo = Self(temp_dir(label));
        repo.init();
        repo
    }

    fn init(&self) {
        self.git(&["init", "-q", "-b", "main"]);
        self.configure();
    }

    fn configure(&self) {
        self.git(&["config", "user.email", "a@b"]);
        self.git(&["config", "user.name", "a"]);
        self.git(&["config", "commit.gpgsign", "false"]);
    }

    /// Another one in a folder of this one.
    fn nested(&self, folder: &str) -> Self {
        let repo = Self(self.0.join(folder));
        fs::create_dir_all(&repo.0).unwrap();
        repo.init();
        repo
    }

    fn run(&self, program: &str, args: &[&str]) -> std::process::Output {
        let bin = std::path::Path::new(trm_bin()).parent().unwrap();
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        common::test_command(program)
            .env("PATH", path)
            .env("LC_ALL", "C")
            .env("GIT_EDITOR", "true")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(&self.0)
            .args(args)
            .output()
            .unwrap()
    }

    fn text(&self, program: &str, args: &[&str]) -> String {
        let out = self.run(program, args);
        assert!(out.status.success(), "{program} {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn git(&self, args: &[&str]) -> String {
        self.text("git", args)
    }

    fn trm(&self, args: &[&str]) -> String {
        self.text("trm", &[&["git"], args].concat())
    }

    /// What the commands named between backticks in the last line print.
    fn named(&self, out: &str) -> Vec<String> {
        let notice = out.lines().last().unwrap_or_default();
        assert!(notice.starts_with("[trm: "), "{out}");
        let commands = notice.split('`').skip(1).step_by(2);
        commands
            .map(|command| self.text("sh", &["-c", command]))
            .collect()
    }

    fn write(&self, file: &str, body: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn commit(&self, message: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "--allow-empty", "-m", message]);
    }

    /// 200 lines, more than a trimmed diff shows of a file.
    fn long(word: &str) -> String {
        (0..200).map(|i| format!("{word} {i}\n")).collect()
    }
}

#[cfg(unix)]
impl Drop for Repo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Git leaves out its hints itself, so what it says in any state is there.
#[cfg(unix)]
#[test]
fn git_status_leaves_out_nothing_but_hints() {
    let repo = Repo::new("git_status_hints");
    repo.write("f", "base\n");
    repo.commit("base");
    repo.git(&["checkout", "-qb", "side"]);
    for word in ["side", "more"] {
        repo.write("f", word);
        repo.commit(word);
    }
    repo.git(&["checkout", "-q", "main"]);
    repo.write("f", "main\n");
    repo.commit("main");
    let check = |shown: &str| {
        let native = repo.git(&["status"]);
        assert!(native.contains(shown), "{shown}: {native}");
        for args in [&["status"][..], &["-C", ".", "status"]] {
            let ours = repo.trm(args);
            for line in native.lines() {
                let line = line.split(" (use ").next().unwrap();
                let is_hint = line.starts_with("  (") && line.ends_with(')');
                assert!(is_hint || ours.contains(line), "{line}: {ours}");
            }
            assert!(!ours.contains("(use "), "{ours}");
        }
    };
    check("nothing to commit, working tree clean");
    for operation in ["merge", "rebase", "cherry-pick"] {
        repo.run("git", &[operation, "side"]);
        for i in 0..30 {
            repo.write(&format!("new{i}"), "");
        }
        check("both modified:");
        repo.git(&[operation, "--abort"]);
        repo.git(&["clean", "-qfd"]);
    }
    repo.git(&["checkout", "-q", "--detach"]);
    check("HEAD detached at ");
    let lib = repo.nested("lib");
    lib.commit("one");
    repo.commit("lib");
    lib.commit("two");
    lib.write("new", "");
    check("lib (new commits, untracked content)");
}

/// Then only a hint says that untracked files are not listed.
#[cfg(unix)]
#[test]
fn git_status_keeps_the_hints_where_untracked_files_are_not_listed() {
    let repo = Repo::new("git_status_untracked_setting");
    repo.commit("first");
    repo.git(&["config", "status.showUntrackedFiles", "no"]);
    repo.write("new", "");
    let native = repo.git(&["status"]);
    assert!(
        native.contains("(use -u to show untracked files)"),
        "{native}"
    );
    assert_eq!(repo.trm(&["status"]), native);
    let dir = repo.0.to_str().unwrap();
    let out = trm_command().args(["git", "-C", dir, "status"]).output();
    assert_eq!(String::from_utf8(out.unwrap().stdout).unwrap(), native);
}

/// The name is in the index only: not every disk takes it.
#[cfg(unix)]
#[test]
fn git_status_does_not_change_a_staged_name_that_is_not_utf8() {
    let repo = Repo::new("git_status_index_bytes");
    repo.git(&["config", "core.quotePath", "false"]);
    let script = r#"printf "100644 $(git hash-object -w --stdin </dev/null)\tcaf\351.txt\0" |
        git update-index -z --index-info"#;
    repo.text("sh", &["-c", script]);
    let native = repo.run("git", &["-c", "advice.statusHints=false", "status"]);
    let native = native.stdout;
    assert!(native.windows(5).any(|w| w == b"caf\xe9."));
    assert_eq!(repo.run("trm", &["git", "status"]).stdout, native);
}

#[cfg(unix)]
#[test]
fn a_plain_git_log_names_the_command_that_shows_the_rest() {
    let repo = Repo::new("git_log_notice");
    repo.commit("first\n\nthe reason");
    let log = repo.trm(&["log"]);
    let native = repo.git(&["log"]);
    assert_eq!(repo.named(&log), [native.as_str(), &native], "{log}");
}

/// What git printed before it failed is there, and its error once.
#[cfg(unix)]
#[test]
fn a_git_command_that_fails_keeps_what_it_printed() {
    let repo = Repo::new("git_fails");
    for word in ["one", "two", "three"] {
        repo.write("a", word);
        repo.write("b", word);
        repo.commit(word);
    }
    repo.write(".git/info/attributes", "b diff=broken\n");
    repo.git(&["config", "diff.broken.command", "false"]);
    for args in [&["diff", "HEAD~1"][..], &["show", "--ext-diff"]] {
        let native = repo.run("git", args);
        assert!(!native.status.success() && !native.stdout.is_empty());
        let ours = repo.run("trm", &[&["git"], args].concat());
        assert_eq!(ours, native, "{args:?}");
    }

    let oldest = repo.git(&["rev-parse", "HEAD~2"]);
    let (folder, file) = oldest.trim().split_at(2);
    fs::remove_file(repo.0.join(format!(".git/objects/{folder}/{file}"))).unwrap();
    let native = repo.run("git", &["log", "--oneline"]);
    assert!(!native.status.success() && !native.stdout.is_empty());
    let ours = repo.run("trm", &["git", "log"]);
    assert!(ours.stdout.starts_with(&native.stdout), "{ours:?}");
    assert_eq!(ours.stderr, native.stderr);
    assert_eq!(ours.status, native.status);
}

#[cfg(unix)]
#[test]
fn a_cut_diff_of_a_changed_submodule_names_a_command_that_shows_it() {
    let repo = Repo::new("git_cut_submodule");
    let lib = repo.nested("my lib");
    let nested = lib.nested("inner");
    for word in ["old", "new"] {
        nested.write("n", word);
        nested.commit(word);
        lib.write("big.txt", &Repo::long(word));
        lib.write("zz.txt", &Repo::long(word));
        if word == "old" {
            lib.commit(word);
            repo.commit("lib");
        }
    }
    repo.git(&["config", "diff.submodule", "diff"]);
    repo.git(&["config", "diff.ignoreSubmodules", "none"]);
    let check = |state: &str| {
        let cut = repo.trm(&["diff"]);
        assert!(cut.contains(state), "{state}: {cut:.300}");
        let whole = &repo.named(&cut)[0];
        assert!(whole.contains("\n+new 199\n"), "{state}: {whole}");
    };
    // Nothing committed: the line has no range
    check("Submodule my lib contains modified content\n");
    lib.write("untracked", "");
    check("Submodule my lib contains untracked content\n");
    lib.git(&["checkout", "-q", "big.txt"]);
    // This one comes after a submodule of the submodule
    check("Submodule my lib contains modified content\n");
    lib.write("big.txt", &Repo::long("new"));
    lib.commit("new");
    check(":\n");
    // The other way it has more words after the range
    repo.git(&["add", "my lib"]);
    repo.git(&["commit", "-qm", "newer"]);
    lib.git(&["checkout", "-q", "HEAD~1"]);
    let cut = repo.trm(&["diff"]);
    assert!(cut.contains(" (rewind):\n"), "{cut:.300}");
    assert!(repo.named(&cut)[0].contains("\n+old 199\n"), "{cut}");
}

#[cfg(unix)]
#[test]
fn what_an_external_diff_program_prints_stays_apart_from_the_file_before_it() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new("git_diff_driver");
    let hunk = "@@ -1,2 +1,2 @@\n-foo\n+bar\n";
    let driver = repo.0.join(".git/driver");
    let program = |first: &str| {
        let script = format!("#!/bin/sh\nprintf '%s' \"{first}{hunk}\"\n");
        fs::write(&driver, script).unwrap();
        fs::set_permissions(&driver, fs::Permissions::from_mode(0o700)).unwrap();
    };
    repo.write(".gitattributes", "*.foo diff=foo\n");
    repo.git(&["config", "diff.foo.command", driver.to_str().unwrap()]);
    for file in ["a.txt", "b.sh", "c.foo", "moved"] {
        repo.write(file, &Repo::long(file));
    }
    repo.commit("base");
    repo.write("a.txt", &Repo::long("new"));
    repo.write("c.foo", "new");
    let native = "--- a/c.foo\n+++ b/c.foo\nindex x\n";
    program("--- a/$1\n+++ b/$1\nindex x\n");
    let modes = fs::Permissions::from_mode(0o755);
    fs::set_permissions(repo.0.join("b.sh"), modes).unwrap();
    let diff = repo.trm(&["diff"]);
    let expected = format!("=== b.sh ===\nold mode 100644\nnew mode 100755\n{native}{hunk}");
    assert!(diff.contains(&expected), "{diff}");

    // An empty new file, and a move, have no hunk either
    repo.git(&["checkout", "-q", "b.sh"]);
    repo.write("b0", "");
    repo.git(&["add", "-N", "b0"]);
    let diff = repo.trm(&["diff"]);
    let expected = format!("=== b0 ===\nnew file mode 100644\n{native}{hunk}");
    assert!(diff.contains(&expected), "{diff}");
    repo.git(&["add", "-A"]);
    repo.git(&["mv", "moved", "b1"]);
    let diff = repo.trm(&["diff", "--cached"]);
    let expected = format!("rename to b1\n{native}{hunk}");
    assert!(diff.contains(&expected), "{diff}");
}

#[cfg(unix)]
#[test]
fn git_show_leaves_text_that_only_looks_like_a_diff() {
    let repo = Repo::new("git_show_text");
    let patch = "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n";
    repo.write("p.patch", patch);
    repo.write("long", &Repo::long("old"));
    repo.commit("base");
    repo.write("long", &Repo::long("new"));
    repo.commit("diff --git a/x b/x");
    let blob = repo.git(&["rev-parse", "HEAD:p.patch"]);
    repo.git(&["tag", "-m", "a file", "blob", blob.trim()]);
    repo.git(&["tag", "-m", patch, "patch"]);
    repo.git(&["tag", "-m", "plain", "plain"]);
    let native = |args: &[&str]| assert_eq!(repo.trm(args), repo.git(args), "{args:?}");
    native(&["show", blob.trim()]);
    native(&["show", "blob"]);
    native(&["show", "patch"]);
    native(&["show", "HEAD", "patch"]);
    native(&["show", "-U1", "patch", "--", "long"]);
    // An indented message, and a tag that says nothing of the kind
    for args in [
        &["show"][..],
        &["show", "plain"],
        &["show", "HEAD", "long"],
        &["show", "HEAD", "--", "long"],
        &["show", "-U1"],
        &["-C", ".", "show", "HEAD", "long"],
    ] {
        let cut = repo.trm(args);
        assert!(cut.contains("more diff lines in long)"), "{args:?}: {cut}");
        assert!(repo.named(&cut)[0].contains("\n+new 199\n"), "{args:?}");
    }
    repo.git(&["config", "format.pretty", "%B"]);
    native(&["show"]);
    native(&["show", "HEAD~1", "HEAD"]);
    let first = repo.trm(&["show", "HEAD~1"]);
    assert!(first.contains("=== long ==="), "{first}");
}

#[cfg(unix)]
#[test]
fn a_merge_with_a_binary_file_does_not_swallow_the_text_after_it() {
    let repo = Repo::new("git_merge_binary");
    repo.commit("base");
    repo.git(&["checkout", "-qb", "side"]);
    repo.write("z.bin", "side\0");
    repo.commit("side");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("z.bin", "main\0");
    repo.commit("main");
    repo.run("git", &["merge", "side"]);
    // The same in the merge that is not committed yet
    let diff = repo.trm(&["diff"]);
    assert_eq!(diff, "diff --cc z.bin\nBinary files differ\n");
    repo.write("z.bin", "both\0");
    repo.commit("merged");
    let message = "index the table\n--- a/foo\nrest";
    repo.git(&["tag", "-m", message, "v1"]);
    repo.write("long", &Repo::long("new"));
    repo.commit("long");
    let shown = repo.trm(&["show", "HEAD~1", "v1", "HEAD"]);
    assert!(shown.contains(message), "{shown}");
}

#[cfg(unix)]
#[test]
fn options_for_the_header_lines_of_a_diff_print_them() {
    let repo = Repo::new("git_diff_headers_asked");
    repo.write("long", &Repo::long("old"));
    repo.commit("base");
    repo.write("long", &Repo::long("new"));
    repo.commit("next");
    for option in ["--full-index", "--abbrev=20", "--abbrev"] {
        for args in [&["diff", option, "HEAD~1"][..], &["show", option]] {
            let native = repo.git(args);
            assert!(native.contains("\nindex "), "{native}");
            assert_eq!(repo.trm(args), native, "{args:?}");
        }
    }
    let args = ["show", "--cc", "--combined-all-paths", "HEAD"];
    assert_eq!(repo.trm(&args), repo.git(&args));
}

#[cfg(unix)]
#[test]
fn a_cut_diff_against_dev_null_names_a_command_that_works() {
    let repo = Repo::new("git_dev_null");
    repo.write("big", &Repo::long("new"));
    let script = "trm git diff --no-index /dev/null big || true";
    let cut = repo.text("sh", &["-c", script]);
    let notice = "[trm: diff cut — full: `trm git --all diff --no-index /dev/null big`]";
    assert_eq!(cut.lines().last(), Some(notice));
    let command = format!("{} || true", notice.split('`').nth(1).unwrap());
    let whole = repo.text("sh", &["-c", &command]);
    assert!(whole.contains("\n+new 199\n"), "{whole}");
    repo.commit("big");
    repo.write("big", &Repo::long("old"));
    let cut = repo.trm(&["diff", "-O/dev/null"]);
    assert!(repo.named(&cut)[0].contains("\n+old 199\n"), "{cut}");
}

#[cfg(unix)]
#[test]
fn lockfiles_are_left_out_whatever_way_git_writes_their_name() {
    let repo = Repo::new("git_lock_names");
    repo.write("caf\u{e9}/Cargo.lock", &Repo::long("old"));
    repo.write("notes", &Repo::long("notes"));
    repo.commit("base");
    repo.write("caf\u{e9}/Cargo.lock", &Repo::long("new"));
    let diff = repo.trm(&["diff"]);
    assert!(
        diff.starts_with(r#"=== "caf\303\251/Cargo.lock" (skipped, +200/-200 "#),
        "{diff}"
    );
    assert!(repo.named(&diff)[0].contains("\n+new 199\n"), "{diff}");
    repo.git(&["checkout", "-q", "."]);
    // The `diff` line is `notes Cargo.lock` here
    repo.git(&["mv", "notes", "Cargo.lock"]);
    repo.write(
        "Cargo.lock",
        &Repo::long("notes").replacen("notes", "new", 60),
    );
    repo.git(&["add", "-A"]);
    let diff = repo.trm(&["diff", "--no-prefix", "HEAD"]);
    assert!(
        diff.starts_with("=== Cargo.lock (skipped, +60/-60 "),
        "{diff}"
    );
    assert!(diff.contains("rename from notes\n"), "{diff}");
    assert!(!diff.contains("\n+new"), "{diff}");
    assert!(repo.named(&diff)[0].contains("\n+new 59\n"));
}

#[test]
fn git_status_prints_a_warning_once() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new("git_status_warning");
    repo.write("f", "x");
    repo.commit("first");
    let folder = repo.0.join("closed");
    fs::create_dir(&folder).unwrap();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).unwrap();
    let native = repo.run("git", &["status"]).stderr;
    let out = repo.run(trm_bin(), &["git", "status"]);
    assert_eq!(out.stderr, native, "{out:?}");
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn git_show_is_shortened_after_end_of_options() {
    let repo = Repo::new("git_show_end_of_options");
    repo.write("a.txt", &Repo::long("old"));
    repo.commit("first");
    repo.write("a.txt", &Repo::long("new"));
    repo.commit("second");
    let plain = repo.trm(&["show", "HEAD"]);
    assert!(plain.len() < repo.git(&["show", "HEAD"]).len());
    let ended = repo.trm(&["show", "--end-of-options", "HEAD"]);
    assert_eq!(ended.lines().count(), plain.lines().count());
}
