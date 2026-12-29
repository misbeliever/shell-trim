//! Trimmed output against the real tools. Formatting is trm's own; the facts agents
//! rely on (paths, line numbers, changed text, exit status) must come from native
//! output, and anything left out must be announced. One table per command.
//! Byte-for-byte passthrough tests live in `integration.rs`.
#![cfg(unix)]

mod common;
use common::{test_command, trm_command};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn workspace(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("trm_parity_{}_{label}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(dir: &Path, program: &str, args: &[&str]) -> Output {
    test_command(program)
        .args(args)
        .current_dir(dir)
        .env("LC_ALL", "C")
        .output()
        .unwrap()
}

fn trm(dir: &Path, args: &[&str]) -> Output {
    trm_with_path(dir, args, std::env::var("PATH").unwrap())
}

fn trm_with_path(dir: &Path, args: &[&str], path: String) -> Output {
    trm_command()
        .args(args)
        .current_dir(dir)
        .env("LC_ALL", "C")
        .env("PATH", path)
        .env("TRM_HOME", dir.join(".trm-home"))
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn write(dir: &Path, file: &str, body: &str) {
    let path = dir.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

/// The number right after `marker`, as in `(+7 more)`.
fn number_after(line: &str, marker: &str) -> Option<usize> {
    let rest = &line[line.find(marker)? + marker.len()..];
    rest.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

// ---------------------------------------------------------------- rg

type Hit = (String, usize, String);

/// An ungrouped row, `path:N:text` or context `path-N-text`. Dashes and colons occur
/// in paths too, so the fixtures mark where one ends: every file is `.txt`.
fn flat_row(line: &str) -> Option<Hit> {
    let (path, rest) = line.split_at(line.find(".txt")? + 4);
    let rest = rest.strip_prefix([':', '-'])?;
    let end = rest.find([':', '-'])?;
    Some((
        path.to_string(),
        rest[..end].parse().ok()?,
        rest[end + 1..].trim().to_string(),
    ))
}

/// Grouped `trm rg` output as hits, plus how many it says it left out.
fn rg_facts(output: &str) -> (Vec<Hit>, usize) {
    let (mut hits, mut omitted, mut group) = (Vec::new(), 0, String::new());
    let numbered = |s: &str| -> Option<(usize, String)> {
        let end = s.find(|c: char| !c.is_ascii_digit())?;
        let text = s[end..].strip_prefix([':', '-'])?;
        Some((s[..end].parse().ok()?, text.trim().to_string()))
    };
    for line in output.lines() {
        if let Some(n) = number_after(line, "[trm: +") {
            omitted += n;
        } else if let Some(n) = number_after(line, "… (+") {
            omitted += n;
        } else if let Some((n, body)) = numbered(line) {
            hits.push((group.clone(), n, body));
        } else if let Some((path, count)) = line.rsplit_once(" (")
            && count.ends_with(')')
        {
            group = path.to_string();
        } else if let Some((path, rest)) = line.split_once(':')
            && path.ends_with(".txt")
            && let Some((n, body)) = numbered(rest)
        {
            // trm's own one-match form: `path:N: text`
            hits.push((path.to_string(), n, body));
        } else if line != "--" {
            hits.push(flat_row(line).unwrap_or_else(|| panic!("line {line:?}")));
        }
    }
    (hits, omitted)
}

fn native_hits(dir: &Path, args: &[&str]) -> BTreeSet<Hit> {
    let mut full = vec!["--no-heading", "--with-filename", "-n", "--color=never"];
    full.extend_from_slice(args);
    text(&run(dir, "rg", &full).stdout)
        .lines()
        .filter(|line| *line != "--")
        .map(|line| flat_row(line).unwrap_or_else(|| panic!("native {line:?}")))
        .collect()
}

fn rg_fixture(label: &str) -> PathBuf {
    let dir = workspace(label);
    let many: String = (1..=30).map(|i| format!("needle {i}\nfiller\n")).collect();
    write(&dir, "d/many.txt", &many);
    for i in 0..12 {
        write(
            &dir,
            &format!("d/sub/f{i}.txt"),
            "x\nNeedle two: a-1-b\ny\n",
        );
    }
    write(&dir, "d/sp ace.txt", "needle: with colon:12: inside\n");
    dir
}

#[test]
fn rg_keeps_an_order_the_search_asked_rg_for() {
    let dir = rg_fixture("rg_sortr");
    let search = ["--sortr", "path", "-i", "needle", "d"];
    let mut args = vec!["rg"];
    args.extend_from_slice(&search);
    let out = text(&trm(&dir, &args).stdout);
    let (shown, _) = rg_facts(&out);
    let mut files: Vec<&str> = Vec::new();
    for (path, _, _) in &shown {
        if files.last() != Some(&path.as_str()) {
            files.push(path);
        }
    }
    // Native order for the same files, newest path first
    let mut full = vec!["--no-heading", "--with-filename", "-n", "--color=never"];
    full.extend_from_slice(&search);
    let native = text(&run(&dir, "rg", &full).stdout);
    let mut native_files: Vec<String> = Vec::new();
    for line in native.lines().filter_map(flat_row) {
        if files.contains(&line.0.as_str()) && native_files.last() != Some(&line.0) {
            native_files.push(line.0);
        }
    }
    assert!(files.len() > 2 && out.contains(" ("), "not grouped: {out}");
    assert_eq!(files, native_files, "{out}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_matches_are_native_and_omissions_are_counted() {
    let dir = rg_fixture("rg");
    for (trm_args, search) in [
        (&[][..], &["needle", "d"][..]),
        (&[], &["-i", "needle", "d"]),
        (&[], &["-w", "-i", "two", "d"]),
        (&["--max", "5"], &["needle", "d"]),
        (&["--per-file", "2"], &["-i", "needle", "d"]),
        (&["--all"], &["-i", "needle", "d"]),
        (&[], &["-C1", "needle 7", "d"]),
    ] {
        let mut args = vec!["rg"];
        args.extend_from_slice(trm_args);
        args.extend_from_slice(search);
        let out = trm(&dir, &args);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        let native = native_hits(&dir, search);
        let (shown, omitted) = rg_facts(&text(&out.stdout));
        for hit in &shown {
            assert!(native.contains(hit), "{args:?}: invented {hit:?}");
        }
        assert_eq!(shown.len() + omitted, native.len(), "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_reserves_space_for_matches_before_context() {
    let dir = workspace("rg_context_budget");
    write(
        &dir,
        "a.txt",
        &format!("{}needle a\nafter\n", "before\n".repeat(60)),
    );
    write(&dir, "b.txt", "before\nneedle b\nafter\n");
    let search = |args: &[&str]| {
        let out = trm(&dir, &[&["rg"][..], args].concat());
        assert!(out.status.success(), "{}", text(&out.stderr));
        text(&out.stdout)
    };
    let before = search(&["-B60", "needle", "a.txt"]);
    let (shown, omitted) = rg_facts(&before);
    assert_eq!((shown.len(), omitted), (50, 11), "{before}");
    assert_eq!(shown.first().unwrap().1, 12);
    assert_eq!(shown.last().unwrap().2, "needle a");
    assert!(before.contains("11 context"), "{before}");

    for limit in ["--max", "--per-file"] {
        let one = search(&["-C1", limit, "1", "needle", "b.txt"]);
        assert!(one.contains("2:needle b"), "{one}");
        assert!(one.contains("+2 context"), "{one}");
        assert!(!one.contains("before") && !one.contains("after"), "{one}");
    }

    let both = search(&["--sort", "path", "-C1", "--max", "2", "needle", "."]);
    let (shown, omitted) = rg_facts(&both);
    assert_eq!(
        shown.iter().map(|h| h.2.as_str()).collect::<Vec<_>>(),
        ["needle a", "needle b"],
        "{both}"
    );
    assert_eq!(omitted, 4, "{both}");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rg_modes_without_grouping_match_native_bytes_and_status() {
    let dir = rg_fixture("rg_exact");
    for args in [
        &["-c", "--sort", "path", "needle", "d"][..],
        &["-l", "--sort", "path", "needle", "d"],
        &["absent-pattern", "d"],
        &["(", "d"],
    ] {
        let real = run(&dir, "rg", args);
        let mut ours = vec!["rg"];
        ours.extend_from_slice(args);
        let ours = trm(&dir, &ours);
        assert_eq!(text(&ours.stdout), text(&real.stdout), "{args:?}");
        assert_eq!(text(&ours.stderr), text(&real.stderr), "{args:?}");
        assert_eq!(ours.status.code(), real.status.code(), "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// Files whose names look like row separators, with enough matches to be grouped.
fn separator_names(label: &str) -> PathBuf {
    let dir = workspace(label);
    let body: String = (1..=12)
        .map(|i| format!("before {i}\nneedle {i}\nafter {i}\n\n\n"))
        .collect();
    for name in ["v-2-x.txt", "v-2:x.txt", "a:7:b.txt"] {
        write(&dir, &format!("directory-with-a-long-name/{name}"), &body);
    }
    write(&dir, "short/v-2:x.txt", "before\nneedle \u{e9}\nafter\n");
    dir
}

const SEPARATOR_DIR: &str = "directory-with-a-long-name";

#[test]
fn rg_grouped_rows_keep_paths_that_look_like_separators() {
    let dir = separator_names("rg_separators");
    for context in [&["-C1"][..], &["-A1"], &[]] {
        let mut native_args = vec!["--null", "-n", "--with-filename"];
        native_args.extend_from_slice(context);
        native_args.extend_from_slice(&["needle", SEPARATOR_DIR]);
        let real = text(&run(&dir, "rg", &native_args).stdout);
        let native: BTreeSet<Hit> = real
            .lines()
            .filter_map(|line| {
                let (path, rest) = line.split_once('\0')?;
                let end = rest.find([':', '-'])?;
                Some((
                    path.to_string(),
                    rest[..end].parse().unwrap(),
                    rest[end + 1..].trim().to_string(),
                ))
            })
            .collect();

        let mut args = vec!["rg", "--all"];
        args.extend_from_slice(context);
        args.extend_from_slice(&["needle", SEPARATOR_DIR]);
        let output = text(&trm(&dir, &args).stdout);
        // Grouped form: a header per file, then its rows
        let (mut shown, mut path) = (BTreeSet::new(), String::new());
        for line in output.lines() {
            if line.starts_with(|c: char| c.is_ascii_digit()) {
                let end = line.find([':', '-']).unwrap();
                shown.insert((
                    path.clone(),
                    line[..end].parse().unwrap(),
                    line[end + 1..].trim().to_string(),
                ));
            } else if !line.is_empty() {
                path = line
                    .rsplit_once(" (")
                    .expect("a group header")
                    .0
                    .to_string();
            }
        }
        assert_eq!(shown, native, "{context:?}:\n{output}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_ungrouped_output_is_native_bytes() {
    let dir = workspace("rg_fallback");
    // Short names and few rows: grouping would be longer than rg's own output
    write(&dir, "c/a:1", "needle\nafter\n");
    write(&dir, "m/v-2:x", "needle\n");
    fs::write(dir.join("m/l"), b"needle \xe9\n").unwrap();
    write(&dir, "many/v-2:x.txt", "before\nneedle\nafter\n");
    for (captured, flags, target) in [
        // Captured rows are returned with their separators restored
        (true, &["-A1"][..], "c"),
        (true, &[], "m"),
        (false, &["--column"], "m"),
        // Row forms trm does not parse are left to rg
        (false, &["-N", "-C1"], "many"),
        (false, &["-NC1"], "many"),
        (false, &["--heading", "-C1"], "many"),
        (false, &["-I"], "many"),
        (false, &["--null"], "many"),
        (false, &["-il"], "many"),
        (false, &["--field-match-separator", "|"], "many"),
        // Color puts escape codes between the path and the line number
        (false, &["--color=always", "-C1"], "many"),
        (false, &["--color", "always", "-C1"], "many"),
        (false, &["--color=ansi", "-C1"], "many"),
    ] {
        let mut native_args = vec!["--sort", "path"];
        if captured {
            native_args.extend_from_slice(&["--no-heading", "--with-filename", "-n"]);
        }
        native_args.extend_from_slice(flags);
        native_args.extend_from_slice(&["needle", target]);
        let real = run(&dir, "rg", &native_args);

        let mut args = vec!["rg", "--sort", "path"];
        args.extend_from_slice(flags);
        args.extend_from_slice(&["needle", target]);
        let ours = trm(&dir, &args);
        assert_eq!(ours.stdout, real.stdout, "{args:?}");
        assert_eq!(ours.status.code(), real.status.code(), "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- find

fn find_fixture(label: &str) -> PathBuf {
    let dir = workspace(label);
    for i in 0..100 {
        write(&dir, &format!("d/sub/file{i:03}"), "");
    }
    for file in [
        "d/top",
        "d/sp ace",
        "d/name /trailing ",
        "d/name / leading",
        "d/cr\r/ends in cr\r",
        "d/other/deep/leaf",
    ] {
        write(&dir, file, "");
    }
    for build in ["node_modules", "target"] {
        write(&dir, &format!("d/{build}/output"), "");
    }
    dir
}

#[test]
fn find_lists_only_real_paths_and_counts_the_rest() {
    let dir = find_fixture("find");
    for (all, args) in [
        (false, &["d"][..]),
        (false, &["d", "-type", "f"]),
        (false, &["d", "-name", "file*"]),
        (false, &["."]),
        (true, &["."]),
        // Starting paths that a path library would rewrite
        (false, &["d/."]),
        (false, &["d/"]),
        (false, &["d/sub/.."]),
        // Appending an action must not change what these select
        (false, &["d", "-name", "file*", "-o", "-name", "top"]),
        (false, &["d", "-maxdepth", "2", "!", "-name", "top"]),
        (false, &["d", "-maxdepth", "1", "-o", "-name", "top"]),
        (false, &["d", "-mindepth", "2", "-a", "-name", "top"]),
        (
            false,
            &["d", "-name", "other", "-prune", "-o", "-type", "f"],
        ),
    ] {
        let real = run(&dir, "find", args);
        let mut ours = vec!["find"];
        if all {
            ours.push("--all");
        }
        ours.extend_from_slice(args);
        let ours = trm(&dir, &ours);
        assert_eq!(ours.status.code(), real.status.code(), "{args:?}");

        // Only the newline is find's: a carriage return belongs to the name
        let native: BTreeSet<String> = text(&real.stdout)
            .split_terminator('\n')
            .map(String::from)
            .collect();
        let (mut shown, mut hidden) = (Vec::new(), 0);
        let output = text(&ours.stdout);
        // Short native output is passed through as it is
        if ours.stdout == real.stdout {
            continue;
        }
        for line in output.split_terminator('\n') {
            if line.starts_with("[trm:") {
                // `[trm: +20 more in 1 dirs, +100 more in target — …]`
                let counts = line.match_indices('+').map(|(at, _)| &line[at..]);
                hidden += counts
                    .filter_map(|count| number_after(count, "+"))
                    .sum::<usize>();
                continue;
            }
            let (parent, names) = line
                .split_once("/ ")
                .unwrap_or_else(|| panic!("{args:?}: {line:?}\n{output}"));
            let names = names.split(" (+").next().unwrap();
            for name in names.split(", ") {
                // The "./" group holds bare starting paths and children of "."
                shown.push(if parent == "." && native.contains(name) {
                    name.to_string()
                } else {
                    format!("{parent}/{name}")
                });
            }
        }
        for path in &shown {
            assert!(native.contains(path), "{args:?}: invented {path:?}");
        }
        assert_eq!(shown.len() + hidden, native.len(), "{args:?}:\n{output}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// `trm find` has to name every path `find` prints below `args`.
fn assert_find_shows_all(dir: &Path, args: &[&str]) {
    let native = text(&run(dir, "find", args).stdout);
    let mut ours = vec!["find"];
    ours.extend_from_slice(args);
    let ours = text(&trm(dir, &ours).stdout);
    assert!(native.lines().count() > 5, "{args:?}: {native}");
    assert!(!ours.contains("[trm:"), "{args:?}: {ours}");
    if ours == native {
        return;
    }
    let shown: BTreeSet<String> = ours
        .lines()
        .flat_map(|line| {
            let (parent, names) = line.split_once("/ ").unwrap();
            names.split(", ").map(move |n| format!("{parent}/{n}"))
        })
        .collect();
    let native: BTreeSet<String> = native.lines().map(String::from).collect();
    assert_eq!(shown, native, "{args:?}");
}

#[test]
fn find_hides_no_path_for_the_name_of_its_folder() {
    let dir = workspace("find_folder_names");
    for i in 0..7 {
        for file in [
            "__pycache__/m.pyc",
            "node_modules/dep/index.js",
            "src/target/arch.rs",
            "src/main.rs",
        ] {
            write(&dir, &format!("pkgs/p{i}/{file}"), "");
        }
    }
    for args in [
        &[".", "-mindepth", "1"][..],
        &[".", "-name", "*.pyc"],
        &[".", "-name", "*.rs"],
        &["pkgs", "-name", "n*s"],
        &["pkgs", "-path", "*/dep/*"],
        &["pkgs", "-name", "target", "-prune", "-o", "-type", "f"],
    ] {
        assert_find_shows_all(&dir, args);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn find_names_build_folders_instead_of_filling_a_long_list_from_them() {
    let dir = workspace("find_build_folders");
    for i in 0..60 {
        write(&dir, &format!("app/node_modules/p{i}/README.md"), "");
        write(&dir, &format!(".build/checkouts/p{i}/README.md"), "");
    }
    for file in ["README.md", "app/README.md"] {
        write(&dir, file, "");
    }
    let find = |args: &[&str]| {
        let args = [&["find"][..], args].concat();
        text(&trm(&dir, &args).stdout)
    };
    assert_eq!(
        find(&[".", "-name", "README*"]),
        "./ README.md\n./app/ README.md\n[trm: +120 more in .build and node_modules — pass --all to show all paths]\n"
    );
    // A folder that is left out, or a name that only sounds like one, does not ask for the others
    write(&dir, "targeting-app/dist.md", "");
    for i in 0..90 {
        write(&dir, &format!("targeting-app/dist/{i}.md"), "");
    }
    for (args, hidden) in [
        (
            &[".", "-name", "*.md", "-not", "-path", "*/node_modules/*"][..],
            "+150 more in .build and dist",
        ),
        (
            &[".", "-name", "*.md", "!", "-path", "./.build/*"],
            "+150 more in node_modules and dist",
        ),
        (
            &[
                ".", "(", "-path", "./dist", "-prune", ")", "-o", "-name", "*.md",
            ],
            "+210 more in .build and node_modules and dist",
        ),
        // Here `find` lists `./.build` itself
        (
            &[".", "-path", "./.build", "-prune", "-o", "-name", "*.md"],
            "+151 more in .build and node_modules and dist",
        ),
    ] {
        let out = find(args);
        let expected = format!(
            "./app/ README.md\n./targeting-app/ dist.md\n[trm: {hidden} — pass --all to show all paths]\n"
        );
        assert!(
            out.starts_with("./ README.md") && out.ends_with(&expected),
            "{args:?}: {out}"
        );
    }
    assert_eq!(
        find(&["targeting-app", "-name", "*.md"]),
        "targeting-app/ dist.md\n[trm: +90 more in dist — pass --all to show all paths]\n"
    );
    // Too many of its own as well: both are counted
    for i in 0..100 {
        write(&dir, &format!("docs/{i}.txt"), "");
        write(&dir, &format!("a, b/target/{i}.txt"), "");
    }
    for (path, hidden) in [
        (".", "+20 more in 1 dirs, +100 more in target"),
        ("docs", "+20 more in 1 dirs"),
    ] {
        let out = find(&[path, "-name", "*.txt"]);
        let expected = format!("[trm: {hidden} — pass --all to show all paths]\n");
        assert!(out.ends_with(&expected), "{out}");
    }
    // Asked for, or nothing else to show
    for args in [
        &[".", "app/node_modules", "-name", "README*"][..],
        &[".build", "-name", "README*"],
        &["app", "-path", "*node_modules*", "-name", "*.md"],
        &[".", "-path", "*/node_modules/*", "-o", "-name", "README.md"],
        &[
            ".",
            "-path",
            "*/node_modules/*",
            "-o",
            "-name",
            "README.md",
            "!",
            "-path",
            "*/dist/*",
        ],
        &[
            ".",
            "(",
            "-path",
            "*/.build/*",
            "-o",
            "-path",
            "./app/*",
            ")",
            "-name",
            "*.md",
            "-not",
            "(",
            "-path",
            "*/dist/*",
            ")",
        ],
        &[
            ".",
            "-path",
            "*/dist",
            "-prune",
            "-o",
            "-path",
            "*/.build/*",
            "-name",
            "*.md",
            "-o",
            "-name",
            "README.md",
        ],
        &[
            "app/node_modules/",
            "app",
            "-name",
            "*.md",
            "-not",
            "-path",
            "*/.git/*",
        ],
    ] {
        let out = find(args);
        assert!(out.matches("README.md").count() >= 60, "{args:?}: {out}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn find_lists_paths_outside_build_folders_first_when_capped() {
    let dir = workspace("find_cap_order");
    // `ci/dist/app` is a project below a build folder: its own files come first too
    for top in ["big", "ci/dist/app"] {
        for i in 0..120 {
            write(&dir, &format!("{top}/node_modules/pkg/dist/f{i}.js"), "");
            write(&dir, &format!("{top}/dist/c{i}.js"), "");
            write(&dir, &format!("{top}/target/debug/x{i}.d"), "");
        }
        for file in ["src/a.js", "src/dist_util.js", "src/target.rs"] {
            write(&dir, &format!("{top}/{file}"), "");
        }
        write(&dir, &format!("{top}/tests/target_test.rs"), "");
        let (pkg, dist) = (format!("{top}/node_modules/pkg"), format!("{top}/dist"));
        let (target, src) = (format!("{top}/target"), format!("{top}/src"));
        let tests = format!("{top}/tests");
        for (args, own) in [
            (
                &[pkg.as_str(), &src, "-name", "*.js"][..],
                &["a.js", "dist_util.js"][..],
            ),
            (&[&dist, &src, "-name", "*.js"], &["a.js", "dist_util.js"]),
            (&[&target, &tests, "-type", "f"], &["target_test.rs"]),
            (
                &[top, "-path", "*target*"],
                &["target.rs", "target_test.rs"],
            ),
            (
                &[top, "-path", "*dist_util*", "-o", "-path", "*/dist/*"],
                &["dist_util.js"],
            ),
            (
                &[top, "-regex", ".*/target.*"],
                &["target.rs", "target_test.rs"],
            ),
        ] {
            let native = text(&run(&dir, "find", args).stdout).lines().count();
            let mut ours = vec!["find"];
            ours.extend_from_slice(args);
            let ours = text(&trm(&dir, &ours).stdout);
            let shown: Vec<&str> = ours
                .lines()
                .filter(|line| !line.starts_with("[trm:"))
                .flat_map(|line| line.split_once("/ ").unwrap().1.split(", "))
                .map(|name| name.split(" (+").next().unwrap())
                .collect();
            for name in own {
                assert!(shown.contains(name), "{args:?}: {name} is cut\n{ours}");
            }
            assert_eq!(shown.len(), 80, "{args:?}: {ours}");
            let cut = number_after(&ours, "[trm: +").unwrap();
            assert!(!ours.contains("more in 0 dirs"), "{args:?}: {ours}");
            assert_eq!(shown.len() + cut, native, "{args:?}: {ours}");
            assert!(ours.contains("node_modules or .git first"), "{ours}");
            assert!(ours.contains("pass --all"), "{ours}");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn find_prints_the_plain_list_when_grouping_is_longer() {
    let dir = workspace("find_plain_list");
    fs::create_dir_all(dir.join(format!("d{}", "/x".repeat(60)))).unwrap();
    let real = run(&dir, "find", &["d", "-type", "d"]);
    let ours = trm(&dir, &["find", "d", "-type", "d"]);
    assert_eq!(text(&ours.stdout), text(&real.stdout));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn find_output_that_is_not_one_path_per_line_stays_native() {
    let dir = find_fixture("find_exact");
    for args in [
        &["d/other", "-exec", "echo", "{}", ";"][..],
        &["d/missing"],
        &["d", "-print"],
        &["d", "-name"],
        &["d", "(", "-type", "f"],
        &["d", "-type", "f", "-o"],
    ] {
        let real = run(&dir, "find", args);
        let mut ours = vec!["find"];
        ours.extend_from_slice(args);
        let ours = trm(&dir, &ours);
        assert_eq!(ours.stdout, real.stdout, "{args:?}");
        assert_eq!(ours.stderr, real.stderr, "{args:?}");
        assert_eq!(ours.status.code(), real.status.code(), "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn grouped_find_keeps_a_name_with_a_newline_whole() {
    let dir = workspace("find_newline");
    for i in 0..40 {
        write(&dir, &format!("d/sub/file{i:02}"), "");
    }
    write(&dir, "d/one\ntwo/three\nfour", "");
    // Spelled like the quoted form of the name above
    write(&dir, r#"d/"one\ntwo"/literal"#, "");
    // Spelled like the group separator and the omission marker
    let marks = ["a, b", "report (+7 more)", "(+3 more)"];
    for name in marks {
        write(&dir, &format!("d/{name}"), "");
    }
    for args in [&["find", "d"][..], &["find", "--all", "d"]] {
        let ours = text(&trm(&dir, args).stdout);
        let lines: Vec<&str> = ours.lines().collect();
        for name in marks {
            let quoted = format!("\"{name}\"");
            assert!(
                lines
                    .iter()
                    .any(|l| l.starts_with("d/ ") && l.contains(&quoted)),
                "missing {quoted}:\n{ours}"
            );
        }
        assert!(lines.contains(&r#""d/one\ntwo"/ "three\nfour""#), "{ours}");
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("d/ ") && l.contains(r#""one\ntwo""#)),
            "{ours}"
        );
        assert!(lines.contains(&r#""d/\"one\\ntwo\""/ literal"#), "{ours}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn find_print0_stays_native() {
    let dir = find_fixture("find_print0");
    let args = ["d", "-print0"];
    let real = run(&dir, "find", &args);
    let ours = trm(&dir, &["find", "d", "-print0"]);
    assert_eq!(ours.stdout, real.stdout);
    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- git

fn git(dir: &Path, args: &[&str]) -> String {
    let out = run(dir, "git", args);
    assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
    text(&out.stdout)
}

fn repository(label: &str) -> PathBuf {
    let dir = workspace(label);
    git(&dir, &["init", "-q"]);
    git(&dir, &["config", "user.email", "a@b"]);
    git(&dir, &["config", "user.name", "a"]);
    git(&dir, &["config", "commit.gpgsign", "false"]);
    let long: String = (1..=200).map(|i| format!("old {i}\n")).collect();
    for (file, body) in [
        ("long", long.as_str()),
        ("edit", "a\nb\nc\n"),
        ("gone", "bye\n"),
        ("moved", "same\n"),
        ("Cargo.lock", "lock\n"),
    ] {
        write(&dir, file, body);
    }
    git(&dir, &["add", "."]);
    git(&dir, &["commit", "-qm", "base"]);
    dir
}

/// `file -> changed lines` of a diff, headers excluded.
fn changed_lines(diff: &str, header: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let (mut file, mut in_hunk, mut lines) = (String::new(), false, Vec::new());
    for line in diff.lines() {
        if let Some(name) = header(line) {
            (file, in_hunk) = (name, false);
        } else if line.starts_with("@@") {
            in_hunk = true;
        } else if in_hunk && line.starts_with(['+', '-']) {
            lines.push((file.clone(), line.to_string()));
        }
    }
    lines
}

#[test]
fn git_diff_shows_native_changes_and_announces_the_rest() {
    let dir = repository("git_diff");
    let long: String = (1..=200).map(|i| format!("new {i}\n")).collect();
    write(&dir, "long", &long);
    write(&dir, "edit", "a\nB\nc\n");
    write(&dir, "added", "hello\n");
    write(&dir, "Cargo.lock", "changed lock\n");
    fs::remove_file(dir.join("gone")).unwrap();
    git(&dir, &["mv", "moved", "renamed"]);
    git(&dir, &["add", "-A"]);

    let real = git(&dir, &["diff", "--cached"]);
    let out = trm(&dir, &["git", "diff", "--cached"]);
    assert_eq!(out.status.code(), Some(0));
    let ours = text(&out.stdout);

    let native = changed_lines(&real, |line| {
        let rest = line.strip_prefix("diff --git ")?;
        Some(rest.rsplit_once(" b/")?.1.to_string())
    });
    let shown = changed_lines(&ours, |line| {
        let name = line.strip_prefix("=== ")?;
        Some(name.split([' ']).next()?.to_string())
    });
    for change in &shown {
        assert!(native.contains(change), "invented {change:?}");
    }
    for file in ["long", "edit", "added", "gone", "renamed", "Cargo.lock"] {
        assert!(ours.contains(&format!("=== {file}")), "{file}:\n{ours}");
    }
    assert!(ours.contains("rename from moved") && ours.contains("rename to renamed"));
    assert!(ours.contains("Cargo.lock (skipped"), "{ours}");
    // Whole files are complete; the long one says how much is missing
    for file in ["edit", "added", "gone"] {
        let of = |set: &[(String, String)]| set.iter().filter(|c| c.0 == file).count();
        assert_eq!(of(&shown), of(&native), "{file}");
    }
    assert!(ours.contains("more diff lines in long"), "{ours}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn git_diff_keeps_changed_lines_that_look_like_headers() {
    let dir = repository("git_diff_headers");
    write(&dir, "edit", "-- a/removed\nb\nc\n");
    git(&dir, &["commit", "-qam", "dashes"]);
    write(&dir, "edit", "++ b/added\nb\nc\n");
    let ours = text(&trm(&dir, &["git", "diff"]).stdout);
    assert!(ours.contains("\n--- a/removed\n"), "{ours}");
    assert!(ours.contains("\n+++ b/added\n"), "{ours}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn git_status_with_any_argument_is_git_as_typed() {
    let dir = repository("git_status_long");
    write(&dir, "edit", "changed\n");
    write(&dir, "new", "");
    for option in ["--long", "--no-short", "-uall", "-sb", "-v", "."] {
        let args = ["git", "status", option];
        assert_eq!(text(&trm(&dir, &args).stdout), git(&dir, &args[1..]));
    }
    // The same goes for trm's own flags
    let native = git(&dir, &["status"]);
    assert!(native.contains("(use \"git add"), "{native}");
    for flag in ["--raw", "--all"] {
        assert_eq!(text(&trm(&dir, &["git", flag, "status"]).stdout), native);
        assert_eq!(text(&trm(&dir, &["git", "status", flag]).stdout), native);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn git_status_help_is_the_text_git_prints() {
    let dir = repository("git_status_help");
    write(&dir, "edit", "changed\n");
    for options in [
        &["-h"][..],
        &["--help-all"],
        &["-bh"],
        &["-bh1"],
        &["-uno", "-h"],
        &["edit", "-h"],
    ] {
        let args = [&["git", "status"], options].concat();
        // Older versions of git print the same text to stderr and exit with 129
        let native = run(&dir, "git", &args[1..]);
        let ours = trm(&dir, &args);
        assert!(
            [&native.stdout, &native.stderr]
                .iter()
                .any(|out| text(out).starts_with("usage: git status")),
            "{options:?}"
        );
        assert_eq!(text(&ours.stdout), text(&native.stdout), "{options:?}");
        assert_eq!(text(&ours.stderr), text(&native.stderr), "{options:?}");
        assert_eq!(ours.status.code(), native.status.code(), "{options:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_plain_git_log_shows_twenty_commits_and_always_says_what_is_left_out() {
    let dir = repository("git_log");
    let start: usize = git(&dir, &["rev-list", "--count", "HEAD"])
        .trim()
        .parse()
        .unwrap();
    let notice = "[trm: one line per commit, newest 20 at most, no author, date, message body or notes — `trm git log -20` for those, `trm git --raw log` for all]\n";
    for total in [start, 20, 21, 25] {
        let have: usize = git(&dir, &["rev-list", "--count", "HEAD"])
            .trim()
            .parse()
            .unwrap();
        for i in have..total {
            git(&dir, &["commit", "-qm", &format!("c{i}"), "--allow-empty"]);
        }
        let expected = git(&dir, &["log", "--oneline", "-n", "20"]) + notice;
        assert_eq!(
            text(&trm(&dir, &["git", "log"]).stdout),
            expected,
            "{total} commits"
        );
    }
    // A signature check would put more than one line on a commit
    git(&dir, &["config", "log.showSignature", "true"]);
    assert!(text(&trm(&dir, &["git", "log"]).stdout).ends_with(notice));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn git_log_with_any_argument_is_git_as_typed() {
    let dir = repository("git_log_args");
    for i in 0..30 {
        git(&dir, &["commit", "-qm", &format!("c{i}"), "--allow-empty"]);
    }
    for args in [
        &["log", "HEAD~25..HEAD"][..],
        &["log", "HEAD"],
        &["log", "--reverse"],
        &["log", "--grep=c1"],
        &["log", "--since=1.week"],
        &["log", "--all"],
        &["log", "--", "long"],
        &["log", "--oneline"],
        &["log", "-5"],
        &["log", "-n", "5"],
        &["log", "--max-count=5"],
        &["log", "-5", "--oneline"],
        &["log", "-5", "--stat"],
        &["log", "-p", "-n", "2"],
        &["log", "--graph", "-n5"],
        &["log", "--format=%s", "--max-count=5"],
        &["log", "-5", "HEAD"],
        &["log", "-5", "--reverse"],
        &["log", "-n", "-1"],
        &["log", "-n", "five"],
        &["log", "-n"],
        &["log", "--no-such-option"],
    ] {
        let real = run(&dir, "git", args);
        let mut ours = vec!["git"];
        ours.extend_from_slice(args);
        let ours = trm(&dir, &ours);
        assert_eq!(text(&ours.stdout), text(&real.stdout), "{args:?}");
        assert_eq!(text(&ours.stderr), text(&real.stderr), "{args:?}");
        assert_eq!(ours.status.code(), real.status.code(), "{args:?}");
    }
    // trm's own flags ask for the full list too
    let full = git(&dir, &["log"]);
    for flag in ["--raw", "--all"] {
        let out = trm(&dir, &["git", flag, "log"]);
        assert_eq!(text(&out.stdout), full, "{flag}");
    }
    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- read

#[test]
fn read_line_numbers_and_text_come_from_the_file() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    for (file, symbol) in [
        ("rust_sample.rs", "Registry"),
        ("ts_sample.ts", "UserController"),
        ("python_sample.py", "run"),
        ("go_sample.go", "Handle"),
        ("swift_sample.swift", "DashboardView"),
    ] {
        let source = fs::read_to_string(dir.join(file)).unwrap();
        let source: Vec<&str> = source.lines().collect();

        // Outline: each range starts at, or just above, the declaration it names
        let outline = text(&trm(&dir, &["read", "--outline", file]).stdout);
        let mut declarations = 0;
        for row in outline.lines().filter(|l| !l.starts_with("[trm:")) {
            let (range, name) = row.split_once("| ").unwrap_or_else(|| panic!("{row}"));
            let start = number_after(range, "L").unwrap();
            let end = number_after(range, "-").unwrap_or(start);
            assert!(start <= end && end <= source.len(), "{file}: {row}");
            let name = name.trim();
            if name.starts_with("//") || name.starts_with('#') {
                continue; // trm's own summary, such as an import count
            }
            let found = source[start - 1..end].iter().any(|l| l.contains(name));
            assert!(found, "{file}: {row}");
            declarations += 1;
        }
        assert!(declarations > 0, "{file}:\n{outline}");

        // Minimal: a numbered line is that line of the file
        let minimal = text(&trm(&dir, &["read", "--minimal", "-L", file]).stdout);
        let mut rows = 0;
        for row in minimal.lines() {
            let Some((number, body)) = row.split_once('|') else {
                continue;
            };
            let Ok(number) = number.trim().parse::<usize>() else {
                continue;
            };
            let body = body.strip_prefix(' ').unwrap_or(body);
            assert_eq!(source[number - 1].trim_end(), body, "{file}: {row:?}");
            rows += 1;
        }
        assert!(rows > 0, "{file}:\n{minimal}");

        // Range and symbol reads are exact lines
        let range = text(&trm(&dir, &["read", "-r", "3-9", file]).stdout);
        assert_eq!(range.lines().collect::<Vec<_>>(), source[2..9], "{file}");
        let by_symbol = text(&trm(&dir, &["read", "-s", symbol, file]).stdout);
        let (mut at, mut end) = (0, 0);
        for line in by_symbol.lines() {
            if line.starts_with("[L") {
                at = number_after(line, "[L").unwrap();
                end = number_after(line, "-L").unwrap();
            } else if at > 0 && at <= end {
                assert_eq!(line, source[at - 1], "{file} -s {symbol}");
                at += 1;
            }
        }
        assert!(at > 0, "{file}:\n{by_symbol}");
    }
}

// ---------------------------------------------------------------- cargo, swift

#[test]
fn build_diagnostics_keep_files_lines_and_status() {
    use std::os::unix::fs::PermissionsExt;

    let dir = workspace("build");
    for (tool, subcommand, status, noise, facts) in [
        (
            "cargo",
            "build",
            101,
            "   Compiling demo v0.1.0",
            &[
                "error[E0425]: cannot find value `x` in this scope",
                " --> src/main.rs:12:5",
                "warning: unused variable: `y`",
                " --> src/lib.rs:3:9",
            ][..],
        ),
        (
            "cargo",
            "test",
            101,
            "test tests::passes ... ok",
            &[
                "test tests::breaks ... FAILED",
                "failures:",
                "thread 'tests::breaks' panicked at src/lib.rs:40:9:",
                "assertion `left == right` failed",
                "test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out",
            ],
        ),
        (
            "swift",
            "build",
            1,
            "[3/9] Compiling Demo App.swift",
            &[
                "/w/Sources/App.swift:7:3: error: cannot find 'foo' in scope",
                "/w/Sources/Model.swift:9:1: warning: unused result",
            ],
        ),
        (
            "swift",
            "test",
            1,
            "Test Case '-[T passes]' passed (0.001 seconds).",
            &[
                "/w/Tests/T.swift:42: error: -[T breaks] : XCTAssertEqual failed",
                "Test Case '-[T breaks]' failed (0.002 seconds).",
                "Test Suite 'All tests' failed at 2026-12-28 04:56:30.634.",
                "\t Executed 2 tests, with 1 failure (0 unexpected) in 0.003 (0.004) seconds",
            ],
        ),
    ] {
        // `cargo build` reports on stderr; the others report on stdout
        let to_stderr = (tool, subcommand) == ("cargo", "build");
        let redirect = if to_stderr { " >&2" } else { "" };
        let mut script = format!("#!/bin/sh\ncat <<'EOF'{redirect}\n");
        if (tool, subcommand) == ("cargo", "test") {
            script.push_str("running 2 tests\n");
        }
        for line in std::iter::once(&noise).chain(facts) {
            script.push_str(line);
            script.push('\n');
        }
        script.push_str(&format!("EOF\nexit {status}\n"));
        let path = dir.join(tool);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();

        let search = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
        let out = trm_with_path(&dir, &[tool, subcommand], search);
        let (shown, other) = if to_stderr {
            (text(&out.stderr), text(&out.stdout))
        } else {
            (text(&out.stdout), text(&out.stderr))
        };
        assert_eq!(other, "", "{tool} {subcommand}");
        assert_eq!(out.status.code(), Some(status), "{tool} {subcommand}");
        for fact in facts {
            assert!(
                shown.lines().any(|l| l == *fact),
                "{tool} {subcommand} lost {fact:?}:\n{shown}"
            );
        }
        assert!(!shown.contains(noise), "{tool} {subcommand}:\n{shown}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// The bytes a command prints when its output is a terminal, which `script` provides.
#[cfg(unix)]
fn on_a_terminal(dir: &Path, command: &[&str]) -> String {
    text(&bytes_on_a_terminal(dir, command))
}

#[cfg(unix)]
fn bytes_on_a_terminal(dir: &Path, command: &[&str]) -> Vec<u8> {
    let mut script = test_command("script");
    if cfg!(target_os = "macos") {
        script.args(["-q", "/dev/null"]).args(command);
    } else {
        let quoted: Vec<String> = command.iter().map(|a| format!("'{a}'")).collect();
        script.args(["-qec", &quoted.join(" "), "/dev/null"]);
    }
    let mut child = script
        .current_dir(dir)
        // Kept open: at the end of its input, macOS `script` can lose the output
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env("TERM", "xterm")
        .env("GIT_PAGER", "cat")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("TRM_ABBREV", "12")
        .env("TRM_HOME", dir.join(".trm-home"))
        .spawn()
        .unwrap();
    let input = child.stdin.take();
    let out = child.wait_with_output().unwrap();
    drop(input);
    assert!(out.status.success(), "{command:?}: {}", text(&out.stderr));
    out.stdout
}

/// On a terminal rg names a file once and numbers lines on its own. The size `trm stats`
/// measures against is that, and a result too small to shorten looks the same.
#[cfg(unix)]
#[test]
fn rg_on_a_terminal_is_measured_against_what_rg_prints_there() {
    let dir = workspace("rg_terminal");
    write(&dir, "b/x", "aa\nneedle here\nbb\ncc\ndd\nneedle\n");
    write(&dir, "b/y", "needle\n");
    let long: String = (0..60)
        .map(|i| format!("            needle {i}\nother\n"))
        .collect();
    write(&dir, "c/long", &long);
    // A binary file has no rows, and not every line is UTF-8
    fs::create_dir(dir.join("d")).unwrap();
    for (name, bytes) in [
        ("1", &b"needle\nx\nx\nneedle\n"[..]),
        ("2", b"needle\0\n"),
        ("3", b"needle \xff\n"),
        ("4", b"needle\n"),
    ] {
        fs::write(dir.join("d").join(name), bytes).unwrap();
    }
    let rg = ["rg", "--color=never", "--sort", "path"];
    let log = dir.join("events.jsonl");
    let log_path = format!("TRM_LOG_PATH={}", log.display());
    for (args, same) in [
        (&["needle", "b"][..], true),
        (&["-n", "needle", "b"], true),
        (&["-C1", "needle", "b"], true),
        (&["needle", "b/x"], true),
        (&["-H", "needle", "b/x"], true),
        (&["--no-heading", "needle", "b"], true),
        (&["needle", "b/y", "b/y"], true),
        (&["needle", "d/1", "d/2", "d/4"], true),
        (&["-A1", "needle", "d/2", "d/1", "d/3"], true),
        (&["-uuu", "needle", "d"], true),
        (&["needle", "c"], false),
    ] {
        let shown = |command: &[&str]| {
            let mut bytes = bytes_on_a_terminal(&dir, command);
            bytes.retain(|&b| b != b'\r');
            bytes
        };
        let native = shown(&[&rg[..], args].concat());
        let trm = env!("CARGO_BIN_EXE_trm");
        let env = ["env", "-u", "TRM_NO_TELEMETRY", &log_path, trm];
        let ours = shown(&[&env[..], &rg[..1], &rg[2..], args].concat());
        if same {
            let read = String::from_utf8_lossy;
            assert_eq!(read(&ours), read(&native), "{args:?}");
            assert_eq!(ours, native, "{args:?}");
        } else {
            assert!(ours.len() < native.len(), "{args:?}: {}", text(&ours));
        }
        let event = fs::read_to_string(&log).unwrap();
        let sizes = format!(
            "\"raw_bytes\":{},\"out_bytes\":{},",
            native.len(),
            ours.len()
        );
        assert!(event.contains(&sizes), "{args:?}: no {sizes} in {event}");
        fs::remove_file(&log).unwrap();
    }
    // Of standard input alone rg numbers no line
    let trm = env!("CARGO_BIN_EXE_trm");
    let script = format!("env -u TRM_NO_TELEMETRY '{log_path}' '{trm}' rg needle <b/x");
    on_a_terminal(&dir, &["sh", "-c", &script]);
    let event = fs::read_to_string(&log).unwrap();
    let size = "needle here\nneedle\n".len();
    assert!(event.contains(&format!("\"raw_bytes\":{size},")), "{event}");
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn git_log_after_a_global_option_looks_the_same_on_a_terminal() {
    let dir = repository("git_log_terminal");
    git(&dir, &["commit", "-qm", "one", "--allow-empty"]);
    for global in [
        &["--no-pager"][..],
        &["--namespace", "ns"],
        &["--config-env", "core.abbrev=TRM_ABBREV"],
        &["--git-dir", ".git"],
        &["-c", "log.decorate=short"],
    ] {
        let mut args = global.to_vec();
        args.extend(["log", "--color=auto", "--oneline", "-1"]);
        let native = on_a_terminal(&dir, &[&["git"][..], &args].concat());
        assert!(native.contains("\u{1b}["), "{args:?}: {native:?}");
        let trm = [env!("CARGO_BIN_EXE_trm"), "git"];
        let ours = on_a_terminal(&dir, &[&trm[..], &args].concat());
        assert_eq!(ours, native, "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- ls

/// A folder large enough to be grouped, with names that are easy to misread.
fn ls_fixture(label: &str) -> (PathBuf, Vec<(&'static str, &'static str)>) {
    let dir = workspace(label);
    // Real name and how grouped output must spell it
    let special = vec![
        (" lead", "\" lead\""),
        ("trail ", "\"trail \""),
        ("a  b", "\"a  b\""),
        ("one space", "one space"),
        ("x, y", "\"x, y\""),
        ("size (5K)", "\"size (5K)\""),
        ("q\"uote", "\"q\\\"uote\""),
        ("back\\slash", "\"back\\\\slash\""),
        ("car\rriage", "\"car\\rriage\""),
    ];
    for (name, _) in &special {
        write(&dir, &format!("d/{name}"), "");
    }
    for i in 0..30 {
        write(&dir, &format!("d/file{i:02}"), "");
    }
    fs::create_dir_all(dir.join("d/sub  dir ")).unwrap();
    (dir, special)
}

/// What a shortened `ls -l` ends with, also with `--all`.
const LS_NOTICE: &str = "[trm: permissions, owners and dates left out — pass --raw to see them]";

/// The names of a grouped line: quoted ones are read to their closing quote.
fn grouped_names(mut rest: &str, separator: &str) -> Vec<String> {
    let mut names = Vec::new();
    while !rest.is_empty() {
        let mut end = match rest.strip_prefix('"') {
            Some(quoted) => {
                let mut escaped = false;
                let closing = quoted.find(|c| {
                    let closes = c == '"' && !escaped;
                    escaped = c == '\\' && !escaped;
                    closes
                });
                closing.unwrap() + 2
            }
            None => 0,
        };
        end += rest[end..].find(separator).unwrap_or(rest.len() - end);
        names.push(rest[..end].to_string());
        rest = rest[end..].strip_prefix(separator).unwrap_or("");
    }
    names
}

#[test]
fn compact_ls_keeps_every_name_as_it_is() {
    let (dir, special) = ls_fixture("ls_names");
    let spelled = |name: &str| {
        special
            .iter()
            .find(|(real, _)| *real == name)
            .map_or(name, |(_, shown)| shown)
            .to_string()
    };
    let mut files: BTreeSet<String> = (0..30).map(|i| format!("file{i:02}")).collect();
    files.extend(special.iter().map(|(name, _)| spelled(name)));

    for flags in [
        &["-l"][..],
        &["-la"],
        &["-al"],
        &["-lh"],
        &["-lah"],
        &["-alh"],
        &["-l", "-a"],
    ] {
        let args = [&["ls"][..], flags, &["d"]].concat();
        let out = text(&trm(&dir, &args).stdout);
        let lines: Vec<&str> = out.split_terminator('\n').collect();
        assert_eq!(lines.len(), 3, "{flags:?}:\n{out}");
        assert_eq!(lines[2], LS_NOTICE, "{flags:?}");
        let all = text(&trm(&dir, &[&["ls", "--all"][..], flags, &["d"]].concat()).stdout);
        assert_eq!(all, out, "--all {flags:?}");
        assert_eq!(lines[0], "dirs (1): \"sub  dir \"/", "{flags:?}");
        let listed = lines[1].strip_prefix("files (39): ").unwrap();
        // Each with the size `ls` gives it: an empty file is told from a small one
        let sizes = if flags.iter().any(|f| f.contains('h')) && cfg!(target_os = "macos") {
            " (0B)"
        } else {
            " (0)"
        };
        let shown: BTreeSet<String> = grouped_names(listed, ", ")
            .iter()
            .map(|file| file.strip_suffix(sizes).unwrap().to_string())
            .collect();
        assert_eq!(shown, files, "{flags:?}:\n{out}");
    }

    // Plain listings stay one entry per line and cap long directories at 80 entries
    for i in 0..100 {
        write(&dir, &format!("d/z{i:03}"), "");
    }
    for flags in [&[][..], &["-1"], &["-a"]] {
        let args = [flags, &["d"]].concat();
        let native = text(&run(&dir, "ls", &args).stdout);
        let expected: Vec<&str> = native.split_terminator('\n').take(80).collect();
        let out = text(&trm(&dir, &[&["ls"][..], &args].concat()).stdout);
        let lines: Vec<&str> = out.split_terminator('\n').collect();
        let (notice, names) = lines.split_last().unwrap();
        assert_eq!(names, expected.as_slice(), "{flags:?}:\n{out}");
        assert!(notice.contains("pass --all"), "{flags:?}: {notice}");

        let all = text(&trm(&dir, &[&["ls", "--all"][..], &args].concat()).stdout);
        assert_eq!(all, native, "--all {flags:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_long_listing_gives_each_size_as_ls_does() {
    let dir = workspace("ls_sizes");
    for (name, size) in [("empty", 0), ("small", 900), ("two", 2047), ("big", 70_000)] {
        write(&dir, &format!("d/{name}"), &"x".repeat(size));
    }
    for flags in ["-l", "-lh"] {
        let native = text(&run(&dir, "ls", &[flags, "d"]).stdout);
        let sizes: Vec<String> = native
            .lines()
            .skip(1)
            .map(|line| {
                let columns: Vec<&str> = line.split_whitespace().collect();
                format!("{} ({})", columns[8], columns[4])
            })
            .collect();
        assert_eq!(
            text(&trm(&dir, &["ls", flags, "d"]).stdout),
            format!("files (4): {}\n{LS_NOTICE}\n", sizes.join(", "))
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

/// `ls` prints `?` on a terminal for a character that would control it.
#[test]
fn ls_sends_no_control_characters_to_a_terminal() {
    let dir = workspace("ls_terminal");
    write(&dir, "d/esc\x1b[31mred", "");
    write(&dir, "d/plain", "");
    let trm = common::trm_bin();
    for args in [&["-1", "d"][..], &["d"], &["-l", "d"]] {
        let native = on_a_terminal(&dir, &[&["ls"][..], args].concat());
        assert!(!native.contains("\x1b[31m"), "{native:?}");
        let ours = on_a_terminal(&dir, &[&[trm, "ls"][..], args].concat());
        assert_eq!(ours, native, "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn other_ls_forms_are_native() {
    let (dir, _) = ls_fixture("ls_native");
    fs::create_dir_all(dir.join("e")).unwrap();
    let mut cases: Vec<&[&str]> = vec![
        &["-li", "d"],
        &["-lt", "d"],
        &["-lF", "d"],
        &["-ls", "d"],
        &["-l", "-1", "d"],
        &["-l", "d/file00"],
        &["-l", "d", "e"],
        &["-l", "d", "-a"],
        &["-l", "--", "d"],
        &["-i", "d"],
        &["-h", "d"],
        &["-l", "missing"],
    ];
    if cfg!(target_os = "macos") {
        cases.push(&["-lT", "d"]);
    }
    let same = |args: &[&str]| {
        let real = run(&dir, "ls", args);
        let mut ours = vec!["ls"];
        ours.extend_from_slice(args);
        let ours = trm(&dir, &ours);
        assert_eq!(text(&ours.stdout), text(&real.stdout), "{args:?}");
        assert_eq!(text(&ours.stderr), text(&real.stderr), "{args:?}");
        assert_eq!(ours.status.code(), real.status.code(), "{args:?}");
    };
    for args in cases {
        same(args);
    }
    // Plain output cannot say where a name with a newline ends
    write(&dir, "d/two\nlines", "");
    for args in [&["d"][..], &["-l", "d"]] {
        same(args);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_long_listing_with_a_symlink_or_pipe_is_native() {
    let (dir, _) = ls_fixture("ls_symlink");
    // Grouped output would spell the link and this file the same way
    write(&dir, "d/link -> target", "");
    let compact = text(&trm(&dir, &["ls", "-l", "d"]).stdout);
    assert!(compact.starts_with("dirs (1): "), "{compact}");
    let is_native = || {
        for flags in ["-l", "-la", "-lh"] {
            let real = run(&dir, "ls", &[flags, "d"]);
            let ours = trm(&dir, &["ls", flags, "d"]);
            assert_eq!(text(&ours.stdout), text(&real.stdout), "{flags}");
            assert_eq!(ours.status.code(), real.status.code(), "{flags}");
        }
    };
    std::os::unix::fs::symlink("target", dir.join("d/link")).unwrap();
    is_native();
    fs::remove_file(dir.join("d/link")).unwrap();
    assert!(run(&dir, "mkfifo", &["d/pipe"]).status.success());
    is_native();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_forms_trm_does_not_understand_are_ripgrep_itself() {
    let dir = rg_fixture("rg_unlisted");
    write(&dir, "config", "--replace=FROMCONFIG\n");
    let same = |args: &[&str], config: Option<&str>| {
        let go = |program: &str, args: &[&str]| {
            let mut command = test_command(program);
            command
                .args(args)
                .current_dir(&dir)
                .env("LC_ALL", "C")
                .env("TRM_HOME", dir.join(".trm-home"));
            if let Some(config) = config {
                command.env("RIPGREP_CONFIG_PATH", config);
            }
            command.output().unwrap()
        };
        let real = go("rg", args);
        let ours = go(env!("CARGO_BIN_EXE_trm"), &[&["rg"][..], args].concat());
        // `--stats` ends with timings, which differ between any two runs
        let steady = |bytes: &[u8]| -> String {
            text(bytes)
                .split_inclusive('\n')
                .filter(|line| !line.contains("seconds"))
                .collect()
        };
        assert_eq!(steady(&ours.stdout), steady(&real.stdout), "{args:?}");
        assert_eq!(text(&ours.stderr), text(&real.stderr), "{args:?}");
        assert_eq!(ours.status.code(), real.status.code(), "{args:?}");
    };
    for flags in [
        &["--stats"][..],
        &["-o"],
        &["-r", "BETA"],
        &["--column"],
        &["--vimgrep"],
        &["-N"],
        &["--heading"],
        &["--trim"],
        &["-c"],
        &["--count-matches"],
        &["-l", "--stats"],
        &["--files-with-matches", "-0"],
        &["--no-such-option"],
        &["--color=always"],
    ] {
        let args = [&["--sort", "path"][..], flags, &["needle 17", "d"]].concat();
        same(&args, None);
    }
    same(&["--type-list"], None);
    // A config may change any output, so ripgrep runs exactly as set up
    for flags in [&[][..], &["-l"], &["-C1"]] {
        let args = [&["--sort", "path"][..], flags, &["needle", "d"]].concat();
        same(&args, Some("config"));
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_prints_everything_it_captured_when_a_row_is_not_understood() {
    let dir = rg_fixture("rg_unread");
    fs::write(dir.join("d/zz.bin"), b"needle\n\0needle\n").unwrap();
    // A binary-file message is not a match row
    for trm_flags in [&[][..], &["--max", "1"]] {
        let search = ["--sort", "path", "needle", "d/many.txt", "d/zz.bin"];
        let native_args = [
            &["--color=never", "--no-heading", "--with-filename", "-n"][..],
            &search,
        ]
        .concat();
        let real = text(&run(&dir, "rg", &native_args).stdout);
        assert!(real.contains("binary file matches"), "{real}");
        let ours = trm(&dir, &[&["rg"][..], trm_flags, &search].concat());
        assert_eq!(text(&ours.stdout), real, "{trm_flags:?}");
    }
    // Not UTF-8: the captured bytes, not a decoded copy
    fs::write(dir.join("d/latin"), b"needle \xe9\n".repeat(30)).unwrap();
    let real = run(
        &dir,
        "rg",
        &["--color=never", "--no-heading", "-n", "needle", "d/latin"],
    );
    let ours = trm(&dir, &["rg", "needle", "d/latin"]);
    assert_eq!(ours.stdout, real.stdout);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_limits_apply_to_every_form_trm_reads() {
    let dir = rg_fixture("rg_forms");
    for flags in [
        &[][..],
        &["-i"],
        &["-n", "-F"],
        &["-g", "*.txt"],
        &["-tall"],
        &["-C1"],
        &["-A", "1"],
        &["--before-context=1"],
        &["-m", "5"],
        &["-im5"],
        &["--max-count", "5"],
        &["-v"],
        &["--invert-match"],
    ] {
        let args = [&["rg", "--max", "1"][..], flags, &["needle", "d/many.txt"]].concat();
        let out = trm(&dir, &args);
        assert_eq!(text(&out.stderr), "", "{flags:?}");
        let shown = text(&out.stdout);
        assert!(shown.contains("(+"), "{flags:?}: {shown}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_says_when_a_trm_option_cannot_apply() {
    let dir = rg_fixture("rg_ignored");
    for (args, named) in [
        (&["--max", "1", "-o", "needle"][..], "--max"),
        (
            &["--per-file=1", "--max-chars", "30", "-l", "needle"],
            "--per-file, --max-chars",
        ),
    ] {
        let out = trm(&dir, &[&["rg"][..], args, &["d"]].concat());
        let err = text(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{args:?}: {err}");
        assert_eq!(err.lines().count(), 1, "{args:?}: {err}");
        assert!(
            err.contains(named) && err.contains("not applied"),
            "{args:?}: {err}"
        );
    }
    // Nothing to say when nothing was asked, or everything is shown anyway
    for args in [
        &["-o", "needle"][..],
        &["--all", "-o", "needle"],
        &["-c", "needle"],
    ] {
        let out = trm(&dir, &[&["rg"][..], args, &["d"]].concat());
        assert_eq!(text(&out.stderr), "", "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_searches_standard_input_once() {
    use std::io::Write;
    let dir = workspace("rg_stdin");
    let input: String = (1..=70).map(|i| format!("needle {i}\n")).collect();
    let mut child = trm_command()
        .args(["rg", "needle"])
        .current_dir(&dir)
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
    let out = text(&child.wait_with_output().unwrap().stdout);
    assert!(out.starts_with("1:needle 1\n"), "{out}");
    assert!(
        out.contains("+20 more matches over the total limit"),
        "{out}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_never_reads_part_of_a_filename_as_a_separator() {
    let dir = workspace("rg_dashes");
    // `--`, a newline, then the name of another file
    write(
        &dir,
        "--\nactual.txt",
        "one\nneedle captured\nneedle again\n",
    );
    write(&dir, "actual.txt", "one\nunrelated\nthree\n");
    for flags in [&[][..], &["-C1"]] {
        let search = ["-H", "needle", "--", "--\nactual.txt"];
        let native_args = [
            &["--color=never", "--no-heading", "--with-filename", "-n"][..],
            flags,
            &search,
        ]
        .concat();
        let real = text(&run(&dir, "rg", &native_args).stdout);
        assert!(real.starts_with("--\nactual.txt"), "{real}");
        assert!(real.contains("needle captured"), "{real}");
        let ours = trm(&dir, &[&["rg"][..], flags, &search].concat());
        assert_eq!(text(&ours.stdout), real, "{flags:?}");
    }
    // Everything is shown, so what could not be applied is said
    let native_args = [
        "--color=never",
        "--no-heading",
        "--with-filename",
        "-n",
        "needle",
        "--",
        "--\nactual.txt",
    ];
    let real = text(&run(&dir, "rg", &native_args).stdout);
    for (flags, named) in [
        (&["--max", "1"][..], "--max"),
        (&["--per-file=1"], "--per-file"),
        (&["--max", "1", "--max-chars", "20"], "--max, --max-chars"),
    ] {
        let search = ["-H", "needle", "--", "--\nactual.txt"];
        let ours = trm(&dir, &[&["rg"][..], flags, &search].concat());
        assert_eq!(text(&ours.stdout), real, "{flags:?}");
        assert_eq!(
            text(&ours.stderr),
            format!(
                "trm rg: {named} not applied: some lines are not match rows, so all are shown\n"
            ),
            "{flags:?}"
        );
        assert_eq!(ours.status.code(), Some(0), "{flags:?}");
    }
    let all = ["rg", "--all", "-H", "needle", "--", "--\nactual.txt"];
    assert_eq!(text(&trm(&dir, &all).stderr), "");
    // Searched alone, the file is not named, so its rows are understood
    let alone = ["rg", "--max", "1", "needle", "--", "--\nactual.txt"];
    let out = trm(&dir, &alone);
    assert_eq!(text(&out.stderr), "");
    assert!(text(&out.stdout).starts_with("2:needle captured\n… (+1 more"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_captured_context_keeps_its_group_separators() {
    let dir = workspace("rg_context_fallback");
    write(&dir, "d/a.txt", "x\nneedle\ny\nz\nw\nneedle\n");
    fs::write(dir.join("d/z.bin"), b"needle\n\0needle\n").unwrap();
    let search = ["-C1", "needle", "d/a.txt", "d/z.bin"];
    let sorted = [&["--sort", "path"][..], &search].concat();
    let native_args = [
        &["--color=never", "--no-heading", "--with-filename", "-n"][..],
        &sorted,
    ]
    .concat();
    let real = text(&run(&dir, "rg", &native_args).stdout);
    assert!(real.contains("\n--\n"), "{real}");
    let ours = trm(&dir, &[&["rg"][..], &sorted].concat());
    assert_eq!(text(&ours.stdout), real);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rg_limits_cut_what_was_asked_and_nothing_else() {
    let dir = workspace("rg_limits");
    write(&dir, "sample.txt", "needle one\nfiller\nneedle two\n");
    let search = |flags: &[&str]| {
        let out = trm(
            &dir,
            &[&["rg"][..], flags, &["needle", "sample.txt"]].concat(),
        );
        (text(&out.stdout), text(&out.stderr))
    };
    for flags in [&["--max", "1"][..], &["--per-file", "1"], &["--max=1"]] {
        let (out, err) = search(flags);
        assert!(!out.contains("needle two"), "{flags:?}: {out}");
        assert!(out.contains("+1 more"), "{flags:?}: {out}");
        assert_eq!(err, "", "{flags:?}");
    }
    // Cutting a line this short makes it longer, and is still what was asked
    write(&dir, "wide.txt", "needle 12345678901234567890\n");
    let args = ["rg", "--max-chars", "20", "needle", "wide.txt"];
    let out = text(&trm(&dir, &args).stdout);
    assert!(out.contains("… [+7 chars]"), "{out}");
    // A limit that cuts nothing hides nothing
    let (out, _) = search(&["--max", "5"]);
    assert!(
        out.contains("needle one") && out.contains("needle two"),
        "{out}"
    );
    assert!(!out.contains("more"), "{out}");
    // Nor does it change a result that is shorter as ripgrep prints it
    let args = ["rg", "--max", "5", "needle", "wide.txt"];
    assert_eq!(
        text(&trm(&dir, &args).stdout),
        "1:needle 12345678901234567890\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn git_commands_trm_does_not_shorten_look_the_same_on_a_terminal() {
    let dir = repository("git_terminal");
    git(&dir, &["commit", "-qm", "one", "--allow-empty"]);
    git(&dir, &["branch", "other"]);
    git(&dir, &["tag", "v1"]);
    git(
        &dir,
        &["remote", "add", "origin", "https://example.com/r.git"],
    );
    for args in [
        &["branch", "--color=auto"][..],
        &["branch"],
        &["branch", "-vv"],
        &["tag", "-l"],
        &["remote", "-v"],
        &["stash", "list"],
        &["-C", ".", "branch"],
        &["config", "user.name"],
    ] {
        let native = on_a_terminal(&dir, &[&["git"][..], args].concat());
        let trm = [env!("CARGO_BIN_EXE_trm"), "git"];
        let ours = on_a_terminal(&dir, &[&trm[..], args].concat());
        assert_eq!(ours, native, "{args:?}");
    }
    // What it does shorten is still shortened
    write(&dir, "Cargo.lock", "one\n");
    git(&dir, &["add", "Cargo.lock"]);
    git(&dir, &["commit", "-qm", "lock"]);
    write(&dir, "Cargo.lock", &"two\n".repeat(100));
    let diff = text(&trm(&dir, &["git", "diff"]).stdout);
    assert!(diff.contains("skipped"), "{diff}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn git_diff_checks_preserve_native_output_and_exit_status() {
    let dir = repository("git_diff_checks");
    write(&dir, "sample.txt", "before\n");
    git(&dir, &["add", "sample.txt"]);
    write(&dir, "sample.txt", "after \n");

    for args in [
        &["diff", "--check"][..],
        &["diff", "--quiet"],
        &["diff", "--exit-code", "-s"],
        &["diff", "--exit-code", "-s", "-w"],
        &["diff", "--exit-code", "-s", "--color=never"],
    ] {
        let native = run(&dir, "git", args);
        assert!(!native.status.success(), "{args:?}");
        let wrapped = trm(&dir, &[&["git"][..], args].concat());
        assert_eq!(wrapped.status, native.status, "{args:?}");
        assert_eq!(wrapped.stdout, native.stdout, "{args:?}");
        assert_eq!(wrapped.stderr, native.stderr, "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_configured_pretty_format_loses_no_commit_and_never_prints_more() {
    let dir = repository("pretty_formats");
    let lock: String = (0..200).map(|i| format!("dep {i}\n")).collect();
    for n in 0..22 {
        std::fs::write(dir.join("Cargo.lock"), format!("{lock}{n}\n")).unwrap();
        std::fs::write(dir.join("a.txt"), format!("- {n}\nno newline")).unwrap();
        git(&dir, &["add", "-A"]);
        let message = format!("- subject {n}\n\nindex of the body {n}");
        git(&dir, &["commit", "-qm", &message]);
    }
    for format in [
        "medium",
        "full",
        "fuller",
        "raw",
        "short",
        "oneline",
        "reference",
        "email",
        "format:%s",
        "tformat:%B",
    ] {
        git(&dir, &["config", "format.pretty", format]);
        let log = text(&trm(&dir, &["git", "log"]).stdout);
        assert!(
            log.contains("- subject 2\n") && !log.contains("- subject 1\n"),
            "{log}"
        );
        assert!(log.ends_with("for all]\n"), "{format}: {log}");

        let args = ["show", "HEAD", "HEAD~1", "HEAD~2"];
        let native = git(&dir, &args);
        let ours = trm(&dir, &[&["git"][..], &args].concat()).stdout;
        // Here the line `index of the body` could be one of a diff
        if ["email", "tformat:%B"].contains(&format) {
            assert_eq!(text(&ours), native, "{format}");
            continue;
        }
        assert!(ours.len() < native.len(), "{format}");
        // Everything but the diffs' own lines is there, in order
        let ours = text(&ours);
        let mut rest = ours.as_str();
        let mut in_diff = false;
        for line in native.lines() {
            in_diff |= line.starts_with("diff --git ");
            if line.contains("subject ") || line.contains("of the body ") {
                in_diff = false;
            }
            if !in_diff {
                let at = rest.find(line);
                let at = at.unwrap_or_else(|| panic!("{format}: lost {line:?}\n{ours}"));
                rest = &rest[at + line.len()..];
            }
        }
        assert_eq!(
            ours.matches("Cargo.lock (skipped, +1/-1 ").count(),
            3,
            "{format}: {ours}"
        );
    }
    // A plain log in another encoding keeps its bytes
    git(&dir, &["config", "--unset", "format.pretty"]);
    git(&dir, &["commit", "-qm", "caf\u{e9}", "--allow-empty"]);
    git(&dir, &["config", "i18n.logOutputEncoding", "latin1"]);
    let out = trm(&dir, &["git", "log"]);
    assert!(out.stdout.windows(4).any(|w| w == b"caf\xe9"));
    assert!(out.stdout.ends_with(b"`trm git --raw log` for all]\n"));
}

#[test]
fn merged_cargo_output_keeps_the_order_cargo_printed() {
    use std::os::unix::fs::PermissionsExt;

    let dir = workspace("hook_merged");
    // Both streams in turn, with no pause, as cargo may write them
    let script = "#!/bin/sh
i=0
while [ $i -lt 30 ]; do
  echo \"warning: first $i\" >&2
  echo \"second $i\"
  i=$((i+1))
done
echo '   Compiling demo v0.1.0' >&2
echo 'running 2 tests'
echo 'test tests::passes ... ok'
echo 'test tests::breaks ... FAILED'
echo 'failures:'
echo \"thread 'tests::breaks' panicked at src/lib.rs:4:9:\"
echo 'error: test failed, to rerun pass `--lib`' >&2
exit 101
";
    write(&dir, "tools/cargo", script);
    let cargo = dir.join("tools/cargo");
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    let bin = Path::new(env!("CARGO_BIN_EXE_trm")).parent().unwrap();
    let system = "/usr/bin:/bin";
    let path = format!("{}:{}:{system}", dir.join("tools").display(), bin.display());

    let command = "cargo test 2>&1";
    let rewritten = hooked(&dir, command, &path).expect(command);
    assert_eq!(rewritten, "trm cargo test 2>&1");
    let shell = |line: &str| {
        test_command("bash")
            .args(["-c", line])
            .current_dir(&dir)
            .env("PATH", &path)
            .env("TRM_HOME", dir.join(".trm-home"))
            .output()
            .unwrap()
    };
    for _ in 0..20 {
        let (native, ours) = (shell(command), shell(&rewritten));
        assert_eq!(ours.status.code(), native.status.code());
        assert!(ours.stderr.is_empty(), "{}", text(&ours.stderr));
        let (native, ours) = (text(&native.stdout), text(&ours.stdout));
        // All but cargo's progress, in the order cargo wrote them. This run has no result
        // line, so the passing test follows at the end
        let kept: Vec<&str> = native
            .lines()
            .filter(|l| !l.ends_with("... ok") && !l.contains("Compiling"))
            .chain(["test tests::passes ... ok"])
            .collect();
        assert_eq!(ours.lines().collect::<Vec<_>>(), kept, "{ours}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// A stand-in `cargo` in `dir/tools` running `script`, and a `PATH` that finds it first.
fn fake_cargo(dir: &Path, script: &str) -> String {
    use std::os::unix::fs::PermissionsExt;

    write(dir, "tools/cargo", &format!("#!/bin/sh\n{script}"));
    let cargo = dir.join("tools/cargo");
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    format!("{}:/usr/bin:/bin", dir.join("tools").display())
}

#[test]
fn cargo_output_in_a_claude_capture_keeps_order_and_drops_progress() {
    let dir = workspace("cargo_capture");
    // Claude Code sends both streams of a command to one file, with no redirect
    let path = fake_cargo(
        &dir,
        "i=0
while [ $i -lt 30 ]; do
  echo \"warning: first $i\" >&2
  echo \"second $i\"
  i=$((i+1))
done
echo '   Compiling demo v0.1.0 (/w)' >&2
echo 'running 2 tests'
echo 'test tests::passes ... ok'
echo 'test tests::breaks ... FAILED'
echo 'test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out'
echo 'error: test failed, to rerun pass `--lib`' >&2
exit 101
",
    );
    let session = "22222222-3333-4444-5555-666666666666";
    let uid = String::from_utf8(Command::new("id").arg("-u").output().unwrap().stdout).unwrap();
    // Claude's own layout, under the real temporary folder with a test-only project
    let project = PathBuf::from(format!(
        "/tmp/claude-{}/trm-parity-{}",
        uid.trim(),
        std::process::id()
    ));
    let tasks = project.join(session).join("tasks");
    fs::create_dir_all(&tasks).unwrap();
    let captured = |program: &str, args: &[&str], name: &str| {
        let file = fs::File::create(tasks.join(name)).unwrap();
        let status = test_command(program)
            .args(args)
            .current_dir(&dir)
            .env("PATH", &path)
            .env("CLAUDE_CODE_SESSION_ID", session)
            .env("TRM_HOME", dir.join(".trm-home"))
            .stdout(file.try_clone().unwrap())
            .stderr(file)
            .status()
            .unwrap();
        (status.code(), fs::read_to_string(tasks.join(name)).unwrap())
    };
    for _ in 0..20 {
        let (native_code, native) = captured("cargo", &["test"], "native.output");
        let trm = env!("CARGO_BIN_EXE_trm");
        let (code, ours) = captured(trm, &["cargo", "test"], "trm.output");
        assert_eq!((code, native_code), (Some(101), Some(101)));
        // Cargo's progress and the passing test go; the rest keeps cargo's order
        let kept: Vec<&str> = native
            .lines()
            .filter(|l| !l.contains("Compiling") && !l.ends_with("... ok"))
            .collect();
        assert_eq!(ours.lines().collect::<Vec<_>>(), kept, "{ours}");
    }
    let _ = fs::remove_dir_all(&project);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cargo_on_a_terminal_still_reads_each_stream_on_its_own() {
    let dir = workspace("cargo_terminal");
    // On stdout this layout is the program's own text; on stderr it is Cargo's progress
    let path = fake_cargo(
        &dir,
        "echo '   Compiling demo v0.1.0 (/w)'
echo '   Compiling other v0.2.0 (/o)' >&2
echo 'running 1 test'
echo 'test tests::passes ... ok'
echo 'test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out'
",
    );
    let env_path = format!("PATH={path}");
    let trm = env!("CARGO_BIN_EXE_trm");
    let shown = on_a_terminal(&dir, &["env", &env_path, trm, "cargo", "test"]);
    assert!(shown.contains("   Compiling demo v0.1.0 (/w)"), "{shown:?}");
    assert!(!shown.contains("other v0.2.0"), "{shown:?}");
    assert!(!shown.contains("passes"), "{shown:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_failing_tests_own_cargo_shaped_lines_survive_in_order() {
    let dir = workspace("cargo_lookalike");
    let path = fake_cargo(
        &dir,
        "echo '   Compiling demo v0.1.0 (/w)' >&2
echo 'running 2 tests'
echo 'test tests::passes ... ok'
echo 'test tests::breaks ... FAILED'
echo
echo 'failures:'
echo
echo '---- tests::breaks stdout ----'
echo '   Compiling demo v0.1.0 (/w)'
echo 'test result: bogus'
echo \"thread 'tests::breaks' panicked at src/lib.rs:4:9:\"
echo
echo 'failures:'
echo '    tests::breaks'
echo
echo 'test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s'
echo 'error: test failed, to rerun pass `--lib`' >&2
exit 101
",
    );
    let shell = |line: &str| {
        test_command("bash")
            .args(["-c", line])
            .current_dir(&dir)
            .env(
                "PATH",
                format!(
                    "{path}:{}",
                    Path::new(env!("CARGO_BIN_EXE_trm"))
                        .parent()
                        .unwrap()
                        .display()
                ),
            )
            .env("TRM_HOME", dir.join(".trm-home"))
            .output()
            .unwrap()
    };
    let (native, ours) = (shell("cargo test 2>&1"), shell("trm cargo test 2>&1"));
    assert_eq!(ours.status.code(), Some(101));
    assert_eq!(native.status.code(), Some(101));
    // Only Cargo's own progress and the passing test go
    let kept = text(&native.stdout)
        .replacen("   Compiling demo v0.1.0 (/w)\n", "", 1)
        .replace("test tests::passes ... ok\n", "");
    assert_eq!(text(&ours.stdout), kept);

    // Asked to show the tests' output, a run is passed through as it is
    for line in [
        "cargo test -- --nocapture",
        "cargo test -- --show-output",
        "cargo test -- --nocapture 2>&1",
        // Newer libtest's spelling of the same flag
        "cargo test -- --no-capture 2>&1",
        "cargo test -- --show-output 2>&1",
    ] {
        let native = shell(line);
        let ours = shell(&format!("trm {line}"));
        assert_eq!(text(&ours.stdout), text(&native.stdout), "{line}");
        assert_eq!(text(&ours.stderr), text(&native.stderr), "{line}");
        assert_eq!(ours.status.code(), native.status.code(), "{line}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn cargo_fmt_check_keeps_each_stream_and_bytes_that_are_not_utf8() {
    let dir = workspace("cargo_fmt");
    let long = "echo '-old line'; echo '+new line'; echo ' context'\n".repeat(5);
    let diffs = format!("echo 'Diff in /w/a.rs:1:'\n{long}echo 'Diff in /w/a.rs:40:'\n{long}");
    let run = |program: &str, path: &str| {
        test_command(program)
            .args(if program == "cargo" {
                &[][..]
            } else {
                &["cargo"]
            })
            .args(["fmt", "--check"])
            .current_dir(&dir)
            .env("PATH", path)
            .env("TRM_HOME", dir.join(".trm-home"))
            .output()
            .unwrap()
    };
    let trm = env!("CARGO_BIN_EXE_trm");
    for (extra, shortened) in [("", true), ("printf 'caf\\351\\n'\n", false)] {
        let script = format!("{diffs}{extra}printf 'warning: caf\\351\\n' >&2\nexit 1\n");
        let path = fake_cargo(&dir, &script);
        let (native, ours) = (run("cargo", &path), run(trm, &path));
        assert_eq!(ours.status.code(), Some(1));
        assert_eq!(ours.stderr, b"warning: caf\xe9\n");
        assert_eq!(ours.stderr, native.stderr);
        if shortened {
            assert_eq!(
                text(&ours.stdout),
                "Diff in /w/a.rs:1:\nFiles needing formatting: 1 (use --raw for full diffs)\n"
            );
        } else {
            assert_eq!(ours.stdout, native.stdout);
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

/// What the hook makes of a command, with `PATH` as given.
fn hooked(dir: &Path, command: &str, path: &str) -> Option<String> {
    let input = format!(
        "{{\"tool_input\":{{\"command\":\"{}\"}}}}",
        command.replace('\\', "\\\\").replace('"', "\\\"")
    );
    let mut child = trm_command()
        .args(["hook", "claude"])
        .env("PATH", path)
        .env("TRM_HOME", dir.join(".trm-home"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), input.as_bytes()).unwrap();
    let out = text(&child.wait_with_output().unwrap().stdout);
    let (_, rest) = out.split_once("\"command\":\"")?;
    let (command, _) = rest.rsplit_once("\"}}}")?;
    Some(command.replace("\\\"", "\"").replace("\\\\", "\\"))
}

#[test]
fn a_rewritten_chain_prints_and_exits_like_the_command_as_written() {
    let dir = workspace("hook_chains");
    write(&dir, "sub/f", "one\ntwo\nthree\n");
    write(&dir, "sub/a;b", "semi\n");
    let bin = Path::new(env!("CARGO_BIN_EXE_trm")).parent().unwrap();
    let system = "/usr/bin:/bin";
    let path = format!("{}:{system}", bin.display());
    // Forms the hook rewrites and `trm` prints as they are when the output is this short
    for command in [
        "cd sub; /bin/ls -1",
        "cd sub; /bin/ls 'a;b';",
        "cd sub && ls f; echo ====== ;ls missing",
        "cd sub; ls -a; cat f; false",
    ] {
        let rewritten = hooked(&dir, command, system).expect(command);
        assert!(rewritten.contains("trm "), "{rewritten}");
        assert!(!rewritten.contains("bin/"), "{rewritten}");
        let shell = |program: &str, line: &str| {
            test_command(program)
                .args(["-c", line])
                .current_dir(&dir)
                .env("PATH", &path)
                .env("LC_ALL", "C")
                .env("TRM_HOME", dir.join(".trm-home"))
                .output()
                .unwrap()
        };
        // Not every Linux image has zsh
        let zsh = Path::new("/bin/zsh").exists().then_some("/bin/zsh");
        for program in ["bash"].into_iter().chain(zsh) {
            let (native, ours) = (shell(program, command), shell(program, &rewritten));
            assert_eq!(ours.stdout, native.stdout, "{program}: {rewritten}");
            assert_eq!(ours.stderr, native.stderr, "{program}: {rewritten}");
            assert_eq!(
                ours.status.code(),
                native.status.code(),
                "{program}: {rewritten}"
            );
        }
    }
    // Another tool of the same name comes first, or the command picks its own PATH
    write(&dir, "other/ls", "#!/bin/sh\n");
    let other = dir.join("other/ls");
    std::process::Command::new("chmod")
        .arg("+x")
        .arg(&other)
        .status()
        .unwrap();
    let shadowed = format!("{}:{system}", dir.join("other").display());
    let full = "/bin/ls sub/f";
    assert_eq!(hooked(&dir, full, system).as_deref(), Some("trm ls sub/f"));
    assert_eq!(hooked(&dir, full, &shadowed), None);
    assert_eq!(hooked(&dir, full, &format!(".:{system}")), None);
    assert_eq!(
        hooked(&dir, &format!("export PATH=/x; {full}"), system),
        None
    );
    assert_eq!(hooked(&dir, "/opt/bin/ls sub/f", system), None);
}

/// Claude Code's shell defines `grep` and `find` as functions running its own tools, which
/// skip ignored files, and `rg` too where none is installed. `trm` cannot run a function.
#[test]
fn the_claude_hook_leaves_commands_its_shell_defines_as_functions() {
    let dir = workspace("hook_functions");
    write(&dir, "src/a.rs", "// TODO real\n");
    for i in 0..80 {
        write(&dir, &format!("build/g{i}.rs"), "// TODO generated\n");
    }
    fs::create_dir_all(dir.join("none")).unwrap();
    let bin = Path::new(env!("CARGO_BIN_EXE_trm")).parent().unwrap();
    // No `rg` here, whatever the machine has in /usr/bin
    let system = format!("{}:/usr/bin:/bin", bin.display());
    let empty = dir.join("none").display().to_string();
    let functions = "grep() { command grep --exclude-dir=build \"$@\"; }
find() { command find \"$@\" ! -path './build*'; }
rg() { grep -rn \"$@\"; }
";
    let zsh = Path::new("/bin/zsh").exists().then_some("/bin/zsh");
    for (command, rewritten) in [
        ("grep -rn TODO .", None),
        ("find . -name '*.rs'", None),
        ("rg TODO .", None),
        // Written by Claude itself, it runs the system's `grep` in full
        ("trm grep -rn TODO .", None),
        ("cd build && trm grep -rn TODO .; pwd", None),
        (
            "cd src; grep -rn TODO . && find . -name '*.rs'; ls",
            Some("cd src; grep -rn TODO . && find . -name '*.rs'; trm ls"),
        ),
    ] {
        let ours = hooked(&dir, command, &empty);
        for program in ["bash"].into_iter().chain(zsh) {
            let shell = |line: &str| {
                let out = test_command(program)
                    .args(["-c", &format!("{functions}{line}")])
                    .current_dir(&dir)
                    .env("PATH", &system)
                    .env("TRM_HOME", dir.join(".trm-home"))
                    .output()
                    .unwrap();
                (text(&out.stdout), out.status.code())
            };
            assert_eq!(
                shell(ours.as_deref().unwrap_or(command)),
                shell(command),
                "{program}: {command} -> {ours:?}"
            );
        }
        assert_eq!(ours.as_deref(), rewritten, "{command}");
    }
    // An `rg` on PATH is the one `trm` runs, and so is a program given by its path
    write(&dir, "tools/rg", "#!/bin/sh\n");
    std::process::Command::new("chmod")
        .arg("+x")
        .arg(dir.join("tools/rg"))
        .status()
        .unwrap();
    let tools = dir.join("tools").display().to_string();
    assert_eq!(
        hooked(&dir, "rg TODO .", &tools).as_deref(),
        Some("trm rg TODO .")
    );
    if Path::new("/usr/bin/grep").exists() {
        let full = hooked(&dir, "/usr/bin/grep -rn TODO src", "/usr/bin:/bin").unwrap();
        assert!(full.starts_with("trm grep --max "), "{full}");
    }
    let _ = fs::remove_dir_all(&dir);
}
