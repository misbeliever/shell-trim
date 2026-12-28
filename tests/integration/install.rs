use super::*;

#[cfg(unix)]
#[test]
fn install_adds_rg_to_the_shared_rules_only_when_executable() {
    use std::os::unix::fs::PermissionsExt;

    let home = temp_dir("optional_rg_rule");
    let bin = home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let rg = bin.join("rg");
    let installed_rules = home.join(".codex/AGENTS.md");
    let run = |args: &[&str]| {
        let out = trm_command()
            .env("TRM_HOME", &home)
            .env("PATH", &bin)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };
    let install = |expect_hint: bool| {
        let hint = "Optional: install ripgrep";
        assert_eq!(
            run(&["install", "--only", "codex"]).contains(hint),
            expect_hint
        );
        assert_eq!(run(&["doctor"]).contains(hint), expect_hint);
        fs::read_to_string(&installed_rules).unwrap()
    };

    let without_rg = install(true);
    assert!(without_rg.contains("Prefix grep, ls"));
    fs::write(&rg, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&rg, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(install(true), without_rg);
    fs::set_permissions(&rg, fs::Permissions::from_mode(0o755)).unwrap();
    let with_rg = install(false);
    assert_eq!(
        with_rg,
        without_rg.replacen("Prefix grep, ls", "Prefix grep, rg, ls", 1)
    );
    fs::remove_file(rg).unwrap();
    assert_eq!(install(true), without_rg);
    fs::remove_dir_all(home).unwrap();
}

#[cfg(unix)]
#[test]
fn doctor_warns_when_another_trm_on_path_hides_the_upgrade() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let home = temp_dir("doctor_copies");
    let (old, brew, link) = (home.join("cargo"), home.join("brew"), home.join("link"));
    for dir in [&old, &brew] {
        fs::create_dir_all(dir).unwrap();
        // A shell script that would print a marker if doctor ever ran it
        fs::write(dir.join("trm"), "#!/bin/sh\ntouch \"$0.ran\"\n").unwrap();
        fs::set_permissions(dir.join("trm"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    // Two PATH entries for the same file are one copy
    symlink(&brew, &link).unwrap();
    let doctor = |path: String| {
        let out = trm_command()
            .env("TRM_HOME", &home)
            .env("PATH", path)
            .arg("doctor")
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };

    let one = doctor(format!("{}:{}", brew.display(), link.display()));
    assert!(one.contains("[ok ] trm"), "{one}");
    assert!(!one.contains("copies of trm"), "{one}");

    let two = doctor(format!("{}:{}", old.display(), brew.display()));
    assert!(two.contains("2 copies of trm on PATH"), "{two}");
    let first = two.find(&old.join("trm").display().to_string()).unwrap();
    let second = two.find(&brew.join("trm").display().to_string()).unwrap();
    assert!(first < second, "{two}");
    assert!(!old.join("trm.ran").exists() && !brew.join("trm.ran").exists());
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn doctor_and_stats_show_the_installed_rule_block_cost() {
    let home = temp_dir("rule_cost");
    let log = home.join("events.jsonl");
    fs::write(home.join("note.txt"), "x\n").unwrap();
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_HOME", &home)
            .current_dir(&home)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };
    run(&["install", "--only", "codex"]);
    let rules = home.join(".codex/AGENTS.md");
    // The user's own text is not part of the block's cost
    let block = fs::read_to_string(&rules).unwrap().trim().to_string();
    fs::write(&rules, format!("# Mine\n\n{block}\n\nmore of mine\n")).unwrap();
    let tokens = (block.len() * 10).div_ceil(42);

    let doctor = run(&["doctor"]);
    let line = format!("installed cleanly (about {tokens} tokens in context)");
    assert!(doctor.contains(&line), "{doctor}");
    run(&["read", "note.txt"]);
    let stats = run(&["stats"]);
    let line = format!(
        "  Rule blocks, estimated tokens in context (not subtracted above):\n    codex {tokens}\n"
    );
    assert!(stats.contains(&line), "{stats}");
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn delta_commands_update_only_the_active_read_setting() {
    let home = temp_dir("delta_command");
    let default = home.join(".config/trm/config.toml");
    let run = |action: &str, config: Option<&str>| {
        let mut cmd = trm_command();
        cmd.current_dir(&home)
            .env("TRM_HOME", &home)
            .env_remove("TRM_CONFIG");
        if let Some(config) = config {
            cmd.env("TRM_CONFIG", config);
        }
        cmd.args(["delta", action]).output().unwrap()
    };
    let success = |action, config| {
        let out = run(action, config);
        assert!(out.status.success(), "{:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(success("status", None).contains("Delta: off"));
    assert!(!default.exists());
    assert!(success("on", None).contains(&format!("Delta: on ({})", default.display())));
    assert_eq!(
        fs::read_to_string(&default).unwrap(),
        "[read]\ndelta = true\n"
    );

    let path = home.join("custom.toml");
    let original = "# Header\r\n[read] # Keep\r\n  delta  =  true  # Keep\r\n[stats]\r\nreread_window_secs = 75";
    fs::write(&path, original).unwrap();
    assert!(success("off", Some("custom.toml")).contains("Delta: off (custom.toml)"));
    let expected = original.replace("true", "false");
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    assert!(success("status", Some("custom.toml")).contains("Delta: off"));
    assert!(success("status", None).contains("Delta: on"));
    success("off", Some("custom.toml"));
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);

    for (before, after) in [
        (
            "[read]\noutline_lines = 200\n",
            "[read]\ndelta = true\noutline_lines = 200\n",
        ),
        (
            "delta = false # legacy\n[rg]\n",
            "delta = true # legacy\n[rg]\n",
        ),
        ("read.delta = false\n", "read.delta = true\n"),
    ] {
        fs::write(&path, before).unwrap();
        success("on", Some("custom.toml"));
        assert_eq!(fs::read_to_string(&path).unwrap(), after);
    }

    let unsupported = "example = '''\n[read]\ndelta = false\n'''\n";
    fs::write(&path, unsupported).unwrap();
    let out = run("on", Some("custom.toml"));
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot safely edit"));
    assert_eq!(fs::read_to_string(&path).unwrap(), unsupported);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn install_and_uninstall_refuse_damaged_markers_without_touching_the_file() {
    const START: &str = "<!-- trm:start -->";
    const END: &str = "<!-- trm:end -->";
    let home = temp_dir("damaged_markers");
    let rules = home.join(".claude/CLAUDE.md");
    fs::create_dir_all(home.join(".claude")).unwrap();
    for damaged in [
        format!("{START}\nMY NOTES\n"),
        format!("MY NOTES\n{END}\n"),
        format!("{END}\nMY NOTES\n{START}\n"),
        format!("{START}\nMY NOTES\n{START}\nold\n{END}\n"),
        format!("{START}\nold\n{END}\nMY NOTES\n{END}\n"),
        format!("{START}\nold\n{END}\nMY NOTES\n{START}\nold\n{END}\n"),
        // Inline mentions are the user's text, not a block
        format!("Markers `{START}` and MY NOTES and `{END}` wrap the block.\n"),
        format!("{START} MY NOTES {END}\n"),
        format!("see {START}\r\nMY NOTES\r\n{END}\r\n"),
        format!("{START}\nMY NOTES\n{END} trailing\n"),
        format!("only `{START}` mentioned\n"),
        // Examples in code blocks, even with each marker on its own line
        format!("~~~markdown\n{START}\nMY NOTES\n{END}\n~~~\n"),
        format!("```\n{START}\nMY NOTES\n{END}\n```\n"),
        format!("````md\n```\n{START}\nMY NOTES\n{END}\n````\n"),
        format!("~~~\n```\n~~~~ not closed\n{START}\nMY NOTES\n{END}\n"),
        format!("  ```md\r\n{START}\r\nMY NOTES\r\n{END}\r\n  ```\r\n"),
        format!("text\n\n    {START}\n    MY NOTES\n    {END}\n"),
        // An indented delimiter does not close a fence
        format!("~~~\n    ~~~\n{START}\nMY NOTES\n{END}\n~~~\n"),
        format!("```\n\t```\n{START}\nMY NOTES\n{END}\n```\n"),
    ] {
        fs::write(&rules, &damaged).unwrap();
        for args in [
            &["install"][..],
            &["install", "--dry-run"],
            &["install"],
            &["uninstall"],
        ] {
            let out = trm_command()
                .args(args)
                .args(["--only", "claude"])
                .env("TRM_HOME", &home)
                .output()
                .unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{args:?} accepted {damaged:?}");
            assert!(err.contains("CLAUDE.md"), "{err}");
            assert_eq!(fs::read_to_string(&rules).unwrap(), damaged, "{args:?}");
        }
    }
    let _ = fs::remove_dir_all(&home);
}

/// `~/.claude/CLAUDE.md` as a symlink to `dotfiles/<name>`, holding a managed block.
#[cfg(unix)]
fn symlinked_rules(label: &str, name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let home = temp_dir(label);
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(home.join("dotfiles")).unwrap();
    let target = home.join("dotfiles").join(name);
    fs::write(&target, managed_rules("one")).unwrap();
    std::os::unix::fs::symlink(&target, home.join(".claude/CLAUDE.md")).unwrap();
    (home, target)
}

fn managed_rules(body: &str) -> String {
    format!("MY NOTES\r\n<!-- trm:start -->\n{body}\n<!-- trm:end -->\nno final newline")
}

#[cfg(unix)]
fn run_on_claude_rules(home: &std::path::Path, args: &[&str]) -> std::process::Output {
    trm_command()
        .args(args)
        .args(["--only", "claude"])
        .env("TRM_HOME", home)
        .output()
        .unwrap()
}

fn backups_beside(target: &std::path::Path) -> Vec<std::path::PathBuf> {
    let start = format!("{}.trm-backup-", target.display());
    fs::read_dir(target.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().starts_with(&start))
        .collect()
}

#[cfg(unix)]
#[test]
fn rule_block_edits_keep_a_private_backup_of_every_original() {
    use std::os::unix::fs::PermissionsExt;

    let (home, target) = symlinked_rules("rule_backups", "rules.md");
    let mut originals = Vec::new();
    for (args, body) in [
        ("install", "one"),
        ("install", "two"),
        ("uninstall", "three"),
    ] {
        fs::write(&target, managed_rules(body)).unwrap();
        let dry = run_on_claude_rules(&home, &[args, "--dry-run"]);
        assert!(dry.status.success());
        assert_eq!(backups_beside(&target).len(), originals.len(), "dry run");

        let before = backups_beside(&target);
        let out = run_on_claude_rules(&home, &[args]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        originals.push(managed_rules(body));
        let added: Vec<_> = backups_beside(&target)
            .into_iter()
            .filter(|path| !before.contains(path))
            .collect();
        assert_eq!(added.len(), 1, "{args} {body}");
        assert_eq!(fs::read(&added[0]).unwrap(), managed_rules(body).as_bytes());
        let mode = fs::metadata(&added[0]).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "backup must be private");
        let printed = String::from_utf8_lossy(&out.stdout);
        let name = added[0].file_name().unwrap().to_str().unwrap();
        assert!(printed.contains(name), "{printed}");

        // A repeated run changes nothing and backs up nothing
        assert!(run_on_claude_rules(&home, &[args]).status.success());
        assert_eq!(backups_beside(&target).len(), originals.len(), "no-op");
    }
    // Every older backup still holds the bytes it was made from
    let mut kept: Vec<_> = backups_beside(&target)
        .iter()
        .map(|path| fs::read_to_string(path).unwrap())
        .collect();
    kept.sort();
    originals.sort();
    assert_eq!(kept, originals);
    let link = home.join(".claude/CLAUDE.md");
    assert!(fs::symlink_metadata(link).unwrap().file_type().is_symlink());
    let _ = fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn failed_backup_leaves_the_rule_file_unchanged() {
    // The target name fits the filesystem limit; its longer backup name does not
    let (home, target) = symlinked_rules("rule_backup_failure", &"r".repeat(250));
    for command in ["install", "uninstall"] {
        let out = run_on_claude_rules(&home, &[command]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{command}");
        assert!(err.contains("cannot back up"), "{err}");
        assert_eq!(fs::read_to_string(&target).unwrap(), managed_rules("one"));
        assert!(backups_beside(&target).is_empty());
    }
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn install_does_not_append_a_block_inside_an_unclosed_fence() {
    let home = temp_dir("unclosed_fence");
    let rules = home.join(".claude/CLAUDE.md");
    fs::create_dir_all(home.join(".claude")).unwrap();
    for unclosed in [
        "MY NOTES\n```sh\nls\n",
        "~~~\nMY NOTES",
        "~~~\n    ~~~\nMY NOTES\n",
    ] {
        fs::write(&rules, unclosed).unwrap();
        for (args, succeeds) in [
            (&["install"][..], false),
            (&["install", "--dry-run"], false),
            // Nothing to remove
            (&["uninstall"], true),
        ] {
            let out = trm_command()
                .args(args)
                .args(["--only", "claude"])
                .env("TRM_HOME", &home)
                .output()
                .unwrap();
            assert_eq!(out.status.success(), succeeds, "{args:?} {unclosed:?}");
            assert_eq!(fs::read_to_string(&rules).unwrap(), unclosed, "{args:?}");
        }
    }
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn install_updates_a_real_block_that_follows_closed_code_fences() {
    let home = temp_dir("fenced_then_block");
    let rules = home.join(".claude/CLAUDE.md");
    fs::create_dir_all(home.join(".claude")).unwrap();
    let before = "```sh\nls\n```\n~~~\nx\n~~~~\n``` inline ``` code\n";
    fs::write(
        &rules,
        format!("{before}<!-- trm:start -->\nold\n<!-- trm:end -->\n"),
    )
    .unwrap();
    let out = trm_command()
        .args(["install", "--only", "claude"])
        .env("TRM_HOME", &home)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let after = fs::read_to_string(&rules).unwrap();
    assert!(
        after.starts_with(before) && after.contains("MANDATORY"),
        "{after}"
    );
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn install_and_uninstall_preserve_existing_user_rules() {
    let fake_home = temp_dir("install_home");
    fs::create_dir_all(fake_home.join(".codex")).unwrap();
    fs::create_dir_all(fake_home.join(".gemini/config")).unwrap();
    fs::create_dir_all(fake_home.join(".claude")).unwrap();

    let codex_rules = fake_home.join(".codex/AGENTS.md");
    fs::write(&codex_rules, "# My existing Codex rules\nKeep me!\n").unwrap();

    // Install
    let inst = trm_command()
        .env("TRM_HOME", &fake_home)
        .args(["install"])
        .output()
        .unwrap();
    assert!(inst.status.success());

    let codex_after = fs::read_to_string(&codex_rules).unwrap();
    assert!(codex_after.contains("# My existing Codex rules\nKeep me!"));
    assert!(codex_after.contains("<!-- trm:start -->"));
    assert!(fake_home.join(".gemini/config/GEMINI.md").exists());
    assert!(fake_home.join(".claude/CLAUDE.md").exists());

    // Idempotent second install
    let inst2 = trm_command()
        .env("TRM_HOME", &fake_home)
        .args(["install"])
        .output()
        .unwrap();
    assert!(inst2.status.success());
    assert_eq!(fs::read_to_string(&codex_rules).unwrap(), codex_after);

    // Uninstall cleanly removes only trm block & files
    let uninst = trm_command()
        .env("TRM_HOME", &fake_home)
        .args(["uninstall"])
        .output()
        .unwrap();
    assert!(uninst.status.success());

    let codex_restored = fs::read_to_string(&codex_rules).unwrap();
    assert_eq!(codex_restored, "# My existing Codex rules\nKeep me!\n");
    assert!(!fake_home.join(".gemini/config/GEMINI.md").exists());
    assert!(!fake_home.join(".claude/CLAUDE.md").exists());

    let _ = fs::remove_dir_all(&fake_home);
}

#[test]
fn copilot_and_pi_install_uninstall_and_audit() {
    let fake_home = temp_dir("copilot_pi");
    fs::create_dir_all(fake_home.join(".copilot")).unwrap();
    fs::create_dir_all(fake_home.join(".pi/agent")).unwrap();

    // Install into Copilot + Pi
    let inst = trm_command()
        .env("TRM_HOME", &fake_home)
        .args(["install"])
        .output()
        .unwrap();
    assert!(inst.status.success());
    assert!(fake_home.join(".copilot/copilot-instructions.md").exists());
    assert!(fake_home.join(".pi/agent/AGENTS.md").exists());

    // Uninstall cleanly removes both
    let uninst = trm_command()
        .env("TRM_HOME", &fake_home)
        .args(["uninstall"])
        .output()
        .unwrap();
    assert!(uninst.status.success());
    assert!(!fake_home.join(".copilot/copilot-instructions.md").exists());
    assert!(!fake_home.join(".pi/agent/AGENTS.md").exists());

    // Audit Copilot events.jsonl
    let copilot_logs = fake_home.join("cop_logs");
    fs::create_dir_all(&copilot_logs).unwrap();
    fs::write(
        copilot_logs.join("events.jsonl"),
        r#"{"type":"tool.execution_start","data":{"toolName":"bash","arguments":{"command":"trm read Foo.swift && cat Bar.swift"},"model":"kimi-k3"}}"#,
    )
    .unwrap();
    let c_audit = trm_command()
        .env(
            "TRM_AUDIT_DIR",
            format!("copilot:{}", copilot_logs.display()),
        )
        .args(["audit", "--since", "all", "--json"])
        .output()
        .unwrap();
    let cj = String::from_utf8(c_audit.stdout).unwrap();
    assert!(cj.contains("\"trm_read\":1"), "got: {cj}");
    assert!(cj.contains("\"cat\":1"), "got: {cj}");

    // Audit Pi sessions JSONL
    let pi_logs = fake_home.join("pi_logs");
    fs::create_dir_all(&pi_logs).unwrap();
    fs::write(
        pi_logs.join("session.jsonl"),
        r#"{"type":"message","message":{"role":"assistant","model":"claude-sonnet","content":[{"type":"toolCall","id":"1","name":"bash","arguments":{"command":"trm rg foo src/ && rg bar src/"}}]}}"#,
    )
    .unwrap();
    let p_audit = trm_command()
        .env("TRM_AUDIT_DIR", format!("pi:{}", pi_logs.display()))
        .args(["audit", "--since", "all", "--json"])
        .output()
        .unwrap();
    let pj = String::from_utf8(p_audit.stdout).unwrap();
    assert!(pj.contains("\"trm_rg\":1"), "got: {pj}");
    assert!(pj.contains("\"rg\":1"), "got: {pj}");

    let _ = fs::remove_dir_all(&fake_home);
}

#[test]
fn config_toml_doctor_and_cursor_hook_install_work() {
    let fake_home = temp_dir("cfg_doc");
    fs::create_dir_all(fake_home.join(".cursor")).unwrap();
    fs::create_dir_all(fake_home.join(".claude")).unwrap();
    let cursor_rules = fake_home.join(".cursor/rules/trm.mdc");
    fs::create_dir_all(cursor_rules.parent().unwrap()).unwrap();
    let user_cursor_rules = "# User-authored Cursor rules\n";
    fs::write(&cursor_rules, user_cursor_rules).unwrap();

    // Custom config.toml sets outline_lines = 10
    let cfg = fake_home.join("custom.toml");
    fs::write(&cfg, "[read]\nsmall_lines = 5\noutline_lines = 10\n").unwrap();

    let swift_file = fake_home.join("Tiny.swift");
    let mut src = String::from("import Foundation\n\nstruct S {\n");
    for i in 0..4 {
        src.push_str(&format!(
            "    func f{i}() {{\n        let x = {i}\n    }}\n"
        ));
    }
    src.push_str("}\n");
    fs::write(&swift_file, &src).unwrap();

    let out = trm_command()
        .env("TRM_CONFIG", &cfg)
        .args(["read", swift_file.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(
        s.contains("[trm: outline of"),
        "config outline_lines=10 should trigger outline: {s}"
    );

    // Install with Cursor + Claude --hook, verify doctor passes, then uninstall
    let inst = trm_command()
        .env("TRM_HOME", &fake_home)
        .args(["install", "--hook"])
        .output()
        .unwrap();
    assert!(inst.status.success());
    let installed_cursor_rules = fs::read_to_string(&cursor_rules).unwrap();
    assert!(installed_cursor_rules.contains(user_cursor_rules));
    assert!(installed_cursor_rules.contains("<!-- trm:start -->"));
    let hook = fake_home.join(".claude/hooks/trm-rewrite.sh");
    assert!(hook.exists());

    // Verify hook rewrites `&&` chains safely and skips pipes/redirects/heredocs
    let bin_dir = std::path::Path::new(trm_bin()).parent().unwrap();
    let test_path = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let run_hook = |cmd_json: &str| -> String {
        use std::io::Write;
        let mut child = Command::new(&hook)
            .env("PATH", &test_path)
            .env("TRM_NO_TELEMETRY", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(cmd_json.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let rewritten = run_hook(r#"{"tool_input":{"command":"trm git status && ls -la src/"}}"#);
    assert!(
        rewritten.contains("trm git status && trm ls -la src/"),
        "got: {rewritten}"
    );
    let heredoc = run_hook(r#"{"tool_input":{"command":"cat <<EOF > out.txt"}}"#);
    assert!(
        heredoc.trim().is_empty(),
        "heredoc must not be rewritten: {heredoc}"
    );
    let piped = run_hook(r#"{"tool_input":{"command":"rg foo src/ | wc -l"}}"#);
    assert!(
        piped.trim().is_empty(),
        "piped cmd must not be rewritten: {piped}"
    );

    let doc = trm_command()
        .env("TRM_HOME", &fake_home)
        .env("TRM_CONFIG", &cfg)
        .args(["doctor"])
        .output()
        .unwrap();
    assert!(doc.status.success());
    let doc_s = String::from_utf8(doc.stdout).unwrap();
    assert!(doc_s.contains("trm doctor"), "got: {doc_s}");
    assert!(doc_s.contains("cursor"), "got: {doc_s}");
    assert!(doc_s.contains("claude hook"), "got: {doc_s}");
    assert!(doc_s.contains("script installed"), "got: {doc_s}");

    let uninst = trm_command()
        .env("TRM_HOME", &fake_home)
        .args(["uninstall"])
        .output()
        .unwrap();
    assert!(uninst.status.success());
    assert_eq!(
        fs::read_to_string(&cursor_rules).unwrap(),
        user_cursor_rules
    );
    assert!(!fake_home.join(".claude/hooks/trm-rewrite.sh").exists());

    let _ = fs::remove_dir_all(&fake_home);

    let generated_home = temp_dir("cursor_generated_only");
    fs::create_dir_all(generated_home.join(".cursor")).unwrap();
    let generated_install = trm_command()
        .env("TRM_HOME", &generated_home)
        .args(["install", "--only", "cursor"])
        .output()
        .unwrap();
    assert!(generated_install.status.success());
    let generated_rules = generated_home.join(".cursor/rules/trm.mdc");
    assert!(generated_rules.exists());

    let generated_reinstall = trm_command()
        .env("TRM_HOME", &generated_home)
        .args(["install", "--only", "cursor"])
        .output()
        .unwrap();
    assert!(generated_reinstall.status.success());
    let generated_content = fs::read_to_string(&generated_rules).unwrap();
    assert_eq!(
        generated_content
            .matches("description: Always use trm")
            .count(),
        1
    );
    assert_eq!(generated_content.matches("<!-- trm:start -->").count(), 1);

    let generated_uninstall = trm_command()
        .env("TRM_HOME", &generated_home)
        .args(["uninstall", "--only", "cursor"])
        .output()
        .unwrap();
    assert!(generated_uninstall.status.success());
    assert!(!generated_rules.exists());
    let _ = fs::remove_dir_all(&generated_home);
}

#[test]
fn hooks_rewrite_agy_and_claude_and_install_merges_hooks_json() {
    use std::io::Write;

    let fake_home = temp_dir("hooks_install");
    let gemini_cfg = fake_home.join(".gemini").join("config");
    fs::create_dir_all(&gemini_cfg).unwrap();
    let hooks_file = gemini_cfg.join("hooks.json");
    fs::write(
        &hooks_file,
        r#"{"other-hook":{"Stop":[],"label":"\uD83D\uDE00"}}"#,
    )
    .unwrap();

    let inst = trm_command()
        .env("TRM_HOME", &fake_home)
        .args(["install", "--hook", "--only", "antigravity"])
        .output()
        .unwrap();
    assert!(inst.status.success());
    let merged = fs::read_to_string(&hooks_file).unwrap();
    assert!(merged.contains(r#""label": "😀""#), "{merged}");
    assert!(
        merged.contains("\"other-hook\""),
        "preserved other hook: {merged}"
    );
    assert!(
        merged.contains("\"trm-rewrite\""),
        "added trm-rewrite: {merged}"
    );
    assert!(
        merged.contains("trm hook agy"),
        "wired trm hook agy: {merged}"
    );

    // Reinstall leaves an already configured hook alone, even with lossy sibling settings.
    let lossy = merged.replacen('😀', r"\uD800", 1);
    fs::write(&hooks_file, &lossy).unwrap();
    let reinstall = trm_command()
        .env("TRM_HOME", &fake_home)
        .args(["install", "--hook", "--only", "antigravity"])
        .output()
        .unwrap();
    assert!(reinstall.status.success(), "{:?}", reinstall.stderr);
    assert_eq!(fs::read(&hooks_file).unwrap(), lossy.as_bytes());
    fs::write(&hooks_file, &merged).unwrap();

    // Uninstall removes only trm-rewrite
    let uninst = trm_command()
        .env("TRM_HOME", &fake_home)
        .args(["uninstall", "--only", "antigravity"])
        .output()
        .unwrap();
    assert!(uninst.status.success());
    let after = fs::read_to_string(&hooks_file).unwrap();
    assert!(after.contains(r#""label": "😀""#), "{after}");
    assert!(
        after.contains("\"other-hook\""),
        "still preserves other-hook: {after}"
    );
    assert!(
        !after.contains("\"trm-rewrite\""),
        "removed trm-rewrite: {after}"
    );

    // Direct `trm hook agy` execution: skips passthrough `cat`, rewrites `rg`
    let run_agy_hook = |payload: &[u8]| {
        let mut agy = trm_command()
            .args(["hook", "agy"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        agy.stdin.as_mut().unwrap().write_all(payload).unwrap();
        String::from_utf8(agy.wait_with_output().unwrap().stdout).unwrap()
    };
    let agy_cat = run_agy_hook(
        br#"{"toolCall":{"name":"run_command","args":{"CommandLine":"cat README.md"}}}"#,
    );
    assert_eq!(agy_cat.trim(), r#"{"decision":"allow"}"#, "got: {agy_cat}");
    let agy_rg = run_agy_hook(
        br#"{"toolCall":{"name":"run_command","args":{"CommandLine":"rg foo src/"}}}"#,
    );
    assert!(
        agy_rg.contains(r#""overwrite":{"CommandLine":"trm rg foo src/"}"#),
        "got: {agy_rg}"
    );

    // Direct `trm hook claude` execution
    let mut claude = trm_command()
        .args(["hook", "claude"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    claude
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"tool_input":{"command":"ls -la src/"}}"#)
        .unwrap();
    let claude_out = String::from_utf8(claude.wait_with_output().unwrap().stdout).unwrap();
    assert!(claude_out.contains("trm ls -la src/"), "got: {claude_out}");

    let _ = fs::remove_dir_all(&fake_home);
}

#[test]
fn antigravity_hook_updates_refuse_invalid_or_lossy_json() {
    let home = temp_dir("agy_hook_lossy_json");
    let config = home.join(".gemini/config");
    fs::create_dir_all(&config).unwrap();
    let hooks = config.join("hooks.json");
    let rules = config.join("GEMINI.md");
    let original_rules = managed_rules("old Antigravity rules");

    let codex = home.join(".codex/AGENTS.md");
    fs::create_dir_all(codex.parent().unwrap()).unwrap();

    for (original, reason, holds_hook) in [
        (r#"{"trm-rewrite":"#, "cannot parse", true),
        (r#"{"trm-rewrite":{"n":01}}"#, "leading zero", true),
        (
            "{\"trm-rewrite\":{\"s\":\"a\tb\"}}",
            "unescaped control",
            true,
        ),
        ("[]", "root must be a JSON object", false),
        (
            r#"{"other-hook":{"setting":"\uD800"}}"#,
            "unpaired surrogate",
            false,
        ),
        (
            r#"{"other-hook":{"setting":"\uD800"},"trm-rewrite":{}}"#,
            "unpaired surrogate",
            true,
        ),
        (
            r#"{"other-hook":{"setting":9007199254740993},"trm-rewrite":{}}"#,
            "number that cannot be preserved exactly",
            true,
        ),
    ] {
        for (args, rejects) in [
            (&["install", "--hook", "--only", "antigravity"][..], true),
            (&["uninstall"][..], holds_hook),
        ] {
            fs::write(&hooks, original).unwrap();
            fs::write(&rules, &original_rules).unwrap();
            fs::write(&codex, &original_rules).unwrap();
            let backups = backups_beside(&rules).len();
            let output = trm_command()
                .env("TRM_HOME", &home)
                .args(args)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(fs::read(&hooks).unwrap(), original.as_bytes());
            assert_eq!(output.status.success(), !rejects, "{args:?}: {stderr}");
            if rejects {
                assert!(
                    stderr.contains("hooks.json") && stderr.contains(reason),
                    "{stderr}"
                );
            }
            if args[0] == "install" {
                assert_eq!(fs::read(&rules).unwrap(), original_rules.as_bytes());
                assert_eq!(fs::read(&codex).unwrap(), original_rules.as_bytes());
                assert_eq!(backups_beside(&rules).len(), backups);
                continue;
            }
            // The rules go whatever the hooks hold, and success is not claimed with a hook left
            for path in [&rules, &codex] {
                let left = fs::read_to_string(path).unwrap();
                assert!(!left.contains("<!-- trm:start -->"), "{left}");
            }
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert_eq!(
                stdout.contains("trm rules removed."),
                !holds_hook,
                "{stdout}"
            );
        }
    }

    fs::remove_dir_all(home).unwrap();
}

#[test]
fn claude_hook_recognizes_legacy_command_alongside_sibling_handlers() {
    let home = temp_dir("claude_legacy_hook");
    let claude = home.join(".claude");
    let settings = claude.join("settings.json");
    fs::create_dir_all(&claude).unwrap();
    let legacy = r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"command":"keep-bash","type":"command"},{"command":"~/.claude/hooks/trm-rewrite.sh","type":"command"}]}]}}"#;
    fs::write(&settings, legacy).unwrap();
    let run = |args: &[&str]| {
        let output = trm_command()
            .env("TRM_HOME", &home)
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
    let doctor = run(&["doctor"]);
    assert!(
        doctor.contains("configured for PreToolUse/Bash"),
        "{doctor}"
    );
    assert!(
        !doctor.contains("not configured for PreToolUse/Bash"),
        "{doctor}"
    );
    run(&["install", "--hook", "--only", "claude"]);
    assert_eq!(fs::read_to_string(&settings).unwrap(), legacy);
    run(&["uninstall", "--only", "claude"]);
    let remaining = fs::read_to_string(&settings).unwrap();
    assert!(remaining.contains("keep-bash"), "{remaining}");
    assert!(!remaining.contains("trm-rewrite.sh"), "{remaining}");
    let _ = fs::remove_dir_all(home);
}

#[test]
fn claude_hook_install_merges_settings_idempotently_and_uninstall_removes_only_its_entry() {
    let home = temp_dir("claude_settings_hook");
    let claude = home.join(".claude");
    let settings = claude.join("settings.json");
    fs::create_dir_all(&claude).unwrap();
    fs::write(
        &settings,
        r#"{"theme":"dark","safe_number":9007199254740992,"hooks":{"Stop":[{"hooks":[{"type":"command","command":"my-rewrite.sh"}]}],"PreToolUse":[{"matcher":"Write","hooks":[{"type":"command","command":"keep-write"}]},{"matcher":"Bash","hooks":[{"type":"command","command":"keep-bash"}]}]}}"#,
    )
    .unwrap();
    let hook = claude.join("hooks/trm-rewrite.sh");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\n").unwrap();

    let doctor = trm_command()
        .env("TRM_HOME", &home)
        .args(["doctor"])
        .output()
        .unwrap();
    assert!(doctor.status.success());
    let doctor = String::from_utf8(doctor.stdout).unwrap();
    assert!(
        doctor.contains("[fix] claude hook            script is not the one this trm installs"),
        "{doctor}"
    );
    assert!(
        doctor.contains("not configured for PreToolUse/Bash"),
        "{doctor}"
    );

    let install = || {
        trm_command()
            .env("TRM_HOME", &home)
            .args(["install", "--hook", "--only", "claude"])
            .output()
            .unwrap()
    };
    assert!(install().status.success());
    let merged = fs::read_to_string(&settings).unwrap();
    assert!(merged.contains("\"theme\": \"dark\""), "{merged}");
    assert!(
        merged.contains("\"safe_number\": 9007199254740992"),
        "{merged}"
    );
    assert!(merged.contains("keep-write"), "{merged}");
    assert!(merged.contains("keep-bash"), "{merged}");
    assert!(merged.contains("\"matcher\": \"Bash\""), "{merged}");
    assert!(merged.contains("trm-rewrite.sh"), "{merged}");
    assert_eq!(
        merged.matches(&format!("'{}'", hook.display())).count(),
        1,
        "{merged}"
    );
    assert!(hook.exists());

    assert!(install().status.success());
    assert_eq!(fs::read_to_string(&settings).unwrap(), merged);

    let doctor = trm_command()
        .env("TRM_HOME", &home)
        .args(["doctor"])
        .output()
        .unwrap();
    assert!(doctor.status.success());
    let doctor = String::from_utf8(doctor.stdout).unwrap();
    assert!(doctor.contains("claude hook            script"), "{doctor}");
    assert!(doctor.contains("script installed"), "{doctor}");
    assert!(
        doctor.contains("configured for PreToolUse/Bash"),
        "{doctor}"
    );
    assert!(!doctor.contains("active"), "{doctor}");

    let dry_run = trm_command()
        .env("TRM_HOME", &home)
        .args(["uninstall", "--hook", "--only", "claude", "--dry-run"])
        .output()
        .unwrap();
    assert!(dry_run.status.success());
    assert_eq!(fs::read_to_string(&settings).unwrap(), merged);
    assert!(hook.exists());

    let uninstall = trm_command()
        .env("TRM_HOME", &home)
        .args(["uninstall", "--only", "claude"])
        .output()
        .unwrap();
    assert!(uninstall.status.success());
    let remaining = fs::read_to_string(&settings).unwrap();
    assert!(remaining.contains("\"theme\": \"dark\""), "{remaining}");
    assert!(
        remaining.contains("\"safe_number\": 9007199254740992"),
        "{remaining}"
    );
    assert!(
        remaining.contains("\"command\": \"my-rewrite.sh\""),
        "{remaining}"
    );
    assert!(remaining.contains("keep-write"), "{remaining}");
    assert!(remaining.contains("keep-bash"), "{remaining}");
    assert!(
        !remaining.contains(&format!("'{}'", hook.display())),
        "{remaining}"
    );
    assert!(!hook.exists());

    let _ = fs::remove_dir_all(home);
}

#[test]
fn claude_hook_rejects_bad_settings_before_touching_files() {
    for (name, contents) in [
        ("malformed", r#"{"hooks":{"PreToolUse":["#),
        ("wrong_shape", r#"{"hooks":{"PreToolUse":{}}}"#),
        ("duplicate_hooks", r#"{"hooks":{},"hooks":{}}"#),
        (
            "duplicate_events",
            r#"{"hooks":{"PreToolUse":[],"PreToolUse":[]}}"#,
        ),
        ("rounded_number", r#"{"setting":9007199254740993}"#),
        ("overflow_number", r#"{"setting":1e400}"#),
        ("leading_zero", r#"{"setting":01}"#),
        ("invalid_whitespace", "\u{000b}{\"setting\":1}"),
        ("unpaired_surrogate", r#"{"setting":"\uD800"}"#),
    ] {
        let home = temp_dir(&format!("claude_settings_{name}"));
        let claude = home.join(".claude");
        let settings = claude.join("settings.json");
        let hook_dir = claude.join("hooks");
        let hook = hook_dir.join("trm-rewrite.sh");
        fs::create_dir_all(&hook_dir).unwrap();
        fs::write(&settings, contents).unwrap();
        fs::write(&hook, "user script\n").unwrap();
        fs::write(claude.join("CLAUDE.md"), "user rules\n").unwrap();

        let doctor = trm_command()
            .env("TRM_HOME", &home)
            .args(["doctor"])
            .output()
            .unwrap();
        assert!(doctor.status.success());
        assert!(
            String::from_utf8_lossy(&doctor.stdout).contains("cannot verify settings"),
            "{}",
            String::from_utf8_lossy(&doctor.stdout)
        );

        let result = trm_command()
            .env("TRM_HOME", &home)
            .args(["install", "--hook", "--only", "claude"])
            .output()
            .unwrap();
        assert!(!result.status.success(), "{name} settings should fail");
        assert_eq!(fs::read_to_string(&settings).unwrap(), contents);
        assert_eq!(fs::read_to_string(&hook).unwrap(), "user script\n");
        assert_eq!(
            fs::read_to_string(claude.join("CLAUDE.md")).unwrap(),
            "user rules\n"
        );
        let result = trm_command()
            .env("TRM_HOME", &home)
            .args(["uninstall", "--only", "claude"])
            .output()
            .unwrap();
        // They hold no hook of trm's, so there is nothing to take out of them
        assert!(result.status.success(), "{name}: {:?}", result.stderr);
        assert_eq!(fs::read_to_string(&settings).unwrap(), contents);
        assert!(!hook.exists(), "{name}");
        let _ = fs::remove_dir_all(home);
    }
}

#[test]
fn claude_hook_install_creates_user_settings_when_missing() {
    let home = temp_dir("claude_settings_new");
    let install = trm_command()
        .env("TRM_HOME", &home)
        .args(["install", "--hook", "--only", "claude"])
        .output()
        .unwrap();
    assert!(install.status.success());
    let settings = fs::read_to_string(home.join(".claude/settings.json")).unwrap();
    assert!(settings.contains("\"PreToolUse\""), "{settings}");
    assert!(settings.contains("\"matcher\": \"Bash\""), "{settings}");
    assert!(settings.contains("trm-rewrite.sh"), "{settings}");
    assert!(home.join(".claude/hooks/trm-rewrite.sh").exists());
    let _ = fs::remove_dir_all(home);
}

#[test]
fn install_dry_run_leaves_user_config_untouched() {
    let dir = temp_dir("install_dry_run");
    let gemini_cfg = dir.join(".gemini").join("config");
    let claude_dir = dir.join(".claude");
    fs::create_dir_all(&gemini_cfg).unwrap();
    fs::create_dir_all(&claude_dir).unwrap();

    let gemini_md = gemini_cfg.join("GEMINI.md");
    let hooks_json = gemini_cfg.join("hooks.json");
    let claude_settings = claude_dir.join("settings.json");
    let orig_md = "# Existing user rules\n";
    let orig_hooks = r#"{"hooks":{"PreToolUse":[{"name":"existing"}]}}"#;
    let orig_settings = r#"{"theme":"dark"}"#;
    fs::write(&gemini_md, orig_md).unwrap();
    fs::write(&hooks_json, orig_hooks).unwrap();
    fs::write(&claude_settings, orig_settings).unwrap();

    let out = trm_command()
        .env("TRM_HOME", &dir)
        .args(["install", "--hook", "--dry-run"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains("dry-run: no files were modified"),
        "got: {stdout}"
    );
    assert_eq!(fs::read_to_string(&gemini_md).unwrap(), orig_md);
    assert_eq!(fs::read_to_string(&hooks_json).unwrap(), orig_hooks);
    assert_eq!(fs::read_to_string(&claude_settings).unwrap(), orig_settings);
    assert!(!claude_dir.join("hooks").join("trm-rewrite.sh").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn install_and_uninstall_finish_all_agents_when_stdout_closed() {
    use std::io::Read;
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;

    let home = temp_dir("install_closed_stdout");
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(home.join(".claude")).unwrap();

    let run = |args: &[&str]| -> (std::process::ExitStatus, String) {
        // A socket pair whose reader is already gone: the first progress write
        // fails with EPIPE before any agent is updated.
        let (reader, writer) = UnixStream::pair().unwrap();
        drop(reader);
        let mut child = trm_command()
            .env("TRM_HOME", &home)
            .env("TRM_NO_TELEMETRY", "1")
            .args(args)
            .stdout(Stdio::from(OwnedFd::from(writer)))
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let status = child.wait().unwrap();
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        (status, stderr)
    };

    let codex = home.join(".codex").join("AGENTS.md");
    let claude = home.join(".claude").join("CLAUDE.md");

    // Both agents must be updated even though every progress write fails.
    let (status, stderr) = run(&["install"]);
    assert!(status.success(), "install failed: {stderr}");
    assert!(stderr.is_empty(), "install wrote to stderr: {stderr}");
    for target in [&codex, &claude] {
        let text = fs::read_to_string(target).unwrap();
        assert!(
            text.contains("<!-- trm:start -->"),
            "rules missing from {}",
            target.display()
        );
    }

    // Same for uninstall.
    let (status, stderr) = run(&["uninstall"]);
    assert!(status.success(), "uninstall failed: {stderr}");
    assert!(stderr.is_empty(), "uninstall wrote to stderr: {stderr}");
    for target in [&codex, &claude] {
        let still_installed = target
            .exists()
            .then(|| fs::read_to_string(target).unwrap())
            .is_some_and(|text| text.contains("<!-- trm:start -->"));
        assert!(
            !still_installed,
            "rules still present in {}",
            target.display()
        );
    }

    // A real filesystem failure after stdout closed must still exit nonzero.
    fs::create_dir_all(&claude).unwrap();
    let (status, stderr) = run(&["install"]);
    assert!(!status.success(), "install must fail on a filesystem error");
    assert!(
        stderr.contains("CLAUDE.md"),
        "expected a claude path error, got: {stderr}"
    );

    let _ = fs::remove_dir_all(&home);
}

#[test]
fn hooks_leave_a_command_alone_when_input_nests_too_deeply() {
    for (target, command, expected) in [
        ("claude", r#""tool_input":{"command":"ls -la src/"}"#, ""),
        (
            "agy",
            r#""toolCall":{"args":{"CommandLine":"rg foo src/"}}"#,
            "{\"decision\":\"allow\"}\n",
        ),
    ] {
        // One level over the limit, and far past what the stack could hold
        for depth in [128, 200_000] {
            let input = format!(
                "{{{command},\"extra\":{}{}}}",
                "[".repeat(depth),
                "]".repeat(depth)
            );
            let mut child = trm_command()
                .args(["hook", target])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success(), "{target} {depth}: {:?}", out.status);
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                expected,
                "{target} {depth}"
            );
        }
    }
}

/// What `trm hook claude` prints for this command, which has no `"` or `\`.
fn claude_hook(mode: Option<&str>, command: &str) -> String {
    let mode = mode.map_or_else(String::new, |m| format!("\"permission_mode\":\"{m}\","));
    let input = format!("{{{mode}\"tool_input\":{{\"command\":\"{command}\"}}}}");
    let mut child = trm_command()
        .args(["hook", "claude"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{input}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
#[cfg(unix)]
fn a_word_the_shell_makes_into_a_trm_flag_stops_the_chain_as_it_would_natively() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("hidden_trm_flag");
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let calls = dir.join("cargo-calls");
    // Like Cargo: `--raw` is an unknown option, and `--help` succeeds
    let cargo = bin.join("cargo");
    fs::write(
        &cargo,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nfor a; do [ \"$a\" = --raw ] && exit 1; done\nexit 0\n",
            calls.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(dir.join("--raw"), "").unwrap();
    fs::write(dir.join("file"), "text\n").unwrap();
    let trm_dir = std::path::Path::new(trm_bin()).parent().unwrap();

    // The shell joins `--r''aw` into `--raw`, and the quoted `--` is not the end of
    // options: as `trm cargo test`, trm would take `--raw`, `--help` would succeed and
    // `cargo check` would run
    for (chain, call) in [
        (
            "cargo test --r''aw --help && cargo check",
            "test --raw --help\n",
        ),
        (
            "cargo test 'a -- b' --raw --help foo* && cargo check",
            "test a -- b --raw --help foo*\n",
        ),
        // Beside a file named `--raw`, the glob is that flag: the real `cat` rejects it
        ("cat --r[[:alpha:]]w file && cargo check", ""),
    ] {
        for mode in ["default", "auto"] {
            let out = claude_hook(Some(mode), chain);
            let rewritten = out
            .trim_end()
            .strip_prefix(
                "{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"updatedInput\":{\"command\":\"",
            )
            .and_then(|rest| rest.strip_suffix("\"}}}"))
            .unwrap_or_else(|| panic!("{mode}: {out}"));
            let _ = fs::remove_file(&calls);
            let status = Command::new("bash")
                .args(["-c", rewritten])
                .current_dir(&dir)
                .env(
                    "PATH",
                    format!("{}:{}:/usr/bin:/bin", bin.display(), trm_dir.display()),
                )
                .env("TRM_NO_TELEMETRY", "1")
                .env("TRM_HOME", dir.join("home"))
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(!status.success(), "{mode}: {rewritten}");
            assert_eq!(
                fs::read_to_string(&calls).unwrap_or_default(),
                call,
                "{mode}: {rewritten}"
            );
        }
    }
}

#[test]
fn the_claude_hook_in_auto_mode_rewrites_only_builds_tests_and_git_history() {
    let hook = claude_hook;
    // Auto mode voids the other calls in a response with a rewritten one: only commands
    // trm shortens a lot are worth that
    assert!(hook(Some("auto"), "cargo test").contains("trm cargo test"));
    assert!(hook(Some("auto"), "git diff").contains("trm git diff"));
    assert_eq!(hook(Some("auto"), "ls -l"), "");
    for mode in [
        None,
        Some("default"),
        Some("plan"),
        Some("acceptEdits"),
        Some("dontAsk"),
        Some("bypassPermissions"),
    ] {
        assert!(
            hook(mode, "cargo test").contains("trm cargo test"),
            "{mode:?}"
        );
        assert!(hook(mode, "ls -l").contains("\"trm ls -l\""), "{mode:?}");
        // The real tool prints the same
        assert_eq!(hook(mode, "cat Cargo.toml"), "", "{mode:?}");
    }
}

#[test]
fn doctor_explains_the_hook_in_auto_mode_and_stale_rules() {
    let home = temp_dir("doctor_auto_mode");
    let run = |args: &[&str]| {
        let out = trm_command()
            .env("TRM_HOME", &home)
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
    let note = "in Auto (your default) only cargo, swift and git diff/show/log";
    let settings = home.join(".claude/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    // No hook, even with auto as the default: nothing to explain
    fs::write(&settings, r#"{"permissions":{"defaultMode":"auto"}}"#).unwrap();
    let doctor = run(&["doctor"]);
    assert!(!doctor.contains(note));
    assert!(!doctor.contains("claude hook modes"));
    fs::remove_file(&settings).unwrap();

    run(&["install", "--hook", "--only", "claude"]);
    assert!(!run(&["doctor"]).contains(note));
    for (mode, noted) in [
        ("auto", true),
        ("default", false),
        ("acceptEdits", false),
        ("plan", false),
    ] {
        let original = fs::read_to_string(&settings).unwrap();
        let with_mode = original.replacen(
            '{',
            &format!("{{\"permissions\":{{\"defaultMode\":\"{mode}\"}},"),
            1,
        );
        fs::write(&settings, with_mode).unwrap();
        let doctor = run(&["doctor"]);
        assert_eq!(doctor.contains(note), noted, "{mode}: {doctor}");
        assert_eq!(
            doctor.contains(
                "rewrites in Manual, Accept edits and Plan; in Auto only cargo, swift and git diff/show/log"
            ),
            !noted,
            "{mode}: {doctor}"
        );
        assert_eq!(doctor.matches("claude hook modes").count(), 1, "{doctor}");
        fs::write(&settings, original).unwrap();
    }

    // Rules written by an older version are said to be out of date, and a reinstall clears it
    let rules = home.join(".claude/CLAUDE.md");
    assert!(run(&["doctor"]).contains("installed cleanly"));
    let current = fs::read_to_string(&rules).unwrap();
    fs::write(&rules, current.replace("MANDATORY", "OLD WORDING")).unwrap();
    let doctor = run(&["doctor"]);
    assert!(
        doctor.contains("out of date — run 'trm install'"),
        "{doctor}"
    );
    run(&["install", "--only", "claude"]);
    assert!(run(&["doctor"]).contains("installed cleanly"));
    // Text the user wrote around the block is theirs
    let installed = fs::read_to_string(&rules).unwrap();
    let range_rule = installed
        .lines()
        .find(|line| line.contains("for code files over 260 lines"))
        .unwrap();
    assert!(range_rule.contains("`trm read FILE -r A-B`"));
    assert!(installed.contains("Never pipe `trm` output"));
    assert!(!installed.contains("`trm grep <pattern> <path>`"));
    fs::write(
        &rules,
        format!("my own rules\n\n{installed}\nmore of mine\n"),
    )
    .unwrap();
    assert!(run(&["doctor"]).contains("installed cleanly"));
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn doctor_tells_damaged_stale_and_current_rules_apart() {
    let home = temp_dir("doctor_rule_states");
    let rules = home.join(".claude/CLAUDE.md");
    let run = |args: &[&str]| {
        let out = trm_command()
            .env("TRM_HOME", &home)
            .args(args)
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let claude_line = |doctor: &str| {
        doctor
            .lines()
            .find(|line| line.contains("claude ") && line.contains("] claude"))
            .unwrap_or_else(|| panic!("no claude line: {doctor}"))
            .to_string()
    };
    assert!(run(&["install", "--only", "claude"]).0);
    let current = fs::read_to_string(&rules).unwrap();
    assert!(claude_line(&run(&["doctor"]).1).contains("installed cleanly"));

    let end = "<!-- trm:end -->";
    for (label, broken) in [
        ("missing end", current.replace(end, "")),
        ("missing start", current.replace("<!-- trm:start -->", "")),
        ("duplicated block", format!("{current}\n{current}")),
        ("end before start", {
            let (start, rest) = current.split_once('\n').unwrap();
            format!("{end}\n{rest}\n{start}")
        }),
    ] {
        fs::write(&rules, &broken).unwrap();
        let line = claude_line(&run(&["doctor"]).1);
        assert!(line.contains("damaged"), "{label}: {line}");
        assert!(!line.contains("installed cleanly"), "{label}: {line}");
        assert!(!line.contains("out of date"), "{label}: {line}");
        // The installer refuses the same file, and says so
        let (ok, _, err) = run(&["install", "--only", "claude"]);
        assert!(!ok && err.contains("left unchanged"), "{label}: {err}");
        assert_eq!(fs::read_to_string(&rules).unwrap(), broken, "{label}");
    }

    // A stale block is not a damaged one, and a reinstall fixes it
    fs::write(&rules, current.replace("MANDATORY", "OLD WORDING")).unwrap();
    let line = claude_line(&run(&["doctor"]).1);
    assert!(
        line.contains("out of date") && !line.contains("damaged"),
        "{line}"
    );
    assert!(run(&["install", "--only", "claude"]).0);
    assert!(claude_line(&run(&["doctor"]).1).contains("installed cleanly"));

    // A file with no block at all
    fs::write(&rules, "my own rules\n").unwrap();
    assert!(claude_line(&run(&["doctor"]).1).contains("no trm block"));
    let _ = fs::remove_dir_all(&home);
}

/// The `PATH` with this trm on it, as where it is installed.
fn path_with_trm() -> std::ffi::OsString {
    let bin = std::path::Path::new(trm_bin()).parent().unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::join_paths(std::iter::once(bin.to_path_buf()).chain(std::env::split_paths(&path)))
        .unwrap()
}

/// Runs trm in this home and gives the exit, stdout and stderr.
fn at_home(home: &std::path::Path, args: &[&str]) -> (bool, String, String) {
    run_at_home(home, &[], args)
}

fn run_at_home(
    home: &std::path::Path,
    vars: &[(&str, &std::path::Path)],
    args: &[&str],
) -> (bool, String, String) {
    let out = trm_command()
        .env("TRM_HOME", home)
        .env("HOME", home)
        .env("PATH", path_with_trm())
        .envs(vars.iter().copied())
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn the_claude_hook_returns_every_field_of_the_tool_input() {
    let input = r#"{"tool_name":"Bash","tool_input":{"timeout":600000,"command":"cargo build","run_in_background":true,"dangerouslyDisableSandbox":false,"description":"x"}}"#;
    let mut child = trm_command()
        .args(["hook", "claude"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"updatedInput\":{\"timeout\":600000,\"command\":\"trm cargo build\",\"run_in_background\":true,\"dangerouslyDisableSandbox\":false,\"description\":\"x\"}}}\n"
    );
}

#[test]
fn a_claude_hook_written_by_hand_is_recognized() {
    let home = temp_dir("claude_hook_spellings");
    let claude = home.join(".claude");
    let settings = claude.join("settings.json");
    let script = claude.join("hooks/trm-rewrite.sh");
    let path = script.display().to_string();
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    let write = |matcher: &str, command: &str| {
        let command = command.replace('"', "\\\"");
        fs::write(
            &settings,
            format!(
                r#"{{"hooks":{{"PreToolUse":[{{{matcher}"hooks":[{{"type":"command","command":"{command}"}}]}}]}}}}"#
            ),
        )
        .unwrap();
    };
    let quoted = format!("'{path}'");
    let spellings = [
        quoted.clone(),
        path.clone(),
        format!("\"{path}\""),
        format!("bash {path}"),
        "~/.claude/hooks/trm-rewrite.sh".into(),
        "bash ~/.claude/hooks/trm-rewrite.sh".into(),
        "$HOME/.claude/hooks/trm-rewrite.sh".into(),
        "\"$HOME/.claude/hooks/trm-rewrite.sh\"".into(),
        "\"$HOME\"/.claude/hooks/trm-rewrite.sh".into(),
        "sh \"${HOME}/.claude/hooks/trm-rewrite.sh\"".into(),
        "trm hook claude".into(),
        format!("'{}' hook claude", trm_bin()),
    ];
    let matchers = [
        "",
        r#""matcher":"","#,
        r#""matcher":"*","#,
        r#""matcher":"Bash","#,
        r#""matcher":"Bash|Write","#,
        r#""matcher":"Write, Bash","#,
    ];
    let cases = matchers
        .iter()
        .map(|matcher| (*matcher, &quoted))
        .chain(spellings.iter().map(|command| (matchers[3], command)));
    for (matcher, command) in cases {
        write(matcher, command);
        fs::write(&script, "#!/bin/sh\n").unwrap();
        let before = fs::read_to_string(&settings).unwrap();
        // It runs for Bash, so another entry would run it twice
        let (ok, _, err) = at_home(&home, &["install", "--hook", "--only", "claude"]);
        assert!(ok, "{err}");
        assert_eq!(fs::read_to_string(&settings).unwrap(), before);
        let doctor = at_home(&home, &["doctor"]).1;
        assert!(doctor.contains("[ok ] claude hook settings"), "{doctor}");
        assert!(doctor.contains("claude hook modes"), "{doctor}");

        let (ok, out, err) = at_home(&home, &["uninstall", "--only", "claude"]);
        assert!(ok && out.contains("trm rules removed."), "{out}{err}");
        assert!(!script.exists());
        let left = fs::read_to_string(&settings).unwrap_or_default();
        assert!(!left.contains("trm"), "{matcher} {command}: {left}");
        for backup in backups_beside(&settings) {
            fs::remove_file(backup).unwrap();
        }
    }

    // A pattern, or another tool, may not run it for Bash: it moves to an entry that does
    for matcher in ["^Bash$", "Write", "Bash.*", "BashOutput"] {
        write(&format!(r#""matcher":"{matcher}","#), &quoted);
        let doctor = at_home(&home, &["doctor"]).1;
        assert!(
            doctor.contains("under a matcher other than Bash"),
            "{doctor}"
        );
        assert!(!doctor.contains("claude hook modes"), "{doctor}");
        assert!(at_home(&home, &["install", "--hook", "--only", "claude"]).0);
        let after = fs::read_to_string(&settings).unwrap();
        assert_eq!(after.matches("trm-rewrite.sh").count(), 1, "{after}");
        assert!(after.contains(r#""matcher": "Bash""#), "{after}");
    }
    fs::remove_dir_all(home).unwrap();
}

/// A trm that moved, as from Cargo's folder to Homebrew, leaves an entry that always fails.
#[test]
fn a_claude_hook_whose_program_is_gone_is_replaced() {
    let home = temp_dir("claude_hook_gone");
    let folder = home.join("cc");
    let settings = folder.join("settings.json");
    let script = folder.join("hooks/trm-rewrite.sh");
    let vars = [("CLAUDE_CONFIG_DIR", folder.as_path())];
    fs::create_dir_all(&folder).unwrap();
    // The script of the usual folder is not kept up to date while another folder is in use
    for command in [
        "/old/bin/trm hook claude",
        "~/.cargo/bin/trm hook claude",
        "target/trm hook claude",
        "~/.claude/hooks/trm-rewrite.sh",
    ] {
        for own_too in [false, true] {
            let own = if own_too {
                format!(
                    r#"{{"type":"command","command":"'{}'"}},"#,
                    script.display()
                )
            } else {
                String::new()
            };
            fs::write(
                &settings,
                format!(
                    r#"{{"hooks":{{"PreToolUse":[{{"matcher":"Bash","hooks":[{own}{{"type":"command","command":"{command}"}}]}}]}}}}"#
                ),
            )
            .unwrap();
            let doctor = run_at_home(&home, &vars, &["doctor"]).1;
            assert!(
                doctor.contains(
                    "[fix] claude hook settings   settings.json names trm by a path that is gone"
                ),
                "{command}: {doctor}"
            );
            assert!(!doctor.contains("claude hook modes"), "{doctor}");

            let install = ["install", "--hook", "--only", "claude"];
            let (ok, out, err) = run_at_home(&home, &vars, &install);
            assert!(ok && !out.contains("unchanged  "), "{out}{err}");
            let after = fs::read_to_string(&settings).unwrap();
            assert!(!after.contains(command), "{after}");
            assert_eq!(after.matches(r#""command": "#).count(), 1, "{after}");
            assert!(after.contains(&format!("'{}'", script.display())));
            let doctor = run_at_home(&home, &vars, &["doctor"]).1;
            assert!(doctor.contains("claude hook modes"), "{doctor}");
        }
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn uninstall_keeps_the_claude_script_while_something_unknown_names_it() {
    let home = temp_dir("claude_script_named");
    let claude = home.join(".claude");
    let settings = claude.join("settings.json");
    let script = claude.join("hooks/trm-rewrite.sh");
    assert!(at_home(&home, &["install", "--hook", "--only", "claude"]).0);
    let named = r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"X=1 ~/.claude/hooks/trm-rewrite.sh | tee log"}]}]}}"#;
    let broken = r#"{"hooks":{"PreToolUse":[{"command":"~/.claude/hooks/trm-rewrite.sh"},]}}"#;
    let direct = r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"X=1 trm hook claude"}]}]}}"#;
    for (text, why) in [
        (direct, "still names trm's hook"),
        (named, "still names trm's hook"),
        (broken, "cannot parse"),
    ] {
        fs::write(&settings, text).unwrap();
        let doctor = at_home(&home, &["doctor"]).1;
        assert!(doctor.contains("[fix] claude hook settings"), "{doctor}");
        assert!(!doctor.contains("not configured"), "{doctor}");
        for dry_run in [true, false] {
            let mut args = vec!["uninstall", "--only", "claude"];
            args.extend(dry_run.then_some("--dry-run"));
            let (ok, out, err) = at_home(&home, &args);
            assert!(!ok && err.contains(why), "{err}");
            assert!(!out.contains("trm rules removed."), "{out}");
            assert!(script.exists());
            assert_eq!(fs::read_to_string(&settings).unwrap(), text);
            // The rules go all the same
            assert_eq!(claude.join("CLAUDE.md").exists(), dry_run && text == direct);
        }
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn settings_without_a_trm_hook_do_not_stop_an_uninstall() {
    let home = temp_dir("settings_without_hook");
    let claude = home.join(".claude");
    let settings = claude.join("settings.json");
    fs::create_dir_all(&claude).unwrap();
    for text in [
        "",
        "\n",
        r#"{"x":12345678901234567890}"#,
        "{\"a\":1, // mine\n}",
        "[]",
        r#"{"hooks":[]}"#,
    ] {
        assert!(at_home(&home, &["install", "--only", "claude"]).0);
        fs::write(&settings, text).unwrap();
        let (ok, out, err) = at_home(&home, &["uninstall"]);
        assert!(ok && out.contains("trm rules removed."), "{text:?}: {err}");
        assert!(!claude.join("CLAUDE.md").exists());
        assert_eq!(fs::read_to_string(&settings).unwrap(), text);
    }
    // An empty file holds no settings yet
    fs::write(&settings, "").unwrap();
    let (ok, _, err) = at_home(&home, &["install", "--hook", "--only", "claude"]);
    assert!(ok, "{err}");
    assert!(
        fs::read_to_string(&settings)
            .unwrap()
            .contains("trm-rewrite.sh")
    );
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_bad_file_of_one_agent_does_not_stop_the_others() {
    let home = temp_dir("one_bad_agent");
    for folder in [".codex", ".gemini", ".claude", ".pi"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    let codex = home.join(".codex/AGENTS.md");
    let pi = home.join(".pi/agent/AGENTS.md");
    let claude = home.join(".claude/CLAUDE.md");
    assert!(at_home(&home, &["install"]).0);
    let damaged = "<!-- trm:start -->\nmine\n";
    fs::write(&codex, damaged).unwrap();
    fs::write(&pi, damaged).unwrap();
    for (command, installed) in [("uninstall", false), ("install", true)] {
        let (ok, out, err) = at_home(&home, &[command]);
        assert!(!ok, "{out}");
        for path in [&codex, &pi] {
            assert!(err.contains(&path.display().to_string()), "{err}");
            assert_eq!(fs::read_to_string(path).unwrap(), damaged);
        }
        assert_eq!(claude.exists(), installed, "{out}");
        assert_eq!(home.join(".gemini/config/GEMINI.md").exists(), installed);
        assert!(!out.contains("trm rules"), "{out}");
    }
    fs::remove_dir_all(home).unwrap();
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_written_is_told_before_anything_changes() {
    use std::os::unix::fs::PermissionsExt;
    let home = temp_dir("read_only_rules");
    let rules = home.join(".codex/AGENTS.md");
    let settings = home.join(".claude/settings.json");
    fs::create_dir_all(rules.parent().unwrap()).unwrap();
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let old = "mine\n\n<!-- trm:start -->\nold\n<!-- trm:end -->\n";
    for (path, text, agent) in [(&rules, old, "codex"), (&settings, "{}", "claude")] {
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o444)).unwrap();
        for extra in [&["--dry-run"][..], &[]] {
            let mut args = vec!["install", "--hook", "--only", agent];
            args.extend(extra);
            let (ok, _, err) = at_home(&home, &args);
            // As root every file can be written
            if fs::OpenOptions::new().write(true).open(path).is_err() {
                assert!(!ok && err.contains("cannot write"), "{args:?}: {err}");
                assert_eq!(fs::read_to_string(path).unwrap(), text);
                assert!(backups_beside(path).is_empty(), "{args:?}");
            }
        }
    }
    fs::remove_dir_all(home).unwrap();
}

/// Every file is written beside the old one first, so the folder must allow it too.
#[cfg(unix)]
#[test]
fn a_dry_run_tells_what_the_real_run_cannot_write() {
    use std::os::unix::fs::PermissionsExt;
    let home = temp_dir("read_only_folder");
    let claude = home.join(".claude");
    let install = ["install", "--hook", "--only", "claude"];
    let uninstall = ["uninstall", "--only", "claude"];
    let fails = |args: &[&str], file: &str| {
        for extra in [&["--dry-run"][..], &[]] {
            let (ok, out, err) = at_home(&home, &[args, extra].concat());
            let named = err.contains(&claude.join(file).display().to_string());
            assert!(!ok && named, "{args:?} {extra:?}: {out}{err}");
        }
    };
    fs::create_dir_all(&claude).unwrap();
    // Not a folder, and then a link to nowhere
    fs::write(claude.join("hooks"), "").unwrap();
    fails(&install, "hooks/trm-rewrite.sh");
    fs::remove_file(claude.join("hooks")).unwrap();
    std::os::unix::fs::symlink(home.join("nowhere"), claude.join("hooks")).unwrap();
    fails(&install, "hooks/trm-rewrite.sh");
    fs::remove_file(claude.join("hooks")).unwrap();
    assert_eq!(fs::read_dir(&claude).unwrap().count(), 0);

    let mode = |mode| fs::set_permissions(&claude, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o555);
    // As root every folder can be written
    if fs::write(claude.join("x"), "").is_err() {
        fails(&install, "");
        mode(0o755);
        fs::write(claude.join("CLAUDE.md"), "me\n").unwrap();
        fs::write(claude.join("settings.json"), "{\"model\":\"x\"}\n").unwrap();
        mode(0o555);
        fails(&install, "");
        mode(0o755);
        assert!(at_home(&home, &install).0);
        mode(0o555);
        fails(&uninstall, "CLAUDE.md");
    }
    mode(0o755);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn install_then_uninstall_gives_every_rule_file_back_byte_for_byte() {
    let home = temp_dir("rules_round_trip");
    let repo = home.join("repo");
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();
    let rules = home.join(".codex/AGENTS.md");
    let map = |action: &str| {
        let out = trm_command()
            .env("TRM_HOME", &home)
            .current_dir(&repo)
            .args(["map", action])
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
    };
    for text in [
        "",
        "# P\ntext",
        "# P\r\ntext\r\n",
        "# P  \n\n\n",
        "\n",
        "- ```sh\n  npm test\n  ```\n",
    ] {
        fs::write(&rules, text).unwrap();
        assert!(
            at_home(&home, &["install", "--only", "codex"]).0,
            "{text:?}"
        );
        assert!(
            at_home(&home, &["doctor"])
                .1
                .contains("codex        installed cleanly")
        );
        assert!(at_home(&home, &["uninstall", "--only", "codex"]).0);
        assert_eq!(fs::read_to_string(&rules).unwrap(), text);

        fs::write(repo.join("CLAUDE.md"), text).unwrap();
        map("on");
        map("on");
        assert!(
            fs::read_to_string(repo.join("CLAUDE.md"))
                .unwrap()
                .contains("`trm map`")
        );
        map("off");
        assert_eq!(fs::read_to_string(repo.join("CLAUDE.md")).unwrap(), text);
        assert!(!repo.join("AGENTS.md").exists());
    }
    // Text added below the block is the user's too, with its indentation
    fs::remove_file(&rules).unwrap();
    assert!(at_home(&home, &["install", "--only", "codex"]).0);
    let mine = "\n    indented code\n    more\n\nend\n";
    let installed = fs::read_to_string(&rules).unwrap();
    fs::write(&rules, installed + mine).unwrap();
    assert!(at_home(&home, &["uninstall", "--only", "codex"]).0);
    assert_eq!(fs::read_to_string(&rules).unwrap(), mine);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn a_settings_file_is_kept_once_and_one_trm_made_is_removed() {
    let home = temp_dir("settings_backup");
    let settings = home.join(".claude/settings.json");
    let hooks = home.join(".gemini/config/hooks.json");
    let install = ["install", "--hook"];
    for folder in [".claude", ".gemini/config"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    // Made by trm, so gone with it
    assert!(at_home(&home, &install).0);
    assert!(settings.exists() && hooks.exists());
    assert!(at_home(&home, &["uninstall"]).0);
    assert!(!settings.exists() && !hooks.exists());

    // The user's own layout is saved before the first change, and only then
    let own = "{\n    \"model\": \"opus\",\n    \"x\": [1, 2],\n    \"b\": 1.0\n}";
    for text in ["{}", own] {
        for path in [&settings, &hooks] {
            fs::write(path, text).unwrap();
        }
        for _ in 0..2 {
            let (ok, out, err) = at_home(&home, &install);
            assert!(ok, "{err}");
            for path in [&settings, &hooks] {
                let backups = backups_beside(path);
                assert_eq!(backups.len(), 1, "{out}");
                assert_eq!(fs::read_to_string(&backups[0]).unwrap(), text);
            }
            let (ok, _, err) = at_home(&home, &["uninstall"]);
            assert!(ok, "{err}");
            let left = fs::read_to_string(&settings).unwrap();
            assert!(!left.contains("trm") && left.contains("opus") == (text == own));
            assert_eq!(fs::read_to_string(&hooks).unwrap(), left);
        }
        for path in [&settings, &hooks] {
            fs::remove_file(&backups_beside(path)[0]).unwrap();
        }
    }
    fs::remove_dir_all(home).unwrap();
}

#[cfg(unix)]
#[test]
fn linked_settings_stay_links() {
    use std::os::unix::fs::symlink;
    let home = temp_dir("linked_settings");
    let dot = home.join("dot");
    for folder in [".claude", ".gemini/config", "dot"] {
        fs::create_dir_all(home.join(folder)).unwrap();
    }
    let links = [
        (
            home.join(".claude/settings.json"),
            dot.join("s/settings.json"),
        ),
        (
            home.join(".gemini/config/hooks.json"),
            dot.join("hooks.json"),
        ),
    ];
    for (link, target) in &links {
        symlink(target, link).unwrap();
    }
    // They point nowhere yet: no settings, so nothing to take out, and a place to write to
    let (ok, _, err) = at_home(&home, &["uninstall"]);
    assert!(ok, "{err}");
    for before in ["nothing", "{}"] {
        if before == "{}" {
            for (_, target) in &links {
                fs::write(target, before).unwrap();
            }
        }
        let (ok, _, err) = at_home(&home, &["install", "--hook"]);
        assert!(ok, "{err}");
        for (link, target) in &links {
            assert!(link.is_symlink());
            assert!(fs::read_to_string(target).unwrap().contains("trm"));
        }
        assert!(at_home(&home, &["doctor"]).1.contains("[ok ] agy hook"));
        let (ok, _, err) = at_home(&home, &["uninstall"]);
        assert!(ok, "{err}");
        for (link, target) in &links {
            assert!(link.is_symlink());
            assert_eq!(fs::read_to_string(target).unwrap().trim(), "{}");
        }
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn doctor_calls_a_hook_active_only_when_it_can_run() {
    let home = temp_dir("doctor_hook_states");
    let settings = home.join(".claude/settings.json");
    let script = home.join(".claude/hooks/trm-rewrite.sh");
    let hooks = home.join(".gemini/config/hooks.json");
    fs::create_dir_all(home.join(".gemini")).unwrap();
    let install = || assert!(at_home(&home, &["install", "--hook", "--only", "claude"]).0);
    let doctor = || at_home(&home, &["doctor"]).1;
    install();
    assert!(doctor().contains("claude hook modes"));

    // The script and Antigravity's entry run the `trm` on PATH
    let bare = fs::read_to_string(&settings).unwrap();
    let empty = home.join("empty");
    fs::create_dir_all(&empty).unwrap();
    let pathless = || run_at_home(&home, &[("PATH", &empty)], &["doctor"]).1;
    assert!(at_home(&home, &["install", "--hook", "--only", "agy"]).0);
    let quoted = format!("\"'{}'\"", script.display());
    for command in [quoted.as_str(), "\"trm hook claude\""] {
        fs::write(&settings, bare.replace(&quoted, command)).unwrap();
        let doctor = pathless();
        for line in [
            "[fix] claude hook settings   configured, but it runs 'trm', which is not on PATH",
            "[fix] agy hook     installed, but it runs 'trm', which is not on PATH",
        ] {
            assert!(doctor.contains(line), "{doctor}");
        }
        assert!(!doctor.contains("claude hook modes"), "{doctor}");
        assert!(!doctor.contains("active"), "{doctor}");
    }
    // A full path does without
    let program = format!("\"{} hook claude\"", trm_bin());
    fs::write(&settings, bare.replace(&quoted, &program)).unwrap();
    assert!(pathless().contains("claude hook modes"));
    fs::write(&settings, bare).unwrap();

    fs::remove_file(&script).unwrap();
    let missing = doctor();
    assert!(
        missing
            .contains("[fix] claude hook            settings.json runs a script that is missing"),
        "{missing}"
    );
    assert!(!missing.contains("claude hook modes"), "{missing}");

    fs::write(&script, "").unwrap();
    let empty = doctor();
    assert!(
        empty.contains("[fix] claude hook            script is not the one"),
        "{empty}"
    );
    assert!(!empty.contains("claude hook modes"), "{empty}");

    install();
    let on = fs::read_to_string(&settings).unwrap();
    fs::write(
        &settings,
        on.replacen('{', "{\"disableAllHooks\": true,", 1),
    )
    .unwrap();
    let off = doctor();
    assert!(
        off.contains("[fix] claude hook settings   \"disableAllHooks\""),
        "{off}"
    );
    assert!(!off.contains("claude hook modes"), "{off}");

    assert!(at_home(&home, &["install", "--hook", "--only", "agy"]).0);
    let current = fs::read_to_string(&hooks).unwrap();
    assert!(doctor().contains("[ok ] agy hook     active"));
    for (text, line) in [
        (
            r#"{"trm-rewrite":{}}"#.to_string(),
            "[fix] agy hook     the entry in",
        ),
        (
            current.replace("trm hook agy", "/old/trm hook agy"),
            "[fix] agy hook     the entry in",
        ),
        (
            r#"{"note":"see trm-rewrite"}"#.to_string(),
            "[---] agy hook     not installed",
        ),
        (
            "not json trm-rewrite".to_string(),
            "[fix] agy hook     cannot verify hooks",
        ),
    ] {
        fs::write(&hooks, &text).unwrap();
        let doctor = doctor();
        assert!(doctor.contains(line), "{text}: {doctor}");
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn setup_follows_the_folders_codex_and_claude_are_told_to_use() {
    let home = temp_dir("moved_agent_folders");
    let (codex, claude) = (home.join("cx"), home.join("cc"));
    for folder in [&codex, &claude, &home.join(".codex"), &home.join(".claude")] {
        fs::create_dir_all(folder).unwrap();
    }
    let run = |args: &[&str]| {
        let out = trm_command()
            .env("TRM_HOME", &home)
            .env("CODEX_HOME", &codex)
            .env("CLAUDE_CONFIG_DIR", &claude)
            .env("PATH", path_with_trm())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };
    run(&["install", "--hook"]);
    let script = claude.join("hooks/trm-rewrite.sh");
    for path in [&codex.join("AGENTS.md"), &claude.join("CLAUDE.md"), &script] {
        assert!(path.exists(), "{}", path.display());
    }
    let settings = fs::read_to_string(claude.join("settings.json")).unwrap();
    assert!(
        settings.contains(&format!("'{}'", script.display())),
        "{settings}"
    );
    for folder in [".codex", ".claude"] {
        assert_eq!(fs::read_dir(home.join(folder)).unwrap().count(), 0);
    }
    let doctor = run(&["doctor"]);
    assert_eq!(doctor.matches("installed cleanly").count(), 2, "{doctor}");
    assert!(doctor.contains("claude hook modes"), "{doctor}");
    // Without the variables these are not the folders in use, nor with empty ones
    assert!(!at_home(&home, &["doctor"]).1.contains("installed cleanly"));
    run(&["uninstall"]);
    assert!(!codex.join("AGENTS.md").exists() && !script.exists());
    fs::remove_dir_all(home).unwrap();
}

/// Up to 0.3.42 trm wrote to the usual folders whatever the variables said.
#[test]
fn uninstall_also_cleans_the_usual_folders_when_others_are_in_use() {
    let home = temp_dir("moved_after_install");
    let (codex, claude) = (home.join("cx"), home.join("cc"));
    let vars = [
        ("CODEX_HOME", codex.as_path()),
        ("CLAUDE_CONFIG_DIR", claude.as_path()),
    ];
    let usual = home.join(".claude");
    for folder in [&codex, &claude, &home.join(".codex"), &usual] {
        fs::create_dir_all(folder).unwrap();
    }
    let holds_trm =
        |file: &std::path::Path| fs::read_to_string(file).is_ok_and(|text| text.contains("trm"));
    let files = [
        home.join(".codex/AGENTS.md"),
        usual.join("CLAUDE.md"),
        usual.join("settings.json"),
        usual.join("hooks/trm-rewrite.sh"),
        codex.join("AGENTS.md"),
        claude.join("CLAUDE.md"),
        claude.join("settings.json"),
        claude.join("hooks/trm-rewrite.sh"),
    ];
    let mine = "mine\n";
    fs::write(&files[0], mine).unwrap();
    let install = |both: bool| {
        assert!(at_home(&home, &["install", "--hook"]).0);
        if both {
            assert!(run_at_home(&home, &vars, &["install", "--hook"]).0);
        }
    };
    for both in [false, true] {
        install(both);
        let left = files.iter().filter(|file| holds_trm(file)).count();
        assert_eq!(left, if both { 8 } else { 4 });
        let (ok, out, err) = run_at_home(&home, &vars, &["uninstall"]);
        assert!(ok && out.contains("trm rules removed."), "{out}{err}");
        for file in &files {
            assert!(!holds_trm(file), "{}: {out}", file.display());
        }
        assert_eq!(fs::read_to_string(&files[0]).unwrap(), mine);
    }

    // Copied settings still run the script of the usual folder
    install(false);
    fs::copy(&files[2], &files[6]).unwrap();
    assert!(run_at_home(&home, &vars, &["uninstall"]).0);
    assert!(!holds_trm(&files[6]) && !files[3].exists());

    // So do copies in the usual folder that of the other one, and a link shares one file
    for link in [false, true] {
        assert!(run_at_home(&home, &vars, &["install", "--hook"]).0);
        if link {
            fs::rename(&files[6], &files[2]).unwrap();
            std::os::unix::fs::symlink(&files[2], &files[6]).unwrap();
        } else {
            fs::copy(&files[6], &files[2]).unwrap();
        }
        let shown = run_at_home(&home, &vars, &["uninstall", "--dry-run"]);
        assert!(
            shown.0 && shown.1.contains("cc/hooks/trm-rewrite.sh"),
            "{shown:?}"
        );
        let settings = shown.1.matches("claude-settings").count();
        assert_eq!(settings, if link { 1 } else { 2 }, "{}", shown.1);
        assert!(holds_trm(&files[2]) && files[7].exists());
        let done = run_at_home(&home, &vars, &["uninstall"]);
        assert!(done.0, "{done:?}");
        assert!(!holds_trm(&files[2]) && !holds_trm(&files[6]) && !files[7].exists());
        let _ = fs::remove_file(&files[6]);
        let _ = fs::remove_file(&files[2]);
    }

    // While one of the settings may still name a script, both stay
    install(true);
    fs::write(&files[6], "{ // trm-rewrite.sh\n}").unwrap();
    let (ok, out, err) = run_at_home(&home, &vars, &["uninstall"]);
    assert!(!ok && err.contains("cannot parse"), "{err}");
    assert!(!out.contains("trm rules removed."), "{out}");
    assert!(files[3].exists() && files[7].exists() && !holds_trm(&files[2]));
    fs::remove_file(&files[6]).unwrap();

    // One folder under two names is handled once
    fs::remove_dir_all(&claude).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&usual, &claude).unwrap();
        install(false);
        let (ok, out, err) = run_at_home(&home, &vars, &["uninstall", "--only", "claude"]);
        assert!(ok, "{err}");
        assert_eq!(out.matches("[claude]").count(), 1, "{out}");
        assert!(files[1..4].iter().all(|file| !holds_trm(file)), "{out}");
    }
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn the_cursor_rule_always_starts_with_its_front_matter() {
    let home = temp_dir("cursor_empty_rule");
    let rules = home.join(".cursor/rules/trm.mdc");
    fs::create_dir_all(rules.parent().unwrap()).unwrap();
    for text in ["", "  \n"] {
        fs::write(&rules, text).unwrap();
        for _ in 0..2 {
            assert!(at_home(&home, &["install", "--only", "cursor"]).0);
            let installed = fs::read_to_string(&rules).unwrap();
            assert!(installed.starts_with("---\n"), "{installed}");
            assert!(installed.contains("\nalwaysApply: true\n---\n\n<!-- trm:start -->"));
            assert!(at_home(&home, &["uninstall", "--only", "cursor"]).0);
            assert_eq!(fs::read_to_string(&rules).unwrap(), text);
        }
    }
    fs::remove_dir_all(home).unwrap();
}
