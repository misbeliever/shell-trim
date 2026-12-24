use super::*;

#[cfg(unix)]
#[test]
fn compact_status_skips_git_dir_lookup_at_a_normal_repo_root() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("git_status_lookup");
    let repo = dir.join("repo");
    fs::create_dir_all(repo.join("nested")).unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status()
            .unwrap()
            .success()
    );
    fs::write(repo.join(".git/BISECT_LOG"), "").unwrap();
    let blocked = repo.join("blocked");
    let fake_git = blocked.join(".git");
    fs::create_dir_all(fake_git.join("objects")).unwrap();
    fs::create_dir_all(fake_git.join("refs")).unwrap();
    fs::write(fake_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::set_permissions(fake_git.join("refs"), fs::Permissions::from_mode(0o000)).unwrap();

    let trace = dir.join("trace");
    let git = dir.join("git");
    fs::write(&git, "#!/bin/sh\nverb=$1\n[ \"$1\" = -c ] && verb=$3\nprintf '%s\\n' \"$verb\" >> \"$TRM_TEST_GIT_TRACE\"\nPATH=\"$TRM_TEST_NATIVE_PATH\" exec git \"$@\"\n").unwrap();
    fs::set_permissions(&git, fs::Permissions::from_mode(0o700)).unwrap();
    let native_path = std::env::var("PATH").unwrap();
    for (cwd, explicit_git_dir, expected) in [
        (repo.clone(), false, "status\n"),
        (repo.join("nested"), false, "status\nrev-parse\n"),
        (repo.clone(), true, "status\nrev-parse\n"),
        (blocked.clone(), false, "status\nrev-parse\n"),
    ] {
        // A privileged process can traverse the fixture despite its mode.
        if cwd == blocked && fs::metadata(fake_git.join("refs/.")).is_ok() {
            continue;
        }
        fs::write(&trace, "").unwrap();
        let mut cmd = trm_command();
        for (key, _) in std::env::vars_os() {
            if key.as_encoded_bytes().starts_with(b"GIT_") {
                cmd.env_remove(key);
            }
        }
        if explicit_git_dir {
            cmd.env("GIT_DIR", repo.join(".git"));
        }
        let out = cmd
            .args(["git", "status"])
            .current_dir(cwd)
            .env("PATH", format!("{}:{native_path}", dir.display()))
            .env("TRM_TEST_NATIVE_PATH", &native_path)
            .env("TRM_TEST_GIT_TRACE", &trace)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        assert!(String::from_utf8_lossy(&out.stdout).contains("bisect in progress"));
        assert_eq!(fs::read_to_string(&trace).unwrap(), expected);
    }
    fs::set_permissions(fake_git.join("refs"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn git_summaries_keep_operation_state_modes_and_requested_commits() {
    let dir = temp_dir("git_state");
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(&dir)
            .env("GIT_EDITOR", "true")
            .output()
            .unwrap()
    };
    let ours = |args: &[&str]| {
        let out = trm_command().args(args).current_dir(&dir).output().unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let commit = |file: &str, text: &str, message: &str| {
        fs::write(dir.join(file), text).unwrap();
        git(&["add", file]);
        assert!(
            git(&["commit", "-qm", message, "-m", "the body"])
                .status
                .success()
        );
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "a@b"]);
    git(&["config", "user.name", "a"]);
    git(&["config", "commit.gpgsign", "false"]);
    commit("f", "base\n", "base");
    commit("Cargo.lock", "lock\n", "lock");
    git(&["checkout", "-qb", "side"]);
    commit("f", "side\n", "side change");
    git(&["checkout", "-q", "main"]);
    commit("f", "main\n", "main change");
    assert!(!ours(&["git", "status"]).contains("in progress"));

    for (start, abort, state) in [
        (&["merge", "side"][..], "merge", "merge in progress"),
        (&["rebase", "side"], "rebase", "rebase in progress"),
        (
            &["cherry-pick", "side"],
            "cherry-pick",
            "cherry-pick in progress",
        ),
        (&["revert", "side"], "revert", "revert in progress"),
    ] {
        if abort == "revert" {
            // Reverting an older change to the same line conflicts
            commit("f", "newer\n", "newer");
            git(&["revert", "HEAD~1"]);
        } else {
            assert!(!git(start).status.success(), "{start:?} should conflict");
        }
        let status = ours(&["git", "status"]);
        assert!(status.contains(state), "{abort}: {status}");
        // Still reported once the conflict is resolved
        fs::write(dir.join("f"), "resolved\n").unwrap();
        git(&["add", "f"]);
        assert!(ours(&["git", "status"]).contains(state), "{abort}");
        assert!(git(&[abort, "--abort"]).status.success(), "{abort}");
    }
    git(&["bisect", "start"]);
    assert!(ours(&["git", "status"]).contains("bisect in progress"));
    git(&["bisect", "reset"]);

    // A mode change stays visible, lockfiles included
    use std::os::unix::fs::PermissionsExt;
    for file in ["f", "Cargo.lock"] {
        fs::set_permissions(dir.join(file), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let diff = ours(&["git", "diff"]);
    assert_eq!(diff.matches("old mode 100644").count(), 2, "{diff}");
    assert_eq!(diff.matches("new mode 100755").count(), 2, "{diff}");

    for args in [
        &["log", "-1"][..],
        &["log", "-n", "1"],
        &["log", "-n1"],
        &["log", "--max-count=1"],
        &["log", "--max-count", "2"],
    ] {
        let mut trm = vec!["git"];
        trm.extend_from_slice(args);
        let real = String::from_utf8(git(args).stdout).unwrap();
        assert!(real.contains("the body"), "{real}");
        let short = ours(&trm);
        assert!(short.contains("\nthe body"), "{args:?}: {short}");
        assert!(short.contains("[trm: short commit headers"), "{short}");
        assert!(short.len() < real.len(), "{args:?}: {short}");
    }
    let short = ours(&["git", "log"]);
    assert!(!short.contains("the body"), "{short}");
    let _ = fs::remove_dir_all(&dir);
}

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
        assert_ne!(field("out_bytes"), "0", "{line}");
    }

    // The diff is compared with the output git really produced
    run(&["git", "diff"]);
    let diffed = stats();
    assert!(diffed.contains(r#""events":5"#), "{diffed}");
    assert!(!diffed.contains(r#""gross_saved_tokens":0"#), "{diffed}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn empty_porcelain_status_still_says_clean_and_empty_log_stays_silent() {
    let dir = temp_dir("empty_summaries");
    let log = dir.join("events.jsonl");
    let repo = dir.join("repo");
    fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q"][..],
        &["config", "user.email", "a@b"],
        &["config", "user.name", "a"],
        &["config", "commit.gpgsign", "false"],
        &["commit", "-qm", "base", "--allow-empty"],
    ] {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
    }
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let events = || fs::read_to_string(&log).unwrap_or_default().lines().count();

    // Without the branch line, a clean tree gives git nothing to print
    assert_eq!(run(&["git", "status", "--no-branch"]), "clean\n");
    assert_eq!(events(), 1);

    assert_eq!(run(&["git", "log", "--grep=no-such-commit"]), "");
    // A log with arguments is git itself: its use is recorded, whatever it prints
    assert_eq!(events(), 2);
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
        capped_s.contains("pass --all or --raw"),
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
    assert_eq!(elsewhere(&[]), capped_s);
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
    assert_eq!(events.lines().count(), 10, "{events}");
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
        &["git", "status"],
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
