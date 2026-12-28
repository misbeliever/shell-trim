use super::compact_signature;

pub(super) fn outline_python(lines: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut import_start: Option<usize> = None;
    let mut import_end = 0;
    let mut import_count = 0;

    let flush_imports = |out: &mut Vec<String>,
                         import_start: &mut Option<usize>,
                         import_end: usize,
                         import_count: &mut usize| {
        if let Some(start) = import_start.take() {
            let range = if start == import_end {
                format!("L{}", start + 1)
            } else {
                format!("L{}-{}", start + 1, import_end + 1)
            };
            out.push(format!("{range:>11}| # {} imports", *import_count));
            *import_count = 0;
        }
    };

    let read = read_statements(lines).lines;
    let continued: Vec<bool> = read.iter().map(|line| line.continued).collect();
    // The last line of the statement that begins on a line
    let statement_end = |start: usize| {
        let more = continued[start + 1..].iter().take_while(|&&more| more);
        start + more.count()
    };
    while i < lines.len() {
        if continued[i] {
            i += 1;
            continue;
        }
        let raw = lines[i];
        let trimmed = raw.trim();
        let indent = indent(raw);

        if indent == 0 && (trimmed.starts_with("import ") || trimmed.starts_with("from ")) {
            if import_start.is_none() {
                import_start = Some(i);
            }
            import_end = statement_end(i);
            import_count += 1;
            i += 1;
            continue;
        } else if !trimmed.is_empty() {
            flush_imports(&mut out, &mut import_start, import_end, &mut import_count);
        }

        if trimmed.starts_with("class ")
            || trimmed.starts_with("def ")
            || trimmed.starts_with("async def ")
        {
            let start = find_python_decorator_start(lines, &continued, i, indent);
            let mut end = statement_end(i);
            // Find end of indented block
            let mut j = end + 1;
            while j < lines.len() {
                let lt = lines[j].trim();
                if lt.is_empty() || lt.starts_with('#') || is_conflict_marker(lines[j]) {
                    j += 1;
                    continue;
                }
                if self::indent(lines[j]) <= indent {
                    break;
                }
                end = statement_end(j);
                j = end + 1;
            }
            let range = if end > start {
                format!("L{}-{}", start + 1, end + 1)
            } else {
                format!("L{}", start + 1)
            };
            let pad = " ".repeat(indent.min(8));
            out.push(format!("{range:>11}| {pad}{}", compact_signature(trimmed)));
        }

        i += 1;
    }

    flush_imports(&mut out, &mut import_start, import_end, &mut import_count);
    out
}

/// The indentation of a line. Python counts it from the last form feed.
fn indent(line: &str) -> usize {
    let space = &line[..line.len() - line.trim_start().len()];
    space.len() - space.rfind('\x0c').map_or(0, |at| at + 1)
}

/// A line that Git puts at the margin around the two sides of a conflict.
fn is_conflict_marker(line: &str) -> bool {
    line == "======="
        || ["<<<<<<< ", "||||||| ", ">>>>>>> "]
            .iter()
            .any(|marker| line.starts_with(marker))
}

/// What is open where a string or bracket goes on.
enum Open {
    /// A string, up to one such quote or, if `long`, three. `fields`: an f-string or t-string
    Text { quote: u8, long: bool, fields: bool },
    /// `{…}` in such a string, which holds code, and how many brackets are open in it
    Field(usize),
    /// The format after the `:` of a field, up to its `}`
    Format,
}

/// Reads Python line by line, only to tell where a statement goes on.
#[derive(Default)]
struct Statement {
    open: Vec<Open>,
    /// How many of these are strings in three `"`, and in three `'`
    long: [usize; 2],
    brackets: usize,
    /// The line before ended in `\`
    escaped: bool,
    /// Three quotes in a field begin another string, as Python 3.12 allows, though the
    /// string around the field began with the same
    nests: bool,
    /// Such quotes were read
    unsure: bool,
}

impl Statement {
    fn goes_on(&self) -> bool {
        self.escaped || self.brackets > 0 || !self.open.is_empty()
    }

    /// Whether the next line is text, where any word can stand.
    fn in_text(&self) -> bool {
        matches!(self.open.last(), Some(Open::Text { .. })) || self.long != [0; 2]
    }

    /// The count of open strings in three of such quotes.
    fn long(&mut self, quote: u8) -> &mut usize {
        &mut self.long[usize::from(quote == b'\'')]
    }

    /// Ends what is open but for the first `kept`.
    fn close(&mut self, kept: usize) {
        while self.open.len() > kept {
            if let Some(Open::Text {
                quote, long: true, ..
            }) = self.open.pop()
            {
                *self.long(quote) -= 1;
            }
        }
    }

    /// Whether this line and the next are only right as they are written: in a string, or
    /// joined by a `\`.
    fn joins(&self) -> bool {
        self.escaped || !self.open.is_empty()
    }

    /// Reads the next line and returns where its comment starts.
    fn line(&mut self, line: &str) -> Option<usize> {
        self.escaped = false;
        let mut comment = None;
        let b = line.trim_end_matches('\r').as_bytes();
        let mut i = 0;
        while i < b.len() {
            let rest = &b[i..];
            if rest == b"\\" {
                self.escaped = true;
                return None;
            }
            i += 1;
            match self.open.last_mut() {
                Some(&mut Open::Text {
                    quote,
                    long,
                    fields,
                }) => {
                    if rest[0] == quote && (!long || rest.starts_with(&[quote; 3])) {
                        i += if long { 2 } else { 0 };
                        self.close(self.open.len() - 1);
                    } else if fields && (rest.starts_with(b"{{") || rest.starts_with(b"}}")) {
                        i += 1;
                    } else if fields && rest[0] == b'{' {
                        self.open.push(Open::Field(0));
                    } else if rest.starts_with(b"\\N{") && rest.get(3) != Some(&b'{') {
                        i += 2;
                    } else if rest[0] == b'\\' && !(fields && rest[1] == b'{') {
                        i += 1;
                    }
                }
                Some(Open::Format) if rest[0] == b'{' => self.open.push(Open::Field(0)),
                // The field it belongs to ends with it
                Some(Open::Format) if rest[0] == b'}' => self.close(self.open.len() - 2),
                Some(Open::Field(0)) if rest[0] == b':' => self.open.push(Open::Format),
                Some(Open::Field(0)) if rest[0] == b'}' => {
                    self.open.pop();
                }
                _ if matches!(rest[0], b'"' | b'\'') => {
                    let quote = rest[0];
                    let long = rest.starts_with(&[quote; 3]);
                    i += if long { 2 } else { 0 };
                    if long && self.end_long(quote) {
                        continue;
                    }
                    if !matches!(self.open.last(), Some(Open::Format)) {
                        let fields = has_fields(&b[..b.len() - rest.len()]);
                        *self.long(quote) += usize::from(long);
                        self.open.push(Open::Text {
                            quote,
                            long,
                            fields,
                        });
                    }
                }
                Some(Open::Format) => {}
                code => {
                    let depth = match code {
                        Some(Open::Field(depth)) => depth,
                        _ => &mut self.brackets,
                    };
                    match rest[0] {
                        b'#' => {
                            comment = Some(i - 1);
                            break;
                        }
                        b'(' | b'[' | b'{' => *depth += 1,
                        b')' | b']' | b'}' => *depth = depth.saturating_sub(1),
                        _ => {}
                    }
                }
            }
        }
        // Only a `\` takes a string in single quotes to the next line. Without one it has no
        // end, nor has the string whose field it is in: `f"{name"`
        let short = |open: &Open| matches!(open, Open::Text { long: false, .. });
        if self.open.last().is_some_and(short) {
            let long = |open: &Open| matches!(open, Open::Text { long: true, .. });
            let kept = self.open.iter().rposition(long).map_or(0, |at| at + 1);
            // The field of a long string that it stood in is still open
            let field = usize::from(kept > 0 && kept < self.open.len() - 1);
            self.close(kept + field);
        }
        comment
    }

    /// Three quotes in a field end the string the field is in, if it began with the same and
    /// this statement does not nest them: a `}` is missing, as while a file is edited.
    fn end_long(&mut self, quote: u8) -> bool {
        let found = *self.long(quote) > 0;
        self.unsure |= found;
        if self.nests || !found {
            return false;
        }
        let same =
            |open: &Open| matches!(open, Open::Text { quote: q, long: true, .. } if *q == quote);
        let at = self.open.iter().rposition(same);
        self.close(at.unwrap_or(self.open.len()));
        true
    }
}

/// Whether the statement that begins with `lines` is whole if three quotes in a field begin
/// another string: it comes to an end, and nothing is defined in a field. `None` if the lines
/// end before it does.
fn nests(lines: &[&str]) -> Option<bool> {
    let mut scan = Statement {
        nests: true,
        ..Statement::default()
    };
    for (i, line) in lines.iter().enumerate() {
        if i > 0 && scan.open.len() > 1 && defines(line) {
            return Some(false);
        }
        scan.line(line);
        if !scan.goes_on() {
            return Some(true);
        }
    }
    None
}

/// Whether the line begins a function or class, if it is code.
fn defines(line: &str) -> bool {
    let line = line.trim_start();
    ["def ", "class ", "async def "]
        .iter()
        .any(|word| line.starts_with(word))
}

/// What is known of a line of Python.
#[derive(Clone, Default)]
pub(crate) struct Line {
    /// It goes on with the statement of the line before it, inside a string or brackets or
    /// after a `\`. Its indentation then means nothing, and its first word is no keyword.
    continued: bool,
    /// The same, by any reading of a statement that is broken
    pub(crate) inner: bool,
    /// A string or a `\` takes it over a line end, by any such reading: it is only right as
    /// it is written
    pub(crate) whole: bool,
    /// Where its comment starts
    pub(crate) comment: Option<usize>,
}

/// The lines of a Python file, for its outline and for the comment filter.
pub(crate) struct Statements {
    pub(crate) lines: Vec<Line>,
    /// The first line of a statement that may read differently once the lines after these
    /// are known
    pub(crate) undecided: Option<usize>,
    /// The first line of a statement that is still in a string where the lines end
    pub(crate) in_text: Option<usize>,
}

pub(crate) fn read_statements(lines: &[&str]) -> Statements {
    // `@name`: a decorator, as far as the statement before it is known to be broken
    let decorates = |line: &str| {
        let name = line.trim_start().strip_prefix('@');
        name.is_some_and(|name| name.starts_with(|c: char| c.is_alphabetic() || c == '_'))
    };
    let mut out = vec![Line::default(); lines.len()];
    // The lines that begin inside a string: none of them is code to go back to
    let mut text = vec![false; lines.len()];
    let blank = |line: &str| line.trim().is_empty();
    // A statement left open ends before the empty lines above line `i`
    let end = |out: &mut [Line], i: usize| {
        for at in (0..i).rev().take_while(|&at| blank(lines[at])) {
            out[at].continued = false;
        }
    };
    let mut scan = Statement::default();
    // The line where the statement began
    let mut start = 0;
    // Up to this line, one indented no further than its statement begins another
    let mut broken = 0;
    // A statement did not end with such strings in it, so the file is broken or older
    let mut never_nests = false;
    let mut undecided = None;
    let mut i = 0;
    loop {
        // No definition stands in brackets, and no file ends in them: one was left open, as
        // while a file is edited. Its statement then goes on only over the lines indented
        // further, and those after them are read again
        let ends = lines.get(i).is_none_or(|line| defines(line));
        if ends && scan.goes_on() && !scan.in_text() {
            scan = Statement::default();
            end(&mut out, i);
            if i > broken {
                broken = i;
                let margin = indent(lines[start]);
                let next = |&at: &usize| {
                    !text[at]
                        && !blank(lines[at])
                        && (indent(lines[at]) <= margin || decorates(lines[at]))
                };
                i = (start + 1..i).find(next).unwrap_or(i);
            }
        }
        let Some(line) = lines.get(i) else {
            return Statements {
                lines: out,
                undecided,
                in_text: scan.in_text().then_some(start),
            };
        };
        // The bracket that ends a statement can stand at its margin
        let closes = line.trim_start().starts_with([')', ']', '}']);
        let begins = indent(line) <= indent(lines[start]) && !closes;
        if i < broken && begins && !blank(line) && !scan.in_text() {
            scan = Statement::default();
            end(&mut out, i);
        }
        out[i].continued = scan.goes_on();
        out[i].inner |= scan.goes_on();
        out[i].whole |= scan.joins();
        text[i] = scan.in_text();
        if !out[i].continued {
            start = i;
        }
        out[i].comment = scan.line(line);
        out[i].whole |= scan.joins();
        if std::mem::take(&mut scan.unsure) && !scan.nests && !never_nests {
            let nests = nests(&lines[start..]);
            if nests.is_none() {
                undecided.get_or_insert(start);
            }
            if nests == Some(true) {
                // Read the statement again, now that its strings are known to nest
                scan = Statement {
                    nests: true,
                    ..Statement::default()
                };
                i = start;
                continue;
            }
            never_nests = true;
        }
        scan.nests &= scan.goes_on();
        i += 1;
    }
}

/// Whether the string that begins after `before` is an f-string or t-string: `f"…"`, `Rf"…"`.
fn has_fields(before: &[u8]) -> bool {
    let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_' || *b >= 0x80;
    let start = before.iter().rposition(|b| !word(b)).map_or(0, |at| at + 1);
    let prefix = before[start..].to_ascii_lowercase();
    matches!(&prefix[..], b"f" | b"t" | b"rf" | b"fr" | b"rt" | b"tr")
}

/// Walk backward from a Python `class`/`def`/`async def` line to include any
/// immediately preceding `@decorator` lines (including stacked and multi-line decorators).
fn find_python_decorator_start(
    lines: &[&str],
    continued: &[bool],
    decl_idx: usize,
    decl_indent: usize,
) -> usize {
    let mut start = decl_idx;
    let mut k = decl_idx;
    while k > 0 {
        k -= 1;
        while k > 0 && continued[k] {
            k -= 1;
        }
        let line = lines[k];
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = indent(line);
        if !trimmed.starts_with('@') || indent != decl_indent {
            break;
        }
        start = k;
    }
    start
}
