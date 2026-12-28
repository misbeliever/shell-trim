use super::*;

#[test]
fn export_bundles_untruncated_misses_bypasses_and_redacts_secrets() {
    let dir = temp_dir("export_report");
    let log = dir.join("events.jsonl");
    let audit_dir = dir.join("audit");
    fs::create_dir_all(&audit_dir).unwrap();

    // Generate a real trim miss (outline -> raw)
    let src_file = dir.join("big.swift");
    let mut src = String::from("import Foundation\n\n");
    for i in 0..30 {
        src.push_str(&format!(
            "// comment {i}\nfunc f{i}() {{\n    let x = {i}\n}}\n"
        ));
    }
    fs::write(&src_file, &src).unwrap();

    let _ = telemetry_command(&log)
        .env("TRM_AGENT", "codex")
        .args(["read", src_file.to_str().unwrap(), "--outline"])
        .output()
        .unwrap();
    let _ = telemetry_command(&log)
        .env("TRM_AGENT", "codex")
        .args(["read", src_file.to_str().unwrap(), "--raw"])
        .output()
        .unwrap();

    // Synthetic audit log with a long bypass containing $HOME and an API key
    let fake_home = dir.join("fakehome");
    fs::create_dir_all(&fake_home).unwrap();
    let audit_log = audit_dir.join("rollout.jsonl");
    let cmd_str = format!(
        "OPENAI_API_KEY=sk-1234567890abcdef ls -l {}/very/long/path/that/should/not/be/truncated/file.swift",
        fake_home.display()
    );
    fs::write(
        &audit_log,
        format!(
            "{{\"type\":\"response_item\",\"payload\":{{\"type\":\"custom_tool_call\",\"name\":\"exec\",\"input\":\"await tools.exec_command({{cmd:\\\"{cmd_str}\\\"}})\"}}}}\n"
        ),
    )
    .unwrap();

    let report_path = dir.join("report.json");
    let out = telemetry_command(&log)
        .env("TRM_HOME", &fake_home)
        .env("TRM_AUDIT_DIR", format!("codex:{}", audit_dir.display()))
        .args([
            "export",
            "--with-text",
            "--since",
            "all",
            "-o",
            report_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "export failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json = fs::read_to_string(&report_path).unwrap();
    assert!(json.contains("\"misses\": ["), "got: {json}");
    assert!(json.contains("\"bypasses\": ["), "got: {json}");
    assert!(json.contains("\"large_passthroughs\": ["), "got: {json}");
    assert!(json.contains("\"by_mode\": {"), "got: {json}");
    assert!(
        json.contains("\"first_mode\": \"outline\""),
        "missing miss details: {json}"
    );
    assert!(
        json.contains("not/be/truncated/file.swift"),
        "bypass command was truncated: {json}"
    );
    assert!(
        json.contains("OPENAI_API_KEY=[REDACTED]"),
        "secret not redacted: {json}"
    );
    assert!(
        !json.contains("sk-1234567890abcdef"),
        "leaked secret: {json}"
    );
    assert!(
        json.contains("~/very/long/path"),
        "home not redacted to ~: {json}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn export_shares_no_command_text_or_paths_unless_asked() {
    let dir = temp_dir("export_default");
    let log = dir.join("events.jsonl");
    let audit_dir = dir.join("audit");
    fs::create_dir_all(&audit_dir).unwrap();
    let file = dir.join("acme-client-roadmap.md");
    fs::write(&file, "line of notes\n".repeat(400)).unwrap();
    let suffixed = dir.join("roadmap.private-suffix");
    fs::write(&suffixed, "line of notes\n".repeat(400)).unwrap();
    // Read twice, so the file also appears under repeated operations
    for path in [&file, &suffixed, &suffixed] {
        telemetry_command(&log)
            .args(["read", path.to_str().unwrap(), "--raw"])
            .output()
            .unwrap();
    }
    let commands = [
        "AWS_KEY_ID=AKIAIOSFODNN7EXAMPLE ls -l acme-client-roadmap.md",
        "ls -l postgres://admin:dbpass99@db.internal/prod",
        r#"PASSWORD="open sesame99" ls -l acme-client-roadmap.md"#,
        r#"rg "a && quotedsecret99" acme-client-roadmap.md"#,
        "ls -l x; ./deploy-acme.sh -pzq9 --acme-flag",
        "rg -- --private-project-id sample.txt",
        "rg -Aprivatepattern99 sample.txt",
    ];
    let transcript: String = commands
        .iter()
        .map(|cmd| {
            let input = format!("await tools.exec_command({{cmd:'{cmd}'}})");
            let input = input.replace('\\', "\\\\").replace('"', "\\\"");
            format!("{{\"type\":\"response_item\",\"payload\":{{\"type\":\"custom_tool_call\",\"name\":\"exec\",\"input\":\"{input}\"}}}}\n")
        })
        .collect();
    fs::write(audit_dir.join("rollout.jsonl"), transcript).unwrap();
    let export = |extra: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_AUDIT_DIR", format!("codex:{}", audit_dir.display()))
            .args(["export", "--since", "all"])
            .args(extra)
            .output()
            .unwrap();
        assert!(out.status.success());
        (
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let private = [
        "AKIA",
        "dbpass99",
        "sesame99",
        "quotedsecret99",
        "acme",
        "zq9",
        "private-project-id",
        "privatepattern99",
        "private-suffix",
    ];
    for extra in [&[][..], &["--anon"], &["--with-text", "--anon"]] {
        let (report, err) = export(extra);
        assert!(report.contains("\"anonymized\": true"), "{report}");
        assert!(report.contains("\"bypasses\": ["), "{report}");
        assert!(report.contains("\"calls\": 2"), "{report}");
        assert!(report.contains("\"cmd\": \"ls"), "no bypass kept: {report}");
        for text in private {
            assert!(!report.contains(text), "{extra:?} leaked {text}: {report}");
        }
        assert!(err.is_empty(), "{err}");
    }
    for flag in ["--with-text", "--no-redact"] {
        let (report, err) = export(&[flag]);
        assert!(report.contains("\"anonymized\": false"), "{report}");
        assert!(report.contains("acme-client-roadmap.md"), "{report}");
        assert_eq!(
            report.contains("dbpass99"),
            flag == "--no-redact",
            "{report}"
        );
        assert!(err.contains("review it before sharing"), "{flag}: {err}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_report_with_text_is_readable_only_by_its_owner() {
    use std::io::Read;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Stdio;

    let dir = temp_dir("export_mode");
    let log = dir.join("events.jsonl");
    let mode = |name: &str| fs::metadata(dir.join(name)).unwrap().permissions().mode() & 0o777;
    let existing = |name: &str| {
        fs::write(dir.join(name), "old ".repeat(100_000)).unwrap();
        fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o644)).unwrap();
    };
    let export = |flags: &[&str], name: &str| {
        let out = telemetry_command(&log)
            .args(["export", "--since", "all", "-o"])
            .arg(dir.join(name))
            .args(flags)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    for (idx, flag) in ["--with-text", "--no-redact"].iter().enumerate() {
        let new = format!("new{idx}.json");
        export(&[flag], &new);
        assert_eq!(mode(&new), 0o600, "{flag}");
        let old = format!("old{idx}.json");
        existing(&old);
        // Someone who opened the shared file earlier must not see the new report
        let mut held = fs::File::open(dir.join(&old)).unwrap();
        export(&[flag], &old);
        let mut seen = String::new();
        held.read_to_string(&mut seen).unwrap();
        assert!(seen == "old ".repeat(100_000), "held file showed new text");
        assert_eq!(mode(&old), 0o600, "{flag} overwrite");
        let report = fs::read_to_string(dir.join(&old)).unwrap();
        assert!(
            report.starts_with('{') && report.ends_with("}\n"),
            "old text left"
        );
    }
    // Through a link, the file that receives the text is the one protected
    existing("target.json");
    symlink(dir.join("target.json"), dir.join("link.json")).unwrap();
    export(&["--with-text"], "link.json");
    assert_eq!(mode("target.json"), 0o600);
    // A bare file name, and standard output redirected to a file, still work
    let run_here = |name: &str, stdout: Stdio| {
        let out = telemetry_command(&log)
            .args(["export", "--with-text", "-o", name])
            .current_dir(&dir)
            .stdout(stdout)
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (ok, err) = run_here("bare.json", Stdio::piped());
    assert!(ok, "{err}");
    assert_eq!(mode("bare.json"), 0o600);
    let redirected = fs::File::create(dir.join("redirected.json")).unwrap();
    let (ok, err) = run_here("/dev/stdout", redirected.into());
    assert!(ok, "{err}");
    assert!(
        fs::read_to_string(dir.join("redirected.json"))
            .unwrap()
            .starts_with('{')
    );
    // A read-only file is refused and left as it was
    existing("locked.json");
    fs::set_permissions(dir.join("locked.json"), fs::Permissions::from_mode(0o444)).unwrap();
    let (ok, _) = run_here("locked.json", Stdio::piped());
    assert!(!ok);
    assert_eq!(mode("locked.json"), 0o444);
    assert!(
        fs::read_to_string(dir.join("locked.json"))
            .unwrap()
            .starts_with("old ")
    );
    let leftovers: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.contains("tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    // A device keeps its permissions, and an anonymous report the file's own
    let out = telemetry_command(&log)
        .args(["export", "--with-text", "-o", "/dev/null"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    existing("anon.json");
    export(&[], "anon.json");
    assert_eq!(mode("anon.json"), 0o644);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn export_then_inspect_round_trips_report_file() {
    let dir = temp_dir("export_inspect");
    let log = dir.join("events.jsonl");
    let report = dir.join("report.json");
    let sample = dir.join("demo.rs");

    let mut code = String::new();
    for i in 0..140 {
        code.push_str(&format!(
            "/// Comment line {i}\npub fn f_{i}() -> usize {{\n    let doubled = {i} * 2;\n    doubled + 1\n}}\n"
        ));
    }
    fs::write(&sample, &code).unwrap();

    let read_out = telemetry_command(&log)
        .args(["read", sample.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(read_out.status.success());

    let exp_out = telemetry_command(&log)
        .args(["export", "--since", "all", "-o", report.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(exp_out.status.success());
    assert!(report.exists());

    let inspect_out = trm_command()
        .args(["inspect", report.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(inspect_out.status.success());
    let inspect_str = String::from_utf8_lossy(&inspect_out.stdout);
    assert!(
        inspect_str.contains("trm inspect — report v"),
        "got: {inspect_str}"
    );
    assert!(inspect_str.contains("Events: 1"), "got: {inspect_str}");
    assert!(inspect_str.contains("By lang"), "got: {inspect_str}");
    assert!(inspect_str.contains("rust"), "got: {inspect_str}");
    // Breakdown rows carry the real counts from the export, not zeros
    let rust_row = inspect_str
        .lines()
        .find(|l| l.trim_start().starts_with("rust "))
        .unwrap_or_else(|| panic!("got: {inspect_str}"));
    assert!(rust_row.contains(" 1 ev"), "got: {rust_row}");
    assert!(!rust_row.contains(" 0 saved"), "got: {rust_row}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn export_keeps_all_bypasses_past_200_and_anon_hides_operands() {
    let dir = temp_dir("export_full_bypasses");
    let claude_proj = dir.join(".claude").join("projects").join("demo");
    fs::create_dir_all(&claude_proj).unwrap();

    let mut lines = String::new();
    for i in 0..207 {
        let cmd = if i % 2 == 0 {
            format!("ls -l roadmap-private-{i}.md")
        } else {
            format!("rg -n internal-client-{i} src/")
        };
        lines.push_str(&format!(
            r#"{{"timestamp":"2026-11-28T10:{:02}:{:02}Z","message":{{"model":"claude-sonnet-4","content":[{{"type":"tool_use","name":"Bash","input":{{"command":"{cmd}"}}}}]}}}}"#,
            (i / 60) % 60,
            i % 60
        ));
        lines.push('\n');
    }
    fs::write(claude_proj.join("session.jsonl"), lines).unwrap();

    let out = trm_command()
        .env("TRM_HOME", &dir)
        .env("TRM_LOG_PATH", dir.join("events.jsonl"))
        .args(["export", "--anon", "--since", "all"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let json = String::from_utf8(out.stdout).unwrap();
    assert!(json.contains("\"bypasses\": 207"), "got: {json}");
    let exported_count = json.matches("\"kind\": \"").count();
    assert_eq!(
        exported_count, 207,
        "export must not truncate bypasses at 200"
    );
    assert!(
        !json.contains("roadmap-private"),
        "anon export leaked filename"
    );
    assert!(
        !json.contains("internal-client"),
        "anon export leaked search term"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_and_export_share_an_inclusive_rollout_cutoff() {
    let dir = temp_dir("rollout_cutoff");
    let audit_dir = dir.join("audit");
    fs::create_dir_all(&audit_dir).unwrap();
    let mut transcript = String::new();
    for (timestamp, name) in [
        ("", "undated"),
        (r#""timestamp":"2026-02-27T23:59:59Z","#, "before"),
        (r#""timestamp":"2026-02-28T02:00:00+02:00","#, "at"),
        (r#""timestamp":"2026-02-28T00:00:01Z","#, "after"),
        (r#""timestamp":"invalid","#, "invalid"),
    ] {
        transcript.push_str(&format!(
            r#"{{{timestamp}"message":{{"content":[{{"type":"tool_use","name":"Bash","input":{{"command":"ls -l {name}.txt"}}}}]}}}}"#
        ));
        transcript.push('\n');
    }
    transcript.push_str(concat!(
        r#"{"timestamp":"2026-02-27T23:59:59Z","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"jest"}}]}}"#,
        "\n",
        r#"{"timestamp":"2026-02-28T00:00:01Z","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"python3 -m pytest private_operand.py && go test ./private-package"}}]}}"#,
        "\n",
    ));
    fs::write(audit_dir.join("session.jsonl"), transcript).unwrap();

    let cutoff = 1_772_236_800_u64;
    let log = dir.join("events.jsonl");
    let events: String = [cutoff - 1, cutoff, cutoff + 1]
        .iter()
        .map(|ts| format!(
            r#"{{"ts":{ts},"cmd":"read","path":"file.txt","lang":"text","req_mode":"auto","eff_mode":"raw","total_lines":10,"raw_bytes":300,"out_bytes":200,"raw_tokens":75,"out_tokens":50}}"#
        ) + "\n")
        .collect();
    fs::write(&log, events).unwrap();

    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_HOME", &dir)
            .env("TRM_AUDIT_DIR", format!("claude:{}", audit_dir.display()))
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
    for args in [
        &["stats", "--json", "--since=2026-02-28"][..],
        &["stats", "--json", "-s", "2026-02-28T00:00:00Z"][..],
    ] {
        let stats = run(args);
        assert!(stats.contains(r#""events":2"#), "{stats}");
    }
    let stats = run(&["stats", "--json"]);
    assert!(stats.contains(r#""events":3"#), "{stats}");

    let audit = run(&["audit", "--since=2026-02-28", "--json"]);
    assert!(
        audit.contains(&format!(r#""since_cutoff_unix_secs":{cutoff}"#)),
        "{audit}"
    );
    assert!(audit.contains(r#""bypasses":2"#), "{audit}");

    let report = run(&["export", "--with-text", "-s", "2026-02-28T00:00:00Z"]);
    assert!(
        report.contains(&format!(r#""since_cutoff_unix_secs": {cutoff}"#)),
        "{report}"
    );
    assert!(report.contains(r#""events": 2"#), "{report}");
    assert!(report.contains(r#""bypasses": 2"#), "{report}");
    for name in ["at", "after"] {
        assert!(report.contains(&format!("ls -l {name}.txt")), "{report}");
    }
    for name in ["before", "undated", "invalid"] {
        assert!(!report.contains(&format!("ls -l {name}.txt")), "{report}");
    }
    let anon = run(&["export", "--since=2026-02-28", "--anon"]);
    assert!(
        anon.contains(r#""runner_candidates": {"go test": 1, "pytest": 1}"#),
        "{anon}"
    );
    assert!(!anon.contains("private_operand.py"), "{anon}");
    assert!(!anon.contains("private-package"), "{anon}");

    let report_path = dir.join("report.json");
    fs::write(&report_path, report).unwrap();
    let inspected = run(&["inspect", report_path.to_str().unwrap()]);
    assert!(inspected.contains(&cutoff.to_string()));
    assert!(inspected.contains("Test runner candidates"));
    assert!(inspected.contains("pytest: 1"));

    let all = run(&["export", "-s", "all"]);
    assert!(all.contains(r#""events": 3"#), "{all}");
    assert!(all.contains(r#""bypasses": 5"#), "{all}");
    assert!(all.contains(r#""since_cutoff_unix_secs": null"#), "{all}");

    let relative = run(&["export", "-s", "36500d"]);
    assert!(
        relative.contains(r#""since_secs": 3153600000"#),
        "{relative}"
    );
    assert!(relative.contains(r#""bypasses": 5"#), "{relative}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_anonymous_report_names_reads_and_searches_and_inspect_shows_every_row() {
    let dir = temp_dir("export_labels");
    let log = dir.join("events.jsonl");
    let event = |ts: u64, cmd: &str, path: &str, modes: [&str; 2], lang: &str| {
        format!(
            "{{\"ts\":{ts},\"cmd\":\"{cmd}\",\"path\":\"{path}\",\"lang\":\"{lang}\",\"req_mode\":\"{}\",\"eff_mode\":\"{}\",\"fp\":\"f\",\"raw_bytes\":4000,\"out_bytes\":1000,\"raw_tokens\":1000,\"out_tokens\":250,\"total_lines\":300}}\n",
            modes[0], modes[1]
        )
    };
    let mut records = event(100, "read", "/secret/a.rs", ["auto", "outline"], "rust")
        + &event(105, "read", "/secret/a.rs", ["raw", "raw"], "rust")
        + &event(110, "rg", "rg", ["auto", "grouped"], "search")
        + &event(115, "rg", "rg", ["all", "all"], "search");
    let languages: Vec<String> = (0..12).map(|n| format!("language-{n:02}")).collect();
    for language in &languages {
        records.push_str(&event(500, "read", "/b", ["auto", "minimal"], language));
    }
    fs::write(&log, records).unwrap();
    let report = dir.join("report.json");
    let out = telemetry_command(&log)
        .env("TRM_HOME", &dir)
        .args(["export", "-s", "all", "-o", report.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let json = fs::read_to_string(&report).unwrap();
    assert!(json.contains("\"cmd\": \"read\""), "{json}");
    assert!(json.contains("\"cmd\": \"rg\", \"path\": \"rg\""), "{json}");
    assert!(!json.contains("\"cmd\": \"cmd\"") && !json.contains("secret"));

    let shown = trm_command().arg("inspect").arg(&report).output().unwrap();
    let shown = String::from_utf8(shown.stdout).unwrap();
    for language in &languages {
        assert!(shown.contains(language), "{language}: {shown}");
    }
    assert!(shown.contains("in 5s  rg\n"), "{shown}");
    let _ = fs::remove_dir_all(&dir);
}
