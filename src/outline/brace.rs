use super::ends::{self, CodeLine, Condition, Head, Statement, code_from, condition};
use super::{SIGNATURE_WIDTH, compact_signature};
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
    /// How many blocks of code are open before and after it. Of the branches of an `#if`,
    /// which may each open the same block, the first counts, and a macro has its own.
    depth: i32,
    after: i32,
    /// It belongs to a `#define` or another directive.
    directive: bool,
    /// It is an `#if`, `#else` or `#endif`, and where the `#endif` is.
    condition: Option<(Condition, Option<usize>)>,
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
            depth: 0,
            after: 0,
            directive: false,
            condition: None,
        }
    };
    let mut info: Vec<LineInfo> = lines.iter().enumerate().map(scan).collect();
    read_depths(lines, lang, &mut info);
    info
}

/// An `#if` that is still open.
struct Branches {
    /// Its `#if` and each `#else`.
    lines: Vec<usize>,
    depth: i32,
    /// The depth at the end of the first branch that can be compiled.
    first: Option<i32>,
    never: bool,
}

fn read_depths(lines: &[&str], lang: Language, info: &mut [LineInfo]) {
    let mut depth = 0;
    let mut open: Vec<Branches> = Vec::new();
    // The depth before the directive that goes on
    let mut before = None;
    for i in 0..lines.len() {
        info[i].depth = depth;
        let in_code = !info[i].in_comment && info[i].string == 0 && before.is_none();
        if in_code && let Some(kind) = condition(lines[i], lang) {
            match (kind, open.last_mut()) {
                (Condition::If { never }, _) => open.push(Branches {
                    lines: vec![i],
                    depth,
                    first: None,
                    never,
                }),
                (Condition::Else, Some(branches)) => {
                    if !branches.never {
                        branches.first.get_or_insert(depth);
                    }
                    branches.never = false;
                    branches.lines.push(i);
                    depth = branches.depth;
                }
                (Condition::End, Some(branches)) => {
                    if branches.never {
                        depth = branches.depth;
                    }
                    depth = branches.first.unwrap_or(depth);
                    for &line in &branches.lines {
                        if let Some((_, end)) = &mut info[line].condition {
                            *end = Some(i);
                        }
                    }
                    open.pop();
                }
                _ => {}
            }
            info[i].condition = Some((kind, None));
            info[i].after = depth;
            continue;
        }
        if in_code && ends::is_directive(lines[i], lang) {
            before = Some(depth);
        }
        depth += info[i].delta;
        if let Some(outside) = before {
            info[i].directive = true;
            if !lines[i].trim_end().ends_with('\\') {
                depth = outside;
                before = None;
            }
        }
        info[i].after = depth;
    }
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

pub(super) const SIGNATURE_MAX_LINES: usize = 40;

/// Whether a class method starts at `idx`, in the forms `classify_ts_js` cannot tell from
/// one line: `#name(`, `[name](`, `*name(`, `name<T>(` and parameters over several lines.
fn is_js_method(lines: &[&str], idx: usize, in_class: bool) -> bool {
    let Some(code) = code_line(lines, idx).filter(|code| code.contains(['(', '<'])) else {
        return false;
    };
    let core = js_core(&code);
    let name = ["get ", "set "]
        .iter()
        .find_map(|word| core.strip_prefix(word))
        .unwrap_or(core)
        .trim_start_matches(['*', ' ']);
    let name = name.strip_prefix('#').unwrap_or(name);
    let end = if name.starts_with('[') {
        skip_balanced_delim(name.as_bytes(), 0, b'[', b']')
    } else {
        name.find(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
    };
    let Some(end) = end.filter(|end| *end > 0) else {
        return false;
    };
    if !in_class && JS_STATEMENTS.contains(&&name[..end]) {
        return false;
    }
    let params = name[end..].trim_start();
    let params = params
        .strip_prefix('?')
        .filter(|_| in_class)
        .unwrap_or(params);
    if !params.starts_with(['(', '<']) {
        return false;
    }
    // Nothing but members stands in a class
    ends::after_params(lines, idx, code.len() - params.len()).is_some_and(|(end, rest)| {
        in_class
            || rest.starts_with(['{', ':'])
            || rest.is_empty() && lines.get(end + 1).is_some_and(|next| next.trim() == "{")
    })
}

/// The code of one JS line, read as if nothing goes on from the line above.
fn code_line(lines: &[&str], idx: usize) -> Option<String> {
    let first = code_from(lines, Language::TypeScript, idx).next();
    first.filter(|line| line.at == idx).map(|line| line.text)
}

/// Words that start a statement, not a function, before a `(`.
const C_STATEMENTS: &[&str] = &[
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
];

/// What can stand on a line of its own between the parameters and the body.
const C_AFTER_PARAMS: &[&str] = &[
    "throws",
    "throw",
    "where",
    "requires",
    "const",
    "volatile",
    "noexcept",
    "override",
    "final",
    "try",
    "__attribute__",
];

/// Where the body of a C-like function opens, if a function starts at `idx`: its `{` may
/// be on a later line, after more parameters, a constructor's initializers or a `throws`.
/// In C# it can end with `=> …;` instead. With `typed`, it needs a return type.
fn c_signature_end(lines: &[&str], lang: Language, idx: usize, typed: bool) -> Option<Head> {
    if !lines[idx].contains('(') {
        return None;
    }
    let mut code = code_from(lines, lang, idx);
    let first = code.next().filter(|line| line.at == idx)?.text;
    let decl = skip_attributes(&first, lang);
    if decl.starts_with(['#', '/', '*', '{', '}', '@', ':', '[', '+', '-'])
        || C_STATEMENTS.iter().any(|word| starts_with_kw(decl, word))
    {
        return None;
    }
    let open = params_open(decl)?;
    let head = without_angles(decl[..open].trim());
    let words = head.trim_end();
    let name = words.rsplit(char::is_whitespace).next().unwrap_or("");
    let is_name = head.contains("operator")
        || !head.contains(['=', '"', ';', '{', ',', '?']) && !name.contains('.');
    // Deeper down a call with a trailing block looks the same, but has no return type
    if head.is_empty() || !is_name || typed && !words.contains([' ', '~']) {
        return None;
    }
    let mut nested = 0usize;
    let mut params_read = false;
    // After a `:`, `throws` or `where`, whose list goes on after a comma
    let mut list = false;
    let mut initializers = false;
    let mut expression = false;
    let mut above = String::new();
    let mut read = 0;
    let first = Some((idx, decl[open..].to_string()));
    let rest = code.map(|line| (line.at, line.text));
    for (line, text) in first.into_iter().chain(rest) {
        let last = above.bytes().last().unwrap_or(b' ');
        if line > idx && nested == 0 && !expression {
            let after_word = above.rsplit(|c: char| !c.is_alphanumeric()).next();
            let goes_on = text.starts_with(['{', ':', '&'])
                || text.starts_with("->")
                || text.starts_with("=>")
                || text.starts_with("||")
                || C_AFTER_PARAMS
                    .iter()
                    .any(|word| starts_with_kw(&text, word))
                // `API_AVAILABLE(…)` below a function with a type
                || words.contains(' ') && starts_with_macro(&text)
                || list && (last == b',' || text.starts_with(','))
                || matches!(last, b':' | b'&' | b'|')
                || above.ends_with("->")
                || after_word.is_some_and(|word| {
                    matches!(word, "throws" | "where" | "requires" | "noexcept")
                });
            if !goes_on {
                return None;
            }
        }
        if ["throws", "where"].iter().any(|word| has_word(&text, word)) {
            list = true;
        }
        let bytes = text.as_bytes();
        let mut previous = if line == idx { b' ' } else { last };
        for (at, &c) in bytes.iter().enumerate() {
            let next = bytes.get(at + 1).copied().unwrap_or(b' ');
            match c {
                b'(' | b'[' => nested += 1,
                b'{' if nested > 0 || expression => nested += 1,
                // `size{0}`, not the body
                b'{' if initializers
                    && (previous.is_ascii_alphanumeric() || matches!(previous, b'_' | b'>')) =>
                {
                    nested += 1;
                }
                b'{' => return Some(Head::Body(line)),
                b')' | b']' | b'}' => {
                    nested = nested.checked_sub(1)?;
                    params_read |= nested == 0;
                }
                b';' if nested == 0 && expression => return Some(Head::Ends(line)),
                b';' if nested == 0 => return None,
                b'=' if nested == 0 && !expression => {
                    if lang != Language::CSharp || next != b'>' {
                        return None;
                    }
                    expression = true;
                }
                b':' if nested == 0 && previous != b':' && next != b':' => {
                    list = true;
                    initializers = lang == Language::CLike;
                }
                _ => {}
            }
            if !c.is_ascii_whitespace() {
                previous = c;
            }
        }
        // The text of a string is no part of the signature
        read += usize::from(text != "\"");
        if !params_read && read > SIGNATURE_MAX_LINES {
            return None;
        }
        above = text;
    }
    Some(Head::Open)
}

/// Whether a macro such as `API_AVAILABLE(…)` comes first.
fn starts_with_macro(text: &str) -> bool {
    let name = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
    let rest = text.trim_start_matches(name);
    text.len() - rest.len() > 2 && !rest.starts_with(char::is_alphabetic)
}

fn has_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|part| part == word)
}

/// A declaration without what can stand before it on its line: annotations, attributes
/// and `template <…>`.
pub(super) fn skip_attributes(mut decl: &str, lang: Language) -> &str {
    loop {
        decl = decl.trim_start();
        let bytes = decl.as_bytes();
        let end = match lang {
            Language::Rust if decl.starts_with("#[") => skip_balanced_delim(bytes, 1, b'[', b']'),
            Language::CSharp if decl.starts_with('[') => skip_balanced_delim(bytes, 0, b'[', b']'),
            Language::CLike if decl.starts_with("[[") => skip_balanced_delim(bytes, 0, b'[', b']'),
            Language::CLike if starts_with_kw(decl, "template") => {
                let open = decl.len() - decl["template".len()..].trim_start().len();
                skip_balanced_delim(bytes, open, b'<', b'>')
            }
            Language::Rust => None,
            _ => skip_attribute(decl),
        };
        match end {
            Some(end) => decl = &decl[end..],
            None => return decl,
        }
    }
}

/// The byte of the `(` that opens the parameters: not one in `function<void(int)>` or the
/// name `operator()`.
pub(super) fn params_open(decl: &str) -> Option<usize> {
    // Not a parameter of that name
    let operator = decl.split_once("operator").filter(|(before, after)| {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        !before.ends_with(word)
            && !after.starts_with(word)
            && before.matches('(').count() == before.matches(')').count()
    });
    if let Some((before, _)) = operator {
        let name = before.len() + "operator".len();
        let rest = &decl[name..];
        let blank = rest.len() - rest.trim_start().len();
        let from = if rest.trim_start().starts_with("()") {
            name + blank + 2
        } else {
            name
        };
        return decl[from..].find('(').map(|at| from + at);
    }
    let mut angles = 0usize;
    let mut previous = b' ';
    for (at, c) in decl.bytes().enumerate() {
        match c {
            b'(' if angles == 0 => return Some(at),
            b'<' => angles += 1,
            b'>' if !matches!(previous, b'-' | b'=') => angles = angles.saturating_sub(1),
            _ => {}
        }
        previous = c;
    }
    // A `<` that opens no type arguments, or ones that go on
    decl.find('(').filter(|_| angles > 0)
}

/// `Map<K, V> get` as `Map get`.
fn without_angles(head: &str) -> String {
    let mut angles = 0usize;
    let mut out = String::new();
    for c in head.chars() {
        match c {
            '<' => angles += 1,
            '>' if angles > 0 => angles -= 1,
            _ if angles == 0 => out.push(c),
            _ => {}
        }
    }
    if angles == 0 { out } else { head.to_string() }
}

/// Bounds the search for the end of a signature whose brackets are never closed.
pub(super) const SIGNATURE_SCAN_LINES: usize = 1000;

/// Where the signature of a Rust, Swift or Go declaration at `idx` ends. A trait method, a
/// protocol requirement or a Go function written in assembly has no body, so the next `{`
/// is not its own.
fn signature_end(lines: &[&str], lang: Language, idx: usize) -> Option<Head> {
    let rust = lang == Language::Rust;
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
    let window = &lines[..lines.len().min(idx + SIGNATURE_SCAN_LINES)];
    // Conditions stand between the parts of a signature as well as between members
    for CodeLine {
        at: i,
        text: code,
        in_string,
    } in code_from(window, lang, idx)
    {
        let code = code.as_str();
        if let Some((end, true)) = last
            && starts_swift_member(code)
        {
            return Some(Head::Ends(end));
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
                b'{' if nested == 0 && !argument => return Some(Head::Body(i)),
                b';' if nested == 0 => return Some(Head::Ends(i)),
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
        if lang == Language::Go && brackets.is_empty() && !in_string {
            return Some(Head::Ends(i));
        }
        goes_on = code.ends_with([',', ':', '&', '=', '<'])
            || code.ends_with("->")
            || code.split_whitespace().next_back() == Some("where");
        last = Some((
            i,
            lang == Language::Swift && brackets.is_empty() && !goes_on && !in_string,
        ));
    }
    // The file ends with it
    last.filter(|&(_, complete)| complete && idx + SIGNATURE_SCAN_LINES >= lines.len())
        .map(|(end, _)| Head::Ends(end))
}

/// Whether a line of Rust starts another item: with a keyword that no signature holds
/// outside braces, or with `impl` where it is no type.
fn starts_rust_item(code: &str, complete: bool) -> bool {
    let core = rust_core(code);
    let core = core.trim_start_matches('"').trim_start();
    // `fn(` is a type
    let named = |rest: &str| {
        let rest = rest.trim_start();
        rest.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$'))
    };
    ["struct", "enum", "trait", "mod", "macro_rules!"]
        .iter()
        .any(|word| starts_with_kw(core, word))
        || declares_union(core)
        || starts_with_kw(core, "fn") && named(&core[2..])
        || complete && starts_with_kw(core, "impl")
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

/// Find the 0-based closing line of the block of a declaration at `start_idx`, whose
/// signature ends at `sig_end`: braces up to there may belong to its parameters. If it is
/// in a string, as `string_of` tells, only braces in that string count, and it ends there
/// at the latest. For one in code, the lines inside a string in it do not count, nor do
/// other branches of an `#if` than the one it is in, or the first. Also returns `false` if
/// the block is never closed: it then holds the rest of the file, as far as one can tell.
fn find_block_end(
    lines: &[&str],
    lang: Language,
    info: &[LineInfo],
    start_idx: usize,
    sig_end: usize,
    (string, opened_here): (usize, bool),
) -> (usize, bool) {
    let js = matches!(lang, Language::TypeScript | Language::JavaScript);
    let indent = |line: &str| line.len() - line.trim_start().len();
    let code = |i: usize| &lines[i][..info[i].code_end];
    let base_depth = if string == 0 {
        info[start_idx].depth
    } else {
        0
    };
    let mut depth = base_depth;
    let mut opened = false;
    // The last line with code
    let mut last = start_idx;
    // The `#endif` of each `#if` in it
    let mut conditions: Vec<Option<usize>> = Vec::new();
    // A JS arrow function whose body starts below its `=>`: that body may be any
    // expression, so braces do not tell where it ends
    let expression = js
        && code(sig_end).ends_with("=>")
        && info[start_idx..=sig_end]
            .iter()
            .map(|line| line.braces_in(string, false).0)
            .sum::<i32>()
            == 0;
    let mut next = start_idx;
    while let Some(line) = info.get(next) {
        let i = next;
        next += 1;
        if string == 0 && i > start_idx {
            match line.condition {
                Some((Condition::If { .. }, end)) => conditions.push(end),
                Some((Condition::Else, Some(end))) => next = end,
                Some((Condition::End, _)) => {
                    conditions.pop();
                }
                _ => {}
            }
            if line.condition.is_some() || line.directive && !info[start_idx].directive {
                continue;
            }
        }
        // A block that ends in one branch of an `#if` in it may end in the others too
        let whole = |end: usize| conditions.first().copied().flatten().unwrap_or(end);
        let (delta, opens) = line.braces_in(string, opened_here && i == start_idx);
        depth = if string == 0 {
            line.after
        } else {
            depth + delta
        };
        if string == 0 && line.strings > info[start_idx].strings {
            continue;
        }
        if opens && !expression {
            opened = true;
        }
        if !opened && depth < base_depth {
            // Crossed an enclosing closing brace before opening one (e.g. protocol requirement)
            return (if js { last } else { sig_end }, true);
        }
        let string_ends =
            line.strings < string && (i > start_idx || line.string == string && !opened_here);
        // The text of a string ends nothing but what is in it
        if !string_ends && (i < sig_end || line.in_text && string == 0) {
            continue;
        }
        if opened && depth <= base_depth {
            return (whole(i), true);
        }
        if string_ends {
            return (if opened || expression { i } else { last }, true);
        }
        // A declaration that ends before any `{` (trait method, prototype, unit struct)
        if !opened && (!expression || depth == base_depth) && code(i).ends_with(';') {
            return (i, true);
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
                return (i, true);
            }
        }
        if line.code_end > 0 {
            last = i;
        }
        // If no `{` appeared within 20 lines (e.g. protocol method declaration or typealias), stop.
        if !opened && !expression && i >= sig_end + 20 {
            return (sig_end, true);
        }
    }
    if opened {
        (lines.len() - 1, false)
    } else {
        (sig_end, true)
    }
}

/// The line of the `@end` of an Objective-C class or protocol, or of the `;` of
/// `@protocol A, B;`. `None` for a Java annotation type, which has braces.
fn objc_type_end(lines: &[&str], lang: Language, idx: usize) -> Option<usize> {
    let mut head = String::new();
    let mut declared = lines[idx].trim_start().starts_with("@protocol");
    for CodeLine {
        at: i, text: code, ..
    } in code_from(lines, lang, idx)
    {
        if i > idx && starts_with_kw(&code, "@end") {
            return Some(i);
        }
        // Another one starts before an `@end`
        if i > idx && starts_objc_type(&code) {
            return None;
        }
        if declared {
            head.push_str(code.trim_start_matches("@protocol"));
            let end = head.find(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | ',' | ' '));
            if let Some(end) = end {
                if head[end..].starts_with(';') {
                    return Some(i);
                }
                declared = false;
            } else {
                head.push(' ');
            }
        }
    }
    None
}

/// The end of a C declaration such as `struct A { … } a, b;` whose body ends on line `end`.
fn declarators_end(lines: &[&str], lang: Language, end: usize) -> usize {
    let mut code = code_from(lines, lang, end);
    let first = code.next();
    let Some((_, after)) = first.as_ref().and_then(|line| line.text.rsplit_once('}')) else {
        return end;
    };
    let named = |text: &str| {
        text.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '*'))
            && !text.contains(['{', '}'])
    };
    let after = after.trim();
    if !named(after) || after.contains(';') {
        return end;
    }
    for CodeLine { at, text, .. } in code.take(SIGNATURE_MAX_LINES) {
        if text.contains(['{', '}']) {
            break;
        }
        if text.contains(';') {
            return at;
        }
    }
    end
}

/// The entry of a C `typedef` on lines `start..=end`, whose name may come after its body.
fn typedef_label(lines: &[&str], lang: Language, start: usize, end: usize) -> String {
    let line = lines[start].trim();
    if start == end && line.len() <= SIGNATURE_WIDTH {
        return compact_signature(line);
    }
    let code: Vec<String> = code_from(&lines[..=end], lang, start)
        .map(|line| line.text)
        .collect();
    let code = code.join(" ");
    let code = code.trim_end_matches(';').trim_end();
    if let (Some(open), Some(close)) = (code.find('{'), code.rfind('}')) {
        let name = code[close.max(open) + 1..].trim();
        let head = compact_signature(&code[..open]);
        return if name.is_empty() {
            head
        } else {
            format!("{head} {{ … }} {name}")
        };
    }
    let short = compact_signature(code);
    // The name comes last, except in `typedef void (*name)(int a)`
    let name = match super::pointer_name(code) {
        Some(name) => name,
        None => code
            .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
            .next()
            .unwrap_or(""),
    };
    if short.len() < code.len() && !name.is_empty() && !short.contains(name) {
        format!("{short} {name}")
    } else {
        short
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclKind {
    Import,
    Container, // struct, class, enum, protocol, extension, impl, trait, interface, mod
    Callable,  // func, fn, init, function, method, arrow fn
    Marker,    // // MARK: ...
    Block,     // `test("a") {`: a function only by its shape
    Property,  // typealias, typedef, static
    None,
}

fn classify_brace_line(trimmed: &str, lang: Language, depth: i32, in_class: bool) -> DeclKind {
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
        Language::TypeScript | Language::JavaScript => classify_ts_js(trimmed, depth, in_class),
        Language::Go => classify_go(trimmed, depth),
        Language::Kotlin => classify_kotlin(trimmed, depth),
        Language::CLike | Language::CSharp => classify_c_like(trimmed, lang, depth),
        _ => DeclKind::None,
    }
}

pub(super) fn strip_leading_words<'a>(mut s: &'a str, prefixes: &[&str]) -> &'a str {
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
                    // `async*` before a JS generator
                    || rest.starts_with(['(', '*']);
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

/// Whether a line starts an Objective-C class or protocol, or a Java annotation type.
fn starts_objc_type(s: &str) -> bool {
    ["@interface", "@implementation", "@protocol"]
        .iter()
        .any(|word| starts_with_kw(s, word))
}

/// The same, with what stands before it on its line: `public @interface` in Java, or a
/// macro as in `API_AVAILABLE(macos(10.0)) @interface`.
pub(super) fn objc_type(line: &str) -> Option<&str> {
    let at = line
        .find("@interface")
        .or_else(|| line.find("@protocol"))
        .unwrap_or(0);
    let plain = |c: char| c.is_alphanumeric() || matches!(c, '_' | ' ' | '(' | ')' | ',' | '.');
    let before = line[..at].chars().all(plain) && !line[..at].trim_end().ends_with('(');
    Some(&line[at..]).filter(|line| before && starts_objc_type(line))
}

fn skip_attribute(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'@') || starts_objc_type(s) {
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

pub(super) fn starts_with_kw(s: &str, kw: &str) -> bool {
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
                // A `class var` is always computed, so it has a body too
                return DeclKind::Callable;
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

/// A Rust item without the attributes and modifiers before its keyword.
fn rust_core(item: &str) -> &str {
    strip_leading_words(
        skip_attributes(item, Language::Rust),
        &[
            "pub", "async", "unsafe", "safe", "auto", "const", "extern", "default",
        ],
    )
}

/// `union` is a name like any other in Rust, except before another one.
fn declares_union(core: &str) -> bool {
    core.strip_prefix("union")
        .is_some_and(|rest| rest.starts_with(char::is_whitespace) && starts_with_name(rest))
}

/// Whether a name follows, as after the keyword of a declaration.
fn starts_with_name(rest: &str) -> bool {
    rest.trim_start()
        .starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$' | '`'))
}

fn classify_rust(trimmed: &str, depth: i32) -> DeclKind {
    if trimmed.starts_with("use ") || trimmed.starts_with("pub use ") {
        return DeclKind::Import;
    }
    let core = rust_core(trimmed);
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
        || (starts_with_kw(core, "mod") && (depth == 0 || trimmed.contains('{')))
        || declares_union(core)
    {
        return DeclKind::Container;
    }
    if starts_with_kw(core, "fn") || starts_with_kw(core, "macro_rules!") {
        return DeclKind::Callable;
    }
    if depth == 0 && (starts_with_kw(core, "type") || starts_with_kw(core, "static")) {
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

/// A JS declaration without its decorators and modifiers. `static(` is a method's name.
fn js_core(mut line: &str) -> &str {
    loop {
        line = line.trim_start();
        if let Some(end) = skip_attribute(line) {
            line = &line[end..];
            continue;
        }
        let modifier = JS_MODIFIERS.iter().find_map(|word| {
            line.strip_prefix(word).filter(|rest| {
                rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace() || c == '*')
            })
        });
        match modifier {
            Some(rest) => line = rest,
            None => return line,
        }
    }
}

fn declares_js_variable(core: &str) -> bool {
    ["const", "let", "var"]
        .iter()
        .any(|word| starts_with_kw(core, word))
}

/// The part of a JS row that names what it declares, before its type, parameters and value.
/// None if it declares nothing, as `setItems((old) =>` and `el.onclick = () =>`.
pub(super) fn js_declared(row: &str) -> Option<&str> {
    let core = js_core(row);
    let declares = declares_js_variable(core)
        || [
            "function",
            "class",
            "interface",
            "enum",
            "namespace",
            "type",
        ]
        .iter()
        .any(|word| starts_with_kw(core, word));
    let named = core.split(['=', ':', '(', '<']).next()?;
    declares.then_some(named.split(" extends ").next()?)
}

/// Whether the value of a JS variable or class field is a function, as in
/// `const run = async (a) => {`.
fn is_js_function_value(lines: &[&str], idx: usize) -> bool {
    let Some(code) = code_line(lines, idx).filter(|code| code.contains('=')) else {
        return false;
    };
    let core = js_core(&code);
    if !core.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$' | '#')) {
        return false;
    }
    // The `=` after the name and its type, which may hold a `=>`
    let mut nested = 0i32;
    let bytes = core.as_bytes();
    let value = (0..bytes.len()).find(|&at| {
        let next = bytes.get(at + 1);
        match bytes[at] {
            b'(' | b'[' | b'{' | b'<' => nested += 1,
            b')' | b']' | b'}' => nested -= 1,
            b'>' if at > 0 && bytes[at - 1] != b'=' => nested -= 1,
            b'=' => return nested == 0 && !matches!(next, Some(b'>' | b'=')),
            _ => {}
        }
        false
    });
    let Some(value) = value.map(|at| core[at + 1..].trim_start()) else {
        return false;
    };
    let value = value.strip_prefix("async").map_or(value, |rest| {
        if rest.starts_with(|c: char| c.is_whitespace() || c == '(') {
            rest.trim_start()
        } else {
            value
        }
    });
    if starts_with_kw(value, "function") {
        return true;
    }
    if !value.starts_with(['(', '<']) {
        let name = value.find(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$'));
        return name.is_some_and(|end| end > 0 && value[end..].trim_start().starts_with("=>"));
    }
    // Only the return type of a function can follow the `)` after a `:`
    ends::after_params(lines, idx, code.len() - value.len())
        .is_some_and(|(_, rest)| rest.starts_with("=>") || rest.starts_with(':'))
}

fn classify_ts_js(trimmed: &str, depth: i32, in_class: bool) -> DeclKind {
    if trimmed.starts_with("import ") || trimmed.starts_with("import{") {
        return DeclKind::Import;
    }
    let core = js_core(trimmed);
    let declares = |word: &str| {
        core.strip_prefix(word).is_some_and(|rest| {
            // `class: 'a'` is a field
            rest.is_empty() || rest.starts_with(char::is_whitespace) && starts_with_name(rest)
        })
    };
    let constant = core.strip_prefix("const").map(str::trim_start);
    if ["class", "interface", "enum", "namespace"]
        .iter()
        .any(|word| declares(word))
        || constant.is_some_and(|rest| starts_with_kw(rest, "enum"))
        || core
            .strip_prefix("class")
            .is_some_and(|rest| rest.trim_start().starts_with('{'))
    {
        return DeclKind::Container;
    }
    if starts_with_kw(core, "function") {
        return DeclKind::Callable;
    }
    // Also `export type { A } from "a"`
    if depth == 0
        && let Some(rest) = core.strip_prefix("type")
        && rest.starts_with(|c: char| c.is_whitespace() || c == '{')
        && (starts_with_name(rest) || rest.trim_start().starts_with(['{', '*']))
    {
        return DeclKind::Property;
    }
    // The function can also be one that a call gets
    if depth == 0
        && !starts_with_kw(core, "var")
        && declares_js_variable(core)
        && code_line(&[trimmed], 0).is_some_and(|code| {
            ["=>", "function(", "function ("]
                .iter()
                .any(|f| code.contains(f))
        })
    {
        return DeclKind::Callable;
    }
    // Class methods at depth 1: `foo(bar: string) {` or `constructor(...) {`
    if depth == 1
        && (in_class || !JS_STATEMENTS.iter().any(|word| starts_with_kw(core, word)))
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
        return DeclKind::Property;
    }
    if depth == 0 && starts_with_kw(trimmed, "func") {
        return DeclKind::Callable;
    }
    DeclKind::None
}

const KOTLIN_MODIFIERS: &[&str] = &[
    "public",
    "private",
    "protected",
    "internal",
    "expect",
    "actual",
    "final",
    "open",
    "abstract",
    "sealed",
    "enum",
    "annotation",
    "data",
    "value",
    "inner",
    "companion",
    "override",
    "suspend",
    "inline",
    "infix",
    "operator",
    "tailrec",
    "external",
];

fn classify_kotlin(trimmed: &str, depth: i32) -> DeclKind {
    let core = strip_leading_words(trimmed, KOTLIN_MODIFIERS);
    let declares =
        |core: &str, word| starts_with_kw(core, word) && starts_with_name(&core[word.len()..]);
    if let Some(rest) = core.strip_prefix("fun").map(str::trim_start) {
        if declares(rest, "interface") {
            return DeclKind::Container;
        }
        // `fun(` is a value
        if starts_with_kw(core, "fun") && (starts_with_name(rest) || rest.starts_with('<')) {
            return DeclKind::Callable;
        }
    }
    let companion = starts_with_kw(core, "object")
        && has_word(&trimmed[..trimmed.len() - core.len()], "companion");
    if companion
        || ["class", "interface", "object"]
            .iter()
            .any(|word| declares(core, word))
    {
        return DeclKind::Container;
    }
    if declares(core, "typealias") {
        return DeclKind::Property;
    }
    if depth <= 1 && has_params_and_block(trimmed, core) {
        return DeclKind::Block;
    }
    DeclKind::None
}

const C_MODIFIERS: &[&str] = &[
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
    "partial",
    "readonly",
    "ref",
    "unsafe",
    "new",
    "file",
    "const",
    "constexpr",
    "non-sealed",
    "strictfp",
];

fn classify_c_like(trimmed: &str, lang: Language, depth: i32) -> DeclKind {
    if trimmed.starts_with("#include ") || trimmed.starts_with("#import ") {
        return DeclKind::Import;
    }
    let core = strip_leading_words(skip_attributes(trimmed, lang), C_MODIFIERS);
    let type_follows = |word: &str| {
        let rest = core.strip_prefix(word)?;
        // `enum : int {` and `struct [[a]] B` too, but not `class = 1`
        (starts_with_kw(core, word)
            && (rest.trim().is_empty()
                || starts_with_name(rest)
                || rest.trim_start().starts_with(['{', ':', '['])))
        .then_some(rest)
    };
    if ["class", "struct", "union", "enum", "interface", "namespace"]
        .iter()
        .any(|word| type_follows(word).is_some())
        || objc_type(trimmed).is_some()
    {
        return DeclKind::Container;
    }
    if let Some(rest) = type_follows("record")
        && (lang == Language::CSharp || starts_with_name(rest) && rest.contains('('))
    {
        return DeclKind::Container;
    }
    if lang == Language::CLike && starts_with_kw(core, "typedef") {
        return DeclKind::Property;
    }
    // Obj-C methods `- (void)foo` / `+ (instancetype)bar`
    if (trimmed.starts_with("- (") || trimmed.starts_with("+ (")) && depth <= 1 {
        return DeclKind::Callable;
    }
    // Top-level or class-level C/C++/Java function with `(` and `{`
    if depth <= 1 && has_params_and_block(trimmed, core) {
        return DeclKind::Block;
    }
    DeclKind::None
}

fn has_params_and_block(trimmed: &str, core: &str) -> bool {
    trimmed.contains('(')
        && trimmed.ends_with('{')
        && !["if", "for", "while", "switch", "catch"]
            .iter()
            .any(|word| starts_with_kw(core, word))
}

/// A type the outline has listed.
struct Container {
    end: usize,
    level: i32,
    /// Whether nothing but members stands in it, as in a class.
    class: bool,
    objc: bool,
}

/// The lines the declaration on line `i` can go on over: those of the string it is in, if
/// that string started above.
fn lines_around<'a, 'b>(lines: &'b [&'a str], info: &[LineInfo], i: usize) -> &'b [&'a str] {
    match i.checked_sub(1) {
        Some(above) if info[above].in_text => {
            let same = |line: &&LineInfo| line.strings >= info[i].string;
            let count = info[i..].iter().take_while(same).count();
            &lines[..i + count.max(1)]
        }
        _ => lines,
    }
}

pub(super) fn outline_brace_lang(lines: &[&str], lang: Language) -> Vec<String> {
    let info = scan_lines(lines, lang);
    let mut out = Vec::new();

    let js = matches!(lang, Language::TypeScript | Language::JavaScript);
    let c_like = matches!(lang, Language::CLike | Language::CSharp);
    let mut containers: Vec<Container> = Vec::new();
    // The lines read for declarations without an end, which bound the search for others
    let mut unended = 0usize;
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
    let entry = |start: usize, end: usize, level: i32, label: &str| {
        let range = if end > start {
            format!("L{}-{}", start + 1, end + 1)
        } else {
            format!("L{}", start + 1)
        };
        format!("{range:>11}| {}{label}", "  ".repeat(level.max(0) as usize))
    };

    while i < lines.len() {
        let trimmed = lines[i].trim();
        let LineInfo {
            depth, in_comment, ..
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
        let block = info[i]
            .text_block
            .filter(|_| js && string.0 > 0 && info[i].text_depth == 1);
        while containers.last().is_some_and(|around| around.end < i) {
            containers.pop();
        }
        let in_class = match block {
            Some(block) => block.is_class(lines),
            None => containers
                .last()
                .is_some_and(|around| around.class && around.level + 1 == level),
        };
        let rules = match block {
            _ if js && in_class => 1,
            Some(_) => 2,
            None => level,
        };

        let declares = level <= 2 && !in_comment;
        let mut kind = if declares {
            classify_brace_line(trimmed, lang, rules, in_class)
        } else {
            DeclKind::None
        };
        // Only the class around it tells `-(void)run` or `- run` from a sum
        if trimmed.starts_with(['-', '+'])
            && !in_comment
            && containers
                .last()
                .is_some_and(|around| around.objc && around.level == level)
        {
            kind = DeclKind::Callable;
        }
        let around = lines_around(lines, &info, i);
        let near = match unended {
            0 => usize::MAX,
            1..1_000_000 => SIGNATURE_SCAN_LINES,
            _ => SIGNATURE_MAX_LINES,
        };
        let near = &around[..i.saturating_add(near).min(around.len())];
        let cut = near.len() < around.len();
        let mut sig_end = i;
        // A function that is the value of a variable or field ends with that statement
        let mut value = false;
        let mut method = false;
        if js && declares && matches!(kind, DeclKind::None | DeclKind::Callable) {
            let core = js_core(trimmed);
            method = rules == 1 && is_js_method(around, i, in_class);
            value = rules == 0 && declares_js_variable(core) || in_class && !method;
            if method || value && is_js_function_value(around, i) {
                kind = DeclKind::Callable;
            }
            method |= starts_with_kw(core, "function");
            value &= kind == DeclKind::Callable && string.0 == 0;
            let open = lines[i].find('(').filter(|_| kind == DeclKind::Callable);
            if let Some((end, rest)) = open.and_then(|open| params_end(lines, lang, i, open))
                // Not a call whose callback holds the body
                && (rest.starts_with(['{', ':']) || rest.starts_with("=>"))
            {
                sig_end = end;
            }
        }

        let objc = c_like && kind == DeclKind::Container && objc_type(trimmed).is_some();
        // Where a declaration without a body ends
        let mut no_body = objc.then(|| objc_type_end(around, lang, i)).flatten();
        let head = match (kind, lang) {
            _ if no_body.is_some() || !declares => None,
            (
                DeclKind::Container | DeclKind::Callable,
                Language::Rust | Language::Swift | Language::Go,
            ) => signature_end(around, lang, i),
            (DeclKind::Container | DeclKind::Callable, Language::Kotlin) => {
                Some(ends::kotlin_end(near, i, kind == DeclKind::Callable, cut))
            }
            (DeclKind::Container, _) => Some(ends::head_end(near, lang, i)),
            (DeclKind::Callable, _) if method => ends::js_function_end(around, i),
            (DeclKind::Callable, _) if c_like => Some(ends::head_end(near, lang, i)),
            (DeclKind::None | DeclKind::Block, _) if c_like || lang == Language::Kotlin => {
                c_signature_end(near, lang, i, level > 1 && !in_class)
            }
            _ => None,
        };
        let head = head.filter(|head| *head != Head::Open).or_else(|| {
            unended += head.map_or(0, |_| near.len() - i);
            None
        });
        if kind == DeclKind::Block || kind == DeclKind::None && head.is_some() {
            kind = DeclKind::Callable;
        }
        match head {
            Some(Head::Body(end)) => sig_end = sig_end.max(end),
            Some(Head::Ends(end)) => no_body = Some(end),
            Some(Head::Closes) => kind = DeclKind::None,
            Some(Head::Open) | None => {}
        }
        if let (DeclKind::Container | DeclKind::Callable, (inside, true)) = (kind, string) {
            if head.is_some() || no_body.is_some() {
                string = (0, false); // it goes on after the string
            } else if let Some((line, opens)) = body_after_string(lines, &info, i, inside) {
                string = (0, false);
                sig_end = sig_end.max(line);
                no_body = (!opens).then_some(line);
            }
        }
        if value || kind == DeclKind::Property {
            let statement = if value {
                Statement::Value
            } else {
                Statement::Type
            };
            no_body = ends::statement_end(near, lang, i, statement, cut);
            if no_body.is_none() {
                unended += near.len() - i;
            }
        }

        if kind == DeclKind::Import && level == 0 {
            if import_start.is_none() {
                import_start = Some(i);
            }
            import_count += 1;
            let first = i;
            if js {
                i = ends::js_import_end(lines, i);
            } else if lang == Language::Rust {
                // Keep a grouped Rust use statement together across its member lines.
                while info[i].after > depth && i + 1 < lines.len() {
                    i += 1;
                }
            }
            import_end = i;
            if import_samples.len() < 4 {
                let name = if js {
                    extract_import_name(&lines[first..=i].join(" "))
                } else {
                    extract_import_name(trimmed)
                };
                if !name.is_empty() {
                    import_samples.push(name);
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
            DeclKind::Marker => out.push(entry(i, i, level, trimmed)),
            DeclKind::Container | DeclKind::Callable | DeclKind::Property => {
                // The comment above `package main` is about the file
                let package = lang == Language::Go && trimmed.starts_with("package ");
                let start = if package {
                    i
                } else {
                    find_brace_decorator_start(lines, &info, i, lang)
                };
                let (mut end, closed) = match no_body {
                    Some(end) => (end, true),
                    None if kind == DeclKind::Property => (around.len() - 1, false),
                    None => find_block_end(lines, lang, &info, i, sig_end, string),
                };
                if lang == Language::CLike
                    && kind == DeclKind::Container
                    && matches!(head, Some(Head::Body(_)))
                    && closed
                    && string.0 == 0
                {
                    end = declarators_end(lines, lang, end);
                }
                let label = if lang == Language::CLike && kind == DeclKind::Property && closed {
                    typedef_label(lines, lang, i, end)
                } else if c_like && ["struct", "union", "enum", "class"].contains(&trimmed) {
                    // Its name is on a line below
                    let head = code_from(&lines[..=sig_end], lang, i).map(|line| line.text);
                    let head = head.collect::<Vec<_>>().join(" ");
                    compact_signature(head.split('{').next().unwrap_or(trimmed))
                } else {
                    compact_signature(trimmed)
                };
                out.push(entry(start, end, level, &label));
                match kind {
                    DeclKind::Container => containers.push(Container {
                        end,
                        level,
                        class: if js {
                            ["class", "interface"].as_slice()
                        } else {
                            &["class", "struct", "interface", "record", "enum"]
                        }
                        .iter()
                        .any(|word| {
                            has_word(trimmed.split(['(', '<', ':']).next().unwrap_or(""), word)
                        }),
                        objc,
                    }),
                    DeclKind::Property if lang == Language::Go && !package && closed => {
                        // Each type of a group has a name of its own
                        if let Some(types) = ends::go_types(&lines[..=end], i) {
                            for (first, last) in types {
                                let start = find_brace_decorator_start(lines, &info, first, lang);
                                let label = compact_signature(lines[first]);
                                out.push(entry(start, last, level + 1, &label));
                            }
                        }
                    }
                    DeclKind::Callable => {
                        // The items in `macro_rules! x ( ... );` are listed, not skipped like
                        // a body, as is what follows a body without an end
                        let holds_items = no_body.is_some() && trimmed.contains("macro_rules!");
                        if closed && !holds_items {
                            i = other_branch(&info, i, end).unwrap_or(end + 1);
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            DeclKind::Import | DeclKind::Block | DeclKind::None => {}
        }
        i += 1;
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

/// The `#else` of the branch that line `start` is in, if it comes before line `end`: the
/// other branch may begin the same function with other parameters.
fn other_branch(info: &[LineInfo], start: usize, end: usize) -> Option<usize> {
    let mut nested = 0usize;
    (start + 1..=end).find(|&i| match info[i].condition {
        Some((Condition::If { .. }, _)) => {
            nested += 1;
            false
        }
        Some((Condition::Else, _)) => nested == 0,
        Some((Condition::End, _)) => {
            nested = nested.saturating_sub(1);
            false
        }
        None => false,
    })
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

        // In languages that end a statement with `;`, any other code above belongs to the
        // declaration: `template <…>`, `[Test]` or a return type on its own line
        let c_like = matches!(lang, Language::CLike | Language::CSharp);
        if c_like
            && k + SIGNATURE_MAX_LINES > decl_idx
            && !decl_line.trim_start().starts_with(['-', '+'])
            && belongs_to_next(code, &info[k], &info[decl_idx])
        {
            start = k;
            continue;
        }

        break;
    }

    start
}

/// Whether the code of a C-like line goes on in the next one.
fn belongs_to_next(code: &str, line: &LineInfo, next: &LineInfo) -> bool {
    !code.is_empty()
        && !code.starts_with(['#', '@', '-', '+'])
        && !code.ends_with([';', '{', '}', ':', '\\'])
        // An attribute of the whole program, and macros around declarations
        && !["[assembly", "[module"].iter().any(|word| code.starts_with(word))
        && !code.contains("BEGIN")
        && !code.contains("END")
        && line.string == next.string
        && line.opened.is_none()
        && !line.directive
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

pub(super) fn skip_balanced_delim(
    bytes: &[u8],
    start: usize,
    open: u8,
    close: u8,
) -> Option<usize> {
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
