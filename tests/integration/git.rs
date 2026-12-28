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
        (repo.clone(), false, "status\nconfig\n"),
        (repo.join("nested"), false, "status\nconfig\nrev-parse\n"),
        (repo.clone(), true, "status\nconfig\nrev-parse\n"),
        (blocked.clone(), false, "status\nconfig\nrev-parse\n"),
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
        // The settings are read while the status runs
        let trace = fs::read_to_string(&trace).unwrap();
        let trace = trace.replace("config\nstatus\n", "status\nconfig\n");
        assert_eq!(trace, expected);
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
        once.ends_with("run it again as `trm git --all diff …`]\n"),
        "{once}"
    );
    fs::write(dir.join("top.txt"), long("last")).unwrap();
    let once = shell("", "echo top.txt | trm git diff -O/dev/stdin");
    assert!(
        once.ends_with("run it again as `trm git --all diff …`]\n"),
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

#[test]
fn git_status_does_not_call_unlisted_files_clean() {
    let dir = temp_dir("git_status_unlisted");
    let run = |program: &str, args: &[&str]| {
        let mut command = common::test_command(program);
        if program == "git" {
            command.env("GIT_CONFIG_GLOBAL", "/dev/null");
        }
        let out = command
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_GLOBAL", dir.join("none"))
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let trm = |args: &[&str]| run(trm_bin(), &[&["git", "status"], args].concat());
    let git = |args: &[&str]| run("git", args);
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "a@b"]);
    git(&["config", "user.name", "a"]);
    git(&["config", "commit.gpgsign", "false"]);
    fs::write(dir.join("a"), "a\n").unwrap();
    git(&["add", "a"]);
    git(&["commit", "-qm", "one"]);
    fs::write(dir.join("new"), "x").unwrap();

    let unlisted = "branch: main (no tracked changes)\nuntracked: not listed\n";
    let listed = "branch: main\nuntracked (1): new\n";
    let off = [
        &["-uno"][..],
        &["--untracked-files=no"],
        &["--untracked=false"],
        &["-u0"],
        &["-buno"],
        &["-uall", "-uno"],
        &["-u00"],
        &["-uOff"],
        &["--untracked-files="],
    ];
    let on = [
        &[][..],
        &["-u"],
        &["-uno", "-uall"],
        &["-uno", "--untracked-files"],
        &["-uno", "--no-untracked-files"],
        &["-unormal"],
        &["-u1"],
    ];
    for args in off {
        assert_eq!(trm(args), unlisted, "{args:?}");
    }
    for args in on {
        assert_eq!(trm(args), listed, "{args:?}");
    }
    // A setting hides them as well, unless the command says otherwise
    for value in ["no", "false", "Off", "0", "0x0", ""] {
        git(&["config", "status.showUntrackedFiles", value]);
        assert_eq!(trm(&[]), unlisted, "{value}");
        // This one goes back to the setting
        assert_eq!(trm(&["-uall", "--no-untracked-files"]), unlisted, "{value}");
        assert_eq!(trm(&["-unormal"]), listed, "{value}");
    }
    git(&["config", "status.showUntrackedFiles", "all"]);
    assert_eq!(trm(&[]), listed);
    fs::write(dir.join("a"), "b\n").unwrap();
    assert_eq!(
        trm(&["-uno"]),
        "branch: main\nmodified (1): M a\nuntracked: not listed\n"
    );
    fs::remove_file(dir.join("new")).unwrap();
    git(&["checkout", "-q", "a"]);
    assert_eq!(trm(&[]), "branch: main (clean)\n");

    let path_after = &["--end-of-options", "-uno"];
    assert_eq!(trm(path_after), "branch: main (clean)\n");

    // A setting asks for the stash count
    git(&["config", "status.showStash", "true"]);
    assert_eq!(trm(&[]), "branch: main (clean)\n");
    fs::write(dir.join("a"), "stashed\n").unwrap();
    git(&["stash", "-q"]);
    assert_eq!(trm(&[]), "branch: main (clean)\nstash: 1\n");
    assert_eq!(trm(&["--no-show-stash"]), "branch: main (clean)\n");
    git(&["config", "status.showStash", "false"]);
    assert_eq!(trm(&[]), "branch: main (clean)\n");

    // What the short form cannot show comes from git itself
    fs::write(dir.join("a"), "staged\n").unwrap();
    git(&["add", "a"]);
    for (args, shown) in [
        (&["-v"][..], "+staged"),
        (&["-vv"], "+staged"),
        (&["--verbose"], "+staged"),
        (&["--verb"], "+staged"),
        (&["-buno", "-v"], "+staged"),
        (&["--show-stash"], "stash currently has 1 entry"),
        (&["--show-st"], "stash currently has 1 entry"),
    ] {
        let native = git(&[&["status"], args].concat());
        assert!(native.contains(shown), "{args:?}: {native}");
        assert_eq!(trm(args), native, "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}
