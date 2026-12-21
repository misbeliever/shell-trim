use std::collections::{HashSet, VecDeque};

use crate::lang::{CommentStyle, Language};

const LONG_LINE_THRESHOLD: usize = 500;
const LONG_LINE_KEEP: usize = 240;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilteredItem {
    Line { num: usize, text: String },
    Omitted { start: usize, end: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterStrength {
    Minimal,
    Aggressive,
}

pub fn filter_lines(
    lines: &[&str],
    start_line_num: usize,
    lang: Language,
    strength: FilterStrength,
) -> Vec<FilteredItem> {
    // Line numbers holding string, heredoc or block scalar content: shown untouched
    let mut verbatim = HashSet::new();
    let stripped: Vec<(usize, Option<String>)> = match lang.comment_style() {
        CommentStyle::Slash { nested_block } => strip_slash_comments(
            lines,
            start_line_num,
            nested_block,
            lang,
            strength,
            &mut verbatim,
        ),
        CommentStyle::Hash { python_docstrings } => strip_hash_comments(
            lines,
            start_line_num,
            lang,
            python_docstrings,
            strength,
            &mut verbatim,
        ),
        CommentStyle::Sql => strip_sql_comments(lines, start_line_num, strength),
        CommentStyle::None => lines
            .iter()
            .enumerate()
            .map(|(i, l)| (start_line_num + i, Some(l.trim_end().to_string())))
            .collect(),
    };

    let mut items = collapse_items(stripped, strength, &verbatim);
    if lang == Language::Generic {
        items = dedup_consecutive_lines(items);
    }
    items
}

/// Collapse runs of >= 3 consecutive identical non-blank lines in plain-text/log files
/// into a single line annotated with `[×N]`.
fn dedup_consecutive_lines(items: Vec<FilteredItem>) -> Vec<FilteredItem> {
    // Lines are moved, not copied: this holds a whole file
    let mut out = Vec::with_capacity(items.len());
    let mut items = items.into_iter().peekable();
    while let Some(mut item) = items.next() {
        if let FilteredItem::Line { text, .. } = &mut item
            && !text.trim().is_empty()
        {
            let mut repeats = Vec::new();
            while let Some(next) = items.next_if(
                |next| matches!(next, FilteredItem::Line { text: next, .. } if next == text),
            ) {
                repeats.push(next);
            }
            if repeats.len() < 2 {
                out.push(item);
                out.append(&mut repeats);
                continue;
            }
            text.push_str(&format!("  [×{}]", repeats.len() + 1));
        }
        out.push(item);
    }
    out
}

fn truncate_long_line(s: String) -> String {
    if s.len() <= LONG_LINE_THRESHOLD {
        return s;
    }
    let mut end = LONG_LINE_KEEP;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let remaining = s[end..].chars().count();
    format!("{} … [+{remaining} chars]", &s[..end])
}

fn collapse_items(
    rows: Vec<(usize, Option<String>)>,
    strength: FilterStrength,
    verbatim: &HashSet<usize>,
) -> Vec<FilteredItem> {
    let mut out = Vec::with_capacity(rows.len());
    let mut omit_start: Option<usize> = None;
    let mut omit_end: usize = 0;
    let mut prev_was_blank = false;

    let flush_omit =
        |out: &mut Vec<FilteredItem>, omit_start: &mut Option<usize>, omit_end: usize| {
            if let Some(start) = omit_start.take() {
                out.push(FilteredItem::Omitted {
                    start,
                    end: omit_end,
                });
            }
        };

    for (num, maybe_text) in rows {
        // No collapsing, trimming or shortening inside a body
        if verbatim.contains(&num) {
            flush_omit(&mut out, &mut omit_start, omit_end);
            prev_was_blank = false;
            out.push(FilteredItem::Line {
                num,
                text: maybe_text.unwrap_or_default(),
            });
            continue;
        }
        match maybe_text {
            None => {
                // Explicitly dropped (comment-only line)
                if omit_start.is_none() {
                    omit_start = Some(num);
                }
                omit_end = num;
            }
            Some(text) => {
                let is_blank = text.trim().is_empty();
                if is_blank {
                    match strength {
                        FilterStrength::Aggressive => {
                            if omit_start.is_none() {
                                omit_start = Some(num);
                            }
                            omit_end = num;
                        }
                        FilterStrength::Minimal => {
                            if prev_was_blank || omit_start.is_some() {
                                if omit_start.is_none() {
                                    omit_start = Some(num);
                                }
                                omit_end = num;
                            } else {
                                prev_was_blank = true;
                                out.push(FilteredItem::Line {
                                    num,
                                    text: String::new(),
                                });
                            }
                        }
                    }
                } else {
                    flush_omit(&mut out, &mut omit_start, omit_end);
                    prev_was_blank = false;
                    out.push(FilteredItem::Line {
                        num,
                        text: truncate_long_line(text),
                    });
                }
            }
        }
    }

    flush_omit(&mut out, &mut omit_start, omit_end);

    // Trim leading/trailing blank lines
    let spare_blank = |item: Option<&FilteredItem>| matches!(item, Some(FilteredItem::Line { num, text }) if text.is_empty() && !verbatim.contains(num));
    while spare_blank(out.first()) {
        out.remove(0);
    }
    while spare_blank(out.last()) {
        out.pop();
    }

    out
}

fn is_kept_slash_line_comment(comment: &str) -> bool {
    if comment.starts_with("///") || comment.starts_with("//!") {
        return true;
    }
    let body = comment.trim_start_matches('/').trim_start();
    body.starts_with("MARK:")
        || body.starts_with("TODO:")
        || body.starts_with("FIXME:")
        || body.starts_with("SAFETY:")
}

pub(crate) fn is_regex_preceding_char(ch: Option<char>) -> bool {
    match ch {
        None => true,
        Some(c) => matches!(
            c,
            '(' | '['
                | '{'
                | ','
                | '='
                | ':'
                | ';'
                | '!'
                | '&'
                | '|'
                | '?'
                | '+'
                | '-'
                | '*'
                | '%'
                | '^'
                | '~'
                | '<'
                | '>'
                | '\n'
        ),
    }
}

fn strip_slash_comments(
    lines: &[&str],
    start_line_num: usize,
    nested_block: bool,
    lang: Language,
    strength: FilterStrength,
    verbatim: &mut HashSet<usize>,
) -> Vec<(usize, Option<String>)> {
    let rust = lang == Language::Rust;
    let mut results = Vec::with_capacity(lines.len());
    let mut block_depth: usize = 0;
    let mut block_is_doc = false;
    let mut in_triple_double = false; // Swift """..."""
    let mut in_backtick = false; // JS/TS/Go `...`
    let mut raw_hashes: Option<usize> = None; // Swift #"..."# or Rust r#"..."#
    let mut in_double = false; // carried across lines for Rust only
    let mut raw_triple = false; // Swift #"""..."""#

    for (idx, raw_line) in lines.iter().enumerate() {
        let line_num = start_line_num + idx;
        let orig_has_non_ws = !raw_line.trim().is_empty();
        let bytes = raw_line.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        let mut out = String::with_capacity(len);
        if !rust {
            in_double = false;
        }
        let started_in_string =
            (rust && in_double) || raw_hashes.is_some() || in_triple_double || in_backtick;
        let mut in_single = false;
        let mut in_regex = false;
        let mut in_regex_class = false;
        let mut last_non_ws: Option<char> = None;

        while i < len {
            if let Some(hashes) = raw_hashes {
                let quotes = if raw_triple { 3 } else { 1 };
                if bytes[i..].starts_with(&b"\"\"\""[..quotes])
                    && i + quotes + hashes <= len
                    && bytes[i + quotes..i + quotes + hashes]
                        .iter()
                        .all(|&b| b == b'#')
                {
                    out.push_str(&"\"\"\""[..quotes]);
                    for _ in 0..hashes {
                        out.push('#');
                    }
                    raw_hashes = None;
                    i += quotes + hashes;
                    continue;
                }
                let ch = raw_line[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }

            if block_depth > 0 {
                if nested_block && i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    block_depth += 1;
                    if strength == FilterStrength::Minimal && block_is_doc {
                        out.push_str("/*");
                    }
                    i += 2;
                    continue;
                }
                if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    block_depth -= 1;
                    if strength == FilterStrength::Minimal && block_is_doc {
                        out.push_str("*/");
                    }
                    if block_depth == 0 {
                        block_is_doc = false;
                    }
                    i += 2;
                    continue;
                }
                let ch = raw_line[i..].chars().next().unwrap();
                if strength == FilterStrength::Minimal && block_is_doc {
                    out.push(ch);
                }
                i += ch.len_utf8();
                continue;
            }

            if in_triple_double {
                if i + 2 < len && &bytes[i..i + 3] == b"\"\"\"" {
                    out.push_str("\"\"\"");
                    in_triple_double = false;
                    i += 3;
                    continue;
                }
                if bytes[i] == b'\\' && i + 1 < len {
                    let ch = raw_line[i + 1..].chars().next().unwrap();
                    out.push('\\');
                    out.push(ch);
                    i += 1 + ch.len_utf8();
                    continue;
                }
                let ch = raw_line[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }

            if in_backtick {
                // Go raw strings have no escapes
                if lang != Language::Go && bytes[i] == b'\\' && i + 1 < len {
                    let ch = raw_line[i + 1..].chars().next().unwrap();
                    out.push('\\');
                    out.push(ch);
                    i += 1 + ch.len_utf8();
                    continue;
                }
                if bytes[i] == b'`' {
                    in_backtick = false;
                }
                let ch = raw_line[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }

            if in_regex {
                if bytes[i] == b'\\' && i + 1 < len {
                    let ch = raw_line[i + 1..].chars().next().unwrap();
                    out.push('\\');
                    out.push(ch);
                    i += 1 + ch.len_utf8();
                    continue;
                }
                if bytes[i] == b'[' {
                    in_regex_class = true;
                } else if bytes[i] == b']' {
                    in_regex_class = false;
                } else if bytes[i] == b'/' && !in_regex_class {
                    in_regex = false;
                    last_non_ws = Some('/');
                }
                let ch = raw_line[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }

            if in_double {
                if bytes[i] == b'\\' && i + 1 < len {
                    let ch = raw_line[i + 1..].chars().next().unwrap();
                    out.push('\\');
                    out.push(ch);
                    i += 1 + ch.len_utf8();
                    continue;
                }
                if bytes[i] == b'"' {
                    in_double = false;
                    last_non_ws = Some('"');
                }
                let ch = raw_line[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }

            if in_single {
                if bytes[i] == b'\\' && i + 1 < len {
                    let ch = raw_line[i + 1..].chars().next().unwrap();
                    out.push('\\');
                    out.push(ch);
                    i += 1 + ch.len_utf8();
                    continue;
                }
                if bytes[i] == b'\'' {
                    in_single = false;
                    last_non_ws = Some('\'');
                }
                let ch = raw_line[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }

            // Detect Rust raw strings `r#"..."#` / `br#"..."#` and Swift raw strings `#"..."#`
            if bytes[i] == b'r' || bytes[i] == b'#' {
                let mut j = i;
                let mut has_r = false;
                if bytes[j] == b'r' {
                    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
                    // `br"…"` and `cr"…"` are raw strings too
                    let prefixed = rust
                        && i > 0
                        && matches!(bytes[i - 1], b'b' | b'c')
                        && (i < 2 || !ident(bytes[i - 2]));
                    let prev_ident = i > 0 && ident(bytes[i - 1]) && !prefixed;
                    if !prev_ident {
                        has_r = true;
                        j += 1;
                    }
                }
                let hash_start = j;
                while j < len && bytes[j] == b'#' {
                    j += 1;
                }
                let h_count = j - hash_start;
                // Rust's `r"…"` has no hashes and no escapes
                if (h_count > 0 || (rust && has_r))
                    && j < len
                    && bytes[j] == b'"'
                    && (has_r || nested_block)
                {
                    raw_triple = !rust && bytes[j..].starts_with(b"\"\"\"");
                    if raw_triple {
                        j += 2;
                    }
                    out.push_str(&raw_line[i..=j]);
                    raw_hashes = Some(h_count);
                    i = j + 1;
                    continue;
                }
            }

            // Not inside any string or comment
            if i + 2 < len && &bytes[i..i + 3] == b"\"\"\"" {
                in_triple_double = true;
                out.push_str("\"\"\"");
                i += 3;
                continue;
            }
            if bytes[i] == b'"' {
                in_double = true;
                out.push('"');
                i += 1;
                continue;
            }
            if bytes[i] == b'\'' {
                // Avoid treating Rust lifetimes like `'a` as char literals
                let is_lifetime = rust
                    && i + 1 < len
                    && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
                    && !(i + 2 < len && bytes[i + 2] == b'\'');
                if !is_lifetime {
                    in_single = true;
                }
                out.push('\'');
                i += 1;
                continue;
            }
            if bytes[i] == b'`' {
                in_backtick = true;
                out.push('`');
                i += 1;
                continue;
            }

            // Line comment `//`
            if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                let rest = &raw_line[i..];
                if strength == FilterStrength::Minimal && is_kept_slash_line_comment(rest) {
                    out.push_str(rest);
                }
                break;
            }

            // Block comment `/*`
            if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                let is_empty_block = i + 3 < len && bytes[i + 2] == b'*' && bytes[i + 3] == b'/';
                let is_doc = !is_empty_block
                    && i + 2 < len
                    && (bytes[i + 2] == b'*' || bytes[i + 2] == b'!');
                block_depth = 1;
                block_is_doc = is_doc;
                if strength == FilterStrength::Minimal && block_is_doc {
                    out.push_str("/*");
                }
                i += 2;
                continue;
            }

            // JS/TS regex literal `/pattern/flags` (when not `//` or `/*` and preceded by operator/delimiter)
            if !nested_block
                && bytes[i] == b'/'
                && is_regex_preceding_char(last_non_ws)
                && i + 1 < len
                && bytes[i + 1] != b'/'
                && bytes[i + 1] != b'*'
                && raw_line[i + 1..].contains('/')
            {
                in_regex = true;
                in_regex_class = false;
                out.push('/');
                i += 1;
                continue;
            }

            let ch = raw_line[i..].chars().next().unwrap();
            if !ch.is_whitespace() {
                last_non_ws = Some(ch);
            }
            out.push(ch);
            i += ch.len_utf8();
        }

        let open_string =
            (rust && in_double) || raw_hashes.is_some() || in_triple_double || in_backtick;
        if started_in_string || open_string {
            verbatim.insert(line_num);
            results.push((line_num, Some(raw_line.to_string())));
            continue;
        }

        let trimmed_end = out.trim_end().to_string();
        if orig_has_non_ws && trimmed_end.trim().is_empty() {
            results.push((line_num, None));
        } else {
            results.push((line_num, Some(trimmed_end)));
        }
    }

    results
}

fn strip_hash_comments(
    lines: &[&str],
    start_line_num: usize,
    lang: Language,
    python_docstrings: bool,
    strength: FilterStrength,
    verbatim: &mut HashSet<usize>,
) -> Vec<(usize, Option<String>)> {
    let shell = lang == Language::Shell;
    let yaml = lang == Language::Yaml;
    let toml = lang == Language::Toml;
    let mut in_double = false; // quotes are carried across lines for shell and YAML
    let mut in_single = false;
    let mut ansi_quote = false; // shell `$'…'`, the one single quote with escapes
    // (closing word, indentation flag, whether a trailing `\\` joins body lines)
    let mut heredocs: VecDeque<(String, Option<char>, bool)> = VecDeque::new();
    let mut scalar_indent: Option<usize> = None;
    let mut lost = false; // a body whose end we cannot tell: keep the rest as is
    let mut continuing = false; // the previous shell line ended in an unpaired `\\`
    let mut glued = false; // … directly after a word, which this line then extends
    let mut results = Vec::with_capacity(lines.len());
    let mut triple_quote: Option<&[u8; 3]> = None;
    let mut skipping_docstring = false;

    for (idx, raw_line) in lines.iter().enumerate() {
        let line_num = start_line_num + idx;
        let trimmed = raw_line.trim();
        let orig_has_non_ws = !trimmed.is_empty();
        let indent = raw_line.len() - raw_line.trim_start_matches(' ').len();

        if scalar_indent.is_some_and(|parent| orig_has_non_ws && indent <= parent) {
            scalar_indent = None;
        }
        let in_heredoc = !heredocs.is_empty();
        if lost || scalar_indent.is_some() || in_heredoc {
            if let Some((end, strip, joins)) = heredocs.front() {
                let line = match strip {
                    Some('-') => raw_line.trim_start_matches('\t'),
                    Some(_) => raw_line.trim_start(), // Ruby `<<~`
                    None => raw_line,
                };
                // A joined line cannot be told from the closing word: keep the rest
                let backslashes = raw_line.len() - raw_line.trim_end_matches('\\').len();
                if *joins && backslashes % 2 == 1 {
                    lost = true;
                }
                if line == end {
                    heredocs.pop_front();
                }
            }
            verbatim.insert(line_num);
            results.push((line_num, Some(raw_line.to_string())));
            continue;
        }

        // Keep shebang on line 1 in minimal mode
        if line_num == 1 && raw_line.starts_with("#!") {
            if strength == FilterStrength::Minimal {
                results.push((line_num, Some(raw_line.trim_end().to_string())));
            } else {
                results.push((line_num, None));
            }
            continue;
        }

        // In aggressive mode for Python, strip standalone docstrings
        if python_docstrings && strength == FilterStrength::Aggressive {
            if skipping_docstring {
                if let Some(q) = triple_quote {
                    let q_str = std::str::from_utf8(q).unwrap();
                    if raw_line.contains(q_str) {
                        skipping_docstring = false;
                        triple_quote = None;
                    }
                }
                results.push((line_num, None));
                continue;
            }
            if triple_quote.is_none()
                && (trimmed.starts_with("\"\"\"") || trimmed.starts_with("'''"))
            {
                let q: &[u8; 3] = if trimmed.starts_with("\"\"\"") {
                    b"\"\"\""
                } else {
                    b"'''"
                };
                let q_str = std::str::from_utf8(q).unwrap();
                let after = &trimmed[3..];
                if !after.contains(q_str) {
                    skipping_docstring = true;
                    triple_quote = Some(q);
                }
                results.push((line_num, None));
                continue;
            }
        }

        let bytes = raw_line.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        let mut out = String::with_capacity(len);
        // First byte of the current and the previous word outside strings
        let (mut word, mut previous_word) = (0u8, 0u8);
        // Where the last shell `\\x` ended: that character cannot end a word
        let mut escaped_end = None;
        let mut commented = false;
        if !shell && !yaml {
            in_double = false;
            in_single = false;
        }
        let started_in_quote =
            ((shell || yaml) && (in_double || in_single)) || triple_quote.is_some();

        while i < len {
            if let Some(q) = triple_quote {
                if i + 2 < len && &bytes[i..i + 3] == q {
                    out.push_str(std::str::from_utf8(q).unwrap());
                    triple_quote = None;
                    i += 3;
                    continue;
                }
                // TOML literal strings have no escapes
                let escapes = !(toml && q == b"'''");
                if escapes && bytes[i] == b'\\' && i + 1 < len {
                    let ch = raw_line[i + 1..].chars().next().unwrap();
                    out.push('\\');
                    out.push(ch);
                    i += 1 + ch.len_utf8();
                    continue;
                }
                let ch = raw_line[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }

            if in_double {
                // A heredoc inside `"$(…)"` is beyond this scanner
                if shell
                    && bytes[i..].starts_with(b"<<")
                    && (raw_line.contains("$(") || raw_line.contains('`'))
                {
                    lost = true;
                }
                if bytes[i] == b'\\' && i + 1 < len {
                    let ch = raw_line[i + 1..].chars().next().unwrap();
                    out.push('\\');
                    out.push(ch);
                    i += 1 + ch.len_utf8();
                    continue;
                }
                if bytes[i] == b'"' {
                    in_double = false;
                }
                let ch = raw_line[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }

            if in_single {
                if yaml && bytes[i..].starts_with(b"''") {
                    out.push_str("''");
                    i += 2;
                    continue;
                }
                let escapes = if shell { ansi_quote } else { !yaml };
                if escapes && bytes[i] == b'\\' && i + 1 < len {
                    let ch = raw_line[i + 1..].chars().next().unwrap();
                    out.push('\\');
                    out.push(ch);
                    i += 1 + ch.len_utf8();
                    continue;
                }
                if bytes[i] == b'\'' {
                    in_single = false;
                }
                let ch = raw_line[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }

            if (python_docstrings || toml) && i + 2 < len && &bytes[i..i + 3] == b"\"\"\"" {
                triple_quote = Some(b"\"\"\"");
                out.push_str("\"\"\"");
                i += 3;
                continue;
            }
            if (python_docstrings || toml) && i + 2 < len && &bytes[i..i + 3] == b"'''" {
                triple_quote = Some(b"'''");
                out.push_str("'''");
                i += 3;
                continue;
            }
            if shell && bytes[i] == b'\\' && i + 1 < len {
                let ch = raw_line[i + 1..].chars().next().unwrap();
                out.push('\\');
                out.push(ch);
                i += 1 + ch.len_utf8();
                escaped_end = Some(i);
                continue;
            }
            if shell && bytes[i..].starts_with(b"<<") {
                if bytes[i..].starts_with(b"<<<") {
                    out.push_str("<<<");
                    i += 3;
                    continue;
                }
                match heredoc_opener(&raw_line[i..]) {
                    Some((end, strip, joins, used)) => {
                        heredocs.push_back((end, strip, joins));
                        out.push_str(&raw_line[i..i + used]);
                        i += used;
                    }
                    None => {
                        lost = true;
                        out.push_str("<<");
                        i += 2;
                    }
                }
                continue;
            }
            let starts_word = i == 0 || matches!(bytes[i - 1], b' ' | b'\t');
            if starts_word && !matches!(bytes[i], b' ' | b'\t') {
                previous_word = word;
                word = bytes[i];
            }
            // In YAML a quote opens a string only where a value starts, or after a
            // tag or anchor. Checked at quotes only: it looks back along the line
            let opens_string = matches!(bytes[i], b'"' | b'\'')
                && (!yaml
                    || matches!(
                        out.trim_end().bytes().last(),
                        None | Some(b':' | b'-' | b'[' | b'{' | b',' | b'?')
                    )
                    || matches!(if starts_word { previous_word } else { word }, b'!' | b'&'));
            if opens_string && bytes[i] == b'"' {
                in_double = true;
                out.push('"');
                i += 1;
                continue;
            }
            if opens_string && bytes[i] == b'\'' {
                ansi_quote = shell && i > 0 && bytes[i - 1] == b'$';
                in_single = true;
                out.push('\'');
                i += 1;
                continue;
            }

            // In shell and YAML `#` starts a comment only at the start of a word
            let boundary = match i.checked_sub(1) {
                None => !glued,
                Some(at) => matches!(bytes[at], b' ' | b'\t'),
            };
            let word_start = escaped_end != Some(i)
                && (boundary
                    || (shell
                        && i > 0
                        && matches!(bytes[i - 1], b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>')));
            if bytes[i] == b'#' && (word_start || !(shell || yaml)) {
                commented = true;
                let rest = &raw_line[i..];
                let body = rest.trim_start_matches('#').trim_start();
                if strength == FilterStrength::Minimal
                    && (body.starts_with("TODO:") || body.starts_with("FIXME:"))
                {
                    out.push_str(rest);
                }
                break;
            }

            let ch = raw_line[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }

        let open_quote = (shell || yaml) && (in_double || in_single);
        if yaml && !open_quote && opens_block_scalar(&out) {
            // At the document root no indentation marks the end
            let code = out.trim();
            if indent == 0 && (code.starts_with("---") || code.starts_with(['|', '>'])) {
                lost = true;
            } else {
                scalar_indent = Some(indent);
            }
        }
        // A trailing unpaired `\\` joins the next line to this one. Such a chain is
        // kept as written: comment boundaries in it are not what they look like
        let trailing = raw_line.len() - raw_line.trim_end_matches('\\').len();
        let continues = shell && !commented && trailing % 2 == 1;
        if continues {
            let before = raw_line[..len - 1].bytes().next_back();
            // A line holding only `\\` passes the previous state on
            glued = before.map_or(glued, |b| !matches!(b, b' ' | b'\t'));
        } else {
            glued = false;
        }
        let in_chain = std::mem::replace(&mut continuing, continues) || continues;
        // A heredoc body starts after its command ends. A continuation or an open
        // quote postpones that, so keep everything from here as written
        if shell && !heredocs.is_empty() && (continues || open_quote) {
            lost = true;
        }
        if started_in_quote || open_quote || triple_quote.is_some() || lost || in_chain {
            verbatim.insert(line_num);
            results.push((line_num, Some(raw_line.to_string())));
            continue;
        }

        let trimmed_end = out.trim_end().to_string();
        if orig_has_non_ws && trimmed_end.trim().is_empty() {
            results.push((line_num, None));
        } else {
            results.push((line_num, Some(trimmed_end)));
        }
    }

    results
}

/// Parses `<<WORD`, `<<-'WORD'`, `<<~WORD` or `<<\\WORD` at the start of `text`:
/// the closing word, the indentation flag, whether the body is unquoted (so a trailing
/// `\` joins its lines) and the bytes used. `None` if unsure.
fn heredoc_opener(text: &str) -> Option<(String, Option<char>, bool, usize)> {
    let mut rest = &text[2..];
    let strip = rest.chars().next().filter(|c| matches!(c, '-' | '~'));
    if strip.is_some() {
        rest = &rest[1..];
    }
    rest = rest.trim_start_matches([' ', '\t']);
    let is_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    let joins = !rest.starts_with(['\'', '"', '\\']);
    let (word, after) = match rest.chars().next()? {
        quote @ ('\'' | '"') => rest[1..].split_once(quote)?,
        first => {
            if first == '\\' {
                rest = &rest[1..];
            }
            rest.split_at(rest.find(|c| !is_word(c)).unwrap_or(rest.len()))
        }
    };
    let ends_cleanly = after
        .chars()
        .next()
        .is_none_or(|c| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '<' | '>' | '(' | ')'));
    (!word.is_empty() && ends_cleanly)
        .then(|| (word.to_string(), strip, joins, text.len() - after.len()))
}

/// Whether a YAML line ends in a block scalar indicator such as `|`, `>-` or `|2+`.
fn opens_block_scalar(code: &str) -> bool {
    code.split_whitespace().next_back().is_some_and(|last| {
        last.strip_prefix(['|', '>'])
            .is_some_and(|mods| mods.chars().all(|c| matches!(c, '+' | '-' | '1'..='9')))
    })
}

fn strip_sql_comments(
    lines: &[&str],
    start_line_num: usize,
    _strength: FilterStrength,
) -> Vec<(usize, Option<String>)> {
    let mut results = Vec::with_capacity(lines.len());
    let mut in_block = false;

    for (idx, raw_line) in lines.iter().enumerate() {
        let line_num = start_line_num + idx;
        let orig_has_non_ws = !raw_line.trim().is_empty();
        let bytes = raw_line.as_bytes();
        let len = bytes.len();
        let mut i = 0;
        let mut out = String::with_capacity(len);
        let mut in_single = false;

        while i < len {
            if in_block {
                if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    in_block = false;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if in_single {
                if bytes[i] == b'\'' {
                    if i + 1 < len && bytes[i + 1] == b'\'' {
                        out.push_str("''");
                        i += 2;
                        continue;
                    }
                    in_single = false;
                }
                let ch = raw_line[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
                continue;
            }
            if bytes[i] == b'\'' {
                in_single = true;
                out.push('\'');
                i += 1;
                continue;
            }
            if i + 1 < len && bytes[i] == b'-' && bytes[i + 1] == b'-' {
                break;
            }
            if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                in_block = true;
                i += 2;
                continue;
            }
            let ch = raw_line[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }

        let trimmed_end = out.trim_end().to_string();
        if orig_has_non_ws && trimmed_end.trim().is_empty() {
            results.push((line_num, None));
        } else {
            results.push((line_num, Some(trimmed_end)));
        }
    }

    results
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept_lines(items: &[FilteredItem]) -> Vec<String> {
        items
            .iter()
            .filter_map(|it| match it {
                FilteredItem::Line { text, .. } => Some(text.clone()),
                FilteredItem::Omitted { .. } => None,
            })
            .collect()
    }

    #[test]
    fn rust_raw_strings_lifetimes_and_doc_comments() {
        let lines = [
            "//! Module doc kept in minimal",
            "/// Function doc kept in minimal",
            "// regular comment stripped",
            "pub fn parse<'a>(s: &'a str) -> &'a str { // trailing comment",
            "    let pat = r#\"// not a comment /* also not */\"#;",
            "    let empty = /**/ s;",
            "    pat",
            "}",
        ];
        let min = filter_lines(&lines, 1, Language::Rust, FilterStrength::Minimal);
        let min_text = kept_lines(&min).join("\n");
        assert!(min_text.contains("//! Module doc kept in minimal"));
        assert!(min_text.contains("/// Function doc kept in minimal"));
        assert!(!min_text.contains("regular comment stripped"));
        assert!(!min_text.contains("trailing comment"));
        assert!(min_text.contains("pub fn parse<'a>(s: &'a str) -> &'a str {"));
        assert!(min_text.contains("r#\"// not a comment /* also not */\"#"));
        assert!(min_text.contains("let empty =  s;"));

        let agg = filter_lines(&lines, 1, Language::Rust, FilterStrength::Aggressive);
        let agg_text = kept_lines(&agg).join("\n");
        assert!(!agg_text.contains("Module doc"));
        assert!(!agg_text.contains("Function doc"));
        assert!(agg_text.contains("r#\"// not a comment /* also not */\"#"));
    }

    #[test]
    fn js_regex_literals_division_and_template_strings() {
        let lines = [
            "const re = /https?:\\/\\/[a-z/]+/g; // strip me",
            "const ratio = a / b; // division comment",
            "const tpl = `http://example.com/${a} // not a comment`;",
            "/* block comment",
            "   line 2",
            "   line 3 */",
            "return re;",
        ];
        let items = filter_lines(&lines, 1, Language::TypeScript, FilterStrength::Minimal);
        let text = kept_lines(&items).join("\n");
        assert!(
            text.contains("const re = /https?:\\/\\/[a-z/]+/g;"),
            "got: {text}"
        );
        assert!(!text.contains("strip me"), "got: {text}");
        assert!(text.contains("const ratio = a / b;"), "got: {text}");
        assert!(!text.contains("division comment"), "got: {text}");
        assert!(
            text.contains("http://example.com/${a} // not a comment"),
            "got: {text}"
        );
        assert!(
            items
                .iter()
                .any(|it| matches!(it, FilteredItem::Omitted { start: 4, end: 6 }))
        );
    }

    #[test]
    fn js_single_quoted_strings_are_not_rust_lifetimes() {
        let lines = [
            "const url = 'https://example.com/api'; // drop me",
            "const glob = 'src/**/*.ts';",
            "const open = '/* not a comment';",
            "const kept = 1;",
        ];
        for lang in [Language::JavaScript, Language::TypeScript] {
            let items = filter_lines(&lines, 1, lang, FilterStrength::Minimal);
            let text = kept_lines(&items).join("\n");
            assert!(text.contains("'https://example.com/api';"), "got: {text}");
            assert!(!text.contains("drop me"), "got: {text}");
            assert!(text.contains("'src/**/*.ts';"), "got: {text}");
            assert!(text.contains("'/* not a comment';"), "got: {text}");
            assert!(text.contains("const kept = 1;"), "got: {text}");
        }
    }

    #[test]
    fn sql_comments_and_escaped_single_quotes() {
        let lines = [
            "-- header comment",
            "SELECT 'it''s -- not a comment' /* inline block */ AS msg",
            "/* multi-line",
            "   block comment */",
            "FROM users; -- trailing",
        ];
        let items = filter_lines(&lines, 1, Language::Sql, FilterStrength::Minimal);
        let text = kept_lines(&items).join("\n");
        assert!(!text.contains("header comment"));
        assert!(!text.contains("inline block"));
        assert!(!text.contains("multi-line"));
        assert!(!text.contains("trailing"));
        assert!(text.contains("'it''s -- not a comment'"));
        assert!(text.contains("FROM users;"));
    }

    #[test]
    fn python_todo_fixme_and_multiline_triple_quotes() {
        let lines = [
            "# regular comment",
            "# TODO: keep in minimal",
            "# FIXME: also keep in minimal",
            "s = '''",
            "# not a comment inside triple single quotes",
            "'''",
            "x = 1  # trailing comment",
        ];
        let min = filter_lines(&lines, 1, Language::Python, FilterStrength::Minimal);
        let min_text = kept_lines(&min).join("\n");
        assert!(!min_text.contains("regular comment"));
        assert!(min_text.contains("# TODO: keep in minimal"));
        assert!(min_text.contains("# FIXME: also keep in minimal"));
        assert!(min_text.contains("# not a comment inside triple single quotes"));
        assert!(min_text.contains("x = 1"));
        assert!(!min_text.contains("trailing comment"));
    }

    /// Every body line must come through untouched, comments around it must not.
    fn assert_bodies_kept(lang: Language, lines: &[&str], body: &[usize]) {
        for strength in [FilterStrength::Minimal, FilterStrength::Aggressive] {
            let items = filter_lines(lines, 1, lang, strength);
            for &num in body {
                let kept = items.iter().find_map(|it| match it {
                    FilteredItem::Line { num: n, text } if *n == num => Some(text.as_str()),
                    _ => None,
                });
                assert_eq!(kept, Some(lines[num - 1]), "{strength:?} line {num}");
            }
            let text = kept_lines(&items).join("\n");
            assert!(!text.contains("DROP"), "{strength:?}:\n{text}");
        }
    }

    #[test]
    fn rust_multiline_strings_are_verbatim() {
        let long = format!("// {}", "x".repeat(600));
        let lines = [
            "// DROP before",
            "const A: &str = \"first  ",
            "// not a comment",
            "",
            "",
            "",
            "/* nor this */ \\\" still inside",
            long.as_str(),
            "end\"; ",
            "// DROP between",
            "const B: &str = r#\"",
            "// raw body",
            "",
            "",
            "\"#;",
            "const C: &str = r\"\\\"; // DROP after a raw backslash",
            "const D: &str = br\"\\\"; // DROP after a raw byte string",
            "const E: char = '\"'; // DROP after a quote character",
            "let x = 1; // DROP trailing",
        ];
        assert_bodies_kept(
            Language::Rust,
            &lines,
            &[2, 3, 4, 5, 6, 7, 8, 9, 11, 12, 13, 14, 15],
        );
    }

    #[test]
    fn shell_heredocs_and_multiline_quotes_are_verbatim() {
        let lines = [
            "# DROP before",
            "echo ${#items} $# a#b \\\" <<'EOF' # DROP trailing",
            "# kept in heredoc  ",
            "",
            "",
            "",
            "EOF ",
            "EOF",
            "# DROP between",
            "cat <<-ONE <<TWO",
            "\t# first body",
            "\tONE",
            "# second body",
            "TWO",
            "x='\\' # DROP after a literal backslash",
            "y='",
            "# inside single quotes",
            "'",
            "echo \"",
            "# inside double quotes",
            "\" <<< word",
            "z=$'a\\'b' # DROP after ansi quoting",
            "# DROP last",
        ];
        assert_bodies_kept(
            Language::Shell,
            &lines,
            &[3, 4, 5, 6, 7, 8, 11, 12, 13, 14, 16, 17, 18, 19, 20, 21],
        );
    }

    #[test]
    fn shell_keeps_everything_after_a_body_it_cannot_delimit() {
        for opener in [
            "cat <<NEVER",
            "cat <<$END",
            "cat <<E\"O\"F",
            "x=\"$(cat <<EOF",
        ] {
            let lines = ["# DROP before", opener, "# one  ", "\" '", "", "", "# two"];
            assert_bodies_kept(Language::Shell, &lines, &[3, 4, 5, 6, 7]);
        }
    }

    #[test]
    fn yaml_scalar_bodies_are_verbatim() {
        let lines = [
            "# DROP before",
            "note: it's plain # DROP after an apostrophe",
            "tag: a#b",
            "script: |- # DROP on the indicator",
            "  # kept in block  ",
            "",
            "",
            "",
            "    # deeper",
            "# DROP between",
            "list:",
            "  - >2",
            "      # folded",
            "  - name: x # DROP sibling",
            "quoted: \"first",
            "  # inside double quotes",
            "  last\"",
            "single: 'it''s",
            "# inside single quotes",
            "end'",
            "# DROP last",
        ];
        assert_bodies_kept(
            Language::Yaml,
            &lines,
            &[5, 6, 7, 8, 9, 13, 15, 16, 17, 18, 19, 20],
        );
        let items = filter_lines(&lines, 1, Language::Yaml, FilterStrength::Minimal);
        assert!(kept_lines(&items).contains(&"tag: a#b".to_string()));
        // A block scalar at the document root has no indentation to end it
        let root = ["# DROP before", "--- |", "# a", "# b"];
        assert_bodies_kept(Language::Yaml, &root, &[3, 4]);
    }

    /// `DROP` comment, an opening line, a body full of traps, the closing line, `DROP`.
    fn assert_multiline_form_kept(lang: Language, comment: &str, open: &str, close: &str) {
        let before = format!("{comment} DROP before");
        let after = format!("{comment} DROP after");
        let fake = format!("{comment} not a comment  ");
        let long = format!("{comment} {}", "x".repeat(600));
        let lines = [
            before.as_str(),
            open,
            fake.as_str(),
            "",
            "",
            "",
            "trailing   ",
            long.as_str(),
            close,
            after.as_str(),
        ];
        assert_bodies_kept(lang, &lines, &[2, 3, 4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn other_multiline_strings_are_verbatim() {
        use Language::*;
        for (lang, comment, open, close) in [
            (Python, "#", r#"a = """  "#, r#""""  "#),
            (Python, "#", "a = '''", "'''"),
            (Toml, "#", r#"a = """"#, r#"""""#),
            (Toml, "#", "a = '''", "'''"),
            (Swift, "//", r#"let a = """"#, r#"""""#),
            (Swift, "//", r##"let a = #""""##, r##""""#"##),
            (CLike, "//", r#"String a = """"#, r#"""";"#),
            (JavaScript, "//", "const a = `  ", "`;  "),
            (TypeScript, "//", "const a = `${x}", r"\` still` ;"),
            (Go, "//", "var a = `", "`"),
        ] {
            assert_multiline_form_kept(lang, comment, open, close);
        }
    }

    #[test]
    fn delimiters_that_do_not_close_a_string() {
        // `"#` inside a Swift multi-line raw string is text
        let swift = [
            r##"let a = #""""##,
            r##"say "# here"##,
            "// body",
            r##""""#"##,
            "// DROP",
        ];
        assert_bodies_kept(Language::Swift, &swift, &[2, 3, 4]);
        // Go raw strings have no escapes: a backslash does not hide the closing quote
        let go = [r"var a = `C:\`", "// DROP", "var b = `", "// body", "`"];
        assert_bodies_kept(Language::Go, &go, &[3, 4, 5]);
        // TOML literal strings have no escapes either
        let toml = [r"a = '''C:\'''", "# DROP", "b = '''", "# body", "'''"];
        assert_bodies_kept(Language::Toml, &toml, &[3, 4, 5]);
    }

    #[test]
    fn heredoc_after_an_unfinished_command_line_is_kept() {
        for opener in [r"cat <<EOF \", r#"cat <<EOF ""#] {
            // The first `EOF` belongs to the command, so the body starts below it
            let lines = ["# DROP before", opener, "EOF", "# literal body", "EOF"];
            assert_bodies_kept(Language::Shell, &lines, &[2, 3, 4, 5]);
        }
    }

    #[test]
    fn yaml_quotes_after_tags_and_anchors_keep_their_hashes() {
        let lines = [
            "# DROP before",
            r#"value: !!str "text # literal body""#,
            "other: !custom 'one # two'",
            r##"named: &name "three # four""##,
            r##"- !!str &both "five # six""##,
            r##"open: !!str "seven"##,
            r##"  # eight""##,
            r#"plain: it's fine # DROP"#,
        ];
        assert_bodies_kept(Language::Yaml, &lines, &[2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn escaped_newline_in_an_unquoted_heredoc_keeps_the_rest() {
        for opener in ["cat <<EOF", "cat <<-EOF"] {
            // Bash joins `text\` with the next line, so that `EOF` is body text
            let lines = [
                "# DROP before",
                opener,
                r"text\",
                "EOF",
                "# literal body",
                "EOF",
            ];
            assert_bodies_kept(Language::Shell, &lines, &[3, 4, 5, 6]);
        }
        // A quoted delimiter joins nothing, and `\\` is a literal backslash
        for (opener, body) in [
            ("cat <<'EOF'", r"text\"),
            (r"cat <<\EOF", r"text\"),
            ("cat <<EOF", r"text\\"),
        ] {
            let lines = ["# DROP before", opener, body, "EOF", "# DROP after"];
            assert_bodies_kept(Language::Shell, &lines, &[3, 4]);
        }
    }

    #[test]
    fn long_yaml_values_scan_in_linear_time() {
        // Scanning backwards on every character takes many seconds at this size
        for unit in ["a", "a'", "a\""] {
            let line = format!("k: {}", unit.repeat(60_000 / unit.len()));
            let start = std::time::Instant::now();
            filter_lines(&[line.as_str()], 1, Language::Yaml, FilterStrength::Minimal);
            assert!(
                start.elapsed().as_secs() < 3,
                "{unit:?}: {:?}",
                start.elapsed()
            );
        }
    }

    #[test]
    fn escaped_characters_do_not_start_a_shell_comment() {
        let lines = [
            r"printf '%s\n' hello\ #world",
            r"echo a\;#b",
            r"echo c\\ # DROP: the backslash is escaped, the space is real",
        ];
        assert_bodies_kept(Language::Shell, &lines, &[1, 2]);
        let items = filter_lines(&lines, 1, Language::Shell, FilterStrength::Minimal);
        assert_eq!(kept_lines(&items)[2], r"echo c\\");
    }

    #[test]
    fn continued_shell_lines_are_verbatim() {
        let lines = [
            "# DROP before",
            r"printf '%s\n' hello\",
            "#world",
            "# DROP between",
            r"echo a\",
            r"#b\",
            r"#c  \",
            "   ",
            "# DROP after a chain",
            r"run --one \",
            "    --two  ",
            r"echo c\\",
            "# DROP after an escaped backslash",
            r"x=1 # DROP: a backslash in a comment \",
            "# DROP after a comment",
        ];
        assert_bodies_kept(Language::Shell, &lines[..13], &[2, 3, 5, 6, 7, 8, 10, 11]);
        let items = filter_lines(&lines, 1, Language::Shell, FilterStrength::Aggressive);
        assert_eq!(kept_lines(&items).last().unwrap(), "x=1");
    }

    #[test]
    fn long_line_truncation_respects_utf8_boundaries() {
        let long = "é".repeat(300); // 600 bytes > LONG_LINE_THRESHOLD (500)
        let lines = [long.as_str()];
        let items = filter_lines(&lines, 1, Language::Generic, FilterStrength::Minimal);
        let text = kept_lines(&items).join("\n");
        assert!(text.ends_with("… [+180 chars]"), "{text}");
        assert!(text.len() < long.len());
    }
}
