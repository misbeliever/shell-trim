use super::*;

#[test]
fn live_locations_stay_out_of_export_and_search_patterns_stay_out_of_telemetry() {
    let dir = temp_dir("live_locations").canonicalize().unwrap();
    let log = dir.join("events.jsonl");
    let repo = dir.join("private-checkout");
    let project = dir.join("private-cargo");
    let source = repo.join("private-search-root");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir_all(project.join("src")).unwrap();
    fs::write(source.join("input.txt"), "PRIVATE_SEARCH_PATTERN\n").unwrap();
    fs::write(project.join("src/lib.rs"), "").unwrap();
    fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"live-location-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .output()
            .unwrap()
            .status
            .success()
    );
    for (args, label, location) in [
        (
            vec![
                "rg",
                "--raw",
                "-e",
                "PRIVATE_SEARCH_PATTERN",
                "private-checkout/private-search-root",
            ],
            "rg",
            &source,
        ),
        (
            vec![
                "grep",
                "-rne",
                "PRIVATE_SEARCH_PATTERN",
                "private-checkout/private-search-root",
            ],
            "grep",
            &source,
        ),
        (
            vec!["git", "-C", "private-checkout", "status"],
            "git:status",
            &repo,
        ),
        (
            vec!["cargo", "check", "--manifest-path=private-cargo/Cargo.toml"],
            "cargo:check",
            &project,
        ),
    ] {
        let out = telemetry_command(&log)
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let events = fs::read_to_string(&log).unwrap();
        let event = events.lines().last().unwrap();
        assert!(event.contains(&format!("\"path\":\"{label}\"")), "{event}");
        assert!(
            event.contains(&format!("\"location\":\"{}\"", location.display())),
            "{event}"
        );
        assert!(!events.contains("PRIVATE_SEARCH_PATTERN"), "{events}");
    }
    let export = telemetry_command(&log)
        .args(["export", "--since", "all"])
        .output()
        .unwrap();
    assert!(export.status.success());
    let report = String::from_utf8(export.stdout).unwrap();
    for name in ["private-checkout", "private-search-root", "private-cargo"] {
        assert!(!report.contains(name), "{report}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stats_reads_existing_telemetry_when_lock_is_unavailable() {
    let dir = temp_dir("stats_without_lock");
    let source = dir.join("input.txt");
    let log = dir.join("events.jsonl");
    fs::write(&source, "example input\n").unwrap();
    let run = |args: &[&str]| telemetry_command(&log).args(args).output().unwrap();
    assert!(
        run(&["read", source.to_str().unwrap(), "--raw"])
            .status
            .success()
    );
    let lock = dir.join(".events.lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();

    let stats = run(&["stats", "--json"]);
    assert!(stats.status.success());
    assert!(
        String::from_utf8(stats.stdout)
            .unwrap()
            .contains("\"events\":1,")
    );
    assert!(!run(&["stats", "--reset"]).status.success());
    assert!(log.is_file());

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn telemetry_tracks_gross_net_drilldowns_and_misses() {
    let dir = temp_dir("telemetry");
    let log = dir.join("events.jsonl");
    let file = dir.join("large.swift");
    let mut src = String::from("import Foundation\n\n");
    for i in 0..40 {
        src.push_str(&format!("// helper {i}\nfunc f{i}() {{\n"));
        for j in 0..8 {
            src.push_str(&format!("    let x{j} = {j}\n"));
        }
        src.push_str("}\n");
    }
    fs::write(&file, &src).unwrap();

    // 1. Outline read (auto on >300 lines)
    let r1 = telemetry_command(&log)
        .args(["read", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(r1.status.success());

    // 2. Targeted raw slice (<50% of file) -> outline drill-down, NOT a miss!
    let r2 = telemetry_command(&log)
        .args(["read", file.to_str().unwrap(), "-r", "3-15"])
        .output()
        .unwrap();
    assert!(r2.status.success());

    // 3. Minimal read followed immediately by full raw read -> trim miss!
    let r3 = telemetry_command(&log)
        .args(["read", file.to_str().unwrap(), "--minimal"])
        .output()
        .unwrap();
    assert!(r3.status.success());

    for _ in 0..2 {
        let reread = telemetry_command(&log)
            .args(["read", file.to_str().unwrap(), "--raw"])
            .output()
            .unwrap();
        assert!(reread.status.success());
    }

    let stats = telemetry_command(&log)
        .args(["stats", "--json"])
        .output()
        .unwrap();
    assert!(stats.status.success());
    let json = String::from_utf8(stats.stdout).unwrap();
    assert!(json.contains("\"events\":5"), "got: {json}");
    assert!(json.contains("\"outline_drilldowns\":1"), "got: {json}");
    assert!(json.contains("\"trim_misses\":1"), "got: {json}");

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn stats_never_prints_control_characters_from_the_log() {
    let dir = temp_dir("stats_controls");
    let log = dir.join("events.jsonl");
    // An agent reads this file, then reads it again in full
    let file = dir.join("evil\u{1b}]0;PWNED\u{7}\n\u{9b}2Jname.rs");
    let lines: String = (0..200)
        .map(|n| format!("// note {n}\npub fn f{n}() {{}}\n"))
        .collect();
    fs::write(&file, lines).unwrap();
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_AGENT", "codex")
            .env("TRM_MODEL", "m\u{1b}[8m")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };
    let path = file.to_str().unwrap();
    run(&["read", path, "--minimal"]);
    run(&["read", path, "--raw"]);
    // A mode that trm itself never writes
    let mode = r"M\u001b]0;P\u0007\n\u009b2J";
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut events = fs::read_to_string(&log).unwrap();
    for (ts, mode) in [(now - 2, mode), (now - 1, "all")] {
        events.push_str(&format!(
            "{{\"ts\":{ts},\"cmd\":\"rg\",\"path\":\"rg\",\"lang\":\"text\",\"req_mode\":\"{mode}\",\"eff_mode\":\"{mode}\",\"fp\":\"same\",\"total_lines\":10,\"raw_bytes\":9000,\"out_bytes\":900,\"raw_tokens\":3000,\"out_tokens\":300}}\n"
        ));
    }
    fs::write(&log, events).unwrap();
    for args in [
        &["stats", "--misses", "--by-agent", "--by-model", "--by-lang"][..],
        &["stats", "--recommend"],
    ] {
        let text = run(args);
        let bad = text.chars().find(|c| c.is_control() && *c != '\n');
        assert_eq!(bad, None, "{args:?}: {text:?}");
        if args.contains(&"--misses") {
            assert!(
                text.contains(r"evil\u{1b}]0;PWNED\u{7}\n\u{9b}2Jname.rs [minimal -> raw"),
                "{text}"
            );
            assert!(
                text.contains(r"[M\u{1b}]0;P\u{7}\n\u{9b}2J -> all"),
                "{text}"
            );
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stats_explains_estimated_reduction_and_ripgrep_all_concentration() {
    let dir = temp_dir("output_reduction");
    let log = dir.join("events.jsonl");
    let search = |ts, path, requested, effective, fp, raw, out| {
        format!(
            "{{\"ts\":{ts},\"cmd\":\"rg\",\"path\":\"{path}\",\"lang\":\"text\",\"req_mode\":\"{requested}\",\"eff_mode\":\"{effective}\",\"fp\":\"{fp}\",\"total_lines\":10,\"raw_bytes\":{raw},\"out_bytes\":{out},\"raw_tokens\":{raw},\"out_tokens\":{out}}}\n"
        )
    };
    let mut records = String::new();
    for (ts, cmd, path, mode, fp, raw, out) in [
        (1, "rg", "rg", "grouped", "same", 100, 20),
        (2, "rg", "rg", "all", "same", 900, 300),
        (3, "rg", "grep", "all", "different", 50, 25),
        (4, "map", "map", "auto", "", 0, 0),
    ] {
        let req_mode = if mode == "all" { "all" } else { "auto" };
        records.push_str(&format!(
            "{{\"ts\":{ts},\"cmd\":\"{cmd}\",\"path\":\"{path}\",\"lang\":\"text\",\"req_mode\":\"{req_mode}\",\"eff_mode\":\"{mode}\",\"fp\":\"{fp}\",\"total_lines\":10,\"raw_bytes\":{raw},\"out_bytes\":{out},\"raw_tokens\":{raw},\"out_tokens\":{out}}}\n"
        ));
    }
    fs::write(&log, records).unwrap();
    let report = |flags: &[&str]| {
        let output = telemetry_command(&log)
            .args(["stats", "--since", "all"])
            .args(flags)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        String::from_utf8(output.stdout).unwrap()
    };
    let json = report(&["--json"]);
    for expected in [
        "\"wasted_tokens\":20",
        "\"net_saved_tokens\":685",
        "\"token_counts_estimated\":true",
        "\"sized_calls\":3",
        "\"median_gross_tokens\":80.0",
        "\"rg_all_calls\":1",
        "\"rg_all_raw_share_pct\":85.7",
        "\"net_pct_without_rg_all\":70.0",
    ] {
        assert!(json.contains(expected), "missing {expected}: {json}");
    }
    let text = report(&["--misses"]);
    assert!(text.contains("[grouped -> all after 1s,"), "{text}");
    assert!(text.contains("Estimated tool-output reduction"), "{text}");
    assert!(text.contains("70.0%"), "{text}");

    fs::write(
        &log,
        search(1, "rg", "auto", "grouped", "same", 100, 20)
            + &search(2, "rg", "all", "raw", "same", 0, 0),
    )
    .unwrap();
    let json = report(&["--json"]);
    for expected in [
        "\"net_saved_pct\":60.0",
        "\"rg_all_calls\":1",
        "\"rg_all_raw_share_pct\":0.0",
        "\"net_pct_without_rg_all\":80.0",
    ] {
        assert!(json.contains(expected), "missing {expected}: {json}");
    }
    fs::write(&log, search(2, "rg", "all", "raw", "same", 0, 0)).unwrap();
    let json = report(&["--json"]);
    assert!(json.contains("\"rg_all_raw_share_pct\":null"), "{json}");
    assert!(json.contains("\"net_pct_without_rg_all\":null"), "{json}");
    let text = report(&[]);
    assert!(
        text.contains("rg --all calls: 1, output size unknown"),
        "{text}"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn telemetry_scopes_misses_per_agent_and_model() {
    let dir = temp_dir("telemetry_agents");
    let log = dir.join("events.jsonl");
    let file = dir.join("large.swift");
    let mut src = String::from("import Foundation\n\n");
    for i in 0..30 {
        src.push_str(&format!("// helper {i}\nfunc f{i}() {{\n"));
        for j in 0..8 {
            src.push_str(&format!("    let x{j} = {j}\n"));
        }
        src.push_str("}\n");
    }
    fs::write(&file, &src).unwrap();

    // Codex reads minimal
    let _ = telemetry_command(&log)
        .env("TRM_AGENT", "codex")
        .env("TRM_MODEL", "openai/gpt-5.4")
        .args(["read", file.to_str().unwrap(), "--minimal"])
        .output()
        .unwrap();

    // Antigravity reads raw right after -> must NOT count as a miss for Codex!
    let _ = telemetry_command(&log)
        .env("TRM_AGENT", "antigravity")
        .env("TRM_MODEL", "google/gemini-pro")
        .args(["read", file.to_str().unwrap(), "--raw"])
        .output()
        .unwrap();

    let stats_no_miss = telemetry_command(&log)
        .args(["stats", "--json"])
        .output()
        .unwrap();
    let j1 = String::from_utf8(stats_no_miss.stdout).unwrap();
    assert!(
        j1.contains("\"trim_misses\":0"),
        "cross-agent false miss: {j1}"
    );

    // Now Codex itself re-reads raw -> SHOULD count as 1 miss for Codex only
    let _ = telemetry_command(&log)
        .env("TRM_AGENT", "codex")
        .env("TRM_MODEL", "openai/gpt-5.4")
        .args(["read", file.to_str().unwrap(), "--raw"])
        .output()
        .unwrap();

    let codex_stats = telemetry_command(&log)
        .args(["stats", "--agent", "codex", "--json"])
        .output()
        .unwrap();
    let j2 = String::from_utf8(codex_stats.stdout).unwrap();
    assert!(j2.contains("\"events\":2"), "got: {j2}");
    assert!(j2.contains("\"trim_misses\":1"), "got: {j2}");

    let agy_stats = telemetry_command(&log)
        .args(["stats", "--agent", "antigravity", "--json"])
        .output()
        .unwrap();
    let j3 = String::from_utf8(agy_stats.stdout).unwrap();
    assert!(j3.contains("\"trim_misses\":0"), "got: {j3}");

    let _ = fs::remove_dir_all(&dir);
}

/// Such a read stops at the end of its range, so only the next one tells the file's length.
#[cfg(unix)]
#[test]
fn a_file_read_again_after_a_filtered_range_is_a_miss() {
    for (again, misses) in [
        (&["--raw"][..], 1),
        (&["-r", "1-190"], 1),
        (&["-r", "1-20"], 0),
    ] {
        let store = Store::new("filtered_range_retry");
        let code: String = (0..100)
            .map(|i| format!("// note {i}\nfn f{i}() {{}}\n"))
            .collect();
        fs::write(store.home.join("a.rs"), code).unwrap();
        // An agent's session, as only its ranges are compared with earlier ones
        let read = |args: &[&str]| {
            let out = trm_command()
                .env("TRM_HOME", &store.home)
                .env("TRM_TELEMETRY_DIR", store.home.join("telemetry"))
                .env("TRM_SESSION", "one")
                .env_remove("TRM_NO_TELEMETRY")
                .current_dir(&store.home)
                .args([&["read", "a.rs"], args].concat())
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
        };
        read(&["--minimal", "-r", "1-150"]);
        read(again);
        let json = store.run(&["stats", "--json"]);
        let expected = format!("\"trim_misses\":{misses},");
        assert!(json.contains(&expected), "{again:?}: {json}");
        fs::remove_dir_all(&store.home).unwrap();
    }
}

#[test]
fn piped_search_retries_require_matching_results() {
    use std::process::Stdio;

    let dir = temp_dir("piped_search_retries");
    let log = dir.join("events.jsonl");
    let search = |args: &[&str], suffix: &str| {
        let mut child = telemetry_command(&log)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = format!("hit common\nhit private-{suffix}{}\n", "x".repeat(100));
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        assert!(child.wait_with_output().unwrap().status.success());
    };
    let check = |count: usize| {
        let out = telemetry_command(&log)
            .args(["stats", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let json = String::from_utf8(out.stdout).unwrap();
        assert!(json.contains(&format!("\"trim_misses\":{count}")), "{json}");
    };
    search(&["rg", "--max", "1", "hit"], "a");
    search(&["rg", "--all", "hit"], "b");
    check(0);
    search(&["rg", "--all", "hit"], "a");
    check(1);
    search(&["rg", "--max", "1", "hit", "-"], "a");
    search(&["rg", "--raw", "hit", "-"], "b");
    search(&["grep", "--max", "1", "hit"], "a");
    search(&["grep", "--raw", "hit"], "b");
    check(1);
    assert!(!fs::read_to_string(&log).unwrap().contains("private-"));
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn search_text_is_never_stored_and_fingerprints_need_the_local_key() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("search_privacy");
    let log = dir.join("logs/events.jsonl");
    fs::create_dir_all(dir.join("logs")).unwrap();
    fs::write(dir.join("f"), "hunter2-secret\n").unwrap();
    // Written by an older version, with the text and an unkeyed fingerprint
    fs::write(
        &log,
        concat!(
            r#"{"ts":5,"cmd":"rg","path":"rg:old-secret","fp":"0123456789abcdef","lang":"search","req_mode":"auto","eff_mode":"raw","total_lines":1,"raw_bytes":10,"out_bytes":10,"raw_tokens":3,"out_tokens":3}"#,
            "\n",
            r#"{"ts":6,"cmd":"git","path":"git:diff","fp":"aaaa","lang":"git","req_mode":"auto","eff_mode":"raw","total_lines":1,"raw_bytes":10,"out_bytes":10,"raw_tokens":3,"out_tokens":3}"#,
            "\n",
        ),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    for engine in ["rg", "rg", "grep"] {
        run(&[engine, "hunter2-secret", "f"]);
    }
    let stored = fs::read_to_string(&log).unwrap();
    for text in ["hunter2-secret", "old-secret", "0123456789abcdef"] {
        assert!(!stored.contains(text), "{text}: {stored}");
    }
    // Old totals survive, other commands keep their fingerprint
    assert_eq!(stored.lines().count(), 5, "{stored}");
    assert!(stored.contains(r#""fp":"aaaa""#), "{stored}");
    let prints: Vec<&str> = stored
        .lines()
        .skip(2)
        .map(|l| {
            l.split("\"fp\":\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
        })
        .collect();
    assert_eq!(prints[0], prints[1], "a retry must match");
    assert_ne!(prints[0], prints[2], "engines differ");
    let key = dir.join("logs/fingerprint.key");
    assert_eq!(fs::read(&key).unwrap().len(), 16);
    assert_eq!(
        fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // Another key gives another fingerprint for the same command
    fs::write(&key, [7u8; 16]).unwrap();
    run(&["rg", "hunter2-secret", "f"]);
    assert!(
        !fs::read_to_string(&log)
            .unwrap()
            .lines()
            .last()
            .unwrap()
            .contains(prints[0])
    );
    let report = run(&["export", "--since", "all", "--with-text"]);
    for text in ["hunter2-secret", "old-secret"] {
        assert!(!report.contains(text), "{text}: {report}");
    }

    // `stats` cleans text written afterwards by an older version
    let mut file = fs::OpenOptions::new().append(true).open(&log).unwrap();
    writeln!(file, r#"{{"ts":7,"cmd":"rg","path":"rg:late-secret","lang":"search","req_mode":"auto","eff_mode":"raw","raw_bytes":1,"out_bytes":1,"raw_tokens":1,"out_tokens":1}}"#).unwrap();
    run(&["stats"]);
    assert!(!fs::read_to_string(&log).unwrap().contains("late-secret"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_oversized_log_drops_its_oldest_records() {
    let dir = temp_dir("log_limit");
    let log = dir.join("events.jsonl");
    fs::write(dir.join("f"), "text\n").unwrap();
    let padding = "p".repeat(1000);
    let old: String = (0..11_000)
        .map(|i| format!(r#"{{"ts":{i},"cmd":"read","path":"{padding}{i}","lang":"text","req_mode":"auto","eff_mode":"raw","raw_bytes":1,"out_bytes":1,"raw_tokens":1,"out_tokens":1}}"#) + "\n")
        .collect();
    fs::write(&log, &old).unwrap();
    assert!(old.len() > 10 * 1024 * 1024);
    let out = telemetry_command(&log)
        .args(["read", "f"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    let kept = fs::read_to_string(&log).unwrap();
    assert!(kept.len() <= 8 * 1024 * 1024, "{}", kept.len());
    assert!(kept.len() > 7 * 1024 * 1024, "{}", kept.len());
    assert!(!kept.contains(&format!("{padding}0\"")), "oldest kept");
    assert!(kept.contains(&format!("{padding}10999\"")), "newest lost");
    // The record just written is there, and every record is complete
    assert!(kept.lines().last().unwrap().contains("\"cmd\":\"read\""));
    assert!(kept.lines().all(|l| l.starts_with('{') && l.ends_with('}')));
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn search_text_cleanup_retries_until_it_succeeds() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("scrub_retry");
    let logs = dir.join("logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(dir.join("f"), "text\n").unwrap();
    let log = logs.join("events.jsonl");
    let marker = logs.join("events.jsonl.search-text-removed");
    let old = "{\"ts\":5,\"cmd\":\"rg\",\"path\":\"rg:old-secret\",\"lang\":\"search\",\"req_mode\":\"auto\",\"eff_mode\":\"raw\",\"raw_bytes\":1,\"out_bytes\":1,\"raw_tokens\":1,\"out_tokens\":1}\n";
    // Interrupted after the key was saved and before any log was rewritten
    fs::write(logs.join("fingerprint.key"), [3u8; 16]).unwrap();
    fs::write(&log, old).unwrap();
    fs::write(logs.join(".events.lock"), "").unwrap();
    let search = || {
        let out = telemetry_command(&log)
            .args(["grep", "text", "f"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success());
    };
    let mode = |bits| fs::set_permissions(&logs, fs::Permissions::from_mode(bits)).unwrap();

    // The log can be appended to, but no replacement can be written beside it
    mode(0o500);
    search();
    assert!(!marker.exists(), "a failed cleanup was marked done");
    assert!(fs::read_to_string(&log).unwrap().contains("old-secret"));

    mode(0o700);
    search();
    let stored = fs::read_to_string(&log).unwrap();
    assert!(!stored.contains("old-secret"), "{stored}");
    assert_eq!(stored.lines().count(), 3, "{stored}");
    assert!(marker.exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn each_log_file_has_its_own_cleanup_marker() {
    let dir = temp_dir("scrub_two_logs");
    fs::write(dir.join("f"), "text\n").unwrap();
    let old = "{\"ts\":5,\"cmd\":\"rg\",\"path\":\"rg:old-secret\",\"lang\":\"search\",\"req_mode\":\"auto\",\"eff_mode\":\"raw\",\"raw_bytes\":1,\"out_bytes\":1,\"raw_tokens\":1,\"out_tokens\":1}\n";
    for name in ["a.jsonl", "b.jsonl"] {
        fs::write(dir.join(name), old).unwrap();
    }
    for name in ["a.jsonl", "b.jsonl"] {
        let log = dir.join(name);
        let out = telemetry_command(&log)
            .args(["grep", "text", "f"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success());
        let stored = fs::read_to_string(&log).unwrap();
        assert!(!stored.contains("old-secret"), "{name}: {stored}");
        assert!(dir.join(format!("{name}.search-text-removed")).exists());
    }
    let _ = fs::remove_dir_all(&dir);
}

fn recommendations_with_config(log: &std::path::Path, config: &std::path::Path) -> String {
    let output = telemetry_command(log)
        .env("TRM_CONFIG", config)
        .args(["stats", "--recommend", "--since", "all"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn stats_recommendations_pair_evidence_actions_and_working_well() {
    let dir = temp_dir("recommend");
    let log = dir.join("events.jsonl");
    let config = dir.join("config.toml");
    fs::write(&config, "[read]\noutline_lines = 150\n").unwrap();
    for file_idx in 0..9 {
        let file = dir.join(format!("Mid{file_idx}.swift"));
        let mut src = String::from("import Foundation\n\n");
        for i in 0..22 {
            src.push_str(&format!("func f{i}() {{\n"));
            for j in 0..8 {
                src.push_str(&format!("    let v{j} = {j}\n"));
            }
            src.push_str("}\n");
        }
        fs::write(&file, &src).unwrap();

        let _ = telemetry_command(&log)
            .env("TRM_CONFIG", &config)
            .env("TRM_AGENT", "codex")
            .args(["read", file.to_str().unwrap()])
            .output()
            .unwrap();
        if file_idx < 4 {
            let _ = telemetry_command(&log)
                .env("TRM_CONFIG", &config)
                .env("TRM_AGENT", "codex")
                .args(["read", file.to_str().unwrap(), "--raw"])
                .output()
                .unwrap();
        }
        if file_idx == 0 {
            let _ = telemetry_command(&log)
                .env("TRM_CONFIG", &config)
                .env("TRM_AGENT", "codex")
                .args(["read", file.to_str().unwrap()])
                .output()
                .unwrap();
        }
    }
    let small_file = dir.join("Below201.swift");
    let mut small_src = String::from("import Foundation\n\n");
    for i in 0..18 {
        small_src.push_str(&format!("func f{i}() {{\n"));
        for j in 0..8 {
            small_src.push_str(&format!("    let v{j} = {j}\n"));
        }
        small_src.push_str("}\n");
    }
    fs::write(&small_file, small_src).unwrap();
    for args in [
        vec!["read", small_file.to_str().unwrap()],
        vec!["read", small_file.to_str().unwrap(), "--raw"],
    ] {
        let _ = telemetry_command(&log)
            .env("TRM_CONFIG", &config)
            .env("TRM_AGENT", "codex")
            .args(args)
            .output()
            .unwrap();
    }

    let block_file = dir.join("Blocks.swift");
    let mut block_src = String::from("import Foundation\n\n");
    for i in 0..5 {
        block_src.push_str(&format!("func f{i}() {{ let token{i} = {i} }}\n"));
    }
    fs::write(&block_file, block_src).unwrap();
    for i in 0..5 {
        let query = format!("token{i}");
        let _ = telemetry_command(&log)
            .args(["rg", &query, block_file.to_str().unwrap(), "--block"])
            .output()
            .unwrap();
    }

    let out = telemetry_command(&log)
        .env("TRM_CONFIG", &config)
        .args(["stats", "--recommend"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.contains("Recommendations:"), "got: {s}");
    assert!(
        s.contains("Review the outline threshold for 201–260 line files"),
        "got: {s}"
    );
    assert!(
        s.contains("4 of 10 outlined reads in this range were followed by a raw retry."),
        "got: {s}"
    );
    assert!(s.contains("Consider: outline_lines = 260"), "got: {s}");
    assert!(s.contains("Working well:"), "got: {s}");
    assert!(s.contains("5 expansions, 0 follow-ups (0%)"), "got: {s}");

    let other = dir.join("other.toml");
    fs::copy(&config, &other).unwrap();
    let unrelated = recommendations_with_config(&log, &other);
    assert!(
        !unrelated.contains("Review the outline threshold"),
        "{unrelated}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stats_resolves_unknown_model_from_session_transcript() {
    assert_antigravity_session_model("antigravity-cli", "gemini-4-neon-medium");
    assert_antigravity_session_model("antigravity", "gemini-4-neon-high");
}

fn assert_antigravity_session_model(client: &str, model: &str) {
    let fake_home = temp_dir(client);
    let log = fake_home.join("events.jsonl");
    let session_id = "test-conv-1234";
    let transcript_dir = fake_home
        .join(".gemini")
        .join(client)
        .join("brain")
        .join(session_id)
        .join(".system_generated/logs");
    fs::create_dir_all(&transcript_dir).unwrap();
    fs::write(
        transcript_dir.join("transcript.jsonl"),
        format!("{{\"type\":\"PLANNER_RESPONSE\",\"model\":\"{model}\"}}\n"),
    )
    .unwrap();

    // Write an event with model="unknown" and session=session_id
    let sample = fake_home.join("Sample.swift");
    fs::write(&sample, "let a = 1\n").unwrap();
    let _ = telemetry_command(&log)
        .env("TRM_AGENT", "antigravity")
        .env("TRM_SESSION", session_id)
        .env_remove("TRM_MODEL")
        .env_remove("GEMINI_MODEL")
        .args(["read", sample.to_str().unwrap()])
        .output()
        .unwrap();

    let stats = telemetry_command(&log)
        .env("TRM_HOME", &fake_home)
        .args(["stats", "--by-model"])
        .output()
        .unwrap();
    assert!(stats.status.success());
    let out = String::from_utf8(stats.stdout).unwrap();
    assert!(
        out.contains(&format!("google/{model}")),
        "expected resolved model in stats: {out}"
    );

    let _ = fs::remove_dir_all(&fake_home);
}

#[test]
fn stats_tracks_mid_session_model_switch_by_timestamp() {
    let fake_home = temp_dir("model_switch");
    let log = fake_home.join("events.jsonl");
    let sid = "codex-switch-999";
    let sess_dir = fake_home.join(".codex/sessions/2026/11/26");
    fs::create_dir_all(&sess_dir).unwrap();

    // Session starts on gpt-6.1-sol at 12:00:00Z, switches to gpt-6-luna at 12:30:00Z
    // 2026-11-26T12:00:00Z = 1795694400; 12:30:00Z = 1795696200
    fs::write(
        sess_dir.join(format!("rollout-{sid}.jsonl")),
        concat!(
            "{\"timestamp\":\"2026-11-26T12:00:00Z\",\"payload\":{\"model\":\"gpt-6.1-sol\",\"model_provider_id\":\"openai\"}}\n",
            "{\"timestamp\":\"2026-11-26T12:30:00Z\",\"payload\":{\"model\":\"gpt-6-luna\",\"model_provider_id\":\"openai\"}}\n",
        ),
    )
    .unwrap();

    // Two events: one at 12:10:00Z (1795695000), one at 12:40:00Z (1795696800)
    let ev1 = format!(
        "{{\"ts\":1795695000,\"cmd\":\"read\",\"agent\":\"codex\",\"session\":\"{sid}\",\"provider\":\"unknown\",\"model\":\"unknown\",\"path\":\"/a.swift\",\"lang\":\"swift\",\"req_mode\":\"auto\",\"eff_mode\":\"outline\",\"range\":null,\"total_lines\":300,\"raw_bytes\":4000,\"out_bytes\":400,\"raw_tokens\":1000,\"out_tokens\":100}}"
    );
    let ev2 = format!(
        "{{\"ts\":1795696800,\"cmd\":\"read\",\"agent\":\"codex\",\"session\":\"{sid}\",\"provider\":\"unknown\",\"model\":\"unknown\",\"path\":\"/b.swift\",\"lang\":\"swift\",\"req_mode\":\"auto\",\"eff_mode\":\"outline\",\"range\":null,\"total_lines\":300,\"raw_bytes\":4000,\"out_bytes\":400,\"raw_tokens\":1000,\"out_tokens\":100}}"
    );
    fs::write(&log, format!("{ev1}\n{ev2}\n")).unwrap();

    let stats = telemetry_command(&log)
        .env("TRM_HOME", &fake_home)
        .args(["stats", "--by-model"])
        .output()
        .unwrap();
    assert!(stats.status.success());
    let out = String::from_utf8(stats.stdout).unwrap();
    assert!(
        out.contains("openai/gpt-6.1-sol"),
        "missing first model: {out}"
    );
    assert!(
        out.contains("openai/gpt-6-luna"),
        "missing switched model: {out}"
    );

    let _ = fs::remove_dir_all(&fake_home);
}

/// The transcripts are where `trm audit` reads them.
#[test]
fn reports_find_sessions_in_the_folders_codex_and_claude_are_told_to_use() {
    let home = temp_dir("moved_sessions");
    let (codex, claude) = (home.join("cx"), home.join("cc"));
    fs::create_dir_all(codex.join("sessions")).unwrap();
    fs::create_dir_all(claude.join("projects/p")).unwrap();
    // 2026-11-26T12:00:00Z = 1795694400
    fs::write(
        codex.join("sessions/rollout-codex-1.jsonl"),
        concat!(
            r#"{"timestamp":"2026-11-26T12:00:00Z","type":"session_meta","payload":{"id":"codex-1","model":"gpt-9-test"}}"#,
            "\n",
            r#"{"timestamp":"2026-11-26T12:00:01Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t"}}"#,
            "\n",
            r#"{"timestamp":"2026-11-26T12:20:00Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"t"}}"#,
            "\n",
        ),
    )
    .unwrap();
    fs::write(
        claude.join("projects/p/claude-1.jsonl"),
        "{\"timestamp\":\"2026-11-26T12:00:00Z\",\"message\":{\"model\":\"claude-9-test\"}}\n",
    )
    .unwrap();
    let log = home.join("events.jsonl");
    let events: String = ["codex", "claude"]
        .map(|agent| {
            format!(
                "{{\"ts\":1795695000,\"cmd\":\"read\",\"agent\":\"{agent}\",\"session\":\"{agent}-1\",\"path\":\"/a.rs\",\"lang\":\"rust\",\"req_mode\":\"auto\",\"eff_mode\":\"outline\",\"total_lines\":300,\"raw_bytes\":4000,\"out_bytes\":400,\"raw_tokens\":1000,\"out_tokens\":100}}\n"
            )
        })
        .concat();
    fs::write(&log, events).unwrap();
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_HOME", &home)
            .env("CODEX_HOME", &codex)
            .env("CLAUDE_CONFIG_DIR", &claude)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };
    let stats = run(&["stats", "--by-model"]);
    for model in ["gpt-9-test", "claude-9-test"] {
        assert!(stats.contains(model), "{stats}");
    }
    let report = run(&["export", "-s", "all"]);
    assert!(report.contains("\"matched_events\":1,"), "{report}");
    fs::remove_dir_all(&home).unwrap();
}

#[test]
fn reports_outline_drilldown_rate_for_targeted_headings_and_full_retries() {
    let dir = temp_dir("outline_drilldown_rate");
    let log = dir.join("events.jsonl");
    let doc = dir.join("guide.md");
    let prose = "An example paragraph with enough detail to outline. ".repeat(75);
    fs::write(
        &doc,
        format!("# Start\n{prose}\n# Middle Section\n{prose}\n# End\n{prose}\n"),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", dir.join("config.toml"))
            .env("TRM_AGENT", "codex")
            .env("TRM_SESSION", "outline-rate")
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

    let file = doc.to_str().unwrap();
    assert!(run(&["read", file]).contains("-s <heading>"));
    let targeted = run(&["read", file, "-s", "Middle Section"]);
    assert!(targeted.contains("# Middle Section") && !targeted.contains("# End"));
    run(&["read", file]);
    run(&["read", file, "--raw"]);
    let expected = "markdown outline drill-down rate: 50.0% (targeted 1, possible misses 1)";
    assert!(run(&["stats", "--by-lang"]).contains(expected));

    let report = run(&["export", "--since", "all"]);
    assert!(
        report.contains(r#""outline_drilldown_pct": 50.0"#),
        "{report}"
    );
    let report_path = dir.join("report.json");
    fs::write(&report_path, report).unwrap();
    assert!(run(&["inspect", report_path.to_str().unwrap()]).contains(expected));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stats_splits_raw_into_slice_pass_raw_and_export_lists_large_passthroughs() {
    let dir = temp_dir("raw_mode_split");
    let log = dir.join("events.jsonl");

    // 1. Small file -> auto passthrough ("pass")
    let small_file = dir.join("small.txt");
    fs::write(&small_file, "line 1\nline 2\n").unwrap();
    let _ = telemetry_command(&log)
        .args(["read", small_file.to_str().unwrap()])
        .output()
        .unwrap();

    // 2. Ranged read -> "slice"
    let _ = telemetry_command(&log)
        .args(["read", small_file.to_str().unwrap(), "-r", "1-2"])
        .output()
        .unwrap();

    // 3. Explicit --raw -> "raw"
    let _ = telemetry_command(&log)
        .args(["read", small_file.to_str().unwrap(), "--raw"])
        .output()
        .unwrap();

    // 4. Medium markdown (~100 lines, >300 tok, under outline_lines) -> large auto passthrough
    let md_file = dir.join("notes.md");
    let mut md = String::new();
    for i in 0..100 {
        md.push_str(&format!(
            "Paragraph {i}: some prose line that has enough characters to pass 300 tokens.\n"
        ));
    }
    fs::write(&md_file, &md).unwrap();
    let _ = telemetry_command(&log)
        .args(["read", md_file.to_str().unwrap()])
        .output()
        .unwrap();

    let cat_file = dir.join("exact.txt");
    fs::write(&cat_file, &md).unwrap();
    let exact = telemetry_command(&log)
        .args(["cat", cat_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(exact.status.success());
    assert_eq!(exact.stdout, md.as_bytes());
    assert!(fs::read_to_string(&log).unwrap().contains("exact.txt"));

    let stats_out = telemetry_command(&log)
        .args(["stats", "--since", "all"])
        .output()
        .unwrap();
    assert!(stats_out.status.success());
    let s = String::from_utf8_lossy(&stats_out.stdout);
    assert!(s.contains("slice"), "expected slice in By mode: {s}");
    assert!(s.contains("pass"), "expected pass in By mode: {s}");
    assert!(s.contains("raw"), "expected explicit raw in By mode: {s}");

    let exp_out = telemetry_command(&log)
        .args(["export", "--with-text", "--since", "all"])
        .output()
        .unwrap();
    assert!(exp_out.status.success());
    let e = String::from_utf8_lossy(&exp_out.stdout);
    assert!(e.contains("\"large_passthroughs_count\": 1"), "got: {e}");
    assert!(!e.contains("exact.txt"), "cat should not be listed: {e}");
    assert!(
        e.contains("notes.md"),
        "expected notes.md in large_passthroughs: {e}"
    );
    assert!(
        !e.contains("\"small.txt\""),
        "small.txt should not be a large passthrough: {e}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn repeated_operations_rank_cumulative_output_and_keep_modes_separate() {
    let dir = temp_dir("repeated_operations");
    let log = dir.join("events.jsonl");
    let mut events = String::new();
    for (cmd, path, fp, requested, effective, tokens) in [
        ("git", "git:diff", "a", "raw", "raw", 600),
        ("git", "git:diff", "a", "all", "all", 600),
        ("git", "git:diff", "a", "auto", "raw", 600),
        ("git", "git:diff", "b", "auto", "raw", 2_000),
        ("read", "AGENTS.md", "", "auto", "raw", 500),
        ("read", "AGENTS.md", "", "raw", "raw", 500),
        ("rg", "rg", "c", "auto", "grouped", 200),
        ("rg", "rg", "c", "all", "all", 200),
    ] {
        let fingerprint = if fp.is_empty() {
            "null".to_string()
        } else {
            format!(r#""{fp}""#)
        };
        events.push_str(&format!(
            r#"{{"ts":100,"cmd":"{cmd}","path":"{path}","fp":{fingerprint},"lang":"text","req_mode":"{requested}","eff_mode":"{effective}","total_lines":100,"raw_bytes":10000,"out_bytes":1000,"raw_tokens":2500,"out_tokens":{tokens}}}"#
        ));
        events.push('\n');
    }
    fs::write(&log, events).unwrap();
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_HOME", &dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let stats = run(&["stats", "--recommend"]);
    let start = stats.find("Repeated operations by output tokens").unwrap();
    let ranking = &stats[start..stats.find("Recommendations:").unwrap()];
    let rows: Vec<Vec<&str>> = ranking
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert_eq!(
        rows[1],
        [
            "operation",
            "match",
            "calls",
            "out_tok",
            "raw",
            "all",
            "pass"
        ]
    );
    assert_eq!(
        rows[2],
        ["git:diff", "invocation", "3", "1,800", "1", "1", "1"]
    );
    assert!(ranking.find("git:diff").unwrap() < ranking.find("AGENTS.md").unwrap());
    assert!(!ranking.contains("2,000"), "{ranking}");
    // A tip is listed once, however many rows it applies to
    assert_eq!(
        ranking.matches("trm audit --context").count(),
        1,
        "{ranking}"
    );
    assert_eq!(
        ranking.matches("Use git diff --stat").count(),
        1,
        "{ranking}"
    );

    let report = run(&["export", "--since", "all", "--anon"]);
    assert!(!report.contains("private-fixture-query"), "{report}");
    let report_path = dir.join("report.json");
    fs::write(&report_path, report).unwrap();
    let inspect = run(&["inspect", report_path.to_str().unwrap()]);
    assert!(inspect.contains("Repeated operations by output tokens"));
    assert!(
        inspect.contains("1,800 tok over 3 calls  git:diff"),
        "{inspect}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn telemetry_opt_out_preserves_existing_events() {
    let dir = temp_dir("telemetry_opt_out");
    let log = dir.join("events.jsonl");
    let src = dir.join("example.rs");
    fs::write(&src, "fn main() {}\n").unwrap();
    fs::write(&log, "existing log\n").unwrap();

    let output = trm_command()
        .env("TRM_NO_TELEMETRY", "1")
        .env("TRM_LOG_PATH", &log)
        .args(["read", src.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("fn main() {}"));
    assert_eq!(fs::read_to_string(&log).unwrap(), "existing log\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn turn_savings_reports_coverage_and_stops_replay_at_compaction() {
    let dir = temp_dir("turn_savings");
    let transcripts = dir.join("sessions");
    fs::create_dir(&transcripts).unwrap();
    let mut transcript =
        String::from("{\"type\":\"session_meta\",\"payload\":{\"id\":\"session\"}}\n");
    for (index, start) in [0, 10, 20, 30].into_iter().enumerate() {
        if index == 2 {
            transcript.push_str("{\"type\":\"compacted\"}\n");
        }
        for (kind, seconds) in [("task_started", start), ("task_complete", start + 8)] {
            transcript.push_str(&format!(
                "{{\"timestamp\":\"1970-01-01T00:00:{seconds:02}.100Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"{kind}\",\"turn_id\":\"{index}\"}}}}\n"
            ));
        }
    }
    // Binary tool output in one line must not hide the rest of the session
    let mut bytes = transcript.into_bytes();
    let first_line = bytes.iter().position(|&b| b == b'\n').unwrap() + 1;
    bytes.splice(
        first_line..first_line,
        b"{\"output\":\"\xff\xfe\"}\n".iter().copied(),
    );
    fs::write(transcripts.join("session.jsonl"), bytes).unwrap();
    let log = dir.join("events.jsonl");
    let mut contents = String::new();
    for (ts, session, saved) in [
        (2, "session", 30),
        (32, "session", 10),
        (10, "session", 20),
        (12, "missing", 40),
    ] {
        contents.push_str(&format!(
            "{{\"ts\":{ts},\"agent\":\"codex\",\"session\":\"{session}\",\"cmd\":\"read\",\"path\":\"a.rs\",\"lang\":\"rust\",\"req_mode\":\"auto\",\"eff_mode\":\"minimal\",\"total_lines\":20,\"raw_bytes\":400,\"out_bytes\":100,\"raw_tokens\":{},\"out_tokens\":10}}\n",
            saved + 10
        ));
    }
    contents.push_str(r#"{"ts":3,"agent":"codex","session":"session","cmd":"read","path":"a.rs","lang":"rust","req_mode":"raw","eff_mode":"raw","raw_bytes":400,"out_bytes":400,"raw_tokens":40,"out_tokens":40}"#);
    contents.push('\n');
    for (ts, session, range) in [
        (4, "session", "1-5"),
        (5, "session", "3-7"),
        (6, "other", "1-20"),
        (32, "session", "6-9"),
        (33, "session", "3-7"),
    ] {
        contents.push_str(&format!(
            "{{\"ts\":{ts},\"agent\":\"codex\",\"session\":\"{session}\",\"cmd\":\"read\",\"path\":\"overlap.rs\",\"lang\":\"rust\",\"req_mode\":\"raw\",\"eff_mode\":\"raw\",\"range\":\"{range}\",\"total_lines\":20,\"raw_bytes\":40,\"out_bytes\":40,\"raw_tokens\":10,\"out_tokens\":10}}\n"
        ));
    }
    // Output expansion in the fourth turn must not inflate the early share.
    contents.push_str(r#"{"ts":34,"agent":"codex","session":"session","cmd":"read","path":"expanded.rs","lang":"rust","req_mode":"auto","eff_mode":"minimal","raw_bytes":40,"out_bytes":140,"raw_tokens":10,"out_tokens":35}"#);
    contents.push('\n');
    fs::write(&log, contents).unwrap();
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_HOME", &dir)
            .env("TRM_AUDIT_DIR", format!("codex:{}", transcripts.display()))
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
    let plain = run(&["stats", "--since", "all", "--json"]);
    assert!(!plain.contains("turn_savings"));
    let stats = run(&["stats", "--since", "all", "--recommend", "--json"]);
    assert!(
        stats.contains(
            "\"overlapping_reads\":3,\"overlapping_lines\":10,\"early_overlapping_lines\":3"
        ),
        "{stats}"
    );
    let export = run(&["export", "--since", "all", "--anon"]);
    for report in [stats, export.clone()] {
        assert!(report.contains("\"matched_events\":8"), "{report}");
        assert!(
            report.contains("\"matched_gross_saved_tokens\":15"),
            "{report}"
        );
        assert!(
            report.contains("\"early_gross_saved_tokens\":30"),
            "{report}"
        );
        assert!(report.contains("\"modeled_replay_tokens\":30"), "{report}");
    }
    let recommendations = run(&["stats", "--since", "all", "--recommend"]);
    assert!(
        recommendations.lines().any(|line| {
            line.split_whitespace().collect::<Vec<_>>() == ["a.rs", "10", "10", "1"]
        }),
        "{recommendations}"
    );
    assert!(
        recommendations.lines().any(|line| {
            line.split_whitespace().collect::<Vec<_>>() == ["overlap.rs", "10", "3", "3"]
        }),
        "{recommendations}"
    );
    assert!(
        recommendations.contains("Turn savings:\n  Matched events"),
        "{recommendations}"
    );
    // Titles, text and commands stand apart, and a pipe never gets cut or wrapped text
    assert!(
        recommendations.contains("\nRecommendations:\n"),
        "{recommendations}"
    );
    assert!(!recommendations.contains('\u{1b}'), "{recommendations}");
    let path = dir.join("report.json");
    fs::write(&path, export).unwrap();
    let inspect = run(&["inspect", path.to_str().unwrap()]);
    assert!(
        inspect.contains("75.0% of matched positive estimated savings"),
        "{inspect}"
    );
    let source = dir.join("truncated.rs");
    fs::write(
        &source,
        (1..=60)
            .map(|line| format!("line {line}\n"))
            .collect::<String>(),
    )
    .unwrap();
    for (range, expected) in [("1-50", "line 1"), ("40-60", "line 40")] {
        let out = telemetry_command(&log)
            .env("TRM_HOME", &dir)
            .env("TRM_SESSION", "truncation")
            .args([
                "read",
                source.to_str().unwrap(),
                "--raw",
                "-r",
                range,
                "--max-lines",
                "1",
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(
            String::from_utf8(out.stdout).unwrap().lines().next(),
            Some(expected)
        );
    }
    let stats = run(&["stats", "--since", "all", "--recommend", "--json"]);
    assert!(
        stats.contains("\"repeated_read_overlap_basis\":\"requested_ranges\""),
        "{stats}"
    );
    assert!(
        stats.contains("truncated.rs\",\"overlapping_reads\":1,\"overlapping_lines\":11"),
        "{stats}"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn map_before_discovery_suppresses_the_repo_orientation_hint() {
    let dir = temp_dir("map_before_discovery");
    let log = dir.join("events.jsonl");
    for path in ["a.rs", "b.rs", "c.rs"] {
        fs::write(dir.join(path), "fn test() {}\n").unwrap();
    }

    let run = |session: &str, args: &[&str]| {
        let output = telemetry_command(&log)
            .current_dir(&dir)
            .env("TRM_HOME", &dir)
            .env("TRM_SESSION", session)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    fs::create_dir(dir.join("unrelated")).unwrap();
    for session in ["before", "after", "no-map-1", "no-map-2", "unrelated"] {
        if session == "before" {
            run(session, &["map"]);
        }
        if session == "unrelated" {
            run(session, &["map", "unrelated"]);
        }
        run(session, &["read", "a.rs", "b.rs", "c.rs", "a.rs", "--raw"]);
        if session == "after" {
            run(session, &["map"]);
        }
    }

    let report = run("report", &["stats", "--since", "all", "--recommend"]);
    assert!(!report.contains("Run: trm map on"), "{report}");
    fs::create_dir(dir.join(".git")).unwrap();
    let contents = fs::read_to_string(&log).unwrap();
    let maps: Vec<_> = contents
        .lines()
        .filter(|line| line.contains("\"cmd\":\"map\""))
        .collect();
    assert_eq!(maps.len(), 3);
    assert!(
        maps.iter()
            .all(|event| event.contains("\"raw_tokens\":0") && event.contains("\"out_tokens\":0"))
    );

    // Move the early maps outside the window while keeping discovery inside it.
    let windowed_log: String = contents
        .lines()
        .map(|line| {
            let (stamp, fields) = line.split_once(',').unwrap();
            assert!(stamp.starts_with("{\"ts\":"));
            let earlier_map =
                line.contains("\"cmd\":\"map\"") && !line.contains("\"session\":\"after\"");
            let ts = if earlier_map { 100 } else { 101 };
            format!("{{\"ts\":{ts},{fields}\n")
        })
        .collect();
    fs::write(&log, windowed_log).unwrap();
    let cutoff = "1970-01-01T00:01:41Z";
    let report = run("report", &["stats", "--since", cutoff, "--recommend"]);
    assert!(report.contains("4 sessions in "), "{report}");
    assert!(report.contains("5 qualifying sessions overall"), "{report}");
    assert!(report.contains("Run: trm map on "), "{report}");
    assert!(run("report", &["map", "on"]).contains("Map: on"));
    let trial = run("report", &["stats", "--since", cutoff, "--recommend"]);
    assert!(!trial.contains("Run: trm map on "), "{trial}");
    assert!(trial.contains("waiting for first use"), "{trial}");
    assert!(run("report", &["map", "status"]).contains("Map: on"));
    assert!(run("report", &["map", "off"]).contains("Map: off"));
    let off = run("report", &["stats", "--since", cutoff, "--recommend"]);
    assert!(!off.contains("Run: trm map on "), "{off}");

    let stats = run(
        "report",
        &["stats", "--since", cutoff, "--recommend", "--json"],
    );
    assert!(stats.starts_with("{\"events\":21,"), "{stats}");

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn language_trial_applies_to_one_checkout_and_keeps_old_reads_out() {
    let dir = temp_dir("recommend_language_trial");
    fs::create_dir(dir.join(".git")).unwrap();
    fs::create_dir(dir.join("src")).unwrap();
    let log = dir.join("events.jsonl");
    let file = dir.join("src/example.py");
    // A minimal read must leave something out to be one
    let text = (0..35)
        .map(|i| format!("def example_{i}():\n    return {i}\n\n"))
        .collect::<String>()
        + &"# about the examples\n".repeat(4);
    fs::write(&file, &text).unwrap();
    let run = |args: &[&str]| {
        let result = telemetry_command(&log)
            .env("TRM_HOME", &dir)
            .current_dir(dir.join("src"))
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    for _ in 0..5 {
        run(&["read", "example.py"]);
    }
    let report = || run(&["stats", "--since", "all", "--recommend"]);
    assert!(report().contains("Try outline or raw for python"));
    run(&["read-mode", "outline", "python"]);
    let pending = report();
    assert!(
        !pending.contains("Try outline or raw for python"),
        "{pending}"
    );
    assert!(
        pending.contains("python outline · 0 fresh reads"),
        "{pending}"
    );
    fs::write(dir.join("src/tiny.py"), "def tiny():\n    return 17\n").unwrap();
    assert_eq!(run(&["read", "tiny.py"]), "def tiny():\n    return 17\n");
    let outline = run(&["read", "example.py"]);
    assert!(!outline.contains("    return 17"), "{outline}");
    assert!(run(&["read", "--mode", "minimal", "example.py"]).contains("    return 17"));
    assert_eq!(run(&["read", "example.py", "-r", "2-2"]), "    return 0\n");
    fs::write(
        dir.join("src/one_symbol.py"),
        format!("def only():\n{}", "    x = 1\n".repeat(100)),
    )
    .unwrap();
    let setting = dir.join(".git/trm-read-python");
    fs::write(&setting, "outline 1\n").unwrap();
    for _ in 0..8 {
        assert!(run(&["read", "one_symbol.py"]).contains("    x = 1"));
    }
    let collecting = report();
    assert!(
        collecting.contains("9 attempts · 1 outlined · 8 fell back to Minimal"),
        "{collecting}"
    );
    assert!(!collecting.contains("Try raw for python"), "{collecting}");
    run(&["read", "one_symbol.py"]);
    let fallback = report();
    assert!(fallback.contains("9 of 10 Outline attempts"), "{fallback}");
    assert!(
        fallback.contains("Run: trm read-mode raw python"),
        "{fallback}"
    );
    run(&["read-mode", "raw", "python"]);
    fs::write(dir.join(".git/trm-read-python"), "raw 1\n").unwrap();
    for _ in 0..10 {
        assert_eq!(run(&["read", "example.py"]), text);
    }
    let complete = report();
    assert!(complete.contains("Trial results:"), "{complete}");
    assert!(
        complete.contains("10 reads used the raw preference"),
        "{complete}"
    );
    assert!(
        !complete.contains("python raw · 10 fresh reads"),
        "{complete}"
    );
    run(&["read-mode", "auto", "python"]);
    assert!(report().contains("Try outline or raw for python"));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn map_trial_excludes_sessions_already_in_progress_at_the_report_cutoff() {
    let dir = temp_dir("map_trial_cutoff");
    fs::create_dir(dir.join(".git")).unwrap();
    let setting = dir.join(".git/trm-map");
    fs::write(&setting, "on 10\n").unwrap();
    let log = dir.join("events.jsonl");
    let run = |args: &[&str]| {
        let output = telemetry_command(&log)
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    run(&["map", "on"]);
    assert_eq!(fs::read_to_string(setting).unwrap(), "on 10\n");
    let root = dir.canonicalize().unwrap();
    let path = root.join("file.rs");
    let mut records = String::new();
    for i in 0..5 {
        for (ts, session, cmd, path, cost) in [
            (11, format!("resumed-{i}"), "read", &path, 0),
            (21, format!("resumed-{i}"), "map", &root, 600),
            (22, format!("resumed-{i}"), "read", &path, 0),
            (22, format!("fresh-{i}"), "read", &path, 0),
        ] {
            records.push_str(&format!(
                "{{\"ts\":{ts},\"session\":{session:?},\"cmd\":{cmd:?},\"path\":{:?},\"lang\":\"rust\",\"req_mode\":\"auto\",\"eff_mode\":{cmd:?},\"raw_bytes\":100,\"out_bytes\":100,\"raw_tokens\":20,\"out_tokens\":20,\"map_output_tokens\":{cost}}}\n",
                path.to_str().unwrap()
            ));
        }
    }
    fs::write(&log, &records).unwrap();
    let report = run(&["stats", "--recommend", "--since", "1970-01-01T00:00:20Z"]);
    assert!(!report.contains("Turn map off"), "{report}");
    assert!(report.contains("waiting for first use"), "{report}");
    let fresh_log = records
        .lines()
        .filter(|line| !line.starts_with("{\"ts\":11,"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&log, &fresh_log).unwrap();
    let fresh = run(&["stats", "--recommend", "--since", "1970-01-01T00:00:20Z"]);
    assert!(fresh.contains("Turn map off"), "{fresh}");
    let other = temp_dir("map_trial_other_checkout");
    fs::create_dir(other.join(".git")).unwrap();
    let outside = other.join("outside.txt");
    fs::write(&outside, "needle\n".repeat(800)).unwrap();
    fs::write(dir.join("inside.txt"), "needle\n".repeat(800)).unwrap();
    let search_log = dir.join("search-events.jsonl");
    let compare = |args: &[&str]| {
        fs::write(&search_log, "").unwrap();
        for i in 0..5 {
            let output = telemetry_command(&search_log)
                .current_dir(&dir)
                .env("TRM_AGENT", "unknown")
                .env("TRM_SESSION", format!("fresh-{i}"))
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let searches = fs::read_to_string(&search_log)
            .unwrap()
            .lines()
            .map(|line| {
                let (_, fields) = line.split_once(',').unwrap();
                format!("\n{{\"ts\":23,{fields}")
            })
            .collect::<String>();
        assert_eq!(searches.lines().filter(|line| !line.is_empty()).count(), 5);
        fs::write(&log, format!("{fresh_log}{searches}")).unwrap();
        run(&["stats", "--recommend", "--since", "1970-01-01T00:00:20Z"])
    };

    let measured = compare(&["grep", "--max", "600", "needle", "inside.txt"]);
    assert!(!measured.contains("Turn map off"), "{measured}");
    assert!(measured.contains("Map in "), "{measured}");

    let unknown = compare(&["grep", "needle", "inside.txt"]);
    assert!(!unknown.contains("Turn map off"), "{unknown}");
    assert!(
        unknown.contains("5 comparable sessions with an early map, 0 without"),
        "{unknown}"
    );

    let spanning = compare(&[
        "grep",
        "--max",
        "50",
        "needle",
        "inside.txt",
        outside.to_str().unwrap(),
    ]);
    assert!(!spanning.contains("Turn map off"), "{spanning}");
    assert!(
        spanning.contains("5 comparable sessions with an early map, 0 without"),
        "{spanning}"
    );
    let _ = fs::remove_dir_all(other);
    let _ = fs::remove_dir_all(dir);
}

fn last_config_profiles(log: &std::path::Path) -> (String, String) {
    let events = fs::read_to_string(log).unwrap();
    let line = events.lines().last().unwrap();
    let (_, values) = line.split_once("\"config_profiles\":[\"").unwrap();
    let (first, rest) = values.split_once("\",\"").unwrap();
    let (second, _) = rest.split_once("\"]").unwrap();
    (first.into(), second.into())
}

#[test]
fn ripgrep_tuning_uses_only_searches_affected_by_its_settings() {
    let dir = temp_dir("recommend_ripgrep_limits");
    let log = dir.join("events.jsonl");
    fs::write(dir.join("a.txt"), "needle\n".repeat(30)).unwrap();
    let run = |session: &str, args: &[&str]| {
        let output = telemetry_command(&log)
            .env("TRM_HOME", &dir)
            .env_remove("TRM_CONFIG")
            .env("TRM_SESSION", session)
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    for i in 0..5 {
        let session = format!("grep-{i}");
        run(&session, &["grep", "--max", "2", "needle", "a.txt"]);
        run(&session, &["grep", "--raw", "needle", "a.txt"]);
    }
    let report = || run("report", &["stats", "--recommend", "--since", "all"]);
    let grep_only = report();
    assert!(
        !grep_only.contains("Review rg search limits"),
        "{grep_only}"
    );

    if Command::new("rg")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        let nested = dir.join("long_repeated_directory_name_for_test_file_list");
        fs::create_dir(&nested).unwrap();
        for i in 0..80 {
            fs::write(nested.join(format!("file_{i}.txt")), "other\n").unwrap();
        }
        for i in 0..5 {
            let session = format!("explicit-{i}");
            run(&session, &["rg", "--max", "2", "needle", "a.txt"]);
            run(&session, &["rg", "--raw", "needle", "a.txt"]);
            let session = format!("files-{i}");
            run(&session, &["rg", "--files"]);
            run(&session, &["rg", "--raw", "--files"]);
        }
        fs::write(dir.join("uncapped.txt"), "needle\n".repeat(4)).unwrap();
        for i in 0..5 {
            let session = format!("uncapped-{i}");
            run(&session, &["rg", "needle", "uncapped.txt"]);
            run(&session, &["rg", "--raw", "needle", "uncapped.txt"]);
        }
        let unaffected = report();
        assert!(
            !unaffected.contains("Review rg search limits"),
            "{unaffected}"
        );
        for i in 0..5 {
            let session = format!("ripgrep-{i}");
            run(&session, &["rg", "needle", "a.txt", "uncapped.txt"]);
            run(
                &session,
                &["rg", "--raw", "needle", "a.txt", "uncapped.txt"],
            );
        }
        let mixed = report();
        assert!(
            mixed.contains("5 of 10 searches that used default match limits hit a cap"),
            "{mixed}"
        );

        assert!(
            mixed.contains("Raise the default match limit to 12 per file."),
            "{mixed}"
        );

        let other = dir.join("other.toml");
        fs::write(&other, "").unwrap();
        let unrelated = recommendations_with_config(&log, &other);
        assert!(
            !unrelated.contains("Review rg search limits"),
            "{unrelated}"
        );

        fs::remove_file(&log).unwrap();
        let config = dir.join(".config/trm/config.toml");
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        for i in 0..125 {
            fs::write(nested.join(format!("total_{i:03}.txt")), "needle\n").unwrap();
        }
        let target = nested.file_name().unwrap().to_str().unwrap();
        for total in [100, 50] {
            fs::write(
                &config,
                format!("[rg]\nmax_total = {total}\nper_file = 6\n"),
            )
            .unwrap();
            for i in 0..5 {
                let session = format!("total-{total}-{i}");
                let capped = run(&session, &["rg", "needle", target]);
                assert!(capped.contains("over the total limit"), "{capped}");
                run(&session, &["rg", "--raw", "needle", target]);
            }
            let totals = report();
            if total == 100 {
                assert!(!totals.contains("Review rg search limits"), "{totals}");
            } else {
                assert!(
                    totals.contains("Raise the default match limit to 100 total."),
                    "{totals}"
                );
            }
            fs::remove_file(&log).unwrap();
        }

        fs::write(dir.join("one.rs"), "fn demo() {\n    let needle = 1;\n}\n").unwrap();
        fs::write(&config, "[rg]\nauto_block = true\n").unwrap();
        run("before-profile", &["rg", "needle", "one.rs"]);
        let (search_before, block_before) = last_config_profiles(&log);
        fs::write(&config, "[rg]\nauto_block = false\nmax_total = 100\n").unwrap();
        run("after-profile", &["rg", "needle", "one.rs"]);
        let (search_after, block_after) = last_config_profiles(&log);
        fs::remove_file(&log).unwrap();
        let marker = format!(
            "[rg]\nauto_block = false\nmax_total = 100\n# trm-trial search-limits 1 {search_before} {search_after}\n# trm-trial auto-block 1 {block_before} {block_after}\n"
        );
        fs::write(&config, &marker).unwrap();
        run("grep", &["grep", "needle", "a.txt"]);
        run("files", &["rg", "--files"]);
        run("explicit-cap", &["rg", "--max", "2", "needle", "a.txt"]);
        run("forced-block", &["rg", "--block", "needle", "one.rs"]);
        run("no-block", &["rg", "--no-block", "needle", "one.rs"]);
        run("wide", &["rg", "needle", "a.txt"]);
        run("narrow", &["rg", "needle", "one.rs"]);
        let trials = report();
        assert!(
            trials.contains("Search limits · 3 fresh eligible calls"),
            "{trials}"
        );
        assert!(
            trials.contains("Automatic block expansion · 1 fresh eligible calls"),
            "{trials}"
        );

        for i in 0..9 {
            run(&format!("after-{i}"), &["rg", "needle", "one.rs"]);
        }
        let results = report();
        assert!(results.contains("Trial results:"), "{results}");
        assert!(
            results.contains("Automatic block expansion · after: 10 calls"),
            "{results}"
        );
        assert!(
            results.contains("Search limits · after: 12 calls"),
            "{results}"
        );
        assert!(
            results.contains("Earlier sample too small for comparison"),
            "{results}"
        );
        let after = fs::read_to_string(&log).unwrap();
        let mut baseline = String::new();
        for line in after.lines().rev().take(10) {
            let (_, rest) = line.split_once(',').unwrap();
            let rest = rest
                .replace(&search_after, &search_before)
                .replace(&block_after, &block_before);
            baseline.push_str(&format!("{{\"ts\":0,{rest}\n"));
        }
        fs::write(&log, format!("{baseline}{after}")).unwrap();
        let comparison = report();
        assert!(
            comparison.contains("Automatic block expansion · before: 10 calls"),
            "{comparison}"
        );
        assert!(
            comparison.contains("Search limits · before: 10 calls"),
            "{comparison}"
        );

        let changed = fs::read_to_string(&config)
            .unwrap()
            .replace("auto_block = false", "auto_block = true");
        fs::write(&config, changed).unwrap();
        let reverted = report();
        assert!(
            !reverted.contains("Automatic block expansion ·"),
            "{reverted}"
        );
        assert!(
            reverted.contains("Search limits · before: 10 calls"),
            "{reverted}"
        );

        let changed = fs::read_to_string(&config)
            .unwrap()
            .replace("max_total = 100", "max_total = 75");
        fs::write(&config, changed).unwrap();
        let reverted_limits = report();
        assert!(
            !reverted_limits.contains("Search limits ·"),
            "{reverted_limits}"
        );
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn delta_setting_recommendation_uses_only_automatic_reads_in_the_active_config() {
    let dir = temp_dir("recommend_delta_config_scope");
    let log = dir.join("events.jsonl");
    let active = dir.join("active.toml");
    let other = dir.join("other.toml");
    for config in [&active, &other] {
        fs::write(config, "[read]\ndelta = true\n").unwrap();
    }
    fs::write(
        dir.join("a.txt"),
        "ordinary text with enough content for a Delta stub\n".repeat(30),
    )
    .unwrap();
    let run = |config: &std::path::Path, session: &str, args: &[&str]| {
        let output = telemetry_command(&log)
            .current_dir(&dir)
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", config)
            .env("TRM_SESSION", session)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    for (config, prefix, args) in [
        (&active, "explicit", &["read", "--delta", "a.txt"][..]),
        (&other, "other-config", &["read", "a.txt"][..]),
    ] {
        for i in 0..5 {
            let session = format!("{prefix}-{i}");
            run(config, &session, args);
            assert!(run(config, &session, args).contains("unchanged since full read"));
            run(config, &session, &["read", "--raw", "a.txt"]);
        }
    }
    let report = || {
        run(
            &active,
            "report",
            &["stats", "--recommend", "--since", "all"],
        )
    };
    let unrelated = report();
    assert!(!unrelated.contains("Run: trm delta off"), "{unrelated}");
    for i in 0..5 {
        let session = format!("active-{i}");
        run(&active, &session, &["read", "a.txt"]);
        assert!(run(&active, &session, &["read", "a.txt"]).contains("unchanged since full read"));
        run(&active, &session, &["read", "--raw", "a.txt"]);
    }
    let related = report();
    assert!(related.contains("Run: trm delta off"), "{related}");
    assert!(related.contains("5 of 5 delta stubs"), "{related}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn config_trials_ignore_searches_using_a_different_config() {
    if !Command::new("rg")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        return;
    }
    let dir = temp_dir("recommend_shared_log_configs");
    let log = dir.join("events.jsonl");
    let trial = dir.join("trial.toml");
    let other = dir.join("other.toml");
    fs::write(&other, "[rg]\nauto_block = true\n").unwrap();
    fs::write(dir.join("a.rs"), "fn demo() {\n    let needle = 1;\n}\n").unwrap();
    let run = |config: &std::path::Path, args: &[&str]| {
        let output = telemetry_command(&log)
            .current_dir(&dir)
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", config)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    fs::write(&trial, "[rg]\nauto_block = true\n").unwrap();
    run(&trial, &["rg", "needle", "a.rs"]);
    let (_, before) = last_config_profiles(&log);
    fs::write(&trial, "[rg]\nauto_block = false\n").unwrap();
    run(&trial, &["rg", "needle", "a.rs"]);
    let (_, after) = last_config_profiles(&log);
    fs::remove_file(&log).unwrap();
    let active = format!("[rg]\nauto_block = false\n# trm-trial auto-block 1 {before} {after}\n");
    fs::write(&trial, &active).unwrap();

    for _ in 0..10 {
        assert!(run(&other, &["rg", "needle", "a.rs"]).contains("(match L"));
    }
    let other_baseline = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| {
            let (_, fields) = line.split_once(',').unwrap();
            format!("{{\"ts\":0,{fields}\n")
        })
        .collect::<String>();
    fs::write(&log, other_baseline).unwrap();
    fs::write(&other, "[rg]\nauto_block = false\n").unwrap();
    for _ in 0..10 {
        run(&other, &["rg", "needle", "a.rs"]);
    }
    fs::write(
        &trial,
        active.replace("auto_block = false", "auto_block = true"),
    )
    .unwrap();
    for _ in 0..10 {
        run(&trial, &["rg", "needle", "a.rs"]);
    }
    fs::write(&trial, &active).unwrap();
    let report = || run(&trial, &["stats", "--recommend", "--since", "all"]);
    let unscoped = report();
    assert!(
        unscoped.contains("Automatic block expansion · 0 fresh eligible calls"),
        "{unscoped}"
    );
    for _ in 0..10 {
        run(&trial, &["rg", "needle", "a.rs"]);
    }
    let scoped = report();
    assert!(
        scoped.contains("Automatic block expansion · after: 10 calls"),
        "{scoped}"
    );
    assert!(
        scoped.contains("Earlier sample too small for comparison (0 of 10 calls"),
        "{scoped}"
    );
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn outline_trial_counts_only_reads_using_the_applied_config() {
    let dir = temp_dir("recommend_shared_log_read_configs");
    let log = dir.join("events.jsonl");
    let trial = dir.join("trial.toml");
    let other = dir.join("other.toml");
    let source = (0..70)
        .map(|i| format!("def example_{i}():\n    return {i}\n\n"))
        .collect::<String>();
    fs::write(dir.join("a.py"), source).unwrap();
    let run = |config: &std::path::Path, args: &[&str]| {
        let output = telemetry_command(&log)
            .current_dir(&dir)
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", config)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    fs::write(&trial, "[read]\noutline_lines = 200\n").unwrap();
    run(&trial, &["read", "a.py"]);
    let (before, _) = last_config_profiles(&log);
    fs::write(&trial, "[read]\noutline_lines = 260\n").unwrap();
    run(&trial, &["read", "a.py"]);
    let (after, _) = last_config_profiles(&log);
    fs::remove_file(&log).unwrap();
    fs::write(
        &trial,
        format!("[read]\noutline_lines = 260\n# trm-trial outline 1 {before} {after}\n"),
    )
    .unwrap();
    fs::write(&other, "[read]\noutline_lines = 260\n").unwrap();
    for _ in 0..10 {
        run(&other, &["read", "a.py"]);
    }
    let report = || run(&trial, &["stats", "--recommend", "--since", "all"]);
    let unscoped = report();
    assert!(
        unscoped.contains("Outline threshold · 0 fresh eligible calls"),
        "{unscoped}"
    );
    for _ in 0..10 {
        run(&trial, &["read", "a.py"]);
    }
    let scoped = report();
    assert!(
        scoped.contains("Outline threshold · after: 10 calls"),
        "{scoped}"
    );
    let _ = fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn read_keeps_its_config_snapshot_when_a_symlink_is_retargeted() {
    use std::io::Read;
    use std::os::unix::fs::symlink;
    use std::process::Stdio;

    let dir = temp_dir("read_config_snapshot");
    let log = dir.join("events.jsonl");
    let first = dir.join("first.toml");
    let second = dir.join("second.toml");
    let active = dir.join("active.toml");
    for config in [&first, &second] {
        fs::write(
            config,
            "[read]\nsmall_lines = 200\nminified_bytes = 9999999\n",
        )
        .unwrap();
    }
    let source = format!("x = \"{}\"\n", "x".repeat(13_000)).repeat(101);
    fs::write(dir.join("big.py"), &source).unwrap();
    let command = |config: &std::path::Path| {
        let mut command = telemetry_command(&log);
        command
            .current_dir(&dir)
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", config);
        command
    };
    assert!(
        command(&first)
            .args(["read", "big.py"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let first_profiles = last_config_profiles(&log);
    assert!(
        command(&second)
            .args(["read", "big.py"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_ne!(first_profiles, last_config_profiles(&log));
    fs::remove_file(&log).unwrap();

    symlink(&first, &active).unwrap();
    let mut child = command(&active)
        .args(["read", "big.py", "big.py"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut prefix = [0; 128];
    // Read beyond the file header. The remaining output fills the pipe and prevents
    // this command from finishing before the test switches the config symlink.
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut prefix)
        .unwrap();
    let replacement = dir.join("replacement.toml");
    symlink(&second, &replacement).unwrap();
    fs::rename(replacement, &active).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.len() > source.len() * 2 - prefix.len());

    let events = fs::read_to_string(&log).unwrap();
    assert_eq!(events.lines().count(), 2);
    for line in events.lines() {
        let (first, second) = &first_profiles;
        assert!(
            line.contains(&format!("\"config_profiles\":[\"{first}\",\"{second}\"]")),
            "{line}"
        );
    }
    let _ = fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn read_preferences_in_linked_worktrees_do_not_launch_git() {
    let dir = temp_dir("recommend_worktree_read");
    let repo = dir.join("repo");
    fs::create_dir(&repo).unwrap();
    native(&repo, "git", &["init", "-q"]);
    let text = (0..35)
        .map(|i| format!("def example_{i}():\n    return {i}\n\n"))
        .collect::<String>();
    fs::write(repo.join("a.py"), text).unwrap();
    native(&repo, "git", &["add", "a.py"]);
    native(
        &repo,
        "git",
        &[
            "-c",
            "user.name=TRM Tests",
            "-c",
            "user.email=trm@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    );
    native(
        &repo,
        "git",
        &["worktree", "add", "--detach", "../checkout"],
    );
    let checkout = dir.join("checkout");
    let trace = dir.join("git-trace");
    let run = |cwd: &std::path::Path, args: &[&str]| {
        let output = trm_command()
            .current_dir(cwd)
            .env("GIT_TRACE", &trace)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(run(&checkout, &["read", "a.py"]).contains("    return 17"));
    assert!(
        run(&checkout, &["read-mode", "outline", "python"]).contains("python read mode: outline")
    );
    assert!(!run(&checkout, &["read", "a.py"]).contains("    return 17"));
    assert!(run(&repo, &["read-mode", "status", "python"]).contains("python read mode: auto"));
    fs::write(
        checkout.join(".git"),
        "gitdir: ../repo/.git/worktrees/checkout\r\n",
    )
    .unwrap();
    assert!(
        run(&checkout, &["read-mode", "status", "python"]).contains("python read mode: outline")
    );
    assert!(!trace.exists(), "TRM launched Git during preference lookup");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn only_automatic_rg_block_retries_can_recommend_disabling_auto_block() {
    if !Command::new("rg")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        return;
    }
    let dir = temp_dir("recommend_auto_block");
    let log = dir.join("events.jsonl");
    fs::write(
        dir.join("a.rs"),
        "fn demo() {\n    let audit_needle = 1;\n    println!(\"{}\", audit_needle);\n}\n",
    )
    .unwrap();
    let config = dir.join(".config/trm/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[rg]\nauto_block = true\n").unwrap();
    let run = |session: &str, args: &[&str]| {
        let output = telemetry_command(&log)
            .env("TRM_HOME", &dir)
            .env_remove("TRM_CONFIG")
            .env("TRM_SESSION", session)
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    for i in 0..5 {
        let session = format!("explicit-{i}");
        run(&session, &["rg", "--block", "let audit_needle", "a.rs"]);
        run(&session, &["rg", "--raw", "let audit_needle", "a.rs"]);
    }
    let report = || run("report", &["stats", "--recommend", "--since", "all"]);
    let explicit = report();
    assert!(
        !explicit.contains("Disable automatic block expansion"),
        "{explicit}"
    );
    for i in 0..5 {
        let session = format!("automatic-{i}");
        run(&session, &["rg", "let audit_needle", "a.rs"]);
        run(&session, &["rg", "--raw", "let audit_needle", "a.rs"]);
    }
    let automatic = report();
    assert!(
        automatic.contains("5 of 5 automatic block expansions"),
        "{automatic}"
    );
    let other = dir.join("other.toml");
    fs::write(&other, "").unwrap();
    let unrelated = recommendations_with_config(&log, &other);
    assert!(
        !unrelated.contains("Disable automatic block expansion"),
        "{unrelated}"
    );
    // The default already leaves automatic expansion off
    fs::remove_file(&config).unwrap();
    let default = report();
    assert!(
        !default.contains("Disable automatic block expansion"),
        "{default}"
    );
    let _ = fs::remove_dir_all(dir);
}

#[cfg(unix)]
struct Store {
    home: PathBuf,
    logs: PathBuf,
}

/// The default log layout, main and fallback, inside a folder of its own.
#[cfg(unix)]
impl Store {
    fn new(name: &str) -> Self {
        let home = temp_dir(name);
        let logs = home.join("telemetry/primary");
        fs::create_dir_all(&logs).unwrap();
        Self { home, logs }
    }

    fn run(&self, args: &[&str]) -> String {
        let output = trm_command()
            .env("TRM_HOME", &self.home)
            .env("TRM_TELEMETRY_DIR", self.home.join("telemetry"))
            .env_remove("TRM_NO_TELEMETRY")
            .current_dir(&self.home)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    /// The files under `history/`, by date alone for records and `date.totals` for totals.
    fn days(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.logs.join("history"))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .map(|name| name.trim_end_matches(".jsonl").to_string())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn config(&self, text: &str) -> PathBuf {
        let path = self.home.join(".config/trm/config.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }
}

#[cfg(unix)]
fn days_ago(days: u64) -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    (now / 86_400 - days) * 86_400
}

/// A busy day: an outline read again in full, a targeted read, `rg` retried with
/// `--all`, a delta and a block, by two agents, and a retry that crosses midnight.
#[cfg(unix)]
fn busy_day(days: u64) -> String {
    let start = days_ago(days);
    let mut out = String::new();
    let mut add = |ts: u64, agent: &str, cmd: &str, path: &str, modes: [&str; 2], extra: &str| {
        out.push_str(&format!(
            "{{\"ts\":{},\"cmd\":\"{cmd}\",\"agent\":\"{agent}\",\"session\":\"{agent}-{days}\",\"provider\":\"p\",\"model\":\"m\",\"path\":\"{path}\",\"lang\":\"rust\",\"req_mode\":\"{}\",\"eff_mode\":\"{}\",\"raw_bytes\":4000,\"out_bytes\":900,\"raw_tokens\":1053,\"out_tokens\":237,\"total_lines\":300{extra}}}\n",
            start + ts, modes[0], modes[1]
        ));
    };
    for agent in ["codex", "claude"] {
        add(100, agent, "read", "/a.rs", ["auto", "outline"], "");
        add(110, agent, "read", "/a.rs", ["raw", "raw"], "");
        add(400, agent, "read", "/b.rs", ["auto", "outline"], "");
        add(
            410,
            agent,
            "read",
            "/b.rs",
            ["auto", "raw"],
            ",\"range\":\"1-20\",\"overlap_bytes\":380",
        );
        add(
            900,
            agent,
            "rg",
            "rg",
            ["auto", "grouped"],
            ",\"fp\":\"f1\"",
        );
        add(905, agent, "rg", "rg", ["all", "all"], ",\"fp\":\"f1\"");
        add(1500, agent, "read", "/c.rs", ["auto", "delta"], "");
        add(1505, agent, "read", "/c.rs", ["raw", "raw"], "");
        add(2500, agent, "rg", "rg", ["auto", "block"], ",\"fp\":\"f2\"");
        add(86_390, agent, "read", "/night.rs", ["auto", "outline"], "");
        // The next day
        add(86_405, agent, "read", "/night.rs", ["raw", "raw"], "");
    }
    out
}

#[cfg(unix)]
#[test]
fn old_logs_of_every_kind_are_filed_by_day() {
    use std::os::unix::fs::symlink;

    let store = Store::new("telemetry_filing_cli");
    let logs = &store.logs;
    let record = |ts: u64| {
        format!(
            "{{\"ts\":{ts},\"cmd\":\"read\",\"path\":\"sample\",\"lang\":\"text\",\"req_mode\":\"raw\",\"eff_mode\":\"raw\",\"raw_bytes\":1,\"out_bytes\":1,\"raw_tokens\":1,\"out_tokens\":1}}\n"
        )
    };
    let today = days_ago(0);
    fs::write(
        logs.join("events.jsonl"),
        record(today) + &record(today - 5),
    )
    .unwrap();
    fs::write(logs.join("events.migrated-1.jsonl"), record(today - 86_401)).unwrap();
    // 0.3.35 was stopped while merging: the result counts, what it was made from does not
    fs::write(logs.join("events.migrated-2.jsonl"), record(today + 1)).unwrap();
    fs::write(
        logs.join(".events-compaction.pending"),
        format!(
            "# trm compacted sources:events.migrated-2.jsonl events.migrated-3.jsonl\n{}{}",
            record(today + 1),
            record(today + 2)
        ),
    )
    .unwrap();
    let sentinel = store.home.join("unrelated");
    fs::write(&sentinel, "keep me").unwrap();
    let skipped = logs.join("events.migrated-compact.jsonl");
    symlink(&sentinel, &skipped).unwrap();

    fs::write(store.home.join("sample"), "needle\n").unwrap();
    store.run(&["grep", "needle", "sample"]);
    assert!(logs.join("events.jsonl.search-text-removed").is_file());
    assert!(logs.join(".events.lock").is_file());
    assert!(
        store
            .home
            .join("telemetry/fallback/.telemetry.lock")
            .is_file()
    );
    assert!(!store.home.join(".local/share/trm").exists());

    for _ in 0..2 {
        let stats = store.run(&["stats", "--json"]);
        assert!(stats.starts_with("{\"events\":6,"), "{stats}");
    }
    assert_eq!(store.days().len(), 3, "{:?}", store.days());
    assert!(!logs.join(".events-compaction.pending").exists());
    assert!(!logs.join("events.migrated-1.jsonl").exists());
    assert_eq!(fs::read_link(&skipped).unwrap(), sentinel);
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "keep me");

    store.run(&["stats", "--reset"]);
    assert!(!logs.join("history").exists());
    let stats = store.run(&["stats", "--json"]);
    assert!(stats.starts_with("{\"events\":0,"), "{stats}");
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "keep me");
    fs::remove_dir_all(&store.home).unwrap();
}

#[cfg(unix)]
#[test]
fn size_no_longer_deletes_history() {
    let store = Store::new("telemetry_large_history");
    let padding = "x".repeat(20_000);
    let records: String = (0..600)
        .map(|n| {
            format!(
                "{{\"ts\":{},\"cmd\":\"read\",\"path\":\"/{padding}\",\"lang\":\"text\",\"req_mode\":\"auto\",\"eff_mode\":\"raw\",\"raw_bytes\":1,\"out_bytes\":1,\"raw_tokens\":1,\"out_tokens\":1}}\n",
                days_ago(n % 20)
            )
        })
        .collect();
    assert!(records.len() > 11 * 1024 * 1024);
    fs::write(store.logs.join("events.jsonl"), &records).unwrap();
    for _ in 0..2 {
        let stats = store.run(&["stats", "--json"]);
        assert!(stats.starts_with("{\"events\":600,"), "{stats}");
    }
    let week = store.run(&["stats", "--since", "7d", "--json"]);
    assert!(!week.starts_with("{\"events\":600,"), "{week}");
    fs::remove_dir_all(&store.home).unwrap();
}

#[cfg(unix)]
#[test]
fn totals_give_the_same_figures_as_the_records_they_replace() {
    let store = Store::new("telemetry_totals");
    let records = [100, 99, 45, 44, 20, 2, 1].map(busy_day).concat();
    fs::write(store.logs.join("events.jsonl"), &records).unwrap();
    // The same records in one named log are always read in full
    let named = store.home.join("named.jsonl");
    fs::write(&named, &records).unwrap();
    let in_full = |args: &[&str]| {
        let out = telemetry_command(&named)
            .env("TRM_HOME", &store.home)
            .args(args)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    // Medians need single calls, so they cover the recent ones only
    let sums = |report: String| {
        report
            .lines()
            .filter(|line| !line.contains("Median"))
            .map(|line| {
                let (head, tail) = line
                    .split_once("\"sized_calls\":")
                    .unwrap_or((line, "\"rg_all_calls\""));
                format!(
                    "{head}{}\n",
                    &tail[tail.find("\"rg_all_calls\"").unwrap()..]
                )
            })
            .collect::<String>()
    };
    let reports: &[&[&str]] = &[
        &["stats", "--json"],
        &["stats", "--by-agent", "--by-model", "--by-lang"],
        &["stats", "--agent", "codex", "--json"],
        &["stats", "--since", "120d", "--json"],
        &["stats", "--since", "30d", "--json"],
        &["stats", "--since", "7d", "--json"],
    ];
    for round in 0..2 {
        for args in reports {
            let expected = sums(in_full(args));
            assert_eq!(sums(store.run(args)), expected, "round {round}: {args:?}");
        }
    }
    let json = in_full(&["stats", "--json"]);
    for part in [
        "\"events\":154,",
        "\"trim_misses\":42,",
        "\"outline_drilldowns\":14,",
        "\"delta_raw_followups\":14,",
        "\"repeated_line_reads\":14,",
    ] {
        assert!(json.contains(part), "{part} {json}");
    }

    // Past 90 days only the totals are left; younger days keep their records
    let day = |days| {
        let secs = days_ago(days);
        let out = Command::new("date")
            .args(["-u", "-r", &secs.to_string(), "+%F"])
            .output();
        let out = out.unwrap();
        if out.status.success() {
            return String::from_utf8(out.stdout).unwrap().trim().to_string();
        }
        let at = format!("@{secs}");
        let out = Command::new("date")
            .args(["-u", "-d", &at, "+%F"])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let stored = store.days();
    for days in [100, 99, 98] {
        assert!(!stored.contains(&day(days)), "{stored:?}");
        assert!(
            stored.contains(&format!("{}.totals", day(days))),
            "{stored:?}"
        );
    }
    for days in [45, 44, 43] {
        assert!(stored.contains(&day(days)), "{stored:?}");
        assert!(
            stored.contains(&format!("{}.totals", day(days))),
            "{stored:?}"
        );
    }
    assert!(
        !stored.contains(&format!("{}.totals", day(2))),
        "{stored:?}"
    );

    // Reports about single calls use every record that is left
    let misses = store.run(&["stats", "--misses", "--since", "60d"]);
    assert!(misses.contains("/night.rs"), "{misses}");

    // Late records: a day with its records takes them, a closed day does not count twice
    let events = |json: &str| -> usize {
        let from = &json["{\"events\":".len()..];
        from[..from.find(',').unwrap()].parse().unwrap()
    };
    fs::write(store.logs.join("events.migrated-late.jsonl"), busy_day(45)).unwrap();
    let before = events(&store.run(&["stats", "--json"]));
    assert_eq!(before, 154 + 22);
    fs::write(store.logs.join("events.migrated-gone.jsonl"), busy_day(100)).unwrap();
    for n in 0..32 {
        fs::write(store.logs.join(format!("events.migrated-n{n}.jsonl")), "").unwrap();
    }
    assert_eq!(events(&store.run(&["stats", "--json"])), before);
    assert!(!store.days().contains(&day(100)));
    fs::remove_dir_all(&store.home).unwrap();
}

#[cfg(unix)]
#[test]
fn commands_recorded_while_logs_are_filed_all_count() {
    let store = Store::new("telemetry_filing_race");
    fs::write(store.home.join("sample"), "text\n").unwrap();
    let writing = std::sync::atomic::AtomicBool::new(true);
    let events = |json: String| -> usize {
        let from = &json["{\"events\":".len()..];
        from[..from.find(',').unwrap()].parse().unwrap()
    };
    thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let (mut round, mut seen) = (0, 0);
            while writing.load(std::sync::atomic::Ordering::Relaxed) {
                round += 1;
                // Enough old logs to make each report file everything
                for n in 0..32 {
                    let name = format!("events.migrated-{round}-{n}.jsonl");
                    fs::write(store.logs.join(name), "").unwrap();
                }
                let now = events(store.run(&["stats", "--json"]));
                assert!(now >= seen, "{now} after {seen}");
                seen = now;
            }
        });
        let writers: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    for _ in 0..25 {
                        store.run(&["read", "sample"]);
                    }
                })
            })
            .collect();
        let written: Vec<_> = writers.into_iter().map(|writer| writer.join()).collect();
        writing.store(false, std::sync::atomic::Ordering::Relaxed);
        reader.join().unwrap();
        assert!(written.iter().all(Result::is_ok));
    });
    assert_eq!(events(store.run(&["stats", "--json"])), 100);
    assert_eq!(store.days().len(), 1, "{:?}", store.days());
    fs::remove_dir_all(&store.home).unwrap();
}

#[cfg(unix)]
#[test]
fn a_window_given_once_does_not_change_saved_totals() {
    let start = days_ago(20);
    let record = |ts: u64, mode: &str, shown: &str| {
        format!(
            "{{\"ts\":{},\"cmd\":\"read\",\"agent\":\"codex\",\"session\":\"s\",\"path\":\"/a.rs\",\"lang\":\"rust\",\"req_mode\":\"{mode}\",\"eff_mode\":\"{shown}\",\"total_lines\":300,\"raw_bytes\":4000,\"out_bytes\":900,\"raw_tokens\":1053,\"out_tokens\":237}}\n",
            start + ts
        )
    };
    // Read again in full after 400 s: a miss only for a window longer than the usual 180 s
    let records = record(100, "auto", "outline") + &record(500, "raw", "raw");
    let usual: (&[&str], &str) = (&["stats", "--json"], "\"trim_misses\":0,");
    let longer: (&[&str], &str) = (
        &["stats", "--window", "600", "--json"],
        "\"trim_misses\":1,",
    );
    for (name, order) in [
        ("telemetry_window_first", [longer, usual, longer]),
        ("telemetry_window_later", [usual, longer, usual]),
    ] {
        let store = Store::new(name);
        fs::write(store.logs.join("events.jsonl"), &records).unwrap();
        for (args, expected) in order {
            let stats = store.run(args);
            assert!(stats.contains(expected), "{name} {args:?}: {stats}");
        }
        fs::remove_dir_all(&store.home).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn misses_known_only_from_totals_are_not_reported_as_none() {
    let store = Store::new("telemetry_unlisted_misses");
    fs::write(store.logs.join("events.jsonl"), busy_day(120)).unwrap();
    let old = store.run(&["stats", "--misses"]);
    assert!(old.contains("(6 possible trim misses"), "{old}");
    assert!(!old.contains("None detected"), "{old}");
    assert!(
        old.contains("6 older misses are counted above but no longer listed."),
        "{old}"
    );

    let recent = Store::new("telemetry_listed_misses");
    fs::write(recent.logs.join("events.jsonl"), busy_day(3)).unwrap();
    let listed = recent.run(&["stats", "--misses"]);
    assert!(listed.contains("/night.rs"), "{listed}");
    assert!(!listed.contains("no longer listed"), "{listed}");
    for store in [store, recent] {
        fs::remove_dir_all(&store.home).unwrap();
    }
}

/// Days whose records are gone still have their totals, which the dashboard's bars show.
#[cfg(unix)]
#[test]
fn the_weekly_bars_show_days_known_only_from_totals() {
    let store = Store::new("telemetry_bars");
    let records: String = (1..=6)
        .map(|days| {
            let out = 9000 - days * 1000;
            format!(
                "{{\"ts\":{},\"cmd\":\"read\",\"path\":\"/a.rs\",\"lang\":\"rust\",\"req_mode\":\"auto\",\"eff_mode\":\"outline\",\"total_lines\":300,\"raw_bytes\":4000,\"out_bytes\":0,\"raw_tokens\":9000,\"out_tokens\":{out}}}\n",
                days_ago(days) + 43_200
            )
        })
        .collect();
    fs::write(store.logs.join("events.jsonl"), records).unwrap();
    let bars = || {
        let screen = store.run(&["ui", "--once", "-s", "7d"]);
        // The only seven of these signs in a row
        let signs = |c: char| ('\u{2581}'..='\u{2588}').contains(&c);
        let mut runs = screen.split(|c| !signs(c));
        let shown = runs.find(|run| run.chars().count() == 7);
        shown.unwrap_or_else(|| panic!("{screen}")).to_string()
    };
    let full = bars();
    // Every day saved a different amount
    let heights: std::collections::BTreeSet<char> = full.chars().collect();
    assert!(heights.len() >= 6, "{full}");
    store.config("[stats]\nhistory_days = 2\n");
    store.run(&["stats"]);
    let totals = store
        .days()
        .iter()
        .filter(|d| d.ends_with(".totals"))
        .count();
    assert!(totals >= 3, "{:?}", store.days());
    assert_eq!(bars(), full);
    fs::remove_dir_all(&store.home).unwrap();
}

#[cfg(unix)]
#[test]
fn records_without_saved_totals_never_expire() {
    let store = Store::new("telemetry_unsaved_totals");
    fs::write(store.logs.join("events.jsonl"), busy_day(200)).unwrap();
    store.config("[stats]\nhistory_days = 0\n");
    store.run(&["stats"]);
    let history = store.logs.join("history");
    let days = store.days();
    let totals: Vec<&String> = days.iter().filter(|d| d.ends_with(".totals")).collect();
    assert_eq!(totals.len(), 2, "{days:?}");
    // One day's totals are damaged and cannot be replaced; the other day's cannot be read
    let (blocked, damaged) = (
        history.join(format!("{}.jsonl", totals[0])),
        history.join(format!("{}.jsonl", totals[1])),
    );
    fs::remove_file(&blocked).unwrap();
    fs::create_dir(&blocked).unwrap();
    fs::write(&damaged, "{\"records_bytes\":1").unwrap();
    store.config("");
    let stats = store.run(&["stats", "--json"]);
    assert!(stats.starts_with("{\"events\":22,"), "{stats}");
    assert_eq!(store.days(), days);

    fs::remove_dir(&blocked).unwrap();
    let stats = store.run(&["stats", "--json"]);
    assert!(stats.starts_with("{\"events\":22,"), "{stats}");
    assert_eq!(store.days().len(), 2, "only totals: {:?}", store.days());
    fs::remove_dir_all(&store.home).unwrap();
}

#[cfg(unix)]
#[test]
fn records_expire_only_by_a_setting_that_could_be_read() {
    use std::os::unix::fs::PermissionsExt;

    let store = Store::new("telemetry_expiry");
    fs::write(
        store.logs.join("events.jsonl"),
        [400, 200, 10].map(busy_day).concat(),
    )
    .unwrap();
    let with_records = |store: &Store| {
        let days = store.days();
        days.iter()
            .filter(|name| !name.ends_with(".totals"))
            .count()
    };
    let config = store.config("[stats]\nhistory_days = 0\n");
    store.run(&["stats"]);
    assert_eq!(with_records(&store), 6);
    store.config("[stats]\nhistory_days = ninety\n");
    store.run(&["stats"]);
    assert_eq!(with_records(&store), 6);

    // As in a sandbox that hides the home folder. Root reads everything
    fs::set_permissions(&config, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read(&config).is_err() {
        store.run(&["stats"]);
        assert_eq!(with_records(&store), 6);
    }
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();

    store.config("[stats]\nhistory_days = 300\n");
    let all = store.run(&["stats", "--json"]);
    assert_eq!(with_records(&store), 4);
    store.config("[stats]\nhistory_days = 5\n");
    store.run(&["stats"]);
    assert_eq!(with_records(&store), 0);
    let sums = |json: &str| json[..json.find("\"output_reduction\"").unwrap()].to_string();
    assert_eq!(sums(&store.run(&["stats", "--json"])), sums(&all));
    fs::remove_dir_all(&store.home).unwrap();
}

#[cfg(unix)]
#[test]
fn folders_trm_creates_for_a_named_log_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let base = temp_dir("log_dir_modes");
    let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    // An existing folder, which may hold other people's files: left as it is
    let shared = base.join("shared");
    fs::create_dir_all(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(base.join("f"), "needle\n").unwrap();
    let work = base.join("work");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("f"), "needle\n").unwrap();
    for (label, log) in [
        ("nested", base.join("a/b/c/events.jsonl")),
        (
            "inside an existing folder",
            shared.join("new/deeper/events.jsonl"),
        ),
        (
            "directly in an existing folder",
            shared.join("events.jsonl"),
        ),
    ] {
        // `umask 022`: what makes a plain `create_dir_all` give 0755
        for args in [&["ls"][..], &["grep", "needle", "f"]] {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg("umask 022; exec \"$0\" \"$@\"")
                .arg(env!("CARGO_BIN_EXE_trm"))
                .args(args)
                .current_dir(&work)
                .env("TRM_LOG_PATH", &log)
                .env("TRM_HOME", base.join("home"))
                .env_remove("TRM_NO_TELEMETRY")
                .output()
                .unwrap();
            assert!(out.status.success(), "{label} {args:?}");
        }
        assert_eq!(mode(&log), 0o600, "{label}: the log");
        let mut folder = log.parent().unwrap();
        while folder != base && folder != shared {
            assert_eq!(mode(folder), 0o700, "{label}: {}", folder.display());
            folder = folder.parent().unwrap();
        }
    }
    assert_eq!(mode(&shared), 0o755, "an existing folder keeps its mode");
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn stats_counts_settled_block_expansions_followed_within_their_session() {
    let dir = temp_dir("block_follow_ups");
    let log = dir.join("events.jsonl");
    let event = |ts: u64, cmd: &str, mode: &str, session: &str| {
        format!(
            "{{\"ts\":{ts},\"cmd\":\"{cmd}\",\"path\":\"x\",\"lang\":\"text\",\"req_mode\":\"{mode}\",\"eff_mode\":\"{mode}\",\"raw_bytes\":10,\"out_bytes\":10,\"raw_tokens\":3,\"out_tokens\":3{session}}}\n"
        )
    };
    let (a, b) = (",\"session\":\"a\"", ",\"session\":\"b\"");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    fs::write(
        &log,
        [
            // Another session's read inside the window does not follow it
            event(1000, "rg", "block", a),
            event(1001, "read", "raw", b),
            // Followed on the last second of the window
            event(2000, "rg", "block", b),
            event(2180, "read", "raw", b),
            // Read one second too late
            event(3000, "rg", "block", a),
            event(3181, "read", "raw", a),
            // Not counted: no session, and too new to tell
            event(4000, "rg", "block", ""),
            event(now, "rg", "block", a),
        ]
        .concat(),
    )
    .unwrap();
    let out = telemetry_command(&log)
        .args(["stats", "--since", "all"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("rg block expansions with no follow-up trm read: 2 of 3"),
        "{text}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stats_tables_keep_each_label_on_one_row_and_cut_it_where_it_matters_least() {
    let dir = temp_dir("stats_table_labels");
    let log = dir.join("events.jsonl");
    let long = "very-long-directory-name/".repeat(4);
    let mut events = String::new();
    for (cmd, path) in [
        ("read", format!("/{long}wanted-file.rs")),
        ("cargo", format!("cargo:test --package {long}x")),
        ("read", "/tmp/two\\nlines\\u001b[31m.rs".to_string()),
    ] {
        for ts in [100, 101] {
            events.push_str(&format!(
                "{{\"ts\":{ts},\"cmd\":\"{cmd}\",\"path\":\"{path}\",\"lang\":\"text\",\"req_mode\":\"auto\",\"eff_mode\":\"auto\",\"raw_bytes\":20000,\"out_bytes\":20000,\"raw_tokens\":5000,\"out_tokens\":5000}}\n"
            ));
        }
    }
    fs::write(&log, events).unwrap();
    let run = |color: &str| {
        let out = telemetry_command(&log)
            .env("TRM_HOME", &dir)
            .env("TRM_COLOR", color)
            .env("NO_COLOR", "1")
            .args(["stats", "--since", "all", "--recommend"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        text[text.find("Repeated operations").unwrap()..].to_string()
    };

    let piped = run("0");
    assert!(!piped.contains('\u{1b}'), "{piped}");
    assert!(piped.contains("/tmp/two\\nlines\\u{1b}[31m.rs "), "{piped}");
    assert!(piped.contains(&format!("{long}wanted-file.rs")), "{piped}");

    let terminal = run("1");
    // A path is told apart by its end, a command by its start
    assert!(terminal.contains("wanted-file.rs"), "{terminal}");
    assert!(!terminal.contains(&format!("{long}wanted")), "{terminal}");
    assert!(terminal.contains("cargo:test --package"), "{terminal}");
    assert!(!terminal.contains("\u{1b}[31m.rs"), "{terminal}");

    let _ = fs::remove_dir_all(&dir);
}

/// The shared folder in `/tmp` holds the events of the user's own home, and reading them
/// for another one would move them there.
#[cfg(unix)]
#[test]
fn another_home_keeps_its_unsaved_events_to_itself() {
    let home = temp_dir("own_fallback");
    let share = home.join(".local/share");
    fs::create_dir_all(&share).unwrap();
    // In the way of the main log
    fs::write(share.join("trm"), "").unwrap();
    fs::write(home.join("a.txt"), "text\n").unwrap();
    let run = |args: &[&str]| {
        let mut command = trm_command();
        command
            .env("TRM_HOME", &home)
            .env_remove("TRM_NO_TELEMETRY");
        let out = command.current_dir(&home).args(args).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(run(&["read", "a.txt"]), "text\n");
    let log = share.join("trm-fallback/events.jsonl");
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 1);
    fs::remove_file(share.join("trm")).unwrap();
    let stats = run(&["stats"]);
    assert!(!log.exists(), "{stats}");
    let _ = fs::remove_dir_all(&home);
}

/// A read that was trimmed, `ts` seconds from now.
#[cfg(unix)]
fn trimmed_read(ago: u64, extra: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    format!(
        "{{\"ts\":{},\"cmd\":\"read\",\"lang\":\"rust\",\"req_mode\":\"auto\",\"eff_mode\":\"outline\",\"raw_bytes\":4000,\"out_bytes\":1000,\"raw_tokens\":1000,\"out_tokens\":250,\"total_lines\":300{extra}}}\n",
        now - ago
    )
}

/// The same with the full read that followed it.
#[cfg(unix)]
fn missed_read(ago: u64, path: &str, extra: &str) -> String {
    let named = format!(",\"path\":\"{path}\"{extra}");
    let raw = trimmed_read(ago - 5, &named)
        .replace("\"auto\"", "\"raw\"")
        .replace("\"outline\"", "\"raw\"")
        .replace("\"out_bytes\":1000", "\"out_bytes\":4000")
        .replace("\"out_tokens\":250", "\"out_tokens\":1000");
    trimmed_read(ago, &named) + &raw
}

#[cfg(unix)]
#[test]
fn a_flat_setting_below_a_table_of_trm_keeps_its_records() {
    let store = Store::new("telemetry_flat_setting");
    fs::write(store.logs.join("events.jsonl"), busy_day(100)).unwrap();
    store.run(&["delta", "on"]);
    let config = store.home.join(".config/trm/config.toml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(&config, text + "history_days = 0\nrg_max_total = 100\n").unwrap();
    store.run(&["stats"]);
    let records = |store: &Store| store.days().iter().any(|day| !day.ends_with(".totals"));
    assert!(records(&store), "{:?}", store.days());
    let doctor = store.run(&["doctor"]);
    assert!(doctor.contains("[ok ] config:"), "{doctor}");
    assert!(doctor.contains("rg max=100/6"), "{doctor}");

    // A config that leads nowhere may ask to keep everything
    fs::remove_file(&config).unwrap();
    std::os::unix::fs::symlink(store.home.join("not-mounted.toml"), &config).unwrap();
    store.run(&["stats"]);
    assert!(records(&store), "{:?}", store.days());
    let doctor = store.run(&["doctor"]);
    assert!(doctor.contains("[fix] config:"), "{doctor}");
    assert!(doctor.contains("cannot be read"), "{doctor}");

    fs::remove_file(&config).unwrap();
    store.run(&["stats"]);
    assert!(!records(&store), "{:?}", store.days());
    fs::remove_dir_all(&store.home).unwrap();
}

#[cfg(unix)]
#[test]
fn doctor_names_what_a_config_does_not_do_and_the_log_in_use() {
    let store = Store::new("telemetry_doctor");
    let config = store.config("");
    for (text, shown) in [
        (&b"garbage [[["[..], "line 1: not a 'name = value' line"),
        (
            b"outline_lines = \"abc\"",
            "'abc' is not a value for outline_lines",
        ),
        (
            b"[rg]\nmax_\x1b[2J = 3",
            "'rg.max_\\u{1b}[2j' is not a setting",
        ),
        (b"# caf\xe9\ndelta = true", "cannot be read"),
        (b"\xff\xfed\0", "cannot be read"),
    ] {
        fs::write(&config, text).unwrap();
        let doctor = store.run(&["doctor"]);
        assert!(doctor.contains("[fix] config:"), "{doctor}");
        assert!(doctor.contains(shown), "{shown}: {doctor}");
    }
    fs::write(&config, "x = 1\n".repeat(40)).unwrap();
    assert!(store.run(&["doctor"]).contains("and 30 more"));
    fs::write(&config, "\u{feff}delta = true\n").unwrap();
    assert!(store.run(&["doctor"]).contains("[ok ] config:"));
    assert!(store.run(&["delta", "status"]).contains("Delta: on"));
    fs::remove_file(&config).unwrap();
    fs::create_dir(&config).unwrap();
    assert!(store.run(&["doctor"]).contains("cannot be read"));

    let log = store.logs.join("events.jsonl");
    fs::write(&log, missed_read(60, "/a.rs", "")).unwrap();
    let doctor = store.run(&["doctor"]);
    let line = format!("telemetry: {} (2 events)", log.display());
    assert!(doctor.contains(&line), "{doctor}");
    let named = store.home.join("my.jsonl");
    let doctor = telemetry_command(&named).arg("doctor").output().unwrap();
    let doctor = String::from_utf8(doctor.stdout).unwrap();
    let line = format!("telemetry: not created yet ({})", named.display());
    assert!(doctor.contains(&line), "{doctor}");
    let doctor = trm_command()
        .env("TRM_TELEMETRY_DIR", store.home.join("telemetry"))
        .env("TRM_HOME", "")
        .env("HOME", "")
        .env_remove("TRM_CONFIG")
        .arg("doctor")
        .output()
        .unwrap();
    let doctor = String::from_utf8(doctor.stdout).unwrap();
    assert!(doctor.contains("because HOME names no folder"), "{doctor}");
    fs::remove_dir_all(&store.home).unwrap();
}

/// The bars always show the last seven days, less what was wasted on them.
#[cfg(unix)]
#[test]
fn the_weekly_bars_do_not_depend_on_the_window() {
    let store = Store::new("telemetry_bars_window");
    let records: String = (0..7)
        .map(|day| {
            let ago = day * 86_400 + 3600;
            if day == 3 {
                // Two reads that saved 750 each, and wasted 250 each on the way
                missed_read(ago, "/a.rs", "") + &missed_read(ago - 300, "/b.rs", "")
            } else {
                trimmed_read(ago, ",\"path\":\"/a.rs\"")
            }
        })
        .collect();
    fs::write(store.logs.join("events.jsonl"), records).unwrap();
    for window in ["1h", "24h", "7d", "30d", "all"] {
        let screen = store.run(&["ui", "--once", "-s", window]);
        assert!(screen.contains("7d: ▆▆▆█▆▆▆"), "{window}: {screen}");
    }
    fs::remove_dir_all(&store.home).unwrap();
}

#[cfg(unix)]
#[test]
fn the_dashboard_takes_only_its_own_windows() {
    let ui = trm_command()
        .args(["ui", "--once", "-s", "2d"])
        .output()
        .unwrap();
    assert_eq!(ui.status.code(), Some(2));
    let error = String::from_utf8(ui.stderr).unwrap();
    assert!(error.contains("1h, 24h, 7d, 30d, all"), "{error}");
}

/// Reads in the middle of a long session are no start without a map.
#[cfg(unix)]
#[test]
fn a_session_does_not_start_with_the_window() {
    let store = Store::new("telemetry_session_start");
    let repo = store.home.join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let mut records = String::new();
    for session in 0..4 {
        let at = |ago: u64, file: usize| {
            let path = repo.join(format!("{file}.rs"));
            let extra = format!(
                ",\"agent\":\"codex\",\"session\":\"s{session}\",\"path\":\"{}\"",
                path.display()
            );
            trimmed_read(ago, &extra)
        };
        records.push_str(&at(3 * 3600, 0));
        records.extend((0..5).map(|file| at(1800 - file as u64, file)));
    }
    fs::write(store.logs.join("events.jsonl"), records).unwrap();
    for window in ["1h", "all"] {
        let report = store.run(&["stats", "--recommend", "-s", window]);
        assert!(report.contains("No changes recommended"), "{report}");
    }
    fs::remove_dir_all(&store.home).unwrap();
}

#[cfg(unix)]
#[test]
fn cut_lists_say_so_and_the_json_has_what_was_asked_for() {
    let store = Store::new("telemetry_cut_lists");
    let agent = ",\"agent\":\"codex\",\"session\":\"s\"";
    let records: String = (0..24)
        .map(|n| missed_read(9000 - n * 20, &format!("/{n}.rs"), agent))
        .collect();
    fs::write(store.logs.join("events.jsonl"), records).unwrap();
    let misses = store.run(&["stats", "--misses"]);
    assert_eq!(misses.matches("outline -> raw(full)").count(), 20);
    assert!(misses.contains("  4 more not shown"), "{misses}");
    let recommend = store.run(&["stats", "--recommend"]);
    assert!(recommend.contains("  14 more not shown"), "{recommend}");
    // The model is unknown, so its events are known by their agent alone
    let title = "Review codex retry patterns";
    assert_eq!(recommend.matches(title).count(), 1, "{recommend}");

    let plain = store.run(&["stats", "--json"]);
    assert!(!plain.contains("\"by_agent\"") && !plain.contains("\"misses\""));
    let json = store.run(&[
        "stats",
        "-a",
        "-m",
        "-l",
        "--misses",
        "--recommend",
        "--json",
    ]);
    assert!(json.starts_with(&plain[..plain.len() - 2]), "{json}");
    for field in [
        "\"by_agent\":{\"codex\":{\"reads\": 48,",
        "\"by_model\":{\"codex\":{\"reads\": 48,",
        "\"by_lang\":{\"rust\":{\"reads\": 48,",
        "\"repeated_read_overlap_total\":0",
        "\"recommendations\":[{\"title\":\"Review codex retry patterns\"",
        "\"collecting\":[]",
    ] {
        assert!(json.contains(field), "{field}: {json}");
    }
    assert_eq!(json.matches("\"followup_mode\": \"raw\"").count(), 24);
    let none = store.run(&["stats", "--agent", "pi", "-a", "--misses", "--json"]);
    assert!(
        none.ends_with(",\"by_agent\":{},\"misses\":[]}\n"),
        "{none}"
    );
    fs::remove_dir_all(&store.home).unwrap();
}

#[cfg(unix)]
#[test]
fn without_a_home_nothing_is_written_into_the_project() {
    let dir = temp_dir("telemetry_no_home");
    fs::write(dir.join("a.txt"), "one\n").unwrap();
    for home in [None, Some(""), Some("."), Some("home")] {
        for telemetry in [None, Some("")] {
            let mut read = trm_command();
            read.env_remove("TRM_NO_TELEMETRY")
                .env_remove("HOME")
                .env("TRM_HOME", "")
                .env("TRM_SESSION", "s")
                .current_dir(&dir)
                .args(["read", "a.txt"]);
            if let Some(home) = home {
                read.env("HOME", home);
            }
            if let Some(telemetry) = telemetry {
                read.env("TRM_TELEMETRY_DIR", telemetry);
            }
            let out = read.output().unwrap();
            assert_eq!(out.stdout, b"one\n");
            assert!(out.stderr.is_empty(), "{out:?}");
            let names: Vec<_> = fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(names, ["a.txt"], "HOME={home:?}");
        }
    }
    fs::remove_dir_all(&dir).unwrap();
}

/// As when `trm stats` was stopped with Ctrl+Z while it read the logs.
#[cfg(unix)]
#[test]
fn a_lock_that_is_never_released_stops_no_command() {
    use std::os::fd::AsRawFd;

    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    const LOCK_EX: i32 = 2;
    let store = Store::new("telemetry_stuck_lock");
    let sample = store.home.join("a.txt");
    fs::write(&sample, "one\n").unwrap();
    let read = ["read", sample.to_str().unwrap()];
    store.run(&read);
    let locks = [
        store.logs.join(".events.lock"),
        store.home.join("telemetry/fallback/.telemetry.lock"),
    ]
    .map(|path| fs::File::open(path).unwrap());
    for lock in &locks {
        // SAFETY: the file keeps its descriptor open for the call.
        assert_eq!(unsafe { flock(lock.as_raw_fd(), LOCK_EX) }, 0);
    }
    let started = std::time::Instant::now();
    store.run(&read);
    store.run(&["ls", "-la"]);
    assert!(started.elapsed().as_secs() < 10);
    drop(locks);
    // Nor is their record lost
    let stats = store.run(&["stats", "--json"]);
    assert!(stats.starts_with("{\"events\":3,"), "{stats}");
    fs::remove_dir_all(&store.home).unwrap();
}

#[cfg(unix)]
#[test]
fn the_saved_models_survive_damage_and_go_with_a_reset() {
    let store = Store::new("telemetry_model_cache");
    let sessions = store.home.join(".codex/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let transcript = sessions.join("rollout-s1.jsonl");
    // Claude Code names no model for a message that it wrote itself
    fs::write(
        &transcript,
        "{\"timestamp\":\"2026-01-01T00:00:00Z\",\"model\":\"gpt-5\"}\n{\"timestamp\":\"2026-01-01T00:01:00Z\",\"model\":\"<synthetic>\"}\n",
    )
    .unwrap();
    let extra = ",\"agent\":\"codex\",\"session\":\"s1\",\"path\":\"/a.rs\"";
    fs::write(store.logs.join("events.jsonl"), trimmed_read(60, extra)).unwrap();
    let cache = store.home.join(".cache/trm/model-timelines-v1");
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let meta = fs::metadata(&transcript).unwrap();
    let modified = meta
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let (path, len) = (transcript.display(), meta.len());
    for saved in [
        // Nanoseconds that carry past the last second
        format!("codex\ts1\t{path}\t1\t1\t18446744073709551615.4294967295\t1\t\n"),
        // As an older version saved it
        format!(
            "codex\ts1\t{path}\t{len}\t{len}\t{}.{}\t1\t\t1\tunknown\t<synthetic>\n",
            modified.as_secs(),
            modified.subsec_nanos()
        ),
    ] {
        fs::write(&cache, saved).unwrap();
        let stats = store.run(&["stats", "-m", "--json"]);
        assert!(stats.contains("/gpt-5\":"), "{stats}");
        assert!(!stats.contains("synthetic"), "{stats}");
    }
    assert!(fs::read_to_string(&cache).unwrap().contains("s1"));
    store.run(&["stats", "--reset"]);
    assert!(!cache.exists());
    fs::remove_dir_all(&store.home).unwrap();
}
