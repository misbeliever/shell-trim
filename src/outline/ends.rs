//! Where a declaration ends, in the languages with braces. Each rule is the language's
//! own: a `;`, or a line end that no grammar lets the declaration go on after.

use super::brace::starts_with_kw;
use crate::lang::Language;
use crate::scanner::{Kind, Scanner};

/// How the head of a declaration ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Head {
    /// A `{` on this line opens its body.
    Body(usize),
    /// It has no body, and this is its last line.
    Ends(usize),
    /// A bracket around it closes first, as for `struct stat *buf);`: it is a parameter.
    Closes,
    /// It goes on after the lines that were read.
    Open,
}

/// A line of the preprocessor, or of Swift, that chooses which lines are compiled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Condition {
    /// With `never`, as in `#if 0`, its lines are dead.
    If {
        never: bool,
    },
    Else,
    End,
}

pub(super) fn condition(line: &str, lang: Language) -> Option<Condition> {
    if !matches!(lang, Language::Swift | Language::CLike | Language::CSharp) {
        return None;
    }
    let rest = line.trim_start().strip_prefix('#')?.trim_start();
    let end = rest.find(|c: char| !c.is_ascii_alphanumeric());
    let (word, rest) = rest.split_at(end.unwrap_or(rest.len()));
    match word {
        "if" | "ifdef" | "ifndef" => Some(Condition::If {
            never: word == "if" && matches!(rest.trim(), "0" | "false"),
        }),
        "else" | "elif" | "elseif" | "elifdef" | "elifndef" => Some(Condition::Else),
        "endif" => Some(Condition::End),
        _ => None,
    }
}

/// Whether a line that starts in code is one for the preprocessor.
pub(super) fn is_directive(line: &str, lang: Language) -> bool {
    matches!(lang, Language::CLike | Language::CSharp) && line.trim_start().starts_with('#')
}

/// A line that holds code.
pub(super) struct CodeLine {
    pub(super) at: usize,
    /// Its code, with a `"` for each part of a string.
    pub(super) text: String,
    /// It ends inside a string, so the statement goes on.
    pub(super) in_string: bool,
}

/// The lines from `idx` on that hold code, each without its indentation, comments and the
/// text and code of its strings, which are a `"`. Directives after `idx` are left out, and
/// so is every `#else` branch from there on: one branch is a whole declaration.
pub(super) fn code_from<'a>(
    lines: &'a [&'a str],
    lang: Language,
    idx: usize,
) -> impl Iterator<Item = CodeLine> + 'a {
    let mut scanner = Scanner::new(lang);
    let mut directive = false;
    // In a branch that is left out, how many `#if` are open
    let mut skipped = 0usize;
    let lines = lines.iter().enumerate().skip(idx);
    lines.filter_map(move |(i, line)| {
        let in_code = !scanner.in_text() && !scanner.in_comment() && !scanner.in_interpolation();
        let condition = condition(line, lang).filter(|_| i > idx && in_code);
        match condition {
            Some(Condition::If { .. }) if skipped > 0 => skipped += 1,
            Some(Condition::Else) if skipped == 0 => skipped = 1,
            Some(Condition::End) => skipped = skipped.saturating_sub(1),
            _ => {}
        }
        if directive || condition.is_some() || i > idx && in_code && is_directive(line, lang) {
            directive = line.trim_end().ends_with('\\');
            return None;
        }
        if skipped > 0 {
            return None;
        }
        let mut code = String::new();
        scanner.line_in_strings(line, |kind, part, strings| match kind {
            Kind::Code if strings == 0 => code.push_str(&line[part]),
            Kind::Text => code.push('"'),
            _ => {}
        });
        let code = code.trim();
        (!code.is_empty()).then(|| CodeLine {
            at: i,
            text: code.to_string(),
            in_string: scanner.strings() > 0,
        })
    })
}

/// The brackets open in a declaration.
#[derive(Default)]
struct Brackets {
    open: Vec<u8>,
    /// Whether `<` opens one, as in types.
    angles: bool,
    previous: u8,
}

impl Brackets {
    /// Reads the next byte. `None` if it closes a bracket opened before the declaration.
    fn read(&mut self, c: u8) -> Option<()> {
        match c {
            b'(' | b'[' | b'{' => self.open.push(c),
            b'<' if self.angles => self.open.push(c),
            // Not the `>` of `=>` or `->`
            b'>' if self.open.last() == Some(&b'<') && !matches!(self.previous, b'=' | b'-') => {
                self.open.pop();
            }
            b')' | b']' | b'}' => {
                let open = self.open.iter().rposition(|&open| open != b'<')?;
                self.open.truncate(open);
            }
            _ => {}
        }
        if !c.is_ascii_whitespace() {
            self.previous = c;
        }
        Some(())
    }
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn starts_with_word(code: &str, words: &[&str]) -> bool {
    words.iter().any(|word| starts_with_kw(code, word))
}

fn last_word(code: &str) -> &str {
    let part = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    let rest = code.trim_end_matches(part);
    &code[rest.len()..]
}

/// What a statement is, for the lines it can go on after.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Statement {
    /// An alias of a type, or one that a `;` ends.
    Type,
    /// A variable or field of JavaScript.
    Value,
}

/// The last line of the statement on line `idx`: with its `;`, or where a line end ends it.
/// `None` if the lines end first. With `cut`, more lines follow them.
pub(super) fn statement_end(
    lines: &[&str],
    lang: Language,
    idx: usize,
    statement: Statement,
    cut: bool,
) -> Option<usize> {
    let semicolons = matches!(lang, Language::Rust | Language::CLike | Language::CSharp);
    let mut brackets = Brackets {
        angles: !semicolons && lang != Language::Go && statement == Statement::Type,
        ..Brackets::default()
    };
    // The last line with code
    let mut last: Option<CodeLine> = None;
    for line in code_from(lines, lang, idx) {
        let code = line.text.as_str();
        if let Some(CodeLine { at, text, .. }) = last.as_ref().filter(|last| !last.in_string)
            && !semicolons
        {
            let above = text.as_str();
            let deeper = indent(lines[line.at]) > indent(lines[idx]);
            let goes_on = match lang {
                Language::Go => !ends_go_statement(above),
                Language::TypeScript | Language::JavaScript if statement == Statement::Value => {
                    deeper || js_value_goes_on(above, code)
                }
                _ => type_goes_on(lang, above, code),
            };
            // No brackets but `{` hold a statement, so text such as `:(` in JSX opened one
            let unbalanced = statement == Statement::Value
                && !deeper
                && brackets.open.last().is_some_and(|open| *open != b'{')
                && starts_with_word(code, &["const", "let", "var", "import", "export"]);
            if brackets.open.is_empty() && !goes_on || unbalanced {
                return Some(*at);
            }
        }
        for c in code.bytes() {
            if c == b';' && brackets.open.is_empty() {
                return Some(line.at);
            }
            if brackets.read(c).is_none() {
                return Some(before_closing(&last, &line));
            }
        }
        last = Some(line);
    }
    let ended = !semicolons && brackets.open.is_empty() && !cut;
    last.filter(|_| ended).map(|last| last.at)
}

/// The last line of a declaration that a bracket around it ends on `line`.
fn before_closing(last: &Option<CodeLine>, line: &CodeLine) -> usize {
    match last {
        Some(last) if line.text.starts_with(['}', ')', ']']) => last.at,
        _ => line.at,
    }
}

/// Go puts a `;` at a line end after these alone.
fn ends_go_statement(code: &str) -> bool {
    code.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '"' | ')' | ']' | '}'))
        && !["func", "struct", "interface", "map", "chan", "type"].contains(&last_word(code))
}

/// Whether a type goes on after a line end, in TypeScript, Swift and Kotlin.
fn type_goes_on(lang: Language, above: &str, next: &str) -> bool {
    let script = matches!(lang, Language::TypeScript | Language::JavaScript);
    above.ends_with(['=', '|', '&', ',', '.', '<'])
        || above.ends_with("=>")
        || above.ends_with("->")
        || next.starts_with(['=', '|', '&', ',', '.', '<', '>'])
        || next.starts_with("->")
        || if script {
            const BEFORE: [&str; 9] = [
                "extends", "keyof", "typeof", "readonly", "infer", "unique", "new", "asserts",
                "type",
            ];
            above.ends_with(['?', ':'])
                || BEFORE.contains(&last_word(above))
                || next.starts_with(['?', ':'])
                || starts_with_word(next, &["extends", "from"])
        } else {
            // `Name?` is a whole type here
            above.ends_with(':')
                || ["where", "typealias"].contains(&last_word(above))
                || starts_with_word(next, &["where", "throws", "async"])
        }
}

/// Whether an expression goes on in a line that is indented no deeper than its first.
fn js_value_goes_on(above: &str, next: &str) -> bool {
    let operator = above.ends_with([
        '=', '+', '-', '*', '/', '%', '&', '|', '^', '<', '?', ':', ',', '.',
    ]);
    operator && !above.ends_with("++") && !above.ends_with("--")
        || above.ends_with("=>")
        || next.starts_with([
            '.', '?', ':', '+', '-', '&', '|', ',', '=', '<', '>', '%', '^', '{',
        ]) && !next.starts_with("++")
            && !next.starts_with("--")
        // After a `}` it starts a statement of its own
        || next.starts_with('(') && !above.ends_with('}')
        || starts_with_word(next, &["in", "instanceof"])
}

/// Where the head of a type or an Objective-C method ends.
pub(super) fn head_end(lines: &[&str], lang: Language, idx: usize) -> Head {
    let mut brackets = Brackets {
        angles: true,
        ..Brackets::default()
    };
    for line in code_from(lines, lang, idx) {
        for c in line.text.bytes() {
            match c {
                b'{' if brackets.open.is_empty() => return Head::Body(line.at),
                b';' if brackets.open.is_empty() => return Head::Ends(line.at),
                // `class B>` ends the parameters of a template
                b'>' if brackets.open.is_empty() && brackets.previous != b'-' => {
                    return Head::Closes;
                }
                _ if brackets.read(c).is_none() => return Head::Closes,
                _ => {}
            }
        }
    }
    Head::Open
}

/// Where a Kotlin class, object or function ends, or its body opens. A line end ends one
/// without a body: a data class, an abstract function or `fun one() = 1`. With `cut`, more
/// lines follow these.
pub(super) fn kotlin_end(lines: &[&str], idx: usize, function: bool, cut: bool) -> Head {
    let mut brackets = Brackets::default();
    let mut last: Option<CodeLine> = None;
    // After the `=` of a function
    let mut expression = false;
    for line in code_from(lines, Language::Kotlin, idx) {
        if let Some(above) = last.as_ref().filter(|last| !last.in_string)
            && brackets.open.is_empty()
        {
            let deeper = indent(lines[line.at]) > indent(lines[idx]);
            let goes_on = if expression {
                kotlin_value_goes_on(&above.text, &line.text, deeper)
            } else {
                kotlin_head_goes_on(&above.text, &line.text, function)
            };
            if !goes_on {
                return Head::Ends(above.at);
            }
        }
        for c in line.text.bytes() {
            if brackets.open.is_empty() {
                match c {
                    b'{' if !expression => return Head::Body(line.at),
                    b'=' if function => expression = true,
                    b';' => return Head::Ends(line.at),
                    _ => {}
                }
            }
            if brackets.read(c).is_none() {
                return Head::Ends(before_closing(&last, &line));
            }
        }
        last = Some(line);
    }
    match last {
        Some(last) if brackets.open.is_empty() && !cut => Head::Ends(last.at),
        _ => Head::Open,
    }
}

fn kotlin_head_goes_on(above: &str, next: &str, function: bool) -> bool {
    const BEFORE: [&str; 6] = ["by", "where", "fun", "class", "interface", "constructor"];
    above.ends_with([':', ',', '=', '.', '<', '&'])
        || above.ends_with("->")
        || BEFORE.contains(&last_word(above))
        || next.starts_with(['{', ':', ',', '(', '<', '.', '&', '='])
        || next.starts_with("->")
        || starts_with_word(next, &["where", "by"])
        // The primary constructor can stand below the name, behind its own modifiers
        || !function
            && starts_with_kw(
                super::brace::strip_leading_words(
                    next,
                    &["public", "private", "protected", "internal"],
                ),
                "constructor",
            )
}

fn kotlin_value_goes_on(above: &str, next: &str, deeper: bool) -> bool {
    const BEFORE: [&str; 8] = ["else", "return", "throw", "in", "is", "as", "by", "where"];
    const DECLARATIONS: [&str; 18] = [
        "fun",
        "val",
        "var",
        "class",
        "interface",
        "object",
        "typealias",
        "private",
        "public",
        "internal",
        "protected",
        "override",
        "abstract",
        "suspend",
        "companion",
        "init",
        "constructor",
        "import",
    ];
    let operator = above.ends_with([
        '=', '+', '-', '*', '/', '%', '&', '|', '<', ',', '.', ':', '?',
    ]);
    operator && !above.ends_with("++") && !above.ends_with("--")
        || above.ends_with("->")
        || BEFORE.contains(&last_word(above))
        || next.starts_with(['.', '?'])
        || ["&&", "||", "::", "->"]
            .iter()
            .any(|word| next.starts_with(word))
        || starts_with_word(next, &["as", "else", "catch", "finally"])
        // Only a line that is indented deeper can go on with an infix call
        || deeper && !next.starts_with(['}', ')', ']', '@']) && !starts_with_word(next, &DECLARATIONS)
}

/// The types in the Go group `type (` on line `idx`, each from its first to its last line.
/// `None` if no group starts there.
pub(super) fn go_types(lines: &[&str], idx: usize) -> Option<Vec<(usize, usize)>> {
    let mut code = code_from(lines, Language::Go, idx);
    let first = code.next().filter(|line| line.at == idx)?;
    if first.text.strip_prefix("type")?.trim() != "(" {
        return None;
    }
    let mut types = Vec::new();
    let mut brackets = Brackets::default();
    let mut start = None;
    for CodeLine {
        at,
        text,
        in_string,
    } in code
    {
        if text.starts_with(')') && brackets.open.is_empty() {
            break;
        }
        start.get_or_insert(at);
        for c in text.bytes() {
            brackets.read(c)?;
        }
        if brackets.open.is_empty() && !in_string && ends_go_statement(&text) {
            types.extend(start.take().map(|start| (start, at)));
        }
    }
    Some(types)
}

/// Where the parameters end that start at byte `at` of the code on line `idx`, with their
/// `(` or the `<` of type parameters: the line of the `)`, and what follows it there.
pub(super) fn after_params(lines: &[&str], idx: usize, at: usize) -> Option<(usize, String)> {
    let mut brackets = Brackets {
        angles: true,
        ..Brackets::default()
    };
    let code = code_from(lines, Language::TypeScript, idx);
    for line in code.take(super::brace::SIGNATURE_MAX_LINES) {
        let from = if line.at == idx { at } else { 0 };
        for (end, c) in line.text.bytes().enumerate().skip(from) {
            // Only blanks can stand between `<T>` and the `(`
            if brackets.open.is_empty() && !matches!(c, b'(' | b'<' | b' ' | b'\t') {
                return None;
            }
            brackets.read(c)?;
            if c == b')' && brackets.open.is_empty() {
                return Some((line.at, line.text[end + 1..].trim_start().to_string()));
            }
        }
    }
    None
}

/// Where the head of a JavaScript function or method ends. A `{` where a type is expected,
/// as in `function run(): { a: string } {`, belongs to its return type.
pub(super) fn js_function_end(lines: &[&str], idx: usize) -> Option<Head> {
    let mut brackets = Brackets {
        angles: true,
        ..Brackets::default()
    };
    let mut params_read = false;
    let mut arrow = false;
    let mut last: Option<CodeLine> = None;
    let code = code_from(lines, Language::TypeScript, idx);
    for line in code.take(super::brace::SIGNATURE_SCAN_LINES) {
        if let Some(above) = last.as_ref().filter(|last| !last.in_string)
            && params_read
            && brackets.open.is_empty()
            && !line.text.starts_with('{')
            && !type_goes_on(Language::TypeScript, &above.text, &line.text)
        {
            return Some(Head::Ends(above.at));
        }
        for (at, c) in line.text.bytes().enumerate() {
            if brackets.open.is_empty() {
                let type_follows = || {
                    arrow
                        || matches!(brackets.previous, b':' | b'|' | b'&' | b'?')
                        || ["extends", "is"].contains(&last_word(line.text[..at].trim_end()))
                };
                match c {
                    b'{' if params_read && !type_follows() => return Some(Head::Body(line.at)),
                    b';' => return Some(Head::Ends(line.at)),
                    _ => {}
                }
            }
            if !c.is_ascii_whitespace() {
                arrow = c == b'>' && brackets.previous == b'=';
            }
            if brackets.read(c).is_none() {
                return Some(Head::Ends(before_closing(&last, &line)));
            }
            params_read |= c == b')' && brackets.open.is_empty();
        }
        last = Some(line);
    }
    last.filter(|_| params_read && brackets.open.is_empty())
        .map(|last| Head::Ends(last.at))
}

/// The last line of the JavaScript import on line `idx`: the one with the module's name.
pub(super) fn js_import_end(lines: &[&str], idx: usize) -> usize {
    let mut brackets = Brackets::default();
    let mut last: Option<CodeLine> = None;
    for line in code_from(lines, Language::TypeScript, idx).take(1000) {
        if let Some(CodeLine { at, text, .. }) = &last
            && brackets.open.is_empty()
        {
            let goes_on = text.ends_with([',', '=', '*'])
                || ["import", "type", "from", "as"].contains(&last_word(text))
                || line.text.starts_with(['{', ',', '*', '=', '"'])
                || starts_with_word(&line.text, &["from", "as"]);
            if text.contains('"') || !goes_on {
                return *at;
            }
        }
        for c in line.text.bytes() {
            if c == b';' && brackets.open.is_empty() {
                return line.at;
            }
            if brackets.read(c).is_none() {
                return line.at;
            }
        }
        last = Some(line);
    }
    match last {
        Some(last) if brackets.open.is_empty() => last.at,
        _ => idx,
    }
}
