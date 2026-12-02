use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::thread;

fn trm_bin() -> &'static str {
    env!("CARGO_BIN_EXE_trm")
}

/// An empty home for commands that name no other: tests never read the user's
/// transcripts, configuration or telemetry.
fn isolated_command() -> Command {
    let home = std::env::temp_dir().join(format!("trm_test_{}_home", std::process::id()));
    let mut command = Command::new(trm_bin());
    command.env("TRM_HOME", home).env_remove("TRM_AUDIT_DIR");
    command
}

fn trm_command() -> Command {
    let mut command = isolated_command();
    command.env("TRM_NO_TELEMETRY", "1").env(
        "TRM_LOG_PATH",
        std::env::temp_dir().join(format!(
            "trm_test_{}_unused/events.jsonl",
            std::process::id()
        )),
    );
    command
}

fn telemetry_command(log: &std::path::Path) -> Command {
    let mut command = isolated_command();
    command
        .env("TRM_LOG_PATH", log)
        .env_remove("TRM_NO_TELEMETRY");
    command
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("trm_test_{}_{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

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
fn swift_nested_comments_and_strings_preserved() {
    let dir = temp_dir("swift_comments");
    let file = dir.join("Sample.swift");
    let src = r#"import Foundation

/// Doc comment that must stay in minimal mode.
// Regular comment to strip
/* Outer comment
   /* Nested comment */
   still inside outer comment
*/
// MARK: - Networking
struct Client {
    let url = "https://example.com/api/*not-a-comment*/"
    // inline comment
    func fetch() -> String {
        return "ok // not a comment"
    }
}
"#;
    fs::write(&file, src).unwrap();

    let out = trm_command()
        .args(["read", file.to_str().unwrap(), "--minimal", "--no-stats"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();

    assert!(stdout.contains("/// Doc comment that must stay in minimal mode."));
    assert!(stdout.contains("// MARK: - Networking"));
    assert!(stdout.contains("https://example.com/api/*not-a-comment*/"));
    assert!(stdout.contains("return \"ok // not a comment\""));
    assert!(!stdout.contains("Regular comment to strip"));
    assert!(!stdout.contains("Nested comment"));
    assert!(!stdout.contains("inline comment"));

    // Aggressive strips doc comments and MARK too
    let agg = trm_command()
        .args(["read", file.to_str().unwrap(), "--aggressive", "--no-stats"])
        .output()
        .unwrap();
    assert!(agg.status.success());
    let agg_out = String::from_utf8(agg.stdout).unwrap();
    assert!(!agg_out.contains("/// Doc comment"));
    assert!(!agg_out.contains("MARK:"));
    assert!(agg_out.contains("https://example.com/api/*not-a-comment*/"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn swift_outline_extracts_types_marks_and_line_ranges() {
    let dir = temp_dir("swift_outline");
    let file = dir.join("BigView.swift");
    let mut src = String::from(
        "import Foundation\nimport SwiftUI\nimport AppKit\n\n// MARK: - Main\n@MainActor\nfinal class ChatStore: ObservableObject {\n",
    );
    src.push_str("    func loadMessages() async {\n");
    for i in 0..10 {
        src.push_str(&format!("        let x{i} = {i}\n"));
    }
    src.push_str("    }\n");
    src.push_str("    private func reset() {\n        print(\"hi\")\n    }\n}\n");
    fs::write(&file, &src).unwrap();

    let out = trm_command()
        .args(["read", file.to_str().unwrap(), "--outline", "--no-stats"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();

    assert!(stdout.contains("// 3 imports (Foundation, SwiftUI, AppKit)"));
    assert!(stdout.contains("// MARK: - Main"));
    assert!(stdout.contains("final class ChatStore: ObservableObject"));
    assert!(stdout.contains("func loadMessages() async"));
    assert!(stdout.contains("private func reset()"));
    assert!(!stdout.contains("let x0 = 0"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn python_comments_docstrings_and_outline() {
    let dir = temp_dir("py_test");
    let file = dir.join("worker.py");
    let src = r#"#!/usr/bin/env python3
import os
from pathlib import Path

# strip me
class Runner:
    """Keeps docstring in minimal, strips in aggressive."""

    def run(self, url: str = "http://x/#frag"):
        # inner comment
        return url
"#;
    fs::write(&file, src).unwrap();

    let min = trm_command()
        .args(["read", file.to_str().unwrap(), "--minimal", "--no-stats"])
        .output()
        .unwrap();
    let min_s = String::from_utf8(min.stdout).unwrap();
    assert!(min_s.contains("#!/usr/bin/env python3"));
    assert!(min_s.contains("Keeps docstring in minimal"));
    assert!(min_s.contains("http://x/#frag"));
    assert!(!min_s.contains("# strip me"));
    assert!(!min_s.contains("# inner comment"));

    let agg = trm_command()
        .args(["read", file.to_str().unwrap(), "--aggressive", "--no-stats"])
        .output()
        .unwrap();
    let agg_s = String::from_utf8(agg.stdout).unwrap();
    assert!(!agg_s.contains("Keeps docstring"));
    assert!(agg_s.contains("http://x/#frag"));

    let outline = trm_command()
        .args(["read", file.to_str().unwrap(), "--outline", "--no-stats"])
        .output()
        .unwrap();
    let out_s = String::from_utf8(outline.stdout).unwrap();
    assert!(out_s.contains("# 2 imports"));
    assert!(out_s.contains("class Runner:"));
    assert!(out_s.contains("def run("));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn range_slicing_and_auto_mode_thresholds() {
    let dir = temp_dir("range_auto");
    let file = dir.join("big.rs");
    let mut src = String::from("use std::io;\nuse std::fs;\n\n");
    for f in 0..40 {
        src.push_str(&format!("// comment for fn_{f}\npub fn fn_{f}() {{\n"));
        for j in 0..8 {
            src.push_str(&format!("    let v{j} = {j};\n"));
        }
        src.push_str("}\n\n");
    }
    fs::write(&file, &src).unwrap();

    // Auto mode on >300 line Rust file -> outline
    let auto_out = trm_command()
        .args(["read", file.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(auto_out.status.success());
    let auto_s = String::from_utf8(auto_out.stdout).unwrap();
    assert!(auto_s.contains("[trm: outline of"));
    assert!(auto_s.contains("pub fn fn_0()"));

    // Explicit range -> raw (keeps comments & exact content; -L adds line numbers)
    let range_out = trm_command()
        .args([
            "read",
            file.to_str().unwrap(),
            "-r",
            "4-10",
            "-L",
            "--no-stats",
        ])
        .output()
        .unwrap();
    assert!(range_out.status.success());
    let range_s = String::from_utf8(range_out.stdout).unwrap();
    assert!(range_s.contains(" 4| // comment for fn_0"));
    assert!(range_s.contains(" 5| pub fn fn_0() {"));
    assert!(!range_s.contains("fn_1"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn binary_file_is_safely_skipped() {
    let dir = temp_dir("binary");
    let file = dir.join("blob.bin");
    fs::write(&file, [0x89, b'P', b'N', b'G', 0x00, 0x01, 0x02]).unwrap();

    let out = trm_command()
        .args(["read", file.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.contains("[trm: binary file"));

    let _ = fs::remove_dir_all(&dir);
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

#[test]
fn audit_counts_adoption_and_ignores_pipes_heredocs_and_sed_edits() {
    let dir = temp_dir("audit");
    let log = dir.join("rollout-test.jsonl");
    let lines = [
        r#"{"type":"event_msg","payload":{"thread_settings":{"model":"gpt-5.4"}}}"#,
        r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"await tools.exec_command({cmd:\"trm read Foo.swift && cat Bar.swift && sed -n '1,50p' Baz.swift\"})"}}"#,
        r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"await tools.exec_command({cmd:\"rg foo | head -n 10 && cat <<EOF > out.txt && sed -i '' 's/a/b/' x.txt && git log --format=%h\"})"}}"#,
    ];
    fs::write(&log, lines.join("\n")).unwrap();

    let out = trm_command()
        .env("TRM_AUDIT_DIR", format!("codex:{}", dir.display()))
        .args(["audit", "--since", "all", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let json = String::from_utf8(out.stdout).unwrap();
    assert!(json.contains("\"trm_read\":1"), "got: {json}");
    assert!(json.contains("\"cat\":1"), "got: {json}");
    assert!(json.contains("\"sed_read\":1"), "got: {json}");
    assert!(
        json.contains("\"head\":0"),
        "piped head should not count: {json}"
    );
    // `rg foo | head` is a pipeline: reported apart from adoption and bypasses
    assert!(json.contains("\"rg\":0"), "got: {json}");
    assert!(
        json.contains("\"piped\":{\"total\":1,\"native\":{\"rg\":1}"),
        "got: {json}"
    );
    assert!(json.contains("\"bypasses\":2"), "got: {json}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn head_tail_and_max_chars_work() {
    let dir = temp_dir("head_tail");
    let file = dir.join("events.jsonl");
    let mut lines = Vec::new();
    for i in 1..=20 {
        lines.push(format!("{{\"line\":{i},\"pad\":\"{}\"}}", "x".repeat(80)));
    }
    fs::write(&file, lines.join("\n")).unwrap();

    let h = trm_command()
        .args([
            "read",
            file.to_str().unwrap(),
            "--head",
            "3",
            "-c",
            "30",
            "--no-stats",
        ])
        .output()
        .unwrap();
    assert!(h.status.success());
    let hs = String::from_utf8(h.stdout).unwrap();
    assert_eq!(hs.lines().count(), 3);
    assert!(hs.contains("\"line\":1"));
    assert!(hs.contains("… [+"));

    let t = trm_command()
        .args(["read", file.to_str().unwrap(), "--tail", "2", "--no-stats"])
        .output()
        .unwrap();
    assert!(t.status.success());
    let ts = String::from_utf8(t.stdout).unwrap();
    assert_eq!(ts.lines().count(), 2);
    assert!(ts.contains("\"line\":19"));
    assert!(ts.contains("\"line\":20"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn quoted_home_path_expands_in_read_command() {
    let home = temp_dir("tilde_home");
    fs::write(home.join(".zshrc"), "quoted home file\n").unwrap();

    let output = trm_command()
        .env_remove("TRM_HOME")
        .env("HOME", &home)
        .args(["read", "~/.zshrc", "--raw", "--no-stats"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "quoted home file\n"
    );
    let _ = fs::remove_dir_all(&home);
}

#[cfg(unix)]
#[test]
fn head_and_tail_read_named_pipes() {
    let dir = temp_dir("named_pipe_slices");
    let fifo = dir.join("events.fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );

    for (args, expected) in [
        (vec!["head", "-n", "2"], "one\ntwo\n"),
        (vec!["tail", "-n", "2"], "two\nthree\n"),
    ] {
        let writer_path = fifo.clone();
        let writer = thread::spawn(move || {
            let mut pipe = fs::OpenOptions::new()
                .write(true)
                .open(writer_path)
                .unwrap();
            pipe.write_all(b"one\ntwo\nthree\n").unwrap();
        });
        let output = trm_command()
            .args(args)
            .arg(&fifo)
            .arg("--no-stats")
            .output()
            .unwrap();
        writer.join().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn tail_streams_procfs_files_that_reject_end_seek() {
    let output = trm_command()
        .args(["tail", "-n", "2", "/proc/self/status", "--no-stats"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap().lines().count(), 2);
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

#[cfg(unix)]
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

#[cfg(unix)]
fn backups_beside(target: &std::path::Path) -> Vec<std::path::PathBuf> {
    fs::read_dir(target.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains(".trm-backup-"))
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
fn streaming_grep_and_tail_follow_print_before_input_ends() {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = temp_dir("streaming");
    fs::write(dir.join("log"), "x first\n").unwrap();
    for args in [
        &["grep", "--no-stats", "--max", "1", "--line-buffered", "x"][..],
        &["grep", "--no-stats", "--max", "5", "x"],
        &["tail", "-f", "log"],
    ] {
        let mut child = trm_command()
            .args(args)
            .current_dir(&dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"x first\n").unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut line = String::new();
            stdout.read_line(&mut line).unwrap();
            let _ = tx.send(line);
        });
        let line = rx.recv_timeout(Duration::from_secs(10));
        let running = child.try_wait().unwrap().is_none();
        child.kill().unwrap();
        child.wait().unwrap();
        reader.join().unwrap();
        assert_eq!(line.as_deref(), Ok("x first\n"), "{args:?}");
        assert!(running, "{args:?} exited early");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn file_aliases_treat_everything_after_double_dash_as_a_file() {
    let dir = temp_dir("double_dash");
    fs::write(dir.join("first.log"), "one\n").unwrap();
    fs::write(dir.join("--follow.log"), "two\n").unwrap();
    fs::write(dir.join("--no-stats"), "three\n").unwrap();
    for args in [
        &["tail", "--no-stats", "--"][..],
        &["head", "--no-stats", "--"],
        &["cat", "--no-stats", "--"],
    ] {
        let out = trm_command()
            .args(args)
            .args(["first.log", "--follow.log", "--no-stats"])
            .current_dir(&dir)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        for expected in ["one", "two", "three"] {
            assert!(text.contains(expected), "{args:?}: {text}");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn head_tail_and_sed_match_the_real_tools_byte_for_byte() {
    let dir = temp_dir("slice_parity");
    let ten: String = (1..=10).map(|i| format!("{i}\n")).collect();
    fs::write(dir.join("f"), &ten).unwrap();
    fs::write(dir.join("g"), "a\nb\n").unwrap();
    // Invalid UTF-8 on an unterminated last line, and a NUL byte
    fs::write(dir.join("bytes"), b"ok\ncaf\xe9").unwrap();
    fs::write(dir.join("nul"), b"a\0b\n").unwrap();
    let log = dir.join("events.jsonl");
    for (tool, args) in [
        ("sed", &["-n", "9p", "g"][..]),
        ("sed", &["-n", "1,2p", "bytes"]),
        ("sed", &["-n", "1p", "missing"]),
        ("head", &["-n", "2", "bytes"]),
        ("head", &["nul"]),
        ("head", &["missing"]),
        ("tail", &["-n", "1", "bytes"]),
        ("tail", &["nul"]),
        ("tail", &["missing"]),
        ("head", &["f"]),
        ("head", &["-n", "3", "f"]),
        ("head", &["-2", "f"]),
        ("head", &["-c", "5", "f"]),
        ("head", &["-n", "0", "f"]),
        ("head", &["-q", "-n2", "f", "g"]),
        ("head", &["-n", "2", "f", "g"]),
        ("tail", &["f"]),
        ("tail", &["-n3", "f"]),
        ("tail", &["-n", "+8", "f"]),
        ("tail", &["-c", "5", "f"]),
        ("tail", &["-r", "f"]),
        ("sed", &["-n", "2,4p", "f"]),
        ("sed", &["-n", "7,$p", "f"]),
        ("sed", &["-n", "1p;9p", "f"]),
        ("sed", &["-n", "-e", "1p", "-e", "9p", "f"]),
        ("sed", &["-n", "5,3p", "f"]),
        ("sed", &["-n", "$p", "f"]),
        ("sed", &["-n", "/7/p", "f"]),
        ("sed", &["-n", "1p", "f", "g"]),
        ("sed", &["s/1/x/", "f"]),
    ] {
        let real = Command::new(tool)
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        // Recording statistics copies the output through trm; --no-stats does not
        for record in [false, true] {
            let mut command = if record {
                telemetry_command(&log)
            } else {
                trm_command()
            };
            command.arg(tool);
            if !record {
                command.arg("--no-stats");
            }
            command.args(args).current_dir(&dir);
            let ours = command.output().unwrap();
            assert_eq!(ours.stdout, real.stdout, "stdout: {tool} {args:?}");
            assert_eq!(ours.stderr, real.stderr, "stderr: {tool} {args:?}");
            assert_eq!(
                ours.status.code(),
                real.status.code(),
                "exit: {tool} {args:?}"
            );
        }
    }
    let events = fs::read_to_string(&log).unwrap();
    assert!(events.contains("\"range\":\"tail:1\""), "{events}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn head_tail_and_sed_expand_quoted_home_paths() {
    let dir = temp_dir("slice_home");
    fs::write(dir.join("input"), "first\n").unwrap();
    for args in [
        &["head", "-n", "1", "~/input"][..],
        &["head", "~/input", "~/input"],
        &["tail", "-n", "1", "--", "~/input"],
        &["sed", "-n", "1p", "~/input"],
    ] {
        let out = trm_command().args(args).env("HOME", &dir).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("first"));
    }
    let _ = fs::remove_dir_all(&dir);
}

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
fn native(dir: &std::path::Path, program: &str, args: &[&str]) -> Vec<u8> {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{program} {args:?}");
    out.stdout
}

#[cfg(unix)]
#[test]
fn saved_files_get_exact_bytes_and_pipes_stay_trimmed() {
    let dir = temp_dir("saved_output");
    let repo = dir.join("repo");
    fs::create_dir_all(&repo).unwrap();
    let source: String = (0..120)
        .map(|i| format!("// note {i}\nfn f{i}() {{\n    let a = {i};\n}}\n"))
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
        (&["git", "status", "-M", "--raw"], "--raw"),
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

#[cfg(unix)]
#[test]
fn untrimmed_and_raw_build_commands_are_the_native_tool() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = temp_dir("build_passthrough");
    // Writes to both streams, then waits for input before it can finish
    for tool in ["cargo", "swift", "swiftc"] {
        let path = dir.join(tool);
        fs::write(
            &path,
            "#!/bin/sh\necho \"out $*\"\necho err >&2\nread line\necho \"got $line\"\nexit 7\n",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let first_line = |stream: Box<dyn std::io::Read + Send>| {
        let (tx, rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let _ = tx.send(line);
            let mut rest = String::new();
            std::io::Read::read_to_string(&mut reader, &mut rest).unwrap();
            rest
        });
        (rx, reader)
    };

    for (args, forwarded) in [
        (&["cargo", "run"][..], "run"),
        (&["cargo", "run", "--", "--raw"], "run -- --raw"),
        (&["cargo", "fmt"], "fmt"),
        (&["cargo", "+nightly", "run"], "+nightly run"),
        (&["cargo", "test", "--raw"], "test"),
        (&["cargo", "--raw", "build"], "build"),
        (&["swift", "run", "tool"], "run tool"),
        (&["swift", "package", "describe"], "package describe"),
        (
            &["swift", "build", "--show-bin-path"],
            "build --show-bin-path",
        ),
        (&["swift", "test", "--raw"], "test"),
        (&["swiftc", "--raw", "a.swift"], "a.swift"),
    ] {
        let mut child = trm_command()
            .args(args)
            .current_dir(&dir)
            .env("PATH", &path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let (out, out_reader) = first_line(Box::new(child.stdout.take().unwrap()));
        let (err, err_reader) = first_line(Box::new(child.stderr.take().unwrap()));
        let wait = Duration::from_secs(10);
        let early = (out.recv_timeout(wait), err.recv_timeout(wait));
        let running = child.try_wait().unwrap().is_none();
        let _ = stdin.write_all(b"typed\n");
        drop(stdin);
        let status = child.wait().unwrap();
        assert_eq!(
            early,
            (Ok(format!("out {forwarded}\n")), Ok("err\n".to_string())),
            "{args:?}"
        );
        assert!(running, "{args:?} had already exited");
        assert_eq!(status.code(), Some(7), "{args:?}");
        assert_eq!(out_reader.join().unwrap(), "got typed\n", "{args:?}");
        assert_eq!(err_reader.join().unwrap(), "", "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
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
        assert_eq!(ours(&trm), real, "{args:?}");
    }
    let short = ours(&["git", "log"]);
    assert!(!short.contains("the body"), "{short}");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn ls_with_directory_sections_is_native_output() {
    let dir = temp_dir("ls_sections");
    for sub in ["d1", "d2", "d1/nested"] {
        fs::create_dir_all(dir.join(sub)).unwrap();
        // Enough entries for the compact forms to be shorter than native output
        for i in 0..90 {
            fs::write(dir.join(sub).join(format!("file{i:02}")), "x").unwrap();
        }
    }
    for args in [
        &["-l", "d1", "d2"][..],
        &["-lR", "d1"],
        &["-l", "-R", "."],
        &["d1", "d2"],
        &["-R", "d1"],
        &["-l", "d1/file00", "d2"],
    ] {
        let real = native(&dir, "ls", args);
        let ours = trm_command()
            .arg("ls")
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(ours.status.success(), "{args:?}");
        assert_eq!(ours.stdout, real, "{args:?}");
    }
    // One directory is still trimmed
    let one = trm_command()
        .args(["ls", "-l", "d2"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(one.stdout.len() < native(&dir, "ls", &["-l", "d2"]).len());
    let _ = fs::remove_dir_all(&dir);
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

#[test]
fn audit_credits_a_hook_rewritten_search_only_to_the_matching_call() {
    let dir = temp_dir("audit_fingerprint");
    let work = dir.join("work");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(work.join("f"), "alpha\n").unwrap();
    let log = dir.join("events.jsonl");
    let session = "11111111-aaaa-bbbb-cccc-000000000001";
    let cwd = fs::canonicalize(&work).unwrap();
    // `alphabet` finds nothing and logs nothing; `alpha`, seconds later, logs one event
    let call = |second: u32, command: &str, folder: Option<&std::path::Path>| {
        let cwd = folder.map_or_else(String::new, |f| format!("\"cwd\":\"{}\",", f.display()));
        format!(
            "{{{cwd}\"timestamp\":\"2020-01-01T00:00:0{second}Z\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":\"{command}\"}}}}]}}}}\n"
        )
    };
    let run_hooked = |args: &[&str]| {
        telemetry_command(&log)
            .env("TRM_AGENT", "claude")
            .env("TRM_SESSION", session)
            .args(args)
            .current_dir(&work)
            .output()
            .unwrap()
    };
    // What the hook runs for `grep alpha f`
    assert!(
        run_hooked(&["grep", "--max", "50", "--max-chars", "180", "alpha", "f"])
            .status
            .success()
    );
    // Put the event five seconds after the first call
    let event = fs::read_to_string(&log).unwrap();
    let (_, rest) = event.split_once(",\"cmd\"").unwrap();
    fs::write(&log, format!("{{\"ts\":1577836805,\"cmd\"{rest}")).unwrap();

    let audit = |lines: String| {
        fs::write(transcripts.join(format!("{session}.jsonl")), lines).unwrap();
        let out = telemetry_command(&log)
            .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
            .args(["audit", "--since", "all", "--bypasses"])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let report =
        audit(call(0, "grep alphabet f", Some(&cwd)) + &call(3, "grep alpha f", Some(&cwd)));
    assert!(report.contains("grep alphabet f"), "{report}");
    assert!(!report.contains("grep alpha f"), "{report}");

    // Without the folder, after `cd`, or with a shell variable, nothing is credited
    for (command, folder) in [
        ("grep alpha f", None),
        ("grep alpha f", Some(dir.as_path())),
        ("grep $PATTERN f", Some(cwd.as_path())),
    ] {
        let report = audit(call(3, command, folder));
        assert!(report.contains(command), "{command} {folder:?}: {report}");
    }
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
fn pipe_all_and_raw_return_every_byte_and_logs_are_opt_in() {
    use std::io::Write;
    use std::process::Stdio;

    let run = |args: &[&str], input: &[u8]| {
        let mut child = trm_command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        let writer = std::thread::spawn(move || stdin.write_all(&input).unwrap());
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        assert!(out.status.success(), "{args:?}");
        out.stdout
    };
    let items: Vec<String> = (0..80)
        .map(|i| format!(r#"{{"id":{i},"payload":"abcdefghijklmnopqrstuvwxyz"}}"#))
        .collect();
    let json = format!("[{}]\n", items.join(","));
    let rows: String = (0..40).map(|i| format!("| {i:<2} |\n")).collect();
    let table = format!("+----+\n| id |\n+----+\n{rows}+----+\n");
    let log = "INFO tick\n".repeat(200);
    let binary = b"a\0b\xff\n".to_vec();
    for input in [json.as_bytes(), table.as_bytes(), log.as_bytes(), &binary] {
        for args in [
            &["pipe", "--all"][..],
            &["pipe", "--raw"],
            &["pipe", "--logs", "--all"],
            &["pipe", "--max-lines", "5", "--all"],
        ] {
            assert_eq!(run(args, input), input, "{args:?}");
        }
    }
    // Log handling only on request; JSON and box tables identify themselves
    assert_eq!(run(&["pipe"], log.as_bytes()), log.as_bytes());
    let merged = String::from_utf8(run(&["pipe", "--logs"], log.as_bytes())).unwrap();
    assert!(merged.contains("INFO tick (x200)"), "{merged}");
    let distinct: String = (0..50).map(|i| format!("event {i}\n")).collect();
    let capped = String::from_utf8(run(&["pipe", "-n", "10"], distinct.as_bytes())).unwrap();
    assert!(capped.contains("omitted"), "{capped}");
    assert_eq!(run(&["pipe"], json.as_bytes()), json.as_bytes());
    assert!(run(&["pipe", "--summary"], json.as_bytes()).len() < json.len());
    assert_eq!(run(&["pipe"], table.as_bytes()), table.as_bytes());
    assert!(run(&["pipe", "--summary"], table.as_bytes()).len() < table.len());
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

#[cfg(unix)]
#[test]
fn plain_cat_is_the_real_cat_for_every_file_and_flag() {
    let dir = temp_dir("cat_exact");
    let log = dir.join("events.jsonl");
    let code: String = (0..150)
        .map(|i| format!("// WHY {i}\nlet v{i} = {i};\n"))
        .collect();
    fs::write(dir.join("large.rs"), &code).unwrap();
    fs::write(
        dir.join("rows.csv"),
        format!("name,n\n{}", "ann,5\n".repeat(150)),
    )
    .unwrap();
    fs::write(
        dir.join("big.json"),
        format!("{{\"k\": \"{}\"}}\n", "x".repeat(20_000)),
    )
    .unwrap();
    fs::write(dir.join("bytes"), b"a\0\tb\n\n\n\ncaf\xe9").unwrap();
    for args in [
        &["large.rs"][..],
        &["rows.csv"],
        &["big.json"],
        &["bytes"],
        &["large.rs", "rows.csv"],
        &["-n", "rows.csv"],
        &["-s", "bytes"],
        &["-t", "-e", "bytes"],
        &["missing"],
        &["--definitely-bad", "bytes"],
    ] {
        let real = Command::new("cat")
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        for record in [false, true] {
            let mut command = if record {
                telemetry_command(&log)
            } else {
                trm_command()
            };
            command.arg("cat");
            if !record {
                command.arg("--no-stats");
            }
            let ours = command.args(args).current_dir(&dir).output().unwrap();
            assert_eq!(ours.stdout, real.stdout, "{args:?} record={record}");
            assert_eq!(ours.stderr, real.stderr, "{args:?} record={record}");
            assert_eq!(ours.status.code(), real.status.code(), "{args:?}");
        }
    }
    // Single files are recorded, as an ordinary use rather than a raw retry
    let events = fs::read_to_string(&log).unwrap();
    let plain = events.lines().next().unwrap();
    assert!(
        plain.contains("large.rs") && plain.contains("\"req_mode\":\"auto\""),
        "{plain}"
    );
    fs::remove_file(&log).unwrap();
    let out = telemetry_command(&log)
        .args(["cat", "--raw", "large.rs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert_eq!(out.stdout, code.as_bytes());
    assert!(
        fs::read_to_string(&log)
            .unwrap()
            .contains("\"req_mode\":\"raw\"")
    );
    // `read` still shortens
    let read = trm_command()
        .args(["read", "large.rs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(read.stdout.len() < code.len());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn hooked_cat_preserves_large_files() {
    use std::io::Write;
    use std::process::Stdio;

    let dir = temp_dir("hooked_cat");
    let source = "// Keep the comment and code exactly as written.\nfn f() {}\n".repeat(200);
    fs::write(dir.join("large.rs"), &source).unwrap();
    let hook = |command: &str| {
        let mut child = trm_command()
            .args(["hook", "claude"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        write!(
            child.stdin.take().unwrap(),
            r#"{{"tool_input":{{"command":"{command}"}}}}"#
        )
        .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let rewritten = hook("cat large.rs");
    assert!(
        rewritten.contains(r#""command":"trm cat large.rs""#),
        "{rewritten}"
    );
    assert!(hook("trm cat large.rs").trim().is_empty());
    let out = trm_command()
        .args(["cat", "large.rs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, source.as_bytes());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn filtered_read_announces_a_single_removed_comment() {
    let dir = temp_dir("short_filter_gap");
    let comment = format!("// {}\n", "explanatory text ".repeat(20));
    fs::write(
        dir.join("f.rs"),
        format!("fn first() {{}}\n{comment}fn second() {{}}\n"),
    )
    .unwrap();
    let out = trm_command()
        .args(["read", "--minimal", "f.rs"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("short-gap omissions: 1"), "{text}");
    assert!(!text.contains("explanatory text"), "{text}");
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
    let _ = fs::remove_dir_all(&dir);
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
fn audit_tracks_rg_and_grep_adoption_without_counting_piped_grep() {
    let dir = temp_dir("audit_rg");
    let log = dir.join("rollout-rg.jsonl");
    let lines = [
        r#"{"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"await tools.exec_command({cmd:\"trm rg foo src/ && rg bar src/ && grep -rn baz src/ && ls -la | grep swift\"})"}}"#,
    ];
    fs::write(&log, lines.join("\n")).unwrap();

    let out = trm_command()
        .env("TRM_AUDIT_DIR", format!("codex:{}", dir.display()))
        .args(["audit", "--since", "all", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let j = String::from_utf8(out.stdout).unwrap();
    assert!(j.contains("\"trm_rg\":1"), "got: {j}");
    assert!(j.contains("\"rg\":1"), "got: {j}");
    assert!(j.contains("\"grep\":1"), "piped grep must not count: {j}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn symbol_jump_and_multi_file_read_work() {
    let dir = temp_dir("sym_multi");
    let f1 = dir.join("Alpha.swift");
    let f2 = dir.join("Beta.swift");
    fs::write(
        &f1,
        "import Foundation\n\nstruct Alpha {\n    func targetOp() -> Int {\n        return 42\n    }\n    func otherOp() -> Int {\n        return 0\n    }\n}\n",
    )
    .unwrap();
    fs::write(&f2, "let beta = 99\n").unwrap();

    // Symbol jump extracts only targetOp raw body
    let sym = trm_command()
        .args(["read", f1.to_str().unwrap(), "-s", "targetOp", "--no-stats"])
        .output()
        .unwrap();
    assert!(sym.status.success());
    let ss = String::from_utf8(sym.stdout).unwrap();
    assert!(ss.contains("[L4-L6]"), "got: {ss}");
    assert!(ss.contains("return 42"), "got: {ss}");
    assert!(!ss.contains("otherOp"), "should not include sibling: {ss}");

    // Multi-file read emits headers and both contents
    let multi = trm_command()
        .args([
            "read",
            f1.to_str().unwrap(),
            f2.to_str().unwrap(),
            "--head",
            "1",
            "--no-stats",
        ])
        .output()
        .unwrap();
    assert!(multi.status.success());
    let ms = String::from_utf8(multi.stdout).unwrap();
    assert!(ms.contains("Alpha.swift <=="), "got: {ms}");
    assert!(ms.contains("Beta.swift <=="), "got: {ms}");
    assert!(ms.contains("import Foundation"));
    assert!(ms.contains("let beta = 99"));

    let _ = fs::remove_dir_all(&dir);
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

    let _ = fs::remove_dir_all(&dir);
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

#[cfg(unix)]
#[test]
fn cargo_retries_match_only_the_previous_same_invocation() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("cargo_retry");
    let other_dir = dir.join("other");
    fs::create_dir_all(&other_dir).unwrap();
    let log = dir.join("events.jsonl");
    let cargo = dir.join("cargo");
    fs::write(
        &cargo,
        concat!(
            "#!/bin/sh\n",
            "printf '%s\\n' 'running 1 test' 'test example::one ... ok' ",
            "'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'\n",
        ),
    )
    .unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();

    let run = |cwd: &std::path::Path, args: &[&str]| {
        let out = telemetry_command(&log)
            .current_dir(cwd)
            .env("PATH", &dir)
            .env("TRM_AGENT", "codex")
            .env("TRM_SESSION", "cargo_retry")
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

    for _ in 0..3 {
        let trimmed = run(&dir, &["cargo", "test"]);
        assert!(!trimmed.contains("example::one"), "{trimmed}");
    }
    for (cwd, args) in [
        (&dir, &["cargo", "test", "--all", "--raw"][..]),
        (&other_dir, &["cargo", "test", "--raw"][..]),
    ] {
        let raw = run(cwd, args);
        assert!(raw.contains("example::one"), "{raw}");
    }
    let unmatched = run(&dir, &["stats", "--json"]);
    assert!(unmatched.contains(r#""trim_misses":0"#), "{unmatched}");

    for _ in 0..2 {
        run(&dir, &["cargo", "test", "--raw"]);
    }
    let matched = run(&dir, &["stats", "--json"]);
    assert!(matched.contains(r#""events":7"#), "{matched}");
    assert!(matched.contains(r#""trim_misses":1"#), "{matched}");

    let legacy_log = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| {
            let (before, fp_and_after) = line.split_once(r#","fp":"#).unwrap();
            let (_, after) = fp_and_after.split_once(r#","lang":"#).unwrap();
            format!(r#"{before},"lang":{after}"#) + "\n"
        })
        .collect::<String>();
    fs::write(&log, legacy_log).unwrap();
    let legacy = run(&dir, &["stats", "--json"]);
    assert!(legacy.contains(r#""events":7"#), "{legacy}");
    assert!(legacy.contains(r#""trim_misses":0"#), "{legacy}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cargo_test_trimming_works_live_and_preserves_summary() {
    // Use an isolated CARGO_TARGET_DIR so the nested `cargo test` never re-links
    // `target/debug/trm` while sibling integration tests are executing it in parallel.
    let target_dir = temp_dir("cargo_trim_target");
    let out = trm_command()
        .env("CARGO_TARGET_DIR", &target_dir)
        .args(["cargo", "test", "--bin", "trm", "--no-stats"])
        .output()
        .unwrap();
    let _ = fs::remove_dir_all(&target_dir);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.contains("test result: ok."), "got: {s}");
    assert!(
        !s.contains("Compiling "),
        "should strip Compiling noise: {s}"
    );
    assert!(
        !s.contains("... ok"),
        "should strip passing test lines: {s}"
    );
}

#[test]
fn stats_resolves_unknown_model_from_session_transcript() {
    let fake_home = temp_dir("model_resolve");
    let log = fake_home.join("events.jsonl");
    let session_id = "test-conv-1234";
    let transcript_dir = fake_home
        .join(".gemini/antigravity-cli/brain")
        .join(session_id)
        .join(".system_generated/logs");
    fs::create_dir_all(&transcript_dir).unwrap();
    fs::write(
        transcript_dir.join("transcript.jsonl"),
        "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-4-neon-medium\"}\n",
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
        out.contains("google/gemini-4-neon-medium"),
        "expected resolved model in stats: {out}"
    );

    let _ = fs::remove_dir_all(&fake_home);
}

#[test]
fn prefix_aliases_cat_head_tail_sed_work() {
    let dir = temp_dir("prefix_aliases");
    let file = dir.join("lines.txt");
    fs::write(&file, "L1\nL2\nL3\nL4\nL5\n").unwrap();

    let sed = trm_command()
        .args(["sed", "-n", "2,4p", file.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(sed.status.success());
    assert_eq!(String::from_utf8(sed.stdout).unwrap(), "L2\nL3\nL4\n");

    let head = trm_command()
        .args(["head", "-n", "2", file.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(head.status.success());
    assert_eq!(String::from_utf8(head.stdout).unwrap(), "L1\nL2\n");

    let tail = trm_command()
        .args(["tail", "-n", "2", file.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(tail.status.success());
    assert_eq!(String::from_utf8(tail.stdout).unwrap(), "L4\nL5\n");

    let cat = trm_command()
        .args(["cat", file.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(cat.status.success());
    assert_eq!(
        String::from_utf8(cat.stdout).unwrap(),
        "L1\nL2\nL3\nL4\nL5\n"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_filters_commands_by_per_line_timestamp() {
    let dir = temp_dir("audit_ts");
    let log = dir.join("rollout-ts.jsonl");
    let lines = [
        // Very old command (2020) — must be excluded by --since 1h
        r#"{"timestamp":"2020-01-01T00:00:00Z","type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"await tools.exec_command({cmd:\"cat old.swift\"})"}}"#,
        // Future/current command (2030) — must be included by --since 1h
        r#"{"timestamp":"2030-01-01T00:00:00Z","type":"response_item","payload":{"type":"custom_tool_call","name":"exec","input":"await tools.exec_command({cmd:\"trm sed -n '1,20p' new.swift\"})"}}"#,
    ];
    fs::write(&log, lines.join("\n")).unwrap();

    let out = trm_command()
        .env("TRM_AUDIT_DIR", format!("codex:{}", dir.display()))
        .args(["audit", "--since", "1h", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let j = String::from_utf8(out.stdout).unwrap();
    assert!(
        j.contains("\"trm_read\":1"),
        "expected trm sed counted: {j}"
    );
    assert!(
        j.contains("\"cat\":0"),
        "expected 2020 cat filtered out: {j}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ls_find_and_ui_once_work() {
    let dir = temp_dir("fs_ui");
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join(".git/objects")).unwrap();
    fs::write(dir.join("src/app.rs"), "fn main() {}\n").unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn hi() {}\n").unwrap();
    fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(dir.join(".git/config"), "[core]\n").unwrap();
    fs::write(dir.join(".git/objects/abc123"), "blob\n").unwrap();

    let ls = trm_command()
        .args(["ls", "-la", dir.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(ls.status.success());
    let ls_s = String::from_utf8(ls.stdout).unwrap();
    assert!(ls_s.contains("dirs ("), "got: {ls_s}");

    let fnd = trm_command()
        .args(["find", dir.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(fnd.status.success());
    let fnd_s = String::from_utf8(fnd.stdout).unwrap();
    assert!(fnd_s.contains("app.rs"), "got: {fnd_s}");
    assert!(!fnd_s.contains(".git/HEAD"), "should hide .git: {fnd_s}");

    let ui = trm_command()
        .env("TRM_LOG_PATH", dir.join("events.jsonl"))
        .args(["ui", "--once"])
        .output()
        .unwrap();
    assert!(ui.status.success());
    let ui_s = String::from_utf8(ui.stdout).unwrap();
    assert!(ui_s.contains("1 Overview"), "got: {ui_s}");
    assert!(ui_s.contains("5 Context"), "got: {ui_s}");
    assert!(ui_s.contains("Net Saved:"), "got: {ui_s}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_auto_expands_focused_matches_to_enclosing_block() {
    let dir = temp_dir("rg_block");
    let file = dir.join("Calc.swift");
    fs::write(
        &file,
        "import Foundation\n\nstruct Calc {\n    func computeSpecial() -> Int {\n        let secret = 42\n        return secret * 2\n    }\n    func unrelated() -> Int {\n        return 0\n    }\n}\n",
    )
    .unwrap();

    // 1 match -> auto-expands to the enclosing `computeSpecial` function body!
    let out = trm_command()
        .args(["rg", "secret", dir.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.contains("[L4-L7] (match L5)"), "got: {s}");
    assert!(s.contains("func computeSpecial() -> Int"), "got: {s}");
    assert!(s.contains("return secret * 2"), "got: {s}");
    assert!(
        !s.contains("unrelated"),
        "should not include sibling fn: {s}"
    );

    let _ = fs::remove_dir_all(&dir);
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

#[test]
fn raw_strings_and_js_regex_literals_survive_comment_stripping() {
    let dir = temp_dir("lexer_edges");

    // Swift raw string #"..."# containing // and /*
    let swift_file = dir.join("Raw.swift");
    fs::write(
        &swift_file,
        "// strip me: this ordinary comment makes filtering worthwhile even with the omission notice\nlet a = #\"keep // and /* inside raw */\"#\nlet b = 2 // trailing\n",
    )
    .unwrap();
    let sw = trm_command()
        .args([
            "read",
            swift_file.to_str().unwrap(),
            "--minimal",
            "--no-stats",
        ])
        .output()
        .unwrap();
    let sw_s = String::from_utf8(sw.stdout).unwrap();
    assert!(sw_s.contains("keep // and /* inside raw */"), "got: {sw_s}");
    assert!(!sw_s.contains("strip me"));
    assert!(!sw_s.contains("trailing"));

    // Rust raw string r#"..."# containing // and /*
    let rs_file = dir.join("raw.rs");
    fs::write(
        &rs_file,
        "// drop this ordinary comment to leave space for the omission notice\nconst S: &str = r#\"http://x /* keep */\"#;\n",
    )
    .unwrap();
    let rs = trm_command()
        .args(["read", rs_file.to_str().unwrap(), "--minimal", "--no-stats"])
        .output()
        .unwrap();
    let rs_s = String::from_utf8(rs.stdout).unwrap();
    assert!(rs_s.contains("http://x /* keep */"), "got: {rs_s}");
    assert!(!rs_s.contains("// drop"));

    // JS regex literal containing // and /* inside character class
    let js_file = dir.join("re.js");
    fs::write(
        &js_file,
        "// comment long enough for filtering to save space even with the omission notice\nconst re = /https?:\\/\\/[a-z/*]+/gi; // inline\n",
    )
    .unwrap();
    let js = trm_command()
        .args(["read", js_file.to_str().unwrap(), "--minimal", "--no-stats"])
        .output()
        .unwrap();
    let js_s = String::from_utf8(js.stdout).unwrap();
    assert!(js_s.contains("/https?:\\/\\/[a-z/*]+/gi;"), "got: {js_s}");
    assert!(!js_s.contains("// inline"));

    let _ = fs::remove_dir_all(&dir);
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
fn multi_symbol_and_fuzzy_symbol_fallback_work() {
    let dir = temp_dir("sym_fuzzy");
    let f = dir.join("Recorder.swift");
    fs::write(
        &f,
        r#"struct Recorder {
    func startSession() {
        print("start")
    }

    func finishCurrentRecording() {
        print("finish")
    }

    func cancelRecording() {
        print("cancel")
    }
}
"#,
    )
    .unwrap();

    // Multi-symbol `-s startSession,cancelRecording` returns both raw bodies in 1 call
    let multi = trm_command()
        .args([
            "read",
            f.to_str().unwrap(),
            "-s",
            "startSession,cancelRecording",
            "--no-stats",
        ])
        .output()
        .unwrap();
    assert!(multi.status.success());
    let ms = String::from_utf8(multi.stdout).unwrap();
    assert!(ms.contains("func startSession()"), "got: {ms}");
    assert!(ms.contains("func cancelRecording()"), "got: {ms}");
    assert!(
        !ms.contains("finishCurrentRecording"),
        "should not include unmatched symbol: {ms}"
    );

    // Fuzzy fallback when `-s finishRecording` misses exact name
    let miss = trm_command()
        .args([
            "read",
            f.to_str().unwrap(),
            "-s",
            "finishRecording",
            "--no-stats",
        ])
        .output()
        .unwrap();
    assert!(!miss.status.success());
    let err = String::from_utf8(miss.stderr).unwrap();
    assert!(
        err.contains("Closest symbols:"),
        "expected closest suggestions: {err}"
    );
    assert!(
        err.contains("finishCurrentRecording"),
        "expected finishCurrentRecording: {err}"
    );
    assert!(err.contains("[L"), "expected line range hint: {err}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn plain_log_deduplicates_consecutive_identical_lines() {
    let dir = temp_dir("log_dedup");
    let log_file = dir.join("server.log");
    let mut content = String::from("INFO server started\n");
    for _ in 0..15 {
        content.push_str("WARN retrying connection to 127.0.0.1:5432\n");
    }
    content.push_str("INFO connected\n");
    fs::write(&log_file, &content).unwrap();

    let out = trm_command()
        .args([
            "read",
            log_file.to_str().unwrap(),
            "--minimal",
            "--no-stats",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.contains("INFO server started"), "got: {s}");
    assert!(
        s.contains("WARN retrying connection to 127.0.0.1:5432  [×15]"),
        "got: {s}"
    );
    assert!(s.contains("INFO connected"), "got: {s}");
    assert_eq!(
        s.lines().count(),
        3,
        "expected 3 lines after dedup, got: {s}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn raw_slices_preserve_crlf_line_endings() {
    let dir = temp_dir("crlf_raw");
    let file = dir.join("win.rs");
    let src = "fn alpha() {\r\n    let x = 1;\r\n}\r\n\r\nfn beta() {\r\n    let y = 2;\r\n}\r\n";
    fs::write(&file, src).unwrap();

    // -r slice must preserve exact \r\n bytes
    let range = trm_command()
        .args(["read", file.to_str().unwrap(), "-r", "2-3", "--no-stats"])
        .output()
        .unwrap();
    assert!(range.status.success());
    assert_eq!(range.stdout, b"    let x = 1;\r\n}\r\n");

    // --head and --tail must preserve \r\n
    let head = trm_command()
        .args(["read", file.to_str().unwrap(), "--head", "2", "--no-stats"])
        .output()
        .unwrap();
    assert!(head.status.success());
    assert_eq!(head.stdout, b"fn alpha() {\r\n    let x = 1;\r\n");

    let tail = trm_command()
        .args(["read", file.to_str().unwrap(), "--tail", "2", "--no-stats"])
        .output()
        .unwrap();
    assert!(tail.status.success());
    assert_eq!(tail.stdout, b"    let y = 2;\r\n}\r\n");

    // --raw must be byte-for-byte identical to the file
    let raw = trm_command()
        .args(["read", file.to_str().unwrap(), "--raw", "--no-stats"])
        .output()
        .unwrap();
    assert!(raw.status.success());
    assert_eq!(raw.stdout, src.as_bytes());

    // -s symbol jump must preserve \r\n on the returned raw code lines
    let sym = trm_command()
        .args(["read", file.to_str().unwrap(), "-s", "beta", "--no-stats"])
        .output()
        .unwrap();
    assert!(sym.status.success());
    assert_eq!(
        sym.stdout,
        b"[L5-L7]\nfn beta() {\r\n    let y = 2;\r\n}\r\n"
    );

    // --outline still works cleanly on CRLF files
    let outline = trm_command()
        .args(["read", file.to_str().unwrap(), "--outline", "--no-stats"])
        .output()
        .unwrap();
    assert!(outline.status.success());
    let out_s = String::from_utf8(outline.stdout).unwrap();
    assert!(out_s.contains("fn alpha()"), "got: {out_s}");
    assert!(out_s.contains("fn beta()"), "got: {out_s}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn small_find_shows_every_path() {
    let dir = temp_dir("small_find_git");
    fs::create_dir_all(dir.join(".git")).unwrap();
    fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(dir.join("a.rs"), "fn main() {}\n").unwrap();

    // A notice would be longer than the paths it replaced
    let out = trm_command()
        .current_dir(&dir)
        .args(["find", ".", "--no-stats"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let s = String::from_utf8(out.stdout).unwrap();
    assert!(s.contains("a.rs"), "expected a.rs in output: {s}");
    assert!(s.contains(".git/HEAD"), "expected the full list: {s}");

    // `--all` should include .git
    let all = trm_command()
        .current_dir(&dir)
        .args(["find", "--all", ".", "--no-stats"])
        .output()
        .unwrap();
    assert!(all.status.success());
    let all_s = String::from_utf8(all.stdout).unwrap();
    assert!(all_s.contains(".git"), "--all should show .git: {all_s}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn python_outline_and_symbol_include_decorators() {
    let dir = temp_dir("py_decorators");
    let file = dir.join("app.py");
    let src = "\
import functools

@functools.lru_cache
@app.route(
    \"/top\",
    methods=[\"GET\"],
)
def top():
    return 1

class Service:
    @staticmethod
    def ping():
        return \"pong\"
";
    fs::write(&file, src).unwrap();

    // Outline range for `top` must start at L3 (@functools.lru_cache) and `ping` at L12 (@staticmethod)
    let outline = trm_command()
        .args(["read", file.to_str().unwrap(), "--outline", "--no-stats"])
        .output()
        .unwrap();
    assert!(outline.status.success());
    let out_s = String::from_utf8(outline.stdout).unwrap();
    assert!(out_s.contains("L3-9| def top():"), "got: {out_s}");
    assert!(out_s.contains("L12-14|     def ping():"), "got: {out_s}");

    // `-s top` must include both decorators and the function body
    let sym = trm_command()
        .args(["read", file.to_str().unwrap(), "-s", "top", "--no-stats"])
        .output()
        .unwrap();
    assert!(sym.status.success());
    let sym_s = String::from_utf8(sym.stdout).unwrap();
    assert!(sym_s.contains("[L3-L9]"), "got: {sym_s}");
    assert!(
        sym_s.contains("@functools.lru_cache"),
        "missing decorator: {sym_s}"
    );
    assert!(
        sym_s.contains("@app.route("),
        "missing multi-line decorator: {sym_s}"
    );
    assert!(sym_s.contains("def top():"), "got: {sym_s}");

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

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn typescript_outline_and_symbol_include_decorators() {
    let dir = temp_dir("ts_decorators");
    let file = dir.join("foo.component.ts");
    let src = "\
@Component({
  selector: 'app-foo',
})
export class Foo {
  @Get('/items')
  list() {
    return [];
  }
}
";
    fs::write(&file, src).unwrap();

    let sym = trm_command()
        .args(["read", file.to_str().unwrap(), "-s", "Foo", "--no-stats"])
        .output()
        .unwrap();
    assert!(sym.status.success());
    let sym_s = String::from_utf8(sym.stdout).unwrap();
    assert!(sym_s.contains("[L1-L9]"), "got: {sym_s}");
    assert!(
        sym_s.contains("@Component({"),
        "missing @Component decorator: {sym_s}"
    );
    assert!(sym_s.contains("export class Foo {"), "got: {sym_s}");

    let method = trm_command()
        .args(["read", file.to_str().unwrap(), "-s", "list", "--no-stats"])
        .output()
        .unwrap();
    assert!(method.status.success());
    let m_s = String::from_utf8(method.stdout).unwrap();
    assert!(m_s.contains("[L5-L8]"), "got: {m_s}");
    assert!(
        m_s.contains("@Get('/items')"),
        "missing method decorator: {m_s}"
    );

    // Previous decorated field (`@Input() a = 1;` / `@Published var x = 1`) must NOT be pulled into next symbol
    let ts_member = dir.join("d.ts");
    fs::write(
        &ts_member,
        "\
export class Panel {
  @Input() a = 1;
  @HostListener(\"click\", [\"$event\"])
  onClick(e: Event) {
    return e;
  }
}
",
    )
    .unwrap();
    let on_click = trm_command()
        .args([
            "read",
            ts_member.to_str().unwrap(),
            "-s",
            "onClick",
            "--no-stats",
        ])
        .output()
        .unwrap();
    assert!(on_click.status.success());
    let oc_s = String::from_utf8(on_click.stdout).unwrap();
    assert!(oc_s.contains("[L3-L6]"), "got: {oc_s}");
    assert!(
        !oc_s.contains("@Input() a = 1"),
        "pulled previous field: {oc_s}"
    );
    assert!(
        oc_s.contains("@HostListener"),
        "missing own decorator: {oc_s}"
    );

    let swift_member = dir.join("d.swift");
    fs::write(
        &swift_member,
        "\
final class ViewModel {
    @Published var x = 1
    @objc func tap() {
        x += 1
    }
}
",
    )
    .unwrap();
    let tap = trm_command()
        .args([
            "read",
            swift_member.to_str().unwrap(),
            "-s",
            "tap",
            "--no-stats",
        ])
        .output()
        .unwrap();
    assert!(tap.status.success());
    let tap_s = String::from_utf8(tap.stdout).unwrap();
    assert!(tap_s.contains("[L3-L5]"), "got: {tap_s}");
    assert!(
        !tap_s.contains("@Published var x"),
        "pulled previous property: {tap_s}"
    );
    assert!(tap_s.contains("@objc func tap()"), "got: {tap_s}");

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

    // Multi-match piped input: must omit `<stdin> (N)` header and still cap matches
    let mut multi = trm_command()
        .current_dir(&dir)
        .args(["rg", "hit", "--no-stats"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let payload: String = (1..=10).map(|i| format!("hit_{i}\n")).collect();
    multi
        .stdin
        .as_mut()
        .unwrap()
        .write_all(payload.as_bytes())
        .unwrap();
    let multi_out = multi.wait_with_output().unwrap();
    assert!(multi_out.status.success());
    let ms = String::from_utf8(multi_out.stdout).unwrap();
    assert!(
        !ms.contains("<stdin>"),
        "multi-match piped rg leaked <stdin> header: {ms}"
    );
    assert!(ms.contains("1: hit_1"), "got: {ms}");
    assert!(
        ms.contains("+4 more matches over the per-file limit"),
        "expected per-file cap on piped input: {ms}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn piped_stdin_works_for_head_tail_and_go_symbol_includes_doc_comments() {
    use std::io::Write;
    use std::process::Stdio;

    // Piped `trm head -n 2` and `trm tail -n 1` with no file argument
    let mut head = trm_command()
        .args(["head", "-n", "2", "--no-stats"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    head.stdin
        .as_mut()
        .unwrap()
        .write_all(b"one\ntwo\nthree\n")
        .unwrap();
    let head_out = head.wait_with_output().unwrap();
    assert!(head_out.status.success());
    assert_eq!(String::from_utf8(head_out.stdout).unwrap(), "one\ntwo\n");

    let mut tail = trm_command()
        .args(["tail", "-n", "1", "--no-stats"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    tail.stdin
        .as_mut()
        .unwrap()
        .write_all(b"one\ntwo\nthree\n")
        .unwrap();
    let tail_out = tail.wait_with_output().unwrap();
    assert!(tail_out.status.success());
    assert_eq!(String::from_utf8(tail_out.stdout).unwrap(), "three\n");

    // Go `-s Sum` includes directly adjacent `//` doc comments, and `-s T` returns type + methods
    let dir = temp_dir("go_symbol_docs");
    let file = dir.join("math.go");
    fs::write(
        &file,
        "\
package math

// Detached package note

// Sum adds two integers.
// Second doc line.
func Sum(a, b int) int {
\treturn a + b
}

// T holds a value.
type T struct {
\tV int
}

// M returns V.
func (t *T) M() int {
\treturn t.V
}
",
    )
    .unwrap();

    let sum = trm_command()
        .args(["read", file.to_str().unwrap(), "-s", "Sum", "--no-stats"])
        .output()
        .unwrap();
    assert!(sum.status.success());
    let sum_s = String::from_utf8(sum.stdout).unwrap();
    assert!(sum_s.contains("[L5-L9]"), "got: {sum_s}");
    assert!(
        sum_s.contains("// Sum adds two integers."),
        "missing Go doc: {sum_s}"
    );
    assert!(
        sum_s.contains("// Second doc line."),
        "missing Go doc line 2: {sum_s}"
    );
    assert!(
        !sum_s.contains("Detached package note"),
        "pulled detached comment: {sum_s}"
    );

    let t_sym = trm_command()
        .args(["read", file.to_str().unwrap(), "-s", "T", "--no-stats"])
        .output()
        .unwrap();
    assert!(t_sym.status.success());
    let t_s = String::from_utf8(t_sym.stdout).unwrap();
    assert!(t_s.contains("type T struct"), "got: {t_s}");
    assert!(t_s.contains("func (t *T) M() int"), "got: {t_s}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn export_bundles_untruncated_misses_bypasses_and_redacts_secrets() {
    let dir = temp_dir("export_report");
    let log = dir.join("events.jsonl");
    let audit_dir = dir.join("audit");
    fs::create_dir_all(&audit_dir).unwrap();

    // Generate a real trim miss (minimal -> raw)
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
        .args(["read", src_file.to_str().unwrap(), "--minimal"])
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
        "OPENAI_API_KEY=sk-1234567890abcdef cat {}/very/long/path/that/should/not/be/truncated/file.swift",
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
        json.contains("\"first_mode\": \"minimal\""),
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
        "AWS_KEY_ID=AKIAIOSFODNN7EXAMPLE cat acme-client-roadmap.md",
        "cat postgres://admin:dbpass99@db.internal/prod",
        r#"PASSWORD="open sesame99" cat acme-client-roadmap.md"#,
        r#"grep "a && quotedsecret99" acme-client-roadmap.md"#,
        "cat x; ./deploy-acme.sh -pzq9 --acme-flag",
        "grep -- --private-project-id sample.txt",
        "grep -Aprivatepattern99 sample.txt",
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
        assert!(
            report.contains("\"cmd\": \"cat"),
            "no bypass kept: {report}"
        );
        for text in private {
            assert!(!report.contains(text), "{extra:?} leaked {text}: {report}");
        }
        assert!(err.is_empty(), "{err}");
    }
    for flag in ["--with-text", "--no-redact"] {
        let (report, err) = export(&[flag]);
        assert!(report.contains("\"anonymized\": false"), "{report}");
        assert!(report.contains("acme-client-roadmap.md"), "{report}");
        assert!(report.contains("dbpass99"), "{report}");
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
fn markdown_auto_outline_uses_bytes_and_preserves_full_instruction_reads() {
    let dir = temp_dir("markdown_outline_bytes");
    let config = dir.join("config.toml");
    let doc = dir.join("guide.md");
    let prose = "Detailed paragraph content. ".repeat(130);
    let structured = format!("# First\n{prose}\n## Second\n{prose}\n## Third\n{prose}\n");
    fs::write(&doc, &structured).unwrap();
    let run = |path: &std::path::Path, args: &[&str]| {
        let out = trm_command()
            .env("TRM_CONFIG", &config)
            .args(["read", path.to_str().unwrap(), "--no-stats"])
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

    let auto = run(&doc, &[]);
    assert!(
        auto.contains("outline of 6 lines") && auto.contains("Third"),
        "{auto}"
    );
    assert!(!auto.contains(&prose), "{auto}");
    assert_eq!(run(&doc, &["--raw"]), structured);
    assert_eq!(run(&doc, &["-r", "2-2"]), format!("{prose}\n"));

    let headings = "# First\n## Second\n## Third\n";
    let below_threshold = format!("{headings}{}\n", "x".repeat(10_238 - headings.len()));
    fs::write(&doc, &below_threshold).unwrap();
    assert_eq!(run(&doc, &[]), below_threshold);
    fs::write(&doc, format!("{below_threshold}\n")).unwrap();
    assert!(run(&doc, &[]).contains("outline of"));

    for name in [
        "AGENTS.md",
        "CLAUDE.md",
        "GEMINI.md",
        "SKILL.md",
        "copilot-instructions.md",
    ] {
        let instructions = dir.join(name);
        let full_text = structured.repeat(60);
        fs::write(&instructions, &full_text).unwrap();
        assert_eq!(run(&instructions, &[]), full_text, "{name}");
        assert!(
            run(&instructions, &["--outline"]).contains("outline of"),
            "{name}"
        );
    }

    let unstructured = format!("{}\n", prose.repeat(3));
    fs::write(&doc, &unstructured).unwrap();
    assert_eq!(run(&doc, &[]), unstructured);

    let minified = format!("{}\n", prose.repeat(7));
    fs::write(&doc, &minified).unwrap();
    let compact = run(&doc, &[]);
    assert!(compact.contains("minified"), "{compact}");
    assert!(compact.len() < minified.len());
    assert_eq!(run(&doc, &["--raw"]), minified);

    fs::write(&doc, &structured).unwrap();
    for threshold in [0, structured.len() + 1] {
        fs::write(
            &config,
            format!("[read]\nmarkdown_outline_bytes = {threshold}\n"),
        )
        .unwrap();
        assert_eq!(run(&doc, &[]), structured);
    }

    let only_headings = "# One\n## Two\n## Three\n";
    fs::write(&doc, only_headings).unwrap();
    fs::write(&config, "markdown_outline_bytes = 1\n").unwrap();
    assert_eq!(run(&doc, &[]), only_headings);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn delta_reads_require_a_recent_complete_read_in_the_same_session() {
    let dir = temp_dir("delta_reads");
    let log = dir.join("events.jsonl");
    let config = dir.join("config.toml");
    let file = dir.join("notes.txt");
    let first = "Original content. ".repeat(20) + "\n";
    let changed = first.replace("Original", "Modified");
    assert_eq!(first.len(), changed.len());
    fs::write(&file, &first).unwrap();

    let run = |session: &str, args: &[&str]| {
        let out = telemetry_command(&log)
            .current_dir(&dir)
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", &config)
            .env("TRM_AGENT", "codex")
            .env("TRM_SESSION", session)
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

    let dir_cache = dir.join(".cache/trm/read-delta-v1");
    assert_eq!(run("first", &["read", "notes.txt"]), first);
    assert!(!dir_cache.exists());
    assert_ne!(
        run(
            "first",
            &["read", "notes.txt", "--delta", "--max-chars", "10"]
        ),
        first
    );
    assert!(!dir_cache.exists());
    assert_eq!(run("first", &["read", "notes.txt", "--delta"]), first);

    let absolute = file.to_str().unwrap();
    let stub = run("first", &["read", absolute, "--delta"]);
    assert!(stub.contains("unchanged since full read"), "{stub}");
    assert_eq!(stub.lines().count(), 1);
    assert_eq!(run("first", &["read", absolute, "--raw"]), first);
    assert_eq!(run("second", &["read", absolute, "--delta"]), first);

    fs::write(&file, &changed).unwrap();
    fs::write(&config, "[read]\ndelta = true\n").unwrap();
    assert_eq!(run("first", &["read", absolute]), changed);
    assert!(run("first", &["read", absolute]).contains("unchanged since full read"));

    for entry in fs::read_dir(&dir_cache).unwrap().flatten() {
        let path = entry.path();
        let record = fs::read_to_string(&path).unwrap();
        let mut fields = record.split_ascii_whitespace();
        fs::write(
            &path,
            format!("{} {} 1\n", fields.next().unwrap(), fields.next().unwrap()),
        )
        .unwrap();
    }
    assert_eq!(run("first", &["read", absolute]), changed);
    let stats = run("first", &["stats", "--json"]);
    assert!(stats.contains(r#""delta_stubs":2"#), "{stats}");
    assert!(stats.contains(r#""delta_raw_followups":1"#), "{stats}");
    assert!(stats.contains(r#""trim_misses":0"#), "{stats}");
    assert!(!stats.contains(r#""stub_tokens_avoided":0"#), "{stats}");
    let stats = run("first", &["stats", "--recommend"]);
    assert!(
        stats.contains("Delta stubs: 2 (1 --raw follow-ups)"),
        "{stats}"
    );
    assert!(!stats.contains("delta = false"), "{stats}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[cfg(unix)]
fn delta_reads_fall_back_when_home_cache_is_unwritable() {
    let dir = temp_dir("delta_fallback");
    let user = format!(
        "test-{}-{}",
        std::process::id(),
        dir.file_name().unwrap().to_string_lossy()
    );
    let fallback = PathBuf::from(format!("/tmp/trm-read-delta-v1-{user}"));
    fs::write(dir.join(".cache"), "blocks cache directory creation").unwrap();
    let content = "A line worth remembering in the fallback cache.\n".repeat(8);
    fs::write(dir.join("notes.txt"), &content).unwrap();
    let run = |flag: &str| {
        let out = trm_command()
            .current_dir(&dir)
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", dir.join("config.toml"))
            .env("TRM_NO_TELEMETRY", "1")
            .env("TRM_AGENT", "codex")
            .env("TRM_SESSION", "fallback")
            .env("USER", &user)
            .args(["read", "notes.txt", flag])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(run("--delta"), content);
    assert!(run("--delta").contains("unchanged since full read"));
    let slot = fs::read_dir(&fallback)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let record = fs::read_to_string(&slot).unwrap();
    let (hashes, _) = record.trim_end().rsplit_once(' ').unwrap();
    fs::write(slot, format!("{hashes} 1\n")).unwrap();
    assert_eq!(run("--raw"), content);
    assert!(run("--delta").contains("unchanged since full read"));
    fs::remove_dir_all(fallback).unwrap();
    fs::remove_dir_all(dir).unwrap();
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
fn structured_data_auto_outline_uses_bytes_and_keeps_unicode_previews() {
    let dir = temp_dir("structured_data_outline");
    let config = dir.join("config.toml");
    let value = "é".repeat(1_800);
    let json = format!(
        "{{\n  \"first\": \"a{value}\",\n  \"second\": \"third {value}\",\n  \"third\": \"{value}\"\n}}\n"
    );
    let yaml = format!("first: {value}\nsecond: third {value}\nthird: {value}\n");
    for (name, content) in [("package.json", json), ("workflow.yml", yaml)] {
        let path = dir.join(name);
        fs::write(&path, &content).unwrap();
        let run = |args: &[&str]| {
            let out = trm_command()
                .env("TRM_CONFIG", &config)
                .args(["read", path.to_str().unwrap(), "--no-stats"])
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

        fs::write(&config, "").unwrap();
        let output = run(&[]);
        for key in ["first", "second", "third"] {
            assert!(output.contains(key), "{output}");
        }
        assert!(
            output.contains("outline of") && output.contains("é…"),
            "{output}"
        );
        assert!(output.contains("-s <key>"), "{output}");
        let key = run(&["-s", "third"]);
        assert!(key.contains("third") && !key.contains("second"), "{key}");
        assert!(output.len() < content.len());
        assert_eq!(run(&["--raw"]), content);
        assert_eq!(
            run(&["-r", "2-2"]),
            format!("{}\n", content.lines().nth(1).unwrap())
        );

        fs::write(&config, "[read]\noutline_bytes = 0\n").unwrap();
        assert_eq!(run(&[]), content);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn auto_yaml_with_too_few_outline_entries_does_not_count_as_outline() {
    let dir = temp_dir("yaml_short_outline_falls_back");
    let file = dir.join("large.yaml");
    let config = dir.join("config.toml");
    let log = dir.join("events.jsonl");
    let mut content = String::from("document: |\n");
    for _ in 0..300 {
        content.push_str("  text that is part of a scalar, not a mapping key\n");
    }
    fs::write(&file, content).unwrap();
    fs::write(
        &config,
        "[read]\nsmall_lines = 80\noutline_lines = 100\noutline_bytes = 1\n",
    )
    .unwrap();

    let read = telemetry_command(&log)
        .env("TRM_CONFIG", &config)
        .args(["read", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        read.status.success(),
        "{}",
        String::from_utf8_lossy(&read.stderr)
    );
    let events = fs::read_to_string(log).unwrap();
    assert!(events.contains("\"eff_mode\":\"minimal\""), "{events}");
    assert!(!events.contains("\"eff_mode\":\"outline\""), "{events}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn yaml_nested_outline_symbols_match_real_workflow_and_compose_ranges() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workflow = root.join(".github/workflows/release.yml");
    let compose = root.join("tests/fixtures/compose.yaml");

    let validate_advertised_paths = |path: &std::path::Path| {
        let content = fs::read_to_string(path).unwrap();
        let source_lines: Vec<_> = content.lines().collect();
        let outlined = trm_command()
            .args(["read", path.to_str().unwrap(), "--outline", "--no-stats"])
            .output()
            .unwrap();
        assert!(
            outlined.status.success(),
            "{}",
            String::from_utf8_lossy(&outlined.stderr)
        );
        let outlined = String::from_utf8(outlined.stdout).unwrap();
        let outlined_len = outlined.len();
        let raw = trm_command()
            .args(["read", path.to_str().unwrap(), "--raw", "--no-stats"])
            .output()
            .unwrap();
        assert!(raw.status.success());
        let raw_len = raw.stdout.len();
        let raw_content = String::from_utf8_lossy(&raw.stdout);
        let mut advertised = Vec::new();

        for line in outlined.lines() {
            let Some((range, label)) = line.split_once('|') else {
                continue;
            };
            let symbol = label.trim();
            if !symbol.contains('.') || symbol.ends_with(':') {
                continue;
            }
            let range = range.trim().strip_prefix('L').unwrap();
            let (start, end) = range.split_once('-').unwrap_or((range, range));
            let start: usize = start.parse().unwrap();
            let end: usize = end.parse().unwrap();
            let selected = trm_command()
                .args(["read", path.to_str().unwrap(), "-s", symbol, "--no-stats"])
                .output()
                .unwrap();
            assert!(
                selected.status.success(),
                "{}: {}",
                symbol,
                String::from_utf8_lossy(&selected.stderr)
            );
            let selected = String::from_utf8(selected.stdout).unwrap();
            assert!(selected.starts_with(&format!("[L{start}-L{end}]\n")));
            let expected = source_lines[start - 1..end]
                .iter()
                .map(|line| line.strip_suffix('\r').unwrap_or(line))
                .collect::<Vec<_>>()
                .join("\n");
            assert_eq!(
                selected.split_once('\n').unwrap().1,
                format!("{expected}\n")
            );
            assert!(raw_content.contains(&expected));
            assert!(
                selected.len() < raw_len,
                "{symbol} was not smaller than raw"
            );
            assert!(outlined_len + selected.len() < outlined_len + raw_len);
            advertised.push(symbol.to_string());
        }
        advertised
    };

    let workflow_symbols = validate_advertised_paths(&workflow);
    assert!(workflow_symbols.iter().any(|symbol| symbol == "jobs.build"));
    assert!(
        workflow_symbols
            .iter()
            .any(|symbol| symbol == "jobs.release")
    );
    let compose_symbols = validate_advertised_paths(&compose);
    assert!(compose_symbols.iter().any(|symbol| symbol == "services.db"));
    assert!(
        compose_symbols
            .iter()
            .any(|symbol| symbol == "services.api")
    );

    let dir = temp_dir("yaml_symbol_drilldown");
    let log = dir.join("events.jsonl");
    for args in [
        vec!["read", workflow.to_str().unwrap(), "--outline"],
        vec!["read", workflow.to_str().unwrap(), "-s", "jobs.build"],
    ] {
        let run = telemetry_command(&log)
            .env("TRM_AGENT", "codex")
            .env("TRM_SESSION", "yaml-symbol-drilldown")
            .args(args)
            .output()
            .unwrap();
        assert!(run.status.success());
    }
    let stats = telemetry_command(&log)
        .args(["stats", "--json"])
        .output()
        .unwrap();
    assert!(stats.status.success());
    let stats = String::from_utf8(stats.stdout).unwrap();
    assert!(stats.contains("\"outline_drilldowns\":1"), "{stats}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn yaml_symbol_lookup_prefers_a_complete_comma_containing_path() {
    let dir = temp_dir("yaml_comma_symbol");
    let file = dir.join("services.yaml");
    fs::write(
        &file,
        "services:\n  \"db,blue\":\n    marker: quoted\n  db:\n    marker: db-only\n  blue:\n    marker: blue-only\n",
    )
    .unwrap();
    let run = |symbol: &str| {
        let output = trm_command()
            .args(["read", file.to_str().unwrap(), "-s", symbol, "--no-stats"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };

    let exact = run("services.db,blue");
    assert!(exact.contains("marker: quoted"), "{exact}");
    assert!(!exact.contains("db-only"), "{exact}");
    assert!(!exact.contains("blue-only"), "{exact}");

    let multiple = run("services.db,services.blue");
    assert!(multiple.contains("marker: db-only"), "{multiple}");
    assert!(multiple.contains("marker: blue-only"), "{multiple}");
    assert!(!multiple.contains("marker: quoted"), "{multiple}");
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
fn minified_json_triggers_byte_guard_in_auto_and_passes_raw() {
    let dir = temp_dir("minified_guard");
    let log = dir.join("events.jsonl");
    let min_file = dir.join("bundle.min.json");
    let payload = format!("{{\"items\":[{}]}}", "\"abcdef1234567890\",".repeat(1200));
    assert!(payload.len() > 12_288);
    fs::write(&min_file, &payload).unwrap();

    let auto_out = telemetry_command(&log)
        .args(["read", min_file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(auto_out.status.success());
    let auto_str = String::from_utf8(auto_out.stdout).unwrap();
    assert!(
        auto_str.contains("[trm: minified/wide file ("),
        "expected minified footer: {auto_str}"
    );
    assert!(auto_str.contains("lines truncated to 300 chars"));
    assert!(
        auto_str.len() < 1000,
        "expected compact output, got {} bytes",
        auto_str.len()
    );

    let raw_out = telemetry_command(&log)
        .args(["read", min_file.to_str().unwrap(), "--raw"])
        .output()
        .unwrap();
    assert!(raw_out.status.success());
    assert_eq!(String::from_utf8(raw_out.stdout).unwrap(), payload);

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

#[test]
fn export_then_inspect_round_trips_report_file() {
    let dir = temp_dir("export_inspect");
    let log = dir.join("events.jsonl");
    let report = dir.join("report.json");
    let sample = dir.join("demo.rs");

    let mut code = String::new();
    for i in 0..110 {
        code.push_str(&format!(
            "// comment line {i}\npub fn f_{i}() -> usize {{ {i} }}\n"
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

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pipe_summarizes_json_and_collapses_logs() {
    let dir = temp_dir("pipe_mode");
    let log = dir.join("events.jsonl");

    // 1. Bare `trm` with piped JSON stdin
    let items: Vec<String> = (0..60)
        .map(|i| format!(r#"{{"id":{i},"token":"value_payload_{i}"}}"#))
        .collect();
    let json_input = format!("[{}]", items.join(","));

    for (args, summarized) in [(&[][..], false), (&["pipe", "--summary"], true)] {
        let mut child = telemetry_command(&log)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(json_input.as_bytes())
                .unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        let stdout = String::from_utf8(out.stdout).unwrap();
        if summarized {
            assert!(stdout.contains("array[60 items]"), "got: {stdout}");
            assert!(stdout.contains("[trm: json summary"), "got: {stdout}");
        } else {
            // JSON is the caller's data: bare `trm` hands it back as it came
            assert_eq!(stdout, json_input);
        }
    }

    // 2. `trm pipe` on repeated log lines
    let mut logs = String::new();
    for _ in 0..80 {
        logs.push_str("2026-11-27T12:00:00 INFO tick\n");
    }
    logs.push_str("2026-11-27T12:02:00 ERROR fatal failure\n");
    let mut child2 = telemetry_command(&log)
        .args(["pipe", "--logs"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        child2
            .stdin
            .as_mut()
            .unwrap()
            .write_all(logs.as_bytes())
            .unwrap();
    }
    let out2 = child2.wait_with_output().unwrap();
    assert!(out2.status.success());
    let stdout2 = String::from_utf8(out2.stdout).unwrap();
    assert!(stdout2.contains("(x80)"), "got: {stdout2}");
    assert!(stdout2.contains("ERROR fatal failure"), "got: {stdout2}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn hooks_rewrite_agy_and_claude_and_install_merges_hooks_json() {
    use std::io::Write;

    let fake_home = temp_dir("hooks_install");
    let gemini_cfg = fake_home.join(".gemini").join("config");
    fs::create_dir_all(&gemini_cfg).unwrap();
    let hooks_file = gemini_cfg.join("hooks.json");
    fs::write(&hooks_file, "{\n  \"other-hook\": {\"Stop\": []}\n}\n").unwrap();

    let inst = trm_command()
        .env("TRM_HOME", &fake_home)
        .args(["install", "--hook", "--only", "antigravity"])
        .output()
        .unwrap();
    assert!(inst.status.success());
    let merged = fs::read_to_string(&hooks_file).unwrap();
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

    // Uninstall removes only trm-rewrite
    let uninst = trm_command()
        .env("TRM_HOME", &fake_home)
        .args(["uninstall", "--only", "antigravity"])
        .output()
        .unwrap();
    assert!(uninst.status.success());
    let after = fs::read_to_string(&hooks_file).unwrap();
    assert!(
        after.contains("\"other-hook\""),
        "still preserves other-hook: {after}"
    );
    assert!(
        !after.contains("\"trm-rewrite\""),
        "removed trm-rewrite: {after}"
    );

    // Direct `trm hook agy` execution
    let mut agy = trm_command()
        .args(["hook", "agy"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    agy.stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"toolCall":{"name":"run_command","args":{"CommandLine":"cat README.md"}}}"#)
        .unwrap();
    let agy_out = String::from_utf8(agy.wait_with_output().unwrap().stdout).unwrap();
    assert!(agy_out.contains("trm cat README.md"), "got: {agy_out}");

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
        .write_all(br#"{"tool_input":{"command":"rg foo src/"}}"#)
        .unwrap();
    let claude_out = String::from_utf8(claude.wait_with_output().unwrap().stdout).unwrap();
    assert!(claude_out.contains("trm rg foo src/"), "got: {claude_out}");

    let _ = fs::remove_dir_all(&fake_home);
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
        r#"{"theme":"dark","safe_number":9007199254740992,"hooks":{"Stop":[{"hooks":[{"type":"command","command":"trm-rewrite.sh"}]}],"PreToolUse":[{"matcher":"Write","hooks":[{"type":"command","command":"keep-write"}]},{"matcher":"Bash","hooks":[{"type":"command","command":"keep-bash"}]}]}}"#,
    )
    .unwrap();
    let hook = claude.join("hooks/trm-rewrite.sh");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let doctor = trm_command()
        .env("TRM_HOME", &home)
        .args(["doctor"])
        .output()
        .unwrap();
    assert!(doctor.status.success());
    let doctor = String::from_utf8(doctor.stdout).unwrap();
    assert!(
        doctor.contains("script installed and executable"),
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
        remaining.contains("\"command\": \"trm-rewrite.sh\""),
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
        assert!(!result.status.success(), "{name} uninstall should fail");
        assert_eq!(fs::read_to_string(&settings).unwrap(), contents);
        assert_eq!(fs::read_to_string(&hook).unwrap(), "user script\n");
        let _ = fs::remove_dir_all(home);
    }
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
    let ranking = &stats[start..];
    assert!(
        ranking.contains("1,800 tok over 3 calls  git:diff"),
        "{ranking}"
    );
    assert!(
        ranking.contains("raw 1, all 1, auto passthrough 1"),
        "{ranking}"
    );
    assert!(ranking.find("git:diff").unwrap() < ranking.find("AGENTS.md").unwrap());
    assert!(!ranking.contains("2,000 tok"), "{ranking}");
    assert!(ranking.contains("trm audit --context"), "{ranking}");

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
fn audit_cost_reports_codex_usage_deltas_within_the_cutoff() {
    let dir = temp_dir("audit_cost");
    let snapshot = |date, input, cached, output| {
        format!(
            r#"{{"timestamp":"2026-03-{date}T00:00:00.123Z","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{input},"cached_input_tokens":{cached},"output_tokens":{output}}},"last_token_usage":{{"input_tokens":999}}}}}}}}"#
        )
    };
    fs::write(
        dir.join("first.jsonl"),
        [
            snapshot("01", 100, 25, 10),
            snapshot("02", 150, 45, 12),
            snapshot("02", 150, 45, 12),
            snapshot("02", 100, 25, 10),
            snapshot("03", 200, 80, 14),
        ]
        .join("\n"),
    )
    .unwrap();
    fs::write(dir.join("second.jsonl"), snapshot("02", 60, 10, 4)).unwrap();
    fs::write(
        dir.join("missing.jsonl"),
        r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#,
    )
    .unwrap();

    let run = |since| {
        let output = trm_command()
            .env("TRM_AUDIT_DIR", format!("codex:{}", dir.display()))
            .args(["audit", "--cost", "--json", "--since", since])
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        String::from_utf8(output.stdout).unwrap()
    };
    let report = run("2026-03-02");
    for field in [
        "\"files_scanned\":3",
        "\"files_with_usage\":2",
        r#""usage":{"input_tokens":160,"cached_input_tokens":65,"uncached_input_tokens":95,"output_tokens":8}"#,
    ] {
        assert!(report.contains(field), "{report}");
    }

    let report = run("2026-03-04");
    assert!(report.contains("\"files_with_usage\":0"), "{report}");
    assert!(report.contains("\"usage\":null"), "{report}");

    fs::write(
        dir.join("first.jsonl"),
        snapshot("05", 1_250_000_000, 199_083_791, 999_995_000),
    )
    .unwrap();
    let output = trm_command()
        .env("TRM_AUDIT_DIR", format!("codex:{}", dir.display()))
        .args(["audit", "--cost", "--since", "2026-03-05"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output.stderr);
    let report = String::from_utf8(output.stdout).unwrap();
    for total in [
        "1.25B (1,250,000,000)",
        "199.08M (199,083,791)",
        "1.05B (1,050,916,209)",
        "1.00B (999,995,000)",
    ] {
        assert!(report.contains(total), "{report}");
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn repo_map_records_output_cost_separately_from_savings() {
    let dir = temp_dir("repo_map_cost");
    let log_dir = temp_dir("repo_map_cost_log");
    let log = log_dir.join("events.jsonl");
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"fixture\"\n").unwrap();

    let run = |args: &[&str]| {
        let output = telemetry_command(&log)
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        String::from_utf8(output.stdout).unwrap()
    };

    let map = run(&["map"]);
    assert!(!map.is_empty());
    let tokens = (map.len() * 10).div_ceil(42);
    let event = fs::read_to_string(&log).unwrap();
    assert!(
        event.contains(&format!("\"map_output_tokens\":{tokens}}}")),
        "{event}"
    );
    let stats = run(&["stats", "--json", "--since", "all"]);
    for field in [
        "\"events\":1",
        "\"raw_tokens\":0",
        "\"out_tokens\":0",
        "\"net_saved_tokens\":0",
    ] {
        assert!(stats.contains(field), "{stats}");
    }

    fs::remove_dir_all(dir).unwrap();
    fs::remove_dir_all(log_dir).unwrap();
}

#[test]
fn repo_map_prioritizes_public_symbols_and_respects_scope_and_budget() {
    let dir = temp_dir("repo_map");
    let scratch_log = dir.join("scratch.jsonl");
    fs::write(&scratch_log, "existing events\n").unwrap();
    for folder in ["src", "tests", "target"] {
        fs::create_dir_all(dir.join(folder)).unwrap();
    }
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"fixture\"\n").unwrap();
    fs::write(
        dir.join("src/main.rs"),
        "fn hidden_symbol() {}\npub struct PublicType {}\nimpl PublicType {\n    pub fn nested_method() {}\n}\npub fn api_one() {}\npub fn api_two() {}\npub fn api_three() {}\npub fn api_four() {}\npub fn api_five() {}\n",
    ).unwrap();
    fs::write(
        dir.join("src/worker.rs"),
        "pub fn worker_entry() {}\nmod external; // module declaration\nmod inline {}\nfn main() {}\n",
    )
    .unwrap();
    fs::write(dir.join("tests/demo.rs"), "pub fn test_only() {}\n").unwrap();
    fs::write(dir.join("target/generated.rs"), "pub fn generated() {}\n").unwrap();

    let run = |args: &[&str]| {
        let out = trm_command()
            .current_dir(&dir)
            .env("TRM_LOG_PATH", &scratch_log)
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
    let full = run(&["map"]);
    assert!(
        full.contains("Entry: Cargo.toml") && full.contains("tests/ (1 files)"),
        "{full}"
    );
    assert!(
        full.contains("src/main.rs:2 pub struct PublicType"),
        "{full}"
    );
    assert!(
        full.contains("src/worker.rs:1 pub fn worker_entry"),
        "{full}"
    );
    assert_eq!(full.matches("src/main.rs:").count(), 5, "{full}");
    assert!(full.contains("src/worker.rs:4 fn main()"), "{full}");
    assert!(full.contains("src/worker.rs:3 mod inline"), "{full}");
    for excluded in [
        "hidden_symbol",
        "nested_method",
        "test_only",
        "generated",
        "mod external",
    ] {
        assert!(!full.contains(excluded), "{full}");
    }
    assert!(full.contains("Omitted:"), "{full}");
    let scoped = run(&["map", "tests"]);
    assert!(
        scoped.contains("tests/demo.rs:1 pub fn test_only"),
        "{scoped}"
    );
    assert!(!scoped.contains("PublicType"), "{scoped}");
    let small = run(&["map", "--budget=64"]);
    assert!((small.len() * 10).div_ceil(42) <= 64, "{small}");

    for args in [&["init", "-q"][..], &["add", "src/main.rs"][..]] {
        assert!(
            Command::new("git")
                .current_dir(&dir)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    let tracked = run(&["map", "src"]);
    assert!(
        tracked.contains("PublicType") && !tracked.contains("worker_entry"),
        "{tracked}"
    );
    assert_eq!(
        fs::read_to_string(&scratch_log).unwrap(),
        "existing events\n"
    );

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

#[test]
fn pipe_raw_preserves_binary_and_non_utf8_bytes() {
    use std::io::Write;
    use std::process::Stdio;

    for payload in [b"A\0B".as_slice(), b"A\xffB".as_slice()] {
        let mut child = trm_command()
            .args(["pipe", "--raw", "--no-stats"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(payload).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, payload, "raw pipe altered bytes");
    }

    let mut child = trm_command()
        .args(["pipe", "--no-stats"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"A\0B").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("binary stdin"), "got: {stdout}");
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

#[test]
fn export_keeps_all_bypasses_past_200_and_anon_hides_operands() {
    let dir = temp_dir("export_full_bypasses");
    let claude_proj = dir.join(".claude").join("projects").join("demo");
    fs::create_dir_all(&claude_proj).unwrap();

    let mut lines = String::new();
    for i in 0..207 {
        let cmd = if i % 2 == 0 {
            format!("cat roadmap-private-{i}.md")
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
        .args(["export", "--anon"])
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
            r#"{{{timestamp}"message":{{"content":[{{"type":"tool_use","name":"Bash","input":{{"command":"cat {name}.txt"}}}}]}}}}"#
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
        assert!(report.contains(&format!("cat {name}.txt")), "{report}");
    }
    for name in ["before", "undated", "invalid"] {
        assert!(!report.contains(&format!("cat {name}.txt")), "{report}");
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
    fs::write(transcripts.join("session.jsonl"), transcript).unwrap();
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
        recommendations.contains("10 modeled replay tokens (10 wasted × 1 later turns)"),
        "{recommendations}"
    );
    assert!(
        recommendations
            .contains("10 overlapping requested lines across 3 reads (3 in matched early turns)"),
        "{recommendations}"
    );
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
    assert!(
        report.contains("4 of 5 sessions with qualifying discovery activity"),
        "{report}"
    );
    assert!(
        report.contains("Run trm map before exploring a repo"),
        "{report}"
    );
    assert!(
        report.contains("Sessions by repo: 4 other or unidentified."),
        "{report}"
    );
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
    assert!(
        report.contains("4 of 5 sessions with qualifying discovery activity"),
        "{report}"
    );
    let repo = dir.file_name().unwrap().to_string_lossy();
    assert!(
        report.contains(&format!("Sessions by repo: {repo} (4).")),
        "{report}"
    );
    let stats = run(
        "report",
        &["stats", "--since", cutoff, "--recommend", "--json"],
    );
    assert!(stats.starts_with("{\"events\":21,"), "{stats}");

    let _ = fs::remove_dir_all(dir);
}

#[cfg(unix)]
#[test]
fn find_prints_native_bytes_when_a_name_is_not_utf8() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("find_not_utf8");
    // macOS refuses such names, so a stand-in `find` prints them
    let find = dir.join("find");
    fs::write(
        &find,
        "#!/bin/sh\ni=0\nwhile [ $i -lt 40 ]; do printf 'long-directory-name/file\\377%s\\0' $i; i=$((i+1)); done\n",
    )
    .unwrap();
    fs::set_permissions(&find, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let expected: Vec<u8> = (0..40)
        .flat_map(|i| {
            let mut line = b"long-directory-name/file\xff".to_vec();
            line.extend_from_slice(format!("{i}\n").as_bytes());
            line
        })
        .collect();
    for args in [&["find", "."][..], &["find", "--all", "."]] {
        let out = trm_command()
            .args(args)
            .env("PATH", &path)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        assert_eq!(out.stdout, expected, "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// A stand-in `cargo` and `swift`, run by `sh`, and the `PATH` that finds them.
#[cfg(unix)]
fn fake_build_tools(label: &str, script: &str) -> (PathBuf, String) {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir(label);
    for tool in ["cargo", "swift"] {
        let path = dir.join(tool);
        fs::write(&path, format!("#!/bin/sh\n{script}")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    (dir, path)
}

/// Collect a stream in the background, so a test can look while the child runs.
#[cfg(unix)]
fn collect(
    mut stream: impl std::io::Read + Send + 'static,
) -> (
    std::sync::Arc<std::sync::Mutex<String>>,
    std::thread::JoinHandle<()>,
) {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let shared = seen.clone();
    let reader = std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(n @ 1..) = stream.read(&mut chunk) {
            let text = String::from_utf8_lossy(&chunk[..n]).into_owned();
            shared.lock().unwrap().push_str(&text);
        }
    });
    (seen, reader)
}

#[cfg(unix)]
fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    let start = std::time::Instant::now();
    while !done() {
        if start.elapsed() > std::time::Duration::from_secs(10) {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    true
}

#[cfg(unix)]
#[test]
fn a_stalled_build_has_already_shown_its_diagnostics() {
    use std::process::Stdio;
    // Progress, a diagnostic on stderr and a failure on stdout, then a stall
    let (dir, path) = fake_build_tools(
        "build_stall",
        "echo '   Compiling dep v1.0.0' >&2\necho '[1/2] Compiling Dep' >&2\n\
         echo 'error: broken here' >&2\necho '  --> src/lib.rs:1:1' >&2\n\
         echo 'test a ... ok'\necho 'test b ... FAILED'\n\
         while [ ! -e go ]; do sleep 0.05; done\nexit 7\n",
    );
    for args in [
        &["cargo", "build"][..],
        &["cargo", "test"],
        &["swift", "build"],
        &["swift", "test"],
    ] {
        let _ = fs::remove_file(dir.join("go"));
        let mut child = trm_command()
            .args(args)
            .current_dir(&dir)
            .env("PATH", &path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (out, out_reader) = collect(child.stdout.take().unwrap());
        let (err, err_reader) = collect(child.stderr.take().unwrap());
        let early = wait_until(|| {
            err.lock().unwrap().contains("--> src/lib.rs:1:1")
                && out.lock().unwrap().contains("test b ... FAILED")
        });
        let running = child.try_wait().unwrap().is_none();
        fs::write(dir.join("go"), "").unwrap();
        let status = child.wait().unwrap();
        out_reader.join().unwrap();
        err_reader.join().unwrap();
        assert!(early && running, "{args:?}");
        assert_eq!(status.code(), Some(7), "{args:?}");
        let (out, err) = (out.lock().unwrap(), err.lock().unwrap());
        assert!(err.contains("error: broken here"), "{args:?}: {err}");
        assert!(!out.contains("broken here"), "{args:?}: {out}");
        let progress = if args[0] == "cargo" {
            "Compiling dep"
        } else {
            "[1/2]"
        };
        assert!(!err.contains(progress), "{args:?}: {err}");
        assert_eq!(
            out.contains("test a ... ok"),
            args != ["cargo", "test"],
            "{args:?}: {out}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_quiet_build_shows_its_unfinished_line_then_its_last_progress() {
    use std::process::Stdio;
    let (dir, path) = fake_build_tools(
        "build_quiet",
        "echo '   Compiling stuck v1.0.0' >&2\nprintf 'test slow ... '\n\
         while [ ! -e go ]; do sleep 0.05; done\necho ok\n\
         while [ ! -e end ]; do sleep 0.05; done\n",
    );
    let mut child = trm_command()
        .args(["cargo", "test"])
        .current_dir(&dir)
        .env("PATH", &path)
        .env("TRM_QUIET_MS", "100")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (out, out_reader) = collect(child.stdout.take().unwrap());
    let (err, err_reader) = collect(child.stderr.take().unwrap());
    let partial = wait_until(|| out.lock().unwrap().contains("slow"));
    std::thread::sleep(std::time::Duration::from_millis(500));
    let held = err.lock().unwrap().is_empty();
    fs::write(dir.join("go"), "").unwrap();
    let noticed = wait_until(|| err.lock().unwrap().contains("Compiling stuck"));
    // Several more quiet periods must not repeat the notice
    std::thread::sleep(std::time::Duration::from_millis(500));
    let running = child.try_wait().unwrap().is_none();
    fs::write(dir.join("end"), "").unwrap();
    assert!(child.wait().unwrap().success());
    out_reader.join().unwrap();
    err_reader.join().unwrap();
    assert!(partial && held && noticed && running);
    assert_eq!(*out.lock().unwrap(), "test slow ... ok\n");
    let err = err.lock().unwrap();
    assert_eq!(err.matches("[trm: no output for").count(), 1, "{err}");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn build_streams_are_drained_together() {
    // Each stream alone overflows a pipe, one after the other
    let (dir, path) = fake_build_tools(
        "build_drain",
        "i=0; while [ $i -lt 4000 ]; do echo \"error: number $i padded padded padded\" >&2; i=$((i+1)); done\n\
         i=0; while [ $i -lt 4000 ]; do echo \"output number $i padded padded padded\"; i=$((i+1)); done\n",
    );
    let out = trm_command()
        .args(["cargo", "build"])
        .current_dir(&dir)
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(out.status.success());
    for stream in [out.stdout, out.stderr] {
        assert!(stream.len() > 100_000);
        assert_eq!(String::from_utf8(stream).unwrap().lines().count(), 4000);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_build_keeps_its_exit_status_when_the_reader_leaves() {
    use std::process::Stdio;
    let (dir, path) = fake_build_tools(
        "build_closed",
        "i=0; while [ $i -lt 4000 ]; do echo \"output number $i padded padded padded\"; i=$((i+1)); done\n\
         : > finished\nexit 7\n",
    );
    let mut child = trm_command()
        .args(["cargo", "build"])
        .current_dir(&dir)
        .env("PATH", &path)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    assert_eq!(child.wait().unwrap().code(), Some(7));
    assert!(dir.join("finished").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn the_quiet_notice_never_splits_a_stderr_line() {
    use std::process::Stdio;
    // Pauses in the middle of a line that also rejects a forwarded flag
    let (dir, path) = fake_build_tools(
        "build_split",
        "echo '   Compiling dep v1.0.0' >&2\nprintf \"error: unexpected argument '--no-sta\" >&2\n\
         while [ ! -e go ]; do sleep 0.05; done\necho \"ts' found\" >&2\n\
         while [ ! -e end ]; do sleep 0.05; done\nexit 1\n",
    );
    let mut child = trm_command()
        .args(["cargo", "build", "--frobnicate", "--no-stats"])
        .current_dir(&dir)
        .env("PATH", &path)
        .env("TRM_QUIET_MS", "100")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (err, err_reader) = collect(child.stderr.take().unwrap());
    let partial = wait_until(|| err.lock().unwrap().contains("--no-sta"));
    std::thread::sleep(std::time::Duration::from_millis(500));
    fs::write(dir.join("go"), "").unwrap();
    let noticed = wait_until(|| err.lock().unwrap().contains("Compiling dep"));
    fs::write(dir.join("end"), "").unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1));
    err_reader.join().unwrap();
    assert!(partial && noticed);
    assert_eq!(
        *err.lock().unwrap(),
        "error: unexpected argument '--no-stats' found\n\
         [trm: no output for 0s; last hidden lines:]\n   Compiling dep v1.0.0\n\
         trm: if --no-stats was meant for trm, put it first: trm cargo --no-stats …\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn the_totals_start_a_new_line_after_a_very_long_unfinished_one() {
    let (dir, path) = fake_build_tools(
        "build_totals",
        "echo 'test result: ok. 1 passed; 0 failed; 0 ignored'\n\
         head -c 200000 /dev/zero | tr '\\0' x\n",
    );
    let out = trm_command()
        .args(["cargo", "test"])
        .current_dir(&dir)
        .env("PATH", &path)
        .output()
        .unwrap();
    assert!(out.status.success());
    let expected = format!(
        "{}\ntest result: ok. 1 passed; 0 failed\n",
        "x".repeat(200000)
    );
    assert!(out.stdout == expected.as_bytes());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn merged_output_keeps_an_unfinished_line_whole() {
    for redirect in ["", " >&2"] {
        // Progress, half a line, a pause, the rest, and an unfinished last line
        let (dir, path) = fake_build_tools(
            "build_merged",
            &format!(
                "echo '   Compiling dep v1.0.0' >&2\nprintf 'diagnostic: spl'{redirect}\n\
                 while [ ! -e go ]; do sleep 0.05; done\necho 'it message'{redirect}\n\
                 while [ ! -e end ]; do sleep 0.05; done\nprintf 'last words' >&2\nexit 1\n"
            ),
        );
        let (reader, writer) = std::io::pipe().unwrap();
        // The command holds the writers: drop it, or the reader never sees the end
        let mut child = {
            let mut command = trm_command();
            command
                .args(["cargo", "test"])
                .current_dir(&dir)
                .env("PATH", &path)
                .env("TRM_QUIET_MS", "100")
                .stdout(writer.try_clone().unwrap())
                .stderr(writer);
            command.spawn().unwrap()
        };
        let (seen, seen_reader) = collect(reader);
        let partial = wait_until(|| seen.lock().unwrap().contains("diagnostic: spl"));
        std::thread::sleep(std::time::Duration::from_millis(500));
        fs::write(dir.join("go"), "").unwrap();
        let noticed = wait_until(|| seen.lock().unwrap().contains("Compiling dep"));
        fs::write(dir.join("end"), "").unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(1));
        seen_reader.join().unwrap();
        assert!(partial && noticed, "{redirect:?}");
        assert_eq!(
            *seen.lock().unwrap(),
            "diagnostic: split message\n\
             [trm: no output for 0s; last hidden lines:]\n   Compiling dep v1.0.0\n\
             last words\n",
            "{redirect:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn hooks_leave_a_command_alone_when_input_nests_too_deeply() {
    for (target, command, expected) in [
        ("claude", r#""tool_input":{"command":"rg foo src/"}"#, ""),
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

#[test]
fn a_raw_read_prints_as_it_reads() {
    use std::io::{Read, Write};
    use std::process::Stdio;
    let mut child = trm_command()
        .args(["read", "-", "--raw", "--no-stats"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut first = [0u8; 5];
        stdout.read_exact(&mut first).unwrap();
        tx.send(first).unwrap();
        let mut rest = Vec::new();
        stdout.read_to_end(&mut rest).unwrap();
        rest
    });
    stdin.write_all(&b"line\n".repeat(40_000)).unwrap();
    let early = rx.recv_timeout(std::time::Duration::from_secs(10));
    drop(stdin);
    assert!(child.wait().unwrap().success());
    assert_eq!(early, Ok(*b"line\n"), "nothing before the input ended");
    assert_eq!(reader.join().unwrap().len(), 5 * 40_000 - 5);
}

#[test]
fn unformatted_reads_keep_bytes_across_chunks() {
    let dir = temp_dir("read_chunks");
    let file = dir.join("wide.txt");
    // Multi-byte characters and invalid bytes across every chunk boundary
    let mut bytes = Vec::new();
    for i in 0..30_000 {
        bytes.extend_from_slice(format!("{i} é€😀 ").as_bytes());
        bytes.extend_from_slice(b"\xf0\x9f\x98 \xff\r\n");
    }
    bytes.extend_from_slice(b"no newline \xe2\x82");
    fs::write(&file, &bytes).unwrap();
    let lines: Vec<&[u8]> = bytes.split_inclusive(|&b| b == b'\n').collect();
    let read = |args: &[&str]| {
        let out = trm_command()
            .arg("read")
            .arg(&file)
            .args(args)
            .arg("--no-stats")
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}");
        out.stdout
    };
    assert!(read(&["--raw"]) == bytes);
    for (range, from, to) in [
        ("1-1", 0, 1),
        ("200-9000", 199, 9000),
        ("29999-", 29998, 30001),
    ] {
        assert!(read(&["-r", range]) == lines[from..to].concat(), "{range}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_streamed_raw_read_records_the_same_content_as_an_automatic_one() {
    let dir = temp_dir("raw_delta");
    let file = dir.join("notes.txt");
    fs::write(
        &file,
        "héllo wörld, long enough to be worth a notice\n".repeat(5),
    )
    .unwrap();
    let run = |flag: &str| {
        let out = trm_command()
            .env("TRM_HOME", &dir)
            .env("TRM_SESSION", "raw_delta")
            .arg("read")
            .arg(&file)
            .arg(flag)
            .output()
            .unwrap();
        assert!(out.status.success(), "{flag}");
        String::from_utf8(out.stdout).unwrap()
    };
    run("--delta");
    run("--raw");
    let again = run("--delta");
    assert!(again.contains("unchanged since full read"), "{again}");
    let _ = fs::remove_dir_all(&dir);
}

const NOT_UTF8: &str = "[trm: invalid UTF-8 shown as \u{fffd} — use 'trm cat' for exact bytes]";

fn read_output(file: &std::path::Path, args: &[&str]) -> Vec<u8> {
    let out = trm_command()
        .arg("read")
        .arg(file)
        .args(args)
        .arg("--no-stats")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

#[test]
fn unformatted_reads_keep_the_selected_bytes_and_text_reads_say_when_they_cannot() {
    let dir = temp_dir("read_bytes");
    let file = dir.join("mixed.txt");
    let lines: [&[u8]; 5] = [
        b"clean one\r\n",
        b"bad, past ten \xff\n",
        "literal \u{fffd}\n".as_bytes(),
        b"clean four\r\n",
        b"no newline \xfe",
    ];
    fs::write(&file, lines.concat()).unwrap();
    for (args, selected) in [
        (&["--raw"][..], 0..5),
        (&["-r", "1-2"], 0..2),
        (&["--raw", "-r", "2-4"], 1..4),
        (&["-r", "5-"], 4..5),
        (&["--head", "2"], 0..2),
        (&["--raw", "--head", "9"], 0..5),
        (&["--tail", "2"], 3..5),
        (&["--raw", "--tail", "1"], 4..5),
    ] {
        assert_eq!(
            read_output(&file, args),
            lines[selected].concat(),
            "{args:?}"
        );
    }
    for (args, notices) in [
        // Nothing replaced: a clean line, and a `\u{fffd}` that is really there
        (&["-r", "1-1", "--minimal"][..], 0),
        (&["-r", "3-4", "-L"], 0),
        (&["--head", "1", "-L"], 0),
        // The bad byte is cut off before it is shown
        (&["-r", "2-2", "-c", "10"], 0),
        (&["--max-lines", "1", "-L"], 0),
        (&[], 1),
        (&["--minimal"], 1),
        (&["-r", "2-2", "-L"], 1),
        (&["--tail", "1", "-c", "80"], 1),
        (&["--raw", "-L"], 1),
    ] {
        let out = String::from_utf8(read_output(&file, args)).unwrap();
        assert_eq!(out.matches(NOT_UTF8).count(), notices, "{args:?}:\n{out}");
        assert!(
            !out.contains(|c| ('\u{fdd0}'..='\u{fdef}').contains(&c)),
            "{args:?}"
        );
        if notices == 1 {
            assert!(out.ends_with(&format!("{NOT_UTF8}\n")), "{args:?}:\n{out}");
        }
    }

    let code = dir.join("two.rs");
    fs::write(
        &code,
        b"fn clean() {\n}\n\nfn dirty() {\n    \"\xff\";\n}\n",
    )
    .unwrap();
    for (symbol, notices) in [("clean", 0), ("dirty", 1)] {
        let out = String::from_utf8(read_output(&code, &["-s", symbol])).unwrap();
        assert_eq!(out.matches(NOT_UTF8).count(), notices, "{symbol}:\n{out}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_literal_replacement_character_is_never_reported_as_replaced() {
    let dir = temp_dir("marker_exhaustion");
    let noncharacters: String = ('\u{fdd0}'..='\u{fdef}').collect();
    let file = dir.join("markers.txt");
    let mut bytes = format!("literal \u{fffd}\n{noncharacters}\n").into_bytes();
    bytes.extend_from_slice(b"bad \xff\n");
    fs::write(&file, &bytes).unwrap();
    for (args, notices) in [
        (&["--max-lines", "1"][..], 0),
        (&["-r", "1-2", "-L"], 0),
        (&["--head", "1", "-L"], 0),
        (&["--minimal"], 1),
    ] {
        let out = String::from_utf8(read_output(&file, args)).unwrap();
        assert_eq!(out.matches(NOT_UTF8).count(), notices, "{args:?}:\n{out}");
    }
    // The file's own characters come through as they are
    let out = String::from_utf8(read_output(&file, &["--minimal"])).unwrap();
    assert!(out.contains(&noncharacters), "{out}");

    // No marker left: say so instead of guessing which characters were replaced
    let all: String = noncharacters
        .chars()
        .chain('\u{e000}'..='\u{f8ff}')
        .collect();
    let mut bytes = format!("literal \u{fffd}\n{all}\n").into_bytes();
    bytes.extend_from_slice(b"bad \xff\n");
    fs::write(&file, &bytes).unwrap();
    let out = trm_command()
        .arg("read")
        .arg(&file)
        .args(["--max-lines", "1", "--no-stats"])
        .output()
        .unwrap();
    assert!(!out.status.success() && out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("use --raw or 'trm cat'"), "{err}");
    assert_eq!(read_output(&file, &["--raw"]), bytes);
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
fn ls_forms_that_are_not_shortened_become_ls_itself() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;
    let dir = temp_dir("ls_exec");
    let ls = dir.join("ls");
    fs::write(&ls, "#!/bin/sh\necho $$\n").unwrap();
    fs::set_permissions(&ls, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    for args in [&["ls", "-li"][..], &["ls", "-G"], &["ls", "--raw", "-l"]] {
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
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_counts_each_claude_tool_call_once() {
    let dir = temp_dir("audit_repeats");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&transcripts).unwrap();
    let log = dir.join("events.jsonl");
    let session = "22222222-aaaa-bbbb-cccc-000000000002";
    // A Claude row holding Bash calls; `id` is empty for a row that has none
    let row = |kind: &str, calls: &[(&str, &str)]| {
        let content: Vec<String> = calls
            .iter()
            .map(|(id, command)| {
                let id = if id.is_empty() {
                    String::new()
                } else {
                    format!("\"id\":\"{id}\",")
                };
                format!(
                    "{{\"type\":\"tool_use\",{id}\"name\":\"Bash\",\"input\":{{\"command\":\"{command}\"}}}}"
                )
            })
            .collect();
        format!(
            "{{\"type\":\"{kind}\",\"timestamp\":\"2020-01-01T00:00:01Z\",\"message\":{{\"content\":[{}]}}}}\n",
            content.join(",")
        )
    };
    let pair = [("a", "cat one.txt"), ("b", "cat two.txt")];
    let first = row("assistant", &pair)
        // The same calls, stored again as the request that was sent
        + &row("api-request-blob", &pair)
        + &row("api-request-blob", &pair[..1])
        // Another call with the same text is its own call
        + &row("assistant", &[("c", "cat one.txt")])
        // Without an id, nothing says two rows are one call
        + &row("assistant", &[("", "ls")])
        + &row("assistant", &[("", "ls")]);
    fs::write(transcripts.join(format!("{session}.jsonl")), first).unwrap();
    // A resumed session repeats earlier calls in a new file
    fs::write(
        transcripts.join("resumed.jsonl"),
        row("assistant", &[("a", "cat one.txt"), ("d", "cat three.txt")]),
    )
    .unwrap();
    let out = telemetry_command(&log)
        .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
        .args(["audit", "--since", "all", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let report = String::from_utf8(out.stdout).unwrap();
    for count in ["\"cat\":4", "\"ls\":2", "\"bypasses\":6", "\"total\":6"] {
        assert!(report.contains(count), "{count}: {report}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_credits_a_resumed_call_to_the_session_that_ran_it() {
    let dir = temp_dir("audit_resumed");
    let work = dir.join("work");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&transcripts).unwrap();
    fs::write(work.join("f"), "alpha\n").unwrap();
    let cwd = fs::canonicalize(&work).unwrap();
    let sessions = [
        "33333333-aaaa-bbbb-cccc-000000000001",
        "99999999-aaaa-bbbb-cccc-000000000009",
    ];
    // Either file may be read first, so each session takes a turn as the original
    for (original, resumed) in [(sessions[0], sessions[1]), (sessions[1], sessions[0])] {
        // A resumed copy may keep the call's time or carry its own, later one
        for resumed_hour in [0, 1] {
            let log = dir.join("events.jsonl");
            let _ = fs::remove_file(&log);
            // What the hook runs for `grep alpha f`, recorded under the original only
            let hooked = telemetry_command(&log)
                .env("TRM_AGENT", "claude")
                .env("TRM_SESSION", original)
                .args(["grep", "--max", "50", "--max-chars", "180", "alpha", "f"])
                .current_dir(&work)
                .output()
                .unwrap();
            assert!(hooked.status.success());
            let event = fs::read_to_string(&log).unwrap();
            let (_, rest) = event.split_once(",\"cmd\"").unwrap();
            fs::write(&log, format!("{{\"ts\":1577836805,\"cmd\"{rest}")).unwrap();

            for (session, hour) in [(original, 0), (resumed, resumed_hour)] {
                let row = format!(
                    "{{\"cwd\":\"{}\",\"timestamp\":\"2020-01-01T0{hour}:00:00Z\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"shared\",\"name\":\"Bash\",\"input\":{{\"command\":\"grep alpha f\"}}}}]}}}}\n",
                    cwd.display()
                );
                fs::write(transcripts.join(format!("{session}.jsonl")), row).unwrap();
            }
            let out = telemetry_command(&log)
                .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
                .args(["audit", "--since", "all", "--json"])
                .output()
                .unwrap();
            assert!(out.status.success());
            let report = String::from_utf8(out.stdout).unwrap();
            for count in ["\"adopted\":1", "\"bypasses\":0", "\"total\":1"] {
                assert!(
                    report.contains(count),
                    "{original} first, resumed hour {resumed_hour}, {count}: {report}"
                );
            }
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

/// `YYYY-MM-DDTHH:MM:SSZ` for a time in seconds since 1970.
fn iso_utc(secs: u64) -> String {
    let (mut year, mut days) = (1970u64, secs / 86_400);
    let leap = |y: u64| y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    while days >= 365 + u64::from(leap(year)) {
        days -= 365 + u64::from(leap(year));
        year += 1;
    }
    let february = 28 + u64::from(leap(year));
    let mut month = 1;
    for length in [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        if days < length {
            break;
        }
        days -= length;
        month += 1;
    }
    let time = secs % 86_400;
    format!(
        "{year:04}-{month:02}-{:02}T{:02}:{:02}:{:02}Z",
        days + 1,
        time / 3600,
        time / 60 % 60,
        time % 60
    )
}

#[test]
fn audit_applies_the_cutoff_to_when_a_repeated_call_first_ran() {
    let dir = temp_dir("audit_cutoff_repeats");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&transcripts).unwrap();
    let log = dir.join("events.jsonl");
    // A row for one Bash call; without a time it is a stored request
    let row = |id: &str, time: Option<&str>| {
        let time = time.map_or_else(
            || "\"type\":\"api-request-blob\",".to_string(),
            |t| format!("\"type\":\"assistant\",\"timestamp\":\"{t}\","),
        );
        format!(
            "{{{time}\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"Bash\",\"input\":{{\"command\":\"cat {id}.txt\"}}}}]}}}}\n"
        )
    };
    let audit = |since: &str| {
        let out = telemetry_command(&log)
            .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
            .args(["audit", "--since", since, "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{since}");
        String::from_utf8(out.stdout).unwrap()
    };
    let counted = |report: &str, total: usize| {
        let field = format!("\"total\":{total},");
        assert!(report.contains(&field), "{field}: {report}");
    };
    let write = |name: &str, rows: String| fs::write(transcripts.join(name), rows).unwrap();

    // The original may be read before or after its resumed copy
    for (original, resumed) in [("1.jsonl", "2.jsonl"), ("2.jsonl", "1.jsonl")] {
        write(original, row("a", Some("2020-01-01T00:00:00Z")));
        write(resumed, row("a", Some("2020-01-01T01:00:00Z")));
        counted(&audit("2020-01-01T00:30:00Z"), 0);
        counted(&audit("2020-01-01T00:00:00Z"), 1);

        // A stored request takes its neighbor's time only if no copy has its own
        let earlier = row("z", Some("2019-01-01T00:00:00Z"));
        write(original, row("a", Some("2020-01-01T01:00:00Z")));
        write(resumed, earlier.clone() + &row("a", None));
        counted(&audit("2020-01-01T00:30:00Z"), 1);
        write(original, row("a", Some("2020-01-01T00:00:00Z")));
        write(
            resumed,
            row("y", Some("2020-01-01T02:00:00Z")) + &row("a", None),
        );
        counted(&audit("2020-01-01T00:30:00Z"), 1); // only `y`
    }

    // A relative window skips old files, but not the calls they were first to record
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let old = now - 3 * 86_400;
    write("1.jsonl", row("b", Some(&iso_utc(old))));
    write(
        "2.jsonl",
        row("b", Some(&iso_utc(now - 60))) + &row("c", Some(&iso_utc(now - 60))),
    );
    // Reading old files must not add what only they hold, dated or not
    write("3.jsonl", row("d", None));
    write("4.jsonl", row("e", Some(&iso_utc(now - 60))));
    for name in ["1.jsonl", "3.jsonl", "4.jsonl"] {
        fs::File::options()
            .write(true)
            .open(transcripts.join(name))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(old))
            .unwrap();
    }
    let report = audit("1d");
    counted(&report, 1); // only `c`
    assert!(report.contains("\"files_scanned\":1,"), "{report}");
    counted(&audit("7d"), 4);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audit_gives_each_hook_event_to_the_command_that_made_it() {
    let dir = temp_dir("audit_event_owner");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&transcripts).unwrap();
    let log = dir.join("events.jsonl");
    fs::write(dir.join("f"), "x\n").unwrap();
    // One real record, to be moved to any time and session
    let made = telemetry_command(&log)
        .env("TRM_AGENT", "claude")
        .env("TRM_SESSION", "template")
        .args(["git", "--version"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(made.status.success());
    let status = telemetry_command(&log)
        .env("TRM_AGENT", "claude")
        .env("TRM_SESSION", "template")
        .args(["read", "f"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(status.status.success());
    let template = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .find(|line| line.contains("\"cmd\":\"read\""))
        .unwrap()
        .to_string();
    let (_, rest) = template.split_once(",\"cmd\"").unwrap();
    // 2020-01-01T00:00:00Z
    let start = 1_577_836_800u64;
    let event = |second: u64, session: &str| {
        let line = format!("{{\"ts\":{},\"cmd\"{rest}", start + second);
        line.replace(
            "\"session\":\"template\"",
            &format!("\"session\":\"{session}\""),
        ) + "\n"
    };
    let row = |id: &str, second: u64| {
        format!(
            "{{\"timestamp\":\"{}\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"Bash\",\"input\":{{\"command\":\"cat f\"}}}}]}}}}\n",
            iso_utc(start + second)
        )
    };
    let audit = |files: &[(&str, String)], events: String, since: u64| {
        let _ = fs::remove_dir_all(&transcripts);
        fs::create_dir_all(&transcripts).unwrap();
        for (name, rows) in files {
            fs::write(transcripts.join(name), rows).unwrap();
        }
        fs::write(&log, events).unwrap();
        let out = telemetry_command(&log)
            .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
            .args(["audit", "--since", &iso_utc(start + since), "--json"])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };

    // A call before the window keeps the event it made, even one recorded inside it
    let report = audit(
        &[("s1.jsonl", row("before", 0) + &row("inside", 20))],
        event(15, "s1") + &event(25, "s1"),
        10,
    );
    assert!(report.contains("\"adopted\":1,\"bypasses\":0"), "{report}");
    let report = audit(
        &[("s1.jsonl", row("before", 0) + &row("inside", 5))],
        event(15, "s1"),
        3,
    );
    assert!(report.contains("\"adopted\":0,\"bypasses\":1"), "{report}");

    // A call two sessions hold leaves the one-session call its only possible event
    for (resumed, own) in [("s1", "s2"), ("s2", "s1")] {
        let report = audit(
            &[
                (&format!("{own}.jsonl"), row("shared", 0) + &row("only", 5)),
                (&format!("{resumed}.jsonl"), row("shared", 0)),
            ],
            event(10, own) + &event(30, resumed),
            0,
        );
        assert!(
            report.contains("\"adopted\":2,\"bypasses\":0"),
            "{own}: {report}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_claude_hook_leaves_commands_alone_in_auto_mode() {
    let hook = |mode: Option<&str>| {
        let mode = mode.map_or_else(String::new, |m| format!("\"permission_mode\":\"{m}\","));
        let input = format!("{{{mode}\"tool_input\":{{\"command\":\"cargo test\"}}}}");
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
    };
    // No output: Claude Code reviews and runs the command as it was submitted
    assert_eq!(hook(Some("auto")), "");
    for mode in [
        None,
        Some("default"),
        Some("plan"),
        Some("acceptEdits"),
        Some("dontAsk"),
        Some("bypassPermissions"),
    ] {
        assert!(hook(mode).contains("trm cargo test"), "{mode:?}");
    }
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
            ("kill -INT $$", 130),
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

#[test]
fn json_passes_through_unless_a_summary_is_asked_for() {
    use std::io::Write;
    use std::process::Stdio;
    let run = |args: &[&str], input: &[u8]| {
        let mut child = trm_command()
            .args(args)
            .arg("--no-stats")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        let writer = std::thread::spawn(move || stdin.write_all(&input).unwrap());
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    // One failure near the end of 100 rows: the row a summary would not show
    let rows: Vec<String> = (0..100)
        .map(|i| {
            let status = if i == 93 { "FAILED" } else { "ok" };
            format!(r#"{{"id":{i},"status":"{status}","detail":"row number {i}"}}"#)
        })
        .collect();
    let json = format!("{{\"error\":null,\"rows\":[{}]}}\n", rows.join(",\n"));
    assert!(json.len() > 2048);
    for args in [&["pipe"][..], &["pipe", "--logs"]] {
        assert_eq!(run(args, json.as_bytes()), json, "{args:?}");
    }
    let summary = run(&["pipe", "--summary"], json.as_bytes());
    assert!(!summary.contains("FAILED"), "{summary}");
    assert!(summary.contains("sample"), "{summary}");
    assert!(summary.contains("not every row"), "{summary}");
    assert!(summary.contains("without --summary"), "{summary}");
    // Asking for everything wins
    for args in [
        &["pipe", "--summary", "--raw"][..],
        &["pipe", "--summary", "--all"],
    ] {
        assert_eq!(run(args, json.as_bytes()), json, "{args:?}");
    }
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
        &["git", "-C", ".", "diff"],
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
    for args in [&["git", "diff"][..], &["git", "show"], &["git", "status"]] {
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

#[test]
fn a_table_is_previewed_only_when_a_summary_is_asked_for() {
    use std::io::Write;
    use std::process::Stdio;
    let run = |args: &[&str], input: &[u8]| {
        let mut child = trm_command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let input = input.to_vec();
        let writer = std::thread::spawn(move || stdin.write_all(&input).unwrap());
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    // One failing row after the rows a preview shows (the first ten and the last three)
    let rows: String = (0..40)
        .map(|i| {
            format!(
                "| {i:<2} | {:<6} |\n",
                if i == 20 { "FAILED" } else { "ok" }
            )
        })
        .collect();
    let table = format!(
        "+----+--------+\n| id | status |\n+----+--------+\n{rows}+----+--------+\n40 rows in set\n"
    );
    // Bare `trm` reads standard input too
    for args in [&[][..], &["pipe"], &["pipe", "--logs"]] {
        assert_eq!(run(args, table.as_bytes()), table, "{args:?}");
    }
    let preview = run(&["pipe", "--summary"], table.as_bytes());
    assert!(!preview.contains("FAILED"), "{preview}");
    assert!(preview.contains("rows omitted"), "{preview}");
    assert!(preview.contains("a preview, not every row"), "{preview}");
    assert!(preview.contains("without --summary"), "{preview}");
    for args in [
        &["pipe", "--summary", "--raw"][..],
        &["pipe", "--summary", "--all"],
    ] {
        assert_eq!(run(args, table.as_bytes()), table, "{args:?}");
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
    let note = "Claude Code defaults to auto mode. The TRM hook leaves commands unchanged in auto mode. Run commands with trm explicitly to get trimming.";
    let settings = home.join(".claude/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    // No hook, even with auto as the default: nothing to explain
    fs::write(&settings, r#"{"permissions":{"defaultMode":"auto"}}"#).unwrap();
    assert!(!run(&["doctor"]).contains("defaults to auto mode"));
    fs::remove_file(&settings).unwrap();

    run(&["install", "--hook", "--only", "claude"]);
    assert!(!run(&["doctor"]).contains("defaults to auto mode"));
    for (mode, noted) in [("auto", true), ("default", false), ("acceptEdits", false)] {
        let original = fs::read_to_string(&settings).unwrap();
        let with_mode = original.replacen(
            '{',
            &format!("{{\"permissions\":{{\"defaultMode\":\"{mode}\"}},"),
            1,
        );
        fs::write(&settings, with_mode).unwrap();
        let doctor = run(&["doctor"]);
        assert_eq!(doctor.contains(note), noted, "{mode}: {doctor}");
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

#[test]
fn audit_keeps_piped_commands_out_of_adoption_and_counts_them_by_form() {
    let dir = temp_dir("audit_piped");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&transcripts).unwrap();
    let log = dir.join("events.jsonl");
    let commands = [
        // Piped: native first command, `trm` first command, `trm` as the last stage
        "cargo test | tail",
        "cargo test 2>&1 | tail",
        "trm cargo test | tail",
        "cargo test | trm",
        "trm cargo test | trm",
        "grep -rn x . | head",
        "ls -la | grep rs",
        "cargo test |& trm",
        "cargo test |\n  trm",
        // Not piped: a quoted `|`, `||`, and plain commands
        "rg 'a|b' src",
        "cargo test || true",
        "trm rg needle src",
        // One pipeline and one direct command in the same call
        "cargo test 2>&1 | tail && trm git status",
    ];
    let rows: String = commands
        .iter()
        .map(|command| {
            format!(
                "{{\"timestamp\":\"2020-01-01T00:00:01Z\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":{}}}}}]}}}}\n",
                json_quote(command)
            )
        })
        .collect();
    fs::write(transcripts.join("s.jsonl"), rows).unwrap();
    let audit = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
            .args(["audit", "--since", "all"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let json = audit(&["--json"]);
    // Adoption counts only the 4 calls that were not piped: 2 trm, 2 native
    for expected in [
        "\"adopted\":2,\"bypasses\":2,\"total\":4,\"adoption_pct\":50.0",
        "\"piped\":{\"total\":10,\"native\":{\"cargo\":3,\"grep\":1,\"ls\":1},\"trm_first\":{\"cargo\":2},\"into_trm\":{\"cargo\":3}",
        "\"rg\":1,\"grep\":0",
        "\"swift\":0,\"cargo\":1",
    ] {
        assert!(json.contains(expected), "{expected}: {json}");
    }
    let text = audit(&[]);
    assert!(
        text.contains("4 tracked non-piped shell commands"),
        "{text}"
    );
    assert!(text.contains("Piped (not in adoption)"), "{text}");
    assert!(text.contains("native: cargo 3, grep 1, ls 1"), "{text}");
    assert!(text.contains("trm first: cargo 2"), "{text}");
    assert!(text.contains("into trm: cargo 3"), "{text}");
    // Piped commands are no bypass to act on
    let samples = audit(&["--bypasses"]);
    assert!(!samples.contains("| tail"), "{samples}");
    let _ = fs::remove_dir_all(&dir);
}

fn json_quote(text: &str) -> String {
    format!(
        "\"{}\"",
        text.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    )
}

#[test]
fn audit_counts_a_literal_bar_as_a_direct_command() {
    let dir = temp_dir("audit_literal_bar");
    let transcripts = dir.join("transcripts");
    fs::create_dir_all(&transcripts).unwrap();
    let log = dir.join("events.jsonl");
    let commands = [
        r"rg a\|b src",
        "cargo test >| log.txt",
        "cargo test 2>| log.txt",
        "cargo test | tail",
    ];
    let rows: String = commands
        .iter()
        .map(|command| {
            format!(
                "{{\"timestamp\":\"2020-01-01T00:00:01Z\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{{\"command\":{}}}}}]}}}}\n",
                json_quote(command)
            )
        })
        .collect();
    fs::write(transcripts.join("s.jsonl"), rows).unwrap();
    let out = telemetry_command(&log)
        .env("TRM_AUDIT_DIR", format!("claude:{}", transcripts.display()))
        .args(["audit", "--since", "all", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let json = String::from_utf8(out.stdout).unwrap();
    for expected in [
        "\"rg\":1,",
        "\"cargo\":2,",
        "\"bypasses\":3,\"total\":3",
        "\"piped\":{\"total\":1,\"native\":{\"cargo\":1}",
    ] {
        assert!(json.contains(expected), "{expected}: {json}");
    }
    let _ = fs::remove_dir_all(&dir);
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
