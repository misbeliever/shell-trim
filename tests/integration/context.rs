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

/// The value of a numeric field in a line of the `--json` report.
fn json_number(line: &str, field: &str) -> usize {
    let start = line.find(&format!("\"{field}\": ")).unwrap() + field.len() + 4;
    let digits: String = line[start..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().unwrap()
}

/// The rules, skills and MCP tokens in one agent's row, and the row itself.
fn agent_row(json: &str, agent: &str) -> ([usize; 3], String) {
    let rows = json.split("\"by_agent\": [").nth(1).unwrap();
    let rows = rows.split("\n  ],").next().unwrap();
    let row = rows
        .lines()
        .find(|line| line.contains(&format!("\"agent\": \"{agent}\"")))
        .unwrap_or_else(|| panic!("no row for {agent}: {json}"));
    (
        ["rules_tokens_est", "skills_tokens_est", "mcp_tokens_est"]
            .map(|field| json_number(row, field)),
        row.trim_end_matches(',').to_string(),
    )
}

#[cfg(unix)]
#[test]
fn each_agent_is_charged_only_for_the_project_files_it_reads() {
    const AGENTS: [&str; 6] = ["agy", "claude", "codex", "copilot", "cursor", "pi"];
    let dir = temp_dir("context_readers");
    let home = dir.join("home");
    let repo = dir.join("repo");
    for folder in [".gemini", ".claude", ".codex", ".copilot", ".cursor", ".pi"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    let write = |path: std::path::PathBuf, text: String| {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    fs::create_dir_all(repo.join(".git")).unwrap();
    let audit = |extra: &[&str]| {
        let out = trm_command()
            .args(["audit", "--context", "--json"])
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
    // Each agent, in the order of AGENTS, is charged for exactly the files it reads
    let check = |expected: [&[&str]; 6], files: &[&str], column: usize| {
        let all = audit(&[]);
        let tokens = |name: &str| {
            let line = all
                .lines()
                .find(|l| l.contains(name) && l.contains("\"bytes\""))
                .unwrap_or_else(|| panic!("{name} not listed: {all}"));
            json_number(line, "tokens_est")
        };
        for (agent, reads) in AGENTS.iter().zip(expected) {
            let (row, line) = agent_row(&all, agent);
            let charged: Vec<_> = files.iter().map(|f| (f, tokens(f))).collect();
            let sum: usize = reads.iter().map(|f| tokens(f)).sum();
            assert_eq!(row[column], sum, "{agent} reads {reads:?} of {charged:?}");
            // The view of one agent agrees with its row in the full table
            let own = audit(&["--agent", agent]);
            assert_eq!(agent_row(&own, agent).1, line, "{own}");
        }
    };

    let rules = [
        "/AGENTS.md",
        "/CLAUDE.md",
        "/GEMINI.md",
        "style.mdc",
        "/rules/team.md",
    ];
    write(repo.join("AGENTS.md"), "a ".repeat(1000));
    write(repo.join("CLAUDE.md"), "c ".repeat(2000));
    write(repo.join("GEMINI.md"), "g ".repeat(4000));
    write(repo.join(".cursor/rules/style.mdc"), "m ".repeat(8000));
    write(
        repo.join(".agents/rules/team.md"),
        format!("---\ntrigger: always_on\n---\n{}", "t ".repeat(16000)),
    );
    let [agents, claude, gemini, mdc, team] = rules;
    check(
        [
            &[agents, gemini, team],
            &[claude],
            &[agents],
            &[agents, claude, gemini],
            &[agents, claude, mdc],
            &[agents],
        ],
        &rules,
        0,
    );

    let skill = |name: &str, len: usize| {
        format!(
            "---\nname: {name}\ndescription: {}\n---\n",
            "d ".repeat(len)
        )
    };
    write(
        repo.join(".agents/skills/s/SKILL.md"),
        skill("shared-skill", 100),
    );
    write(
        repo.join(".github/skills/h/SKILL.md"),
        skill("github-skill", 300),
    );
    write(
        home.join(".agents/skills/u/SKILL.md"),
        skill("user-skill", 900),
    );
    let (shared, github, user) = ("shared-skill", "github-skill", "user-skill");
    check(
        [
            &[shared, user],
            &[],
            &[shared, user],
            &[shared, user, github],
            &[shared, user],
            &[shared, user],
        ],
        &[shared, github, user],
        1,
    );

    // One file under two names counts once for whoever reads either name
    fs::remove_file(repo.join("CLAUDE.md")).unwrap();
    std::os::unix::fs::symlink("AGENTS.md", repo.join("CLAUDE.md")).unwrap();
    check(
        [
            &[agents, gemini, team],
            &[agents],
            &[agents],
            &[agents, gemini],
            &[agents, mdc],
            &[agents],
        ],
        &[agents, gemini, mdc, team],
        0,
    );
    // Claude Code reads AGENTS.md when the project has no CLAUDE.md; Pi the reverse
    fs::remove_file(repo.join("CLAUDE.md")).unwrap();
    assert!(agent_row(&audit(&[]), "claude").0[0] > 0);
    fs::rename(repo.join("AGENTS.md"), repo.join("CLAUDE.md")).unwrap();
    let json = audit(&[]);
    assert!(agent_row(&json, "pi").0[0] > 0, "{json}");
    assert_eq!(agent_row(&json, "codex").0[0], 0, "{json}");

    // Each measured project server is charged to the agents that start it
    let server = |name: &str, description: usize| {
        let reply = format!(
            r#"read a; read b; read c; echo '{{"jsonrpc":"2.0","id":2,"result":{{"tools":[{{"name":"t","description":"{}"}}]}}}}'"#,
            "x".repeat(description)
        );
        format!(
            r#"{{"mcpServers":{{"{name}":{{"command":"/bin/sh","args":["-c","{}"]}}}}}}"#,
            reply.replace('"', "\\\"")
        )
    };
    write(repo.join(".mcp.json"), server("general", 400));
    write(repo.join(".cursor/mcp.json"), server("cursor-only", 4000));
    let all = audit(&["--approve-mcp", "general", "--approve-mcp", "cursor-only"]);
    let measured = |name: &str| {
        let line = all
            .lines()
            .find(|l| l.contains(&format!("\"name\": \"{name}\"")))
            .unwrap();
        json_number(line, "schema_tokens_est")
    };
    let (general, cursor) = (measured("general"), measured("cursor-only"));
    assert!(general > 0 && cursor > general, "{all}");
    let charged = AGENTS.map(|agent| agent_row(&all, agent).0[2]);
    assert_eq!(charged, [0, general, 0, general, cursor, 0], "{all}");
    for (agent, name) in [("claude", "general"), ("cursor", "cursor-only")] {
        let own = audit(&["--agent", agent, "--approve-mcp", name]);
        assert_eq!(agent_row(&own, agent), agent_row(&all, agent), "{own}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn instructions_shared_by_two_agents_count_for_both() {
    let dir = temp_dir("context_shared_home");
    let home = dir.join("home");
    for folder in [".codex", ".claude"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    fs::create_dir_all(dir.join("repo/.git")).unwrap();
    fs::write(home.join(".codex/AGENTS.md"), "shared rule ".repeat(100)).unwrap();
    std::os::unix::fs::symlink("../.codex/AGENTS.md", home.join(".claude/CLAUDE.md")).unwrap();
    let audit = |extra: &[&str]| {
        let out = trm_command()
            .args(["audit", "--context", "--json"])
            .args(extra)
            .env("TRM_HOME", &home)
            .current_dir(dir.join("repo"))
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let all = audit(&[]);
    let codex = agent_row(&all, "codex").0[0];
    assert!(codex > 0, "{all}");
    assert_eq!(agent_row(&all, "claude").0[0], codex, "{all}");
    assert_eq!(all.matches("\"has_trm\"").count(), 1, "{all}");
    let own = audit(&["--agent", "claude"]);
    assert_eq!(agent_row(&own, "claude"), agent_row(&all, "claude"));
    assert!(own.contains(".claude/CLAUDE.md"), "{own}");
    let _ = fs::remove_dir_all(&dir);
}

fn put(path: std::path::PathBuf, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// The `--json` context report for `cwd`.
fn context_json(home: &std::path::Path, cwd: &std::path::Path, extra: &[&str]) -> String {
    let out = trm_command()
        .args(["audit", "--context", "--json"])
        .args(extra)
        .env("TRM_HOME", home)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The rules (0) or skills (1) an agent is charged for, which `--agent` must agree with.
fn charged(home: &std::path::Path, cwd: &std::path::Path, agent: &str, column: usize) -> usize {
    let all = agent_row(&context_json(home, cwd, &[]), agent);
    let own = context_json(home, cwd, &["--agent", agent]);
    assert_eq!(agent_row(&own, agent), all, "{own}");
    all.0[column]
}

#[test]
fn claude_is_charged_for_the_instructions_that_replace_agents_md() {
    let dir = temp_dir("context_claude_files");
    let (home, top) = (dir.join("home"), dir.join("top"));
    let repo = top.join("repo");
    for folder in [".claude", ".copilot", ".cursor", ".pi"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    fs::create_dir_all(repo.join(".git")).unwrap();
    let rules = |agent: &str| charged(&home, &repo, agent, 0);
    let tokens = |bytes: usize| {
        put(dir.join("size/.git/x"), "");
        put(dir.join("size/AGENTS.md"), &"a".repeat(bytes));
        charged(&home, &dir.join("size"), "cursor", 0)
    };
    let (agents, small, large) = (tokens(7000), tokens(700), tokens(2100));

    put(repo.join("AGENTS.md"), &"a".repeat(7000));
    assert_eq!(rules("claude"), agents);
    // Each file that switches AGENTS.md off is itself listed and charged
    for (file, copilot) in [(".claude/CLAUDE.md", small), ("CLAUDE.local.md", 0)] {
        put(repo.join(file), &"d".repeat(700));
        assert_eq!(rules("claude"), small, "{file}");
        assert_eq!(rules("copilot"), agents + copilot, "{file}");
        assert_eq!(rules("cursor"), agents, "{file}");
        fs::remove_file(repo.join(file)).unwrap();
    }
    // Claude Code and Pi also read the folders above the repository
    put(top.join("CLAUDE.md"), &"u".repeat(2100));
    assert_eq!(rules("claude"), large);
    assert_eq!(rules("pi"), agents + large);
    assert_eq!(rules("copilot"), agents);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn claude_is_charged_for_an_agents_md_its_instructions_import() {
    let dir = temp_dir("context_imports");
    let (home, repo) = (dir.join("home"), dir.join("repo"));
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();
    put(repo.join("AGENTS.md"), &"a ".repeat(4000));
    // Which of these load was checked with `/context` in Claude Code 2.1.358
    for (file, text, imported) in [
        ("CLAUDE.md", "@AGENTS.md\n", true),
        ("CLAUDE.md", "See @./AGENTS.md, then\n", true),
        ("CLAUDE.md", "- **@AGENTS.md**\n", true),
        ("CLAUDE.md", "| a |\n|---|\n| @AGENTS.md#style |\n", true),
        ("CLAUDE.md", "a stray ` tick\n\n@AGENTS.md\n", true),
        ("CLAUDE.md", "- item\n\t@AGENTS.md\n", true),
        (".claude/CLAUDE.md", "@../AGENTS.md\n", true),
        ("CLAUDE.local.md", "@AGENTS.md\n", true),
        ("CLAUDE.md", "Read @AGENTS.md\\\nand obey\n", true),
        ("CLAUDE.md", "Read @AGENTS.md.\\\nand obey\n", true),
        ("CLAUDE.md", "@AGENTS.md\\ \nand obey\n", true),
        ("CLAUDE.md", "@AGENTS.md/\n", true),
        ("CLAUDE.md", "@AGENTS.md}.\n", true),
        ("CLAUDE.md", "@docs/../AGENTS.md\n", true),
        ("CLAUDE.md", "@AGENTS.md/.\n", false),
        (".claude/CLAUDE.md", "@AGENTS.md\n", false),
        ("CLAUDE.md", "Read AGENTS.md\n", false),
        ("CLAUDE.md", "mail@AGENTS.md (@AGENTS.md)\n", false),
        ("CLAUDE.md", "use `@AGENTS.md` here\n", false),
        ("CLAUDE.md", "``a ` @AGENTS.md``\n", false),
        ("CLAUDE.md", "`split\n@AGENTS.md`\n", false),
        ("CLAUDE.md", "```\n@AGENTS.md\n```\n", false),
        ("CLAUDE.md", "- ~~~\n  @AGENTS.md\n  ~~~\n", false),
        ("CLAUDE.md", "text\n\n    @AGENTS.md\n", false),
        ("CLAUDE.md", "text\n<!-- open\n@AGENTS.md\n-->\n", false),
        ("CLAUDE.md", "---\nnote: @AGENTS.md\n---\ntext\n", false),
    ] {
        put(repo.join(file), text);
        let rules = charged(&home, &repo, "claude", 0);
        assert_eq!(rules > 1000, imported, "{file}: {text:?} gives {rules}");
        fs::remove_file(repo.join(file)).unwrap();
    }
    // Imports are followed for four files, and a loop ends
    put(repo.join("CLAUDE.md"), "@my\\ docs/1.md\n");
    put(repo.join("my docs/1.md"), "@2.md @1.md\n");
    put(repo.join("my docs/2.md"), "@3.md @1.md\n");
    put(repo.join("my docs/3.md"), "@../AGENTS.md\n");
    assert!(charged(&home, &repo, "claude", 0) > 1000);
    put(repo.join("my docs/3.md"), "@4.md\n");
    put(repo.join("my docs/4.md"), "@../AGENTS.md\n");
    assert!(charged(&home, &repo, "claude", 0) < 1000);
    // Only files with an extension that Claude Code takes for text are read
    for (name, loaded) in [
        ("notes.txt", true),
        ("NOTES.MD", true),
        ("notes", true),
        ("style.mdc", false),
        ("style.mdx", false),
        ("style.markdown", false),
        ("notes.unknown", false),
    ] {
        put(repo.join("CLAUDE.md"), &format!("@docs/{name}\n"));
        put(repo.join("docs").join(name), "@../AGENTS.md\n");
        let rules = charged(&home, &repo, "claude", 0);
        assert_eq!(rules > 1000, loaded, "{name} gives {rules}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// Claude Code 2.1.358 loads such a file, and follows its imports.
#[test]
fn claude_is_charged_for_instructions_that_are_not_utf8() {
    let dir = temp_dir("context_encoding");
    let (home, repo) = (dir.join("home"), dir.join("repo"));
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();
    put(repo.join("AGENTS.md"), &"a ".repeat(4000));
    let latin1 = |text: &str| [b"R\xe9gles\n\n", text.as_bytes()].concat();
    let long = "b ".repeat(2000);
    let utf16 = long.encode_utf16().flat_map(u16::to_le_bytes);
    let utf16 = [vec![0xff, 0xfe], utf16.collect()].concat();
    let files = |text: &[u8]| {
        fs::write(repo.join("CLAUDE.md"), text).unwrap();
        charged(&home, &repo, "claude", 0);
        let json = context_json(&home, &repo, &["--agent", "claude"]);
        ["/CLAUDE.md\"", "/AGENTS.md\""].map(|name| json.contains(name))
    };
    assert_eq!(files(&latin1("@AGENTS.md\n")), [true, true]);
    assert_eq!(files(&latin1("text\n")), [true, false]);
    assert_eq!(files(&utf16), [true, false]);
    // The size is that of the file, not of its replacement characters
    let json = context_json(&home, &repo, &[]);
    let line = json.lines().find(|l| l.contains("/CLAUDE.md\"")).unwrap();
    assert_eq!(json_number(line, "bytes"), utf16.len());
    // Codex reads such an override in its home folder instead of AGENTS.md
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(home.join(".codex/AGENTS.override.md"), latin1("text\n")).unwrap();
    put(home.join(".codex/AGENTS.md"), "text\n");
    let json = context_json(&home, &repo, &["--agent", "codex"]);
    assert!(json.contains(".codex/AGENTS.override.md\""), "{json}");
    // An imported rule can be in such an encoding too
    fs::create_dir_all(repo.join(".agents/rules")).unwrap();
    fs::write(repo.join(".agents/rules/style.md"), latin1("text\n")).unwrap();
    fs::write(repo.join("CLAUDE.md"), "@.agents/rules/style.md\n").unwrap();
    let json = context_json(&home, &repo, &["--agent", "claude"]);
    assert!(json.contains("/style.md\""), "{json}");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn your_own_claude_md_is_not_a_project_file_behind_a_linked_home() {
    let dir = fs::canonicalize(temp_dir("context_linked_home")).unwrap();
    let home = dir.join("home");
    put(home.join(".claude/CLAUDE.md"), "own words\n");
    fs::create_dir_all(home.join("proj/.git")).unwrap();
    put(home.join("proj/AGENTS.md"), &"a ".repeat(4000));
    std::os::unix::fs::symlink("home", dir.join("link")).unwrap();
    let real = charged(&home, &home.join("proj"), "claude", 0);
    assert!(real > 1000, "{real}");
    let linked = charged(&dir.join("link"), &home.join("proj"), "claude", 0);
    assert_eq!(linked, real);
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_skill_name_hides_another_only_for_agents_that_read_both() {
    let dir = temp_dir("context_skill_names");
    let (home, repo) = (dir.join("home"), dir.join("repo"));
    for folder in [".gemini", ".claude", ".codex", ".copilot", ".cursor", ".pi"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    fs::create_dir_all(repo.join(".git")).unwrap();
    let skill = |words: usize| {
        format!(
            "---\nname: deploy\ndescription: {}\n---\n",
            "d ".repeat(words)
        )
    };
    let (short, long) = (skill(1), skill(400));
    let skills = |cwd: &std::path::Path| {
        ["agy", "codex", "cursor", "pi", "copilot", "claude"]
            .map(|agent| charged(&home, cwd, agent, 1))
    };

    put(repo.join("sub/.github/skills/deploy/SKILL.md"), &short);
    put(repo.join(".agents/skills/deploy/SKILL.md"), &long);
    let row = skills(&repo.join("sub"));
    let (big, small) = (row[0], row[4]);
    assert!(big > 100 && small > 0 && small < 20, "{row:?}");
    assert_eq!(row, [big, big, big, big, small, 0]);
    let json = context_json(&home, &repo.join("sub"), &[]);
    assert!(json.contains("\"skills_count\": 2"), "{json}");
    // Both views name the same readers
    for agent in ["codex", "copilot"] {
        let own = context_json(&home, &repo.join("sub"), &["--agent", agent]);
        let line = own.lines().find(|l| l.contains("\"name\": \"deploy\""));
        assert!(
            json.contains(line.unwrap().trim_end_matches(',')),
            "{own}\n{json}"
        );
    }

    // A skill linked into a home folder is also the copilot-only one of the project
    put(repo.join(".agents/skills/deploy/SKILL.md"), &short);
    put(repo.join(".github/skills/deploy/SKILL.md"), &long);
    fs::create_dir_all(home.join(".claude/skills/deploy")).unwrap();
    std::os::unix::fs::symlink(
        repo.join(".github/skills/deploy/SKILL.md"),
        home.join(".claude/skills/deploy/SKILL.md"),
    )
    .unwrap();
    // Copilot CLI looks in .github/skills first
    assert_eq!(skills(&repo), [small, small, big, small, big, big]);

    // One that every reader has from an earlier folder is not listed in any view
    let own = dir.join("own/.git");
    fs::create_dir_all(&own).unwrap();
    put(home.join(".agents/skills/deploy/SKILL.md"), &long);
    put(home.join(".codex/skills/deploy/SKILL.md"), &short);
    for (view, count) in [
        (&["--agent", "codex"][..], 1),
        (&["--agent", "agents"], 1),
        (&[], 2),
    ] {
        let json = context_json(&home, own.parent().unwrap(), view);
        let field = format!("\"skills_count\": {count},");
        assert!(json.contains(&field), "{view:?}: {json}");
        assert!(!json.contains("\"source\": \"~/.codex\""), "{json}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_override_replaces_agents_md_in_the_home_folders_too() {
    let dir = temp_dir("context_override");
    let (home, repo) = (dir.join("home"), dir.join("repo"));
    fs::create_dir_all(repo.join(".git")).unwrap();
    for folder in [".codex", ".pi/agent"] {
        put(home.join(folder).join("AGENTS.md"), &"base ".repeat(100));
    }
    let rules = |agent: &str| charged(&home, &repo, agent, 0);
    let base = rules("codex");
    assert!(base > 0 && rules("pi") == base);
    for folder in [".codex", ".pi/agent"] {
        put(
            home.join(folder).join("AGENTS.override.md"),
            &"over ".repeat(1000),
        );
    }
    for agent in ["codex", "pi"] {
        assert!(rules(agent) > base * 9, "{agent}: {}", rules(agent));
    }
    let json = context_json(&home, &repo, &[]);
    assert_eq!(json.matches("AGENTS.override.md\", \"bytes\"").count(), 2);
    assert!(!json.contains("AGENTS.md\", \"bytes\""), "{json}");
    // Codex skips an empty one in its home folder; Pi takes it
    for folder in [".codex", ".pi/agent"] {
        put(home.join(folder).join("AGENTS.override.md"), " \n");
    }
    assert_eq!(rules("codex"), base);
    assert!(rules("pi") < base);
    // In a project, codex-cli 0.180.0 reads neither file when the override is empty
    // (`codex debug prompt-input`), although its documentation says it skips empty files
    put(repo.join("AGENTS.md"), &"project ".repeat(500));
    assert!(rules("codex") > base * 2);
    put(repo.join("AGENTS.override.md"), "");
    assert_eq!(rules("codex"), base);
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn agy_is_charged_only_for_rules_that_are_always_on() {
    let dir = temp_dir("context_agy_rules");
    let (home, repo) = (dir.join("home"), dir.join("repo"));
    fs::create_dir_all(home.join(".gemini")).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();
    let body = "rule ".repeat(200);
    for (text, always) in [
        (format!("---\ntrigger: always_on\n---\n{body}"), true),
        (
            format!("---\ntrigger: \"always_on\" # all\n---\n{body}"),
            true,
        ),
        (format!("---\ntrigger: manual\n---\n{body}"), false),
        (
            format!("---\ntrigger: glob\nglobs: \"*.rs\"\n---\n{body}"),
            false,
        ),
        (format!("---\ntrigger: model_decision\n---\n{body}"), false),
        (format!("---\ntrigger: alwaysOn\n---\n{body}"), false),
        (format!("---\ndescription: d\n---\n{body}"), false),
        (body.clone(), false),
    ] {
        put(repo.join(".agents/rules/team.md"), &text);
        let rules = charged(&home, &repo, "agy", 0);
        assert_eq!(rules > 0, always, "{:?}", &text[..40]);
    }
    // Nor does a link there make agy a reader of a file it discards
    put(repo.join("CLAUDE.md"), &body);
    fs::remove_file(repo.join(".agents/rules/team.md")).unwrap();
    std::os::unix::fs::symlink("../../CLAUDE.md", repo.join(".agents/rules/team.md")).unwrap();
    assert_eq!(charged(&home, &repo, "agy", 0), 0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_blank_claude_md_leaves_claude_with_agents_md() {
    let dir = temp_dir("context_blank");
    let (home, repo) = (dir.join("home"), dir.join("repo"));
    fs::create_dir_all(repo.join(".git")).unwrap();
    put(repo.join("AGENTS.md"), &"a ".repeat(4000));
    put(home.join(".claude/CLAUDE.md"), "<!-- mine -->\n");
    let agents = charged(&home, &repo, "claude", 0);
    // Which of these count as blank was checked with `/context` in Claude Code 2.1.358
    for (file, text, blank) in [
        ("CLAUDE.md", "", true),
        ("CLAUDE.md", " \n\u{a0}\n", true),
        ("CLAUDE.md", "\u{feff}", true),
        ("CLAUDE.md", "<!-- notes -->", true),
        (
            "CLAUDE.md",
            "<!-- a -->\n\n  <!-- b\n c --> <!-- @d.md -->\n",
            true,
        ),
        ("CLAUDE.md", "---\na: b\n---\n<!-- c -->\n", true),
        ("CLAUDE.md", "\u{feff}---\na: b\n---\n", true),
        (".claude/CLAUDE.md", "", true),
        (".claude/CLAUDE.md", "<!-- n -->", true),
        ("CLAUDE.local.md", "", true),
        ("CLAUDE.local.md", "<!-- n -->", true),
        ("CLAUDE.md", "<!-- open\ntext\n", false),
        ("CLAUDE.md", "<!-- a -->\nx", false),
        ("CLAUDE.md", "`<!-- a -->`", false),
        ("CLAUDE.md", "    <!-- a -->\n", false),
        ("CLAUDE.md", "\u{feff}<!-- a -->", false),
        ("CLAUDE.md", "<!-->\n", false),
    ] {
        put(repo.join(file), text);
        let rules = charged(&home, &repo, "claude", 0);
        assert_eq!(rules == agents, blank, "{file}: {text:?} gives {rules}");
        let json = context_json(&home, &repo, &["--agent", "claude"]);
        assert_eq!(json.matches("\"has_trm\"").count(), 1, "{json}");
        fs::remove_file(repo.join(file)).unwrap();
    }
    assert!(agents > 1000, "{agents}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_nested_worktree_does_not_count_the_main_checkout_too() {
    let dir = fs::canonicalize(temp_dir("context_worktree")).unwrap();
    let (home, main) = (dir.join("home"), dir.join("top/main"));
    for folder in [".claude", ".pi"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    fs::create_dir_all(&main).unwrap();
    let git = |cwd: &std::path::Path, args: &[&str]| {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(cwd)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {error}");
    };
    // The files an agent is charged for, without the folder of the test
    let files = |cwd: &std::path::Path, agent: &str| {
        charged(&home, cwd, agent, 0);
        let json = context_json(&home, cwd, &["--agent", agent]);
        let mut files: Vec<String> = json
            .lines()
            .filter(|l| l.contains("\"has_trm\""))
            .map(|l| l.split("\"path\": \"").nth(1).unwrap())
            .map(|l| l.split('"').next().unwrap())
            .map(|path| {
                path.trim_start_matches(&format!("{}/top/", dir.display()))
                    .into()
            })
            .collect();
        files.sort();
        files
    };
    git(&main, &["init", "-q"]);
    put(main.join("CLAUDE.md"), "main words");
    put(main.join(".claude/CLAUDE.md"), "more words");
    put(main.join("sub/file"), "");
    git(&main, &["add", "-A"]);
    git(&main, &["commit", "-q", "-m", "one"]);
    let tree = main.join(".claude/worktrees/x");
    git(&main, &["worktree", "add", "-q", ".claude/worktrees/x"]);
    git(&main, &["worktree", "add", "-q", "../beside"]);
    put(main.join("CLAUDE.local.md"), "local words");
    put(main.join(".claude/worktrees/CLAUDE.md"), "between");
    put(dir.join("top/CLAUDE.md"), "above");

    // Claude Code 2.1.358 lists these files with `/context`
    let own = [
        "main/.claude/worktrees/x/.claude/CLAUDE.md",
        "main/.claude/worktrees/x/CLAUDE.md",
    ];
    assert_eq!(
        files(&tree, "claude"),
        ["CLAUDE.md", own[0], own[1], "main/CLAUDE.local.md"]
    );
    assert_eq!(files(&tree.join("sub"), "claude").len(), 4);
    // Pi leaves out only the file of the same name at the top of the main checkout
    let above = "main/.claude/CLAUDE.md";
    let between = "main/.claude/worktrees/CLAUDE.md";
    assert_eq!(files(&tree, "pi"), ["CLAUDE.md", above, between, own[1]]);
    // The main checkout itself and a worktree beside it are read as before
    assert_eq!(files(&main, "claude").len(), 4);
    assert_eq!(files(&dir.join("top/beside"), "claude").len(), 3);

    // An instruction file only the main checkout has does not replace AGENTS.md
    fs::remove_file(dir.join("top/CLAUDE.md")).unwrap();
    fs::remove_file(main.join("CLAUDE.local.md")).unwrap();
    fs::remove_file(tree.join("CLAUDE.md")).unwrap();
    fs::remove_file(tree.join(".claude/CLAUDE.md")).unwrap();
    put(main.join("AGENTS.md"), "main agents");
    put(tree.join("AGENTS.md"), "tree agents");
    let agents = "main/.claude/worktrees/x/AGENTS.md";
    assert_eq!(files(&tree, "claude"), [agents]);
    assert_eq!(files(&tree, "pi"), [above, between, agents]);
    // Pi reads the main checkout's file when the worktree has none of that name
    fs::remove_file(tree.join("AGENTS.md")).unwrap();
    assert!(files(&tree, "claude").is_empty());
    assert_eq!(files(&tree, "pi"), [above, between, "main/AGENTS.md"]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn claude_is_charged_for_an_imported_rule_other_agents_do_not_load() {
    let dir = temp_dir("context_imported_rules");
    let (home, repo) = (dir.join("home"), dir.join("repo"));
    for folder in [".claude", ".gemini", ".cursor"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    fs::create_dir_all(repo.join(".git")).unwrap();
    for (file, text, reader) in [
        (".agents/rules/style.md", "", Some("agy")),
        (
            ".agents/rules/style.md",
            "---\ntrigger: manual\n---\n",
            Some("agy"),
        ),
        // Claude Code 2.1.358 does not follow an import of a `.mdc` file
        (
            ".cursor/rules/style.mdc",
            "---\nalwaysApply: false\n---\n@../../AGENTS.md\n",
            None,
        ),
    ] {
        put(repo.join(file), &format!("{text}{}", "a ".repeat(4000)));
        // Nobody loads it, so it is not listed
        fs::write(repo.join("CLAUDE.md"), "text\n").unwrap();
        assert!(!context_json(&home, &repo, &[]).contains(file), "{file}");
        fs::write(repo.join("CLAUDE.md"), format!("@{file}\n")).unwrap();
        put(repo.join("AGENTS.md"), &"b ".repeat(4000));
        let rules = charged(&home, &repo, "claude", 0);
        assert_eq!(rules > 1000, reader.is_some(), "{file} gives {rules}");
        let json = context_json(&home, &repo, &[]);
        let line = json.lines().find(|l| l.contains(file));
        if let Some(reader) = reader {
            let line = line.unwrap();
            assert!(line.contains("\"read_by\": [\"claude\"]"), "{line}");
            fs::remove_file(repo.join("AGENTS.md")).unwrap();
            assert!(charged(&home, &repo, reader, 0) < 1000, "{file}");
        } else {
            assert_eq!(line, None, "{file}");
        }
        fs::remove_file(repo.join(file)).unwrap();
    }
    let _ = fs::remove_dir_all(&dir);
}

/// A server that logs its arguments and `TOKEN`, a line each, and answers with one tool.
#[cfg(unix)]
fn mock_server(path: std::path::PathBuf) -> String {
    use std::os::unix::fs::PermissionsExt;
    put(
        path.clone(),
        r#"#!/bin/sh
{ printf '%s\n' "$@"; echo "TOKEN=$TOKEN"; pwd -P; } > "$0.log"
read a; read b; read c
echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"t1"}]}}'
"#,
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path.to_string_lossy().into_owned()
}

/// What a mock server logged, if it was started, and forgets it.
#[cfg(unix)]
fn mock_log(server: &str) -> Option<Vec<String>> {
    let log = format!("{server}.log");
    let text = fs::read_to_string(&log).ok()?;
    fs::remove_file(log).unwrap();
    Some(text.lines().map(str::to_string).collect())
}

/// The row of a server in the `--json` report.
fn server_row(json: &str, name: &str) -> String {
    let field = format!("\"name\": \"{name}\"");
    let servers = &json[json.find("\"mcp_servers\": [").unwrap()..];
    let row = servers.lines().find(|line| line.contains(&field));
    row.unwrap_or_else(|| panic!("no {name}: {json}"))
        .to_string()
}

#[cfg(unix)]
#[test]
fn mcp_probe_starts_codex_servers_as_codex_does() {
    let dir = temp_dir("mcp_codex");
    let [a, b, c, d] = ["a", "b", "c", "d"].map(|name| mock_server(dir.join(name)));
    let home = fs::canonicalize(&dir).unwrap();
    let home = home.to_string_lossy();
    put(
        dir.join(".codex/config.toml"),
        &format!(
            r##"model = "x" # a "comment"
[ mcp_servers . a ]
command = "{a}"
args = [
  "-y", # one [a]
  'C:\x',
  "http://x/#frag", "tab\t\u0041",
]
[mcp_servers.a.env]
TOKEN = "it's # secret"
command = "{b}"
[mcp_servers.a.tools.x]
enabled = false
[mcp_servers."b.c"]
command = "{b}"
args = ["DANGER"]
startup_timeout_sec = 20
[mcp_servers.off]
command = "{b}"
enabled = false
[mcp_servers]
c = {{ command = "{c}", args = ["${{HOME}}"], cwd = "{home}/.codex" }}
unknown = {{ command = "{d}", experimental_environment = "remote" }}
number = {{ command = "{d}", args = ["-p", 80] }}
"##
        ),
    );
    let json = context_json(&dir, &dir, &["--probe-mcp"]);
    let words = |words: &[&str]| Some(words.iter().map(|w| w.to_string()).collect::<Vec<_>>());
    assert_eq!(
        mock_log(&a),
        words(&[
            "-y",
            "C:\\x",
            "http://x/#frag",
            "tab\tA",
            "TOKEN=it's # secret",
            &home
        ]),
        "{json}"
    );
    assert_eq!(mock_log(&b), words(&["DANGER", "TOKEN=", &home]), "{json}");
    // Codex does not fill in variables
    let codex = format!("{home}/.codex");
    assert_eq!(
        mock_log(&c),
        words(&["${HOME}", "TOKEN=", &codex]),
        "{json}"
    );
    for name in ["a", "b.c", "c"] {
        let row = server_row(&json, name);
        assert!(
            row.contains("\"tools\": 1") && row.contains("\"ok "),
            "{row}"
        );
    }
    // One that is not understood is never started with the part that is
    assert_eq!(mock_log(&d), None, "{json}");
    for (name, why) in [
        ("unknown", "skipped: trm does not know its setting"),
        ("number", "skipped: its \\\"args\\\" is not text"),
    ] {
        let row = server_row(&json, name);
        assert!(
            row.contains(why) && row.contains("\"tools\": null"),
            "{row}"
        );
    }
    assert!(!json.contains("\"name\": \"off\""), "{json}");

    // Nor is any server of a file that cannot be read
    put(
        dir.join(".codex/config.toml"),
        &format!("[mcp_servers.a]\ncommand = \"{a}\"\nargs = [\"x\"\n"),
    );
    let json = context_json(&dir, &dir, &["--probe-mcp"]);
    assert_eq!(mock_log(&a), None, "{json}");
    let row = server_row(&json, "mcp_servers");
    assert!(
        row.contains("skipped: cannot read this file, line "),
        "{row}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn mcp_probe_starts_only_json_entries_it_understands() {
    let dir = temp_dir("mcp_json_entries");
    let server = mock_server(dir.join("s"));
    for (entry, why) in [
        (r#""args":["a",1]"#, "\\\"args\\\" is not text"),
        (r#""args":"a b""#, "\\\"args\\\" are not a list"),
        (r#""env":{"TOKEN":1}"#, "\\\"env\\\" is not text"),
        (r#""envFile":".env""#, "\\\"envFile\\\""),
        (r#""type":"http""#, "\\\"type\\\""),
        (r#""cwd":"x""#, "folder is a relative path"),
        (r#""env":{"TOKEN":"${T}"}"#, "uses variables"),
    ] {
        let config = format!(r#"{{"mcpServers":{{"s":{{"command":"{server}",{entry}}}}}}}"#);
        put(dir.join(".cursor/mcp.json"), &config);
        let row = server_row(&context_json(&dir, &dir, &["--probe-mcp"]), "s");
        assert!(row.contains("\"skipped: ") && row.contains(why), "{row}");
        assert_eq!(mock_log(&server), None, "{entry}");
    }
    let config = format!(
        r#"{{"mcpServers":{{"s":{{"type":"stdio","command":"{server}","args":["a b"],"env":{{"TOKEN":"t"}},"timeout":5}}}}}}"#
    );
    put(dir.join(".cursor/mcp.json"), &config);
    let json = context_json(&dir, &dir, &["--probe-mcp"]);
    let log = mock_log(&server).expect(&json);
    assert_eq!(log[..2], ["a b", "TOKEN=t"], "{json}");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn mcp_probe_fills_in_variables_as_claude_does() {
    let dir = temp_dir("mcp_variables");
    let (home, repo) = (dir.join("home"), dir.join("repo"));
    let server = mock_server(dir.join("tools/s"));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();
    put(
        repo.join(".mcp.json"),
        r#"{"mcpServers":{
"v":{"command":"${TRM_T_TOOLS}/s","args":["${TRM_T_NONE:-a:-b}","$TRM_T_TOOLS","x${TRM_T_EMPTY}y"],"env":{"TOKEN":"${TRM_T_KEY}"}},
"unset":{"command":"${TRM_T_TOOLS}/s","args":["${TRM_T_NONE}"]}}}"#,
    );
    let run = |extra: &[&str]| {
        let out = trm_command()
            .args(["audit", "--context"])
            .args(extra)
            .env("TRM_HOME", &home)
            .env("TRM_T_TOOLS", dir.join("tools"))
            .env("TRM_T_KEY", "k3y")
            .env("TRM_T_EMPTY", "")
            .env_remove("TRM_T_NONE")
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let json = run(&["--approve-mcp", "v", "--json"]);
    let log = mock_log(&server).expect(&json);
    assert_eq!(log[..4], ["a:-b", "$TRM_T_TOOLS", "xy", "TOKEN=k3y"]);
    let row = server_row(&json, "v");
    assert!(row.contains("\"tools\": 1"), "{row}");
    let row = server_row(&run(&["--approve-mcp", "unset", "--json"]), "unset");
    assert!(
        row.contains("skipped: ${TRM_T_NONE} is not set here"),
        "{row}"
    );
    assert_eq!(mock_log(&server), None);
    // The list shows what the file says, not what the variables hold
    let report = run(&["--probe-mcp"]);
    assert!(report.contains("${TRM_T_TOOLS}/s"), "{report}");
    assert!(!report.contains("k3y"), "{report}");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn mcp_probe_reads_every_page_of_tools() {
    let dir = temp_dir("mcp_pages");
    let config = |script: &str| {
        let script = script.replace('\\', "\\\\").replace('"', "\\\"");
        put(
            dir.join(".claude.json"),
            &format!(
                r#"{{"mcpServers":{{"s":{{"command":"/bin/sh","args":["-c","{script}"]}}}}}}"#
            ),
        );
    };
    let first = r#"read a; read b; read c; echo '{"id":2,"result":{"tools":[{"name":"t1"}],"nextCursor":"p \"2"}}'; read -r d; "#;
    let last = r#"case "$d" in *'"id":3'*'"cursor":"p \"2"'*) echo '{"id":3,"result":{"tools":[{"name":"t2"}]}}';; esac"#;
    config(&format!("{first}{last}"));
    let row = server_row(&context_json(&dir, &dir, &["--probe-mcp"]), "s");
    assert!(
        row.contains("\"tools\": 2") && row.contains("\"ok "),
        "{row}"
    );
    // A part of the tools is no figure
    config(first);
    let json = context_json(&dir, &dir, &["--probe-mcp"]);
    let row = server_row(&json, "s");
    assert!(
        row.contains("\"tools\": null") && row.contains("after 1 tools"),
        "{row}"
    );
    assert!(json.contains("\"mcp_failed_servers\": 1"), "{json}");
    let _ = fs::remove_dir_all(&dir);
}

/// A server that asks for another page with a long request, but reads no more, is stopped.
#[cfg(unix)]
#[test]
fn mcp_probe_stops_a_server_that_reads_no_more() {
    let dir = temp_dir("mcp_unread_request");
    put(
        dir.join("s.sh"),
        r#"read a; read b; read c
printf '{"id":2,"result":{"tools":[{"name":"t"}],"nextCursor":"%0300000d"}}\n' 0
sleep 30
"#,
    );
    put(
        dir.join(".claude.json"),
        r#"{"mcpServers":{"s":{"command":"/bin/sh","args":["s.sh"]}}}"#,
    );
    let start = std::time::Instant::now();
    let row = server_row(&context_json(&dir, &dir, &["--probe-mcp"]), "s");
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    assert!(row.contains("timeout 3s after 1 tools"), "{row}");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn context_audit_finds_the_servers_claude_saved_for_one_folder() {
    let dir = temp_dir("mcp_local_scope");
    let (repo, inside) = (dir.join("p"), dir.join("p/src"));
    // The same relative paths name other files in the home folder
    let servers = [&dir, &repo].map(|folder| mock_server(folder.join("here")));
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(&inside).unwrap();
    let folder = fs::canonicalize(&repo).unwrap();
    put(
        dir.join(".claude.json"),
        &format!(
            r#"{{"mcpServers":{{"loc":{{"command":"/usual"}},"all":{{"command":"b-mcp"}}}},"projects":{{"{}":{{"mcpServers":{{"loc":{{"type":"stdio","command":"./here","args":[]}},"sh":{{"command":"/bin/sh","args":["here"]}}}}}},"/other":{{"mcpServers":{{"not":{{"command":"x"}}}}}}}}}}"#,
            folder.display()
        ),
    );
    for cwd in [&repo, &inside] {
        let json = context_json(&dir, cwd, &["--probe-mcp"]);
        for name in ["loc", "sh"] {
            let row = server_row(&json, name);
            assert!(row.contains("\"read_by\": [\"claude\"]"), "{row}");
            assert!(row.contains("\"tools\": 1"), "{row}");
        }
        assert_eq!(mock_log(&servers[0]), None, "{json}");
        let log = mock_log(&servers[1]).expect(&json);
        assert_eq!(log, ["", "TOKEN=", &*folder.to_string_lossy()], "{json}");
        server_row(&json, "all");
        assert_eq!(json.matches("\"name\": \"loc\"").count(), 1, "{json}");
        assert!(!json.contains("\"name\": \"not\""), "{json}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn context_audit_reads_skill_frontmatter_as_yaml() {
    let dir = temp_dir("skill_yaml");
    let skill = dir.join(".claude/skills/dir/SKILL.md");
    // The name, a blank and the text, plus two for the marks around them
    for (frontmatter, found) in [
        (
            "name: real\ndescription: abc\nmetadata:\n  name: other\n  description: zzzzzzzzzzzz\n",
            Some(("real", 3)),
        ),
        (
            "description: first line\n  second line that goes on and on\n  third line\n",
            Some(("dir", 53)),
        ),
        ("description: >+\n  some text\n  more\n", Some(("dir", 14))),
        ("description: |2-\n    a\n    b\n", Some(("dir", 3))),
        (
            "description: \"say \\\"hi\\\" # not\" # a note\n",
            Some(("dir", 14)),
        ),
        ("description: 'it''s: fine'\n", Some(("dir", 10))),
        (
            "name: C# help # note\ndescription: a\n",
            Some(("C# help", 1)),
        ),
        (
            "description: a\ndisable-model-invocation: true # manual\n",
            None,
        ),
        ("description: a\ndisable-model-invocation: \"true\"\n", None),
    ] {
        for start in ["", "\u{feff}"] {
            put(
                skill.clone(),
                &format!("{start}---\n{frontmatter}---\nBody\n"),
            );
            let json = context_json(&dir, &dir, &["--agent", "claude"]);
            match found {
                Some((name, bytes)) => {
                    let bytes = name.len() + bytes + 3;
                    let row = format!("\"name\": \"{name}\", \"bytes\": {bytes},");
                    assert!(json.contains(&row), "{row} {frontmatter}\n{json}");
                }
                None => assert!(json.contains("\"skills_count\": 0"), "{json}"),
            }
        }
    }
    fs::write(&skill, b"---\ndescription: caf\xe9\n---\n").unwrap();
    let json = context_json(&dir, &dir, &[]);
    assert!(json.contains("\"skills_count\": 1"), "{json}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn context_audit_follows_the_folders_codex_and_claude_are_told_to_use() {
    let dir = temp_dir("context_moved_homes");
    let (home, cwd) = (dir.join("home"), dir.join("work"));
    for folder in [&home, &cwd] {
        fs::create_dir_all(folder).unwrap();
    }
    let skill = |name: &str| format!("---\nname: {name}\ndescription: d\n---\n");
    for (agent, moved) in [("codex", "cx"), ("claude", "cc")] {
        for (folder, name) in [
            (home.join(format!(".{agent}")), "usual"),
            (dir.join(moved), "moved"),
        ] {
            let path = folder.join(format!("skills/{agent}-{name}/SKILL.md"));
            put(path, &skill(&format!("{agent}-{name}")));
        }
    }
    put(dir.join("cx/AGENTS.md"), "Codex rules");
    put(
        dir.join("cx/config.toml"),
        "mcp_servers.x.command = \"x\"\n",
    );
    put(dir.join("cc/CLAUDE.md"), "Claude rules");
    put(
        dir.join("cc/.claude.json"),
        r#"{"mcpServers":{"y":{"command":"y"}}}"#,
    );
    let json = |agent: &str| {
        let out = trm_command()
            .args(["audit", "--context", "--json", "--agent", agent])
            .env("TRM_HOME", &home)
            .env("CODEX_HOME", dir.join("cx"))
            .env("CLAUDE_CONFIG_DIR", dir.join("cc"))
            .current_dir(&cwd)
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    for (agent, rules, server) in [
        ("codex", "cx/AGENTS.md", "x"),
        ("claude", "cc/CLAUDE.md", "y"),
    ] {
        let json = json(agent);
        assert!(json.contains(rules), "{json}");
        assert!(json.contains(&format!("{agent}-moved")), "{json}");
        assert!(!json.contains("-usual"), "{json}");
        server_row(&json, server);
    }
    // Cursor reads the usual folders
    let json = json("cursor");
    assert!(
        json.contains("codex-usual") && json.contains("claude-usual"),
        "{json}"
    );
    assert!(!json.contains("-moved"), "{json}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_path_beside_the_home_folder_is_not_shortened() {
    // The working folder is a real path, so the home folder must be one to be its prefix
    let dir = fs::canonicalize(temp_dir("context_home_prefix")).unwrap();
    let (home, extra) = (dir.join("h"), dir.join("hextra"));
    put(home.join(".codex/AGENTS.md"), "mine");
    put(extra.join("AGENTS.md"), "theirs");
    let out = trm_command()
        .args(["audit", "--context", "--agent", "codex"])
        .env("TRM_HOME", &home)
        .current_dir(&extra)
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("hextra/AGENTS.md"), "{text}");
    assert!(!text.contains("~extra"), "{text}");
    assert!(text.contains(" ~/.codex/AGENTS.md"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}
