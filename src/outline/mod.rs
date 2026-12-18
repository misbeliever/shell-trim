mod brace;
mod data;
mod python;

use crate::lang::Language;

/// Produces a compact structural outline of a file with exact 1-based line ranges.
pub fn extract_outline(lines: &[&str], lang: Language) -> Vec<String> {
    match lang {
        Language::Python => python::outline_python(lines),
        Language::Markdown => data::outline_markdown(lines),
        Language::Json => data::outline_json(lines),
        Language::Yaml => data::outline_yaml(lines),
        Language::Swift
        | Language::TypeScript
        | Language::JavaScript
        | Language::Rust
        | Language::Go
        | Language::CLike => brace::outline_brace_lang(lines, lang),
        _ => Vec::new(),
    }
}

/// Find 1-based inclusive `(start, end)` line ranges for declarations matching `symbol`.
/// Prefers exact identifier matches; falls back to case-insensitive substring matches.
pub fn find_symbol_ranges(lines: &[&str], lang: Language, symbol: &str) -> Vec<(usize, usize)> {
    if lang == Language::Yaml {
        let entries = data::yaml_entries(lines);
        let exact = find_yaml_path_in_entries(&entries, symbol);
        if !exact.is_empty() {
            return exact;
        }
        let query = symbol.to_lowercase();
        let fuzzy: Vec<_> = entries
            .iter()
            .filter(|entry| {
                let key = if entry.parent.is_some() {
                    &entry.path
                } else {
                    &entry.key
                };
                key.to_lowercase().contains(&query)
            })
            .map(|entry| (entry.start, entry.end))
            .collect();
        return fuzzy;
    }
    let entries = extract_outline(lines, lang);
    let mut exact = Vec::new();
    let mut fuzzy = Vec::new();
    let sym_lower = symbol.to_lowercase();

    for entry in entries {
        let Some((range_part, decl)) = entry.split_once('|') else {
            continue;
        };
        let decl_trimmed = decl.trim();
        if decl_trimmed.starts_with("//")
            || decl_trimmed.starts_with('#') && lang != Language::Markdown
        {
            continue;
        }
        let Some((start, end)) = parse_outline_range(range_part.trim()) else {
            continue;
        };
        let key = match lang {
            Language::Json => decl_trimmed
                .strip_prefix('"')
                .and_then(|s| s.split_once("\":"))
                .map(|(key, _)| key),
            Language::Yaml => decl_trimmed.split_once(':').map(|(key, _)| key.trim()),
            _ => None,
        };
        if key.map_or_else(|| has_word_match(decl_trimmed, symbol), |key| key == symbol) {
            exact.push((start, end));
        } else if key
            .unwrap_or(decl_trimmed)
            .to_lowercase()
            .contains(&sym_lower)
        {
            fuzzy.push((start, end));
        }
    }

    if !exact.is_empty() { exact } else { fuzzy }
}

/// Find exact YAML paths without fuzzy matching or comma splitting.
pub fn find_yaml_path_ranges(lines: &[&str], path: &str) -> Vec<(usize, usize)> {
    find_yaml_path_in_entries(&data::yaml_entries(lines), path)
}

fn find_yaml_path_in_entries(entries: &[data::YamlEntry], path: &str) -> Vec<(usize, usize)> {
    let exact_roots: Vec<_> = entries
        .iter()
        .filter(|entry| entry.parent.is_none() && (entry.raw_key == path || entry.key == path))
        .map(|entry| (entry.start, entry.end))
        .collect();
    if !exact_roots.is_empty() {
        return exact_roots;
    }
    entries
        .iter()
        .filter(|entry| entry.parent.is_some() && entry.path == path)
        .map(|entry| (entry.start, entry.end))
        .collect()
}

/// Suggest up to `max_results` closest outline declarations when `-s <symbol>` misses,
/// formatted as `[Lstart-Lend] <decl>` so agents can jump directly instead of reading raw.
pub fn suggest_symbols(
    lines: &[&str],
    lang: Language,
    symbol: &str,
    max_results: usize,
) -> Vec<String> {
    let entries = if lang == Language::Yaml {
        data::yaml_entries(lines)
            .into_iter()
            .map(|entry| {
                let label = if entry.parent.is_some() {
                    entry.path
                } else {
                    entry.raw_key
                };
                format!("{:>11}| {label}", data::yaml_range(entry.start, entry.end))
            })
            .collect()
    } else {
        extract_outline(lines, lang)
    };
    let q_lower = symbol.to_lowercase();
    let q_words = split_ident_words(symbol);
    let mut scored: Vec<(usize, String)> = Vec::new();

    for entry in entries {
        let Some((range_part, decl)) = entry.split_once('|') else {
            continue;
        };
        let decl_trimmed = decl.trim();
        if decl_trimmed.starts_with("//")
            || (decl_trimmed.starts_with('#') && lang != Language::Markdown)
        {
            continue;
        }
        let Some((start, end)) = parse_outline_range(range_part.trim()) else {
            continue;
        };

        let d_lower = decl_trimmed.to_lowercase();
        let d_words = split_ident_words(decl_trimmed);

        // Score higher for shared camelCase/snake_case words, prefix matches, and low edit distance
        let mut score: usize = 0;
        for qw in &q_words {
            if d_words.iter().any(|dw| dw == qw) {
                score += 40;
            } else if d_words
                .iter()
                .any(|dw| dw.starts_with(qw) || qw.starts_with(dw))
            {
                score += 20;
            } else if d_lower.contains(qw.as_str()) {
                score += 10;
            }
        }
        // Check best identifier word edit distance
        let best_dist = d_words
            .iter()
            .map(|dw| levenshtein(&q_lower, dw))
            .min()
            .unwrap_or(usize::MAX);
        if best_dist <= 3 {
            score += (4 - best_dist) * 15;
        }
        // Also compare whole compact identifier (removing underscores)
        let q_compact: String = q_lower.chars().filter(|c| c.is_alphanumeric()).collect();
        if !q_compact.is_empty() {
            for tok in decl_trimmed.split(|c: char| !c.is_alphanumeric() && c != '_') {
                let t_compact: String = tok
                    .to_lowercase()
                    .chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect();
                if t_compact.len() >= 2 {
                    let d = levenshtein(&q_compact, &t_compact);
                    let max_len = q_compact.len().max(t_compact.len());
                    if d * 2 <= max_len {
                        score += (max_len.saturating_sub(d)) * 6;
                    }
                }
            }
        }

        if score > 0 {
            scored.push((score, format!("[L{start}-L{end}] {decl_trimmed}")));
        }
    }

    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    scored
        .into_iter()
        .take(max_results)
        .map(|(_, s)| s)
        .collect()
}

fn split_ident_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for ch in s.chars() {
        if !ch.is_alphanumeric() {
            if cur.len() >= 2 {
                words.push(cur.to_lowercase());
            }
            cur.clear();
            prev_lower = false;
            continue;
        }
        if ch.is_uppercase() && prev_lower && !cur.is_empty() {
            if cur.len() >= 2 {
                words.push(cur.to_lowercase());
            }
            cur.clear();
        }
        prev_lower = ch.is_lowercase();
        cur.push(ch);
    }
    if cur.len() >= 2 {
        words.push(cur.to_lowercase());
    }
    words
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0usize; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

/// Find the tightest enclosing declaration `(start, end)` (1-based inclusive) containing `line_1based`,
/// bounded to `max_span` lines so it returns a function/method rather than a giant enclosing class.
pub fn enclosing_block(
    lines: &[&str],
    lang: Language,
    line_1based: usize,
    max_span: usize,
) -> Option<(usize, usize)> {
    let entries = extract_outline(lines, lang);
    let mut best: Option<(usize, usize)> = None;
    let mut best_span = usize::MAX;

    for entry in entries {
        let Some((range_part, decl)) = entry.split_once('|') else {
            continue;
        };
        let decl_trimmed = decl.trim();
        if decl_trimmed.starts_with("//") {
            continue;
        }
        let Some((start, end)) = parse_outline_range(range_part.trim()) else {
            continue;
        };
        if start <= line_1based && line_1based <= end {
            let span = end.saturating_sub(start) + 1;
            if span <= max_span && span < best_span {
                best = Some((start, end));
                best_span = span;
            }
        }
    }
    best
}

fn parse_outline_range(s: &str) -> Option<(usize, usize)> {
    let rest = s.strip_prefix('L')?;
    if let Some((a, b)) = rest.split_once('-') {
        Some((a.parse().ok()?, b.parse().ok()?))
    } else {
        let n: usize = rest.parse().ok()?;
        Some((n, n))
    }
}

fn has_word_match(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = haystack.as_bytes();
    let mut pos = 0;
    while let Some(idx) = haystack[pos..].find(needle) {
        let start = pos + idx;
        let end = start + needle.len();
        let left_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        pos = start + haystack[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub(super) fn compact_signature(line: &str) -> String {
    let trimmed = line.trim();
    let clean = trimmed.trim_end_matches('{').trim_end();
    if clean.len() > 110 {
        let mut end = 107;
        while end > 0 && !clean.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}…", &clean[..end])
    } else {
        clean.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_outline_ignores_braces_in_strings_and_comments() {
        let lines = [
            "use std::io;",
            "use std::fs;",
            "",
            "pub(crate) async fn tricky<'a>(x: &'a str) {",
            "    let s = \"}}} not closing\";",
            "    // } also not closing",
            "    let c = '}';",
            "    println!(\"{s} {c} {x}\");",
            "}",
            "",
            "pub struct Holder<T>(T);",
        ];
        let out = extract_outline(&lines, Language::Rust);
        let joined = out.join("\n");
        assert!(joined.contains("L1-2| // 2 imports"), "got: {joined}");
        assert!(
            joined.contains("L4-9| pub(crate) async fn tricky"),
            "got: {joined}"
        );
        assert!(
            joined.contains("L11| pub struct Holder<T>(T);"),
            "got: {joined}"
        );
    }

    #[test]
    fn rust_import_preview_summarizes_grouped_imports_by_prefix() {
        let single_line = [
            "use std::collections::{BTreeMap, HashMap};",
            "use std::env;",
            "fn main() {",
            "}",
        ];
        let single_out = extract_outline(&single_line, Language::Rust).join("\n");
        assert!(
            single_out.contains("L1-2| // 2 imports (std::collections, std::env)"),
            "got: {single_out}"
        );
        assert!(!single_out.contains(",,"), "got: {single_out}");

        let multiline = [
            "use std::collections::{",
            "    BTreeMap,",
            "    HashMap,",
            "};",
            "use std::env;",
            "fn main() {",
            "}",
        ];
        let multiline_out = extract_outline(&multiline, Language::Rust).join("\n");
        assert!(
            multiline_out.contains("L1-5| // 2 imports (std::collections, std::env)"),
            "got: {multiline_out}"
        );
    }

    #[test]
    fn swift_protocol_requirements_and_class_func() {
        let lines = [
            "protocol Worker {",
            "    func run() async throws",
            "    func stop()",
            "}",
            "final class Impl: Worker {",
            "    class func make() -> Impl {",
            "        Impl()",
            "    }",
            "    var body: some View {",
            "        Text(\"hi\")",
            "    }",
            "}",
        ];
        let out = extract_outline(&lines, Language::Swift);
        let joined = out.join("\n");
        assert!(joined.contains("L1-4| protocol Worker"), "got: {joined}");
        assert!(
            joined.contains("L2|   func run() async throws"),
            "got: {joined}"
        );
        assert!(joined.contains("L3|   func stop()"), "got: {joined}");
        assert!(
            joined.contains("L5-12| final class Impl: Worker"),
            "got: {joined}"
        );
        assert!(
            joined.contains("L6-8|   class func make() -> Impl"),
            "got: {joined}"
        );
        assert!(
            joined.contains("L9-11|   var body: some View"),
            "got: {joined}"
        );
    }

    #[test]
    fn ts_go_markdown_and_yaml_outlines() {
        let ts = [
            "import { a } from \"pkg-a\";",
            "export class Api {",
            "  async fetch(id: string): Promise<void> {",
            "    return;",
            "  }",
            "}",
            "export const helper = () => {",
            "  return 1;",
            "};",
        ];
        let ts_out = extract_outline(&ts, Language::TypeScript).join("\n");
        assert!(ts_out.contains("// 1 imports (pkg-a)"), "got: {ts_out}");
        assert!(ts_out.contains("L2-6| export class Api"), "got: {ts_out}");
        assert!(
            ts_out.contains("L3-5|   async fetch(id: string): Promise<void>"),
            "got: {ts_out}"
        );
        assert!(
            ts_out.contains("L7-9| export const helper = () =>"),
            "got: {ts_out}"
        );

        let go = [
            "package main",
            "import (",
            "    \"fmt\"",
            "    \"os\"",
            ")",
            "type Server struct {",
            "    port int",
            "}",
            "func (s *Server) Start() {",
            "    fmt.Println(os.Args)",
            "}",
        ];
        let go_out = extract_outline(&go, Language::Go).join("\n");
        assert!(go_out.contains("L2-5| // 2 imports"), "got: {go_out}");
        assert!(go_out.contains("L6-8| type Server struct"), "got: {go_out}");
        assert!(
            go_out.contains("L9-11| func (s *Server) Start()"),
            "got: {go_out}"
        );

        let md = [
            "# Title",
            "```bash",
            "# not a heading",
            "```",
            "## Section",
            "body",
        ];
        let md_out = extract_outline(&md, Language::Markdown).join("\n");
        assert!(md_out.contains("L1-6| # Title"), "got: {md_out}");
        assert!(md_out.contains("L5-6| ## Section"), "got: {md_out}");
        assert!(!md_out.contains("not a heading"), "got: {md_out}");

        let yaml = [
            "---",
            "# comment",
            "name: demo",
            "jobs:",
            "  build:",
            "    runs-on: macos",
            "env: prod",
        ];
        let yaml_out = extract_outline(&yaml, Language::Yaml).join("\n");
        assert!(yaml_out.contains("L3| name: demo"), "got: {yaml_out}");
        assert!(yaml_out.contains("L4-6| jobs:"), "got: {yaml_out}");
        assert!(yaml_out.contains("L7| env: prod"), "got: {yaml_out}");
    }

    #[test]
    fn python_unrelated_multiline_call_not_attached_to_def() {
        let lines = [
            "register(",
            "    \"alpha\",",
            ")",
            "def handler():",
            "    return 1",
        ];
        let out = extract_outline(&lines, Language::Python).join("\n");
        assert!(out.contains("L4-5| def handler():"), "got: {out}");
    }

    #[test]
    fn symbol_lookup_prefers_exact_word_and_enclosing_block_picks_tightest() {
        let lines = [
            "struct Store {",
            "    fn run(&self) {",
            "        let x = 1;",
            "    }",
            "    fn run_all(&self) {",
            "        self.run();",
            "    }",
            "}",
        ];
        assert_eq!(
            find_symbol_ranges(&lines, Language::Rust, "run"),
            vec![(2, 4)]
        );
        assert_eq!(enclosing_block(&lines, Language::Rust, 3, 60), Some((2, 4)));
        let sugg = suggest_symbols(&lines, Language::Rust, "runAll", 2);
        assert!(sugg.iter().any(|s| s.contains("run_all")), "got: {sugg:?}");
    }

    #[test]
    fn yaml_commented_document_markers_end_parent_and_child_ranges() {
        for marker in ["---  # next document", "...\t# end of document"] {
            let lines = [
                "jobs:",
                "  build:",
                "    run: test",
                marker,
                "---",
                "other: value",
            ];
            assert_eq!(
                find_symbol_ranges(&lines, Language::Yaml, "jobs"),
                vec![(1, 3)]
            );
            assert_eq!(
                find_symbol_ranges(&lines, Language::Yaml, "jobs.build"),
                vec![(2, 3)]
            );
        }
    }

    #[test]
    fn yaml_nested_symbols_cover_mapping_blocks_without_scanning_scalars() {
        let lines = [
            "jobs:",
            "  \"build-app\":",
            "    runs-on: ubuntu-latest",
            "    steps:",
            "      - run: |",
            "          fake-key: this is shell text",
            "          another-fake: also shell text",
            "  test:",
            "    steps:",
            "      - run: cargo test",
            "  deploy:",
            "    strategy:",
            "      matrix:",
            "        include:",
            "          - os: linux",
            "            target: x86_64",
            "          - os: macos",
            "            target: arm64",
            "    steps:",
            "      - run: echo deploy",
            "    timeout-minutes: 15",
            "---",
            "services:",
            "  db:",
            "    image: postgres:16",
        ];
        assert_eq!(
            find_symbol_ranges(&lines, Language::Yaml, "jobs.build-app"),
            vec![(2, 7)]
        );
        assert_eq!(
            find_symbol_ranges(&lines, Language::Yaml, "jobs.test"),
            vec![(8, 10)]
        );
        assert_eq!(
            find_symbol_ranges(&lines, Language::Yaml, "services.db"),
            vec![(24, 25)]
        );
        let outline = extract_outline(&lines, Language::Yaml).join("\n");
        assert!(outline.contains("L2-7|   jobs.build-app"), "{outline}");
        assert!(!outline.contains("fake-key"), "{outline}");
        assert!(!outline.contains("another-fake"), "{outline}");
    }

    #[test]
    fn yaml_nested_lookup_handles_four_space_indentation_and_literal_dots() {
        let indented = [
            "jobs:",
            "    build:",
            "      name: nested",
            "services:",
            "    build:",
            "      image: worker",
        ];
        assert_eq!(
            find_symbol_ranges(&indented, Language::Yaml, "jobs.build"),
            vec![(2, 3)]
        );
        assert_eq!(
            find_symbol_ranges(&indented, Language::Yaml, "services.build"),
            vec![(5, 6)]
        );

        let ambiguous = [
            "jobs:",
            "  build:",
            "    command: nested",
            "jobs.build:",
            "  command: literal",
        ];
        let outline = extract_outline(&ambiguous, Language::Yaml).join("\n");
        assert!(!outline.contains("jobs.build\n"), "{outline}");
        assert_eq!(
            find_symbol_ranges(&ambiguous, Language::Yaml, "jobs.build"),
            vec![(4, 5)]
        );
    }

    #[test]
    fn yaml_hidden_children_remain_jumpable_and_suggestable() {
        let mut owned = vec!["jobs:".to_string()];
        for index in 0..10 {
            owned.push(format!("  job{index}:"));
            owned.push(format!("    name: job {index}"));
        }
        let lines: Vec<_> = owned.iter().map(String::as_str).collect();
        let outline = extract_outline(&lines, Language::Yaml).join("\n");
        assert!(outline.contains("jobs.job7"), "{outline}");
        assert!(!outline.contains("jobs.job8"), "{outline}");
        assert_eq!(
            find_symbol_ranges(&lines, Language::Yaml, "jobs.job9"),
            vec![(20, 21)]
        );
        assert!(
            suggest_symbols(&lines, Language::Yaml, "jobs.jbo9", 3)
                .iter()
                .any(|suggestion| suggestion.contains("jobs.job9"))
        );
    }

    #[test]
    fn yaml_anchored_and_tagged_block_scalars_hide_scalar_text() {
        let lines = [
            "jobs: &shared |",
            "  fake: this is scalar text",
            "  body text",
            "script: !!str >-",
            "  tagged-fake: also scalar text",
            "  second text",
            "following:",
            "  enabled: true",
        ];
        assert_eq!(
            find_symbol_ranges(&lines, Language::Yaml, "jobs"),
            vec![(1, 3)]
        );
        assert!(find_symbol_ranges(&lines, Language::Yaml, "jobs.fake").is_empty());
        assert_eq!(
            find_symbol_ranges(&lines, Language::Yaml, "script"),
            vec![(4, 6)]
        );
        assert!(find_symbol_ranges(&lines, Language::Yaml, "script.tagged-fake").is_empty());
        assert_eq!(
            find_symbol_ranges(&lines, Language::Yaml, "following"),
            vec![(7, 8)]
        );
        let outline = extract_outline(&lines, Language::Yaml).join("\n");
        assert!(!outline.contains("jobs.fake"), "{outline}");
        assert!(!outline.contains("script.tagged-fake"), "{outline}");
    }

    #[test]
    fn yaml_plain_apostrophes_and_quoted_colons_keep_child_ranges() {
        let mut lines = vec![
            "services:",
            "  owner's-db:",
            "    image: postgres",
            "  \"host: port\":",
            "    image: redis",
        ];
        lines.extend(["  # padding"; 16]);
        assert_eq!(
            find_symbol_ranges(&lines, Language::Yaml, "services.owner's-db"),
            vec![(2, 3)]
        );
        assert_eq!(
            find_symbol_ranges(&lines, Language::Yaml, "services.host: port"),
            vec![(4, 21)]
        );
        let outline = extract_outline(&lines, Language::Yaml).join("\n");
        assert!(outline.contains("services.owner's-db"), "{outline}");
        assert!(!outline.contains("services.image"), "{outline}");
    }

    #[test]
    fn yaml_multiline_strings_do_not_advertise_child_keys() {
        let mut lines = vec![
            "services: \"opening",
            "  fake: part of the string",
            "  closing\"",
        ];
        lines.extend(["  # padding"; 17]);
        lines.extend(["jobs: &shared # build jobs", "  build:", "    run: test"]);
        assert_eq!(
            find_symbol_ranges(&lines, Language::Yaml, "services"),
            vec![(1, 20)]
        );
        assert!(find_symbol_ranges(&lines, Language::Yaml, "services.fake").is_empty());
        assert!(
            !extract_outline(&lines, Language::Yaml)
                .iter()
                .any(|line| line.contains("services.fake"))
        );
        assert_eq!(
            find_symbol_ranges(&lines, Language::Yaml, "jobs.build"),
            vec![(22, 23)]
        );
    }

    #[test]
    fn yaml_flow_collections_keep_parent_ranges_without_child_paths() {
        for (opening, closing) in [("{", "}"), ("[", "]")] {
            let header = format!("services: &shared {opening}");
            let mut lines = vec![header.as_str(), "  api: {image: redis}"];
            lines.extend(["  # padding"; 17]);
            lines.extend([closing, "other: value"]);
            assert_eq!(
                find_symbol_ranges(&lines, Language::Yaml, "services"),
                vec![(1, 20)]
            );
            assert!(find_symbol_ranges(&lines, Language::Yaml, "services.api").is_empty());
            let outline = extract_outline(&lines, Language::Yaml).join("\n");
            assert!(!outline.contains("services.api"), "{outline}");
            assert_eq!(
                find_symbol_ranges(&lines, Language::Yaml, "other"),
                vec![(21, 21)]
            );
        }
    }

    #[test]
    fn yaml_unaddressable_sibling_still_closes_previous_child_range() {
        let mut owned = vec![
            "root:".to_string(),
            "  valid:".to_string(),
            "    enabled: true".to_string(),
            "  \"literal.key\":".to_string(),
            "    value: |".to_string(),
        ];
        owned.extend((0..20).map(|idx| format!("      fake{idx}: scalar text")));
        let lines: Vec<_> = owned.iter().map(String::as_str).collect();
        let outline = extract_outline(&lines, Language::Yaml).join("\n");
        assert!(outline.contains("L2-3|   root.valid"), "{outline}");
        assert!(!outline.contains("root.literal.key"), "{outline}");
        assert_eq!(
            find_symbol_ranges(&lines, Language::Yaml, "root.valid"),
            vec![(2, 3)]
        );
    }

    #[test]
    fn ts_and_rust_decorators_and_attributes_are_included() {
        let ts = [
            "@Component({",
            "  selector: 'app-foo',",
            "})",
            "export class Foo {",
            "  @Log()",
            "  run() {",
            "    return 1;",
            "  }",
            "}",
        ];
        let ts_out = extract_outline(&ts, Language::TypeScript).join("\n");
        assert!(ts_out.contains("L1-9| export class Foo"), "got: {ts_out}");
        assert!(ts_out.contains("L5-8|   run()"), "got: {ts_out}");
        assert_eq!(
            find_symbol_ranges(&ts, Language::TypeScript, "Foo"),
            vec![(1, 9)]
        );

        let rs = [
            "#[derive(",
            "    Debug,",
            "    Clone,",
            ")]",
            "pub struct Item {",
            "    id: u64,",
            "}",
        ];
        let rs_out = extract_outline(&rs, Language::Rust).join("\n");
        assert!(rs_out.contains("L1-7| pub struct Item"), "got: {rs_out}");
    }

    #[test]
    fn symbol_search_steps_over_non_ascii_after_a_rejected_match() {
        assert!(!has_word_match("fn foo_α() {}", "α"));
        assert!(has_word_match("fn foo_α() {} fn α() {}", "α"));
        assert!(!has_word_match("# aé", "é"));
        // Falls back to a substring match; what matters is that it returns
        assert_eq!(
            find_symbol_ranges(&["fn foo_α() {}"], Language::Rust, "α"),
            vec![(1, 1)]
        );
    }

    #[test]
    fn js_single_quoted_brace_does_not_shift_depth() {
        let js = [
            "export function a() {",
            "  const msg = 'hello } world';",
            "  return msg;",
            "}",
            "export function b() {",
            "  return 2;",
            "}",
        ];
        assert_eq!(
            find_symbol_ranges(&js, Language::JavaScript, "a"),
            vec![(1, 4)]
        );
        assert_eq!(
            find_symbol_ranges(&js, Language::JavaScript, "b"),
            vec![(5, 7)]
        );
    }

    #[test]
    fn declaration_ending_in_semicolon_keeps_the_next_block() {
        let rs = [
            "pub trait Step {",
            "    fn step(&self);",
            "    fn run(&self) {",
            "        self.step();",
            "    }",
            "}",
        ];
        let out = extract_outline(&rs, Language::Rust).join("\n");
        assert!(out.contains("L2|   fn step(&self);"), "got: {out}");
        assert!(out.contains("L3-5|   fn run(&self)"), "got: {out}");
        assert_eq!(find_symbol_ranges(&rs, Language::Rust, "run"), vec![(3, 5)]);

        // A lifetime before a trailing comment is not a quote
        let rs = [
            "pub trait Named {",
            "    fn name(&self) -> &'static str; // static name",
            "    fn run(&self) {",
            "        self.name();",
            "    }",
            "}",
        ];
        assert_eq!(
            find_symbol_ranges(&rs, Language::Rust, "name"),
            vec![(2, 2)]
        );
        assert_eq!(find_symbol_ranges(&rs, Language::Rust, "run"), vec![(3, 5)]);
    }

    #[test]
    fn rust_raw_and_multi_line_strings_keep_brace_depth() {
        let rs = [
            r#"fn a() { let _ = r"\"; }"#,
            "fn tpl() -> &'static str {",
            r###"    r#""###,
            "}",
            r###""#"###,
            "}",
            "fn msg() -> &'static str {",
            "    \"line one",
            "    } still text\"",
            "}",
            r#"fn bytes() { let _ = br"{"; let _ = cr"}"; let var = 1; }"#,
            "fn after() {",
            "}",
        ];
        for (symbol, range) in [
            ("a", (1, 1)),
            ("tpl", (2, 6)),
            ("msg", (7, 10)),
            ("bytes", (11, 11)),
            ("after", (12, 13)),
        ] {
            assert_eq!(
                find_symbol_ranges(&rs, Language::Rust, symbol),
                vec![range],
                "{symbol}"
            );
        }
    }

    #[test]
    fn multi_line_python_signature_keeps_its_body() {
        let py = [
            "def fetch(",
            "    url: str,",
            ") -> bytes:",
            "    return b\"\"",
            "",
            "class Client:",
            "    def get(",
            "        self,",
            "    ) -> None:",
            "        pass",
        ];
        assert_eq!(
            find_symbol_ranges(&py, Language::Python, "fetch"),
            vec![(1, 4)]
        );
        assert_eq!(
            find_symbol_ranges(&py, Language::Python, "get"),
            vec![(7, 10)]
        );
        assert_eq!(
            find_symbol_ranges(&py, Language::Python, "Client"),
            vec![(6, 10)]
        );
    }

    #[test]
    fn two_space_json_key_covers_its_nested_block() {
        let json = [
            "{",
            "  \"name\": \"pkg\",",
            "  \"scripts\": {",
            "    \"build\": \"tsc\",",
            "    \"test\": \"vitest\"",
            "  },",
            "  \"license\": \"MIT\"",
            "}",
        ];
        let out = extract_outline(&json, Language::Json).join("\n");
        assert!(out.contains("L3-6| \"scripts\""), "got: {out}");
        assert!(out.contains("L4| \"build\""), "got: {out}");
        assert!(
            out.contains("L5-6| \"test\"") || out.contains("L5| \"test\""),
            "got: {out}"
        );
    }

    #[test]
    fn attribute_decorated_previous_member_is_not_pulled_into_next_symbol() {
        let ts = [
            "export class Button {",
            "  @Input() a = 1;",
            "  @HostListener(\"click\", [\"$event\"])",
            "  onClick(e: Event) {",
            "    return e;",
            "  }",
            "}",
        ];
        assert_eq!(
            find_symbol_ranges(&ts, Language::TypeScript, "onClick"),
            vec![(3, 6)]
        );

        let swift = [
            "final class Model {",
            "    @Published var x = 1",
            "    @objc func tap() {",
            "        x += 1",
            "    }",
            "}",
        ];
        assert_eq!(
            find_symbol_ranges(&swift, Language::Swift, "tap"),
            vec![(3, 5)]
        );

        let rs = [
            "#[allow(dead_code)] const X: i32 = 1;",
            "#[inline]",
            "fn work() -> i32 {",
            "    X",
            "}",
        ];
        assert_eq!(
            find_symbol_ranges(&rs, Language::Rust, "work"),
            vec![(2, 5)]
        );
    }

    #[test]
    fn doc_comments_above_symbols_are_included() {
        let rs = [
            "/// Detached doc",
            "",
            "/// Doc for Point",
            "/// Second line",
            "#[derive(Debug)]",
            "pub struct Point {",
            "    x: f64,",
            "}",
        ];
        assert_eq!(
            find_symbol_ranges(&rs, Language::Rust, "Point"),
            vec![(3, 8)]
        );

        let ts = [
            "/**",
            " * Formats a greeting.",
            " */",
            "export function greet(name: string) {",
            "  return name;",
            "}",
        ];
        assert_eq!(
            find_symbol_ranges(&ts, Language::TypeScript, "greet"),
            vec![(1, 6)]
        );

        let go = [
            "// Detached comment",
            "",
            "// Sum adds.",
            "// Second line.",
            "func Sum(a, b int) int {",
            "    return a + b",
            "}",
        ];
        assert_eq!(find_symbol_ranges(&go, Language::Go, "Sum"), vec![(3, 7)]);
    }
}
