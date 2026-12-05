//! The benchmark scripts build Git fixtures: they must never write to a real repository.
use super::*;

fn clean(program: &str) -> Command {
    let mut command = Command::new(program);
    // This test may itself run inside a Git hook, which sets GIT_DIR and friends
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    command
}

fn git(repo: &std::path::Path, args: &[&str]) -> String {
    let out = clean("git")
        // The developer's own configuration may sign commits or run hooks
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .current_dir(repo)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {:?}", out.stderr);
    String::from_utf8(out.stdout).unwrap()
}

#[cfg(unix)]
fn assert_leaves_inherited_repository_alone(script: &str, extra: &[&str]) {
    let victim = temp_dir(&format!("victim_{script}"));
    git(&victim, &["init", "-q"]);
    fs::write(victim.join("mine.txt"), "mine\n").unwrap();
    git(&victim, &["add", "-A"]);
    git(&victim, &["commit", "-qm", "mine"]);
    let state = || {
        [
            git(&victim, &["log", "--all", "--format=%H"]),
            git(&victim, &["ls-files", "--stage"]),
            git(&victim, &["status", "--porcelain"]),
            fs::read_to_string(victim.join(".git/config")).unwrap(),
        ]
    };
    let before = state();
    let out = clean("python3")
        .arg(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("scripts")
                .join(script),
        )
        .arg(trm_bin())
        .args(extra)
        .env("GIT_DIR", victim.join(".git"))
        .env("GIT_INDEX_FILE", victim.join(".git/index"))
        .output()
        .unwrap();
    assert_eq!(state(), before, "{script} changed the inherited repository");
    assert!(
        out.status.success(),
        "{script}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    fs::remove_dir_all(victim).unwrap();
}

#[cfg(unix)]
#[test]
fn diff_benchmark_leaves_an_inherited_repository_alone() {
    assert_leaves_inherited_repository_alone("benchmark-diffs.py", &[]);
}

#[cfg(unix)]
#[test]
fn latency_benchmark_leaves_an_inherited_repository_alone() {
    assert_leaves_inherited_repository_alone("benchmark-latency.py", &["--runs", "1"]);
}

#[cfg(unix)]
#[test]
fn diff_benchmark_does_not_count_dev_null_headers_as_changes() {
    let check = r#"
import importlib.util, sys
spec = importlib.util.spec_from_file_location("bench", sys.argv[1])
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)
sections = [["=== x ==="] + ["+a"] * bench.BUDGET,
            ["=== new ===", "--- /dev/null", "+a", "+a"],
            ["=== gone ===", "+++ /dev/null", "-a", "-a"]]
out = bench.total_limit("\n".join(sum(sections, [])))
assert "new +2/-0:" in out and "gone +0/-2:" in out, out[-200:]
"#;
    let out = clean("python3")
        .args(["-B", "-c", check])
        .arg(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/benchmark-diffs.py"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
