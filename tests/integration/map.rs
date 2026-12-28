use super::*;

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

    fs::create_dir_all(dir.join("src/dist")).unwrap();
    fs::write(dir.join("src/dist/index.js"), "export function dist() {}\n").unwrap();
    for args in [&["init", "-q"][..], &["add", "src/main.rs", "src/dist"][..]] {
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
    // The name of a folder does not make a tracked file build output
    assert!(tracked.contains("src/dist/index.js:1"), "{tracked}");
    assert!(
        tracked.find("Entry: src/main.rs") < tracked.find("Entry: src/dist/index.js"),
        "{tracked}"
    );
    assert_eq!(
        fs::read_to_string(&scratch_log).unwrap(),
        "existing events\n"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn map_on_asks_the_checkouts_agents_to_run_map_and_off_takes_it_back() {
    let dir = temp_dir("map_note");
    fs::create_dir(dir.join(".git")).unwrap();
    fs::write(dir.join(".git/trm-map"), "on 10\n").unwrap();
    fs::write(dir.join("CLAUDE.md"), "# Mine\n").unwrap();
    let log = dir.join("events.jsonl");
    let root = dir.canonicalize().unwrap();
    fs::write(
        &log,
        format!(
            "{{\"ts\":20,\"cmd\":\"map\",\"path\":{:?},\"lang\":\"text\",\"req_mode\":\"map\",\"eff_mode\":\"map\",\"raw_bytes\":0,\"out_bytes\":0,\"raw_tokens\":0,\"out_tokens\":0}}\n",
            root.to_str().unwrap()
        ),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_HOME", dir.join("home"))
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr),
        )
    };
    let recommend = || run(&["stats", "--since", "all", "--recommend"]).1;
    let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap();

    // On, but no agent was ever asked: say so and offer the fix
    let before = recommend();
    assert!(before.contains("Tell agents to run map in "), "{before}");

    let (ok, out) = run(&["map", "on"]);
    assert!(ok && out.contains("AGENTS.md: installed"), "{out}");
    assert!(out.contains("Start a new agent session"), "{out}");
    for name in ["CLAUDE.md", "AGENTS.md"] {
        assert_eq!(read(name).matches("run `trm map`").count(), 1, "{name}");
    }
    assert!(read("CLAUDE.md").starts_with("# Mine\n\n<!-- trm-map:start -->\n"));
    assert_eq!(read(".git/trm-map"), "on 10\n", "the trial keeps its start");
    assert!(run(&["map", "on"]).1.contains("AGENTS.md: unchanged"));
    let after = recommend();
    assert!(!after.contains("Tell agents to run map"), "{after}");
    assert!(after.contains("waiting for first use"), "{after}");

    let (ok, out) = run(&["map", "off"]);
    assert!(ok && !out.contains("new agent session"), "{out}");
    assert_eq!(read("CLAUDE.md"), "# Mine\n");
    assert!(!dir.join("AGENTS.md").exists());
    let backups = fs::read_dir(&dir)
        .unwrap()
        .filter(|entry| {
            let name = entry.as_ref().unwrap().file_name();
            name.to_string_lossy().starts_with("AGENTS.md.")
        })
        .count();
    assert_eq!(backups, 0, "a file holding only the note needs no backup");

    // A link out of the checkout may lead to the user's global rules: leave it alone,
    // but do not let it block the setting
    let outside = temp_dir("map_note_outside").join("global.md");
    fs::write(&outside, "global\n").unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("AGENTS.md")).unwrap();
    let (ok, out) = run(&["map", "on"]);
    assert!(ok && out.contains("AGENTS.md: left unchanged"), "{out}");
    assert!(read("CLAUDE.md").contains("run `trm map`"));
    let (ok, out) = run(&["map", "off"]);
    assert!(ok && out.contains("Map: off"), "{out}");
    assert_eq!(read("CLAUDE.md"), "# Mine\n");

    // With nowhere to put the note, turning map on would only get stuck again
    fs::remove_file(dir.join("CLAUDE.md")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("CLAUDE.md")).unwrap();
    let (ok, out) = run(&["map", "on"]);
    assert!(!ok && out.contains("outside this checkout"), "{out}");
    assert!(run(&["map", "status"]).1.contains("Map: off"));
    assert!(run(&["map", "off"]).0);
    assert_eq!(fs::read_to_string(&outside).unwrap(), "global\n");

    fs::remove_dir_all(outside.parent().unwrap()).unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn repo_map_lists_the_types_of_a_go_group_and_c_typedefs() {
    let dir = temp_dir("repo_map_types");
    fs::write(
        dir.join("a.go"),
        "package a\n\ntype (\n\tReader struct {\n\t\tx int\n\t}\n\tinner int\n)\n\nfunc Run() {\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("b.h"),
        "typedef struct {\n  int a;\n} Point;\nunion Value {\n  int a;\n};\n",
    )
    .unwrap();
    let output = trm_command().current_dir(&dir).arg("map").output().unwrap();
    let map = String::from_utf8(output.stdout).unwrap();
    for row in [
        "a.go:4 type Reader struct\n",
        "a.go:7 type inner int\n",
        "a.go:10 func Run()\n",
        "b.h:1 typedef struct { … } Point\n",
        "b.h:4 union Value\n",
    ] {
        assert!(map.contains(row), "{row}{map}");
    }
    assert!(!map.contains("type (") && !map.contains("Omitted"), "{map}");
    fs::remove_dir_all(dir).unwrap();
}
