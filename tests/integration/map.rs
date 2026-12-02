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
