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
    assert!(tracked.contains("PublicType"), "{tracked}");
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
fn repo_map_names_new_files_and_those_of_the_top_folder() {
    let dir = temp_dir("repo_map_new");
    for (name, text) in [
        ("README.md", "# Fixture\n"),
        (".gitignore", "ignored.rs\nignored/\n"),
        ("ignored/a.rs", "pub fn a() {}\n"),
        ("ignored.rs", "pub fn ignored() {}\n"),
        ("src/old.rs", "pub fn old() {}\n"),
        ("src/new.rs", "pub fn just_written() {}\n"),
        // Build output of a project that does not ignore it yet
        ("target/built.rs", "pub fn built() {}\n"),
        (
            "venv/lib/site-packages/pip/main.py",
            "def pip():\n    pass\n",
        ),
        (
            "env/lib/site-packages/pip/main.py",
            "def pip():\n    pass\n",
        ),
    ] {
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    let git = |args: &[&str]| {
        let mut command = Command::new("git");
        assert!(
            command
                .current_dir(&dir)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    let map = |args: &[&str]| {
        let output = trm_command().current_dir(&dir).args(args).output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    let expected = "Repo map (4 files)
  src/ (2 files)
  ./ (2 files): .gitignore, README.md
src/new.rs:1 pub fn just_written() {}
src/old.rs:1 pub fn old() {}
";
    // Nothing added yet, then a part, then all but the build output
    git(&["init", "-q"]);
    assert_eq!(map(&["map"]), expected);
    git(&["add", "README.md", ".gitignore", "src/old.rs"]);
    assert_eq!(map(&["map"]), expected);
    git(&["add", "src/new.rs"]);
    assert_eq!(map(&["map"]), expected);
    // A file that was moved or deleted is gone at once, not when that is added
    git(&["mv", "src/new.rs", "src/moved.rs"]);
    fs::rename(dir.join("src/moved.rs"), dir.join("src/new.rs")).unwrap();
    assert_eq!(map(&["map"]), expected);
    // Asked for a folder that Git ignores
    let target = map(&["map", "ignored"]);
    assert_eq!(
        target,
        "Repo map (1 files)\n  ./ (1 files): a.rs\nignored/a.rs:1 pub fn a() {}\n"
    );

    // The count says how many there are, and what is left out is named by its kind
    for i in 10..40 {
        fs::write(dir.join(format!("note{i}.md")), "").unwrap();
    }
    let long = map(&["map"]);
    let row = "  ./ (32 files): .gitignore, README.md, note10.md, note11.md, note12.md, note13.md, \
               note14.md, note15.md, note16.md, note17.md, note18.md, note19.md (+20 more)\n";
    assert!(long.contains(row) && !long.contains("Omitted"), "{long}");
    fs::write(dir.join("src/old.rs"), "pub fn old() {}\n".repeat(7)).unwrap();
    let long = map(&["map"]);
    assert!(long.ends_with("\nOmitted: 2 symbols\n"), "{long}");
    // Folders come before the names of files, which leave no room for them otherwise
    for i in 10..28 {
        fs::create_dir(dir.join(format!("part{i}"))).unwrap();
        fs::write(dir.join(format!("part{i}/a.md")), "").unwrap();
    }
    let long = map(&["map"]);
    for i in 10..28 {
        assert!(long.contains(&format!("  part{i}/ (1 files)\n")), "{long}");
    }
    fs::remove_dir_all(dir).unwrap();
}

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

/// Claude Code reads `AGENTS.md` only without instructions of its own: a `CLAUDE.md` with
/// nothing but the note would hide the project's rules from it.
#[test]
fn map_on_leaves_agents_md_readable_for_claude_code() {
    let dir = temp_dir("map_note_claude");
    let note = |name: &str| {
        fs::read_to_string(dir.join(name)).is_ok_and(|text| text.contains("run `trm map`"))
    };
    let run = |args: &[&str]| {
        let out = trm_command()
            .env("TRM_HOME", dir.join("home"))
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        String::from_utf8(out.stdout).unwrap()
    };
    fs::create_dir(dir.join(".git")).unwrap();

    // Neither file: the one that all agents read
    run(&["map", "on"]);
    assert!(note("AGENTS.md") && !dir.join("CLAUDE.md").exists());
    run(&["map", "off"]);
    assert!(!dir.join("AGENTS.md").exists());

    fs::write(dir.join("AGENTS.md"), "# Rules\n").unwrap();
    let out = run(&["map", "on"]);
    assert!(out.contains("CLAUDE.md: not needed"), "{out}");
    assert!(note("AGENTS.md") && !dir.join("CLAUDE.md").exists());

    // What an earlier version left behind goes, and an empty file stays as it is
    let agents = fs::read_to_string(dir.join("AGENTS.md")).unwrap();
    fs::write(dir.join("CLAUDE.md"), agents.replace("# Rules\n\n", "")).unwrap();
    let out = run(&["map", "on"]);
    assert!(out.contains("CLAUDE.md: removed"), "{out}");
    assert!(note("AGENTS.md") && !dir.join("CLAUDE.md").exists());
    fs::write(dir.join("CLAUDE.md"), "<!-- later -->\n").unwrap();
    run(&["map", "on"]);
    assert_eq!(
        fs::read_to_string(dir.join("CLAUDE.md")).unwrap(),
        "<!-- later -->\n"
    );

    // With instructions of its own Claude Code does not read AGENTS.md: it needs the note
    fs::write(dir.join("CLAUDE.md"), "# Mine\n").unwrap();
    run(&["map", "on"]);
    assert!(note("AGENTS.md") && note("CLAUDE.md"));
    fs::remove_file(dir.join("CLAUDE.md")).unwrap();
    fs::write(dir.join("CLAUDE.local.md"), "# Mine\n").unwrap();
    run(&["map", "on"]);
    assert!(note("CLAUDE.md"));
    fs::remove_file(dir.join("CLAUDE.local.md")).unwrap();

    // They can be in a folder above the checkout too
    let inner = dir.join("inner");
    fs::create_dir_all(inner.join(".git")).unwrap();
    fs::write(inner.join("AGENTS.md"), "# Rules\n").unwrap();
    fs::write(dir.join("CLAUDE.md"), "# Shared\n").unwrap();
    run(&["map", "on", "inner"]);
    assert!(note("inner/AGENTS.md") && note("inner/CLAUDE.md"));

    // A link to CLAUDE.md needs its text, also where that is only the note
    #[cfg(unix)]
    {
        fs::remove_file(dir.join("CLAUDE.md")).unwrap();
        fs::remove_file(inner.join("AGENTS.md")).unwrap();
        std::os::unix::fs::symlink("CLAUDE.md", inner.join("AGENTS.md")).unwrap();
        let out = run(&["map", "on", "inner"]);
        assert!(out.contains("CLAUDE.md: unchanged"), "{out}");
        assert!(note("inner/AGENTS.md") && note("inner/CLAUDE.md"));
    }
    fs::remove_dir_all(dir).unwrap();
}
