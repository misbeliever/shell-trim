use super::*;

#[test]
fn native_ripgrep_preserves_requested_all_mode_in_stats() {
    let dir = temp_dir("rg_native_all_stats");
    let log = dir.join("events.jsonl");
    fs::write(dir.join("f"), "needle\n").unwrap();
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .current_dir(&dir)
            .env_remove("RIPGREP_CONFIG_PATH")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(run(&["rg", "--all", "--stats", "needle", "f"]).contains("matches"));
    let stats = run(&["stats", "--since", "all", "--json"]);
    assert!(
        stats.starts_with("{\"events\":1,\"raw_bytes\":0,"),
        "{stats}"
    );
    assert!(stats.contains("\"rg_all_calls\":1"), "{stats}");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rg_skips_only_complete_rechecks_of_growing_files() {
    let dir = temp_dir("rg_growing_log");
    let log = dir.join("events.jsonl");
    let file = dir.join("browser.log");
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env_remove("RIPGREP_CONFIG_PATH")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };
    let path = file.to_str().unwrap();
    for (rows, extra, width, misses) in [
        (9, 18, 10, 0), // polling a growing log
        (9, 0, 10, 1),  // unchanged
        (9, 1, 400, 2), // shortened lines
        (60, 1, 10, 3), // omitted rows
    ] {
        // Indented, so that even the complete rows are shorter than rg's
        let line = format!("        result {}\n", "x".repeat(width));
        fs::write(&file, line.repeat(rows)).unwrap();
        let shown = run(&["rg", "result", path]);
        assert_eq!(shown.matches(":result").count(), rows.min(50), "{shown}");
        fs::write(&file, line.repeat(rows + extra)).unwrap();
        run(&["rg", "--all", "result", path]);
        let stats = run(&["stats", "--json"]);
        assert!(
            stats.contains(&format!("\"trim_misses\":{misses}")),
            "{stats}"
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rg_groups_caps_truncates_and_tracks_misses() {
    let dir = temp_dir("rg_search");
    let log = dir.join("events.jsonl");

    // Create 3 files with many matches + one huge minified line
    for f in 1..=3 {
        let mut content = String::new();
        for l in 1..=12 {
            content.push_str(&format!(
                "    func needle_{f}_{l}() -> Int {{ return {l} }}\n"
            ));
        }
        content.push_str(&format!("let wide = \"needle {}\"\n", "x".repeat(400)));
        fs::write(dir.join(format!("File{f}.swift")), content).unwrap();
    }

    // Grouped & capped search (default per-file=6)
    let out = telemetry_command(&log)
        .env("TRM_AGENT", "codex")
        .args(["rg", "needle", dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.contains("(13)"), "expected grouped file match count: {s}");
    assert!(
        s.contains("… (+7 more over the per-file limit)"),
        "expected per-file cap: {s}"
    );

    // Alias `trm grep` with --max-chars
    let g = trm_command()
        .args([
            "grep",
            "--max-chars",
            "60",
            "--no-stats",
            "-r",
            "wide",
            dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(g.status.success());
    let gs = String::from_utf8(g.stdout).unwrap();
    assert!(gs.contains("… [+"), "expected long-line truncation: {gs}");

    // Follow-up `--all` on same pattern by same agent -> counts as 1 trim miss
    for _ in 0..2 {
        let all = telemetry_command(&log)
            .env("TRM_AGENT", "codex")
            .args(["rg", "--all", "needle", dir.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(all.status.success());
    }

    let stats = telemetry_command(&log)
        .args(["stats", "--json"])
        .output()
        .unwrap();
    let sj = String::from_utf8(stats.stdout).unwrap();
    assert!(sj.contains("\"events\":3"), "got: {sj}");
    assert!(sj.contains("\"trim_misses\":1"), "got: {sj}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_pattern_after_e_is_not_read_as_a_trm_option() {
    let dir = temp_dir("rg_e_pattern");
    fs::write(dir.join("flags.txt"), "--raw\n").unwrap();
    let out = trm_command()
        .args(["rg", "--no-stats", "-e", "--raw", "flags.txt"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stdout).contains("--raw"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn grep_and_rg_never_share_a_retry_fingerprint() {
    let dir = temp_dir("engine_fingerprint");
    let log = dir.join("events.jsonl");
    fs::write(dir.join("f"), "needle\n").unwrap();
    for engine in ["rg", "grep"] {
        let status = telemetry_command(&log)
            .args([engine, "needle", "f"])
            .current_dir(&dir)
            .output()
            .unwrap()
            .status;
        assert!(status.success());
    }
    let text = fs::read_to_string(&log).unwrap();
    let prints: Vec<&str> = text
        .lines()
        .map(|l| {
            l.split("\"fp\":\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
        })
        .collect();
    assert_eq!(prints.len(), 2, "{text}");
    assert_ne!(prints[0], prints[1]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[cfg(unix)]
fn grep_matches_native_stdio_and_status_without_ripgrep_on_path() {
    use std::os::unix::fs::symlink;
    use std::process::Stdio;

    let dir = temp_dir("grep_only_path");
    let bin = dir.join("bin");
    fs::create_dir(&bin).unwrap();
    symlink("/usr/bin/grep", bin.join("grep")).unwrap();
    fs::write(dir.join("matches"), "--\n".repeat(60)).unwrap();

    for (args, stdin, code) in [
        (&["-n", "needle"][..], &b"needle\nother\n"[..], 0),
        (&["-n", "needle"][..], &b""[..], 1),
        (&["needle", "missing"][..], &b""[..], 2),
        (&["-e", "--", "-o", "matches"][..], &b""[..], 0),
    ] {
        let run = |mut command: Command| {
            let mut child = command
                .args(args)
                .current_dir(&dir)
                .env("PATH", &bin)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(stdin).unwrap();
            child.wait_with_output().unwrap()
        };
        let native = run(Command::new("grep"));
        let mut command = trm_command();
        command.args(["grep", "--max", "1"]);
        let wrapped = run(command);
        assert_eq!(native.status.code(), Some(code), "{args:?}");
        assert_eq!(wrapped.status, native.status, "{args:?}");
        assert_eq!(wrapped.stdout, native.stdout, "{args:?}");
        assert_eq!(wrapped.stderr, native.stderr, "{args:?}");
    }

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unicode_character_limits_keep_matches_and_count_omissions() {
    let dir = temp_dir("unicode_limits");
    let run = |args: &[&str]| {
        let out = trm_command().args(args).current_dir(&dir).output().unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };
    let line = format!("{}needle\n", "é".repeat(100));
    fs::write(dir.join("f"), &line).unwrap();
    assert!(run(&["rg", "needle", "f"]).contains(&line));

    let prefix = format!("needle{}", "界😀".repeat(7));
    let exact = format!("{prefix}\r\n");
    let long = format!("{prefix}{}\n", "é界😀".repeat(5));
    fs::write(dir.join("f"), format!("{exact}{long}")).unwrap();
    let cut = format!("{prefix}… [+15 chars]\n");
    for engine in ["rg", "grep"] {
        let out = run(&[engine, "--max-chars", "20", "needle", "f"]);
        assert!(out.contains(&cut), "{engine}: {out}");
        assert_eq!(out.matches(&prefix).count(), 2, "{engine}: {out}");
        if engine == "grep" {
            assert!(out.starts_with(&exact), "{out}");
        }
    }
    assert_eq!(run(&["read", "-c", "20", "f"]), format!("{exact}{cut}"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn grep_keeps_the_bytes_of_a_line_that_is_not_utf8() {
    let dir = temp_dir("grep_invalid_utf8");
    // The stray byte sits inside the part a cut would show, so a lossy cut would change it
    let mut text = b"needle a\xffb ".to_vec();
    text.extend(b"x".repeat(200));
    text.extend(b"\nneedle ");
    text.extend(b"y".repeat(200));
    text.push(b'\n');
    fs::write(dir.join("f"), &text).unwrap();

    // The C locale makes grep match bytes that are not valid UTF-8
    let native = Command::new("grep")
        .args(["-n", "needle", "f"])
        .current_dir(&dir)
        .env("LC_ALL", "C")
        .output()
        .unwrap();
    let wrapped = trm_command()
        .args(["grep", "--max-chars", "40", "-n", "needle", "f"])
        .current_dir(&dir)
        .env("LC_ALL", "C")
        .output()
        .unwrap();

    assert_eq!(wrapped.status, native.status);
    let shown = wrapped.stdout.split(|&b| b == b'\n').collect::<Vec<_>>();
    let original = native.stdout.split(|&b| b == b'\n').collect::<Vec<_>>();
    assert_eq!(
        shown[0], original[0],
        "the line with a stray byte is shown as grep wrote it"
    );
    assert!(
        shown[1].len() < original[1].len(),
        "a valid long line is still cut"
    );
    assert!(wrapped.stderr.is_empty(), "{:?}", wrapped.stderr);

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn grep_limits_are_taken_only_before_greps_own_arguments() {
    let dir = temp_dir("grep_limit_place");
    fs::write(dir.join("many.txt"), "needle\n".repeat(60)).unwrap();
    fs::write(dir.join("words.txt"), "--max\n--max-chars\n--max=3\n").unwrap();
    fs::write(dir.join("dashes.txt"), "--\n--\n").unwrap();
    let run = |args: &[&str]| {
        trm_command()
            .args(["grep", "--no-stats"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap()
    };
    for args in [
        &["-n", "--max", "5", "needle", "many.txt"][..],
        &["-rn", "--max=5", "needle", "."],
        &["needle", "many.txt", "--max", "5"],
        &["-i", "needle", "--max-chars", "40", "many.txt"],
        &["-e", "needle", "--max-chars=40", "many.txt"],
        &["--max", "5", "-n", "--max", "5", "needle", "many.txt"],
        // Here `--` is the pattern, so it does not end the options
        &["-e", "--", "--max", "1", "dashes.txt"],
        &["-ne", "--", "--max=1", "dashes.txt"],
        &["--regexp", "--", "--max-chars", "40", "dashes.txt"],
        &["-r", "--exclude", "--", "--max", "1", "needle", "."],
        &["-r", "--include", "--", "--max", "1", "needle", "."],
        &["-r", "--exclude-dir", "--", "--max", "1", "needle", "."],
        &["--label", "--", "--max", "1", "needle", "many.txt"],
        // grep accepts an unambiguous shortening of a long option
        &["--reg", "--", "--max", "1", "dashes.txt"],
    ] {
        let out = run(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(err.contains("trm grep --max"), "{args:?}: {err}");
        assert!(err.contains("--max-count"), "{args:?}: {err}");
    }
    // Where the word is grep's pattern or another flag's value, it stays literal
    for args in [
        &["--", "--max", "words.txt"][..],
        &["-n", "--", "--max-chars", "words.txt"],
        &["-e", "--", "dashes.txt"],
        &["-e", "--", "--", "dashes.txt"],
        &["-r", "--exclude", "--max", "needle", "."],
        &["-r", "--exclude", "--", "needle", "."],
        &["-r", "--include", "--max-chars", "needle", "."],
        &["-r", "--exclude-dir", "--max=3", "needle", "."],
        &["--label", "--max", "needle", "many.txt"],
        &["--lab", "--max", "needle", "many.txt"],
        &["-e", "--max", "words.txt"],
        &["-ne", "--max=3", "words.txt"],
        &["--regexp", "--max-chars", "words.txt"],
    ] {
        let real = Command::new("grep")
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        for limit in [&[][..], &["--max", "50"]] {
            let ours = run(&[limit, args].concat());
            assert_eq!(ours.stdout, real.stdout, "{limit:?} {args:?}");
            assert_eq!(ours.status.code(), real.status.code(), "{args:?}");
        }
    }
    // BSD grep takes a value for `--context` only after `=`, so this `--max` is not one
    #[cfg(target_os = "macos")]
    assert_eq!(
        run(&["--context", "--max", "1", "needle", "many.txt"])
            .status
            .code(),
        Some(2)
    );
    // A limit that drops lines says so; one that drops nothing stays silent
    let cut = run(&["--max", "5", "-n", "needle", "many.txt"]);
    assert!(
        String::from_utf8_lossy(&cut.stdout).contains("+55 more lines over the --max total"),
        "{cut:?}"
    );
    let whole = run(&["--max", "60", "needle", "many.txt"]);
    assert_eq!(whole.stdout, "needle\n".repeat(60).into_bytes());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_single_matching_file_uses_total_budget_by_default() {
    let dir = temp_dir("rg_single_file_budget");
    let file = "single_matching_file.toml";
    fs::write(
        dir.join(file),
        (1..=16)
            .map(|i| format!("needle_{i:02}\n"))
            .collect::<String>(),
    )
    .unwrap();
    fs::write(dir.join("other.txt"), "no match\n").unwrap();
    let config = dir.join(".trm-test.toml");
    let run = |limits: &[&str], path: &str| {
        let out = trm_command()
            .current_dir(&dir)
            .env("TRM_CONFIG", &config)
            .args(["rg", "--no-stats", "--no-block"])
            .args(limits)
            .args(["needle", path])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    for path in [file, "."] {
        let all = run(&[], path);
        assert_eq!(all.matches("needle_").count(), 16, "{all}");
    }
    let total = run(&["--max", "10"], file);
    assert!(total.contains("+6 more over the total limit"), "{total}");
    let explicit = run(&["--per-file", "6"], file);
    assert!(
        explicit.contains("+10 more over the per-file limit"),
        "{explicit}"
    );
    fs::write(&config, "[rg]\nper_file = 4\n").unwrap();
    let configured = run(&[], file);
    assert!(
        configured.contains("+12 more over the per-file limit"),
        "{configured}"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rg_file_lists_keep_every_native_path_in_captured_output() {
    let dir = temp_dir("rg_file_list_capture");
    let nested = "long_repeated_directory_name_for_test_file_list";
    fs::create_dir(dir.join(nested)).unwrap();
    for i in 0..90 {
        fs::write(
            dir.join(nested).join(format!("path_{i:02}.txt")),
            "needle\n",
        )
        .unwrap();
    }
    for args in [
        &["--files"][..],
        &["-l", "needle"],
        &["--files-without-match", "absent"],
    ] {
        let ours = trm_command()
            .current_dir(&dir)
            .args(["rg", "--no-stats", "--sort", "path"])
            .args(args)
            .output()
            .unwrap();
        let native = Command::new("rg")
            .current_dir(&dir)
            .env_remove("RIPGREP_CONFIG_PATH")
            .args(["--sort", "path"])
            .args(args)
            .output()
            .unwrap();
        assert!(ours.status.success(), "{args:?}: {:?}", ours.stderr);
        assert_eq!(ours.stdout, native.stdout, "{args:?}");
        assert_eq!(String::from_utf8(ours.stdout).unwrap().lines().count(), 90);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rg_limit_notices_name_the_limit_that_dropped_matches() {
    let dir = temp_dir("rg_limit_notice");
    fs::write(dir.join("a.txt"), "needle line\n".repeat(30)).unwrap();
    fs::write(dir.join("b.txt"), "needle line\n".repeat(30)).unwrap();
    let run = |args: &[&str]| {
        let out = trm_command()
            .args(["rg", "--no-stats", "--no-block"])
            .args(args)
            .args(["needle", "."])
            .current_dir(&dir)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let per_file = run(&["--per-file", "4"]);
    assert!(
        per_file.contains("+26 more over the per-file limit"),
        "{per_file}"
    );
    let total = run(&["--max", "10", "--per-file", "100"]);
    assert!(total.contains("+20 more over the total limit"), "{total}");
    assert!(
        total.contains("more matches over the total limit in 1 files"),
        "{total}"
    );
    // No row to stand beside the name of a file with one match
    fs::write(dir.join("c.txt"), "needle line\n").unwrap();
    let none = run(&["--per-file", "0"]);
    let heading = "./c.txt (1)\n… (+1 more over the per-file limit)\n";
    assert!(none.contains(heading), "{none}");
    let _ = fs::remove_dir_all(&dir);
}

/// The default limit per file must not hide matches that `--max N` asked for.
#[test]
fn rg_max_shows_that_many_matches_without_a_limit_per_file() {
    let dir = temp_dir("rg_max_alone");
    let lines = |name: &str, n: usize| -> String {
        (1..=n)
            .map(|i| format!("    needle {name}{i:02} in a line of the sample\n"))
            .collect()
    };
    for (name, n) in [("a", 20), ("b", 9), ("c", 30)] {
        fs::write(dir.join(format!("{name}.txt")), lines(name, n)).unwrap();
    }
    let config = dir.join("trm.toml");
    fs::write(&config, "").unwrap();
    let run = |args: &[&str]| {
        let out = trm_command()
            .env("TRM_CONFIG", &config)
            .args(["rg", "--no-stats"])
            .args(args)
            .args(["needle", "-g", "*.txt"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    // The matches shown per file, with every match either shown or counted as left out
    let shown = |args: &[&str]| {
        let out = run(args);
        let of = |name: &str| out.matches(&format!("needle {name}")).count();
        let counts = [of("a"), of("b"), of("c")];
        let left_out: usize = out
            .split("(+")
            .skip(1)
            .chain(out.split("[trm: +").skip(1))
            .map(|rest| rest.split(' ').next().unwrap().parse::<usize>().unwrap())
            .sum();
        assert_eq!(
            counts.iter().sum::<usize>() + left_out,
            59,
            "{args:?}: {out}"
        );
        counts
    };
    assert_eq!(shown(&["--max", "25"]), [20, 5, 0]);
    assert_eq!(shown(&["--max=32"]), [20, 9, 3]);
    assert_eq!(shown(&["--max", "59"]), [20, 9, 30]);
    assert_eq!(shown(&["--max", "500", "-n"]), [20, 9, 30]);
    // Context lines come after matches, and never take their place
    assert_eq!(shown(&["--max", "29", "-A1"])[..2], [20, 9]);
    // Without `--max`, or with a limit of the user's own, each file is still cut
    assert_eq!(shown(&[]), [6, 6, 6]);
    assert_eq!(shown(&["--max", "25", "--per-file", "4"]), [4, 4, 4]);
    fs::write(&config, "[rg]\nper_file = 3\n").unwrap();
    assert_eq!(shown(&["--max", "25"]), [3, 3, 3]);
    fs::write(&config, "[rg]\nmax_total = 30\n").unwrap();
    assert_eq!(shown(&[]), [6, 6, 6]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn grep_matches_real_grep_and_caps_only_on_request() {
    let dir = temp_dir("grep_parity");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/a.txt"), "alpha secret\nfoo(1)\nbar\n").unwrap();
    fs::write(dir.join(".gitignore"), "ignored.env\n").unwrap();
    fs::write(dir.join("ignored.env"), "secret=1\n").unwrap();
    fs::write(dir.join(".hidden"), "secret=2\n").unwrap();

    for args in [
        &["-r", "secret", "."][..],
        &["-rn", "secret", "."],
        &["-h", "foo", "src/a.txt"],
        &["-E", "foo|bar", "src/a.txt"],
        &["foo(", "src/a.txt"],
        &["-c", "nomatch", "src/a.txt"],
    ] {
        let real = Command::new("grep")
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        let ours = trm_command()
            .args(["grep", "--no-stats"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(ours.stdout, real.stdout, "stdout for {args:?}");
        assert_eq!(ours.status.code(), real.status.code(), "code for {args:?}");
    }

    fs::write(dir.join("many.txt"), "needle\n".repeat(60)).unwrap();
    fs::write(dir.join("flags.txt"), "--raw\n--all\n--no-stats\n").unwrap();
    fs::write(dir.join("dashes.txt"), "--\n".repeat(60)).unwrap();
    let names: Vec<String> = (0..60).map(|i| format!("n{i:02}.dat")).collect();
    for name in &names {
        fs::write(dir.join(name), "needle\n".repeat(60)).unwrap();
    }
    let mut exact: Vec<Vec<&str>> = vec![
        vec!["-e", "--raw", "flags.txt"],
        vec!["-e", "--all", "flags.txt"],
        vec!["--regexp", "--no-stats", "flags.txt"],
        vec!["--", "--raw", "flags.txt"],
        vec!["-o", "needle", "many.txt"],
        vec!["-e", "--", "-o", "dashes.txt"],
    ];
    for flag in ["-c", "-l", "-rc", "--count", "--files-with-matches"] {
        let mut args = vec![flag, "needle"];
        args.extend(names.iter().map(String::as_str));
        exact.push(args);
    }
    for args in exact {
        let real = Command::new("grep")
            .args(&args)
            .current_dir(&dir)
            .output()
            .unwrap();
        let ours = trm_command()
            .args(["grep", "--no-stats", "--max", "5"])
            .args(&args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(ours.stdout, real.stdout, "stdout for {:?}", &args[..2]);
        assert_eq!(ours.status.code(), real.status.code());
    }
    let capped = trm_command()
        .args(["grep", "--no-stats", "--max", "50", "needle", "many.txt"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let text = String::from_utf8(capped.stdout).unwrap();
    assert!(
        text.contains("[trm: +10 more lines over the --max total"),
        "got: {text}"
    );

    let unlimited = trm_command()
        .args(["grep", "--no-stats", "needle", "many.txt"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(unlimited.stdout, "needle\n".repeat(60).into_bytes());

    // trm options still work after the pattern and paths, and after an `-e` value
    for args in [
        &["needle", "many.txt", "--all"][..],
        &["-e", "needle", "many.txt", "--raw"],
        &["--all", "-n", "needle", "many.txt"],
    ] {
        let full = trm_command()
            .args(["grep", "--no-stats"])
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(full.status.success(), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&full.stdout).lines().count(), 60);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_expands_focused_matches_only_when_asked() {
    let dir = temp_dir("rg_block");
    let file = dir.join("Calc.swift");
    fs::write(
        &file,
        "import Foundation\n\nstruct Calc {\n    func computeSpecial() -> Int {\n        let secret = 42\n        return secret * 2\n    }\n    func unrelated() -> Int {\n        return 0\n    }\n}\n",
    )
    .unwrap();
    let search = |config: &std::path::Path, flags: &[&str]| {
        let out = trm_command()
            .env("TRM_CONFIG", config)
            .arg("rg")
            .args(flags)
            .args(["secret", dir.to_str().unwrap(), "--no-stats"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{flags:?}");
        String::from_utf8(out.stdout).unwrap()
    };

    // No config: the matched lines only
    let none = dir.join("missing.toml");
    let s = search(&none, &[]);
    assert!(!s.contains("(match L"), "got: {s}");
    assert!(s.contains("5:let secret = 42"), "got: {s}");
    assert!(s.contains("6:return secret * 2"), "got: {s}");

    // `auto_block = true` brings back the enclosing `computeSpecial` body for 1-3 hits
    let on = dir.join("on.toml");
    fs::write(&on, "[rg]\nauto_block = true\n").unwrap();
    for (config, flags) in [(&on, &[][..]), (&none, &["--block"])] {
        let s = search(config, flags);
        assert!(s.contains("[L4-L7] (match L5)"), "{flags:?} got: {s}");
        assert!(s.contains("func computeSpecial() -> Int"), "got: {s}");
        assert!(
            !s.contains("unrelated"),
            "should not include sibling fn: {s}"
        );
    }
    assert!(!search(&on, &["--no-block"]).contains("(match L"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn trm_rg_searches_piped_stdin_instead_of_directory() {
    use std::io::Write;
    use std::process::Stdio;

    let dir = temp_dir("rg_stdin");
    fs::write(dir.join("disk.txt"), "beta_from_disk\n").unwrap();

    let mut child = trm_command()
        .current_dir(&dir)
        .args(["rg", "beta", "--no-stats"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"alpha\nbeta_from_pipe\ngamma\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(
        s.contains("beta_from_pipe"),
        "expected piped match, got: {s}"
    );
    assert!(
        !s.contains("beta_from_disk"),
        "should not search folder when stdin is piped: {s}"
    );
    assert!(
        !s.contains("<stdin>"),
        "piped rg should omit <stdin> prefix: {s}"
    );

    for (count, limits, shown, omission) in [
        (19, &[][..], 19, None),
        // Leaving out 3 short rows would be longer than showing them
        (53, &[][..], 53, None),
        (
            70,
            &[][..],
            50,
            Some("+20 more matches over the total limit"),
        ),
        (
            19,
            &["--per-file", "6"][..],
            6,
            Some("+13 more matches over the per-file limit"),
        ),
    ] {
        let mut child = trm_command()
            .current_dir(&dir)
            .args(["rg", "hit", "--no-stats"])
            .args(limits)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let payload: String = (1..=count).map(|i| format!("hit_{i:02}\n")).collect();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(!stdout.contains("<stdin>"), "{stdout}");
        assert_eq!(stdout.matches("hit_").count(), shown, "{stdout}");
        match omission {
            Some(message) => assert!(stdout.contains(message), "{stdout}"),
            None => assert!(!stdout.contains("more matches"), "{stdout}"),
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn trm_rg_passes_through_tiny_intact_results_without_false_miss() {
    let dir = temp_dir("rg_tiny_intact_pass");
    let log = dir.join("events.jsonl");
    fs::write(
        dir.join("visual.log"),
        "  1) ✘ first check failed\n  2) ✘ second check failed\n",
    )
    .unwrap();
    fs::create_dir_all(dir.join("nested/subdir")).unwrap();
    fs::write(
        dir.join("nested/subdir/browser.log"),
        (1..=6)
            .map(|i| format!("  {i}) ✘ check {i} failed\n"))
            .collect::<String>(),
    )
    .unwrap();

    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .current_dir(&dir)
            .env_remove("RIPGREP_CONFIG_PATH")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };

    // Tiny intact single-file output saves < 32 bytes: pass through raw instead of grouping.
    let tiny = run(&["rg", "✘", "visual.log"]);
    assert!(!tiny.contains("visual.log (2)"), "{tiny}");
    assert!(tiny.contains("first check failed"), "{tiny}");

    // Polling the same file with --raw should not register a false grouped -> raw miss.
    let _ = run(&["rg", "--raw", "✘", "visual.log"]);
    let stats = run(&["stats", "--since", "all", "--json"]);
    assert!(stats.contains("\"trim_misses\":0"), "{stats}");

    // Larger intact output that saves >= 32 bytes still uses grouped layout.
    let grouped = run(&["rg", "✘", "nested/subdir"]);
    assert!(
        grouped.contains("nested/subdir/browser.log (6)"),
        "{grouped}"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// `trm rg` as an agent reads it, and `rg` run the same way.
fn rg_pair(dir: &std::path::Path, trm_args: &[&str], args: &[&str]) -> (String, String) {
    let ours = trm_command()
        .current_dir(dir)
        .args(["rg", "--no-stats"])
        .args(trm_args)
        .args(args)
        .output()
        .unwrap();
    let native = Command::new("rg")
        .current_dir(dir)
        .env_remove("RIPGREP_CONFIG_PATH")
        .args(args)
        .output()
        .unwrap();
    assert_eq!(ours.status.code(), native.status.code(), "{args:?}");
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (text(ours.stdout), text(native.stdout))
}

/// A row cut to its limit still shows what the search was for, and counts both cut sides.
#[test]
fn rg_cut_rows_show_the_match() {
    let dir = temp_dir("rg_cut_rows");
    let long =
        |before: usize, after: usize| format!("{}NEEDLE{}", "é".repeat(before), "z".repeat(after));
    for (before, after) in [
        (0, 400),
        (90, 400),
        (170, 9),
        (300, 0),
        (300, 500),
        (900, 20),
    ] {
        let line = long(before, after);
        // Indentation is not part of the count, and moves rg's column
        fs::write(dir.join("f"), format!("\t  {line}\n")).unwrap();
        for limit in [None, Some(40), Some(20)] {
            let flag = limit.map(|n| format!("--max-chars={n}"));
            let flags: Vec<&str> = flag.as_deref().into_iter().collect();
            let (out, _) = rg_pair(&dir, &flags, &["-n", "NEEDLE", "f"]);
            let row = out.strip_prefix("1:").unwrap().trim();
            if row == line {
                continue;
            }
            assert!(row.contains("NEEDLE"), "{before} {after} {limit:?}: {out}");
            let (front, rest) = match row.split_once(" chars] …") {
                Some((n, rest)) => (n.strip_prefix("[+").unwrap().parse().unwrap(), rest),
                None => (0, row),
            };
            let (shown, back) = match rest.split_once("… [+") {
                Some((shown, n)) => (shown, n.strip_suffix(" chars]").unwrap().parse().unwrap()),
                None => (rest, 0),
            };
            let kept = shown.chars().count();
            assert_eq!(kept, limit.unwrap_or(180), "{out}");
            assert_eq!(front + kept + back, line.chars().count(), "{out}");
            let all: Vec<char> = line.chars().collect();
            let part: String = all[front..front + kept].iter().collect();
            assert_eq!(shown, part, "{out}");
        }
    }

    // Indentation longer than the limit
    let line = format!("{}{}", " ".repeat(300), long(100, 900));
    fs::write(dir.join("f"), format!("{line}\n")).unwrap();
    let (out, _) = rg_pair(&dir, &[], &["-n", "NEEDLE", "f"]);
    assert!(out.starts_with("1:é") && out.contains("NEEDLE"), "{out}");
    assert!(out.ends_with("… [+826 chars]\n"), "{out}");

    // A cut that would take more room than the text it hides is made only when asked for
    let line = format!("{}NEEDLE", "x".repeat(176));
    fs::write(dir.join("f"), format!("{line}\n").repeat(3)).unwrap();
    fs::write(dir.join("g"), format!("{line}\n").repeat(3)).unwrap();
    let (out, _) = rg_pair(&dir, &[], &["-n", "NEEDLE", "./f", "./g"]);
    assert_eq!(out.matches(&line).count(), 6, "{out}");
    // Also where other savings make the whole shorter than rg's
    let indented = format!("{}{line}\n", " ".repeat(20));
    fs::write(dir.join("h"), indented.repeat(3)).unwrap();
    let (out, _) = rg_pair(&dir, &[], &["-n", "-H", "NEEDLE", "./h"]);
    assert!(out.starts_with("./h (3)\n"), "{out}");
    assert_eq!(out.matches(&format!(":{line}\n")).count(), 3, "{out}");
    let (out, _) = rg_pair(&dir, &["--max-chars=180"], &["-n", "NEEDLE", "./f", "./g"]);
    assert_eq!(out.matches("[+2 chars] …xxx").count(), 6, "{out}");

    // Several matches: the first is shown. Context has none, unless `-v` made it context.
    let two = format!("{}ONE{}TWO", "x".repeat(300), "x".repeat(300));
    fs::write(dir.join("f"), format!("{two}\n{}\n", "y".repeat(400))).unwrap();
    let (out, _) = rg_pair(&dir, &[], &["-n", "-A1", "ONE|TWO", "f"]);
    assert!(out.contains("ONE") && !out.contains("TWO"), "{out}");
    let after = format!("2-{}… [+220 chars]", "y".repeat(180));
    assert_eq!(out.lines().nth(1), Some(after.as_str()), "{out}");
    let (out, _) = rg_pair(&dir, &[], &["-n", "-v", "-B1", "ONE", "f"]);
    let after = format!("2:{}… [+220 chars]", "y".repeat(180));
    assert_eq!(out.lines().nth(1), Some(after.as_str()), "{out}");
    assert!(out.starts_with("1-[+") && out.contains("ONE"), "{out}");
    fs::remove_dir_all(dir).unwrap();
}

/// Beside the line numbers, which `trm` always adds, output is never longer than ripgrep's.
#[test]
fn rg_output_is_no_longer_than_ripgreps_own() {
    let dir = temp_dir("rg_no_longer");
    let body: String = (1..=40).map(|i| format!("needle {i}\nother\n")).collect();
    for name in ["a", "deep/er/file.txt", "2-1-notes.md"] {
        fs::create_dir_all(dir.join("deep/er")).unwrap();
        fs::write(dir.join(name), &body).unwrap();
    }
    fs::write(dir.join("one.txt"), "    needle\n").unwrap();
    for args in [
        &["-n", "needle", "a"][..],
        &["-n", "needle", "one.txt"],
        &["-n", "-H", "needle", "one.txt"],
        &["-n", "-H", "needle", "a"],
        &["-n", "needle 1", "."],
        &["-n", "-C1", "needle 1$", "."],
        &["-n", "-C1", "needle 7", "a"],
        &["-n", "needle", "a", "one.txt"],
        &["-n", "-v", "needle", "a"],
    ] {
        for flags in [&[][..], &["--all"]] {
            let sorted = [&["--sort", "path"][..], args].concat();
            let (ours, native) = rg_pair(&dir, flags, &sorted);
            assert!(ours.len() <= native.len(), "{args:?}:\n{ours}\n{native}");
            // A file is named where rg names it, and only there
            assert_eq!(
                native.contains("one.txt"),
                ours.contains("one.txt"),
                "{args:?}:\n{ours}"
            );
        }
    }
    // One file: rows alone, as rg prints them
    let (ours, native) = rg_pair(&dir, &["--all"], &["-n", "needle", "a"]);
    assert_eq!(ours, native);
    let (ours, _) = rg_pair(&dir, &["--all"], &["needle", "a"]);
    assert_eq!(ours, native, "line numbers are added");
    // Two files: a heading, then rows that cannot be read as another file's
    let (ours, _) = rg_pair(&dir, &["--all"], &["-C1", "needle", "a", "2-1-notes.md"]);
    assert!(
        ours.starts_with("./2-1-notes.md (80)\n1:needle 1\n2-other\n"),
        "{ours}"
    );
    assert!(ours.contains("\na (80)\n1:needle 1\n"), "{ours}");
    fs::remove_dir_all(dir).unwrap();
}

/// The size `trm stats` measures against is what ripgrep prints for the same arguments.
#[test]
fn rg_savings_are_measured_against_ripgreps_own_output() {
    let dir = temp_dir("rg_baseline");
    let body: String = (1..=80)
        .map(|i| format!("        needle number {i}\nother line\n"))
        .collect();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("src/a.txt"), &body).unwrap();
    fs::write(dir.join("src/b.txt"), &body).unwrap();
    // rg's message about it starts like a numbered row
    fs::create_dir(dir.join("1-2")).unwrap();
    fs::write(dir.join("1-2/b.bin"), b"\0needle\n").unwrap();
    for (i, args) in [
        &["-uuu", "needle", "1-2"][..],
        &["needle", "src/a.txt"],
        &["-n", "needle", "src/a.txt"],
        &["-H", "needle", "src/a.txt"],
        &["needle", "src"],
        &["-in", "NEEDLE", "src"],
        &["--line-number", "-C1", "number 1", "src"],
        &["-C2", "number 1$", "src/a.txt"],
        &["-e", "needle", "src/a.txt", "src/b.txt"],
        &["number 7$", "src"],
    ]
    .iter()
    .enumerate()
    {
        let log = dir.join(format!("events{i}.jsonl"));
        let sorted = [&["--sort", "path"][..], args].concat();
        let ours = telemetry_command(&log)
            .current_dir(&dir)
            .env_remove("RIPGREP_CONFIG_PATH")
            .arg("rg")
            .args(&sorted)
            .output()
            .unwrap();
        let (_, native) = rg_pair(&dir, &[], &sorted);
        let event = fs::read_to_string(&log).unwrap();
        for size in [
            format!("\"raw_bytes\":{},", native.len()),
            format!("\"out_bytes\":{},", ours.stdout.len()),
        ] {
            assert!(event.contains(&size), "{args:?}: no {size} in {event}");
        }
    }
    // A block shows more than was asked for, to save a read: that is no loss
    let log = dir.join("block.jsonl");
    let block = telemetry_command(&log)
        .current_dir(&dir)
        .args(["rg", "--block", "number 7$", "src/a.txt"])
        .output()
        .unwrap();
    let event = fs::read_to_string(&log).unwrap();
    let size = block.stdout.len();
    let same = format!("\"raw_bytes\":{size},\"out_bytes\":{size},");
    assert!(event.contains(&same), "no {same} in {event}");
    fs::remove_dir_all(dir).unwrap();
}

/// Finding the match must not make a search slow: asked for columns, rg looks for every
/// match in a line, which takes `x.*y|z` many seconds in a long one.
#[test]
fn rg_finds_the_match_in_a_very_long_line_at_once() {
    // What this prevents takes most of a minute or more; a busy machine is slow too
    let in_time = |start: std::time::Instant| {
        assert!(start.elapsed().as_secs() < 30, "{:?}", start.elapsed());
    };
    let dir = temp_dir("rg_long_line");
    let part = "var foo=1;e.exports=require(3);";
    let line = format!("{}TARGET{}\n", "é".repeat(300), part.repeat(20_000));
    fs::write(dir.join("m.js"), line.repeat(3)).unwrap();
    let start = std::time::Instant::now();
    for args in [
        &["-n", "TARGET|export.*from|require"][..],
        &["-n", "-e", "export.*from|TARGET", "-e", "require"],
        &["-n", "-i", "target|export.*from"],
        &["-n", "-S", "target|export.*from"],
        &["-n", "-F", "-e", "TARGET", "-e", "require("],
        &["-n", "-w", "-e", "éTARGETvar", "-e", "foo"],
        &["-n", "-B2", "TARGET.*missing|require"],
    ] {
        let (out, _) = rg_pair(&dir, &[], &[args, &["m.js"]].concat());
        assert!(out.len() < 2_000, "{args:?}: {}", out.len());
        for row in out.lines() {
            let seen = ["TARGET", "require", "foo"].iter().any(|m| row.contains(m));
            assert!(seen, "{args:?}: {row}");
        }
    }
    // The first match is there, not a later one
    let (out, _) = rg_pair(&dir, &[], &["-n", "require|TARGET", "m.js"]);
    assert_eq!(out.matches("TARGET").count(), 3, "{out}");
    // Where it cannot be found in time, the line keeps its start and its count
    let (out, _) = rg_pair(&dir, &[], &["-n", "-w", "export.*from|require", "m.js"]);
    assert_eq!(out.matches(":ééé").count(), 3, "{out}");
    // It took minutes with columns
    in_time(start);

    // Many lines cost as much as one long line, so the time is limited for all of them
    let start = std::time::Instant::now();
    fs::write(
        dir.join("z"),
        format!("{}\n", "z ".repeat(8_000)).repeat(200),
    )
    .unwrap();
    let (out, _) = rg_pair(&dir, &["--all"], &["-n", "-w", "z.*y|z", "z"]);
    assert_eq!(out.lines().count(), 200, "{}", out.len());
    in_time(start);
    let start = std::time::Instant::now();
    fs::write(dir.join("u"), "z ".repeat(150_000)).unwrap();
    let (out, _) = rg_pair(&dir, &[], &["-n", "z.*y|z|q", "u"]);
    assert!(out.starts_with("1:z z z"), "{}", out.len());
    // rg takes a pattern that closes the group rg itself puts around it, except version 13
    let (out, native) = rg_pair(&dir, &[], &["-n", "z.*y)|(?:z)|(?:w", "u"]);
    assert!(
        native.is_empty() && out.is_empty() || out.starts_with("1:z z z"),
        "{}",
        out.len()
    );
    in_time(start);
    // Short enough lines still show the match
    let line = format!(
        "{}export a;require(b){}",
        "é ".repeat(200),
        ";z".repeat(200)
    );
    fs::write(dir.join("w"), format!("{line}\n").repeat(20)).unwrap();
    let (out, _) = rg_pair(&dir, &[], &["-n", "-w", "export.*from|require", "w"]);
    assert_eq!(out.matches("require").count(), 20, "{out}");

    // The time is limited for every form of repetition, and for all lines together: here
    // two of them take all of it
    let line = format!("{}TARGET b\n", "a ".repeat(4_000));
    fs::write(dir.join("v"), line.repeat(5)).unwrap();
    for repeat in ["*", "+", "{1,}"] {
        let pattern = format!("TARGET|b.{repeat}c");
        let (out, _) = rg_pair(&dir, &[], &["-n", "-w", &pattern, "v"]);
        let shown: Vec<bool> = out.lines().map(|row| row.contains("TARGET")).collect();
        assert_eq!(shown, [true, true, false, false, false], "{pattern}: {out}");
    }
    // Text that only looks like one takes none
    fs::write(dir.join("v"), line.repeat(5).replace("TARGET", "x*{1+}")).unwrap();
    let (out, _) = rg_pair(&dir, &[], &["-n", "-F", "x*{1+}", "v"]);
    assert_eq!(out.matches("x*{1+}").count(), 5, "{out}");
    fs::remove_dir_all(dir).unwrap();
}

/// A log can hold what rg printed about a binary file, and code often ends in a bracket.
#[test]
fn rg_shortens_a_file_that_holds_rgs_own_message() {
    let dir = temp_dir("rg_notice_text");
    let notice = "z.bin: binary file matches (found \"\\0\" byte around offset 7)";
    let call: String = (0..200)
        .map(|i| format!("            call(needle, {i})\n"))
        .collect();
    for (name, last) in [
        ("code", String::new()),
        ("log", format!("needle {notice}\n")),
        ("source", format!("needle(\"{notice}\");\n")),
    ] {
        fs::write(dir.join(name), format!("{call}{last}")).unwrap();
        let (out, native) = rg_pair(&dir, &[], &["-n", "needle", name]);
        assert!(out.len() * 2 < native.len(), "{name}: {}", out.len());
        let (out, _) = rg_pair(&dir, &["--max", "3"], &["-n", "needle", name]);
        assert!(
            out.contains("(+") && out.lines().count() == 4,
            "{name}: {out}"
        );
        // With every row, the last one is there
        let (out, _) = rg_pair(&dir, &["--all"], &["-n", "needle", name]);
        assert_eq!(out.lines().count(), 200 + last.lines().count(), "{name}");
        assert!(out.ends_with(&last), "{name}: {out}");
    }
    fs::remove_dir_all(dir).unwrap();
}

/// A byte-order mark, a match after `-m`, `(?x)` and anchors do not move the window.
#[test]
fn rg_cut_rows_show_the_match_in_odd_places() {
    let dir = temp_dir("rg_cut_odd");
    let wide = "x".repeat(400);
    fs::write(
        dir.join("f"),
        format!("\u{feff}{wide}NEEDLE\n{wide}NEEDLE\n"),
    )
    .unwrap();
    for args in [
        &["-n", "NEEDLE", "f"][..],
        &["-n", "NEEDLE$", "f"],
        &["-n", "-m1", "-A1", "NEEDLE", "f"],
        &["-n", "(?i)needle", "f"],
        &["-n", "(?x) NEED LE", "f"],
        &["-n", "a|(NEEDLE)", "f"],
        &["-n", "--", "NEEDLE", "f"],
    ] {
        let (out, _) = rg_pair(&dir, &[], args);
        assert_eq!(out.matches("NEEDLE").count(), 2, "{args:?}: {out}");
        assert!(out.len() < 500, "{args:?}: {out}");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rg_names_that_look_like_rows_stay_apart() {
    let dir = temp_dir("rg_row_names");
    let body = "                      error one\n".repeat(3);
    fs::write(dir.join("0.log"), &body).unwrap();
    fs::write(dir.join("12"), "x\ny\nerror two\n").unwrap();
    let (out, _) = rg_pair(&dir, &[], &["error"]);
    let want = "0.log (3)\n1:error one\n2:error one\n3:error one\n./12:3:error two\n";
    assert_eq!(out, want);
    // A name that ends in a newline: everything as rg prints it
    fs::remove_file(dir.join("0.log")).unwrap();
    fs::write(dir.join("end\n"), "error\n").unwrap();
    let (ours, native) = rg_pair(&dir, &[], &["-n", "--sort", "path", "error"]);
    assert_eq!(ours, native);
    // rg's message about a binary file is not row 1 of a file
    fs::create_dir(dir.join("1-2")).unwrap();
    fs::write(dir.join("1-2/b.bin"), b"\0needle\n").unwrap();
    // Nor are the two halves of a name rows 1 and 2
    let halves = "1-a\n2-b";
    fs::write(dir.join(halves), b"\0needle\n").unwrap();
    fs::create_dir(dir.join("3-4")).unwrap();
    fs::write(dir.join("3-4").join(halves), b"\0needle\n").unwrap();
    for (name, args) in [
        ("3-4/1-a\n2-b", &["-uuu", "needle", "3-4"][..]),
        (
            "1-2/b.bin",
            &["-uuu", "needle", "1-2/b.bin", "1-2/b.bin"][..],
        ),
        ("1-2/b.bin", &["-uuu", "needle", "1-2"]),
        (halves, &["-uuu", "-H", "needle", halves]),
        (halves, &["-uuu", "needle", halves, halves]),
    ] {
        for flags in [&[][..], &["--max-chars=30"], &["--max=1"]] {
            let (ours, native) = rg_pair(&dir, flags, args);
            assert!(native.starts_with(&format!("{name}: binary")), "{native}");
            assert_eq!(ours, native, "{flags:?} {args:?}");
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rg_block_does_not_wait_for_a_pipe_that_was_read() {
    let dir = temp_dir("rg_fifo");
    let fifo = dir.join("fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let mut child = trm_command()
        .current_dir(&dir)
        .args(["rg", "--no-stats", "--block", "needle", "fifo"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Opening a pipe waits for its reader, which is not there if trm has failed
    let start = std::time::Instant::now();
    let writer = {
        let fifo = fifo.clone();
        std::thread::spawn(move || fs::write(fifo, "needle one\nother\n"))
    };
    while child.try_wait().unwrap().is_none() {
        if start.elapsed().as_secs() > 20 {
            child.kill().unwrap();
            panic!("trm waits for the pipe");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "1:needle one\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    writer.join().unwrap().unwrap();
    fs::remove_dir_all(dir).unwrap();
}

/// Runs `trm rg --block` and gives what it printed and what it said on stderr.
fn rg_block(dir: &std::path::Path, args: &[&str]) -> (String, String) {
    let out = trm_command()
        .current_dir(dir)
        .env_remove("RIPGREP_CONFIG_PATH")
        .args(["rg", "--no-stats", "--block"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}");
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (text(out.stdout), text(out.stderr))
}

#[test]
fn rg_rows_keep_the_end_of_their_lines() {
    let dir = temp_dir("rg_line_ends");
    let line = |i| format!("\t\t        value {i} \t \n");
    let lines: String = (0..5).map(line).collect();
    fs::write(dir.join("ws"), format!("{lines}  \t\n\u{a0}end\u{a0}\r\n")).unwrap();
    let kept: String = (0..5)
        .map(|i| format!("{}:value {i} \t \n", i + 1))
        .collect();
    for flags in [&[][..], &["--all"], &["--max", "9"]] {
        let (out, _) = rg_pair(&dir, flags, &["-n", r"\s+$", "ws"]);
        assert_eq!(out, format!("{kept}6:  \t\n7:\u{a0}end\u{a0}\r\n"));
    }
    // A long line is cut around the blanks at its end
    fs::write(dir.join("ws"), format!("{} \t \n", "x".repeat(400))).unwrap();
    let (out, _) = rg_pair(&dir, &[], &["-n", r"\s+$", "ws"]);
    assert!(
        out.starts_with("1:[+223 chars] …xx") && out.ends_with("x \t \n"),
        "{out:?}"
    );
    fs::remove_dir_all(dir).unwrap();
}

/// A block is meant for a function: long lines around a short match are not shown.
#[test]
fn rg_blocks_have_a_limit_in_bytes() {
    let dir = temp_dir("rg_block_bytes");
    let wide = |c: &str| format!("{}\n", c.repeat(50_000)).repeat(8);
    fs::write(
        dir.join("min.js"),
        format!("{}needle()\n{}", wide("a"), wide("b")),
    )
    .unwrap();
    let (out, err) = rg_block(&dir, &["needle", "min.js"]);
    assert_eq!(out, "9:needle()\n");
    assert_eq!(
        err,
        "trm rg: --block not applied: min.js has a block of over 12 KB around the match\n"
    );
    // What fits is shown, and the rest is counted
    fs::write(dir.join("a.js"), "function f() {\n  needle();\n}\n").unwrap();
    let (out, err) = rg_block(&dir, &["needle", "min.js", "a.js"]);
    let shown = "a.js [L1-L3] (match L2):\nfunction f() {\n  needle();\n}\n";
    assert_eq!(
        out,
        format!("{shown}[trm: +1 more matches — pass --no-block for grouped list]\n")
    );
    assert_eq!(err, "");
    // Automatic expansion never leaves a match out
    let config = dir.join("on.toml");
    fs::write(&config, "[rg]\nauto_block = true\n").unwrap();
    for (files, want) in [
        (&["min.js"][..], "9:needle()\n"),
        (&["a.js"], shown),
        (
            &["a.js", "min.js"],
            "a.js:2:  needle();\nmin.js:9:needle()\n",
        ),
    ] {
        let out = trm_command()
            .current_dir(&dir)
            .env_remove("RIPGREP_CONFIG_PATH")
            .env("TRM_CONFIG", &config)
            .args(["rg", "--no-stats", "--sort", "path", "needle"])
            .args(files)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), want, "{files:?}");
        assert!(out.stderr.is_empty(), "{:?}", out.stderr);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rg_blocks_count_only_matches_that_are_not_shown() {
    let dir = temp_dir("rg_block_count");
    let calls = |n: usize| -> String { (0..n).map(|i| format!("    needle{i}();\n")).collect() };
    let whole = format!("fn f() {{\n{}}}\n", calls(5));
    fs::write(dir.join("blk.rs"), &whole).unwrap();
    let (out, err) = rg_block(&dir, &["needle", "blk.rs"]);
    assert_eq!(out, format!("blk.rs [L1-L7] (match L2):\n{whole}"));
    assert_eq!(err, "");
    // Three functions of 48 lines: two of them make the limit of 120
    let function = |name: &str| {
        let body = "    let x = 1;\n".repeat(45);
        format!("fn {name}() {{\n    needle();\n{body}}}\n")
    };
    let (a, b, c) = (function("a"), function("b"), function("c"));
    fs::write(dir.join("three.rs"), format!("{a}{b}{c}")).unwrap();
    let (out, err) = rg_block(&dir, &["needle", "three.rs"]);
    assert_eq!(
        out,
        format!(
            "three.rs [L1-L48] (match L2):\n{a}\nthree.rs [L49-L96] (match L50):\n{b}\
             [trm: +1 more matches — pass --no-block for grouped list]\n"
        )
    );
    assert_eq!(err, "");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rg_blocks_that_overlap_are_one() {
    let dir = temp_dir("rg_block_overlap");
    let text = |lines: std::ops::RangeInclusive<usize>| -> String {
        let line = |i| match i {
            22 | 32 | 77 => format!("needle {i}\n"),
            _ => format!("line {i}\n"),
        };
        lines.map(line).collect()
    };
    fs::write(dir.join("big.txt"), text(1..=100)).unwrap();
    let (out, _) = rg_block(&dir, &["needle", "big.txt"]);
    assert_eq!(
        out,
        format!(
            "big.txt [L14-L40] (match L22, L32):\n{}\nbig.txt [L69-L85] (match L77):\n{}",
            text(14..=40),
            text(69..=85)
        )
    );
    // A function next to such a window
    let body = "    let x = 1;\n".repeat(10);
    let file = format!("fn a() {{\n{body}}}\n// needle\n\nfn b() {{\n    needle();\n{body}}}\n");
    fs::write(dir.join("f.rs"), &file).unwrap();
    let (out, _) = rg_block(&dir, &["needle", "f.rs"]);
    let shown: String = file.split_inclusive('\n').skip(4).collect();
    assert_eq!(out, format!("f.rs [L5-L27] (match L13, L16):\n{shown}"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rg_blocks_read_a_file_as_rg_does_or_say_why_not() {
    let dir = temp_dir("rg_block_reasons");
    let body = "fn needle() {\n    x();\n}\n";
    fs::write(dir.join("bom.rs"), format!("\u{feff}{body}")).unwrap();
    let (out, err) = rg_block(&dir, &["needle", "bom.rs"]);
    assert_eq!(out, format!("bom.rs [L1-L3] (match L1):\n{body}"));
    assert_eq!(err, "");
    fs::write(dir.join("lat.rs"), b"// \xe9\nfn a() {\n    needle();\n}\n").unwrap();
    let (out, err) = rg_block(&dir, &["needle", "lat.rs"]);
    assert_eq!(out, "3:    needle();\n");
    assert_eq!(err, "trm rg: --block not applied: lat.rs is not UTF-8\n");
    fs::remove_dir_all(dir).unwrap();
}

/// Only grep knows where a pattern matches: every cut row must show that place.
#[test]
fn grep_cut_rows_show_the_match_of_a_pattern() {
    let dir = temp_dir("grep_cut_pattern");
    let run = |args: &[&str]| {
        let out = trm_command()
            .current_dir(&dir)
            .args(["grep", "--no-stats", "--max-chars", "60"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
        assert!(out.stderr.is_empty(), "{args:?}: {:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };
    // `é` is two bytes, and the text holds near misses of the matches
    let z = "é xneedle_1 needle ".repeat(20);
    let text = format!("{z}needle_42(a) b\\c {z}");
    fs::write(dir.join("f"), format!("before {z}\n{text}\n\n{text}\n")).unwrap();
    for args in [
        &["-n", "needle_[0-9][0-9]", "f"][..],
        &["-n", "needle_4*2", "f"],
        &["-n", "\\(needle_4\\)2(a)", "f"],
        &["-n", ".*needle_42", "f"],
        &["-n", ".*2(a)", "f"],
        &["-n", "\\(needle_\\)42.*\\1", "f"],
        &["-n", "needle_4\nneedle_[5-9]", "f"],
        &["-nE", "needle_(42|7)", "f"],
        &["-nE", "nothing|needle_[0-9]{2}", "f"],
        &["-nE", "^.*needle_4+", "f"],
        &["-nE", "[(]a[)] b", "f"],
        &["-ni", "NEEDLE_[2-9]", "f"],
        &["-nw", "needle_[0-9]*", "f"],
        &["-nwE", "needle_1|needle_42", "f"],
        &["-rn", "needle_[2-9]", "."],
        &["-rn", "needle_[2-9]", "f"],
        &["-r", "needle_42", "f"],
    ] {
        let out = run(args);
        let rows: Vec<_> = out.lines().collect();
        assert_eq!(rows.len(), 2, "{args:?}: {out}");
        for row in rows {
            assert!(row.contains("needle_42(a) b\\c"), "{args:?}: {row}");
            assert!(row.chars().count() < 100, "{args:?}: {row}");
        }
    }
    // Rows without a match are cut from the start
    let start = "é xneedle_1 needle é xneedle_1";
    let out = run(&["-n", "-B1", "needle_4[0-9]", "f"]);
    let rows: Vec<_> = out.lines().collect();
    assert_eq!(rows.len(), 4, "{out}");
    assert!(rows[0].starts_with(&format!("1-before {start}")), "{out}");
    assert!(rows[1].contains("needle_42(a)"), "{out}");
    let out = run(&["-nv", "needle_4[0-9]", "f"]);
    assert!(out.starts_with(&format!("1:before {start}")), "{out}");
    // A name that takes up the limit hides neither itself nor the match
    let name = "n".repeat(70);
    fs::write(dir.join(&name), format!("{text}\n")).unwrap();
    for pattern in ["needle_42", "needle_4[0-9]"] {
        let out = run(&["-Hn", pattern, &name]);
        assert!(out.starts_with(&format!("{name}:1:[+")), "{out}");
        assert!(out.contains("needle_42"), "{out}");
    }
    // Longer than one read, and in one line
    fs::write(dir.join("big"), format!("{}\n", text.repeat(300)).repeat(3)).unwrap();
    for args in [
        &["-n", "needle_4[0-9]", "big"][..],
        &["-nE", r"needle_4[0-9]\([^)]*\)", "big"],
        &["-nw", "needle_4[0-9]", "big"],
    ] {
        let out = run(args);
        assert_eq!(out.matches("needle_42(a)").count(), 3, "{args:?}: {out}");
        assert!(out.len() < 400, "{args:?}: {out}");
    }
    fs::remove_dir_all(dir).unwrap();
}

/// A row that hides the match is worse than a long one.
#[test]
fn grep_rows_stay_whole_where_the_match_cannot_be_found() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("grep_no_place");
    let text = format!("{} needle_42", "z".repeat(300));
    fs::write(dir.join("f"), format!("{text}\n")).unwrap();
    let bin = dir.join("bin");
    fs::create_dir(&bin).unwrap();
    // A grep that does not know `-b`
    let fake = "#!/bin/sh\ncase \" $* \" in *' -b '*) exit 2;; esac\nPATH=/usr/bin:/bin exec grep \"$@\"\n";
    fs::write(bin.join("grep"), fake).unwrap();
    fs::set_permissions(bin.join("grep"), fs::Permissions::from_mode(0o755)).unwrap();
    let out = trm_command()
        .current_dir(&dir)
        .env("PATH", &bin)
        .args([
            "grep",
            "--no-stats",
            "--max-chars",
            "60",
            "needle_4[0-9]",
            "f",
        ])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(out.stdout).unwrap(), format!("{text}\n"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn grep_cut_rows_show_plain_text_that_was_searched_for() {
    let dir = temp_dir("grep_cut_rows");
    let run = |args: &[&str]| {
        let out = trm_command()
            .current_dir(&dir)
            .args(["grep", "--no-stats", "--max-chars"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };
    let (z, q) = ("z".repeat(300), "q".repeat(50));
    fs::create_dir(dir.join("d")).unwrap();
    fs::write(dir.join("d/long.txt"), format!("a\n{z} needle {q}\n")).unwrap();
    let window = format!(
        "{} needle {}… [+17 chars]\n",
        "z".repeat(19),
        "q".repeat(33)
    );
    for (args, row) in [
        (&["60", "needle", "d/long.txt"][..], ""),
        (&["67", "-Hn", "needle", "./d/long.txt"], "./d/long.txt:2:"),
        (&["62", "-n", "needle", "d/long.txt"], "2:"),
    ] {
        let out = run(args);
        let cut = out.strip_prefix(row).unwrap_or_else(|| panic!("{out}"));
        let (front, rest) = cut.split_once(" chars] …").unwrap();
        assert!(rest.contains(" needle "), "{out}");
        let front: usize = front.strip_prefix("[+").unwrap().parse().unwrap();
        let (shown, back) = rest.split_once("… [+").unwrap();
        let back: usize = back.strip_suffix(" chars]\n").unwrap().parse().unwrap();
        assert_eq!(front + shown.len() + back, 358, "{out}");
        if row.is_empty() {
            assert_eq!(rest, window, "{out}");
        }
    }
    // A name can begin like the one before it and go on with a number
    let names = ["app.log", "app.log-20240501", "app.log-3-x:4"];
    for name in names {
        fs::write(dir.join(name), format!("a\n{z} needle\nb\n")).unwrap();
    }
    let out = run(&[
        "60",
        "-nC1",
        "needle",
        "app.log",
        "app.log-20240501",
        "app.log-3-x:4",
    ]);
    for name in names {
        let start = format!("{name}:2:[+");
        let row = out.lines().find(|row| row.starts_with(&start));
        assert!(
            row.is_some_and(|row| row.ends_with(" needle")),
            "{name}: {out}"
        );
    }
    // Many files, each with many places where a name could end
    fs::create_dir(dir.join("many")).unwrap();
    let pairs = "\"k-1\":\"2024-05-01T10:00:00\",".repeat(60);
    for i in 0..500 {
        fs::write(
            dir.join(format!("many/f-{i:03}.json")),
            format!("{pairs}needle\n"),
        )
        .unwrap();
    }
    for args in [
        &["90", "--max", "500", "-rn"][..],
        &["90", "--max", "500", "-r"],
    ] {
        let out = run(&[args, &["needle", "many"]].concat());
        assert_eq!(out.lines().count(), 500, "{out}");
        for row in out.lines() {
            assert!(
                row.starts_with("many/f-") && row.contains(".json:"),
                "{row}"
            );
            assert!(row.ends_with("needle"), "{row}");
        }
    }
    // Indentation counts too, and does not take the room of the text
    fs::write(
        dir.join("ind.txt"),
        format!("{}needle {q}\n", " ".repeat(200)),
    )
    .unwrap();
    let indented = format!(
        "[+180 chars] …{}needle {}… [+17 chars]\n",
        " ".repeat(20),
        "q".repeat(33)
    );
    for pattern in ["needle", "ne*dle"] {
        assert_eq!(run(&["60", pattern, "ind.txt"]), indented);
    }
    assert_eq!(
        run(&["20", "needle", "ind.txt"]),
        format!(
            "[+194 chars] …      needle {}… [+43 chars]\n",
            "q".repeat(7)
        )
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rg_help_is_ripgreps_own() {
    for args in [&["--help"][..], &["-h"], &["--version"], &["-h", "foo"]] {
        let run = |mut command: Command| {
            let out = command.args(args).output().unwrap();
            (out.stdout, out.stderr, out.status.code())
        };
        let mut ours = trm_command();
        ours.arg("rg");
        assert_eq!(run(ours), run(Command::new("rg")), "{args:?}");
    }
}
