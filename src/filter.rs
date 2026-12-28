use std::collections::{HashSet, VecDeque};
use std::ops::Range;

use crate::lang::{CommentStyle, Language};
use crate::scanner::{Kind, Scanner};

const LONG_LINE_THRESHOLD: usize = 500;
const LONG_LINE_KEEP: usize = 240;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilteredItem {
    Line {
        num: usize,
        text: String,
        /// Characters left out at its end
        cut: usize,
        /// How many equal lines in a row it stands for
        times: usize,
    },
    Omitted {
        start: usize,
        end: usize,
    },
}

impl FilteredItem {
    fn line(num: usize, text: String) -> Self {
        Self::Line {
            num,
            text,
            cut: 0,
            times: 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterStrength {
    Minimal,
    Aggressive,
}

/// Leaves out comments and blank runs in the lines numbered `shown` of a file. `lines` are
/// those from `start_line_num` on. If that is before `shown`, a string or comment that begins
/// earlier is known for what it is.
pub fn filter_lines(
    lines: &[&str],
    start_line_num: usize,
    shown: Range<usize>,
    lang: Language,
    strength: FilterStrength,
) -> Vec<FilteredItem> {
    // Line numbers holding string, heredoc or block scalar content: shown untouched
    let mut verbatim = HashSet::new();
    let (mut stripped, _) = strip_comments(lines, start_line_num, lang, strength, &mut verbatim);

    stripped.retain(|(num, _)| shown.contains(num));

    let mut items = collapse_items(stripped, strength, &verbatim);
    if lang == Language::Generic {
        items = dedup_consecutive_lines(items);
    }
    // Last, so that lines which differ only at their end are not taken for equal
    for item in &mut items {
        if let FilteredItem::Line { num, text, cut, .. } = item
            && !verbatim.contains(num)
        {
            *cut = cut_long_line(text);
        }
    }
    items
}

/// What a line of a language with `//` comments holds.
#[derive(Clone, Copy, PartialEq)]
enum Holds {
    Code,
    /// A `//` comment and nothing else
    LineComment,
    /// A part of a block comment, or nothing
    Other,
}

/// Whether lines after these, which begin a file, can change what is left out of the first
/// `end`: the end of a comment or docstring tells that it is one, and in JSX so does a
/// closing tag. A comment that began after `end` does not matter.
pub fn comment_goes_on(
    lines: &[&str],
    end: usize,
    lang: Language,
    strength: FilterStrength,
) -> bool {
    let (_, open) = strip_comments(lines, 1, lang, strength, &mut HashSet::new());
    open.is_some_and(|start| start < end)
}

/// Numbered lines, each `None` if it holds nothing but a comment.
type Stripped = Vec<(usize, Option<String>)>;

/// The lines without comments, and the index of the first that lines after these can change.
fn strip_comments(
    lines: &[&str],
    start_line_num: usize,
    lang: Language,
    strength: FilterStrength,
    verbatim: &mut HashSet<usize>,
) -> (Stripped, Option<usize>) {
    match lang.comment_style() {
        CommentStyle::Slash => {
            strip_slash_comments(lines, start_line_num, lang, strength, verbatim)
        }
        CommentStyle::Hash { python_docstrings } => strip_hash_comments(
            lines,
            start_line_num,
            lang,
            python_docstrings,
            strength,
            verbatim,
        ),
        CommentStyle::Sql => strip_sql_comments(lines, start_line_num, strength, verbatim),
        CommentStyle::None => {
            let numbered = (start_line_num..).zip(lines);
            let kept = numbered.map(|(num, line)| (num, Some(line.trim_end().to_string())));
            (kept.collect(), None)
        }
    }
}

/// In JSX, `//` between two tags is text on the page and not a comment: shows the lines after
/// one tag, or before the next, that were taken for comments. Returns the first that the next
/// line of code can still show.
fn keep_jsx_text(
    rows: &mut [(usize, Option<String>)],
    lines: &[&str],
    holds: &[Holds],
) -> Option<usize> {
    // Whether what comes next is between tags, as far as the lines before it tell
    let mut inside = false;
    // The first of the comment lines right before this one
    let mut dropped: Option<usize> = None;
    for at in 0..rows.len() {
        match (holds[at], rows[at].1.as_deref().map(str::trim)) {
            (Holds::LineComment, None) if inside => {
                rows[at].1 = Some(lines[at].trim_end().to_string());
            }
            (Holds::LineComment, None) => {
                dropped.get_or_insert(at);
            }
            // Without its comments: `{` for the start of a long `{/* … */}`
            (Holds::Code, Some(line)) => {
                let braces = |brace| line.matches(brace).count();
                if ends_with_jsx_tag(line) {
                    inside = true;
                } else if !(line.ends_with('}') && braces('{') == braces('}')) {
                    inside &= !line.ends_with([';', '{', '}', '(', ')', '[', ']', ',', ':']);
                }
                let closes = line.starts_with("</");
                if let Some(first) = dropped.take().filter(|_| closes) {
                    for row in first..at {
                        if holds[row] == Holds::LineComment {
                            rows[row].1 = Some(lines[row].trim_end().to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    dropped
}

/// Whether a line ends with a tag such as `<p>`, `</b>`, `<br />` or the last line of a long
/// one, and not with `=>` or a type such as `Array<string>`.
fn ends_with_jsx_tag(line: &str) -> bool {
    if !line.ends_with('>') || line.ends_with("=>") {
        return false;
    }
    let Some(open) = line.rfind('<') else {
        return true;
    };
    let before = line[..open].chars().next_back();
    !before.is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '.'))
        || line[open..].starts_with("</")
}

/// Collapse runs of >= 3 consecutive identical non-blank lines in plain-text/log files
/// into a single one.
fn dedup_consecutive_lines(items: Vec<FilteredItem>) -> Vec<FilteredItem> {
    // Lines are moved, not copied: this holds a whole file
    let mut out = Vec::with_capacity(items.len());
    let mut items = items.into_iter().peekable();
    while let Some(mut item) = items.next() {
        if let FilteredItem::Line { text, times, .. } = &mut item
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
            *times += repeats.len();
        }
        out.push(item);
    }
    out
}

/// Shortens a very long line and returns how many characters that left out.
fn cut_long_line(line: &mut String) -> usize {
    if line.len() <= LONG_LINE_THRESHOLD {
        return 0;
    }
    let mut end = LONG_LINE_KEEP;
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    let left_out = line[end..].chars().count();
    line.truncate(end);
    left_out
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
            out.push(FilteredItem::line(num, maybe_text.unwrap_or_default()));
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
                                out.push(FilteredItem::line(num, String::new()));
                            }
                        }
                    }
                } else {
                    flush_omit(&mut out, &mut omit_start, omit_end);
                    prev_was_blank = false;
                    out.push(FilteredItem::line(num, text));
                }
            }
        }
    }

    flush_omit(&mut out, &mut omit_start, omit_end);

    // Trim leading/trailing blank lines
    let spare_blank = |item: Option<&FilteredItem>| matches!(item, Some(FilteredItem::Line { num, text, .. }) if text.is_empty() && !verbatim.contains(num));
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

fn strip_slash_comments(
    lines: &[&str],
    start_line_num: usize,
    lang: Language,
    strength: FilterStrength,
    verbatim: &mut HashSet<usize>,
) -> (Stripped, Option<usize>) {
    let mut scanner = Scanner::new(lang);
    let mut results = Vec::with_capacity(lines.len());
    // The line on which the open block comment began
    let mut comment_start: Option<usize> = None;
    let mut holds = Vec::with_capacity(lines.len());
    for (idx, line) in lines.iter().enumerate() {
        let line_num = start_line_num + idx;
        let started_in_text = scanner.in_text() || scanner.in_interpolation();
        let mut out = String::with_capacity(line.len());
        let mut held = Holds::Other;
        scanner.line(line, |kind, part| {
            let part = &line[part];
            match kind {
                Kind::Code | Kind::Text if !part.trim().is_empty() => held = Holds::Code,
                Kind::LineComment if held == Holds::Other => held = Holds::LineComment,
                _ => {}
            }
            let kept = match kind {
                Kind::Code | Kind::Text => true,
                Kind::LineComment => is_kept_slash_line_comment(part),
                Kind::BlockComment { doc } => doc,
            };
            let code = matches!(kind, Kind::Code | Kind::Text);
            if kept && (code || strength == FilterStrength::Minimal) {
                out.push_str(part);
            }
        });
        if started_in_text || scanner.in_text() || scanner.in_interpolation() {
            verbatim.insert(line_num);
            results.push((line_num, Some(line.to_string())));
        } else {
            results.push((line_num, shown(line, out, strength)));
        }
        holds.push(held);
        if scanner.in_comment() {
            comment_start.get_or_insert(idx);
        } else if let Some(start) = comment_start.take() {
            keep_comment_beside_code(&mut results[start..], &lines[start..], strength);
        }
    }
    if let Some(start) = comment_start {
        restore(&mut results[start..], &lines[start..]);
    }
    let jsx = matches!(lang, Language::TypeScript | Language::JavaScript)
        .then(|| keep_jsx_text(&mut results, lines, &holds))
        .flatten();
    (results, comment_start.into_iter().chain(jsx).min())
}

/// A block comment that shares its first or last line with code is shown to its other end:
/// one of its marks alone would make comment of the code after it, or code of its text.
/// `rows` are the lines of the comment.
fn keep_comment_beside_code(
    rows: &mut [(usize, Option<String>)],
    lines: &[&str],
    strength: FilterStrength,
) {
    let any_shown = rows
        .iter()
        .any(|(_, text)| text.as_ref().is_some_and(|text| !text.trim().is_empty()));
    if strength == FilterStrength::Minimal && any_shown {
        restore(rows, lines);
    }
}

/// Shows lines as the file has them. Also used for a comment that never ends: what looked
/// like its start may be text, and it would hide the rest of the file.
fn restore(rows: &mut [(usize, Option<String>)], lines: &[&str]) {
    for ((_, text), line) in rows.iter_mut().zip(lines) {
        *text = Some(line.to_string());
    }
}

/// What is shown of a line that reads `code` without its comments. A minimal read leaves
/// out whole lines, which the gaps it reports count, and never part of one.
fn shown(line: &str, code: String, strength: FilterStrength) -> Option<String> {
    if code.trim().is_empty() && !line.trim().is_empty() {
        return None;
    }
    let shown = match strength {
        FilterStrength::Minimal => line,
        FilterStrength::Aggressive => &code,
    };
    Some(shown.trim_end().to_string())
}

fn strip_hash_comments(
    lines: &[&str],
    start_line_num: usize,
    lang: Language,
    python_docstrings: bool,
    strength: FilterStrength,
    verbatim: &mut HashSet<usize>,
) -> (Stripped, Option<usize>) {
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
    let mut continuing = false; // the previous line ended in an unpaired `\\`
    let mut glued = false; // … directly after a word, which this line then extends
    let mut results = Vec::with_capacity(lines.len());
    let mut triple_quote: Option<&[u8; 3]> = None;
    let mut triple_start = 0; // the index of the line on which it began
    let mut docstring_end = 0; // the index of the line after it
    let mut brackets = 0usize; // open in Python code: what is in them is no docstring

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
            if idx < docstring_end {
                results.push((line_num, None));
                continue;
            }
            if triple_quote.is_none()
                && !continuing
                && brackets == 0
                && (trimmed.starts_with("\"\"\"") || trimmed.starts_with("'''"))
                && let Some(count) = docstring_lines(&lines[idx..])
            {
                docstring_end = idx + count;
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
        let mut unsure = false; // a line this reader cannot take apart: kept whole
        // A Python string goes on to the next line only after a backslash
        if !shell && !yaml && !continuing {
            in_double = false;
            in_single = false;
        }
        let started_in_quote = in_double || in_single || triple_quote.is_some();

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
                triple_start = idx;
                out.push_str("\"\"\"");
                i += 3;
                continue;
            }
            if (python_docstrings || toml) && i + 2 < len && &bytes[i..i + 3] == b"'''" {
                triple_quote = Some(b"'''");
                triple_start = idx;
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
            // Since Python 3.12 the `{…}` fields of an f-string are code, whose strings
            // can use the same quote: read the whole literal at once
            if opens_string && python_docstrings && f_string_prefix(bytes, i) {
                match f_string_end(bytes, i) {
                    Some(end) => {
                        out.push_str(&raw_line[i..end]);
                        i = end;
                        continue;
                    }
                    // Read on as a plain string, which still sees a `"""` later on
                    None => unsure = true,
                }
            }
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

            match bytes[i] {
                b'(' | b'[' | b'{' => brackets += 1,
                b')' | b']' | b'}' => brackets = brackets.saturating_sub(1),
                _ => {}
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
        let continues = (shell || python_docstrings) && !commented && trailing % 2 == 1;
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
        if started_in_quote || open_quote || triple_quote.is_some() || lost || in_chain || unsure {
            verbatim.insert(line_num);
            results.push((line_num, Some(raw_line.to_string())));
            continue;
        }

        results.push((line_num, shown(raw_line, out, strength)));
    }

    // It is a docstring only if it ends
    let open =
        python_docstrings && strength == FilterStrength::Aggressive && triple_quote.is_some();
    (results, open.then_some(triple_start))
}

/// How many of the lines the docstring takes that begins the first of them, or `None` if the
/// string does not end or code follows it.
fn docstring_lines(lines: &[&str]) -> Option<usize> {
    let first = lines[0].trim_start();
    let quote = &first[..3];
    let mut rest = &first[3..];
    for (idx, next) in (1..).zip(lines[1..].iter().map(Some).chain([None])) {
        let b = rest.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\' {
                i += 2;
            } else if b[i..].starts_with(quote.as_bytes()) {
                let after = rest[i + 3..].trim_start();
                return (after.is_empty() || after.starts_with('#')).then_some(idx);
            } else {
                i += 1;
            }
        }
        rest = next?;
    }
    None
}

/// Whether the quote at `at` opens a Python f-string or t-string: `f"`, `rf'`, `Tr"`…
fn f_string_prefix(b: &[u8], at: usize) -> bool {
    let ident = |c: &u8| c.is_ascii_alphanumeric() || *c == b'_';
    let start = at - b[..at].iter().rev().take_while(|c| ident(c)).count();
    let prefix = &b[start..at];
    matches!(prefix.len(), 1 | 2)
        && prefix.iter().all(|c| b"fFrRtT".contains(c))
        && prefix.iter().any(|c| b"fFtT".contains(c))
}

/// How deep f-strings and their fields may nest before this reader gives up
const F_STRING_DEPTH: usize = 32;

/// The byte after the one-line f-string whose quote is at `at`, reading its `{…}` fields
/// as code. `None` if it does not end on this line, or holds what this reader does not
/// know, such as a triple quote, a comment or a quote in a format spec.
fn f_string_end(b: &[u8], at: usize) -> Option<usize> {
    f_string_end_at(b, at, 0)
}

fn f_string_end_at(b: &[u8], at: usize, depth: usize) -> Option<usize> {
    let quote = b[at];
    if depth > F_STRING_DEPTH || b[at..].starts_with(&[quote; 3]) {
        return None;
    }
    let raw = b[..at]
        .iter()
        .rev()
        .take_while(|c| c.is_ascii_alphabetic())
        .any(|c| matches!(c, b'r' | b'R'));
    let mut i = at + 1;
    while i < b.len() {
        match b[i] {
            // `\N{BULLET}` names a character
            b'\\' if !raw && b[i + 1..].starts_with(b"N{") => {
                i += 3 + b[i + 3..].iter().position(|c| *c == b'}')? + 1;
            }
            // `\{` escapes nothing: the `{` still opens a field
            b'\\' if b.get(i + 1) == Some(&b'{') => i += 1,
            b'\\' => i += 2,
            c if c == quote => return Some(i + 1),
            b'{' if b.get(i + 1) == Some(&b'{') => i += 2,
            b'{' => i = f_string_field_end(b, i + 1, depth + 1)?,
            _ => i += 1,
        }
    }
    None
}

/// The byte after the `}` that closes an f-string field whose code starts at `i`.
fn f_string_field_end(b: &[u8], mut i: usize, depth: usize) -> Option<usize> {
    if depth > F_STRING_DEPTH {
        return None;
    }
    let mut nested = 0usize;
    while i < b.len() {
        match b[i] {
            quote @ (b'"' | b'\'') if b[i..].starts_with(&[quote; 3]) => {
                if f_string_prefix(b, i) {
                    return None;
                }
                i += 3;
                while !b[i..].starts_with(&[quote; 3]) {
                    i += if *b.get(i)? == b'\\' { 2 } else { 1 };
                    if i >= b.len() {
                        return None;
                    }
                }
                i += 3;
            }
            b'"' | b'\'' if f_string_prefix(b, i) => i = f_string_end_at(b, i, depth)?,
            quote @ (b'"' | b'\'') => {
                i += 1;
                loop {
                    match b.get(i)? {
                        b'\\' => i += 2,
                        c if *c == quote => break,
                        _ => i += 1,
                    }
                }
                i += 1;
            }
            b'(' | b'[' | b'{' => {
                nested += 1;
                i += 1;
            }
            b')' | b']' => {
                nested = nested.checked_sub(1)?;
                i += 1;
            }
            b'}' if nested == 0 => return Some(i + 1),
            b'}' => {
                nested -= 1;
                i += 1;
            }
            // A conversion or format spec, `{x!r}` or `{x:>{w}}`: text, not code
            b'!' if nested == 0 && b.get(i + 1) != Some(&b'=') => {
                return f_string_spec_end(b, i + 1, depth);
            }
            b':' if nested == 0 => return f_string_spec_end(b, i + 1, depth),
            b'#' => return None,
            _ => i += 1,
        }
    }
    None
}

/// The byte after the `}` that closes a field whose format spec starts at `i`. A spec is
/// text with fields of its own; a quote or backslash in one is beyond this reader.
fn f_string_spec_end(b: &[u8], mut i: usize, depth: usize) -> Option<usize> {
    while i < b.len() {
        match b[i] {
            b'{' => i = f_string_field_end(b, i + 1, depth + 1)?,
            b'}' => return Some(i + 1),
            b'"' | b'\'' | b'\\' => return None,
            _ => i += 1,
        }
    }
    None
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

/// Where a SQL scan is, carried from one line to the next.
#[derive(Clone, PartialEq, Eq)]
enum SqlState {
    Code,
    /// Inside `/* … */`, this many levels deep where comments nest
    BlockComment(usize),
    /// Inside `'…'`, `"…"`, `` `…` `` or `[…]`, which a doubled `close` does not end
    Quote {
        close: u8,
        backslash: bool,
    },
    /// Until this exact text: a `$tag$` dollar quote, an Oracle `q'[…]'` quote, or a
    /// hint or MySQL `/*! … */` comment, which changes what a statement does
    Until(String),
}

/// How one family of SQL dialects reads a line. Every line is read both ways, and only
/// what both take for a comment is cut.
#[derive(Clone, Copy)]
struct SqlDialect {
    /// A backslash hides the next character in `'…'` and `"…"`
    backslash_strings: bool,
    /// `/* /* */ */` is one comment
    nested_comments: bool,
    /// `--` right after code starts a comment only before a space or the line end
    spaced_dashes: bool,
    /// `#` starts a comment
    hash_comments: bool,
    /// `[…]` quotes a name, within one line
    bracket_names: bool,
}

/// The SQL standard and PostgreSQL
const STANDARD_SQL: SqlDialect = SqlDialect {
    backslash_strings: false,
    nested_comments: true,
    spaced_dashes: false,
    hash_comments: false,
    bracket_names: false,
};

/// MySQL and SQL Server
const MYSQL_TSQL: SqlDialect = SqlDialect {
    backslash_strings: true,
    nested_comments: false,
    spaced_dashes: true,
    hash_comments: true,
    bracket_names: true,
};

struct SqlScan {
    dialect: SqlDialect,
    state: SqlState,
    /// After a MySQL `DELIMITER` command, `$$` ends statements instead of quoting
    dollar_quotes: bool,
}

impl SqlScan {
    fn new(dialect: SqlDialect) -> Self {
        Self {
            dialect,
            state: SqlState::Code,
            dollar_quotes: true,
        }
    }

    fn in_text(&self) -> bool {
        matches!(self.state, SqlState::Quote { .. } | SqlState::Until(_))
    }

    /// Whether both readings stand at the same place. Whether a backslash escapes only
    /// matters once one ends a string where the other does not.
    fn agrees(&self, other: &Self) -> bool {
        match (&self.state, &other.state) {
            (SqlState::Quote { close: a, .. }, SqlState::Quote { close: b, .. }) => a == b,
            (a, b) => a == b,
        }
    }

    /// The line without its comments, leaving the state where the line ends.
    fn line(&mut self, line: &str) -> String {
        let dialect = self.dialect;
        let bytes = line.as_bytes();
        let len = bytes.len();
        let mut out = String::with_capacity(len);
        // Start of the text kept since the last comment
        let mut kept_from = (!matches!(self.state, SqlState::BlockComment(_))).then_some(0);
        let mut i = 0;
        while i < len {
            let byte = bytes[i];
            let next = bytes.get(i + 1).copied();
            match &mut self.state {
                SqlState::BlockComment(depth) => {
                    if byte == b'*' && next == Some(b'/') {
                        *depth -= 1;
                        i += 2;
                        if *depth == 0 {
                            self.state = SqlState::Code;
                            kept_from = Some(i);
                        }
                    } else if byte == b'/' && next == Some(b'*') && dialect.nested_comments {
                        *depth += 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                SqlState::Until(close) => match line[i..].find(close.as_str()) {
                    Some(at) => {
                        i += at + close.len();
                        self.state = SqlState::Code;
                    }
                    None => i = len,
                },
                SqlState::Quote { close, backslash } => {
                    let close = *close;
                    if byte == b'\\' && *backslash {
                        i += 2;
                    } else if byte != close {
                        i += 1;
                    } else if next == Some(close) {
                        i += 2;
                    } else {
                        self.state = SqlState::Code;
                        i += 1;
                    }
                }
                SqlState::Code => {
                    let prefix =
                        |at: usize, letters: &[u8]| at >= 1 && letters.contains(&bytes[at - 1]);
                    let comment = |out: &mut String, kept_from: &mut Option<usize>| {
                        if let Some(from) = kept_from.take() {
                            out.push_str(&line[from..i]);
                        }
                    };
                    match byte {
                        b'\'' => {
                            let q_quote = prefix(i, b"qQ")
                                && (sql_word_start(bytes, i - 1)
                                    || prefix(i - 1, b"nN") && sql_word_start(bytes, i - 2));
                            // Any delimiter but a space; only ASCII ones are read here
                            if let (true, Some(open)) = (q_quote, next.filter(u8::is_ascii_graphic))
                            {
                                let close = match open {
                                    b'[' => b']',
                                    b'{' => b'}',
                                    b'(' => b')',
                                    b'<' => b'>',
                                    other => other,
                                };
                                self.state = SqlState::Until(format!("{}'", close as char));
                                i += 2;
                                continue;
                            }
                            // PostgreSQL `E'…'` has backslash escapes in every dialect
                            let e_string = prefix(i, b"eE") && sql_word_start(bytes, i - 1);
                            self.state = SqlState::Quote {
                                close: b'\'',
                                backslash: e_string || dialect.backslash_strings,
                            };
                            i += 1;
                        }
                        b'"' => {
                            self.state = SqlState::Quote {
                                close: b'"',
                                backslash: dialect.backslash_strings,
                            };
                            i += 1;
                        }
                        b'`' => {
                            self.state = SqlState::Quote {
                                close: b'`',
                                backslash: false,
                            };
                            i += 1;
                        }
                        b'[' if dialect.bracket_names => {
                            self.state = SqlState::Quote {
                                close: b']',
                                backslash: false,
                            };
                            i += 1;
                        }
                        b'$' => match sql_dollar_tag(line, i).filter(|_| self.dollar_quotes) {
                            Some(tag) => {
                                i += tag.len();
                                self.state = SqlState::Until(tag.to_string());
                            }
                            None => i += 1,
                        },
                        b'-' if next == Some(b'-') => {
                            // `5--3` subtracts in MySQL
                            let after_code = !line[..i].trim().is_empty();
                            let spaced = bytes.get(i + 2).is_none_or(u8::is_ascii_whitespace);
                            if dialect.spaced_dashes && after_code && !spaced {
                                i += 2;
                                continue;
                            }
                            comment(&mut out, &mut kept_from);
                            break;
                        }
                        b'#' if dialect.hash_comments => {
                            comment(&mut out, &mut kept_from);
                            break;
                        }
                        b'/' if next == Some(b'*') => {
                            if matches!(bytes.get(i + 2), Some(b'!' | b'+')) {
                                self.state = SqlState::Until("*/".into());
                                i += 3;
                            } else {
                                comment(&mut out, &mut kept_from);
                                self.state = SqlState::BlockComment(1);
                                i += 2;
                            }
                        }
                        _ => i += 1,
                    }
                }
            }
        }
        if let Some(from) = kept_from {
            out.push_str(&line[from.min(len)..]);
        }
        // A bracketed name does not go on past its line
        if matches!(self.state, SqlState::Quote { close: b']', .. }) {
            self.state = SqlState::Code;
        }
        out
    }
}

/// A byte that can be part of a name, so `E'`, `q'` or `$tag$` right after one is not a
/// string prefix
fn sql_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || byte >= 0x80
}

/// Whether `bytes[at]` is a word on its own (nothing that names a thing before it)
fn sql_word_start(bytes: &[u8], at: usize) -> bool {
    at == 0 || !sql_name_byte(bytes[at - 1])
}

/// The `$tag$` opening a dollar quote at `at`, if any. `$1` is a parameter.
fn sql_dollar_tag(line: &str, at: usize) -> Option<&str> {
    let bytes = line.as_bytes();
    if !sql_word_start(bytes, at) {
        return None;
    }
    let mut end = at + 1;
    if bytes
        .get(end)
        .is_some_and(|&b| b.is_ascii_alphabetic() || b == b'_' || b >= 0x80)
    {
        while bytes
            .get(end)
            .is_some_and(|&b| b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80)
        {
            end += 1;
        }
    }
    (bytes.get(end) == Some(&b'$')).then(|| &line[at..=end])
}

/// The `COPY … FROM stdin;` that pg_dump writes, or psql's `\copy … from stdin`, before
/// rows of data, which end at `\.`
fn opens_copy_data(line: &str) -> bool {
    let line = line.trim().to_ascii_lowercase();
    (line.starts_with("copy ") && line.ends_with(';') || line.starts_with("\\copy "))
        && line.contains(" from stdin")
}

/// The delimiter of a MySQL client command such as `DELIMITER $$`, its first word after
/// `DELIMITER`, with no quote, comma or bracket. A column or an option named `delimiter`
/// is not one, and changes nothing unless its next word holds a `$`.
fn delimiter_command(line: &str) -> Option<&str> {
    let mut words = line.split_whitespace();
    let (word, delimiter) = (words.next()?, words.next()?);
    (word.eq_ignore_ascii_case("delimiter")
        && !delimiter.contains(['\'', '"', '`', ',', '(', ')', '[', ']']))
    .then_some(delimiter)
}

/// Removes `--`, `#` and `/* */` comments outside strings, quoted names and dollar
/// quotes. Each line is read as standard SQL and PostgreSQL read it, and as MySQL and SQL
/// Server do; only what both read as a comment is cut, and a line they read differently
/// is kept whole. Lines in or across a string come through as they are. Once the two
/// readings disagree on where a string or comment ends, nothing more is cut. A comment
/// that never ends means something was misread, so the lines it would hide are kept.
fn strip_sql_comments(
    lines: &[&str],
    start_line_num: usize,
    strength: FilterStrength,
    verbatim: &mut HashSet<usize>,
) -> (Stripped, Option<usize>) {
    let mut results: Vec<(usize, Option<String>)> = Vec::with_capacity(lines.len());
    let mut scans = [SqlScan::new(STANDARD_SQL), SqlScan::new(MYSQL_TSQL)];
    let mut agree = true;
    let mut copy_data = false;
    // Where the open block comment began, as an index into `results`
    let mut comment_start: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        let line_num = start_line_num + idx;
        let raw = || Some(line.to_string());
        if !agree {
            results.push((line_num, raw()));
            continue;
        }
        if copy_data {
            verbatim.insert(line_num);
            results.push((line_num, raw()));
            copy_data = *line != r"\.";
            continue;
        }
        let started_in_text = scans[0].in_text();
        let in_comment = matches!(scans[0].state, SqlState::BlockComment(_));
        // With `$$` ending statements, `$$` quotes nothing. The line is read as any other
        let delimiter = delimiter_command(line).filter(|_| !started_in_text && !in_comment);
        if delimiter.is_some_and(|delimiter| delimiter.contains('$')) {
            for scan in &mut scans {
                scan.dollar_quotes = false;
            }
        }
        let standard = scans[0].line(line);
        let other = scans[1].line(line);
        if !scans[0].agrees(&scans[1]) {
            agree = false;
            results.push((line_num, raw()));
            continue;
        }
        let ended = match scans[0].state {
            SqlState::BlockComment(_) => {
                comment_start.get_or_insert(results.len());
                None
            }
            _ => comment_start.take(),
        };
        if started_in_text || scans[0].in_text() {
            verbatim.insert(line_num);
            results.push((line_num, raw()));
        } else if standard != other {
            results.push((line_num, raw()));
        } else {
            results.push((line_num, shown(line, standard, strength)));
        }
        if let Some(start) = ended {
            keep_comment_beside_code(&mut results[start..], &lines[start..], strength);
        }
        if scans[0].state == SqlState::Code && opens_copy_data(line) {
            copy_data = true;
        }
    }
    if let Some(start) = comment_start {
        restore(&mut results[start..], &lines[start..]);
    }

    // After a disagreement every line is kept as it is
    (results, comment_start.filter(|_| agree))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept_lines(items: &[FilteredItem]) -> Vec<String> {
        items
            .iter()
            .filter_map(|it| match it {
                FilteredItem::Line { text, cut: 0, .. } => Some(text.clone()),
                FilteredItem::Line { text, cut, .. } => Some(format!("{text} … [+{cut} chars]")),
                FilteredItem::Omitted { .. } => None,
            })
            .collect()
    }

    /// The lines without their comments, as an aggressive read shows them. A minimal read
    /// shows each of these lines whole.
    fn code_lines(lang: Language, lines: &[&str]) -> Vec<String> {
        assert_minimal_keeps_whole_lines(lang, lines);
        kept_lines(&filter_lines(
            lines,
            1,
            1..lines.len() + 1,
            lang,
            FilterStrength::Aggressive,
        ))
    }

    /// Everything a minimal read shows is a line as the file has it, and no line that is
    /// only an ordinary comment (`DROP`) is shown.
    fn assert_minimal_keeps_whole_lines(lang: Language, lines: &[&str]) {
        let shown = |strength| -> Vec<(usize, String)> {
            filter_lines(lines, 1, 1..lines.len() + 1, lang, strength)
                .into_iter()
                .filter_map(|item| match item {
                    FilteredItem::Line { num, text, .. } => Some((num, text)),
                    FilteredItem::Omitted { .. } => None,
                })
                .collect()
        };
        let (minimal, code) = (
            shown(FilterStrength::Minimal),
            shown(FilterStrength::Aggressive),
        );
        for (num, _) in &code {
            assert!(minimal.iter().any(|line| line.0 == *num), "line {num}");
        }
        for (num, text) in minimal {
            let source = lines[num - 1];
            let mut whole = source.trim_end().to_string();
            cut_long_line(&mut whole);
            assert!(text == source || text == whole, "line {num}: {text}");
            assert!(
                !text.contains("DROP") || code.iter().any(|line| line.0 == num),
                "line {num}: {text}"
            );
        }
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
        let min = filter_lines(
            &lines,
            1,
            1..lines.len() + 1,
            Language::Rust,
            FilterStrength::Minimal,
        );
        let min_text = kept_lines(&min).join("\n");
        assert!(min_text.contains("//! Module doc kept in minimal"));
        assert!(min_text.contains("/// Function doc kept in minimal"));
        assert!(!min_text.contains("regular comment stripped"));
        assert!(
            min_text.contains(lines[3..].join("\n").as_str()),
            "{min_text}"
        );

        let agg = filter_lines(
            &lines,
            1,
            1..lines.len() + 1,
            Language::Rust,
            FilterStrength::Aggressive,
        );
        let agg_text = kept_lines(&agg).join("\n");
        assert!(!agg_text.contains("Module doc"));
        assert!(!agg_text.contains("Function doc"));
        assert!(!agg_text.contains("trailing comment"));
        assert!(agg_text.contains("pub fn parse<'a>(s: &'a str) -> &'a str {"));
        assert!(agg_text.contains("let empty =  s;"));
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
        let items = filter_lines(
            &lines,
            1,
            1..lines.len() + 1,
            Language::TypeScript,
            FilterStrength::Minimal,
        );
        let text = code_lines(Language::TypeScript, &lines).join("\n");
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

    /// Lines of code whose strings look like comments, and comments beside them.
    fn assert_code_kept(lang: Language, lines: &[&str]) {
        let text = code_lines(lang, lines).join("\n");
        for line in lines {
            let code = line.split("// DROP").next().unwrap().trim_end();
            assert!(text.contains(code), "{code}\n{text}");
        }
        assert!(!text.contains("DROP"), "{text}");
    }

    #[test]
    fn text_inside_interpolated_text_is_not_a_comment() {
        assert_code_kept(
            Language::TypeScript,
            &[
                "const u = `x ${b ? `http://one.example/a` : `y`} z`; // DROP",
                "const v = `${{ a: `//${1}` }.a}//`; // DROP",
                "const w = 1; // DROP",
            ],
        );
        assert_code_kept(
            Language::Swift,
            &[
                "let u = \"\\(base ?? \"http://one.example\")/a\" // DROP",
                "let v = #\"\\#(base ?? \"//\") \\(no // text)\"# // DROP",
                "let w = 1 // DROP",
            ],
        );
    }

    #[test]
    fn a_backslash_escapes_nothing_in_a_go_raw_string() {
        assert_code_kept(
            Language::Go,
            &["sep := `\\` // DROP", "url := `http://` // DROP"],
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
            let text = code_lines(lang, &lines).join("\n");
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
        let text = code_lines(Language::Sql, &lines).join("\n");
        assert!(!text.contains("header comment"));
        assert!(!text.contains("inline block"));
        assert!(!text.contains("multi-line"));
        assert!(!text.contains("trailing"));
        assert!(text.contains("'it''s -- not a comment'"));
        assert!(text.contains("FROM users;"));
    }

    #[test]
    fn sql_quotes_hide_comment_markers() {
        let lines = [
            "-- DROP header",
            r#"INSERT INTO "audit--log" (msg) VALUES (1); -- DROP trailing"#,
            "SELECT $$ -- inside dollar quote $$; -- DROP",
            "SELECT $fn$ /* not a comment */ $$ -- $fn$ AS body;",
            "SELECT [a--b], `c--d` FROM t; -- DROP",
            r#"SELECT "say ""--hi""" FROM t;"#,
            "SELECT $1 FROM t -- DROP: a parameter, not a dollar quote",
            "SELECT a$b$ -- DROP: `$` inside a name",
            r"SELECT E'it\'s -- here' FROM t; -- DROP",
            "SELECT q'[it's -- here]', Q'{x}' FROM dual; -- DROP",
            "SELECT /*+ INDEX(t i) */ * FROM t /* DROP */;",
            "/*!40101 SET NAMES utf8 */;",
            "------------------------------",
            "SELECT 5 - -3; -- DROP",
        ];
        assert_eq!(
            code_lines(Language::Sql, &lines),
            [
                r#"INSERT INTO "audit--log" (msg) VALUES (1);"#,
                "SELECT $$ -- inside dollar quote $$;",
                "SELECT $fn$ /* not a comment */ $$ -- $fn$ AS body;",
                // SQL Server reads `[a--b]` as a name, others read `--` as a comment
                "SELECT [a--b], `c--d` FROM t; -- DROP",
                r#"SELECT "say ""--hi""" FROM t;"#,
                "SELECT $1 FROM t",
                "SELECT a$b$",
                r"SELECT E'it\'s -- here' FROM t;",
                "SELECT q'[it's -- here]', Q'{x}' FROM dual;",
                "SELECT /*+ INDEX(t i) */ * FROM t ;",
                "/*!40101 SET NAMES utf8 */;",
                "SELECT 5 - -3;",
            ]
        );
    }

    #[test]
    fn sql_multiline_strings_are_verbatim() {
        for (open, close) in [
            ("INSERT INTO docs VALUES ('Release notes", "');"),
            (r#"SELECT "multi"#, r#"line" FROM t;"#),
            ("CREATE FUNCTION f() RETURNS int AS $$", "$$ LANGUAGE sql;"),
            (
                "CREATE FUNCTION f() RETURNS int AS $body$ $$",
                "$x$ $body$;",
            ),
            ("SELECT q'<a", "b>' FROM dual;"),
        ] {
            assert_multiline_form_kept(Language::Sql, "--", open, close);
        }
        // `/*` inside a string opens no comment
        let lines = [
            "COMMENT ON TABLE imports IS 'Loads files",
            "matching data/*.csv from the bucket';",
            "SELECT 1; -- DROP",
            "SELECT 2;",
        ];
        assert_bodies_kept(Language::Sql, &lines, &[1, 2]);
        assert_eq!(
            code_lines(Language::Sql, &lines)[2..],
            ["SELECT 1;", "SELECT 2;"]
        );
    }

    fn sql_kept(lines: &[&str]) -> Vec<String> {
        code_lines(Language::Sql, lines)
    }

    #[test]
    fn sql_lines_dialects_read_differently_are_kept_whole() {
        // A backslash before a quote ends a string in standard SQL but not in MySQL; a
        // `/*` inside a comment nests in PostgreSQL but not in MySQL; `5--3` and `#` are
        // comments in one and code in the other; `[…]` names a column in SQL Server only
        for trap in [
            r"SELECT 'it\'s -- here' FROM t; -- kept",
            r#"SELECT "it\"s -- here" FROM t; -- kept"#,
            "/* outer /* inner */ SELECT 1; */ -- kept",
            "SELECT 5--3; -- kept",
            "SELECT data #>> '{a}' FROM t; -- kept",
            "SELECT [a--b] FROM t; -- kept",
        ] {
            let lines = [
                "-- DROP before",
                "SELECT 0;",
                trap,
                "-- DROP after",
                "SELECT 1;",
            ];
            assert_eq!(sql_kept(&lines), ["SELECT 0;", trap, "SELECT 1;"], "{trap}");
        }
        // An even run of backslashes cannot hide the closing quote
        let lines = [r"SELECT 'C:\\' AS p; -- DROP", "-- DROP", "SELECT 1;"];
        assert_eq!(sql_kept(&lines), [r"SELECT 'C:\\' AS p;", "SELECT 1;"]);
    }

    #[test]
    fn sql_after_the_readings_part_ways_nothing_is_cut() {
        for lines in [
            // The string ends here in standard SQL, and goes on in MySQL
            &[r"SELECT 'C:\'", "-- kept", "FROM t; -- kept", "SELECT 1;"][..],
            // A comment with an apostrophe in MySQL is a string in standard SQL
            &[
                "# Don't run this on production",
                "INSERT INTO imports VALUES (1, 'data/*.csv');",
                "CREATE TABLE t (id int);",
                "-- kept",
                "SELECT 1;",
            ],
            // The first `*/` ends the comment in MySQL only; its first line is kept too
            &["/* outer", "/* inner */", "SELECT 1;", "*/", "-- kept"],
        ] {
            assert_eq!(sql_kept(lines), lines, "{lines:?}");
        }
        // The rest is still shortened where the output says so
        let long = format!("('{}'),", "x".repeat(600));
        let lines = [r"INSERT INTO t VALUES ('a\'", long.as_str(), "('b');"];
        let kept = sql_kept(&lines);
        assert!(kept[1].ends_with("… [+365 chars]"), "{kept:?}");
    }

    #[test]
    fn sql_dumps_and_client_commands() {
        // pg_dump rows are data, not SQL, up to `\.`
        let lines = [
            "COPY public.people (id, name) FROM stdin;",
            "1\tSean O'Brien",
            "2\t-- not a comment /*",
            r"\.",
            "ALTER TABLE routes ADD CONSTRAINT c CHECK ((path <> '/admin/*'::text));",
            "-- DROP",
            "CREATE INDEX i ON t (a);",
            "GRANT SELECT ON t TO r;",
        ];
        let mut expected = lines.to_vec();
        expected.remove(5);
        assert_eq!(sql_kept(&lines), expected);
        assert_bodies_kept(Language::Sql, &lines, &[2, 3]);
        // After MySQL's `DELIMITER $$`, `$$` ends a statement instead of quoting
        let lines = [
            "DELIMITER $$",
            "CREATE PROCEDURE p()",
            "BEGIN",
            "  -- DROP",
            "  SELECT 1;",
            "END $$",
            "DELIMITER ;",
            "-- DROP",
            "SELECT 2;",
        ];
        let expected: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|l| !l.contains("DROP"))
            .collect();
        assert_eq!(sql_kept(&lines), expected);
        // A COPY option or a column named `delimiter` is not MySQL's command, so `$$`
        // still quotes after it
        for named in [
            "  DELIMITER ','",
            "  delimiter char(1) NOT NULL DEFAULT ','",
            "  delimiter text",
        ] {
            let lines = [
                "CREATE TABLE t (",
                named,
                ");",
                "COMMENT ON TABLE t IS $$Don't edit by hand$$;",
                "INSERT INTO help (body) VALUES ('Steps:",
                "-- step one: back up",
                "-- step two: migrate",
                "');",
                "-- DROP",
                "SELECT 1;",
            ];
            let expected: Vec<&str> = lines.iter().copied().filter(|l| *l != "-- DROP").collect();
            assert_eq!(sql_kept(&lines), expected, "{named}");
        }
        // The mysql client allows it indented, and with more after it
        for command in ["  DELIMITER $$", "DELIMITER $$ -- for the procedure"] {
            let lines = [
                command,
                "CREATE PROCEDURE help()",
                "BEGIN",
                "  SELECT 'Run with $$ as the delimiter:",
                "-- step 1: back up",
                "-- step 2: migrate';",
                "END $$",
                "DELIMITER ;",
            ];
            let kept = sql_kept(&lines);
            assert!(
                kept.iter().any(|l| l == "-- step 1: back up"),
                "{command}: {kept:?}"
            );
            assert!(
                kept.iter().any(|l| l == "-- step 2: migrate';"),
                "{command}: {kept:?}"
            );
        }
        // A column named `delimiter` with a quote after it is still read
        let lines = [
            "CREATE TABLE t (",
            "  delimiter varchar DEFAULT ''''",
            ");",
            "INSERT INTO help VALUES ('a",
            "-- kept",
            "');",
        ];
        assert_eq!(sql_kept(&lines), lines);
        // `DELIMITER //` leaves dollar quotes alone
        let lines = [
            "DELIMITER //",
            "SELECT $$ -- kept $$; -- DROP",
            "DELIMITER ;",
        ];
        assert_eq!(
            sql_kept(&lines),
            ["DELIMITER //", "SELECT $$ -- kept $$;", "DELIMITER ;"]
        );
        // psql's `\copy` rows are data too
        let lines = [
            r"\copy people (id, name) from stdin",
            "1\tSean O'Brien",
            r"\.",
            "INSERT INTO help VALUES ('a",
            "-- kept",
            "');",
        ];
        assert_eq!(sql_kept(&lines), lines);
        // PostgreSQL arrays are not SQL Server names
        let lines = [
            "INSERT INTO grids (cells) VALUES (ARRAY[[1,2],[3,4]]);",
            "UPDATE users SET slug = regexp_replace(name, '[^a-z0-9]+', '-', 'g');",
            "INSERT INTO imports (pattern) VALUES ('data/*.csv');",
            "-- DROP",
            "CREATE TABLE audit (id bigint PRIMARY KEY);",
            "GRANT SELECT ON audit TO reporting;",
        ];
        let expected: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|l| !l.contains("DROP"))
            .collect();
        assert_eq!(sql_kept(&lines), expected);
        // A multibyte q-quote delimiter is read as a plain string, without a panic
        let lines = ["SELECT q'«déjà vu»' FROM dual; -- DROP", "SELECT 1;"];
        assert_eq!(
            sql_kept(&lines),
            ["SELECT q'«déjà vu»' FROM dual;", "SELECT 1;"]
        );
        // A comment that never ends hides nothing
        let lines = [
            "SELECT 1; /* never closed",
            "CREATE TABLE x (id int);",
            "SELECT 2;",
        ];
        assert_eq!(sql_kept(&lines), lines);
    }

    #[test]
    fn sql_fragments_never_panic_or_hide_the_last_line() {
        // Every three fragments, multibyte text included, on two lines of a file: no
        // panic, every kept line is the file's line or that line with parts cut out, and
        // the last line, which nothing after it can close a comment around, is kept
        let parts = [
            "é", "'", "''", "\"", "`", "[", "]", "$", "$$", "$é$", "$1", "E'", r"E'\", "q'", "q'[",
            "]'", "«", "--", "--x", "-- ü", "#", "/*", "*/", "/*+", r"\", r"\'", " ", "x",
        ];
        for a in parts {
            for b in parts {
                for c in parts {
                    let line = format!("{a}{b}{c}");
                    let lines = [line.as_str(), "x é -- y", line.as_str(), "SELECT keep;"];
                    for strength in [FilterStrength::Minimal, FilterStrength::Aggressive] {
                        let items =
                            filter_lines(&lines, 1, 1..lines.len() + 1, Language::Sql, strength);
                        let last = items.iter().any(|item| {
                            matches!(item, FilteredItem::Line { text, .. } if text == "SELECT keep;")
                        });
                        assert!(last, "{lines:?}: {items:?}");
                        for item in items {
                            if let FilteredItem::Line { num, text, .. } = item {
                                let source = lines[num - 1];
                                let mut rest = source;
                                for ch in text.chars() {
                                    let at = rest.find(ch).unwrap_or_else(|| {
                                        panic!("{text:?} is not from {source:?}")
                                    });
                                    rest = &rest[at + ch.len_utf8()..];
                                }
                            }
                        }
                    }
                }
            }
        }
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
        let min = filter_lines(
            &lines,
            1,
            1..lines.len() + 1,
            Language::Python,
            FilterStrength::Minimal,
        );
        let min_text = kept_lines(&min).join("\n");
        assert!(!min_text.contains("regular comment"));
        assert!(min_text.contains("# TODO: keep in minimal"));
        assert!(min_text.contains("# FIXME: also keep in minimal"));
        assert!(min_text.contains("# not a comment inside triple single quotes"));
        assert!(min_text.contains("x = 1  # trailing comment"));
        let code = code_lines(Language::Python, &lines);
        assert_eq!(code.last().unwrap(), "x = 1");
    }

    #[test]
    fn python_strings_go_on_after_a_backslash() {
        let mut lines = vec![
            "a = 'one \\",
            "# in the string \\",
            "\"\"\" too'  # KEPT",
            "# DROP",
            "b = \"x\\\\\"",
            "# DROP",
            "c = 1 + \\",
            "  2",
            "# DROP \\",
            "# DROP",
            "d = 'not closed",
            "# DROP",
            "e = f'{x} \\",
            "# in the f-string'",
            "# DROP",
            "f = 'x \\",
            "def\"', \"\"\"\\",
            "# in the docstring",
            "\"\"\"",
        ];
        for strength in [FilterStrength::Minimal, FilterStrength::Aggressive] {
            let items = filter_lines(&lines, 1, 1..lines.len() + 1, Language::Python, strength);
            let kept: Vec<_> = lines
                .iter()
                .filter(|l| !l.starts_with("# DROP"))
                .copied()
                .collect();
            assert_eq!(kept_lines(&items), kept, "{strength:?}");
        }
        // A last line that ends in the middle of one
        lines.truncate(2);
        assert_eq!(code_lines(Language::Python, &lines), lines);
    }

    #[test]
    fn slashes_between_jsx_tags_are_text() {
        let lines = [
            "function A() {",
            "  // DROP",
            "  return (",
            "    // DROP",
            "    <p",
            "      a=\"b\"",
            "    >",
            "      // on the page",
            "",
            "      and so is this",
            "      // here",
            "      see",
            "      // there",
            "",
            "      // and there",
            "    </p>",
            "  );",
            "  // DROP",
            "}",
            "type B = Array<string>",
            "// DROP",
            "const c = (d: E) =>",
            "// DROP",
            "  d;",
            "  <p>",
            "    {page}",
            "    // {total}",
            "    <b>x</b>",
            "    Hello {name}",
            "    // text",
            "  </p>;",
            "// DROP",
        ];
        for strength in [FilterStrength::Minimal, FilterStrength::Aggressive] {
            let items = filter_lines(
                &lines,
                1,
                1..lines.len() + 1,
                Language::TypeScript,
                strength,
            );
            let shown = kept_lines(&items);
            let text = |lines: &mut dyn Iterator<Item = &str>| -> Vec<String> {
                let lines = lines.filter(|l| !l.is_empty() && !l.contains("DROP"));
                lines.map(str::to_string).collect()
            };
            let shown = text(&mut shown.iter().map(String::as_str));
            assert_eq!(shown, text(&mut lines.iter().copied()), "{strength:?}");
        }
    }

    #[test]
    fn a_comment_between_jsx_tags_is_no_text() {
        for open in ["{/*", "{/* <Old>"] {
            let lines = [
                "<div>",
                "  <New />",
                open,
                "  <Old a={b} />",
                "  // c",
                "*/}",
                "</div>",
            ];
            let items = filter_lines(
                &lines,
                1,
                1..8,
                Language::TypeScript,
                FilterStrength::Aggressive,
            );
            assert_eq!(
                kept_lines(&items),
                ["<div>", "  <New />", "{", "}", "</div>"]
            );
            let items = filter_lines(
                &lines,
                1,
                1..8,
                Language::TypeScript,
                FilterStrength::Minimal,
            );
            assert_eq!(kept_lines(&items), lines);
        }
    }

    #[test]
    fn a_comment_after_a_tag_or_with_a_tag_in_it_starts_no_jsx_text() {
        let aggressive = |lines: &[&str]| {
            let shown = 1..lines.len() + 1;
            let strength = FilterStrength::Aggressive;
            kept_lines(&filter_lines(
                lines,
                1,
                shown,
                Language::TypeScript,
                strength,
            ))
        };
        let lines = [
            "const a = b",
            "  ? <A /> /* one:",
            "     two",
            "     // three */",
            "  : <B />;",
        ];
        assert_eq!(
            aggressive(&lines),
            ["const a = b", "  ? <A />", "  : <B />;"]
        );
        let lines = ["/**", " * By A <a@b.c>", " */", "", "// DROP", "f();"];
        let items = filter_lines(
            &lines,
            1,
            1..7,
            Language::JavaScript,
            FilterStrength::Minimal,
        );
        assert!(!kept_lines(&items).concat().contains("DROP"));
        assert_eq!(aggressive(&["<b>src/**/*.ts</b>"]), ["<b>src/**/*.ts</b>"]);
    }

    #[test]
    fn only_python_docstrings_are_left_out() {
        let lines = [
            "\"\"\"DROP\"\"\"  # DROP",
            "def main(cur, name):",
            "    \"\"\"",
            "    DROP \\\"\"\"",
            "    DROP",
            "    \"\"\"",
            "    cur.execute(",
            "        \"\"\"",
            "        DELETE FROM users",
            "        \"\"\", (name,))",
            "    run([",
            "        '''echo hi''', name], check=True)",
            "    \"\"\"a {}",
            "    b\"\"\".format(1)",
            "    x = f\"{a[\"\"\"b\"\"\"]}\"",
            "    # DROP",
            "    y = (\")\",  # DROP",
            "        1)",
            "    '''DROP",
            "    # DROP '''",
            "    \"\"\"not closed",
            "    return 1",
        ];
        let items = filter_lines(
            &lines,
            1,
            1..23,
            Language::Python,
            FilterStrength::Aggressive,
        );
        let shown = kept_lines(&items);
        let expected: Vec<String> = [2, 7, 8, 9, 10, 11, 12, 13, 14, 15, 17, 18, 21, 22]
            .iter()
            .map(|num: &usize| lines[num - 1].replace("  # DROP", ""))
            .collect();
        assert_eq!(shown, expected);
    }

    #[test]
    fn python_f_string_fields_are_code_that_can_hold_strings() {
        let lines = [
            "x = f\"{\"#\"} keep\"  # DROP",
            "y = f'{d['k']} #1'  # DROP",
            "z = rf\"{a!r:>{w}} {{#}}\" + F'{f\"{'#'}\"}'",
            "t = f\"{x:'#'}\"",
            "u = 1  # DROP",
            "elif_ = \"#\"  # DROP",
            "w = f\"{a:'>3}\" + h('}') + \"  #  not comment\"",
            "z = rf\"\\{d[\"#\"]}\"  # DROP",
            "n = f\"\\N{BULLET} {x:#x} {y!r:>{w}} {a != b}\"  # DROP",
            "HELP = f\"{v:'>3}\" + \"\"\"",
            "# Usage",
            "#   tool run --fast",
            "\"\"\"",
            "y = 1  # DROP",
        ];
        assert_eq!(
            code_lines(Language::Python, &lines),
            [
                "x = f\"{\"#\"} keep\"",
                "y = f'{d['k']} #1'",
                "z = rf\"{a!r:>{w}} {{#}}\" + F'{f\"{'#'}\"}'",
                // A quote in a format spec is beyond the reader: kept whole
                "t = f\"{x:'#'}\"",
                "u = 1",
                "elif_ = \"#\"",
                "w = f\"{a:'>3}\" + h('}') + \"  #  not comment\"",
                "z = rf\"\\{d[\"#\"]}\"",
                "n = f\"\\N{BULLET} {x:#x} {y!r:>{w}} {a != b}\"",
                "HELP = f\"{v:'>3}\" + \"\"\"",
                "# Usage",
                "#   tool run --fast",
                "\"\"\"",
                "y = 1",
            ]
        );
    }

    #[test]
    fn deeply_nested_f_strings_do_not_overflow_the_stack() {
        let line = format!("x = {}", "f\"{".repeat(200_000));
        let lines = [line.as_str(), "y = 1  # c"];
        let kept = code_lines(Language::Python, &lines);
        assert!(kept == [line.as_str(), "y = 1"]);
    }

    #[test]
    fn python_fragments_never_panic_or_hide_the_last_line() {
        let bits = [
            "f\"", "\"", "'", "{", "}", "{{", "#", "\\", "rf'", "\"\"\"", "x", "é", "(", "]",
        ];
        for a in bits {
            for b in bits {
                for c in bits {
                    let line = format!("v = {a}{b}{c}");
                    let lines = [line.as_str(), "keep = 1"];
                    for strength in [FilterStrength::Minimal, FilterStrength::Aggressive] {
                        let items =
                            filter_lines(&lines, 1, 1..lines.len() + 1, Language::Python, strength);
                        let kept = kept_lines(&items);
                        assert!(kept.iter().any(|l| l == "keep = 1"), "{line:?}: {kept:?}");
                    }
                }
            }
        }
    }

    /// Every body line must come through untouched, comments around it must not.
    fn assert_bodies_kept(lang: Language, lines: &[&str], body: &[usize]) {
        let text = code_lines(lang, lines).join("\n");
        assert!(!text.contains("DROP"), "{text}");
        for strength in [FilterStrength::Minimal, FilterStrength::Aggressive] {
            let items = filter_lines(lines, 1, 1..lines.len() + 1, lang, strength);
            for &num in body {
                let kept = items.iter().find_map(|it| match it {
                    FilteredItem::Line { num: n, text, .. } if *n == num => Some(text.as_str()),
                    _ => None,
                });
                assert_eq!(kept, Some(lines[num - 1]), "{strength:?} line {num}");
            }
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
        let items = filter_lines(
            &lines,
            1,
            1..lines.len() + 1,
            Language::Yaml,
            FilterStrength::Minimal,
        );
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
        for (ext, open, close) in [
            ("cpp", "auto a = R\"(", ")\";"),
            ("cpp", "f(u8R\"x(say \"hi\")\"", ")y\" )x\");"),
            ("mm", "auto a = LR\"--(\\", "\\)--\";"),
            ("cs", "var a = @\"C:\\", "say \"\"hi\"\" \\\";"),
            ("cs", "var a = $@\"{d[\"k\"]} {{", "{x:dd//MM}\";"),
            ("cs", "var a = @$\"", "\";"),
            ("cs", "var a = \"\"\"\"", "\\\"\"\" \\\"\"\"\";"),
            ("cs", "var a = $$\"\"\"{", "{{d[\"k\"]}} } \\\"\"\";"),
            ("java", "String a = \"\"\"", "\\\"\"\" // text \"\"\";"),
        ] {
            assert_multiline_form_kept(Language::from_ext(ext), "//", open, close);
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
            filter_lines(
                &[line.as_str()],
                1,
                1..2,
                Language::Yaml,
                FilterStrength::Minimal,
            );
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
        assert_eq!(code_lines(Language::Shell, &lines)[2], r"echo c\\");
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
        let items = filter_lines(
            &lines,
            1,
            1..lines.len() + 1,
            Language::Shell,
            FilterStrength::Aggressive,
        );
        assert_eq!(kept_lines(&items).last().unwrap(), "x=1");
    }

    #[test]
    fn long_line_truncation_respects_utf8_boundaries() {
        let long = "é".repeat(300); // 600 bytes > LONG_LINE_THRESHOLD (500)
        let lines = [long.as_str()];
        let items = filter_lines(
            &lines,
            1,
            1..lines.len() + 1,
            Language::Generic,
            FilterStrength::Minimal,
        );
        let text = kept_lines(&items).join("\n");
        assert!(text.ends_with("… [+180 chars]"), "{text}");
        assert!(text.len() < long.len());
    }
}
