//! Tells code, text and comments apart in languages with `//` comments. The comment
//! filter and the outlines both read files through it, so they cannot disagree.

pub(crate) mod shell;

use crate::lang::Language;
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Code,
    /// Strings, characters and regexes with their delimiters, and the delimiters of code
    /// inside a string, such as `${` and `}`.
    Text,
    LineComment,
    BlockComment {
        doc: bool,
    },
}

/// What closes the open string, and how it is read until then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Quote {
    byte: u8,
    count: usize,
    /// `#` after the closing quote; an escape needs as many after its backslash, but not in
    /// a regex.
    hashes: usize,
    escapes: bool,
    multiline: bool,
    /// `$` that open code in it: two in a Kotlin `$$"…"`, where `${` is text. In C#, the
    /// `$` before it: none means that it holds no code.
    dollars: usize,
    /// `""` in it is a quote: C# `@"…"`.
    doubled: bool,
    /// What a C++ `R"x(…)x"` has between its quote and its bracket.
    delimiter: Option<Delimiter>,
}

/// The first `len` of `bytes`: C++ allows no more than 16.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Delimiter {
    bytes: [u8; 16],
    len: usize,
}

/// Code inside a string: `${…}` in a JS template, `\(…)` in Swift, `{…}` in C#.
#[derive(Debug, Clone, Copy)]
struct Interpolation {
    quote: Quote,
    open: u8,
    close: u8,
    /// Brackets of the same kind opened inside it, or of any kind in C#.
    nested: usize,
    /// `{` opened inside it.
    blocks: usize,
}

/// What starts at a byte of code.
enum Start {
    Quote(Quote, usize),
    /// A whole regex: the byte after it.
    Regex(usize),
    InterpolationEnd,
    LineComment,
    BlockComment {
        doc: bool,
    },
}

/// Regexes without an end on one line after which no more are looked for: each search
/// reads to the end of the line, which takes very long on a long one.
const MAX_UNCLOSED_REGEXES: usize = 100;

/// Reads a file line by line and remembers what goes on over a line end.
pub(crate) struct Scanner {
    lang: Language,
    /// Depth of `/*`, which only Swift and Rust nest, and whether it is a doc comment.
    comment: usize,
    doc: bool,
    quote: Option<Quote>,
    /// Innermost last.
    interpolations: Vec<Interpolation>,
    /// On the current line.
    unclosed_regexes: usize,
    /// On the current line of JS: whether an address such as `https://a.b` came before, and
    /// where the last `*/` and the last `</` are, once looked for.
    address: bool,
    last_ends: Option<[Option<usize>; 2]>,
}

impl Scanner {
    pub(crate) fn new(lang: Language) -> Self {
        Self {
            lang,
            comment: 0,
            doc: false,
            quote: None,
            interpolations: Vec::new(),
            unclosed_regexes: 0,
            address: false,
            last_ends: None,
        }
    }

    /// Between two lines: whether a block comment goes on.
    pub(crate) fn in_comment(&self) -> bool {
        self.comment > 0
    }

    /// Between two lines: whether a string goes on.
    pub(crate) fn in_text(&self) -> bool {
        self.quote.is_some()
    }

    /// Between two lines: whether code inside a string goes on.
    pub(crate) fn in_interpolation(&self) -> bool {
        !self.interpolations.is_empty()
    }

    /// Between two lines: how many strings go on, each in the code of the one before it.
    pub(crate) fn strings(&self) -> usize {
        self.interpolations.len() + usize::from(self.in_text())
    }

    /// Every part of the next line in order, leaving no gap. Parts of the same kind can
    /// follow each other.
    pub(crate) fn line(&mut self, line: &str, mut part: impl FnMut(Kind, Range<usize>)) {
        self.line_in_strings(line, |kind, range, _| part(kind, range));
    }

    /// The same, with how many strings each part is in. Text is in its own string.
    pub(crate) fn line_in_strings(
        &mut self,
        line: &str,
        mut part: impl FnMut(Kind, Range<usize>, usize),
    ) {
        self.unclosed_regexes = 0;
        self.address = false;
        self.last_ends = None;
        if self.lang == Language::CSharp && self.comment == 0 {
            // A `}` that closes a string's code has the string's end after it. If it has
            // not, it closes a block, and the string was left open in a line above
            let stray = line.trim_start().starts_with('}') && !line.contains('"');
            if stray && self.quote.is_none() {
                self.leave_broken_strings();
            }
        }
        let mut at = 0;
        while at < line.len() {
            let before = self.interpolations.len();
            let (kind, end) = self.next(line, at);
            // The delimiters of code in a string belong to the string around it
            let around = before.min(self.interpolations.len());
            part(kind, at..end, around + usize::from(kind == Kind::Text));
            at = end;
        }
        // A string that cannot go on ends here, closed or not
        let ends = |quote: &Quote| !quote.multiline && !line.ends_with('\\');
        let csharp = self.lang == Language::CSharp;
        if self.quote.as_ref().is_some_and(ends) {
            self.quote = None;
            if csharp {
                // Its quote was the end of the string around it: `$"Hello {name"`
                self.interpolations.pop();
            }
        }
        if csharp {
            // Code in a string can go on even if the string cannot, but not in a directive
            if self.quote.is_none() && line.trim_start().starts_with('#') {
                self.leave_broken_strings();
            }
        } else if let Some(outermost) = self.interpolations.iter().position(|i| ends(&i.quote)) {
            self.interpolations.truncate(outermost);
            self.quote = None;
        }
    }

    /// Leaves the C# strings on one line that are known to have ended in a line above or
    /// before a `;`, because their code cannot go on so: only a block in it could.
    fn leave_broken_strings(&mut self) {
        while let Some(inside) = self.interpolations.last()
            && !inside.quote.multiline
            && inside.blocks == 0
        {
            self.interpolations.pop();
            self.quote = None;
        }
    }

    fn next(&mut self, line: &str, from: usize) -> (Kind, usize) {
        let b = line.as_bytes();
        if self.comment > 0 {
            return (
                Kind::BlockComment { doc: self.doc },
                self.comment_end(b, from),
            );
        }
        if let Some(quote) = self.quote {
            return (Kind::Text, self.text_end(b, from, quote));
        }
        let mut i = from;
        while i < b.len() {
            let Some(start) = self.start(line, i) else {
                if b[i] == b';' && self.lang == Language::CSharp {
                    self.leave_broken_strings();
                } else if let Some(inside) = self.interpolations.last_mut() {
                    // A `:` ends C# code unless it is in brackets of any kind
                    let any = self.lang == Language::CSharp;
                    match b[i] {
                        b'{' => inside.blocks += 1,
                        b'}' => inside.blocks = inside.blocks.saturating_sub(1),
                        _ => {}
                    }
                    if b[i] == inside.open || any && matches!(b[i], b'(' | b'[') {
                        inside.nested += 1;
                    } else if b[i] == inside.close || any && matches!(b[i], b')' | b']') {
                        inside.nested = inside.nested.saturating_sub(1);
                    }
                }
                i += 1;
                continue;
            };
            if i > from {
                break; // the code before it is a part of its own
            }
            return match start {
                Start::Quote(quote, len) => {
                    self.quote = Some(quote);
                    (Kind::Text, i + len)
                }
                Start::Regex(end) => (Kind::Text, end),
                Start::InterpolationEnd => {
                    self.quote = self.interpolations.pop().map(|inside| inside.quote);
                    (Kind::Text, i + 1)
                }
                Start::LineComment => (Kind::LineComment, b.len()),
                Start::BlockComment { doc } => {
                    self.comment = 1;
                    self.doc = doc;
                    (Kind::BlockComment { doc }, i + 2)
                }
            };
        }
        (Kind::Code, i)
    }

    fn start(&mut self, line: &str, i: usize) -> Option<Start> {
        let b = line.as_bytes();
        let rest = &b[i..];
        let js = matches!(self.lang, Language::TypeScript | Language::JavaScript);
        let quote = |count, hashes, escapes, multiline| Quote {
            byte: rest[0],
            count,
            hashes,
            escapes,
            multiline,
            dollars: 1,
            doubled: false,
            delimiter: None,
        };
        match rest[0] {
            b'"' if self.lang == Language::CSharp => {
                let run = rest.iter().take_while(|c| **c == b'"').count();
                let prefix = b[..i].iter().rev();
                let prefix = prefix.take_while(|c| matches!(c, b'$' | b'@'));
                let dollars = prefix.clone().filter(|c| **c == b'$').count();
                let doubled = prefix.count() > dollars;
                // As many quotes as open a raw string close it
                let raw = !doubled && run >= 3;
                let count = if raw { run } else { 1 };
                let opened = Quote {
                    dollars,
                    doubled,
                    ..quote(count, 0, !doubled && !raw, doubled || raw)
                };
                Some(Start::Quote(opened, count))
            }
            b'"' => {
                let triple = matches!(
                    self.lang,
                    Language::Swift | Language::CLike | Language::Kotlin
                ) && rest.starts_with(b"\"\"\"");
                let count = if triple { 3 } else { 1 };
                let multiline = triple || self.lang == Language::Rust;
                // A Kotlin `"""` string is raw: a backslash escapes nothing
                let escapes = !(triple && self.lang == Language::Kotlin);
                let dollars = b[..i].iter().rev().take_while(|c| **c == b'$').count();
                let opened = Quote {
                    dollars: dollars.max(1),
                    ..quote(count, 0, escapes, multiline)
                };
                Some(Start::Quote(opened, count))
            }
            b'\'' => {
                // A Rust lifetime such as `'a` opens no character literal
                let lifetime = self.lang == Language::Rust
                    && rest
                        .get(1)
                        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
                    && rest.get(2) != Some(&b'\'');
                // Nor does the `'` in the C++ number `10'000`
                let separator = self.lang == Language::CLike
                    && rest.get(1).is_some_and(u8::is_ascii_hexdigit)
                    && ends_in_number(&b[..i]);
                (!lifetime && !separator).then(|| Start::Quote(quote(1, 0, true, false), 1))
            }
            b'`' => {
                let go = self.lang == Language::Go;
                Some(Start::Quote(quote(1, 0, !go, go || js), 1))
            }
            b'r' if self.lang == Language::Rust => {
                // `r"…"`, `r#"…"#`, `br"…"` and `cr"…"`, but not a name that ends in `r`
                let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
                let prefixed =
                    i > 0 && matches!(b[i - 1], b'b' | b'c') && (i < 2 || !ident(b[i - 2]));
                if i > 0 && ident(b[i - 1]) && !prefixed {
                    return None;
                }
                let hashes = count_hashes(&rest[1..]);
                (rest.get(1 + hashes) == Some(&b'"')).then(|| {
                    let raw = Quote {
                        byte: b'"',
                        ..quote(1, hashes, false, true)
                    };
                    Start::Quote(raw, hashes + 2)
                })
            }
            b'R' if self.lang == Language::CLike && rest.get(1) == Some(&b'"') => {
                // `R"(…)"` and `R"x(…)x"`, also after `u8`, `u`, `U` or `L`, but not a
                // macro with a name that ends in `R`
                let ident = |c: &u8| c.is_ascii_alphanumeric() || *c == b'_' || *c >= 0x80;
                let start = b[..i]
                    .iter()
                    .rposition(|c| !ident(c))
                    .map_or(0, |at| at + 1);
                if !matches!(&b[start..i], b"" | b"u8" | b"u" | b"U" | b"L") {
                    return None;
                }
                let len = rest[2..].iter().take(17).position(|c| *c == b'(')?;
                let name = &rest[2..2 + len];
                if !name
                    .iter()
                    .all(|c| c.is_ascii_graphic() && !b"\\)".contains(c))
                {
                    return None;
                }
                let mut bytes = [0; 16];
                bytes[..len].copy_from_slice(name);
                let raw = Quote {
                    byte: b'"',
                    delimiter: Some(Delimiter { bytes, len }),
                    ..quote(1, 0, false, true)
                };
                Some(Start::Quote(raw, len + 3))
            }
            // Only the first of a run, so that a long one is counted once
            b'#' if self.lang == Language::Swift && !b[..i].ends_with(b"#") => {
                let hashes = count_hashes(rest);
                // The regex `#/…/#`, over several lines if nothing follows its start
                if let Some(text) = rest[hashes..].strip_prefix(b"/") {
                    let multiline = text.trim_ascii().is_empty();
                    let regex = Quote {
                        byte: b'/',
                        ..quote(1, hashes, true, multiline)
                    };
                    return Some(Start::Quote(regex, hashes + 1));
                }
                let count = if rest[hashes..].starts_with(b"\"\"\"") {
                    3
                } else {
                    usize::from(rest.get(hashes) == Some(&b'"'))
                };
                (count > 0).then(|| {
                    let raw = Quote {
                        byte: b'"',
                        ..quote(count, hashes, true, count == 3)
                    };
                    Start::Quote(raw, hashes + count)
                })
            }
            // The address in JSX text such as `<a>https://a.b</a>`
            b'/' if js && in_url_scheme(b, i) => {
                self.address = true;
                None
            }
            // `src/*` or `**/*.ts` in JSX text, unless it is a comment on this line alone
            b'/' if js && rest.get(1) == Some(&b'*') && self.is_glob(b, i) => None,
            b'/' => match rest.get(1) {
                Some(b'/') => Some(Start::LineComment),
                Some(b'*') => Some(Start::BlockComment {
                    doc: matches!(rest.get(2), Some(b'*' | b'!')) && !rest.starts_with(b"/**/"),
                }),
                _ if js
                    && self.unclosed_regexes < MAX_UNCLOSED_REGEXES
                    && starts_js_regex(line, i) =>
                {
                    let end = js_regex_end(b, i);
                    self.unclosed_regexes += usize::from(end.is_none());
                    end.map(Start::Regex)
                }
                _ if self.lang == Language::Swift
                    && self.unclosed_regexes < MAX_UNCLOSED_REGEXES
                    && starts_swift_regex(b, i) =>
                {
                    let end = swift_regex_end(b, i);
                    self.unclosed_regexes += usize::from(end.is_none());
                    end.map(Start::Regex)
                }
                _ => None,
            },
            c => self
                .interpolations
                .last()
                .is_some_and(|inside| {
                    // After a `:` comes the format in C#, which is text: `{when:dd//MM}`
                    let format = self.lang == Language::CSharp
                        && c == b':'
                        && rest.get(1) != Some(&b':')
                        && !b[..i].ends_with(b":");
                    (c == inside.close || format) && inside.nested == 0
                })
                .then_some(Start::InterpolationEnd),
        }
    }

    /// Whether the `/*` at `at` is text such as `src/*`: it belongs to the word before it or
    /// to an address on the line, and nothing on the line ends it. A closing tag after it
    /// says the same of `{base}/*</p>`.
    fn is_glob(&mut self, b: &[u8], at: usize) -> bool {
        let before = b[..at].last().copied().unwrap_or(b' ');
        let last = |pair: &[u8]| b.windows(2).rposition(|two| two == pair);
        let [comment_end, tag_end] = *self
            .last_ends
            .get_or_insert_with(|| [last(b"*/"), last(b"</")]);
        let glued = before.is_ascii_alphanumeric() || b"_*.@~>".contains(&before);
        let in_tag = (b"}](;:-".contains(&before) || !before.is_ascii())
            && tag_end.is_some_and(|end| end > at);
        if !(glued || in_tag || self.address) {
            return false;
        }
        let rest = &b[at + 2..];
        // `**/` in a path: an empty comment is no loss
        if glued && rest.starts_with(b"*/") {
            return true;
        }
        comment_end.is_none_or(|end| end < at + 2)
            // The `*/` of another comment, as in `src/* {/* all */}`
            || rest.windows(2).find(|two| *two == b"/*" || *two == b"*/") == Some(b"/*")
    }

    fn comment_end(&mut self, b: &[u8], mut i: usize) -> usize {
        let nests = matches!(
            self.lang,
            Language::Swift | Language::Rust | Language::Kotlin
        );
        while i < b.len() {
            if b[i..].starts_with(b"*/") {
                self.comment -= 1;
                i += 2;
                if self.comment == 0 {
                    return i;
                }
            } else if nests && b[i..].starts_with(b"/*") {
                self.comment += 1;
                i += 2;
            } else {
                i += 1;
            }
        }
        i
    }

    fn text_end(&mut self, b: &[u8], mut i: usize, quote: Quote) -> usize {
        let brackets = match (self.lang, quote.byte) {
            (Language::TypeScript | Language::JavaScript, b'`') => Some((b'{', b'}')),
            (Language::Swift, b'"') => Some((b'(', b')')),
            (Language::Kotlin, b'"') => Some((b'{', b'}')),
            (Language::CSharp, b'"') if quote.dollars > 0 => Some((b'{', b'}')),
            _ => None,
        };
        let escape_hashes = if quote.byte == b'/' { 0 } else { quote.hashes };
        // `${` opens code in a JS template and in any Kotlin string, `\(` in a Swift one
        let dollar = brackets == Some((b'{', b'}')) && self.lang != Language::CSharp;
        while i < b.len() {
            if let Some(Delimiter { bytes, len }) = &quote.delimiter {
                let close = b[i..].strip_prefix(b")");
                let close = close.and_then(|rest| rest.strip_prefix(&bytes[..*len]));
                if close.is_some_and(|rest| rest.starts_with(b"\"")) {
                    self.quote = None;
                    return i + len + 2;
                }
                i += 1;
                continue;
            }
            if quote.doubled && b[i..].starts_with(b"\"\"") {
                i += 2;
                continue;
            }
            let mut opens = false;
            let mut next = i + 1;
            if dollar && b[i] == b'$' {
                let run = b[i..].iter().take_while(|c| **c == b'$').count();
                if run < quote.dollars || b.get(i + run) != Some(&b'{') {
                    i += run;
                    continue;
                }
                opens = true;
                next = i + run;
            }
            if self.lang == Language::CSharp && brackets.is_some() && b[i] == b'{' {
                // `{{` is a bracket in the text, but a raw string has as many `{` as `$`
                let run = b[i..].iter().take_while(|c| **c == b'{').count();
                opens = if quote.count >= 3 {
                    run >= quote.dollars
                } else {
                    run % 2 == 1
                };
                if !opens {
                    i += run;
                    continue;
                }
                next = i + run - 1;
            }
            if quote.escapes && b[i] == b'\\' && count_hashes(&b[i + 1..]) >= escape_hashes {
                next += escape_hashes;
                opens = self.lang == Language::Swift && b.get(next) == Some(&b'(');
                if !(opens && brackets.is_some()) {
                    i = (next + 1).min(b.len());
                    continue;
                }
            }
            if opens && let Some((open, close)) = brackets {
                self.quote = None;
                self.interpolations.push(Interpolation {
                    quote,
                    open,
                    close,
                    nested: 0,
                    blocks: 0,
                });
                return next + 1;
            }
            // Too few quotes to end a C# raw string are passed at once: there may be many
            if self.lang == Language::CSharp && quote.count >= 3 && b[i] == b'"' {
                let run = b[i..].iter().take_while(|c| **c == b'"').count();
                if run < quote.count {
                    i += run;
                    continue;
                }
            }
            // A Kotlin raw string ends at the last three of a run of quotes
            if self.lang == Language::Kotlin && quote.count == 3 && b[i] == b'"' {
                let run = b[i..].iter().take_while(|c| **c == b'"').count();
                if run >= 3 {
                    self.quote = None;
                    return i + run;
                }
            }
            if b[i] == quote.byte
                && b[i..].iter().take(quote.count).all(|c| *c == quote.byte)
                && b.len() - i >= quote.count
                && count_hashes(&b[i + quote.count..]) >= quote.hashes
            {
                self.quote = None;
                return i + quote.count + quote.hashes;
            }
            i += 1;
        }
        i
    }
}

/// Whether the word at the end of `b` starts with a digit, with any `'` between its digits.
fn ends_in_number(b: &[u8]) -> bool {
    // No number is longer, and looking back further takes very long on a long line
    let word = b.iter().rev().take(200);
    let word = word.take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'\''));
    b.last().is_some_and(u8::is_ascii_hexdigit) && word.last().is_some_and(u8::is_ascii_digit)
}

fn count_hashes(b: &[u8]) -> usize {
    b.iter().take_while(|c| **c == b'#').count()
}

/// Whether the `/` at `at` is one of the two after a scheme, as in `https://`.
fn in_url_scheme(b: &[u8], at: usize) -> bool {
    let first = if b[..at].ends_with(b":/") { at - 1 } else { at };
    b[first..].starts_with(b"//")
        && b[..first].ends_with(b":")
        && b[..first - 1].last().is_some_and(u8::is_ascii_alphabetic)
        // `case A:// a comment`
        && b.get(first + 2).is_some_and(|c| !c.is_ascii_whitespace())
}

/// Whether the `/` at `at` can start a Swift regex: by Swift's own rule it stands before its
/// operand and not after one, so it does not divide.
fn starts_swift_regex(b: &[u8], at: usize) -> bool {
    // `a /= b`, but not `a = /=b/`
    if b[at..].starts_with(b"/=")
        && let Some(c) = b[..at].trim_ascii_end().last()
        && (c.is_ascii_alphanumeric() || *c >= 0x80 || b"_)]}?!\"`".contains(c))
    {
        return false;
    }
    let prefix = |at: usize| {
        let before = b[..at].last();
        before.is_none_or(|c| c.is_ascii_whitespace() || b"([{,;:".contains(c))
            || b[..at].ends_with(b"*/")
    };
    prefix(at) || b[..at].ends_with(b"!") && prefix(at - 1)
}

/// Where the Swift regex whose `/` is at `at` ends. `None` if it is an operator, as Swift
/// decides it: with a space at an end, a `)` too many, or no other `/` on the line.
fn swift_regex_end(b: &[u8], at: usize) -> Option<usize> {
    let blank = |c: u8| matches!(c, b' ' | b'\t');
    if b.get(at + 1).is_none_or(|c| blank(*c)) {
        return None;
    }
    let mut in_class = false;
    let mut brackets = 0usize;
    let mut i = at + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'/' => return (!blank(b[i - 1])).then_some(i + 1),
            b'[' => in_class = true,
            b']' => in_class = false,
            b'(' if !in_class => brackets += 1,
            b')' if !in_class => brackets = brackets.checked_sub(1)?,
            _ => {}
        }
        i += 1;
    }
    None
}

/// Whether the `/` at `at` can start a JS regex: it neither divides nor belongs to a JSX tag.
fn starts_js_regex(line: &str, at: usize) -> bool {
    // Looking back further takes very long on a long line
    const LOOK_BACK: usize = 200;
    let mut from = at.saturating_sub(LOOK_BACK);
    while !line.is_char_boundary(from) {
        from += 1;
    }
    let mut before = line[from..at].trim_end();
    // A comment between the two changes nothing
    while let Some(comment) = before.strip_suffix("*/") {
        let Some(open) = comment.rfind("/*") else {
            before = "";
            break;
        };
        before = before[..open].trim_end();
    }
    fn last_word(text: &str) -> &str {
        let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
        let rest = text.trim_end_matches(ident);
        // `a.return` is a property
        let word = &text[rest.len()..];
        if rest.ends_with('.') { "" } else { word }
    }
    // These begin a statement. In the middle of one they can be text in JSX, as can `in`
    let starts_statement = || {
        let word = last_word(before);
        let rest = before[..before.len() - word.len()].trim_end();
        matches!(word, "else" | "do" | "void" | "throw" | "delete")
            && (rest.is_empty() || rest.ends_with([';', '{', '}', ')']))
            || word == "default" && last_word(rest) == "export"
    };
    // `a > /b/.exec(c)`, but not the end of a tag
    let compares = || {
        let rest = &before[..before.len() - 1];
        let operand = rest.trim_end();
        operand.len() < rest.len()
            && operand.ends_with(|c: char| c.is_alphanumeric() || "_$)]".contains(c))
            && !operand.contains('<')
    };
    let in_for = || before.contains("for (") || before.contains("for await (");
    let starts = match before.chars().next_back() {
        _ if last_word(before) == "of" && in_for() => true,
        _ if matches!(
            last_word(before),
            "return" | "typeof" | "case" | "instanceof" | "yield" | "await"
        ) =>
        {
            true
        }
        _ if starts_statement() => true,
        None => true,
        // `if (…) /a/.test(b)`, but not `(a + b) / c`
        Some(')') => {
            let mut open = 0usize;
            let start = before.bytes().rposition(|c| {
                open += usize::from(c == b')');
                open -= usize::from(c == b'(');
                open == 0
            });
            start.is_some_and(|start| {
                matches!(
                    last_word(before[..start].trim_end()),
                    "if" | "while" | "for" | "with"
                )
            })
        }
        Some('+' | '-') if before.ends_with("++") || before.ends_with("--") => false,
        Some('>') => before.ends_with("=>") || compares(),
        // In a path such as `src/**/a`
        Some('*') if before.ends_with("**") || before.ends_with("/*") => false,
        Some(c) => "([{,=:;!&|?+-*%^~".contains(c),
    };
    starts && line.as_bytes().get(at + 1) != Some(&b'>')
}

/// Where the JS regex whose `/` is at `at` ends, or `None` if it does not on this line.
fn js_regex_end(b: &[u8], at: usize) -> Option<usize> {
    let mut in_class = false;
    let mut i = at + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 1,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class => return Some(i + 1),
            _ => {}
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each line with its parts marked: code as it is, `‹text›`, and `«comment»`.
    /// Parts of one kind that touch are marked as one.
    fn marked(lang: Language, lines: &[&str]) -> Vec<String> {
        let mut scanner = Scanner::new(lang);
        lines
            .iter()
            .map(|line| {
                let mut out = String::new();
                let (mut last, mut end) = (None, 0);
                let close = |last| match last {
                    None | Some('c') => "",
                    Some('t') => "›",
                    Some(_) => "»",
                };
                scanner.line(line, |kind, part| {
                    assert_eq!(part.start, end, "no gaps in {line}");
                    end = part.end;
                    let kind = match kind {
                        Kind::Code => 'c',
                        Kind::Text => 't',
                        Kind::LineComment | Kind::BlockComment { .. } => '/',
                    };
                    if last != Some(kind) {
                        out.push_str(close(last));
                        out.push_str(match kind {
                            'c' => "",
                            't' => "‹",
                            _ => "«",
                        });
                    }
                    last = Some(kind);
                    out.push_str(&line[part]);
                });
                assert_eq!(end, line.len(), "all of {line}");
                out + close(last)
            })
            .collect()
    }

    /// The marks are the expectation: the scanner gets the same lines without them.
    fn check(lang: Language, expected: &[&str]) {
        let plain: Vec<String> = expected
            .iter()
            .map(|line| line.replace(['‹', '›', '«', '»'], ""))
            .collect();
        let lines: Vec<&str> = plain.iter().map(String::as_str).collect();
        assert_eq!(marked(lang, &lines), expected);
    }

    #[test]
    fn js_templates_regexes_and_comments() {
        let lines = [
            "a = ‹`x ${›b ? ‹`http://${›c‹}`› : ‹\"}\"} // no`›; «// yes»",
            "b = ‹`${›{ a: { b: 1 } }.a‹}`›; «/* one */» c",
            "d = ‹`${›items.map((i) => {",
            "  return i; «// yes»",
            "})‹} text // no›",
            "‹}`›; e = f / g / h; «// yes»",
            "i = ‹/[/`\"]+\\/{/›g; j = ‹'it\\'s // no'›;",
            "«/* {»",
            "«`'\" */» k = ‹'open›",
            "l = 1; «// yes»",
            "return ‹/`/›.test(m) && <br /> && </p>",
            "m = ‹'goes on \\›",
            "‹// no'›; «// yes»",
            "if (a(b) && c) ‹/[/*]/›.test(s); «// yes»",
            "n = «/* x */» ‹/[/*]/›; o = (a + b) / c / d; «// yes»",
            "p = q++ / 2 / r; await ‹/[/*]/›; s.return / 2 / t; «// yes»",
            "<a>https://a.b</a> «// yes»",
            "<a>https://*.a.b/{id}/*</a>",
            "<a>https://a.b /*</a>",
            "<p>image/* files</p>",
            "<p>**/*.ts</p>",
            "w«/* yes */» x; «// yes»",
            "case A:«// { all of src/*»",
            "default:«// `»",
            "<p>https://a.b/* {«/* c */»}</p> or src/* {«/* c */»}",
            "<p>{a}/*</p>",
            "<p>(/*, é/*, [b]/*)</p>",
            "<p>{km} in /{total / 2}</p>",
            "for (const q of ‹/[/*]/›[Symbol.split](a)) f(q); «// yes»",
            "<p>{km} of /{total / 2}</p>",
            "<p>src/**/*.ts or a/**/b</p>",
            "f(«/* a»",
            "«*/» b);",
            "u ? v : «// yes»",
            "} else ‹/`/›.test(s); throw ‹/\"/›; «// yes»",
            "export default ‹/`/›; a.else / b / c; a > ‹/`/›.exec(s) «// yes»",
            "<p a={b} > /{c / 2}</p>",
            "<p a > /{c / 2}</p>",
            "  b>/{c / 2}</p>",
        ];
        check(Language::TypeScript, &lines);
        check(Language::JavaScript, &lines);
    }

    #[test]
    fn swift_strings_of_every_form() {
        check(
            Language::Swift,
            &[
                "a = ‹\"x \\(›b[‹\"k\"›] ?? ‹\"//\") y\"› «// yes»",
                "b = ‹#\"a \"{ \\(no) \\#(›c(1)‹) \\\"#› «// yes»",
                "d = ‹\"\"\"›",
                "‹ \" // no \\(›e {",
                "}‹) \"›",
                "‹\"\"\"› «/* a /* b */ c»",
                "«*/» f = ‹##\"\"\"›",
                "‹\"\"\"#›",
                "‹\"\"\"##› g",
                "h = ‹\"\\(›open",
                "i = 1 «// yes»",
                "#if DEBUG",
            ],
        );
    }

    #[test]
    fn swift_regexes_are_text_and_operators_are_not() {
        check(
            Language::Swift,
            &[
                "a = ‹#/https?://\\S+\\/#\"/#›.b «// yes»",
                "c = ‹##/a/#b\"/##› + ‹/\\/*\"/›.d «// yes»",
                "e = ‹#/›",
                "‹  // no \" /* {›",
                "‹/#›; !‹/\"/›; f(‹/[)]\"/›, ‹/(/›) «// yes»",
                // Swift ends one at any `/`, and has none with a space at an end
                "g = ‹/[/›; h / i / j; k/l/m; f(/A.b, /C.d); f(/A.b) + g(/C.d) «// yes»",
                "a /= b { c/d } «// yes»",
                "a! /= b/c; é /= b/c; e = ‹/=\"/› «// yes»",
                "f = a «/* b */»‹/\"/› «// yes»",
                "n = ‹#/open›",
                "o «// yes»",
            ],
        );
    }

    #[test]
    fn rust_go_and_c_strings() {
        check(
            Language::Rust,
            &[
                "fn a<'b>(c: &'b str) { ‹'\"'›; ‹'\\''›; ‹b'{'› «// yes»"
                    .replace("‹b'", "b‹'")
                    .as_str(),
                "r‹\"no\"›".replace("r‹", "‹r").as_str(),
                "‹r#\"a \" // no›",
                "‹\\\"#› for x in bar‹\"s\"› {}",
                "‹\"goes on // no›",
                "‹\\\" here\"›; r#type «/* a /* b */ c */» d",
            ],
        );
        check(
            Language::Go,
            &[
                "a := ‹`\\`› «// yes»",
                "b := ‹`goes on // no›",
                "‹\\`› + ‹\"\\\"\"› + ‹'\"'› / c / d",
            ],
        );
        check(
            Language::CLike,
            &[
                "a = ‹\"goes on \\›",
                "‹// no\"›; «// yes»",
                "#error can‹'t›",
                "b = ‹\"\"\"›",
                "‹ \" { // no›",
                "‹\"\"\"›; c / d; «/** doc»",
                "« * { */» e",
            ],
        );
        // Kotlin strings hold code in `${…}`, `"""` is raw, and comments nest; Java's
        // `"${url:http://x}"` is only text
        check(
            Language::Kotlin,
            &[
                "val s = ‹\"${›a + ‹\"/*\"}\"› «// yes»",
                "val r = ‹\"\"\"C:\\\"\"\"› «/* a /* b */ c */» d",
                "val t = ‹\"\"\"${›x‹} // no›",
                "‹\"\"\"›; «// yes»",
                "val u = ‹\"\\${not // no\"›",
                "val q = ‹\"\"\"say \"hi\"\"\"\"› + ‹\"//\"› + x «// c1»",
                "val m = $$‹\"\"\"Use ${ to start\"\"\"› «// c2»",
                "val n = $$‹\"\"\"a $${›x‹} b\"\"\"› «// c3»",
            ],
        );
        check(Language::CLike, &["@Value(‹\"${url:http://x}\"›) «// yes»"]);
    }

    #[test]
    fn cpp_raw_strings() {
        check(
            Language::CLike,
            &[
                "a = ‹R\"(x \" // no)\"› + u8‹R\"(\\)\"› + LR + L‹R\"()\"›; «// yes»",
                "b = ‹R\"ab(one )\" )a\"›",
                "‹/* no )abc\" \\›",
                "‹)ab\"›; «// yes»",
                // A name that ends in `R` is a macro, and these are no delimiters
                "c = STR‹\"(\"› d «// yes»",
                "e = xuR‹\"(\"› + R‹\"a b(\"› + R‹\"12345678901234567(\"› «// yes»",
                "f = ‹R\"1234567890123456()1234567890123456\"› «// yes»",
                // Objective-C strings have escapes and end with their line
                "g = @‹\"say \\\"hi\\\" // no\"› «// yes»",
                "h = @‹\"open›",
                "i «// yes»",
            ],
        );
    }

    #[test]
    fn csharp_strings_of_every_form() {
        check(
            Language::from_ext("cs"),
            &[
                "a = @‹\"C:\\\"› + @‹\"\"› + @‹\"\"\"q\"\" // no\"› + ‹\"\\\" // no\"› «// yes»",
                "b = @‹\"one {›",
                "‹// no \"\"›",
                "‹\\\"›; @class = ‹'\"'› «// yes»",
                "c = $‹\"{{ // no {›d[‹\"//\"›]‹:dd//MM} }} {›(e ? ‹\"}\"› : f)‹,3}\"› «// yes»"
                    .replace("‹,3}", ",3‹}")
                    .as_str(),
                "g = $@‹\"{›h[‹\"k\"›]‹}›",
                "‹// no {›new[] { global::I(‹\"\\\"\"›) }‹} \"\" \\\"› + @$‹\"\\{›j‹}\"› «// yes»",
                "k = ‹\"\"\"say \"\"hi\"\" \\\"\"\"› + ‹\"\"\"\"›",
                "‹\"\"\" // no›",
                "‹\"\"\"\"› + ‹\"\"›; «// yes»",
                "l = $$‹\"\"\"{ // no } {{{›m[‹\"k\"›]‹}} // no›",
                "‹\"\"\"›; «// yes»",
                // Code in a string on one line can go on over a line end
                "n = $‹\"{›o switch {",
                "  _ => ‹\"}\"› «// yes»",
                "}‹} // no\"›; «// yes»",
                "p = $‹\"open›",
                "q «// yes»",
            ],
        );
    }

    #[test]
    fn an_unclosed_bracket_in_a_csharp_string_ends_with_its_statement() {
        check(
            Language::CSharp,
            &[
                "Log($‹\"Hello {›name‹\");›",
                "} «// yes»",
                "Log($@‹\"Hello {›name‹\");›",
                "} «// yes»",
                "Log($‹\"{›Name(‹\"a\"›); «// yes»",
                "} «// yes»",
                "#error $‹\"{› foo(",
                "}} «// yes»",
                "Log($‹\"Hello {›Name(x",
                "} «// yes»",
                "e = ‹'\"'›; «// yes»",
                // These do go on: code in brackets, a block with statements, or neither
                "f = $‹\"{›Join(‹\", \"›,",
                "  items)‹} // no\"›; «// yes»",
                "g = $‹\"{›items.Select(i => {",
                "  var x = i; «// yes»",
                "  return ‹\"}\"›; })‹} // no\"›; «// yes»",
                "k = $‹\"{›F(@‹\"›",
                "‹# // no›",
                "‹} // no\"›)‹} // no\"›; «// yes»",
                "h = $‹\"{›a",
                "  + b",
                "‹} // no\"›; «// yes»",
            ],
        );
    }

    #[test]
    fn cpp_digit_separators_open_no_character() {
        check(
            Language::CLike,
            &[
                "run(10'000, ‹R\"(›",
                "‹// no /* {›",
                "‹)\"›); «// yes»",
                "a = 0xdead'beef'cafe + 1'0.5'0f + 0b1'0; «// yes»",
                "b = ‹'a'› + u‹'a'› + L‹'\"'› + u8‹'a'› + x1‹'a'›; «// yes»",
            ],
        );
        // Java and Objective-C have none, but nothing else can follow a number either
        check(Language::CLike, &["case 1: return ‹'\"'›; «// yes»"]);
    }

    #[test]
    fn any_text_is_read_whole_and_in_linear_time() {
        let bits = [
            "\"", "'", "`", "/", "*", "\\", "#", "r", "${", "}", "(", ")", "é", "🦀", " ", "a",
            "\\(", "=/[", "@", "$", "{", ":", "R", ")\"",
        ];
        let mut seed = 7u64;
        for lang in [
            Language::TypeScript,
            Language::Swift,
            Language::Rust,
            Language::Go,
            Language::CLike,
            Language::from_ext("cs"),
            Language::Kotlin,
        ] {
            for _ in 0..2_000 {
                let mut line = String::new();
                for _ in 0..14 {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    line.push_str(bits[(seed % bits.len() as u64) as usize]);
                }
                // `marked` checks that the parts are whole characters without gaps
                marked(lang, &[&line, &line]);
            }
            for bit in bits {
                let start = std::time::Instant::now();
                marked(lang, &[&bit.repeat(100_000)]);
                assert!(start.elapsed().as_secs() < 20, "{lang:?} {bit}");
            }
        }
        // A run of quotes that is one too short to close the string
        let quotes = "\"".repeat(100_000);
        let start = std::time::Instant::now();
        marked(Language::CSharp, &[&quotes, &format!("{} x", &quotes[1..])]);
        assert!(start.elapsed().as_secs() < 20, "raw string");
        // Many strings that are left open, each in the code of the one before it
        for open in ["$\"{", "$@\"{"] {
            let open = open.repeat(100_000);
            let mut lines = vec!["a;"; 20_000];
            lines[0] = &open;
            let start = std::time::Instant::now();
            marked(Language::CSharp, &lines);
            assert!(start.elapsed().as_secs() < 20, "open strings");
        }
        // A number with a separator after every digit
        let start = std::time::Instant::now();
        marked(Language::CLike, &[&"1'".repeat(100_000)]);
        assert!(start.elapsed().as_secs() < 20, "digit separators");
    }
}
