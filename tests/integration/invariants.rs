//! Rules every `trm read` result must follow, whatever the file: ranges and symbols are
//! the file's own bytes, and outline rows point at real, non-overlapping declarations.
//! `--raw` and exit-code parity with the native tools live in `parity.rs`.
//! They need no expected output, so they run over the fixtures, trm's own source, and
//! small samples of inputs that broke outlines before.

use super::*;
use std::path::Path;

struct Row {
    start: usize,
    end: usize,
    depth: usize,
    text: String,
}

fn parse_row(line: &str) -> Option<Row> {
    let (head, text) = line.split_once('|')?;
    let numbers = head.trim().strip_prefix('L')?;
    let (start, end) = match numbers.split_once('-') {
        Some((a, b)) => (a.parse().ok()?, b.parse().ok()?),
        None => {
            let n = numbers.parse().ok()?;
            (n, n)
        }
    };
    let text = text.strip_prefix(' ').unwrap_or(text);
    Some(Row {
        start,
        end,
        depth: text.len() - text.trim_start().len(),
        text: text.trim().trim_end_matches('…').trim_end().to_string(),
    })
}

/// Rows such as `// 6 imports (...)` summarize lines instead of naming one declaration.
fn is_summary(text: &str) -> bool {
    let rest = text
        .strip_prefix("// ")
        .or_else(|| text.strip_prefix("# "))
        .unwrap_or("");
    rest.split_once(' ')
        .is_some_and(|(n, word)| n.parse::<usize>().is_ok() && word.starts_with("import"))
}

fn symbol_name(text: &str) -> Option<&str> {
    const KEYWORDS: [&str; 10] = [
        "fn ",
        "def ",
        "func ",
        "class ",
        "struct ",
        "enum ",
        "trait ",
        "function ",
        "interface ",
        "protocol ",
    ];
    let at = KEYWORDS
        .iter()
        .filter_map(|k| text.find(k).map(|i| i + k.len()))
        .min()?;
    let rest = &text[at..];
    let end = rest
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    (end > 0).then(|| &rest[..end])
}

fn read(path: &Path, args: &[&str]) -> std::process::Output {
    trm_command()
        .arg("read")
        .arg(path)
        .args(args)
        .env("TRM_CONFIG", "/dev/null")
        .output()
        .unwrap()
}

fn check_file(path: &Path, broken: &mut Vec<String>) {
    let bytes = fs::read(path).unwrap();
    let lines: Vec<&[u8]> = bytes.split_inclusive(|&b| b == b'\n').collect();
    let n = lines.len();
    if n == 0 {
        return;
    }
    let name = path.display();
    let slice = |a: usize, b: usize| lines[a - 1..b].concat();

    // 1. A range is exactly those lines of the file
    let mut ranges = vec![(1, 1), (1, n), (n, n)];
    ranges.extend(
        (1..n)
            .step_by(n.div_ceil(5).max(1))
            .map(|a| (a, (a + 6).min(n))),
    );
    for (a, b) in ranges {
        let out = read(path, &["-r", &format!("{a}-{b}")]);
        if !out.status.success() || out.stdout != slice(a, b) {
            broken.push(format!("{name}: -r {a}-{b} is not the file's own bytes"));
        }
    }

    // 2. Outline rows lie inside the file, name a line in their range, do not end on a
    //    line of an outer block, sit inside their parent, and end before the next row at
    //    the same level starts. Data outlines (JSON, YAML) list keys without nesting.
    let data = matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("json" | "yaml" | "yml")
    );
    let indent = |l: usize| {
        let line = String::from_utf8_lossy(lines[l - 1]);
        (line.trim().is_empty(), line.len() - line.trim_start().len())
    };
    let out = read(path, &["--outline"]);
    if !out.status.success() {
        broken.push(format!("{name}: --outline failed"));
        return;
    }
    let rows: Vec<Row> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(parse_row)
        .collect();
    // Nothing is left out silently
    for (l, line) in (1..).zip(&lines) {
        if String::from_utf8_lossy(line).contains(char::is_alphanumeric)
            && !rows.iter().any(|row| row.start <= l && l <= row.end)
        {
            broken.push(format!("{name}: line {l} is in no outline row"));
        }
    }
    for (i, row) in rows.iter().enumerate() {
        let at = format!("{name}: L{}-{} `{}`", row.start, row.end, row.text);
        if row.start == 0 || row.start > row.end || row.end > n {
            broken.push(format!("{at} lies outside lines 1-{n}"));
            continue;
        }
        if is_summary(&row.text) {
            continue;
        }
        // A trailing blank line is harmless; a closing line of an outer block is not
        let last = (row.start..=row.end).rev().find(|&l| !indent(l).0);
        if let Some(last) = last
            && indent(last).1 < indent(row.start).1
        {
            broken.push(format!("{at} ends on line {last} of an outer block"));
        }
        {
            // YAML rows show a dotted path; its last part is the key on the first line
            let key: String = match row.text.rsplit_once('.') {
                Some((_, last)) if path.extension().is_some_and(|e| e == "yaml") => {
                    format!("{last}:")
                }
                _ => row.text.chars().take(16).collect(),
            };
            let found = (row.start..=row.end).any(|l| {
                String::from_utf8_lossy(lines[l - 1])
                    .trim_start()
                    .starts_with(&key)
            });
            if !found {
                broken.push(format!("{at} names no line in its range"));
            }
        }
        for earlier in rows[..i].iter().rev().filter(|_| !data) {
            if is_summary(&earlier.text) {
                continue;
            }
            if earlier.depth < row.depth {
                if row.start < earlier.start || row.end > earlier.end {
                    broken.push(format!(
                        "{at} is outside its parent L{}-{}",
                        earlier.start, earlier.end
                    ));
                }
                break;
            }
            if earlier.depth == row.depth {
                if earlier.end >= row.start {
                    broken.push(format!(
                        "{at} overlaps the row before it, L{}-{} `{}`",
                        earlier.start, earlier.end, earlier.text
                    ));
                }
                break;
            }
        }
    }

    // 3. Every block `-s` prints is the file's own lines, and one block is the outline
    //    row's range. Blocks are lines, so a file's missing final newline is added.
    for row in &rows {
        let Some(symbol) = symbol_name(&row.text) else {
            continue;
        };
        if row.start == 0 || row.start > row.end || row.end > n {
            continue;
        }
        let out = read(path, &["-s", symbol]);
        let text = String::from_utf8_lossy(&out.stdout);
        // Its last line can name others that declare the symbol: they hold it, and are not shown
        let note = format!("[trm: '{symbol}' is also declared on line");
        let (text, elsewhere) = match text.rfind(&note) {
            Some(at) if at > 0 && text[at..].trim_end().find('\n').is_none() => text.split_at(at),
            _ => (&*text, ""),
        };
        let blocks = symbol_blocks(text);
        let numbers = elsewhere.get(note.len()..).unwrap_or_default();
        let numbers = numbers.trim_start_matches('s').split(['(', ']']).next();
        for number in numbers.unwrap_or_default().split(',').map(str::trim) {
            let Ok(line) = number.parse::<usize>() else {
                assert!(elsewhere.is_empty(), "{elsewhere}");
                continue;
            };
            let shown = blocks.iter().any(|&(a, b, _)| a <= line && line <= b);
            let held = line <= n && String::from_utf8_lossy(&slice(line, line)).contains(symbol);
            if shown || !held {
                broken.push(format!("{name}: -s {symbol} names line {line} wrongly"));
            }
        }
        for &(a, b, body) in &blocks {
            let mut want = if a >= 1 && a <= b && b <= n {
                slice(a, b)
            } else {
                Vec::new()
            };
            if !want.ends_with(b"\n") {
                want.push(b'\n');
            }
            if body.as_bytes() != want {
                broken.push(format!(
                    "{name}: -s {symbol} block L{a}-{b} is not the file's lines"
                ));
            }
        }
        if !blocks
            .iter()
            .any(|&(a, b, _)| (a, b) == (row.start, row.end))
        {
            broken.push(format!(
                "{name}: -s {symbol} has no block for its outline range L{}-{}",
                row.start, row.end
            ));
        }
    }
}

/// `[La-Lb]` blocks of `-s` output with their bodies; blocks are separated by a blank line.
fn symbol_blocks(text: &str) -> Vec<(usize, usize, &str)> {
    let mut heads = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        if let Some(range) = line
            .trim_end()
            .strip_prefix("[L")
            .and_then(|r| r.strip_suffix(']'))
            && let Some((a, b)) = range.split_once("-L")
            && let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>())
        {
            heads.push((a, b, at, at + line.len()));
        }
        at += line.len();
    }
    heads
        .iter()
        .enumerate()
        .map(|(i, &(a, b, _, body))| {
            let end = heads.get(i + 1).map_or(text.len(), |next| next.2 - 1);
            (a, b, &text[body..end.max(body)])
        })
        .collect()
}

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            if path.file_name() != Some("expected".as_ref()) {
                files_under(&path, out);
            }
        } else {
            out.push(path);
        }
    }
}

/// Inputs that once gave wrong ranges or cut lines
const SAMPLES: &[(&str, &str)] = &[
    (
        "quotes.js",
        "const url = 'https://example.com//path'\nfunction first () {\n  const s = '} {'\n  return s\n}\n\nfunction second () {\n  return 2\n}\n",
    ),
    (
        "package.json",
        "{\n  \"name\": \"x\",\n  \"scripts\": {\n    \"build\": \"tsc\",\n    \"test\": \"jest\"\n  },\n  \"dependencies\": {\n    \"a\": \"1\"\n  }\n}\n",
    ),
    (
        "signature.py",
        "def first(\n    a: int,\n    b: int,\n) -> int:\n    return a + b\n\n\ndef second():\n    return 2\n",
    ),
    (
        "strings.rs",
        "fn first() -> &'static str { // a comment\n    r#\"{ \"}\"#\n}\n\nfn second() {\n    let s = \"{\n}\";\n}\n\ntrait Shape {\n    fn area(&self) -> f64;\n    fn name(&self) -> String {\n        String::new()\n    }\n}\n\n#[derive(Clone)]\npub struct Ledger(Vec<u8>);\n\nstruct Task {\n    id: i64,\n}\n",
    ),
    ("no_newline.rs", "fn only() {\n    1;\n}"),
    (
        "extern.rs",
        "fn before() {\n    1;\n}\n\nunsafe extern \"C\" {\n    fn geteuid() -> u32;\n}\n\npub extern \"C\" fn exported() -> i32 {\n    0\n}\n",
    ),
    (
        "crlf.py",
        "def first():\r\n    return 1\r\n\r\ndef second():\r\n    return 2\r\n",
    ),
];

#[test]
fn read_ranges_symbols_and_outlines_follow_the_file() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    files_under(&root.join("tests/fixtures"), &mut files);
    files_under(&root.join("src"), &mut files);
    let samples = temp_dir("invariants");
    for (file, body) in SAMPLES {
        let path = samples.join(file);
        fs::write(&path, body).unwrap();
        files.push(path);
    }
    files.sort();

    let mut broken = Vec::new();
    for file in &files {
        check_file(file, &mut broken);
    }
    let _ = fs::remove_dir_all(&samples);
    assert!(
        broken.is_empty(),
        "{} broken rules:\n{}",
        broken.len(),
        broken.join("\n")
    );
}
