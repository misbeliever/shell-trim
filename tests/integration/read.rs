use super::*;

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

    let read = |flag, value| {
        let out = trm_command()
            .args(["read", file.to_str().unwrap(), flag, value])
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let symbol = read("-s", "reset");
    assert!(symbol.contains("    private func reset() {\n        print(\"hi\")\n    }"));
    let range = read("-r", "20-22");
    assert_eq!(
        range,
        "    private func reset() {\n        print(\"hi\")\n    }\n"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn outline_of_a_range_uses_file_line_numbers_and_whole_symbols() {
    let dir = temp_dir("outline_range");
    let read = |path: &std::path::Path, args: &[&str]| {
        let out = trm_command()
            .args(["read", path.to_str().unwrap()])
            .args(args)
            .arg("--no-stats")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    // fn fN spans lines 4N-3..4N-1, then a blank line
    let rust = dir.join("many.rs");
    let src: String = (1..=59)
        .map(|i| format!("fn f{i}() {{\n    let x = {i};\n}}\n\n"))
        .collect();
    fs::write(&rust, &src).unwrap();

    let outline = read(&rust, &["-r", "101-112", "--outline"]);
    let entries: Vec<&str> = outline
        .lines()
        .filter(|l| !l.starts_with("[trm:"))
        .collect();
    assert_eq!(
        entries,
        [
            "   L101-103| fn f26()",
            "   L105-107| fn f27()",
            "   L109-111| fn f28()"
        ],
        "{outline}"
    );
    assert!(
        outline.contains("outline of lines 101-112 of 236 (rust)"),
        "{outline}"
    );
    // A range starting or ending inside a symbol shows the whole symbol, with its real lines
    let partial = read(&rust, &["-r", "102-106", "--outline"]);
    assert!(partial.contains("L101-103| fn f26()"), "{partial}");
    assert!(partial.contains("L105-107| fn f27()"), "{partial}");
    assert!(
        !partial.contains("f25") && !partial.contains("f28"),
        "{partial}"
    );
    // The lines an entry names are the symbol's own
    assert_eq!(
        read(&rust, &["-r", "105-107"]),
        "fn f27() {\n    let x = 27;\n}\n"
    );
    // An open-ended range runs to the end of the file
    let tail = read(&rust, &["-r", "229-", "--outline"]);
    assert!(
        tail.contains("L229-231| fn f58()") && tail.contains("L233-235| fn f59()"),
        "{tail}"
    );
    assert!(!tail.contains("f57"), "{tail}");

    // A container stays when the range touches it; members outside the range do not
    let nested = dir.join("nested.rs");
    let mut src = String::from("struct S;\n\nimpl S {\n");
    for i in 1..=5 {
        src.push_str(&format!(
            "    fn m{i}(&self) {{\n        let _ = {i};\n    }}\n"
        ));
    }
    src.push_str("}\n");
    fs::write(&nested, &src).unwrap();
    let outline = read(&nested, &["-r", "7-9", "--outline"]);
    assert!(outline.contains("L3-19| impl S"), "{outline}");
    assert!(outline.contains("L7-9|   fn m2(&self)"), "{outline}");
    for absent in ["struct S", "m1", "m3"] {
        assert!(!outline.contains(absent), "{absent}: {outline}");
    }

    // Headings keep the file's numbers too
    let md = dir.join("doc.md");
    fs::write(&md, "# A\ntext\n## B\nmore\n# C\nx\n## D\ny\n").unwrap();
    let outline = read(&md, &["-r", "5-8", "--outline"]);
    let entries: Vec<&str> = outline
        .lines()
        .filter(|l| !l.starts_with("[trm:"))
        .collect();
    assert_eq!(
        entries,
        ["       L5-8| # C", "       L7-8| ## D"],
        "{outline}"
    );

    // Inside a function, what is declared in it, which a whole-file outline steps over
    let inner = dir.join("inner.rs");
    let mut src = String::from("#[test]\nfn main() {\n");
    src.extend((0..30).map(|i| format!("    let a{i} = {i};\n")));
    src.push_str("    fn helper() -> u32 {\n        1\n    }\n    struct Local;\n");
    src.push_str("    impl Local {\n        fn get(&self) {}\n    }\n");
    src.extend((0..30).map(|i| format!("    let b{i} = {i};\n")));
    src.push_str("}\n");
    fs::write(&inner, &src).unwrap();
    let outline = read(&inner, &["-r", "33-41", "--outline"]);
    let entries: Vec<&str> = outline
        .lines()
        .filter(|l| !l.starts_with("[trm:"))
        .collect();
    assert_eq!(
        entries,
        [
            "      L1-70| fn main()",
            "     L33-35|   fn helper() -> u32",
            "        L36|   struct Local;",
            "     L37-39|   impl Local",
            "        L38|     fn get(&self) {}",
        ],
        "{outline}"
    );
    assert_eq!(
        read(&inner, &["-r", "33-35"]),
        "    fn helper() -> u32 {\n        1\n    }\n"
    );
    // … and deeper than the whole-file outline goes
    let deep = dir.join("deep.rs");
    fs::write(
        &deep,
        "mod a {\n    mod b {\n        impl X {\n            fn f() {}\n            fn g() {\n                let x = 1;\n            }\n        }\n    }\n}\n",
    )
    .unwrap();
    let outline = read(&deep, &["-r", "5-7", "--outline"]);
    assert!(outline.contains("L5-7|       fn g()"), "{outline}");
    assert!(!outline.contains("fn f()"), "{outline}");

    // Every YAML child key in the range, not only the first few of the file
    let yaml = dir.join("big.yaml");
    let mut src = String::from("root:\n");
    src.extend((1..=30).map(|i| format!("  k{i}:\n    a: 1\n    b: 2\n")));
    src.push_str("other: 1\n");
    fs::write(&yaml, &src).unwrap();
    let outline = read(&yaml, &["-r", "50-60", "--outline"]);
    for key in ["root.k17", "root.k18", "root.k19", "root.k20"] {
        assert!(outline.contains(key), "{key}: {outline}");
    }
    assert!(
        !outline.contains("root.k16") && !outline.contains("root.k21"),
        "{outline}"
    );

    // A language without an outline names the range too
    let text = dir.join("notes.txt");
    fs::write(&text, "a\nb\nc\nd\n").unwrap();
    let none = read(&text, &["-r", "2-3", "--outline"]);
    assert!(
        none.contains("no outline for this kind of file: lines 2-3 of"),
        "{none}"
    );
    assert!(none.contains("(4 lines)"), "{none}");

    // No symbol in the range says so, and names the range
    let gap = read(&rust, &["-r", "104-104", "--outline"]);
    assert!(
        gap.contains("no outline symbols found in lines 104-104 of"),
        "{gap}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sql_reads_keep_strings_and_quoted_names_whole() {
    let dir = temp_dir("sql_strings");
    let file = dir.join("mid.sql");
    let keep = [
        r#"INSERT INTO "audit--log" (msg) VALUES (1);"#,
        "SELECT $$ -- inside dollar quote $$;",
        "INSERT INTO docs VALUES ('Release notes",
        "-- breaking: drop v1 API",
        "-- fixed: login bug",
        "');",
        "COMMENT ON TABLE imports IS 'Loads files",
        "matching data/*.csv from the bucket';",
    ];
    let mut src = String::from("-- DROP: a header long enough to be worth a notice\n");
    for line in keep {
        src.push_str(line);
        src.push('\n');
    }
    for i in 0..100 {
        src.push_str(&format!("SELECT {i}; -- note {i}\n"));
    }
    fs::write(&file, &src).unwrap();

    let out = trm_command()
        .args(["read", file.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    let expected: String = keep.iter().map(|line| format!("{line}\n")).collect();
    assert!(stdout.starts_with(&expected), "{stdout}");
    assert!(stdout.contains("SELECT 99; -- note 99\n"), "{stdout}");
    assert!(!stdout.contains("DROP"), "{stdout}");
    assert!(!stdout.contains("lines omitted"), "{stdout}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sql_dumps_keep_every_statement() {
    let dir = temp_dir("sql_dumps");
    let read = |name: &str, src: &str| {
        let file = dir.join(name);
        fs::write(&file, src).unwrap();
        let out = trm_command()
            .args(["read", file.to_str().unwrap(), "--no-stats"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let statements: String = (0..90)
        .map(|i| format!("-- index {i}\nCREATE INDEX i{i} ON t (c{i});\n"))
        .collect();
    // A quote in pg_dump row data, then a `/*` inside a string
    let pg = format!(
        "COPY public.people (id, name) FROM stdin;\n1\tSean O'Brien\n\\.\n\
         ALTER TABLE routes ADD CONSTRAINT c CHECK ((path <> '/admin/*'::text));\n\
         {statements}GRANT SELECT ON t TO r;\n"
    );
    // An apostrophe in a MySQL `#` comment
    let mysql = format!(
        "# Don't run this on production\nINSERT INTO imports VALUES (1, 'data/*.csv');\n\
         {statements}GRANT SELECT ON t TO r;\n"
    );
    // A PostgreSQL array, then a `/*` inside a string
    let arrays = format!(
        "INSERT INTO grids VALUES (ARRAY[[1,2],[3,4]]);\n\
         UPDATE u SET s = regexp_replace(n, '[^a-z0-9]+', '-', 'g');\n\
         INSERT INTO imports VALUES ('data/*.csv');\n{statements}GRANT SELECT ON t TO r;\n"
    );
    for (name, src) in [
        ("pg.sql", &pg),
        ("mysql.sql", &mysql),
        ("arrays.sql", &arrays),
    ] {
        let out = read(name, src);
        for i in 0..90 {
            assert!(
                out.contains(&format!("CREATE INDEX i{i} ON t (c{i});\n")),
                "{name} {i}:\n{out}"
            );
        }
        assert!(out.contains("GRANT SELECT ON t TO r;"), "{name}:\n{out}");
        assert!(!out.contains("lines omitted"), "{name}:\n{out}");
    }
    assert!(read("pg.sql", &pg).contains("1\tSean O'Brien\n"));
    // Comments are still cut where both readings agree
    assert!(!read("arrays.sql", &arrays).contains("-- index"));

    let mut q = String::from("SELECT q'«déjà vu»' FROM dual;\n");
    q.push_str(&statements);
    assert!(read("q.sql", &q).starts_with("SELECT q'«déjà vu»' FROM dual;\n"));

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

    // `--raw` names the size without reading the whole file, and an endless stream ends
    let raw = trm_command()
        .args(["read", "--raw", file.to_str().unwrap(), "--no-stats"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&raw.stdout),
        "[trm: binary file (7 B) — skipped]\n"
    );
    #[cfg(unix)]
    {
        let mut child = trm_command()
            .args(["read", "--raw", "/dev/zero", "--no-stats"])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let finished = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            child.try_wait().unwrap().is_some()
        });
        if !finished {
            let _ = child.kill();
        }
        let out = child.wait_with_output().unwrap();
        assert!(finished, "trm read --raw /dev/zero did not finish");
        assert!(String::from_utf8_lossy(&out.stdout).contains("binary"));
    }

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
    assert!(sw_s.contains("let b = 2 // trailing\n"));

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
    assert!(js_s.contains("gi; // inline\n"));

    let _ = fs::remove_dir_all(&dir);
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
    let first = "Original content. ".repeat(9_000) + "\n";
    fs::write(&config, "[read]\nminified_bytes = 1000000\n").unwrap();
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

    let dir_cache = dir.join(".cache/trm/read-delta-v2");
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

    let old_cache = dir.join(".cache/trm/read-delta-v1");
    fs::rename(&dir_cache, &old_cache).unwrap();
    // Even a matching record in the old namespace must not suppress a read.
    assert_eq!(run("first", &["read", "notes.txt", "--delta"]), first);
    assert!(old_cache.is_dir());

    let absolute = file.to_str().unwrap();
    let stub = run("first", &["read", absolute, "--delta"]);
    assert!(stub.contains("unchanged since full read"), "{stub}");
    assert_eq!(stub.lines().count(), 1);
    assert_eq!(run("first", &["read", absolute, "--raw"]), first);
    assert_eq!(run("second", &["read", absolute, "--delta"]), first);

    assert_eq!(
        run("streamed", &["read", absolute, "--raw", "--delta"]),
        first
    );
    assert!(run("streamed", &["read", absolute, "--delta"]).contains("unchanged since full read"));

    fs::write(&file, &changed).unwrap();
    fs::write(&config, "[read]\ndelta = true\nminified_bytes = 1000000\n").unwrap();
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
    assert!(stats.contains(r#""delta_stubs":3"#), "{stats}");
    assert!(stats.contains(r#""delta_raw_followups":1"#), "{stats}");
    assert!(stats.contains(r#""trim_misses":0"#), "{stats}");
    assert!(!stats.contains(r#""stub_tokens_avoided":0"#), "{stats}");
    let stats = run("first", &["stats", "--recommend"]);
    assert!(
        stats.contains("Delta stubs: 3 (1 --raw follow-ups)"),
        "{stats}"
    );
    assert!(!stats.contains("delta = false"), "{stats}");

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn raw_read_ignores_nonregular_delta_cache_entries() {
    use std::io::Read;
    use std::os::unix::fs::symlink;
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = temp_dir("delta_special_slot");
    let content = "A line with sufficient content for a Delta stub.\n".repeat(12);
    fs::write(dir.join("notes.txt"), &content).unwrap();
    let command = || {
        let mut command = trm_command();
        command
            .current_dir(&dir)
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", dir.join("config.toml"))
            .env("TRM_AGENT", "codex")
            .env("TRM_SESSION", "special-slot")
            .env_remove("USER");
        command
    };
    let initial = command()
        .args(["read", "--raw", "--delta", "notes.txt"])
        .output()
        .unwrap();
    assert!(initial.status.success());
    assert_eq!(initial.stdout, content.as_bytes());

    let slot = fs::read_dir(dir.join(".cache/trm/read-delta-v2"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let old = dir.join("old-slot");
    fs::rename(&slot, &old).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&slot)
            .status()
            .unwrap()
            .success()
    );

    let mut child = command()
        .args(["read", "--raw", "notes.txt"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout.read_to_end(&mut bytes).map(|_| bytes);
        let _ = tx.send(result);
    });
    let output = rx.recv_timeout(Duration::from_secs(5));
    if output.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().unwrap();
    reader.join().unwrap();
    assert_eq!(
        output.expect("raw read blocked on a cache FIFO").unwrap(),
        content.as_bytes()
    );
    assert!(status.success());

    fs::remove_file(&slot).unwrap();
    symlink(&old, &slot).unwrap();
    let before = fs::read(&old).unwrap();
    let full = command()
        .args(["read", "--delta", "notes.txt"])
        .output()
        .unwrap();
    assert!(full.status.success());
    assert_eq!(full.stdout, content.as_bytes());
    assert_eq!(fs::read(&old).unwrap(), before);
    fs::remove_dir_all(dir).unwrap();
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
    let fallback = PathBuf::from(format!("/tmp/trm-read-delta-v2-{user}"));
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
    // Minimal keeps every line of the scalar, so the file is printed as it is
    assert!(events.contains("\"eff_mode\":\"raw\""), "{events}");
    assert!(!events.contains("\"eff_mode\":\"outline\""), "{events}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn auto_read_prints_the_file_when_minimal_would_not_be_smaller() {
    // Too long for raw and without symbols to outline, so auto mode tries minimal, whose
    // note for one dropped blank line is longer than the line
    let dir = temp_dir("minimal_fallback_never_expands");
    let file = dir.join("consts.py");
    let mut lines: Vec<String> = (0..300).map(|i| format!("value_{i} = {i}")).collect();
    lines.splice(150..150, [String::new(), String::new()]);
    let content = lines.join("\n") + "\n";
    fs::write(&file, &content).unwrap();

    assert_eq!(String::from_utf8(read_output(&file, &[])).unwrap(), content);
    // Line numbers were asked for, so they stay
    let numbered = String::from_utf8(read_output(&file, &["-L"])).unwrap();
    assert!(numbered.contains("  1| value_0 = 0\n"), "{numbered}");
    for bytes in [
        content.trim_end_matches('\n').as_bytes().to_vec(),
        {
            let mut bytes = content.into_bytes();
            bytes[6] = 0xff;
            bytes
        },
        b"x = 1".to_vec(),
        b"x = \"\xff\"\n".to_vec(),
    ] {
        fs::write(&file, &bytes).unwrap();
        assert!(
            read_output(&file, &[]) == bytes,
            "input size: {}",
            bytes.len()
        );
    }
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
fn numbered_range_finishes_while_stdin_is_still_open() {
    use std::process::Stdio;
    let dir = temp_dir("numbered_range");
    let log = dir.join("events.jsonl");
    let mut child = telemetry_command(&log)
        .args(["read", "-", "-r", "3-4", "-L"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut writer = child.stdin.take().unwrap();
    writer.write_all(b"one\ntwo\nthree\nfour\n").unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = thread::spawn(move || tx.send(child.wait_with_output().unwrap()).unwrap());
    let result = rx.recv_timeout(std::time::Duration::from_secs(5));
    drop(writer);
    waiter.join().unwrap();
    let output = result.expect("numbered range waited for EOF");
    assert!(output.status.success());
    assert_eq!(output.stdout, b" 3| three\n 4| four\n");
    let event = fs::read_to_string(log).unwrap();
    assert!(event.contains("\"total_lines\":null"), "{event}");
    fs::remove_dir_all(dir).unwrap();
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

#[test]
fn raw_range_rereads_are_measured_without_changing_output() {
    let dir = temp_dir("raw_range_overlap");
    let line = "x".repeat(900) + "\n";
    fs::write(dir.join("lines.txt"), line.repeat(6)).unwrap();
    let log = dir.join("events.jsonl");
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", dir.join("config.toml"))
            .env("TRM_SESSION", "raw")
            .current_dir(&dir)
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
    assert_eq!(
        run(&["read", "lines.txt", "--raw", "-r", "2-4"]),
        line.repeat(3)
    );
    assert_eq!(
        run(&["read", "lines.txt", "--raw", "-r", "3-5"]),
        line.repeat(3)
    );

    // Lines 3-4 were already shown from the same content: measured, still printed
    let events = fs::read_to_string(&log).unwrap();
    let last = events.lines().last().unwrap();
    assert!(last.contains("\"overlap_bytes\":"), "{last}");
    let report = run(&["stats"]);
    assert!(report.contains("Repeated lines:"), "{report}");
    assert!(report.contains("1 range read"), "{report}");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn range_reads_remove_the_unused_range_cache_of_v0_3_31() {
    let dir = temp_dir("old_range_cache");
    fs::write(dir.join("lines.txt"), "a\nb\nc\n").unwrap();
    let cache = dir.join(".cache/trm");
    let old = cache.join("read-delta-range-v1");
    let full = cache.join("read-delta-v2");
    fs::create_dir_all(&old).unwrap();
    fs::create_dir_all(&full).unwrap();
    fs::write(old.join("0b4"), "old record\n").unwrap();
    fs::write(full.join("0b4"), "full read record\n").unwrap();
    let log = dir.join("events.jsonl");
    let read = || {
        let out = telemetry_command(&log)
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", dir.join("config.toml"))
            .env("TRM_SESSION", "old")
            .current_dir(&dir)
            .args(["read", "lines.txt", "-r", "1-2"])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "a\nb\n");
    };
    read();
    assert!(!old.exists());
    assert!(cache.join("read-delta-range-v2").is_dir());
    assert_eq!(
        fs::read_to_string(full.join("0b4")).unwrap(),
        "full read record\n"
    );

    // A link in its place is not trm's: it stays, and so does what it points to
    #[cfg(unix)]
    {
        let elsewhere = dir.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("keep"), "keep\n").unwrap();
        std::os::unix::fs::symlink(&elsewhere, &old).unwrap();
        read();
        assert!(fs::symlink_metadata(&old).unwrap().is_symlink());
        assert!(elsewhere.join("keep").is_file());
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ranges_are_compared_with_every_range_the_session_saw() {
    let dir = temp_dir("all_ranges");
    let lines: Vec<String> = (1..=500)
        .map(|i| format!("line {i:04} of the sample file\n"))
        .collect();
    let file = dir.join("f.txt");
    fs::write(&file, lines.concat()).unwrap();
    fs::write(dir.join("config.toml"), "[read]\ndelta_ranges = true\n").unwrap();
    let log = dir.join("events.jsonl");
    let run = |args: &[&str]| {
        let out = telemetry_command(&log)
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", dir.join("config.toml"))
            .env("TRM_SESSION", "pages")
            .current_dir(&dir)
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
    let span = |a: usize, b: usize| lines[a - 1..b].concat();
    let marker =
        |a: usize, b: usize| format!("[trm: lines {a}-{b} unchanged; use -r {a}-{b} to reprint]\n");

    assert_eq!(run(&["read", "f.txt", "-r", "1-100"]), span(1, 100));
    assert_eq!(run(&["read", "f.txt", "-r", "300-400"]), span(300, 400));
    // 50-100 was seen two reads ago, not in the last read
    assert_eq!(
        run(&["read", "f.txt", "-r", "50-150"]),
        marker(50, 100) + &span(101, 150)
    );
    // Touching seen ranges give one marker; two separate ones give two
    assert_eq!(
        run(&["read", "f.txt", "-r", "1-450"]),
        marker(1, 150) + &span(151, 299) + &marker(300, 400) + &span(401, 450)
    );
    // An explicit --raw range stays exact
    assert_eq!(
        run(&["read", "f.txt", "--raw", "-r", "1-450"]),
        span(1, 450)
    );
    // Asking only for lines already printed means they did not arrive, or were lost since:
    // an agent may cut long output. They are printed, every time
    for range in ["1-450", "20-30", "20-30", "150-151"] {
        let (a, b) = range.split_once('-').unwrap();
        assert_eq!(
            run(&["read", "f.txt", "-r", range]),
            span(a.parse().unwrap(), b.parse().unwrap()),
            "{range}"
        );
    }
    // One new line is enough for the rest to be known
    assert_eq!(
        run(&["read", "f.txt", "-r", "400-451"]),
        marker(400, 450) + &span(451, 451)
    );
    // The lines a marker stands for need no flag to be printed
    assert_eq!(run(&["read", "f.txt", "-r", "400-450"]), span(400, 450));
    // Past the end of the file there is nothing new either
    assert_eq!(run(&["read", "f.txt", "-r", "440-500"]).lines().count(), 50);
    assert_eq!(run(&["read", "f.txt", "-r", "490-900"]), span(490, 500));
    assert_eq!(run(&["read", "f.txt", "-r", "490-"]), span(490, 500));
    // Changed content forgets what was seen
    fs::write(&file, lines.concat().replace("line 0001", "LINE 0001")).unwrap();
    let changed = fs::read_to_string(&file).unwrap();
    let changed: Vec<&str> = changed.split_inclusive('\n').collect();
    assert_eq!(
        run(&["read", "f.txt", "-r", "1-100"]),
        changed[..100].concat()
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn delta_off_and_status_cover_range_delta() {
    let dir = temp_dir("delta_ranges_status");
    let config = dir.join("config.toml");
    let run = |args: &[&str]| {
        let out = trm_command()
            .env("TRM_CONFIG", &config)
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
    fs::write(
        &config,
        "[read]\ndelta_ranges = true\noutline_lines = 300\n",
    )
    .unwrap();
    let status = run(&["delta", "status"]);
    assert!(status.contains("Delta: off"), "{status}");
    assert!(
        status.contains("Range delta: on (delta_ranges = true). Not recommended"),
        "{status}"
    );
    // Turning delta on keeps the range setting, and still says so
    assert!(run(&["delta", "on"]).contains("Range delta: on"));
    let off = run(&["delta", "off"]);
    assert!(!off.contains("Range delta"), "{off}");
    let content = fs::read_to_string(&config).unwrap();
    assert!(content.contains("delta_ranges = false"), "{content}");
    assert!(content.contains("delta = false"), "{content}");
    assert!(content.contains("outline_lines = 300"), "{content}");
    assert!(!run(&["delta", "status"]).contains("Range delta"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn delta_measures_and_applies_overlapping_ranges() {
    let dir = temp_dir("range_overlap");
    let file = dir.join("lines.txt");
    let line = "x".repeat(900) + "\r\n";
    fs::write(&file, line.repeat(6)).unwrap();
    let run = |session: &str, args: &[&str]| {
        let out = telemetry_command(&dir.join("events.jsonl"))
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", dir.join("config.toml"))
            .env("TRM_SESSION", session)
            .current_dir(&dir)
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
    fs::write(dir.join("config.toml"), "[read]\ndelta = true\n").unwrap();
    let first = ["read", "lines.txt", "-r", "2-4"];
    let next = ["read", "lines.txt", "-r", "3-5"];
    fs::write(dir.join("long.txt"), line.repeat(9)).unwrap();
    for range in ["1-3", "2-4", "3-5", "4-6", "5-7", "6-8"] {
        assert_eq!(
            run("measure", &["read", "long.txt", "-r", range]),
            line.repeat(3)
        );
    }
    // Nothing new in these, so range delta would print them too
    assert_eq!(
        run("measure", &["read", "long.txt", "-r", "2-7"]),
        line.repeat(6)
    );
    // Repeats are reported, but trm cannot see that an agent cut its output, so it never
    // suggests leaving lines out
    let report = run("measure", &["stats", "--recommend"]);
    // Five reads repeat two lines each, and 2-7 repeats all six of its lines
    assert!(
        report.contains("6 range reads printed unchanged lines again"),
        "{report}"
    );
    let json = run("measure", &["stats", "--json"]);
    assert!(json.contains("\"repeated_line_reads\":6"), "{json}");
    for advice in ["overlapping range", "Range delta", "delta_ranges"] {
        assert!(!report.contains(advice), "{advice}: {report}");
    }
    fs::write(dir.join("config.toml"), "[read]\ndelta_ranges = true\n").unwrap();
    assert_eq!(run("fresh", &first), line.repeat(3));
    let copy = dir.join("copy.txt");
    let saved = telemetry_command(&dir.join("events.jsonl"))
        .env("TRM_HOME", &dir)
        .env("TRM_CONFIG", dir.join("config.toml"))
        .env("TRM_SESSION", "fresh")
        .current_dir(&dir)
        .args(next)
        .stdout(fs::File::create(&copy).unwrap())
        .status()
        .unwrap();
    assert!(saved.success());
    assert_eq!(fs::read(&copy).unwrap(), line.repeat(3).as_bytes());
    // Saving 3-5 must not replace the session's last displayed range (2-4).
    let wide = run("fresh", &["read", "lines.txt", "-r", "1-5"]);
    assert_eq!(
        wide,
        format!("{line}[trm: lines 2-4 unchanged; use -r 2-4 to reprint]\n{line}")
    );
    assert_eq!(
        run("fresh", &["read", "lines.txt", "--raw", "-r", "3-5"]),
        line.repeat(3)
    );
    fs::write(&file, line.repeat(5) + &line.replace('x', "y")).unwrap();
    assert_eq!(run("fresh", &next), line.repeat(3));
    fs::remove_dir_all(dir).unwrap();
}

/// A line left out is a note to the agent. Another command would take the note for data.
#[cfg(unix)]
#[test]
fn lines_already_shown_are_never_left_out_of_a_pipe() {
    let dir = temp_dir("piped_ranges");
    let lines: Vec<String> = (1..=300)
        .map(|i| format!("line {i:04} of the sample file\n"))
        .collect();
    fs::write(dir.join("f.txt"), lines.concat()).unwrap();
    fs::write(
        dir.join("config.toml"),
        "[read]\ndelta = true\ndelta_ranges = true\n",
    )
    .unwrap();
    let trm = env!("CARGO_BIN_EXE_trm");
    fs::write(
        dir.join("script.sh"),
        format!("'{trm}' read f.txt -r 41-60\n"),
    )
    .unwrap();
    let run = |shell: &str, session: &str, script: &str| {
        let out = common::test_command(shell)
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", dir.join("config.toml"))
            .env("TRM_SESSION", session)
            .env("T", trm)
            .current_dir(&dir)
            .args(["-c", script])
            .output()
            .unwrap();
        assert!(out.status.success(), "{shell}: {script}");
        String::from_utf8(out.stdout).unwrap()
    };
    let span = |a: usize, b: usize| lines[a - 1..b].concat();
    let noted = format!(
        "[trm: lines 41-50 unchanged; use -r 41-50 to reprint]\n{}",
        span(51, 60)
    );
    let shells: Vec<&str> = ["sh", "bash", "zsh"]
        .into_iter()
        .filter(|shell| Command::new(shell).args(["-c", ":"]).output().is_ok())
        .collect();
    let mut session = 0;
    for shell in shells {
        for (script, piped) in [
            (r#""$T" read f.txt -r 41-60 | cat"#, true),
            (r#"("$T" read f.txt -r 41-60) | cat"#, true),
            (r#"{ :; "$T" read f.txt -r 41-60; } | cat"#, true),
            (r#"(cd . && "$T" read f.txt -r 41-60; :) | cat"#, true),
            (
                r#"for i in 1; do "$T" read f.txt -r 41-60; done | cat"#,
                true,
            ),
            (r#"env A=1 "$T" read f.txt -r 41-60 | cat"#, true),
            (r#"sh script.sh | cat"#, true),
            (r#"x=$("$T" read f.txt -r 41-60); printf '%s\n' "$x""#, true),
            (r#""$T" read f.txt -r 41-60 | cat; :"#, true),
            // The agent reads these itself
            (r#""$T" read f.txt -r 41-60"#, false),
            (r#"cd . && "$T" read f.txt -r 41-60 && :"#, false),
            (r#"("$T" read f.txt -r 41-60); :"#, false),
            (r#"env A=1 "$T" read f.txt -r 41-60; :"#, false),
            (r#"sh script.sh; :"#, false),
            (r#"echo f.txt | xargs -I F "$T" read F -r 41-60"#, false),
        ] {
            session += 1;
            let session = session.to_string();
            assert_eq!(
                run(shell, &session, r#""$T" read f.txt -r 1-50"#),
                span(1, 50)
            );
            let expected = if piped { &span(41, 60) } else { &noted };
            assert_eq!(&run(shell, &session, script), expected, "{shell}: {script}");
        }
        // What went to another command was not shown: it is not left out later
        assert_eq!(
            run(
                shell,
                &format!("{shell} head"),
                r#""$T" read f.txt -r 1-100 | head -1"#
            ),
            span(1, 1)
        );
        assert_eq!(
            run(
                shell,
                &format!("{shell} head"),
                r#""$T" read f.txt -r 50-120"#
            ),
            span(50, 120)
        );
        // The same for a whole file
        let whole = format!("{shell} whole");
        run(shell, &whole, r#""$T" read f.txt --raw | head -1"#);
        run(shell, &whole, r#""$T" read f.txt --raw"#);
        let piped = run(shell, &whole, r#""$T" read f.txt | cat"#);
        assert!(piped.contains(&lines[299]), "{piped}");
        let note = "[trm: unchanged since full read";
        assert!(run(shell, &whole, r#""$T" read f.txt"#).starts_with(note));
        let other = format!("{shell} other");
        run(shell, &other, r#""$T" read f.txt --raw | cat"#);
        assert!(!run(shell, &other, r#""$T" read f.txt"#).starts_with(note));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ruby_perl_and_env_lines_are_never_cut_at_a_hash() {
    // trm has no lexer for these: `#` can be inside `qw()`, `%w[]`, a regex or a value
    let dir = temp_dir("hash_without_lexer");
    let cases = [
        ("big.pl", "my @tags = qw(alpha #beta gamma);"),
        ("big.rb", "WORDS = %w[alpha #beta gamma]"),
        ("re.rb", "tag = s =~ / #(\\w+)/ ? $1 : nil"),
        ("Gemfile", "gem 'rails', git: 'https://x/#main' # pin"),
        ("app.env", "PASSWORD=pa ss #word"),
        ("site.conf", "match ^/a #b;"),
        ("loop.rb", "  puts\n  puts\n  puts"),
    ];
    for (name, line) in cases {
        let file = dir.join(name);
        let body = format!("{line}\nkeep = 1 # c\n");
        fs::write(&file, &body).unwrap();
        for mode in ["--minimal", "--aggressive"] {
            let out = trm_command()
                .arg("read")
                .arg(&file)
                .arg(mode)
                .output()
                .unwrap();
            let text = String::from_utf8(out.stdout).unwrap();
            // Three same lines stay three lines: this is code, not a log
            assert!(text.contains(&format!("{line}\n")), "{name} {mode}: {text}");
            assert!(text.contains("keep = 1"), "{name} {mode}: {text}");
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn kotlin_string_templates_hold_code_not_comments() {
    let dir = temp_dir("kotlin_templates");
    let file = dir.join("T.kt");
    let mut src = String::from(
        "fun f(a: String) {\n    val s = \"${a + \"/*\"}\" // why\n    val raw = \"\"\"C:\\path\\\"\"\" // raw\n}\n",
    );
    for n in 1..=31 {
        src.push_str(&format!(
            "// helper {n}\nfun g{n}(): Int {{\n    return {n}\n}}\n"
        ));
    }
    fs::write(&file, &src).unwrap();
    let read = |args: &[&str]| {
        let out = trm_command()
            .arg("read")
            .arg(&file)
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
    let minimal = read(&["--minimal"]);
    assert!(
        minimal.contains("    val s = \"${a + \"/*\"}\" // why\n"),
        "{minimal}"
    );
    assert!(
        minimal.contains("    val raw = \"\"\"C:\\path\\\"\"\" // raw\n"),
        "{minimal}"
    );
    for n in 1..=31 {
        assert!(
            minimal.contains(&format!("fun g{n}(): Int {{")),
            "g{n}: {minimal}"
        );
    }
    assert!(!minimal.contains("helper 7"), "{minimal}");
    let outline = read(&["--outline"]);
    assert!(outline.contains("L1-4| fun f(a: String)"), "{outline}");
    assert!(outline.contains("L26-28| fun g6(): Int"), "{outline}");
    assert_eq!(
        read(&["-s", "g5"]),
        "[L22-L24]\nfun g5(): Int {\n    return 5\n}\n"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_failed_file_does_not_stop_a_read_of_several() {
    let dir = temp_dir("read_several");
    fs::write(dir.join("a.rs"), "fn alpha() {}\n").unwrap();
    fs::write(dir.join("b.rs"), "fn beta() {}\nfn end() {}\n").unwrap();
    fs::write(dir.join("c.rs"), "fn gamma() {}\n").unwrap();
    let run = |args: &[&str]| {
        let out = trm_command()
            .arg("read")
            .args(args)
            .arg("--no-stats")
            .current_dir(&dir)
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };

    let (code, stdout, stderr) = run(&["a.rs", "missing.rs", "b.rs", "gone.rs"]);
    assert_eq!(code, Some(1));
    assert_eq!(
        stdout,
        "==> a.rs <==\nfn alpha() {}\n\n==> missing.rs <==\n\n==> b.rs <==\nfn beta() {}\nfn end() {}\n\n==> gone.rs <==\n"
    );
    let errors: Vec<&str> = stderr.lines().collect();
    assert_eq!(errors.len(), 2, "{stderr}");
    assert!(errors[0].starts_with("trm read: cannot read 'missing.rs'"));
    assert!(errors[1].starts_with("trm read: cannot read 'gone.rs'"));

    let (code, stdout, stderr) = run(&["a.rs", "b.rs", "c.rs", "-s", "beta"]);
    assert_eq!(code, Some(1));
    assert!(stdout.contains("fn beta() {}"), "{stdout}");
    assert!(stdout.contains("==> c.rs <=="), "{stdout}");
    for file in ["a.rs", "c.rs"] {
        assert!(
            stderr.contains(&format!(
                "symbol 'beta' not found in the outline of '{file}'"
            )),
            "{stderr}"
        );
    }

    let (code, _, stderr) = run(&["a.rs", "b.rs"]);
    assert_eq!((code, stderr.as_str()), (Some(0), ""));

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn a_read_of_several_files_stops_when_its_output_is_closed() {
    use std::io::Read;
    use std::process::Stdio;

    let dir = temp_dir("read_several_closed");
    let big = dir.join("big.txt");
    // Every chunk ends with a line, so that no text waits in a buffer to fail once more
    fs::write(&big, "7 bytes\n".repeat(100_000)).unwrap();
    // Opening it blocks until someone writes, so a read that goes on never ends
    let fifo = dir.join("fifo");
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    assert!(made.unwrap().success());
    let mut child = trm_command()
        .args(["read", "--raw", "--no-stats"])
        .args([&big, &fifo])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The first file is being printed when the reader goes away
    let mut stdout = child.stdout.take().unwrap();
    stdout.read_exact(&mut [0; 1000]).unwrap();
    drop(stdout);
    let started = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed().as_secs() > 20 {
            child.kill().unwrap();
            panic!("went on after its output was closed");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(out.stderr.is_empty(), "{out:?}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_unchanged_note_stands_only_for_a_file_the_agent_was_shown() {
    let dir = temp_dir("delta_not_shown");
    fs::write(
        dir.join("config.toml"),
        "[read]\ndelta = true\ndelta_ranges = true\n",
    )
    .unwrap();
    let content: String = (1..=60)
        .map(|i| format!("line {i} of the notes\n"))
        .collect();
    fs::write(dir.join("notes.txt"), &content).unwrap();
    let command = |session: &str, args: &[&str]| {
        let mut command = trm_command();
        command
            .current_dir(&dir)
            .env("TRM_HOME", &dir)
            .env("TRM_CONFIG", dir.join("config.toml"))
            .env_remove("TRM_SESSION")
            .env_remove("ANTIGRAVITY_CONVERSATION_ID")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("CLAUDE_SESSION_ID")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env(session, "one")
            .args(args);
        command
    };
    let run = |session: &str, args: &[&str]| {
        String::from_utf8(command(session, args).output().unwrap().stdout).unwrap()
    };
    let part: String = content.split_inclusive('\n').take(30).collect();

    // Claude Code gives its subagents the session of the agent that started them
    for session in ["CLAUDE_CODE_SESSION_ID", "CLAUDE_SESSION_ID"] {
        for args in [
            &["read", "notes.txt"][..],
            &["read", "--delta", "notes.txt"],
        ] {
            for _ in 0..2 {
                assert_eq!(run(session, args), content, "{session} {args:?}");
            }
        }
        run(session, &["read", "-r", "1-20", "notes.txt"]);
        assert_eq!(run(session, &["read", "-r", "1-30", "notes.txt"]), part);
    }

    // Also with the id of the agent that started Claude Code, or one set by hand
    for id in ["CODEX_THREAD_ID", "TRM_SESSION"] {
        for args in [
            &["read", "notes.txt"][..],
            &["read", "-r", "1-30", "notes.txt"],
        ] {
            for _ in 0..2 {
                let out = command(id, args).env("CLAUDECODE", "1").output().unwrap();
                assert!(!String::from_utf8_lossy(&out.stdout).contains("[trm:"));
            }
        }
        fs::remove_dir_all(dir.join(".cache")).unwrap();
    }
    // What Claude Code was shown, the agent that started it was not
    for args in [
        &["read", "--raw", "notes.txt"][..],
        &["read", "-r", "1-20", "notes.txt"],
    ] {
        command("CODEX_THREAD_ID", args)
            .env("CLAUDECODE", "1")
            .output()
            .unwrap();
    }
    assert_eq!(
        run("CODEX_THREAD_ID", &["read", "-r", "1-30", "notes.txt"]),
        part
    );
    assert_eq!(run("CODEX_THREAD_ID", &["read", "notes.txt"]), content);
    fs::remove_dir_all(dir.join(".cache")).unwrap();

    // Nobody saw what went to /dev/null or a file
    let saved = || std::fs::File::create(dir.join("saved")).unwrap();
    let null = || {
        std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/null")
            .unwrap()
    };
    for args in [&["read", "notes.txt"][..], &["read", "--raw", "notes.txt"]] {
        for sink in [null(), saved()] {
            command("CODEX_THREAD_ID", args)
                .stdout(sink)
                .status()
                .unwrap();
            command("CODEX_THREAD_ID", &["read", "-r", "1-20", "notes.txt"])
                .stdout(null())
                .status()
                .unwrap();
        }
    }
    assert_eq!(
        run("CODEX_THREAD_ID", &["read", "-r", "1-30", "notes.txt"]),
        part
    );
    assert_eq!(run("CODEX_THREAD_ID", &["read", "notes.txt"]), content);
    // The note says what to do if the first output was cut
    let note = run("CODEX_THREAD_ID", &["read", "notes.txt"]);
    assert!(note.contains("use --raw if you do not have it"), "{note}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn default_reads_keep_a_comment_beside_code() {
    let dir = temp_dir("trailing_comments");
    for (name, line, alone) in [
        ("a.rs", "let limit = 5; // seconds", "// alone"),
        (
            "b.ts",
            "const wait = 120; /* 2 min */ // not 3",
            "/* alone */",
        ),
        ("c.py", "x = 1  # must stay 1", "# alone"),
        ("d.sh", "sleep 5 # let it settle", "# alone"),
        (
            "e.yml",
            "- uses: actions/checkout@08c6903 # v5.0.0",
            "# alone",
        ),
        ("f.toml", "retries = 3 # see the runbook", "# alone"),
        ("g.sql", "select 1; -- one row", "-- alone"),
        ("h.kt", "val a = 1 // unit: ms", "// alone"),
    ] {
        // Whole lines of comments are what makes this mode worth it, and they are counted
        let block = format!("{}\n", alone.replace("alone", "a line of its own")).repeat(4);
        let source = format!("{line}\n{}{block}{line}\n", format!("{line}\n").repeat(99));
        fs::write(dir.join(name), &source).unwrap();
        for args in [&["read", name][..], &["read", "--minimal", name]] {
            let out = trm_command().current_dir(&dir).args(args).output().unwrap();
            let out = String::from_utf8(out.stdout).unwrap();
            let expected = source.replace(&block, "… (4 lines omitted: L101-L104)\n");
            assert_eq!(out, expected, "{name} {args:?}");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_block_comment_beside_code_keeps_both_ends() {
    let dir = temp_dir("comment_ends");
    let tail: String = (0..90).map(|i| format!("int v{i};\n")).collect();
    let block = "/* a comment\n   of its own\n   that is\n   long enough */\n";
    let run = |name: &str, source: &str, args: &[&str]| {
        fs::write(dir.join(name), source).unwrap();
        let mut command = trm_command();
        command.current_dir(&dir).args(["read", name]).args(args);
        String::from_utf8(command.output().unwrap().stdout).unwrap()
    };
    let omitted = |first: usize| format!("… (4 lines omitted: L{first}-L{})\n", first + 3);
    for beside in [
        "int a; /* old value, kept\n          for callers */\n",
        "/* old value, kept\n\n   for callers */ int a;\n",
        "int a; /* one\n two\n three */ int b; /* four\n five */\n",
    ] {
        for (name, more) in [("u.c", ""), ("u.sql", "select 1;\n")] {
            let source = format!("{more}{beside}{block}{tail}");
            let first = more.lines().count() + beside.lines().count() + 1;
            let expected = source.replace(block, &omitted(first));
            assert_eq!(run(name, &source, &[]), expected, "{name}");
        }
    }
    // What looks like a comment that never ends may be text, and hides nothing
    for source in [
        format!("return (\n  <p>\n    Matches src/*.ts files\n  </p>);\n{tail}"),
        format!("/* never closed\n{tail}"),
    ] {
        for args in [&[][..], &["--aggressive"]] {
            assert!(run("h.tsx", &source, args).ends_with(&tail), "{source:.80}");
        }
    }
    // A cut read still says that lines before the cut are missing
    let source = format!("// the first line of a comment\n// and the second\n{tail}");
    let cut = run("n.c", &source, &["--minimal", "-n", "3"]);
    let lines: Vec<&str> = cut.lines().collect();
    assert_eq!(lines[..3], ["int v0;", "int v1;", "int v2;"]);
    assert!(
        lines[3].starts_with("[trm: truncated 87 more lines (--max-lines 3): L6-L92 "),
        "{cut}"
    );
    assert_eq!(lines[4..], ["[trm: short-gap omissions: 2]"], "{cut}");
    let all = run("n.c", &source, &["--minimal", "-n", "90"]);
    assert_eq!(all, format!("{tail}[trm: short-gap omissions: 2]\n"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_cut_read_names_the_lines_it_leaves_out() {
    let dir = temp_dir("cut_names_lines");
    let comments = "// one of many\n".repeat(50);
    let commented = format!(
        "let a = 1;\n// a comment\nlet b = 2;\n{comments}let c = 3;\n// a comment\nlet d = 4;\n"
    );
    let functions: String = (0..90)
        .map(|i| format!("function f{i}() {{\n  return {i};\n}}\n"))
        .collect();
    let numbers: String = (1..=90).map(|i| format!("let v{i} = {i};\n")).collect();
    for (name, text) in [
        ("c.ts", &commented),
        ("f.ts", &functions),
        ("n.ts", &numbers),
    ] {
        fs::write(dir.join(name), text).unwrap();
    }
    let run = |args: &str| {
        let mut command = trm_command();
        command.current_dir(&dir).arg("read").args(args.split(' '));
        String::from_utf8(command.output().unwrap().stdout).unwrap()
    };
    let gaps = |n: usize| format!("[trm: short-gap omissions: {n}]\n");
    let a_b = "let a = 1;\nlet b = 2;\n";
    let left = |n: usize, cap: usize, first: usize, last: usize| {
        format!(
            "[trm: truncated {n} more lines (--max-lines {cap}): L{first}-L{last} — use -r {first}-{last}]\n"
        )
    };
    let omitted = "… (50 lines omitted: L4-L53)\n";
    for (args, expected) in [
        // One row of the output can stand for many lines, and only shown gaps are counted
        ("c.ts --minimal -n 2", format!("{a_b}{}{}", left(53, 2, 4, 56), gaps(1))),
        ("c.ts --minimal -n 3", format!("{a_b}{omitted}{}{}", left(3, 3, 54, 56), gaps(1))),
        ("c.ts --minimal -n 0", left(56, 0, 1, 56)),
        ("c.ts --minimal -n 5", format!("{a_b}{omitted}let c = 3;\nlet d = 4;\n{}", gaps(2))),
        // A notice is not text to shorten
        ("c.ts --minimal -c 10", format!("{a_b}{omitted}let c = 3;\nlet d = 4;\n{}", gaps(2))),
        ("n.ts -n 2", format!("let v1 = 1;\nlet v2 = 2;\n{}", left(88, 2, 3, 90))),
        ("n.ts -r 10-40 -n 1", format!("let v10 = 10;\n{}", left(30, 1, 11, 40))),
        ("n.ts --head 30 -n 1", format!("let v1 = 1;\n{}", left(29, 1, 2, 30))),
        ("n.ts --tail 30 -L -n 1", format!("61| let v61 = 61;\n{}", left(29, 1, 62, 90))),
        // The end of a file is read without a count of its lines
        (
            "n.ts --tail 30 -n 1",
            "let v61 = 61;\n[trm: truncated 29 more lines (--max-lines 1)]\n".to_string(),
        ),
        (
            "n.ts -n 89",
            format!(
                "{}[trm: truncated 1 more line (--max-lines 89): L90 — use -r 90]\n",
                numbers.strip_suffix("let v90 = 90;\n").unwrap()
            ),
        ),
        (
            "f.ts -s f1,f2,f7,nope -n 2",
            "[L4-L6]\nfunction f1() {\n[trm: truncated 8 more lines (--max-lines 2): L5-L9, L22-L24 — use -r START-END]\n[trm: symbol 'nope' not found in the outline]\n".to_string(),
        ),
    ] {
        assert_eq!(run(args), expected, "{args}");
    }
    // A symbol inside another, whose lines are named once
    let class = "class Foo {\n  bar() {\n    return 1;\n  }\n}\nfunction qux() {\n  return 3;\n}\n";
    fs::write(dir.join("m.ts"), class).unwrap();
    for (args, notice) in [
        ("m.ts -s Foo,bar,qux -n 5", left(4, 5, 5, 8)),
        ("m.ts -s bar,qux,Foo -n 1", left(8, 1, 1, 8)),
        (
            "m.ts -s Foo,bar -n 6",
            "[trm: cut at --max-lines 6: the rest repeats lines shown above]\n".to_string(),
        ),
    ] {
        assert!(run(args).ends_with(&notice), "{args}: {}", run(args));
    }

    // What trm left out itself is in the count of `-c`, and its marks stay
    let end = |mark: char| format!("{}{mark}\n", "z".repeat(700));
    let log = format!(
        "{}{}{}{}{}",
        "q".repeat(3000) + "\n",
        "the same line again\n".repeat(40),
        end('1'),
        end('2'),
        end('3'),
    ) + &(0..60).map(|i| format!("{i}\n")).collect::<String>();
    fs::write(dir.join("a.log"), log).unwrap();
    let z = "z".repeat(240);
    for (args, first, same, last) in [
        (
            "a.log -c 200",
            format!("{}… [+2800 chars]", "q".repeat(200)),
            "the same line again  [×40]",
            format!("{}… [+501 chars]", "z".repeat(200)),
        ),
        (
            "a.log -c 250",
            format!("{} … [+2760 chars]", "q".repeat(240)),
            "the same line again  [×40]",
            format!("{z} … [+461 chars]"),
        ),
        (
            "a.log -c 10",
            format!("{}… [+2990 chars]", "q".repeat(10)),
            "the same l… [+9 chars]  [×40]",
            format!("{}… [+691 chars]", "z".repeat(10)),
        ),
        (
            "a.log",
            format!("{} … [+2760 chars]", "q".repeat(240)),
            "the same line again  [×40]",
            format!("{z} … [+461 chars]"),
        ),
    ] {
        let out = run(args);
        let lines: Vec<&str> = out.lines().collect();
        // Lines that differ only at their end are not equal
        assert_eq!(
            lines[..5],
            [&*first, same, &*last, &*last, &*last],
            "{args}"
        );
    }
    let outline = run("f.ts -n 3");
    let lines: Vec<&str> = outline.lines().collect();
    assert_eq!(lines[3], "[trm: truncated 87 more lines (--max-lines 3)]");
    assert!(
        lines[4].starts_with("[trm: outline of 270 lines"),
        "{outline}"
    );
    assert_eq!(lines.len(), 5);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_filtered_range_shows_what_the_whole_read_shows() {
    let dir = temp_dir("filtered_range");
    let files = [
        (
            "a.sh",
            "cat > a.c <<EOF\n#include <a.h>\n#include <b.h>\n#include <c.h>\n#define A\nint a;\nEOF\n# a comment\necho\n",
        ),
        (
            "a.py",
            "\"\"\"Usage\n# not\n# a\n# comment\n\"\"\"\n# a comment\nx = 1\n\n\n\ny = 2\n",
        ),
        (
            "a.toml",
            "a = \"\"\"\n# not\n# a\n# comment\n\"\"\"\n# a comment\nb = 1\n",
        ),
        (
            "a.c",
            "/* a\nlong\nand\nlonger\ncomment */\nint a;\n// a comment\nint b;\n",
        ),
        (
            "a.sql",
            "select '\n-- not\n-- a\n-- comment\n';\n-- a comment\nselect 1;\n",
        ),
    ];
    for (name, text) in files {
        fs::write(dir.join(name), text).unwrap();
        let count = text.lines().count();
        let numbered = |args: &[&str]| -> Vec<String> {
            let mut command = trm_command();
            command
                .current_dir(&dir)
                .args(["read", name, "--minimal", "-L"])
                .args(args);
            let out = String::from_utf8(command.output().unwrap().stdout).unwrap();
            out.lines()
                .filter(|line| line.contains("| ") && !line.contains("| …"))
                .map(|line| line.trim_start().to_string())
                .collect()
        };
        let whole = numbered(&[]);
        for first in 1..=count {
            for last in first..=count {
                let expected: Vec<&String> = whole
                    .iter()
                    .filter(|line| {
                        let at: usize = line.split_once('|').unwrap().0.parse().unwrap();
                        (first..=last).contains(&at)
                    })
                    .collect();
                let range = format!("{first}-{last}");
                assert_eq!(
                    numbered(&["-r", &range]).iter().collect::<Vec<_>>(),
                    expected,
                    "{name} {range}"
                );
            }
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn every_range_and_symbol_asked_for_is_printed() {
    let dir = temp_dir("several_ranges");
    let source: String = (1..=300).map(|i| format!("fn f{i}() {{}}\n")).collect();
    fs::write(dir.join("a.rs"), &source).unwrap();
    fs::write(dir.join("b.rs"), "fn only_here() {}\n").unwrap();
    let run = |args: &[&str]| {
        let mut args = args.to_vec();
        args.insert(0, "read");
        let out = trm_command().current_dir(&dir).args(args).output().unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (out.status.code(), text(out.stdout), text(out.stderr))
    };
    let ranges = "[L1-L2]\nfn f1() {}\nfn f2() {}\n\n[L10-L10]\nfn f10() {}\n\n[L299-]\nfn f299() {}\nfn f300() {}\n";
    for args in [
        &["a.rs", "-r", "1-2", "-r", "10", "-r", "299-"][..],
        &[
            "--range=1-2",
            "--lines",
            "10",
            "a.rs",
            "--range",
            "299-",
            "--raw",
        ],
    ] {
        assert_eq!(
            run(args),
            (Some(0), ranges.into(), String::new()),
            "{args:?}"
        );
    }
    // One range is still the file's own bytes
    assert_eq!(run(&["a.rs", "-r", "10"]).1, "fn f10() {}\n");
    // The last line of a file may end without a newline
    fs::write(dir.join("open"), "a\nb").unwrap();
    assert_eq!(
        run(&["open", "-r", "2", "-r", "1"]).1,
        "[L2-L2]\nb\n\n[L1-L1]\na\n"
    );

    // A range that is not there does not hide the others
    let (code, out, err) = run(&["a.rs", "-r", "900-901", "-r", "5"]);
    assert_eq!(code, Some(1), "{err}");
    assert!(out.ends_with("[L5-L5]\nfn f5() {}\n"), "{out}");
    assert!(err.contains("900"), "{err}");

    let symbols = run(&["a.rs", "-s", "f3,f9"]).1;
    assert!(
        symbols.contains("f3()") && symbols.contains("f9()"),
        "{symbols}"
    );
    assert_eq!(run(&["a.rs", "-s", "f3", "--symbol=f9"]).1, symbols);
    let (_, out, _) = run(&["a.rs", "-s", "f3", "-s", "nothing_like_it"]);
    assert!(out.contains("symbol 'nothing_like_it' not found"), "{out}");

    // Standard input can be read once
    let (code, out, err) = run(&["-", "-r", "1", "-r", "2"]);
    assert_eq!((code, out.as_str()), (Some(2), ""), "{err}");
    assert_ne!(run(&["a.rs", "-r", "1-2", "-s", "f3"]).0, Some(0));
    // A file in memory is a file
    #[cfg(target_os = "linux")]
    {
        let memory = std::path::PathBuf::from(format!("/dev/shm/trm_{}", std::process::id()));
        fs::copy(dir.join("a.rs"), &memory).unwrap();
        let (code, out, _) = run(&[memory.to_str().unwrap(), "-r", "1", "-r", "3"]);
        fs::remove_file(&memory).unwrap();
        assert_eq!(code, Some(0));
        assert_eq!(out, "[L1-L1]\nfn f1() {}\n\n[L3-L3]\nfn f3() {}\n");
    }
    // So can a pipe that looks like a file
    #[cfg(unix)]
    for script in [
        "\"$T\" read <(cat a.rs) -r 1-2 -r 5",
        "cat a.rs | \"$T\" read /dev/stdin -r 1-2 -r 5",
        "\"$T\" read /dev/stdin -r 1-2 -r 5 < a.rs",
        "mkfifo p; cat a.rs > p & \"$T\" read p -r 1-2 -r 5; code=$?; cat p >/dev/null; exit $code",
    ] {
        let out = common::test_command("bash")
            .current_dir(&dir)
            .env("T", trm_bin())
            .args(["-c", script])
            .output()
            .unwrap();
        // Linux opens the file behind it again, from its start
        if cfg!(target_os = "linux") && script.ends_with("< a.rs") {
            let expected = "[L1-L2]\nfn f1() {}\nfn f2() {}\n\n[L5-L5]\nfn f5() {}\n";
            assert_eq!(String::from_utf8_lossy(&out.stdout), expected);
            continue;
        }
        assert_eq!(out.status.code(), Some(1), "{script}: {out:?}");
        assert!(out.stdout.is_empty(), "{script}: {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("read once"),
            "{out:?}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn read_takes_all_as_the_whole_file() {
    let dir = temp_dir("read_all");
    let source: String = (1..=300)
        .map(|i| format!("// n{i}\nfn f{i}() {{}}\n"))
        .collect();
    fs::write(dir.join("a.rs"), &source).unwrap();
    for args in [
        &["read", "a.rs", "--all"][..],
        &["read", "--all", "a.rs"],
        &["read", "--minimal", "--all", "a.rs"],
    ] {
        let out = trm_command().current_dir(&dir).args(args).output().unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), source, "{args:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

/// The lines a filtered read shows of a file, with their numbers.
fn shown_lines(dir: &std::path::Path, name: &str, args: &[&str]) -> Vec<(usize, String)> {
    let mut command = trm_command();
    command.current_dir(dir).args(["read", name, "-L"]);
    let out = command.args(args).output().unwrap();
    let out = String::from_utf8(out.stdout).unwrap();
    out.split('\n')
        .filter_map(|row| {
            let (num, text) = row.split_once('|')?;
            let text = text.strip_prefix(' ').unwrap_or(text);
            Some((num.trim().parse().ok()?, text.to_string()))
        })
        .collect()
}

/// Only comments are cut: `DROP` stands in every line or end of a line that is one, and the
/// rest is shown as the file has it.
fn assert_only_drops_are_cut(cases: &[(&str, &str)]) {
    let dir = temp_dir("only_comments_are_cut");
    for (name, text) in cases {
        fs::write(dir.join(name), text).unwrap();
        for mode in ["--minimal", "--aggressive"] {
            let expected: Vec<(usize, String)> = (1..)
                .zip(text.lines())
                .filter_map(|(num, line)| {
                    let Some((code, _)) = line.split_once("DROP") else {
                        // An aggressive read also leaves out blank lines, of which there
                        // are none here
                        return Some((num, line.to_string()));
                    };
                    let code = code.trim_end().trim_end_matches(['#', '/']);
                    let shown = if mode == "--minimal" { line } else { code };
                    (!code.trim().is_empty()).then(|| (num, shown.trim_end().to_string()))
                })
                .collect();
            assert_eq!(shown_lines(&dir, name, &[mode]), expected, "{name} {mode}");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn shell_strings_in_commands_in_strings_are_read_as_the_shell_does() {
    assert_only_drops_are_cut(&[
        (
            "a.sh",
            "msg=\"$(echo \"it's here\")\" # DROP\necho a\nprintf '\n#include <a.h>\n#include <b.h>\n#include <c.h>\n' > a.c\n# DROP\n",
        ),
        (
            "b.sh",
            "v=\"$(node -e \"\n# text\n# text\n# text\n\")\"\n# DROP\nx=\"$(echo \"a # b\")\" # DROP\ny=\"`echo \"q # r\"`\" # DROP\n",
        ),
        // In `${…}` nothing is a comment, and a quote may be text or not
        (
            "c.sh",
            "line=${line%% #*} # DROP\nw=${s/ # /x}\ne=\"${e%$'\\n'}\" # DROP\nd=\"${d:-'a b'}\" # DROP\nn=\"$(f \"$(g \"${h:-\"i # j\"}\")\")\" # DROP\n",
        ),
        ("d.sh", "# DROP\nx=\"${x:-'}'}\"\n# kept: shells differ\n"),
        ("e.sh", "# DROP\nx=`echo a # b`\n# kept: a comment or not\n"),
        (
            "f.sh",
            "# DROP\nx=\"$(case a in a) echo \"#\";; esac)\"\n# kept\n",
        ),
        // Patterns in zsh, and a comment that opens nothing in bash
        (
            "g.zsh",
            "if [[ -n $a/.zcompdump(#qN.mh+24) ]]; then # kept\n  compinit # DROP\nfi\n[[ $a = (b|c)#d ]]\n# DROP\n",
        ),
        ("h.sh", "f() {(# it's kept\n  g\n)}\n# kept\n"),
        ("i.fish", "echo 'it\\'s # x'\n# kept\n"),
        // How the file is read, but only at its top
        (
            "Dockerfile",
            "# syntax=docker/dockerfile:1\n# escape=`\n# DROP\nFROM a\n# DROP escape=x\n",
        ),
    ]);
}

#[test]
fn hash_signs_in_toml_and_python_strings_are_no_comments() {
    assert_only_drops_are_cut(&[
        (
            "a.toml",
            "a = ['C:\\', '#x'] # DROP\nb = 'C:\\' # DROP\nc = \"\\\"#\" # DROP\n",
        ),
        (
            "a.py",
            "x = f\"{\n  a # kept\n} # items\"\ny = 1  # DROP\nz = f\"\"\"{g(\"\"\"#a\n# b\n\"\"\")}\n# c\n\"\"\"\n# DROP\n",
        ),
    ]);
}

#[test]
fn slashes_in_regexes_and_jsx_text_are_no_comments() {
    assert_only_drops_are_cut(&[
        (
            "a.swift",
            "let a = #/https?://\\S+/#.firstMatch(in: s) // DROP\nlet b = #/\n  a // b\n  \"\n/#\n// DROP\nlet c = !/\\/*\"/ // DROP\nlet d = a / b / c // DROP\nlet e = f(/A.b) + g(/B.c) // DROP\n",
        ),
        (
            "a.js",
            "if (a) b();\nelse /`/.test(s) && c(); // DROP\nconst t = `\n// 1\n// 2\n`;\nd = x > /`/.exec(y); // DROP\nexport default /`/; // DROP\n",
        ),
        (
            "b.jsx",
            "const a = <p>See a // b and c</p>;\nconst u = <p>path /* not a comment */ here</p>;\nconst v = <p>\n  1 // 2 items\n  {items.map((i) => (\n    <b>{i}</b>\n  ))}\n  /* text */\n  <i>a</i>\n  // text\n</p>;\nconst w = 1; // DROP\nf();\n// DROP\nconst x = a < b; // DROP\n",
        ),
    ]);
}

#[test]
fn swift_and_js_regexes_hide_no_declarations() {
    let dir = temp_dir("regex_outline");
    for (name, regex) in [
        ("a.swift", "let trail = /\\/*$/"),
        ("b.swift", "let trail = #/^src/*$/#"),
        ("c.swift", "let trail = /a{/"),
        ("d.js", "const c = x > /`/.exec(y)"),
        ("e.js", "else /`{/.test(y)"),
    ] {
        let word = if name.ends_with("js") {
            "function"
        } else {
            "func"
        };
        let text = format!(
            "{regex}\n{word} alpha() {{\n    run(`a`)\n}}\n/* note */\n{word} beta() {{\n}}\n"
        );
        fs::write(dir.join(name), text).unwrap();
        for (symbol, range) in [("alpha", "[L2-L4]"), ("beta", "[L6-L7]")] {
            let mut command = trm_command();
            command.current_dir(&dir).args(["read", name, "-s", symbol]);
            let out = String::from_utf8(command.output().unwrap().stdout).unwrap();
            assert!(out.starts_with(range), "{name} {symbol}: {out}");
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

/// What a minimal read shows can be searched for in the file, and what it does not show is
/// counted.
#[test]
fn shown_lines_keep_their_white_space_and_all_others_are_counted() {
    let dir = temp_dir("white_space");
    let markdown: String = (0..40).map(|i| format!("Line {i}  \nnext\n\n")).collect();
    let comments = "// a comment of its own\r\n".repeat(3);
    let crlf = format!("fn a() {{}}\r\n{comments}let x = 1;  \r\n\r\n");
    let run = |name: &str, args: &[&str]| {
        let mut command = trm_command();
        command.current_dir(&dir).args(["read", name]).args(args);
        String::from_utf8(command.output().unwrap().stdout).unwrap()
    };
    fs::write(dir.join("a.md"), &markdown).unwrap();
    assert_eq!(run("a.md", &[]), markdown);
    fs::write(dir.join("a.rs"), crlf.repeat(20)).unwrap();
    let notice = |i: usize| format!("… (3 lines omitted: L{}-L{})\n", 6 * i + 2, 6 * i + 4);
    let expected: String = (0..20)
        .map(|i| crlf.replace(&comments, &notice(i)))
        .collect();
    assert_eq!(run("a.rs", &[]), expected);
    // The mark for equal lines ends its line
    fs::write(dir.join("b.log"), "a\r\n".repeat(50) + "b\r\n").unwrap();
    assert_eq!(run("b.log", &["--minimal"]), "a  [×50]\nb\r\n");
    // A command to copy must not take the name for an option
    fs::write(dir.join("-a.rs"), "fn a() {}\n").unwrap();
    let outline = trm_command()
        .current_dir(&dir)
        .args(["read", "--outline", "--", "-a.rs"])
        .output()
        .unwrap();
    let outline = String::from_utf8(outline.stdout).unwrap();
    assert!(outline.contains("`trm read ./-a.rs -r "), "{outline}");

    for (name, text) in [
        ("a.py", "\n\n\nimport a \n# c1\n# c2\n# c3\n  \nx=1\t\n\n\n"),
        ("b.ts", "\n\nf();  \n\n\n\n// c\ng();\n \n\n"),
        ("c.yml", " \n\na: 1  \n# c\n\n"),
        ("d.sql", "\nselect 1;  \n-- c\n\n"),
        ("e.log", "\n\na  \na \na\n\n\n"),
    ] {
        fs::write(dir.join(name), text).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        for mode in ["--minimal", "--aggressive"] {
            for first in 1..=lines.len() {
                let range = format!("{first}-{}", lines.len());
                let args = [mode, "-r", &range];
                let shown = shown_lines(&dir, name, &args);
                for (num, line) in &shown {
                    assert_eq!(line, lines[num - 1], "{name} {args:?} line {num}");
                }
                let out = run(name, &[&args[..], &["-L"]].concat());
                let counted: usize = out
                    .lines()
                    .filter_map(|line| {
                        line.strip_prefix("[trm: short-gap omissions: ")
                            .and_then(|rest| rest.strip_suffix(']'))
                            .or_else(|| {
                                line.trim_start()
                                    .strip_prefix("| … (")
                                    .and_then(|rest| rest.split(' ').next())
                            })
                    })
                    .map(|count| count.parse::<usize>().unwrap())
                    .sum();
                let total = lines.len() - first + 1;
                assert_eq!(shown.len() + counted, total, "{name} {args:?}: {out}");
            }
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_removed_block_comment_still_parts_two_words() {
    let dir = temp_dir("comment_as_space");
    for (name, source, expected) in [
        (
            "a.c",
            "int/**/x = a;\nreturn/* x */0;\nint y = a-/* n */-b;\nf(a /* b */, c);\n",
            "int x = a;\nreturn 0;\nint y = a- -b;\nf(a , c);",
        ),
        (
            "a.sql",
            "select/* a */1;\n/* b */select 2/* c */;\n",
            "select 1;\nselect 2 ;",
        ),
    ] {
        fs::write(dir.join(name), source).unwrap();
        let shown = shown_lines(&dir, name, &["--aggressive"]);
        let shown: Vec<String> = shown.into_iter().map(|(_, text)| text).collect();
        assert_eq!(shown.join("\n"), expected, "{name}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn comments_that_a_compiler_acts_on_are_shown() {
    let dir = temp_dir("directives");
    for (name, source, dropped) in [
        (
            "a.go",
            "//go:build linux\n// +build linux\n// note\npackage a\n// #include <a.h>\n\n/*\n#include <b.h>\n\n\nint add();\n*/\nimport \"C\"\nimport (\n// #include <c.h>\n\"C\"\n)\n//go:embed a.txt\n// note: go\nvar f string\n// note\nvar g = []string{\n// note\n\"C\",\n}\n//export G\n// note\n//line a.y:1\n//extern h",
            &[3, 5, 6, 19, 21, 23, 27][..],
        ),
        (
            "Package.swift",
            "// swift-tools-version: 6.0\n// note\nimport A",
            &[2],
        ),
        ("b.go", "package a\n// #include <a.h>\nimport \"C\";", &[]),
        ("a.ts", "// @ts-ignore\n// note\nf();", &[2]),
    ] {
        fs::write(dir.join(name), source).unwrap();
        for mode in ["--minimal", "--aggressive"] {
            let expected: Vec<(usize, String)> = (1..)
                .zip(source.lines().map(str::to_string))
                .filter(|(num, _)| !dropped.contains(num))
                .collect();
            assert_eq!(shown_lines(&dir, name, &[mode]), expected, "{name} {mode}");
            // A range knows that the comment at its end is C code
            if name == "a.go" {
                let range = shown_lines(&dir, name, &[mode, "-r", "7-9"]);
                assert_eq!(range, expected[3..6], "{mode}");
            }
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reads_say_when_a_file_has_no_outline_and_name_paths_to_copy() {
    let dir = temp_dir("read_hints");
    fs::write(dir.join("a.sh"), "foo() {\n  echo 1\n}\n").unwrap();
    fs::write(dir.join("o p.rs"), "fn a() {}\n").unwrap();
    fs::write(dir.join("-x.rs"), "fn a() {}\n").unwrap();
    let run = |args: &[&str]| {
        let mut command = trm_command();
        let out = command.current_dir(&dir).arg("read").args(args);
        let out = out.output().unwrap();
        (
            out.status.code(),
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    };
    let (code, _, err) = run(&["a.sh", "-s", "foo"]);
    assert_eq!(code, Some(1));
    assert!(err.contains("does not know the declarations"), "{err}");
    assert!(!err.contains("not found"), "{err}");
    assert!(
        run(&["a.sh", "--outline"])
            .1
            .contains("no outline for this kind of file")
    );

    let (_, _, err) = run(&["o p.rs", "-s", "zzz"]);
    assert!(
        err.contains("not found in the outline of 'o p.rs'"),
        "{err}"
    );
    assert!(err.contains("`trm read 'o p.rs' "), "{err}");
    for (args, command) in [
        (
            &["o p.rs", "--outline"][..],
            "`trm read 'o p.rs' -r START-END`",
        ),
        (
            &["--outline", "--", "-x.rs"],
            "`trm read ./-x.rs -r START-END`",
        ),
    ] {
        let out = run(args).1;
        assert!(out.contains(command), "{out}");
    }
    // All that follows `--` is a path
    assert_eq!(run(&["--", "o p.rs"]).1, "fn a() {}\n");
    let both = "==> -x.rs <==\nfn a() {}\n\n==> o p.rs <==\nfn a() {}\n";
    assert_eq!(run(&["--raw", "--", "-x.rs", "o p.rs"]).1, both);
    assert_eq!(run(&["--"]).0, Some(2));
    let _ = fs::remove_dir_all(&dir);
}
