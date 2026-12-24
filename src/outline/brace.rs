use super::compact_signature;
use crate::lang::Language;
use crate::scanner::{Kind, Scanner};

/// What the outline needs to know about one line.
struct LineInfo {
    /// It starts inside a block comment, where code is dead. Code in a string is not:
    /// tests and shaders keep whole functions there.
    in_comment: bool,
    /// `{` minus `}`, leaving out strings and comments.
    delta: i32,
    /// Closing minus opening brackets of every kind, leaving out strings and comments,
    /// for walking back over an attribute.
    parens: i32,
    opens: bool,
    /// Where its last code or string ends: before a closing comment and blanks.
    code_end: usize,
    /// It ends inside a string, whose text ends no declaration.
    in_text: bool,
    /// The string it starts in, counted from the outermost, or 0 if it starts in code.
    string: usize,
    /// How many strings go on through the whole line.
    strings: usize,
    /// `{` minus `}` in that string before this line, but never less than 0.
    text_depth: i32,
    /// The outermost block open in that string before this line.
    text_block: Option<TextBlock>,
    /// Each `{` and `}` in strings, with the string it is in.
    text_braces: Vec<(usize, u8)>,
    /// The string that opens on it and goes on after it: its byte and how many
    /// `text_braces` come before it.
    opened: Option<(usize, usize)>,
}

/// A block in a string: the line and byte of its `{`, and of where the string starts.
#[derive(Clone, Copy)]
struct TextBlock {
    open: (usize, usize),
    string: (usize, usize),
}

impl TextBlock {
    /// Whether a JS class opens it, whose `{` may be some lines below its name.
    fn is_class(&self, lines: &[&str]) -> bool {
        let (mut idx, end) = self.open;
        let mut head = &lines[idx][..end];
        for _ in 0..SIGNATURE_MAX_LINES {
            if idx == self.string.0 {
                head = &head[self.string.1..];
            }
            // The name is near, and a line may be long
            let mut from = head.len().saturating_sub(200);
            while !head.is_char_boundary(from) {
                from += 1;
            }
            head = &head[from..];
            if head.match_indices("class").any(|(at, word)| {
                let (before, after) = (head[..at].trim_end(), &head[at + word.len()..]);
                let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
                // `the class {` in a comment is none, nor is `.class {`
                let last = before.rsplit(|c| !part(c)).next().unwrap_or("");
                (last.is_empty() || JS_MODIFIERS.contains(&last) || last == "return")
                    && !head[..at].ends_with(|c| part(c) || matches!(c, '.' | '#' | '@' | '-'))
                    && (after.is_empty() || after.starts_with(char::is_whitespace))
            }) {
                return true;
            }
            let start = head.trim();
            let goes_on = start.is_empty()
                || starts_with_kw(start, "extends")
                || starts_with_kw(start, "implements");
            if !goes_on || idx == self.string.0 {
                return false;
            }
            idx -= 1;
            head = lines[idx];
        }
        false
    }
}

impl LineInfo {
    /// `{` minus `}` in this string, or in code for 0, and whether there is a `{`.
    /// With `opened`, the string is the one that opens on this line.
    fn braces_in(&self, string: usize, opened: bool) -> (i32, bool) {
        if string == 0 {
            return (self.delta, self.opens);
        }
        let from = self.opened.filter(|_| opened).map_or(0, |(_, from)| from);
        let braces = self.text_braces[from..].iter();
        let braces = braces.filter(|(of, _)| *of == string);
        braces.fold((0, false), |(delta, opens), (_, brace)| match brace {
            b'{' => (delta + 1, true),
            _ => (delta - 1, opens),
        })
    }
}

fn scan_lines(lines: &[&str], lang: Language) -> Vec<LineInfo> {
    let mut scanner = Scanner::new(lang);
    // For each open string
    let mut text_depths: Vec<i32> = Vec::new();
    let mut text_blocks: Vec<TextBlock> = Vec::new();
    let scan = |(idx, line): (usize, &&str)| {
        let in_comment = scanner.in_comment();
        let string = if scanner.in_text() {
            scanner.strings()
        } else {
            0
        };
        let text_depth = text_depths.last().map_or(0, |depth| *depth);
        let text_block = text_blocks.last().copied();
        let mut strings = scanner.strings();
        let mut text_braces = Vec::new();
        // For each open string, where it opened on this line
        let mut openings = vec![(0, 0); strings];
        let (mut delta, mut opens, mut code_end, mut parens) = (0, false, 0, 0);
        scanner.line_in_strings(line, |kind, part, inside| {
            let (start, text) = (part.start, &line[part]);
            strings = strings.min(inside);
            text_depths.resize(inside, 0);
            openings.resize(inside, (start, text_braces.len()));
            let string = (idx, start);
            text_blocks.resize(
                inside,
                TextBlock {
                    open: string,
                    string,
                },
            );
            if kind == Kind::Text {
                let bytes = text.bytes().enumerate();
                for (at, brace) in bytes.filter(|(_, c)| matches!(c, b'{' | b'}')) {
                    text_braces.push((inside, brace));
                    let depth = &mut text_depths[inside - 1];
                    if brace == b'{' && *depth == 0 {
                        text_blocks[inside - 1].open = (idx, start + at);
                    }
                    *depth = (*depth + if brace == b'{' { 1 } else { -1 }).max(0);
                }
            }
            if kind == Kind::Code {
                for c in text.bytes() {
                    match c {
                        b'{' => {
                            delta += 1;
                            opens = true;
                        }
                        b'}' => delta -= 1,
                        _ => {}
                    }
                    match c {
                        b')' | b']' | b'}' => parens += 1,
                        b'(' | b'[' | b'{' => parens -= 1,
                        _ => {}
                    }
                }
            }
            if matches!(kind, Kind::Code | Kind::Text) && !text.trim().is_empty() {
                code_end = start + text.trim_end().len();
            }
        });
        text_depths.resize(scanner.strings(), 0);
        text_blocks.truncate(scanner.strings());
        let strings = strings.min(scanner.strings());
        let opened = openings.last().copied();
        LineInfo {
            in_comment,
            delta,
            parens,
            opens,
            code_end,
            in_text: scanner.in_text(),
            string,
            strings,
            text_depth: if string > 0 { text_depth } else { 0 },
            text_block: text_block.filter(|_| string > 0 && text_depth > 0),
            text_braces,
            opened: opened.filter(|_| scanner.in_text() && strings < scanner.strings()),
        }
    };
    lines.iter().enumerate().map(scan).collect()
}

/// Where the parameter list whose `(` is at byte `open` of line `idx` closes: that line,
/// and what follows the `)` on it.
fn params_end<'a>(
    lines: &[&'a str],
    lang: Language,
    idx: usize,
    open: usize,
) -> Option<(usize, &'a str)> {
    let mut scanner = Scanner::new(lang);
    let mut depth = 0usize;
    for (end, line) in lines.iter().enumerate().skip(idx).take(SIGNATURE_MAX_LINES) {
        let from = if end == idx { open } else { 0 };
        let mut close = None;
        scanner.line(&line[from..], |kind, part| {
            if kind != Kind::Code || close.is_some() {
                return;
            }
            let start = from + part.start;
            for (i, c) in line[from..][part].bytes().enumerate() {
                match c {
                    b'(' => depth += 1,
                    b')' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            close = Some(start + i);
                            return;
                        }
                    }
                    _ => {}
                }
            }
        });
        if let Some(close) = close {
            return Some((end, line[close + 1..].trim()));
        }
    }
    None
}

/// One line without its closing comment, read as if nothing goes on from the line above.
fn code_part(line: &str, lang: Language) -> &str {
    &line[..scan_lines(&[line], lang)[0].code_end]
}

const SIGNATURE_MAX_LINES: usize = 40;

/// The line that ends the signature of a class method or a top-level arrow function, in
/// the forms `classify_ts_js` cannot tell from one line: `#name(`, `[name](`, `*name(`,
/// `name<T>(` and parameters over several lines.
fn js_signature_end(lines: &[&str], idx: usize, depth: i32) -> Option<usize> {
    let line = lines[idx].trim_end();
    let core = strip_leading_words(line, JS_MODIFIERS);
    let after_name = if depth == 1 {
        let name = ["get ", "set "]
            .iter()
            .find_map(|word| core.strip_prefix(word))
            .unwrap_or(core)
            .trim_start_matches(['*', ' ']);
        let name = name.strip_prefix('#').unwrap_or(name);
        let end = if name.starts_with('[') {
            skip_balanced_delim(name.as_bytes(), 0, b'[', b']')?
        } else {
            name.find(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')?
        };
        if end == 0 || JS_STATEMENTS.contains(&&name[..end]) {
            return None;
        }
        &name[end..]
    } else if depth == 0 && (starts_with_kw(core, "const") || starts_with_kw(core, "let")) {
        let value = core.split_once(" = ")?.1;
        value.strip_prefix("async ").unwrap_or(value)
    } else {
        return None;
    };
    let mut params = after_name.trim_start();
    if params.starts_with('<') {
        let end = skip_balanced_delim(params.as_bytes(), 0, b'<', b'>')?;
        params = params[end..].trim_start();
    }
    if !params.starts_with('(') {
        return None;
    }
    let (end, rest) = params_end(lines, Language::TypeScript, idx, line.len() - params.len())?;
    let found = if depth == 1 {
        rest.starts_with(['{', ':'])
            || rest.is_empty() && lines.get(end + 1).is_some_and(|next| next.trim() == "{")
    } else {
        rest.starts_with("=>") || rest.starts_with(':') && rest.contains("=>")
    };
    found.then_some(end)
}

/// The line where the body of a C-like function opens, if a function starts at `idx`:
/// its `{` may be on a later line, after more parameters or a constructor's initializers.
fn c_signature_end(
    lines: &[&str],
    lang: Language,
    info: &[LineInfo],
    idx: usize,
    depth: i32,
) -> Option<usize> {
    let trimmed = lines[idx].trim();
    if trimmed.starts_with(['#', '/', '*', '{', '}', '@', ':'])
        || [
            "if",
            "else",
            "for",
            "foreach",
            "while",
            "do",
            "switch",
            "when",
            "try",
            "catch",
            "using",
            "lock",
            "fixed",
            "synchronized",
            "return",
        ]
        .iter()
        .any(|word| starts_with_kw(trimmed, word))
    {
        return None;
    }
    let open = lines[idx].find('(')?;
    let head = lines[idx][..open].trim();
    let is_name = head.contains("operator") || !head.contains(['=', '"', ';', '{', ',', '.', '?']);
    // Deeper down a call with a trailing block looks the same, but has no return type
    if head.is_empty() || !is_name || depth > 1 && !head.contains(' ') {
        return None;
    }
    let (mut end, rest) = params_end(lines, lang, idx, open)?;
    let mut text = code_part(rest, lang);
    let mut initializers = false;
    let mut read = end - idx;
    let mut open: i32 = -info[idx..end].iter().map(|line| line.parens).sum::<i32>();
    loop {
        let one_line = text.ends_with('}') && text.contains(") {");
        if text.starts_with('{') || text.ends_with('{') || one_line {
            return Some(end);
        }
        if text.contains([';', '=']) || read >= SIGNATURE_MAX_LINES {
            return None;
        }
        // Constructor initializers go on after a comma
        initializers |= text.starts_with(':');
        let mut goes_on = text.ends_with(',');
        open -= info[end].parens;
        end += 1;
        // The text of a string opens no body, but code after it may
        let in_string = |i: usize| info[i].strings > info[idx].strings;
        loop {
            let line = info.get(end)?;
            let from_string = line.string > info[idx].string || in_string(end - 1);
            if from_string && !line.in_text && !in_string(end) {
                let code = &lines[end][..line.code_end];
                if line.opens && code.ends_with('{') {
                    return Some(end);
                }
                if code.ends_with(';') {
                    return None;
                }
                goes_on = code.ends_with(',');
            } else if !from_string && !in_string(end) && !lines[end].trim().is_empty() {
                break;
            }
            open -= line.parens;
            read += usize::from(!from_string && !in_string(end));
            end += 1;
        }
        read += 1;
        text = code_part(lines[end].trim(), lang);
        // They also go on in open brackets
        goes_on = initializers && (goes_on || open > 0);
        if !goes_on && !text.starts_with(['{', ':', ',']) {
            return None;
        }
    }
}

/// Bounds the search for the end of a signature whose brackets are never closed.
const SIGNATURE_SCAN_LINES: usize = 1000;

/// The line where the signature of a Rust, Swift or Go declaration at `idx` ends, and
/// whether a `{` opens its body there. A trait method, a protocol requirement or a Go
/// function written in assembly has none, so the next `{` is not its own.
fn signature_end(lines: &[&str], lang: Language, idx: usize) -> Option<(usize, bool)> {
    let rust = lang == Language::Rust;
    let mut scanner = Scanner::new(lang);
    // The brackets open so far. Only Rust needs its `<`: they may hold braces, as in
    // `Matrix<{ N + 1 }>`. One that is a comparison goes with the bracket around it.
    let mut brackets: Vec<u8> = Vec::new();
    // How many of them are not `<`
    let mut nested = 0;
    let mut previous = b' ';
    let mut goes_on = false;
    let holds_items = rust && lines[idx].contains("macro_rules!");
    // The last line with code, and whether the declaration may be complete there
    let mut last: Option<(usize, bool)> = None;
    let window = lines.iter().enumerate().skip(idx);
    for (i, line) in window.take(SIGNATURE_SCAN_LINES) {
        let mut code = String::new();
        scanner.line(line, |kind, part| match kind {
            Kind::Code => code.push_str(&line[part]),
            Kind::Text => code.push('"'),
            _ => {}
        });
        let code = code.trim();
        // Conditions stand between the parts of a signature as well as between members
        if code.is_empty() || lang == Language::Swift && is_swift_condition(code) {
            continue;
        }
        if let Some((end, true)) = last
            && starts_swift_member(code)
        {
            return Some((end, false));
        }
        // Without a `;` or `{` of its own, as in a table inside a macro call. After a
        // comma, an `impl` can only be a type between `<` and `>`
        let complete = !goes_on || previous == b',' && brackets.is_empty();
        if rust
            && i > idx
            && !holds_items
            && !brackets.contains(&b'{')
            && starts_rust_item(code, nested == 0 && complete)
        {
            return None;
        }
        for c in code.bytes().filter(|c| !c.is_ascii_whitespace()) {
            let argument = !brackets.is_empty() && matches!(previous, b'<' | b',' | b'=');
            match c {
                b'{' if nested == 0 && !argument => return Some((i, true)),
                b';' if nested == 0 => return Some((i, false)),
                b'(' | b'[' | b'{' => {
                    brackets.push(c);
                    nested += 1;
                }
                b'<' if rust => brackets.push(c),
                b'>' if previous != b'-' && brackets.last() == Some(&b'<') => {
                    brackets.pop();
                }
                b')' | b']' | b'}' => {
                    brackets.truncate(brackets.iter().rposition(|&open| open != b'<')?);
                    nested -= 1;
                }
                _ => {}
            }
            previous = c;
        }
        if lang == Language::Go && brackets.is_empty() {
            return Some((i, false));
        }
        goes_on = code.ends_with([',', ':', '&', '=', '<'])
            || code.ends_with("->")
            || code.split_whitespace().next_back() == Some("where");
        last = Some((
            i,
            lang == Language::Swift && brackets.is_empty() && !goes_on,
        ));
    }
    // The file ends with it
    last.filter(|&(_, complete)| complete && idx + SIGNATURE_SCAN_LINES >= lines.len())
        .map(|(end, _)| (end, false))
}

/// Whether a line of Rust starts another item: with a keyword that no signature holds
/// outside braces, or with `impl` where it is no type.
fn starts_rust_item(code: &str, complete: bool) -> bool {
    let core = strip_leading_words(
        code,
        &["pub", "async", "unsafe", "const", "extern", "default"],
    );
    let core = core.trim_start_matches('"').trim_start();
    // `fn(` is a type
    let named = |rest: &str| {
        let rest = rest.trim_start();
        rest.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$'))
    };
    ["struct", "enum", "trait", "mod", "macro_rules!"]
        .iter()
        .any(|word| starts_with_kw(core, word))
        || starts_with_kw(core, "fn") && named(&core[2..])
        || complete && starts_with_kw(core, "impl")
}

fn is_swift_condition(code: &str) -> bool {
    ["#if", "#elseif", "#else", "#endif"]
        .iter()
        .any(|word| starts_with_kw(code, word))
}

/// Whether a line of Swift starts another declaration, or ends the type around it,
/// rather than going on with the signature above.
fn starts_swift_member(code: &str) -> bool {
    code.starts_with(['}', '@', '#'])
        || SWIFT_MEMBER_WORDS
            .iter()
            .any(|word| starts_with_kw(code, word))
}

const SWIFT_MEMBER_WORDS: &[&str] = &[
    "func",
    "init",
    "deinit",
    "subscript",
    "var",
    "let",
    "case",
    "associatedtype",
    "typealias",
    "struct",
    "class",
    "enum",
    "actor",
    "protocol",
    "extension",
    "macro",
    "import",
    "operator",
    "precedencegroup",
    "public",
    "private",
    "fileprivate",
    "internal",
    "package",
    "open",
    "final",
    "static",
    "override",
    "mutating",
    "nonmutating",
    "borrowing",
    "consuming",
    "__consuming",
    "convenience",
    "required",
    "optional",
    "dynamic",
    "indirect",
    "nonisolated",
    "isolated",
    "distributed",
    "lazy",
    "weak",
    "unowned",
    "prefix",
    "infix",
    "postfix",
];

/// The string that holds the declaration on line `idx`, or 0 if it is code, and whether
/// that string opens on this line.
fn string_of(lines: &[&str], lang: Language, info: &[LineInfo], idx: usize) -> (usize, bool) {
    let line = &info[idx];
    if line.strings < line.string && line.opens {
        return (0, false); // the string ends here and code opens a block after it
    }
    // `const char* s = R"(void main() {`, which looks like a function in these languages
    let c_like = matches!(lang, Language::CLike | Language::CSharp | Language::Kotlin);
    match line.text_braces.last() {
        Some((string, _))
            if c_like
                && line.opened.is_some()
                && !line.opens
                && lines[idx].trim_end().ends_with('{') =>
        {
            (*string, true)
        }
        _ => (line.string, false),
    }
}

/// For a declaration that starts in code on line `idx` and of which `string`, which opens
/// there, is only a part, as in `void parse(std::string s = R"({`: the line where its body
/// opens and `true`, or where it ends and `false` if it has no body, as in
/// `fun json() = """{`.
fn body_after_string(
    lines: &[&str],
    info: &[LineInfo],
    idx: usize,
    string: usize,
) -> Option<(usize, bool)> {
    let (at, _) = info[idx].opened?;
    let (head, text) = lines[idx].split_at(at);
    let (name, params) = head.split_once('(')?;
    // `x = run(R"(void main() {`: the function is in the string
    let declares = text.contains(')');
    if info[idx].string > 0 || name.contains('=') && declares {
        return None;
    }
    let after = params.split_once(')').map_or("", |(_, rest)| rest);
    // `A(int b) : text(R"({`, whose initializers go on after a comma
    let initializers = after.trim_start().starts_with(':');
    let expression = after.contains('=');
    let mut open = 0;
    let mut read = 0;
    for (i, line) in info.iter().enumerate().skip(idx) {
        if line.opens && line.strings < string {
            return Some((i, true));
        }
        open -= line.parens;
        if line.in_text {
            continue;
        }
        let code = lines[i][..line.code_end].trim_end();
        let mut next = lines[i + 1..].iter().map(|l| l.trim_start());
        let goes_on = open > 0
            || initializers && code.ends_with(',')
            || expression && code.ends_with('+')
            || next
                .find(|l| !l.is_empty())
                .is_some_and(|l| l.starts_with(['{', ':', '.', '?']));
        read += 1;
        if !goes_on || code.ends_with(';') {
            return (expression || !declares).then_some((i, false));
        }
        if read > SIGNATURE_MAX_LINES {
            return None;
        }
    }
    None
}

/// Find the 0-based closing line of a block starting at `start_idx` at `base_depth`, whose
/// signature ends at `sig_end`: braces up to there may belong to its parameters. If it is
/// in a string, as `string_of` tells, only braces in that string count, and it ends there
/// at the latest. For one in code, the lines inside a string in it do not count.
fn find_block_end(
    lines: &[&str],
    lang: Language,
    info: &[LineInfo],
    start_idx: usize,
    sig_end: usize,
    base_depth: i32,
    (string, opened_here): (usize, bool),
) -> usize {
    let js = matches!(lang, Language::TypeScript | Language::JavaScript);
    let indent = |line: &str| line.len() - line.trim_start().len();
    let code = |i: usize| &lines[i][..info[i].code_end];
    let mut depth = base_depth;
    let mut opened = false;
    // A JS arrow function whose body starts below its `=>`: that body may be any
    // expression, so braces do not tell where it ends
    let expression = js
        && code(sig_end).ends_with("=>")
        && info[start_idx..=sig_end]
            .iter()
            .map(|line| line.braces_in(string, false).0)
            .sum::<i32>()
            == 0;
    for (i, line) in info.iter().enumerate().skip(start_idx) {
        let (delta, opens) = line.braces_in(string, opened_here && i == start_idx);
        depth += delta;
        if string == 0 && line.strings > info[start_idx].strings {
            continue;
        }
        if opens && !expression {
            opened = true;
        }
        if !opened && depth < base_depth {
            // Crossed an enclosing closing brace before opening one (e.g. protocol requirement)
            return start_idx;
        }
        let string_ends =
            line.strings < string && (i > start_idx || line.string == string && !opened_here);
        // The text of a string ends nothing but what is in it
        if !string_ends && (i < sig_end || line.in_text && string == 0) {
            continue;
        }
        if opened && depth <= base_depth {
            return i;
        }
        if string_ends {
            return if opened || expression { i } else { start_idx };
        }
        // A declaration that ends before any `{` (trait method, prototype, unit struct)
        if !opened && (!expression || depth == base_depth) && code(i).ends_with(';') {
            return i;
        }
        // JS without semicolons: the next statement starts at the declaration's indentation
        if !opened && js && depth == base_depth {
            let next = lines[i + 1..].iter().find(|l| !l.trim().is_empty());
            if next.is_none_or(|l| {
                indent(l) <= indent(lines[start_idx])
                    && l.trim_start().starts_with(|c: char| {
                        c.is_alphanumeric() || matches!(c, '_' | '$' | '#' | '@' | '/' | '*' | '[')
                    })
            }) {
                return i;
            }
        }
        // If no `{` appeared within 20 lines (e.g. protocol method declaration or typealias), stop.
        if !opened && !expression && i >= sig_end + 20 {
            return start_idx;
        }
    }
    start_idx
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclKind {
    Import,
    Container, // struct, class, enum, protocol, extension, impl, trait, interface, mod
    Callable,  // func, fn, init, function, method, arrow fn
    Marker,    // // MARK: ...
    Property,  // typealias, const, top-level var/let
    None,
}

fn classify_brace_line(trimmed: &str, lang: Language, depth: i32) -> DeclKind {
    if trimmed.is_empty() {
        return DeclKind::None;
    }

    if lang == Language::Swift && trimmed.starts_with("//") {
        let body = trimmed.trim_start_matches('/').trim_start();
        if body.starts_with("MARK:") {
            return DeclKind::Marker;
        }
        return DeclKind::None;
    }

    if trimmed.starts_with("//") || trimmed.starts_with("/*") || trimmed.starts_with('*') {
        return DeclKind::None;
    }

    match lang {
        Language::Swift => classify_swift(trimmed, depth),
        Language::Rust => classify_rust(trimmed, depth),
        Language::TypeScript | Language::JavaScript => classify_ts_js(trimmed, depth),
        Language::Go => classify_go(trimmed, depth),
        Language::CLike | Language::CSharp | Language::Kotlin => classify_c_like(trimmed, depth),
        _ => DeclKind::None,
    }
}

fn strip_leading_words<'a>(mut s: &'a str, prefixes: &[&str]) -> &'a str {
    loop {
        let mut changed = false;
        s = s.trim_start();
        // Skip Swift/Java/TS attributes like @MainActor, @Observable, @discardableResult
        if s.starts_with('@')
            && let Some(end) = skip_attribute(s)
        {
            s = &s[end..];
            continue;
        }
        for &p in prefixes {
            if let Some(rest) = s.strip_prefix(p) {
                let next_ok = rest.is_empty()
                    || rest.starts_with(char::is_whitespace)
                    || rest.starts_with('(');
                if next_ok {
                    // Handle Swift `private(set)` or Rust `pub(crate)`
                    if rest.starts_with('(') {
                        if let Some(close) = rest.find(')') {
                            s = &rest[close + 1..];
                            changed = true;
                            break;
                        }
                    } else {
                        s = rest;
                        changed = true;
                        break;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    s.trim_start()
}

fn skip_attribute(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'@') {
        return None;
    }
    let mut i = 1;
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
    {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b'(' {
        let mut paren = 1;
        i += 1;
        while i < bytes.len() && paren > 0 {
            if bytes[i] == b'(' {
                paren += 1;
            } else if bytes[i] == b')' {
                paren -= 1;
            }
            i += 1;
        }
    }
    Some(i)
}

fn starts_with_kw(s: &str, kw: &str) -> bool {
    if let Some(rest) = s.strip_prefix(kw) {
        rest.is_empty()
            || !rest
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
    } else {
        false
    }
}

fn classify_swift(trimmed: &str, depth: i32) -> DeclKind {
    if trimmed.starts_with("import ") || trimmed.starts_with("@testable import ") {
        return DeclKind::Import;
    }
    let core = strip_leading_words(
        trimmed,
        &[
            "public",
            "private",
            "fileprivate",
            "internal",
            "open",
            "final",
            "static",
            "class",
            "override",
            "mutating",
            "nonmutating",
            "convenience",
            "required",
            "indirect",
            "nonisolated",
            "isolated",
            "lazy",
            "weak",
            "unowned",
            "async",
            "distributed",
            "package",
        ],
    );
    // Note: "class" was in modifiers (for `class func`); check original for `class Foo`
    let core_no_class_mod = strip_leading_words(
        trimmed,
        &[
            "public",
            "private",
            "fileprivate",
            "internal",
            "open",
            "final",
            "indirect",
            "nonisolated",
            "distributed",
            "package",
        ],
    );

    if starts_with_kw(core_no_class_mod, "struct")
        || starts_with_kw(core_no_class_mod, "class")
        || starts_with_kw(core_no_class_mod, "actor")
        || starts_with_kw(core_no_class_mod, "enum")
        || starts_with_kw(core_no_class_mod, "protocol")
        || starts_with_kw(core_no_class_mod, "extension")
    {
        // Guard against `class func` or `class var`
        if starts_with_kw(core_no_class_mod, "class") {
            let after_class = core_no_class_mod["class".len()..].trim_start();
            if starts_with_kw(after_class, "func")
                || starts_with_kw(after_class, "var")
                || starts_with_kw(after_class, "let")
            {
                return if starts_with_kw(after_class, "func") {
                    DeclKind::Callable
                } else {
                    DeclKind::Property
                };
            }
        }
        return DeclKind::Container;
    }

    if starts_with_kw(core, "func")
        || starts_with_kw(core, "init")
        || starts_with_kw(core, "deinit")
        || starts_with_kw(core, "subscript")
    {
        return DeclKind::Callable;
    }

    if depth == 0 && starts_with_kw(core, "typealias") {
        return DeclKind::Property;
    }

    // Computed properties like `var body: some View {` at depth 1
    if depth == 1 && starts_with_kw(core, "var") && trimmed.contains("body:") {
        return DeclKind::Callable;
    }

    DeclKind::None
}

fn classify_rust(trimmed: &str, depth: i32) -> DeclKind {
    if trimmed.starts_with("use ") || trimmed.starts_with("pub use ") {
        return DeclKind::Import;
    }
    let core = strip_leading_words(
        trimmed,
        &["pub", "async", "unsafe", "const", "extern", "default"],
    );
    // The ABI string of `extern "C" fn` or `unsafe extern "C" {`
    let core = match core.strip_prefix('"').and_then(|rest| rest.split_once('"')) {
        Some((_, rest)) => rest.trim_start(),
        None => core,
    };
    if core.starts_with('{') && trimmed.contains("extern") {
        return DeclKind::Container;
    }
    if starts_with_kw(core, "struct")
        || starts_with_kw(core, "enum")
        || starts_with_kw(core, "trait")
        || starts_with_kw(core, "impl")
        || (starts_with_kw(core, "mod") && trimmed.contains('{'))
    {
        return DeclKind::Container;
    }
    if starts_with_kw(core, "fn") || starts_with_kw(core, "macro_rules!") {
        return DeclKind::Callable;
    }
    if depth == 0
        && (starts_with_kw(core, "type")
            || starts_with_kw(core, "mod")
            || starts_with_kw(core, "static"))
    {
        return DeclKind::Property;
    }
    DeclKind::None
}

const JS_MODIFIERS: &[&str] = &[
    "export",
    "default",
    "declare",
    "abstract",
    "async",
    "public",
    "private",
    "protected",
    "static",
    "readonly",
    "override",
];

/// Words before a `(` that start a statement, not a method.
const JS_STATEMENTS: &[&str] = &[
    "if", "else", "for", "while", "switch", "catch", "return", "function",
];

fn classify_ts_js(trimmed: &str, depth: i32) -> DeclKind {
    if trimmed.starts_with("import ") || trimmed.starts_with("import{") {
        return DeclKind::Import;
    }
    let core = strip_leading_words(trimmed, JS_MODIFIERS);
    if starts_with_kw(core, "class")
        || starts_with_kw(core, "interface")
        || starts_with_kw(core, "enum")
        || starts_with_kw(core, "namespace")
    {
        return DeclKind::Container;
    }
    if starts_with_kw(core, "function") {
        return DeclKind::Callable;
    }
    if depth == 0 && starts_with_kw(core, "type") {
        return DeclKind::Property;
    }
    if depth == 0
        && (starts_with_kw(core, "const") || starts_with_kw(core, "let"))
        && (trimmed.contains("=>") || trimmed.contains("function("))
    {
        return DeclKind::Callable;
    }
    // Class methods at depth 1: `foo(bar: string) {` or `constructor(...) {`
    if depth == 1
        && !JS_STATEMENTS.iter().any(|word| starts_with_kw(core, word))
        && let Some(paren) = core.find('(')
    {
        let name = core[..paren].trim();
        if !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '$' || c == ' ')
            && (trimmed.ends_with('{') || trimmed.contains("):"))
        {
            return DeclKind::Callable;
        }
    }
    DeclKind::None
}

fn classify_go(trimmed: &str, depth: i32) -> DeclKind {
    if trimmed.starts_with("import ") || trimmed == "import (" {
        return DeclKind::Import;
    }
    if depth == 0 && trimmed.starts_with("package ") {
        return DeclKind::Property;
    }
    if depth == 0 && starts_with_kw(trimmed, "type") {
        if trimmed.contains("struct") || trimmed.contains("interface") {
            return DeclKind::Container;
        }
        return DeclKind::Property;
    }
    if depth == 0 && starts_with_kw(trimmed, "func") {
        return DeclKind::Callable;
    }
    DeclKind::None
}

fn classify_c_like(trimmed: &str, depth: i32) -> DeclKind {
    if trimmed.starts_with("#include ") || trimmed.starts_with("#import ") {
        return DeclKind::Import;
    }
    let core = strip_leading_words(
        trimmed,
        &[
            "public",
            "private",
            "protected",
            "static",
            "final",
            "abstract",
            "virtual",
            "inline",
            "extern",
            "override",
            "async",
            "sealed",
            "open",
            "data",
            "internal",
        ],
    );
    if starts_with_kw(core, "class")
        || starts_with_kw(core, "struct")
        || starts_with_kw(core, "enum")
        || starts_with_kw(core, "interface")
        || starts_with_kw(core, "namespace")
        || trimmed.starts_with("@interface")
        || trimmed.starts_with("@implementation")
        || trimmed.starts_with("@protocol")
    {
        return DeclKind::Container;
    }
    // Obj-C methods `- (void)foo` / `+ (instancetype)bar`
    if (trimmed.starts_with("- (") || trimmed.starts_with("+ (")) && depth <= 1 {
        return DeclKind::Callable;
    }
    // Top-level or class-level C/C++/Java/Kotlin function with `(` and `{`
    if depth <= 1
        && trimmed.contains('(')
        && trimmed.ends_with('{')
        && !starts_with_kw(core, "if")
        && !starts_with_kw(core, "for")
        && !starts_with_kw(core, "while")
        && !starts_with_kw(core, "switch")
        && !starts_with_kw(core, "catch")
    {
        return DeclKind::Callable;
    }
    DeclKind::None
}

pub(super) fn outline_brace_lang(lines: &[&str], lang: Language) -> Vec<String> {
    let info = scan_lines(lines, lang);
    let mut out = Vec::new();

    let mut depth: i32 = 0;
    let mut i = 0;
    let mut import_start: Option<usize> = None;
    let mut import_end: usize = 0;
    let mut import_count: usize = 0;
    let mut import_samples: Vec<String> = Vec::new();

    let flush_imports = |out: &mut Vec<String>,
                         import_start: &mut Option<usize>,
                         import_end: usize,
                         import_count: &mut usize,
                         import_samples: &mut Vec<String>| {
        if let Some(start) = import_start.take() {
            let range = if start == import_end {
                format!("L{}", start + 1)
            } else {
                format!("L{}-{}", start + 1, import_end + 1)
            };
            let preview = if import_samples.is_empty() {
                String::new()
            } else if *import_count > import_samples.len() {
                format!(
                    " ({}, +{} more)",
                    import_samples.join(", "),
                    *import_count - import_samples.len()
                )
            } else {
                format!(" ({})", import_samples.join(", "))
            };
            out.push(format!(
                "{range:>11}| // {} imports{preview}",
                *import_count
            ));
            *import_count = 0;
            import_samples.clear();
        }
    };

    while i < lines.len() {
        let trimmed = lines[i].trim();
        let LineInfo {
            delta, in_comment, ..
        } = info[i];
        let mut string = string_of(lines, lang, &info, i);
        // With the braces around it in its string
        let level = match string {
            (0, _) | (_, true) => depth,
            _ => depth + info[i].text_depth,
        };

        // Handle Go multi-line `import ( ... )`
        if lang == Language::Go && trimmed == "import (" && depth == 0 && !in_comment {
            let start = i;
            let mut count = 0;
            i += 1;
            while i < lines.len() && lines[i].trim() != ")" {
                let t = lines[i].trim();
                if !t.is_empty() && !t.starts_with("//") {
                    count += 1;
                }
                i += 1;
            }
            out.push(format!(
                "{:>11}| // {count} imports",
                format!("L{}-{}", start + 1, (i + 1).min(lines.len()))
            ));
            i += 1;
            continue;
        }

        // Directly in a block of a JS string, `name(…) {` is a method only if that block is
        // a class: a field in a GraphQL query looks the same. One level deeper, the rules
        // leave out methods and nothing else. The code around the string does not matter.
        let js = matches!(lang, Language::TypeScript | Language::JavaScript);
        let block = info[i]
            .text_block
            .filter(|_| js && string.0 > 0 && info[i].text_depth == 1);
        let rules = match block {
            Some(block) if block.is_class(lines) => 1,
            Some(_) => 2,
            None => level,
        };

        let declares = level <= 2 && !in_comment;
        let mut kind = if declares {
            classify_brace_line(trimmed, lang, rules)
        } else {
            DeclKind::None
        };
        let mut sig_end = i;
        if declares && matches!(kind, DeclKind::None | DeclKind::Callable) {
            let found = match lang {
                Language::TypeScript | Language::JavaScript => js_signature_end(lines, i, rules)
                    .or_else(|| {
                        let open = lines[i].find('(').filter(|_| kind == DeclKind::Callable)?;
                        let (end, rest) = params_end(lines, lang, i, open)?;
                        // Not a call whose callback holds the body
                        (rest.starts_with(['{', ':']) || rest.starts_with("=>")).then_some(end)
                    }),
                Language::CLike | Language::CSharp | Language::Kotlin => {
                    c_signature_end(lines, lang, &info, i, level)
                }
                _ => None,
            };
            if let Some(end) = found {
                kind = DeclKind::Callable;
                sig_end = end;
            }
        }
        // Where a declaration without a body ends
        let mut no_body = None;
        if matches!(kind, DeclKind::Container | DeclKind::Callable)
            && matches!(lang, Language::Rust | Language::Swift | Language::Go)
        {
            // In a string that started above, the text is read as code up to where it ends
            let within = match i.checked_sub(1) {
                Some(above) if info[above].in_text => {
                    let same = |line: &&LineInfo| line.in_text && line.string == info[i].string;
                    &lines[..i + info[i..]
                        .iter()
                        .take(SIGNATURE_SCAN_LINES + 1)
                        .take_while(same)
                        .count()
                        .max(1)]
                }
                _ => lines,
            };
            match signature_end(within, lang, i) {
                Some((end, true)) => sig_end = end,
                Some((end, false)) => no_body = Some(end),
                None => {}
            }
        }
        if let (DeclKind::Container | DeclKind::Callable, (inside, true)) = (kind, string)
            && let Some((line, opens)) = body_after_string(lines, &info, i, inside)
        {
            string = (0, false);
            sig_end = sig_end.max(line);
            no_body = (!opens).then_some(line);
        }

        if kind == DeclKind::Import && level == 0 {
            if import_start.is_none() {
                import_start = Some(i);
            }
            import_end = i;
            import_count += 1;
            if import_samples.len() < 4 {
                let name = extract_import_name(trimmed);
                if !name.is_empty() {
                    import_samples.push(name);
                }
            }
            depth += delta;
            if lang == Language::Rust && delta > 0 {
                // Keep a grouped Rust use statement together across its member lines.
                let mut balance = delta;
                while balance > 0 && i + 1 < lines.len() {
                    i += 1;
                    let next_delta = info[i].delta;
                    depth += next_delta;
                    balance += next_delta;
                    import_end = i;
                }
            }
            i += 1;
            continue;
        } else if !trimmed.is_empty() {
            flush_imports(
                &mut out,
                &mut import_start,
                import_end,
                &mut import_count,
                &mut import_samples,
            );
        }

        match kind {
            DeclKind::Marker => {
                let indent = "  ".repeat(level.max(0) as usize);
                out.push(format!(
                    "{:>11}| {indent}{}",
                    format!("L{}", i + 1),
                    trimmed
                ));
                depth += delta;
                i += 1;
            }
            DeclKind::Container => {
                let start_idx = find_brace_decorator_start(lines, &info, i, lang);
                let end_idx = no_body.unwrap_or_else(|| {
                    find_block_end(lines, lang, &info, i, sig_end, level, string)
                });
                let range = if end_idx > start_idx {
                    format!("L{}-{}", start_idx + 1, end_idx + 1)
                } else {
                    format!("L{}", start_idx + 1)
                };
                let indent = "  ".repeat(level.max(0) as usize);
                out.push(format!(
                    "{range:>11}| {indent}{}",
                    compact_signature(trimmed)
                ));
                depth += delta;
                i += 1;
            }
            DeclKind::Callable => {
                let start_idx = find_brace_decorator_start(lines, &info, i, lang);
                let end_idx = no_body.unwrap_or_else(|| {
                    find_block_end(lines, lang, &info, i, sig_end, level, string)
                });
                let range = if end_idx > start_idx {
                    format!("L{}-{}", start_idx + 1, end_idx + 1)
                } else {
                    format!("L{}", start_idx + 1)
                };
                let indent = "  ".repeat(level.max(0) as usize);
                out.push(format!(
                    "{range:>11}| {indent}{}",
                    compact_signature(trimmed)
                ));
                // The items in `macro_rules! x ( ... );` are listed, not skipped like a body
                let holds_items = no_body.is_some() && trimmed.contains("macro_rules!");
                if end_idx > i && !holds_items {
                    // Skip the callable's body
                    for line in &info[i..=end_idx] {
                        depth += line.delta;
                    }
                    i = end_idx + 1;
                } else {
                    depth += delta;
                    i += 1;
                }
            }
            DeclKind::Property => {
                let indent = "  ".repeat(level.max(0) as usize);
                out.push(format!(
                    "{:>11}| {indent}{}",
                    format!("L{}", i + 1),
                    compact_signature(trimmed)
                ));
                depth += delta;
                i += 1;
            }
            DeclKind::Import | DeclKind::None => {
                depth += delta;
                i += 1;
            }
        }
    }

    flush_imports(
        &mut out,
        &mut import_start,
        import_end,
        &mut import_count,
        &mut import_samples,
    );

    out
}

/// Walk backward from a brace-language declaration to include any immediately
/// preceding standalone decorators/attributes (e.g. TS `@Component({...})`,
/// Swift `@MainActor`, Rust `#[derive(...)]`, Java/Kotlin `@Override`),
/// stopping if a line has code after the attribute (e.g. `@Input() a = 1;` or
/// `@Published var x = 1`).
fn find_brace_decorator_start(
    lines: &[&str],
    info: &[LineInfo],
    decl_idx: usize,
    lang: Language,
) -> usize {
    let decl_line = lines[decl_idx];
    let decl_indent = decl_line.len() - decl_line.trim_start().len();

    if matches!(lang, Language::Go) {
        let mut start = decl_idx;
        let mut k = decl_idx;
        while k > 0 {
            k -= 1;
            let line = lines[k];
            let trimmed = line.trim();
            let line_indent = line.len() - line.trim_start().len();
            if trimmed.starts_with("//") && line_indent == decl_indent {
                start = k;
            } else {
                break;
            }
        }
        return start;
    }

    let mut start = decl_idx;
    let mut k = decl_idx;
    let mut paren_depth: i32 = 0;

    while k > 0 {
        k -= 1;
        let line = lines[k];
        let trimmed = line.trim();
        let line_indent = line.len() - line.trim_start().len();

        if paren_depth > 0 {
            // Read with the whole file, so brackets in a string over several lines,
            // such as a template, are not counted
            paren_depth += info[k].parens;
            if paren_depth <= 0 {
                paren_depth = 0;
                if is_multiline_attr_open(trimmed, lang) && line_indent == decl_indent {
                    start = k;
                } else {
                    break;
                }
            }
            continue;
        }

        if trimmed.is_empty() {
            break;
        }
        if trimmed.starts_with("///") && line_indent == decl_indent {
            start = k;
            continue;
        }
        if trimmed.starts_with("//") {
            let body = trimmed.trim_start_matches('/').trim_start();
            if body.starts_with("MARK:") {
                break;
            }
            continue;
        }

        // Single-line or multi-line block doc comment `/** ... */` (not `/**/` or `/*!`)
        if trimmed.ends_with("*/") {
            if trimmed.starts_with("/**")
                && !trimmed.starts_with("/**/")
                && !trimmed.starts_with("/*!")
                && line_indent == decl_indent
            {
                start = k;
                continue;
            }
            if !trimmed.contains("/*") {
                // Walk backward to find the opening `/**`
                let mut m = k;
                let mut found_doc = None;
                while m > 0 {
                    m -= 1;
                    let mt = lines[m].trim();
                    if mt.contains("/*") {
                        let m_indent = lines[m].len() - lines[m].trim_start().len();
                        if mt.starts_with("/**")
                            && !mt.starts_with("/**/")
                            && !mt.starts_with("/*!")
                            && m_indent == decl_indent
                        {
                            found_doc = Some(m);
                        }
                        break;
                    }
                }
                if let Some(doc_start) = found_doc {
                    start = doc_start;
                    k = doc_start;
                    continue;
                }
            }
            break;
        }

        if is_standalone_attr_line(trimmed, lang) && line_indent == decl_indent {
            start = k;
            continue;
        }

        // Multi-line decorator/attribute closing line: `})` / `)` for `@...(...)` or `]` for `#[...]`
        let code = code_part(trimmed, lang);
        let closes_attr = match lang {
            Language::Rust => code.ends_with(']'),
            _ => code.ends_with(')'),
        };
        if closes_attr && line_indent >= decl_indent {
            let delta = info[k].parens;
            if delta > 0 {
                paren_depth = delta;
                continue;
            }
        }

        break;
    }

    start
}

fn is_multiline_attr_open(trimmed: &str, lang: Language) -> bool {
    match lang {
        Language::Rust => trimmed.starts_with("#["),
        Language::TypeScript
        | Language::JavaScript
        | Language::Swift
        | Language::CLike
        | Language::CSharp
        | Language::Kotlin => {
            trimmed.starts_with('@')
                && !trimmed.starts_with("@interface")
                && !trimmed.starts_with("@implementation")
                && !trimmed.starts_with("@protocol")
                && !trimmed.starts_with("@end")
        }
        _ => false,
    }
}

/// Returns true iff `trimmed` consists solely of one or more complete attributes/decorators
/// (and optional trailing `//` comment), with no trailing code such as `@Input() a = 1;`.
fn is_standalone_attr_line(trimmed: &str, lang: Language) -> bool {
    let code = code_part(trimmed, lang);
    if code.is_empty() {
        return false;
    }
    let bytes = code.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut count = 0usize;

    match lang {
        Language::Rust => {
            while i < len {
                while i < len && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= len {
                    break;
                }
                if !(i + 1 < len && bytes[i] == b'#' && bytes[i + 1] == b'[') {
                    return false;
                }
                let Some(next) = skip_balanced_delim(bytes, i + 1, b'[', b']') else {
                    return false;
                };
                i = next;
                count += 1;
            }
            count > 0
        }
        Language::TypeScript
        | Language::JavaScript
        | Language::Swift
        | Language::CLike
        | Language::CSharp
        | Language::Kotlin => {
            while i < len {
                while i < len && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i >= len {
                    break;
                }
                if bytes[i] != b'@' {
                    return false;
                }
                let rest = &code[i..];
                if rest.starts_with("@interface")
                    || rest.starts_with("@implementation")
                    || rest.starts_with("@protocol")
                    || rest.starts_with("@end")
                {
                    return false;
                }
                i += 1;
                let name_start = i;
                while i < len
                    && (bytes[i].is_ascii_alphanumeric()
                        || bytes[i] == b'_'
                        || bytes[i] == b'.'
                        || bytes[i] == b'$')
                {
                    i += 1;
                }
                if i == name_start {
                    return false;
                }
                if i < len && bytes[i] == b'(' {
                    let Some(next) = skip_balanced_delim(bytes, i, b'(', b')') else {
                        return false;
                    };
                    i = next;
                }
                count += 1;
            }
            count > 0
        }
        _ => false,
    }
}

fn skip_balanced_delim(bytes: &[u8], start: usize, open: u8, close: u8) -> Option<usize> {
    if bytes.get(start) != Some(&open) {
        return None;
    }
    let len = bytes.len();
    let mut i = start + 1;
    let mut depth = 1usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;

    while i < len && depth > 0 {
        if (in_single || in_double || in_backtick) && bytes[i] == b'\\' && i + 1 < len {
            i += 2;
            continue;
        }
        if !in_double && !in_backtick && bytes[i] == b'\'' {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if !in_single && !in_backtick && bytes[i] == b'"' {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double && bytes[i] == b'`' {
            in_backtick = !in_backtick;
            i += 1;
            continue;
        }
        if !in_single && !in_double && !in_backtick {
            if bytes[i] == open {
                depth += 1;
            } else if bytes[i] == close {
                depth -= 1;
            }
        }
        i += 1;
    }
    if depth == 0 { Some(i) } else { None }
}

fn extract_import_name(trimmed: &str) -> String {
    let is_rust_use = trimmed.starts_with("use ") || trimmed.starts_with("pub use ");
    let s = trimmed
        .trim_start_matches("@testable ")
        .trim_start_matches("pub ")
        .trim_start_matches("import ")
        .trim_start_matches("use ")
        .trim_start_matches("#include ")
        .trim_start_matches("#import ")
        .trim_end_matches(';')
        .trim();
    // For JS/TS `import { a } from "pkg"`
    if let Some((_, from)) = s.rsplit_once(" from ") {
        return from
            .trim_matches(|c| c == '"' || c == '\'' || c == ';')
            .to_string();
    }
    if is_rust_use {
        if let Some((prefix, _)) = s.split_once("::{") {
            return prefix.trim().to_string();
        }
        if s.contains('{') {
            return String::new();
        }
    }
    s.split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|c| c == '"' || c == '\'' || c == '<' || c == '>')
        .to_string()
}
