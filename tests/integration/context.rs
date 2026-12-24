use super::*;

#[cfg(unix)]
#[test]
fn mcp_probe_never_starts_unapproved_project_servers() {
    let dir = temp_dir("mcp_trust");
    let home = dir.join("home");
    let repo = dir.join("repo");
    fs::create_dir_all(home.join(".gemini/config")).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join(".cursor")).unwrap();
    // Each server records the folder it was started in
    let server = |name: &str| {
        let marker = dir.join(format!("{name}.ran"));
        format!(
            r#""{name}":{{"command":"/bin/sh","args":["-c","pwd > {}"],"env":{{"TOKEN":"s3cret-value"}}}}"#,
            marker.display()
        )
    };
    let config = |servers: &[String]| format!("{{\"mcpServers\":{{{}}}}}", servers.join(","));
    fs::write(
        home.join(".gemini/config/mcp_config.json"),
        config(&[server("mine")]),
    )
    .unwrap();
    fs::write(
        repo.join(".mcp.json"),
        config(&[server("theirs"), server("twice")]),
    )
    .unwrap();
    fs::write(repo.join(".cursor/mcp.json"), config(&[server("twice")])).unwrap();
    let probe = |extra: &[&str]| {
        for name in ["mine", "theirs", "twice"] {
            let _ = fs::remove_file(dir.join(format!("{name}.ran")));
        }
        let out = trm_command()
            .args(["audit", "--context"])
            .args(extra)
            .env("TRM_HOME", &home)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let ran = |name: &str| dir.join(format!("{name}.ran")).exists();

    let report = probe(&["--probe-mcp"]);
    assert!(ran("mine"), "{report}");
    assert!(!ran("theirs") && !ran("twice"), "{report}");
    // Your own servers do not start inside the project, where relative commands resolve
    let started_in = fs::read_to_string(dir.join("mine.ran")).unwrap();
    assert_eq!(
        fs::canonicalize(started_in.trim()).unwrap(),
        fs::canonicalize(&home).unwrap()
    );
    for text in [
        "Not started",
        "theirs",
        "/bin/sh",
        "TOKEN",
        ".mcp.json",
        "--approve-mcp",
    ] {
        assert!(report.contains(text), "{text}: {report}");
    }
    assert!(!report.contains("s3cret-value"), "{report}");
    let json = probe(&["--probe-mcp", "--json"]);
    assert!(!ran("theirs"), "{json}");
    assert!(json.contains("skipped: project server"), "{json}");

    // Approval authorizes that project server and nothing else
    let report = probe(&["--approve-mcp", "theirs"]);
    assert!(ran("theirs") && !ran("mine") && !ran("twice"), "{report}");
    assert!(report.contains("partial"), "{report}");
    let json = probe(&["--approve-mcp=theirs", "--json"]);
    assert!(!ran("mine"), "{json}");
    assert!(json.contains("\"mcp_unmeasured_servers\": "), "{json}");
    let report = probe(&["--probe-mcp", "--approve-mcp", "theirs"]);
    assert!(ran("theirs") && ran("mine") && !ran("twice"), "{report}");

    // A name that does not pick exactly one project server stops before any start
    for (names, reason) in [
        (&["missing"][..], "no project server"),
        (&["mine"], "no project server"),
        (&["twice"], "defined 2 times"),
        (&["theirs", "missing"], "no project server"),
        (&["theirs", "twice"], "defined 2 times"),
    ] {
        for broad in [false, true] {
            for name in ["mine", "theirs", "twice"] {
                let _ = fs::remove_file(dir.join(format!("{name}.ran")));
            }
            let mut command = trm_command();
            command.args(["audit", "--context"]);
            if broad {
                command.arg("--probe-mcp");
            }
            for name in names {
                command.args(["--approve-mcp", name]);
            }
            let out = command
                .env("TRM_HOME", &home)
                .current_dir(&repo)
                .output()
                .unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{names:?}");
            assert!(err.contains(reason), "{names:?}: {err}");
            assert!(
                !ran("mine") && !ran("theirs") && !ran("twice"),
                "{names:?} broad={broad} started a server"
            );
        }
    }
    // Listing alone starts nothing
    probe(&[]);
    assert!(!ran("mine") && !ran("theirs"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_user_mcp_config_is_not_also_a_project_config_outside_git() {
    let dir = temp_dir("mcp_home_cwd");
    fs::create_dir_all(dir.join(".cursor")).unwrap();
    fs::write(
        dir.join(".cursor/mcp.json"),
        r#"{"mcpServers":{"solo":{"command":"/bin/true"}}}"#,
    )
    .unwrap();
    // Run from the home folder itself, which is no git repository
    let out = trm_command()
        .args(["audit", "--context"])
        .env("TRM_HOME", &dir)
        .current_dir(&dir)
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&out.stdout);
    assert!(report.contains("MCP servers (1 configured)"), "{report}");
    assert!(!report.contains("repo         solo"), "{report}");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn mcp_probe_stops_processes_a_wrapper_started() {
    let dir = temp_dir("mcp_wrapper");
    let home = dir.join("home");
    fs::create_dir_all(home.join(".gemini/config")).unwrap();
    // Like npx or uvx: the real server is a child of the command that was started
    let pid_file = dir.join("server.pid");
    fs::write(
        home.join(".gemini/config/mcp_config.json"),
        format!(
            r#"{{"mcpServers":{{"wrapped":{{"command":"/bin/sh","args":["-c","sleep 30 & echo $! > {}; wait"]}}}}}}"#,
            pid_file.display()
        ),
    )
    .unwrap();
    let out = trm_command()
        .args(["audit", "--context", "--probe-mcp"])
        .env("TRM_HOME", &home)
        .current_dir(&home)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pid = fs::read_to_string(&pid_file).unwrap().trim().to_string();
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", &pid])
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    // The group is killed before the probe returns; allow the kernel a moment
    let gone = (0..20).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        !alive()
    });
    if !gone {
        let _ = std::process::Command::new("kill").arg(&pid).status();
    }
    assert!(gone, "server process {pid} outlived the probe");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn partial_mcp_figures_say_why_each_server_was_not_measured() {
    let dir = temp_dir("mcp_reasons");
    let home = dir.join("home");
    let repo = dir.join("repo");
    fs::create_dir_all(home.join(".gemini/config")).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();
    let answers =
        r#"read a; read b; read c; echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}'"#;
    let script = format!("\"{}\"", answers.replace('"', "\\\""));
    let works = format!(r#""works":{{"command":"/bin/sh","args":["-c",{script}]}}"#);
    fs::write(
        home.join(".gemini/config/mcp_config.json"),
        format!(
            r#"{{"mcpServers":{{{works},"broken":{{"command":"/no/such/server"}},"far":{{"url":"https://example.invalid/mcp"}}}}}}"#
        ),
    )
    .unwrap();
    fs::write(
        repo.join(".mcp.json"),
        r#"{"mcpServers":{"theirs":{"command":"/bin/true"}}}"#,
    )
    .unwrap();
    let audit = |extra: &[&str]| {
        let out = trm_command()
            .args(["audit", "--context"])
            .args(extra)
            .env("TRM_HOME", &home)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let counts = |json: &str, expected: [usize; 4]| {
        for (name, count) in ["unmeasured", "not_started", "remote", "failed"]
            .iter()
            .zip(expected)
        {
            let field = format!("\"mcp_{name}_servers\": {count},");
            assert!(json.contains(&field), "{field}\n{json}");
        }
    };

    let report = audit(&["--probe-mcp"]);
    assert!(
        report.contains(
            "partial: 3 of 4 servers were not measured (1 not started, 1 remote, 1 failed)."
        ),
        "{report}"
    );
    counts(&audit(&["--probe-mcp", "--json"]), [3, 1, 1, 1]);
    // Only the approved server runs; reasons that do not apply are left out
    let report = audit(&["--approve-mcp", "theirs"]);
    assert!(
        report.contains(
            "partial: 4 of 4 servers were not measured (2 not started, 1 remote, 1 failed)."
        ),
        "{report}"
    );
    counts(&audit(&["--json"]), [4, 3, 1, 0]);
    fs::remove_file(repo.join(".mcp.json")).unwrap();
    fs::write(
        home.join(".gemini/config/mcp_config.json"),
        r#"{"mcpServers":{"far":{"url":"https://example.invalid/mcp"}}}"#,
    )
    .unwrap();
    let report = audit(&["--probe-mcp"]);
    assert!(report.contains("measured (1 remote)."), "{report}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn context_audit_flags_repeated_rules_and_keeps_skill_bodies_out_of_startup_totals() {
    let dir = temp_dir("context_findings");
    let home = dir.join("home");
    let repo = dir.join("repo");
    let skill_dir = home.join(".codex/skills/example");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();

    let repeated = "private-fixture-marker: use the documented commands and check their output before completing the task. ".repeat(3);
    fs::write(
        home.join(".codex/AGENTS.md"),
        format!(
            "# Global heading\n\n{repeated}\n\n{}",
            "Extra startup detail. ".repeat(250)
        ),
    )
    .unwrap();
    fs::write(
        repo.join("AGENTS.md"),
        format!("# Repo heading\n\n{}\n", repeated.replace(". ", ".\n")),
    )
    .unwrap();
    fs::write(repo.join("CLAUDE.md"), &repeated).unwrap();

    let skill = skill_dir.join("SKILL.md");
    let metadata = "---\r\nname: example\r\ndescription: Example skill.\r\n---\r\n";
    fs::write(&skill, metadata).unwrap();
    let audit = |extra: &[&str]| {
        let out = trm_command()
            .current_dir(&repo)
            .env("TRM_HOME", &home)
            .args(["audit", "--context", "--agent", "codex"])
            .args(extra)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let before = audit(&["--json"]);
    assert!(before.contains(r#""heavy_skill_bodies": []"#));
    fs::write(
        &skill,
        format!("{metadata}{}", "private-skill-body ".repeat(600)),
    )
    .unwrap();
    let after = audit(&["--json"]);
    assert_eq!(
        before.lines().nth(1),
        after.lines().nth(1),
        "startup total changed"
    );
    assert!(after.contains(r#""large_rule_files": [{"path":"#));
    assert_eq!(after.matches(r#""shared_tokens_est":"#).count(), 1);
    assert!(after.contains(r#""global_line": 3"#) && after.contains(r#""repo_line": 3"#));
    assert!(after.contains(r#""heavy_skill_bodies": [{"name": "example""#));
    assert!(!after.contains("private-fixture-marker") && !after.contains("private-skill-body"));
    let text = audit(&[]);
    for heading in [
        "Large always-on rule files",
        "Repeated global and repo rule blocks",
        "Large skill bodies (loaded on demand)",
    ] {
        assert!(text.contains(heading), "{text}");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_context_offline_and_export_anon() {
    let dir = temp_dir("context_anon");
    let log = dir.join("events.jsonl");
    let claude_dir = dir.join(".claude");
    let skill_dir = dir.join(".agents").join("skills").join("sample");
    let gemini_cfg = dir.join(".gemini").join("config");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::create_dir_all(&skill_dir).unwrap();
    fs::create_dir_all(&gemini_cfg).unwrap();

    fs::write(
        claude_dir.join("CLAUDE.md"),
        "# Always on instructions\nLine 2\n",
    )
    .unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: sample\ndescription: Test skill metadata.\n---\nBody\n",
    )
    .unwrap();
    fs::write(
        gemini_cfg.join("mcp_config.json"),
        r#"{"mcpServers":{"demo":{"command":"echo","args":["hi"]}}}"#,
    )
    .unwrap();

    let ctx_out = trm_command()
        .env("TRM_HOME", &dir)
        .args(["audit", "--context"])
        .output()
        .unwrap();
    assert!(ctx_out.status.success());
    let ctx_str = String::from_utf8(ctx_out.stdout).unwrap();
    assert!(ctx_str.contains("trm audit --context"), "got: {ctx_str}");
    assert!(ctx_str.contains("CLAUDE.md"), "got: {ctx_str}");
    assert!(ctx_str.contains("sample"), "got: {ctx_str}");
    assert!(ctx_str.contains("demo"), "got: {ctx_str}");

    // Populate a large passthrough event so export --anon hashes the file path
    let secret_file = dir.join("secret-repo").join("payroll.md");
    fs::create_dir_all(secret_file.parent().unwrap()).unwrap();
    let big_md = "Prose line with enough bytes to exceed 300 tokens in telemetry.\n".repeat(40);
    fs::write(&secret_file, &big_md).unwrap();

    let r = telemetry_command(&log)
        .args(["read", secret_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(r.status.success());

    let exp = telemetry_command(&log)
        .args(["export", "--since", "all", "--anon"])
        .output()
        .unwrap();
    assert!(exp.status.success());
    let exp_str = String::from_utf8(exp.stdout).unwrap();
    assert!(exp_str.contains("\"anonymized\": true"), "got: {exp_str}");
    assert!(!exp_str.contains("payroll"), "leaked filename: {exp_str}");
    assert!(exp_str.contains(".md\""), "lost extension: {exp_str}");

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn context_audit_never_prints_control_characters_from_project_files() {
    let dir = temp_dir("context_controls");
    let home = dir.join("home");
    let repo = dir.join("repo\u{1b}[8m");
    let evil = "\u{1b}[2K\u{1b}]0;pwned\u{7}\u{9b}2J";
    let skill = repo.join(".agents/skills/sk");
    let plugin = home.join(format!(".gemini/config/plugins/plug{evil}"));
    for folder in [
        &skill,
        &plugin,
        &repo.join(".git"),
        &repo.join(".cursor/rules"),
    ] {
        fs::create_dir_all(folder).unwrap();
    }
    fs::write(
        skill.join("SKILL.md"),
        format!("---\nname: sk{evil}\n---\n{}", "body text ".repeat(1000)),
    )
    .unwrap();
    fs::write(plugin.join("plugin.json"), r#"{"disabled":true}"#).unwrap();
    fs::write(
        repo.join(format!(".cursor/rules/rule{evil}.mdc")),
        "Always use the documented commands. ".repeat(300),
    )
    .unwrap();
    // JSON escapes reach trm as real control characters
    let escaped = r"\u001b[2K\u001b]0;pwned\u0007\u009b2J";
    fs::write(
        repo.join(".mcp.json"),
        format!(
            r#"{{"mcpServers":{{"srv{escaped}":{{"command":"sh{escaped}\nMCP servers (0 configured):"}},"far":{{"url":"https://x{escaped}"}}}}}}"#
        ),
    )
    .unwrap();
    let audit = |extra: &[&str]| {
        let out = trm_command()
            .args(["audit", "--context", "--all"])
            .args(extra)
            .env("TRM_HOME", &home)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };
    for extra in [&[][..], &["--probe-mcp"], &["--json"]] {
        let report = audit(extra);
        // JSON must escape only the ASCII ones
        let json = extra.contains(&"--json");
        let bad = report
            .chars()
            .find(|c| c.is_control() && *c != '\n' && (c.is_ascii() || !json));
        assert_eq!(bad, None, "{extra:?}: {report:?}");
        assert_eq!(
            report.matches("\nMCP servers (").count(),
            usize::from(!json),
            "{extra:?}: {report}"
        );
        for name in ["sk", "plug", "rule", "srv"] {
            assert!(
                report.contains(&format!(r"{name}\u")),
                "{extra:?} {name}: {report}"
            );
        }
    }
    let _ = fs::remove_dir_all(&dir);
}
