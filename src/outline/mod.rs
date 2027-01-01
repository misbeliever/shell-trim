mod brace;
mod data;
mod ends;
pub(crate) mod python;

use std::borrow::Cow;

use crate::lang::Language;
use crate::scanner::{Kind, Scanner};

/// Produces a compact structural outline of a file with exact 1-based line ranges.
pub fn extract_outline(lines: &[&str], lang: Language) -> Vec<String> {
    // A byte-order mark is not part of the first word
    if let Some(first) = lines.first().and_then(|line| line.strip_prefix('\u{feff}')) {
        let mut lines = lines.to_vec();
        lines[0] = first;
        return extract_outline(&lines, lang);
    }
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
        | Language::CLike
        | Language::CSharp
        | Language::Kotlin => brace::outline_brace_lang(lines, lang),
        _ => Vec::new(),
    }
}

/// The outline entries of the whole file whose lines overlap `start..=end` (1-based), so
/// each keeps its own line numbers and extent, and a container stays with its members.
/// A range inside a function also lists what is declared in it, which a whole-file
/// outline steps over.
pub fn outline_overlapping(
    lines: &[&str],
    lang: Language,
    start: usize,
    end: usize,
) -> Vec<String> {
    let overlaps = |entry: &Entry| entry.first <= end && start <= entry.last;
    let mut entries = entries(lines, lang);
    entries.retain(overlaps);
    // Look inside the innermost symbol that holds the whole range, then inside what it
    // holds, for as long as that finds more
    let mut opened = Vec::new();
    while let Some(entry) = entries
        .iter()
        .filter(|entry| {
            entry.first <= start
                && end <= entry.last
                && !opened.contains(&(entry.first, entry.last))
        })
        .min_by_key(|entry| entry.last - entry.first)
    {
        opened.push((entry.first, entry.last));
        let inner = declared_in(lines, lang, entry);
        let known: Vec<usize> = entries.iter().map(|entry| entry.first).collect();
        entries.extend(
            (inner.into_iter()).filter(|entry| overlaps(entry) && !known.contains(&entry.first)),
        );
        // Document order; a container before what it holds
        entries.sort_by_key(|entry| (entry.first, std::cmp::Reverse(entry.last)));
    }
    entries.iter().map(Entry::row).collect()
}

/// Adds to the outline of a file what is declared in a function that takes up most of it, if
/// the file is long: a React component, whose row alone would say nothing.
pub fn with_large_functions(lines: &[&str], lang: Language, rows: Vec<String>) -> Vec<String> {
    let mut entries = parsed(rows, 0, 0);
    let mut opened = 0;
    while let Some(at) = (opened..entries.len()).find(|&at| {
        let length = entries[at].last + 1 - entries[at].first;
        length >= 200 && length * 2 >= lines.len() && is_leaf(&entries, at)
    }) {
        let inner = functions_in(lines, lang, &entries[at]);
        entries.splice(at + 1..at + 1, inner);
        opened = at + 1;
    }
    entries.iter().map(Entry::row).collect()
}

/// A declaration and its lines in the file (1-based).
struct Entry {
    first: usize,
    last: usize,
    indent: usize,
    text: String,
}

impl Entry {
    fn row(&self) -> String {
        let range = data::yaml_range(self.first, self.last);
        format!("{range:>11}| {}{}", " ".repeat(self.indent), self.text)
    }
}

/// Whether no entry after this one lies in it. They are in document order.
fn is_leaf(entries: &[Entry], at: usize) -> bool {
    (entries.get(at + 1)).is_none_or(|next| next.first > entries[at].last)
}

fn entries(lines: &[&str], lang: Language) -> Vec<Entry> {
    parsed(extract_outline(lines, lang), 0, 0)
}

/// The rows of an outline of lines that `before` more come before in the file.
fn parsed(rows: Vec<String>, before: usize, indent: usize) -> Vec<Entry> {
    let rows = rows.into_iter();
    rows.filter_map(|row| {
        let (first, last) = entry_range(&row)?;
        let (_, text) = row.split_once("| ")?;
        let declared = text.trim_start();
        Some(Entry {
            first: first + before,
            last: last + before,
            indent: indent + text.len() - declared.len(),
            text: declared.to_string(),
        })
    })
    .collect()
}

/// What is declared in a function, in the languages whose functions often hold others and
/// start with a word of their own: in C, a condition over two lines can look like one.
fn functions_in(lines: &[&str], lang: Language, entry: &Entry) -> Vec<Entry> {
    use Language::{JavaScript, Rust, Swift, TypeScript};
    if !matches!(lang, JavaScript | Rust | Swift | TypeScript) {
        return Vec::new();
    }
    let mut inner = declared_in(lines, lang, entry);
    if !inner.is_empty() {
        // Code in a string, as tests have it, is not declared here
        let mut scanner = Scanner::new(lang);
        let body = lines[entry.first - 1..entry.last].iter();
        let in_text: Vec<bool> = body
            .map(|line| {
                let start = line.len() - line.trim_start().len();
                let mut text = false;
                scanner.line(line, |kind, part| {
                    text |= kind == Kind::Text && part.contains(&start);
                });
                text
            })
            .collect();
        inner.retain(|declared| !in_text[declared.first - entry.first]);
    }
    inner
}

/// What is declared in the body of a function or another entry in braces.
fn declared_in(lines: &[&str], lang: Language, entry: &Entry) -> Vec<Entry> {
    let c_like = matches!(lang, Language::CLike | Language::CSharp | Language::Kotlin);
    let brace = c_like
        || matches!(
            lang,
            Language::Swift
                | Language::TypeScript
                | Language::JavaScript
                | Language::Rust
                | Language::Go
        );
    if !brace || entry.last - entry.first < 2 {
        return Vec::new();
    }
    // The body: after the line that opens it, which follows the declaration's own line, past
    // attributes and doc comments that may hold a `{`, and a signature over several lines
    // whose parameters may hold one too
    let end = entry.last - 1;
    let Some(open) = (entry.first - 1..end)
        .find(|&idx| compact_signature(lines[idx]) == entry.text)
        .and_then(|decl| body_open(&lines[decl..end], lang).map(|at| decl + at))
    else {
        return Vec::new();
    };
    let body = extract_outline(&lines[open + 1..end], lang);
    let mut inner = parsed(body, open + 1, entry.indent + 2);
    // A whole-file outline never reads code inside a function, so C-like rules that tell a
    // declaration by its shape would take statements for one
    inner.retain(|entry| !c_like || declares_in_body(&entry.text));
    inner
}

/// Which of these lines, from a declaration's first, holds the `{` that opens its body:
/// the first one in code outside its parameters, so not in a string or comment
fn body_open(lines: &[&str], lang: Language) -> Option<usize> {
    let mut scanner = Scanner::new(lang);
    let mut parens = 0usize;
    lines.iter().position(|line| {
        let mut opens = false;
        scanner.line(line, |kind, part| {
            if kind != Kind::Code || opens {
                return;
            }
            for c in line[part].bytes() {
                match c {
                    b'(' => parens += 1,
                    b')' => parens = parens.saturating_sub(1),
                    b'{' if parens == 0 => {
                        opens = true;
                        return;
                    }
                    _ => {}
                }
            }
        });
        opens
    })
}

/// Whether an entry found inside a C-like function body is declared there, such as
/// `static int add(int a, int b)` or `class Local`, not a statement such as
/// `} else if (x > 0)`, `synchronized (lock)`, `return run(() ->` or `pool.submit(() ->`
fn declares_in_body(text: &str) -> bool {
    const STATEMENTS: [&str; 22] = [
        "await",
        "case",
        "catch",
        "default",
        "do",
        "else",
        "finally",
        "fixed",
        "for",
        "foreach",
        "goto",
        "if",
        "lock",
        "new",
        "return",
        "switch",
        "synchronized",
        "throw",
        "try",
        "using",
        "while",
        "yield",
    ];
    // A label such as `outer:` names the statement after it
    let text = match text.split_once(": ") {
        Some((label, rest)) if !label.is_empty() && label.bytes().all(is_ident_byte) => rest,
        _ => text,
    };
    let Some((head, _)) = text.split_once('(') else {
        return !text.starts_with('}') && !text.contains('=');
    };
    let words: Vec<&str> = head.split_whitespace().collect();
    // Kotlin names an extension function after its receiver: `fun String.shout()`
    words.len() >= 2
        && !STATEMENTS.contains(&words[0])
        && !head.contains(['}', '=', '"', '\''])
        && (words[0] == "fun" || !head.contains('.'))
}

/// The lines an outline entry names, as `L5` or `L5-9` before its `|`
fn entry_range(entry: &str) -> Option<(usize, usize)> {
    entry
        .split_once('|')
        .and_then(|(range, _)| parse_outline_range(range.trim()))
}

/// Outline entries with a row for each run of lines in `start..=end` (1-based) that none of
/// them covers, in its place, so an outline names what it does not know too. A line that is
/// blank or only punctuation neither makes a run nor begins or ends one.
pub fn with_uncovered(
    lines: &[&str],
    entries: Vec<String>,
    start: usize,
    end: usize,
) -> Vec<String> {
    let says_something = |line: &usize| lines[line - 1].contains(char::is_alphanumeric);
    let mut out = Vec::with_capacity(entries.len());
    let mut next = start;
    for entry in entries.into_iter().map(Some).chain([None]) {
        let (first, last) = entry
            .as_deref()
            .and_then(entry_range)
            .unwrap_or((end + 1, end));
        let mut between = next..first;
        if let Some(from) = between.find(says_something) {
            let to = between.rfind(says_something).unwrap_or(from);
            let text = lines[from - 1].trim_start_matches('\u{feff}');
            out.push(format!(
                "{:>11}| {}",
                data::yaml_range(from, to),
                compact_signature(text)
            ));
        }
        next = next.max(last + 1);
        out.extend(entry);
    }
    out
}

/// Find 1-based inclusive `(start, end)` line ranges of the declarations that define `symbol`.
/// If none does, one can hold it with its parentheses, as in `fn run()` or `parse(int`, and
/// a heading can differ in case.
pub fn find_symbol_ranges(lines: &[&str], lang: Language, symbol: &str) -> Vec<(usize, usize)> {
    if lang == Language::Yaml {
        return find_yaml_path_ranges(lines, symbol);
    }
    let mut outer = entries(lines, lang);
    let mut found = defining(&outer, lang, symbol);
    if !found.is_empty() {
        return found;
    }
    // Otherwise the functions in others, as deep as they go
    while !outer.is_empty() {
        let leaves = (0..outer.len()).filter(|&at| is_leaf(&outer, at));
        let inner = leaves.flat_map(|at| functions_in(lines, lang, &outer[at]));
        outer = inner.collect();
        // A function is full of rows that only use a name: `const shown = items.map((item) =>`
        let declared = outer.iter().filter_map(|entry| {
            let text = match lang {
                Language::JavaScript | Language::TypeScript => brace::js_declared(&entry.text)?,
                _ => entry.text.split(" = ").next()?,
            };
            let text = text.to_string();
            Some(Entry { text, ..*entry })
        });
        found.extend(defining(&declared.collect::<Vec<_>>(), lang, symbol));
    }
    without_nested(found)
}

/// In the order of the file, without those inside another: they are shown with it.
pub fn without_nested(mut found: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    found.sort_by_key(|&(first, last)| (first, std::cmp::Reverse(last)));
    found.dedup_by(|inner, outer| inner.1 <= outer.1);
    found
}

/// The lines of the entries that define `symbol`.
fn defining(entries: &[Entry], lang: Language, symbol: &str) -> Vec<(usize, usize)> {
    let find = |defines: &dyn Fn(&str) -> bool| -> Vec<(usize, usize)> {
        entries
            .iter()
            .filter(|entry| {
                let decl = entry.text.as_str();
                let comment = lang != Language::Markdown
                    && (decl.starts_with("//") || decl.starts_with("# "));
                !comment && defines(decl)
            })
            .map(|entry| (entry.first, entry.last))
            .collect()
    };
    let named = |decl: &str| -> String {
        match lang {
            Language::Json => data::json_key(decl).map_or(String::new(), |(key, _)| key.into()),
            Language::Markdown => decl.into(),
            _ => before_params(decl, lang).into(),
        }
    };
    let is = |name: &str, symbol: &str| match lang {
        Language::Json => name == symbol,
        _ => has_word_match(name, symbol),
    };
    let mut found = find(&|decl| is(&named(decl), symbol));
    // The first two of `operator()(int a)` belong to the name
    let call = symbol
        .find("operator()")
        .map_or(0, |at| at + "operator()".len());
    let open = symbol[call..]
        .find('(')
        .map_or(symbol.len(), |at| call + at);
    let (bare, params) = symbol.split_at(open);
    if found.is_empty() && bare.len() < symbol.len() && lang != Language::Json {
        if !params[1..].trim_start().starts_with(')') {
            found = find(&|decl| has_word_match(decl, symbol));
        }
        if found.is_empty() {
            found = find(&|decl| is(&named(decl), bare.trim_end()));
        }
    }
    if found.is_empty() && lang == Language::Markdown {
        let symbol = symbol.to_lowercase();
        found = find(&|decl| has_word_match(&decl.to_lowercase(), &symbol));
    }
    found
}

/// The part of a declaration that names it, before its parameters and return type. A Go
/// receiver stays: its methods belong to that type.
fn before_params(decl: &str, lang: Language) -> Cow<'_, str> {
    let decl = brace::skip_attributes(decl, lang);
    if let Some(objc) = brace::objc_type(decl) {
        return objc.into();
    }
    let c_like = lang == Language::CLike;
    if c_like && brace::starts_with_kw(decl, "typedef") {
        return pointer_name(decl).unwrap_or(decl).into();
    }
    if c_like && decl.starts_with(['-', '+']) {
        return objc_selector(decl).into();
    }
    let receiver = match lang {
        Language::Go if decl.starts_with("func (") => decl.find(')').map_or(0, |at| at + 1),
        _ => 0,
    };
    let mut named = decl[..receiver].to_string();
    let mut rest = &decl[receiver..];
    while let Some(open) = brace::params_open(rest) {
        let (before, params) = rest.split_at(open);
        // `it("adds one", …)`
        if named.is_empty() && params[1..].starts_with(['"', '\'', '`']) {
            return decl.into();
        }
        named.push_str(before);
        // `void (*name(int a))(int)`
        if c_like && params.starts_with("(*") {
            named.push_str(pointer_name(params).unwrap_or_default());
            return named.into();
        }
        // `TEST(Suite, Name)`, `static NAN_METHOD(Name)`, `API(char *) name(…)`
        if c_like && ends_in_macro(before) {
            let end = brace::skip_balanced_delim(params.as_bytes(), 0, b'(', b')');
            named.push_str(&params[..end.unwrap_or(params.len())]);
        }
        // Go writes the return type after the parameters
        let Some(after) = before_name(before, params, lang).filter(|_| lang != Language::Go) else {
            return named.into();
        };
        named.push(' ');
        rest = after;
    }
    named.push_str(rest);
    named.into()
}

/// Whether this is `NAME` in capitals with no type before it, which can be a macro whose
/// parentheses hold the name.
fn ends_in_macro(before: &str) -> bool {
    let is_macro = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
    let mut words = before.split_whitespace().rev();
    words.next().is_none_or(|name| name.chars().all(is_macro))
        && words.all(|word| ["static", "extern", "inline", "const"].contains(&word))
}

/// What follows parentheses that come before the name, up to where a body or type starts:
/// `pub(crate) fn name`, `__declspec(dllexport) int name`, `fun (Int).name`.
fn before_name<'a>(before: &str, params: &'a str, lang: Language) -> Option<&'a str> {
    let end = brace::skip_balanced_delim(params.as_bytes(), 0, b'(', b')')?;
    let after = &params[end..];
    // `STACK_OF(X) *name`, `(int, int)[] name`
    let next = after.trim_start_matches([' ', '*', '&', '[', ']', '?']);
    let word = next
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .next()?;
    let receiver = lang == Language::Kotlin && next.starts_with('.');
    if before.contains('=')
        || word.is_empty() && !receiver
        || ["throws", "where", "requires"].contains(&word)
    {
        return None;
    }
    // `Foo::name` goes on, `name: Type` does not
    let paths = after.replace("::", "..");
    let ends = [paths.find(['{', ';', '=', ':']), paths.find("->")];
    Some(&after[..ends.into_iter().flatten().min().unwrap_or(after.len())])
}

/// `tableView:didSelectRowAtIndexPath:` for
/// `- (void)tableView:(UITableView *)table didSelectRowAtIndexPath:(NSIndexPath *)path`.
fn objc_selector(decl: &str) -> String {
    let mut plain = String::new();
    let mut depth = 0usize;
    for c in decl[1..].chars() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                plain.push(' ');
            }
            _ if depth == 0 => plain.push(c),
            _ => {}
        }
    }
    let parts = plain.split_whitespace().enumerate();
    let names = parts.filter(|(at, part)| *at == 0 || part.ends_with(':'));
    names.map(|(_, part)| part).collect()
}

/// The `name` of a C `typedef void (*name)(int a)`, whose parameters come after it.
fn pointer_name(decl: &str) -> Option<&str> {
    let at = decl.find("(*").or_else(|| decl.find("(^"))?;
    let name = decl[at..].trim_start_matches(['(', '*', '^', ' ']);
    Some(&name[..name.find(['(', ')'])?])
}

/// `, but it is on lines 3 and 17` for a name that no declaration has: a constant or a
/// local variable, say.
pub fn lines_with(lines: &[&str], name: &str) -> String {
    let found = (1..)
        .zip(lines)
        .filter(|(_, line)| has_word_match(line, name))
        .map(|(number, _)| number);
    match line_list(&found.collect::<Vec<_>>()) {
        None => String::new(),
        Some(found) => format!(", but it is on {found}"),
    }
}

/// `line 4` or `lines 4, 9, 12`, with no more than five of them.
fn line_list(found: &[usize]) -> Option<String> {
    const SHOWN: usize = 5;
    let numbers: Vec<String> = found.iter().take(SHOWN).map(usize::to_string).collect();
    let more = match found.len().saturating_sub(SHOWN) {
        0 => String::new(),
        more => format!(" (+{more} more)"),
    };
    let lines = if found.len() == 1 { "line" } else { "lines" };
    (!found.is_empty()).then(|| format!("{lines} {}{more}", numbers.join(", ")))
}

/// The lines outside `shown` where a word such as `let` or `fn` declares `name` too: a plain
/// variable has no outline entry, and neither has what most functions hold.
pub fn declared_elsewhere(
    lines: &[&str],
    lang: Language,
    name: &str,
    shown: &[(usize, usize)],
) -> Option<String> {
    use Language::{Go, JavaScript, Kotlin, Rust, Swift, TypeScript};
    if !matches!(lang, Go | JavaScript | Kotlin | Rust | Swift | TypeScript) {
        return None;
    }
    let declares = |number: usize, line: &str| {
        let hidden = !shown
            .iter()
            .any(|&(from, to)| (from..=to).contains(&number));
        hidden && (line.match_indices(name)).any(|(at, _)| is_declared_at(line, at, name, lang))
    };
    // Most names are declared once: then nothing has to be read as code
    let last = (1..)
        .zip(lines)
        .filter(|&(number, line)| declares(number, line))
        .last()?
        .0;
    let mut scanner = Scanner::new(lang);
    let mut found = Vec::new();
    for (number, line) in (1..=last).zip(lines) {
        let mut declared = false;
        scanner.line(line, |kind, part| {
            declared |= kind == Kind::Code
                && (line.match_indices(name))
                    .any(|(at, _)| part.contains(&at) && is_declared_at(line, at, name, lang));
        });
        if declared && declares(number, line) {
            found.push(number);
        }
    }
    line_list(&found)
}

/// Whether the word before the `name` at this byte declares it, as in `let mut size`.
fn is_declared_at(line: &str, at: usize, name: &str, lang: Language) -> bool {
    const DECLARES: [&str; 17] = [
        "actor",
        "class",
        "const",
        "enum",
        "fn",
        "fun",
        "func",
        "function",
        "interface",
        "let",
        "namespace",
        "protocol",
        "static",
        "struct",
        "trait",
        "val",
        "var",
    ];
    let in_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    let before = line[..at].trim_end();
    let after = &line[at + name.len()..];
    if after.starts_with(in_name) || line[..at].ends_with(in_name) {
        return false;
    }
    // Go's `size := 2`. With more names before the `:=`, some can be older ones.
    if lang == Language::Go && after.trim_start().starts_with(":=") {
        let word = &before[before.trim_end_matches(in_name).len()..];
        return before.is_empty()
            || before.ends_with(['{', ';'])
            || matches!(word, "if" | "for" | "switch" | "case");
    }
    if before.len() == at {
        return false;
    }
    let before = match before.strip_suffix(" mut") {
        Some(rest) => rest.trim_end(),
        None => before,
    };
    let start = before.trim_end_matches(in_name).len();
    let word = &before[start..];
    // `let Some(size)` and `let Size { width }` take a value apart
    if matches!(word, "let" | "var")
        && (after.trim_start().starts_with(['(', '{', '.']) || after.starts_with("::"))
    {
        return false;
    }
    if matches!(lang, Language::JavaScript | Language::TypeScript)
        && !is_js_declaration(&before[..start], word, after)
    {
        return false;
    }
    // Not a type, as in `&'static str` and `*const T`
    DECLARES.contains(&word) && !before[..start].ends_with(['\'', '*', '.', '`'])
}

/// Whether what is around `let size` can only be code: the text of a page, as in
/// `<p>Please let user know</p>`, is not told apart from it.
fn is_js_declaration(before: &str, word: &str, after: &str) -> bool {
    const FIRST: [&str; 7] = [
        "abstract", "async", "const", "declare", "default", "export", "static",
    ];
    let before = before.trim_end();
    let starts = before.is_empty()
        || before.ends_with(['{', '}', ';', '(', ')', ':', '=', ','])
        || (before.split_whitespace().next_back()).is_some_and(|last| FIRST.contains(&last));
    let next = after.trim_start();
    let follows = match word {
        "function" => next.starts_with(['(', '<']),
        "class" | "interface" | "enum" | "namespace" => {
            next.starts_with(['{', '<'])
                || next.starts_with("extends ")
                || next.starts_with("implements ")
        }
        _ => {
            next.starts_with(['=', ':', ';', ','])
                || before.ends_with('(') && (next.starts_with("of ") || next.starts_with("in "))
        }
    };
    starts && follows
}

/// Find exact YAML keys and paths, a root key before a nested one.
pub fn find_yaml_path_ranges(lines: &[&str], path: &str) -> Vec<(usize, usize)> {
    let entries = data::yaml_entries(lines);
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
        .filter(|entry| entry.parent.is_some() && (entry.path == path || entry.key == path))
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
            || (decl_trimmed.starts_with("# ") && lang != Language::Markdown)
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
        // `tableView:` ends by itself
        let right_ok = end == bytes.len() || !is_ident_byte(bytes[end]) || needle.ends_with(':');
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

/// The bytes of a declaration that its entry shows.
const SIGNATURE_WIDTH: usize = 110;

pub(super) fn compact_signature(line: &str) -> String {
    let trimmed = line.trim();
    let clean = trimmed.trim_end_matches('{').trim_end();
    if clean.len() > SIGNATURE_WIDTH {
        let mut end = SIGNATURE_WIDTH - 3;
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
    #[test]
    fn declarations_after_raw_and_verbatim_strings_are_found() {
        let cpp = [
            "const char* json = R\"({\"a\": \"",
            "/* {",
            "})\";",
            "int after() {",
            "    return 1;",
            "}",
        ];
        assert_symbols(&cpp, Language::from_ext("cpp"), &[("after", (4, 6))]);
        let cs = [
            "class A {",
            "    string path = @\"C:\\\"; string q = @\"{",
            "/* \";",
            "    int After() {",
            "        return 1;",
            "    }",
            "}",
        ];
        assert_symbols(&cs, Language::from_ext("cs"), &[("After", (4, 6))]);
    }

    #[test]
    fn declarations_in_a_string_end_in_it_and_hide_none_after_them() {
        let entries = |src: &str, ext| {
            let lines: Vec<&str> = src.lines().collect();
            let outline = extract_outline(&lines, Language::from_ext(ext));
            let entry = |entry: &String| entry.trim_start().to_string();
            outline.iter().map(entry).collect::<Vec<_>>()
        };
        let cpp = "const char* shader = R\"(
uniform mat4 m;
void main() {
  // position
  gl_Position = m;
}
float helper(vec2 p) {
  return p.x;
}
void open() {
)\";
void after() {
  x();
}
const char* one = R\"x(void first() {
}
void second() {
}
)x\";
void last() {
}";
        let expected = [
            "L3-6| void main()",
            "L7-9| float helper(vec2 p)",
            "L10-11| void open()",
            "L12-14| void after()",
            "L15-16| const char* one = R\"x(void first()",
            "L17-18| void second()",
            "L20-21| void last()",
        ];
        assert_eq!(entries(cpp, "cpp"), expected);
        let cs = "public class Tpl
{
    const string Src = @\"
class First
{
    void Run()
    {
        Go();
    }
}
class Second
{
    void Stop()
    {
    }
\";
    public void After()
    {
    }
}";
        let expected = [
            "L1-20| public class Tpl",
            "L4-10|   class First",
            "L6-9|     void Run()",
            "L11-16|   class Second",
            "L13-15|     void Stop()",
            "L17-19|   public void After()",
        ];
        assert_eq!(entries(cs, "cs"), expected);
        // Brackets of the code in a string, and of strings in that code, are not its own
        let ts = "const code = `
function main() {
  ${items.map((item) => {
    return '}' + `}`;
  })}
}
function helper(p) {
  return p.x;
}
`;
function after() {
  x();
}";
        let expected = [
            "L2-6| function main()",
            "L7-9| function helper(p)",
            "L11-13| function after()",
        ];
        assert_eq!(entries(ts, "ts"), expected);
    }

    #[test]
    fn a_body_after_a_string_that_opens_with_a_bracket_is_kept() {
        let kotlin = r#"class Json(val body: String = """{
}""") : Base(body) {
}
class ParserTest {
    fun parsesObject() = check("""{
        "a": 1
    }""") { result ->
        assertEquals(1, result.a)
    }
    fun parse(body: String = """{
        "a": 1
    }""", other: String = """{
    }""") {
        use(decode(body))
    }
    fun String.chained() = """{
        "a": ${items.map { it }}
    }"""
        .let {
            use(it)
        }
    fun json() = """{
        "a": ${items.map { it }}
    }"""
    fun last() {
        x()
    }
}"#;
        let lines: Vec<&str> = kotlin.lines().collect();
        let expected = [
            ("Json", (1, 3)),
            ("ParserTest", (4, 28)),
            ("parsesObject", (5, 9)),
            ("parse", (10, 15)),
            ("chained", (16, 21)),
            ("json", (22, 24)),
            ("last", (25, 27)),
        ];
        assert_symbols(&lines, Language::Kotlin, &expected);
        let cpp = r#"struct A {
  void parse(std::string body = R"({
    "a": 1
  })") {
    decode(body);
  }
  void below(std::string body = R"({
  })")
  {
    decode(body);
  }
  A(int b) : json(R"({
    "a": 1
  })"),
    b(b) {
    decode(json);
  }
  void last() {
    x();
  }
};
auto program = compile(R"(void first() {
}
void second() {
}
)", [] {
  x();
});"#;
        let lines: Vec<&str> = cpp.lines().collect();
        let expected = [
            ("parse", (2, 6)),
            ("below", (7, 11)),
            ("last", (18, 20)),
            ("program", (22, 23)),
            ("second", (24, 25)),
        ];
        assert_symbols(&lines, Language::CLike, &expected);
        assert_eq!(
            find_symbol_ranges(&lines, Language::CLike, "A"),
            [(1, 21), (12, 17)]
        );
    }

    #[test]
    fn a_declaration_goes_on_after_a_string_in_it() {
        let kotlin = r#"class A {
    fun page(): String = """function a() {
    }
    function b() {
    }"""
        .trimIndent()
    fun last() {
        x()
    }
}"#;
        let lines: Vec<&str> = kotlin.lines().collect();
        let expected = [("page", (2, 6)), ("last", (7, 9))];
        assert_symbols(&lines, Language::Kotlin, &expected);
        let cs = r#"class A {
    string Page() => """function a() {
    }
    function b() {
    }
    """;
    void Last() {
        X();
    }
}"#;
        let lines: Vec<&str> = cs.lines().collect();
        let expected = [("Page", (2, 6)), ("Last", (7, 9))];
        assert_symbols(&lines, Language::CSharp, &expected);
        // Nor does a declaration without a body end with a string in its parameters
        let kotlin = r#"data class Json(val n: Int = one(), val text: String = """{
    }""",
    val other: Int
)
interface Reader {
    fun read(text: String = """{
    }""",
        other: Int)
    fun last() {
    }
}"#;
        let lines: Vec<&str> = kotlin.lines().collect();
        let expected = [
            ("Json", (1, 4)),
            ("Reader", (5, 11)),
            ("read", (6, 8)),
            ("last", (9, 10)),
        ];
        assert_symbols(&lines, Language::Kotlin, &expected);
    }

    #[test]
    fn fields_in_a_js_string_are_not_methods() {
        let ts = "const USER = gql`
  query User($id: ID!) {
    user(id: $id) {
      posts(first: 10) {
        id
      }
    }
    viewer(role: ADMIN) {
      id
    }
  }
`;
const LOAD = gql`{
  user(
    id: $id
  ) {
    id
  }
}`;
class Api {
  static shader = `
void main() {
  run();
}
`;
  static schema = gql`
    type Query {
      user(id: ID!): User
    }
  `;
  user(id) {
    return id;
  }
}
const css = `
  &:hover {
    @include breakpoint(md) {
    }
    @supports not (x: y) {
    }
  }
`;
const code = `
  const a = {};
  {
    describe('a', () => {
    });
  }
  export class Store
    extends Base
  {
    user(id: string) {
    }
    #hidden(id) {
    }
  }
`;
const short = `class Short {
  run() {
  }
}`;
function user(id) {
  return id;
}";
        let lines: Vec<&str> = ts.lines().collect();
        let expected = [
            "L20-34| class Api",
            "L22-24|   void main()",
            "L31-33|   user(id)",
            "L49-56| export class Store",
            "L52-53|   user(id: string)",
            "L54-55|   #hidden(id)",
            "L59-60|   run()",
            "L62-64| function user(id)",
        ];
        for lang in [Language::TypeScript, Language::JavaScript] {
            let outline = extract_outline(&lines, lang);
            let entries: Vec<_> = outline.iter().map(|entry| entry.trim_start()).collect();
            assert_eq!(entries, expected);
        }
    }

    #[test]
    fn a_block_in_the_code_of_a_string_is_not_the_body() {
        let cs = r#"class NotFound : Exception
{
    public NotFound(int[] ids) : base($$"""
        {
          "ids": [{{string.Join(",", ids.Select(i => { return i; }))}}]
        }
        """)
    {
        Id = ids[0];
    }
    public NotFound(string id) : base($$"""
        id: {{Run(() => { return id; })}};
        """, id)
    {
        Id = id;
    }
    public NotFound(long id) : base($$"""
        {
          {{Run(
            () => { return id; })}}
          {{Run(
            () => { return id; })}}""") {
        Id = id;
    }
    public NotFound(char id) : base($$"""
        {
        }
        """
            .Trim(),
        id
    )
    {
        Id = id;
    }
    public void Last()
    {
        X();
    }
}"#;
        let lines: Vec<&str> = cs.lines().collect();
        assert_eq!(
            find_symbol_ranges(&lines, Language::CSharp, "NotFound"),
            [(1, 39), (3, 10), (11, 16), (17, 24), (25, 34)]
        );
        assert_symbols(&lines, Language::CSharp, &[("Last", (35, 38))]);
        // A function that is itself in the code of a string ends there
        let ts = "class Page extends Base(`
  ${items.map((item) => {
    return item;
  })}
`) {
  run() {
  }
}
const page = `${render(
  function inner() {
    return 1;
  }
)}`;
const list = () => `${items.map((item) => {
  return item;
})}
  ${items.map((item) => {
    return item;
  })}
`;
function last() {
}";
        let lines: Vec<&str> = ts.lines().collect();
        let expected = [
            ("Page", (1, 8)),
            ("run", (6, 7)),
            ("inner", (10, 12)),
            ("list", (14, 20)),
            ("last", (21, 22)),
        ];
        assert_symbols(&lines, Language::TypeScript, &expected);
    }

    #[test]
    fn constructor_initializers_over_several_lines_are_read() {
        let cpp = [
            "struct Loader {",
            "  Loader(int bits, int size)",
            "      : scale(",
            "            size > 8 ? 1 : 2),",
            "        bits(bits) {",
            "    load();",
            "  }",
            "};",
            "class Text {",
            "  Text(int size) : Base(",
            "    size)",
            "  {",
            "  }",
            "};",
        ];
        let find = |name| find_symbol_ranges(&cpp, Language::CLike, name);
        assert_eq!(find("Loader"), [(1, 8), (2, 7)]);
        assert_eq!(find("Text"), [(9, 14), (10, 13)]);
    }

    #[test]
    fn a_function_in_a_string_that_opens_where_another_ends_is_whole() {
        let cpp = [
            "const char* two = R\"(void main() {",
            "  a();",
            "}",
            "struct S {",
            ")\" R\"(void third() {",
            "  c();",
            "}",
            "void fourth() {",
            "}",
            ")\";",
            "const char* three = f(\"{\", R\"(void fifth() {",
            "}",
            "void sixth() {",
            "}",
            ")\");",
        ];
        let expected = [
            ("two", (1, 3)),
            ("fourth", (8, 9)),
            ("three", (11, 12)),
            ("sixth", (13, 14)),
        ];
        assert_symbols(&cpp, Language::CLike, &expected);
        let third = &extract_outline(&cpp, Language::CLike)[2];
        assert_eq!(third.trim(), "L5-7| )\" R\"(void third()");
    }

    #[test]
    fn an_unclosed_bracket_in_a_csharp_string_hides_no_declarations() {
        let cs = [
            "class A {",
            "    void One() {",
            "        Log($\"Hello {name\");",
            "    }",
            "    void Two() {",
            "        Y();",
            "    }",
            "}",
        ];
        let expected = [("One", (2, 4)), ("Two", (5, 7))];
        assert_symbols(&cs, Language::CSharp, &expected);
    }

    #[test]
    fn a_digit_separator_hides_no_declarations() {
        let cpp = [
            "void a() {",
            "  run(10'000, R\"(",
            "/* {",
            ")\");",
            "}",
            "void b() {",
            "  x();",
            "}",
        ];
        let expected = [("a", (1, 5)), ("b", (6, 8))];
        assert_symbols(&cpp, Language::CLike, &expected);
    }

    #[test]
    fn a_decorator_keeps_brackets_in_its_multiline_strings_to_itself() {
        let ts = "import { Component } from 'x';

@Component({
  template: `<p>
  )</p>`,
})
export class Widget {
  run() {
    return 1;
  }
}";
        let lines: Vec<&str> = ts.lines().collect();
        assert_eq!(
            find_symbol_ranges(&lines, Language::TypeScript, "Widget"),
            [(3, 11)]
        );
        let py = "import app


@app.route(
    doc=\"\"\"
    ) see
    \"\"\",
)
def handler():
    return 1

def after(a=\"\"\"
) (
\"\"\"):
    return 2
";
        let lines: Vec<&str> = py.lines().collect();
        assert_eq!(
            find_symbol_ranges(&lines, Language::Python, "handler"),
            [(4, 10)]
        );
        assert_eq!(
            find_symbol_ranges(&lines, Language::Python, "after"),
            [(12, 15)]
        );
    }

    #[test]
    fn a_ranged_outline_lists_declarations_in_a_body_only_once() {
        let outline = |src: &str, lang, start, end| {
            let lines: Vec<&str> = src.lines().collect();
            super::outline_overlapping(&lines, lang, start, end)
                .iter()
                .map(|entry| entry.trim().to_string())
                .collect::<Vec<_>>()
        };
        // A `{` in a decorator, a doc comment or a parameter does not open the body
        let ts = "import { Injectable } from '@angular/core';

@Injectable({ providedIn: 'root' })
export class DataService {
  private cache = new Map();

  get(key: string) {
    return this.cache.get(key);
  }

  set(key: string, opts: {
    ttl: number
  }) {
    const ttl = opts.ttl;
    this.cache.set(key, ttl);
  }
}
";
        assert_eq!(
            outline(ts, Language::TypeScript, 4, 16),
            [
                "L3-17| export class DataService",
                "L7-9|   get(key: string)",
                "L11-16|   set(key: string, opts:",
            ]
        );
        assert_eq!(
            outline(ts, Language::TypeScript, 14, 15),
            [
                "L3-17| export class DataService",
                "L11-16|   set(key: string, opts:"
            ]
        );
        let java = "class Shop {
  /** Returns the {@link Item} for an id. */
  public Item find(int id) {
    if (id < 0) {
      return null;
    } else if (id > 9) {
      return big();
    }
    try (Res r = open()) {
      r.read();
    } catch (IOException e) {
      log(e);
    }
    pool.submit(() -> {
      warm();
    });
    synchronized (lock) {
      count++;
    }
    Runnable task = new Runnable() {
      public void run() {}
    };
    class Local {
      int get() {
        return 1;
      }
    }
    static int add(int a, int b) {
      return a + b;
    }
    return lookup(id, () -> {
      miss();
    });
  }
}
";
        assert_eq!(
            outline(java, Language::CLike, 4, 33),
            [
                "L1-35| class Shop",
                "L2-34|   public Item find(int id)",
                "L23-27|     class Local",
                "L24-26|       int get()",
                "L28-30|     static int add(int a, int b)",
            ]
        );
        // A `//` or `(` in a parameter's string, or a label, changes nothing
        let java = "class Shop {
  public void find(@Value(\"${base.url:http://localhost}\") String base, String p = \"(\") {
    outer: for (int i = 0; i < 3; i++) {
      next();
    }
    record Point(int x, int y) {}
    static int add(int a, int b) {
      return a + b;
    }
  }
}
";
        assert_eq!(
            outline(java, Language::CLike, 3, 9),
            [
                "L1-11| class Shop",
                "L2-10|   public void find(@Value(\"${base.url:http://localhost}\") String base, String p = \"(\")",
                "L6|     record Point(int x, int y) {}",
                "L7-9|     static int add(int a, int b)",
            ]
        );
        let kt = "class Shop {
  fun find(base: String = \"https://x.example\") {
    fun String.shout(): String {
      return uppercase()
    }
    fun helper(a: Int): Int {
      return a
    }
  }
}
";
        assert_eq!(
            outline(kt, Language::Kotlin, 3, 8),
            [
                "L1-10| class Shop",
                "L2-9|   fun find(base: String = \"https://x.example\")",
                "L3-5|     fun String.shout(): String",
                "L6-8|     fun helper(a: Int): Int",
            ]
        );
    }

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
    fn symbol_lookup_prefers_the_exact_word() {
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
    fn every_yaml_child_is_listed_jumpable_and_suggestable() {
        let mut owned = vec!["jobs:".to_string()];
        for index in 0..10 {
            owned.push(format!("  job{index}:"));
            owned.push(format!("    name: job {index}"));
        }
        let lines: Vec<_> = owned.iter().map(String::as_str).collect();
        let outline = extract_outline(&lines, Language::Yaml).join("\n");
        assert!(outline.contains("L20-21|   jobs.job9"), "{outline}");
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

    fn assert_symbols(lines: &[&str], lang: Language, expected: &[(&str, (usize, usize))]) {
        for &(symbol, range) in expected {
            assert_eq!(
                find_symbol_ranges(lines, lang, symbol),
                vec![range],
                "{symbol} in {:#?}",
                extract_outline(lines, lang)
            );
        }
    }

    #[test]
    fn declarations_without_a_body_in_a_string_end_where_they_end() {
        let go = [
            "const src = `",           // 1
            "package demo",            // 2
            "func (C) f()",            // 3
            "type I interface{ g() }", // 4
            "func h(",                 // 5
            "\ta int,",                // 6
            ")",                       // 7
            "func main() {",           // 8
            "}",                       // 9
            "func last()",             // 10
            "`",                       // 11
            "func after() {",          // 12
            "}",                       // 13
        ];
        assert_symbols(
            &go,
            Language::Go,
            &[
                ("f", (3, 3)),
                ("I", (4, 4)),
                ("h", (5, 7)),
                ("main", (8, 9)),
                ("last", (10, 10)),
                ("after", (12, 13)),
            ],
        );
        let swift = [
            "let src = \"\"\"",         // 1
            "    @attached func ext()", // 2
            "    struct A {",           // 3
            "        func b()",         // 4
            "        func c() {}",      // 5
            "    }",                    // 6
            "    \"\"\"",               // 7
            "class D {",                // 8
            "    func e() {}",          // 9
            "}",                        // 10
        ];
        assert_symbols(
            &swift,
            Language::Swift,
            &[
                ("ext", (2, 2)),
                ("A", (3, 6)),
                ("b", (4, 4)),
                ("c", (5, 5)),
                ("D", (8, 10)),
                ("e", (9, 9)),
            ],
        );
    }

    #[test]
    fn methods_of_a_class_in_a_string_are_listed_inside_an_object_too() {
        let js = [
            "const example = {",                       // 1
            "  js: `",                                 // 2
            "export class Hello extends LitElement {", // 3
            "  constructor() {",                       // 4
            "    super()",                             // 5
            "  }",                                     // 6
            "  render() {",                            // 7
            "    return 1",                            // 8
            "  }",                                     // 9
            "}",                                       // 10
            "`,",                                      // 11
            "  query: `",                              // 12
            "query User($id: ID!) {",                  // 13
            "  user(id: $id) {",                       // 14
            "    name",                                // 15
            "  }",                                     // 16
            "}",                                       // 17
            "`,",                                      // 18
            "}",                                       // 19
        ];
        assert_symbols(
            &js,
            Language::JavaScript,
            &[
                ("Hello", (3, 10)),
                ("constructor", (4, 6)),
                ("render", (7, 9)),
            ],
        );
        let out = extract_outline(&js, Language::JavaScript).join("\n");
        assert!(!out.contains("user("), "{out}");
    }

    #[test]
    fn swift_requirements_without_a_body_end_where_they_end() {
        let swift = [
            "protocol P: AnyObject {",                    // 1
            "    func a()",                               // 2
            "    var b: Int { get }",                     // 3
            "    func c() // {",                          // 4
            "    @discardableResult",                     // 5
            "    func d(_ x: [Int]) async throws -> Int", // 6
            "",                                           // 7
            "    /// Doc {",                              // 8
            "    func many(",                             // 9
            "        x: Int,",                            // 10
            "        var y: Int,",                        // 11
            "        z: @escaping (Int) -> Void",         // 12
            "    ) async throws -> [String]",             // 13
            "    // note",                                // 14
            "    static func make<T>(_ t: T) ->",         // 15
            "        @Sendable () -> T",                  // 16
            "        where T: Sendable,",                 // 17
            "              T: Hashable",                  // 18
            "    init(id: Int)",                          // 19
            "    subscript(i: Int) -> Int { get }",       // 20
            "    func last()",                            // 21
            "}",                                          // 22
            "struct S {",                                 // 23
            "    var body: Data?",                        // 24
            "    func open(",                             // 25
            "        f: () -> Void = {",                  // 26
            "        },",                                 // 27
            "        g: Int",                             // 28
            "    )",                                      // 29
            "        async throws",                       // 30
            "        -> Int",                             // 31
            "        where Int: Sendable",                // 32
            "    {",                                      // 33
            "        1",                                  // 34
            "    }",                                      // 35
            "    func next()",                            // 36
            "",                                           // 37
            "    // the body",                            // 38
            "    {",                                      // 39
            "    }",                                      // 40
            "}",                                          // 41
            "@_silgen_name(\"x\") func linked() -> Int",  // 42
            "func after() {",                             // 43
            "}",                                          // 44
        ];
        assert_symbols(
            &swift,
            Language::Swift,
            &[
                ("P", (1, 22)),
                ("a", (2, 2)),
                ("c", (4, 4)),
                ("d", (5, 6)),
                ("many", (8, 13)),
                ("make", (15, 18)),
                ("init", (19, 19)),
                ("subscript", (20, 20)),
                ("last", (21, 21)),
                ("S", (23, 41)),
                ("body", (24, 24)),
                ("open", (25, 35)),
                ("next", (36, 40)),
                ("linked", (42, 42)),
                ("after", (43, 44)),
            ],
        );
    }

    #[test]
    fn swift_conditional_lines_do_not_end_a_signature() {
        let swift = [
            "class Player:",                      // 1
            "#if os(iOS)",                        // 2
            "    UIView",                         // 3
            "#else",                              // 4
            "    NSView",                         // 5
            "#endif",                             // 6
            "{",                                  // 7
            "    func play() {}",                 // 8
            "}",                                  // 9
            "func a() -> Int",                    // 10
            "#if swift(>=6)",                     // 11
            "where Int: Sendable",                // 12
            "#elseif DEBUG",                      // 13
            "#endif",                             // 14
            "{ 1 }",                              // 15
            "protocol P {",                       // 16
            "    func b()",                       // 17
            "    #if DEBUG",                      // 18
            "    func c()",                       // 19
            "    #else",                          // 20
            "    func d(",                        // 21
            "        #if os(iOS)",                // 22
            "        x: Int",                     // 23
            "        #endif",                     // 24
            "    )",                              // 25
            "    #endif",                         // 26
            "}",                                  // 27
            "#if os(iOS)",                        // 28
            "class E: UIView",                    // 29
            "#else",                              // 30
            "class F: NSView",                    // 31
            "#endif",                             // 32
            "{",                                  // 33
            "    func e() {}",                    // 34
            "}",                                  // 35
            "@_silgen_name(\"x\") func linked()", // 36
            "#Preview {",                         // 37
            "}",                                  // 38
        ];
        assert_symbols(
            &swift,
            Language::Swift,
            &[
                ("Player", (1, 9)),
                ("play", (8, 8)),
                ("a", (10, 15)),
                ("P", (16, 27)),
                ("b", (17, 17)),
                ("c", (19, 19)),
                ("d", (21, 25)),
                ("F", (31, 35)),
                ("e", (34, 34)),
                ("linked", (36, 36)),
            ],
        );
    }

    #[test]
    fn a_signature_of_any_length_keeps_its_body() {
        let params = |line: &'static str| std::iter::repeat_n(line, 60);
        let check = |lang, before: &[&'static str], param, after: &[&'static str], name| {
            let mut lines = before.to_vec();
            lines.extend(params(param));
            lines.extend(after);
            let end = lines.len();
            assert_symbols(&lines, lang, &[(name, (1, end))]);
        };
        let rust_end = [") -> u32", "where", "    u8: Copy,", "{", "    1", "}"];
        check(
            Language::Rust,
            &["pub fn many("],
            "    a: [u8; 2],",
            &rust_end,
            "many",
        );
        check(
            Language::Rust,
            &["struct Wide("],
            "    u8,",
            &[");"],
            "Wide",
        );
        check(
            Language::Rust,
            &["impl<T> Tr for Big<T>", "where"],
            "    T: Copy,",
            &["{", "}"],
            "Big",
        );
        let swift_end = [") -> Int {", "    1", "}"];
        check(
            Language::Swift,
            &["func many("],
            "    a: Int,",
            &swift_end,
            "many",
        );
        let go_end = [") (x interface{}, err error) {", "\treturn", "}"];
        check(Language::Go, &["func many("], "\ta int,", &go_end, "many");
        // Go functions written in assembly have no body
        let go = ["func Add(a, b int) int", "", "func Sub() {", "}"];
        assert_symbols(&go, Language::Go, &[("Add", (1, 1)), ("Sub", (3, 4))]);
    }

    #[test]
    fn rust_macros_in_parentheses_list_the_items_in_them() {
        for (open, close) in [("(", ");"), ("[", "];")] {
            let first = format!("macro_rules! ops {open}");
            let lines = [
                &first,                       // 1
                "    ($($t:ident),*) => {$(", // 2
                "        impl Op for $t {",   // 3
                "            fn run(self) {", // 4
                "                self.0",     // 5
                "            }",              // 6
                "        }",                  // 7
                "    )*}",                    // 8
                close,                        // 9
                "fn after() {}",              // 10
            ];
            assert_symbols(
                &lines,
                Language::Rust,
                &[("ops", (1, 9)), ("Op", (3, 7)), ("after", (10, 10))],
            );
            let lines = [
                &first,
                "    ($t:ident) => (",
                "        impl $t {",
                "            fn run(self) {",
                "                self.0",
                "            }",
                "        }",
                "    )",
                close,
            ];
            assert_symbols(&lines, Language::Rust, &[("ops", (1, 9)), ("run", (4, 6))]);
        }
    }

    #[test]
    fn rust_signatures_that_never_end_are_read_quickly() {
        let table = "fn op<i>(a: u8, b: Vec<u8>) -> u8,\n".repeat(20_000);
        let unclosed = "impl f<i> < < (\n)\n".repeat(20_000);
        let open = "pub fn op(\n".repeat(20_000);
        let types = "impl Foo<u8>,\n".repeat(20_000);
        for text in [table, unclosed, open, types] {
            let text = format!("m! {{\n{text}}}\n");
            let lines: Vec<&str> = text.lines().collect();
            let start = std::time::Instant::now();
            assert_eq!(extract_outline(&lines, Language::Rust).len(), 20_000);
            let took = start.elapsed();
            assert!(took.as_secs() < 20, "{} took {took:?}", lines[1]);
        }
        // An `impl` or a `fn` in a type starts no item
        let lines = [
            "fn a() ->",                             // 1
            "    impl Fn(u8) -> Result<",            // 2
            "        impl Copy,",                    // 3
            "        Foo<{ 1 }>,",                   // 4
            "    >",                                 // 5
            "where",                                 // 6
            "    fn(u8) -> u8: Copy,",               // 7
            "    unsafe extern \"C\" fn(u8): Copy,", // 8
            "{",                                     // 9
            "}",                                     // 10
            "struct S(",                             // 11
            "    pub fn(u8),",                       // 12
            "    pub u8,",                           // 13
            ");",                                    // 14
        ];
        assert_symbols(&lines, Language::Rust, &[("a", (1, 10)), ("S", (11, 14))]);
    }

    #[test]
    fn rust_braces_in_const_arguments_open_no_body() {
        let lines = [
            "impl<T, const N: usize> Tr for Foo<T, { N }>", // 1
            "where",                                        // 2
            "    T: Copy,",                                 // 3
            "{",                                            // 4
            "    fn push<const M: usize>(self) -> Matrix<{ M + 1 }>", // 5
            "    where",                                    // 6
            "        [(); M + 1]: Sized,",                  // 7
            "        Is<{ (M < 3) && M << 1 > 2 }>: Yes,",  // 8
            "    {",                                        // 9
            "        body();",                              // 10
            "    }",                                        // 11
            "    fn wide(",                                 // 12
            "        f: impl Fn(u8) -> Foo<",               // 13
            "            u8,",                              // 14
            "            { 1 + 1 },",                       // 15
            "        >,",                                   // 16
            "    ) -> [u8; { 1 << 2 }] {",                  // 17
            "        body();",                              // 18
            "    }",                                        // 19
            "    fn required() -> Foo<u8, { 1 }>;",         // 20
            "    fn last() where u8: Copy, {",              // 21
            "        body();",                              // 22
            "    }",                                        // 23
            "}",                                            // 24
            "struct Def<const N: usize = { 1 }>",           // 25
            "where",                                        // 26
            "    u8: Copy,",                                // 27
            "{",                                            // 28
            "    a: u8,",                                   // 29
            "}",                                            // 30
        ];
        assert_symbols(
            &lines,
            Language::Rust,
            &[
                ("Tr", (1, 24)),
                ("push", (5, 11)),
                ("wide", (12, 19)),
                ("required", (20, 20)),
                ("last", (21, 23)),
                ("Def", (25, 30)),
            ],
        );
    }

    fn markdown_headings(lines: &[&str]) -> Vec<String> {
        extract_outline(lines, Language::Markdown)
            .iter()
            .map(|entry| entry.trim().to_string())
            .collect()
    }

    #[test]
    fn markdown_fences_hold_other_fences_as_text() {
        let nested = [
            "## Setup",       // 1
            "````markdown",   // 2
            "```bash",        // 3
            "# install",      // 4
            "```",            // 5
            "````",           // 6
            "more",           // 7
            "~~~text",        // 8
            "```",            // 9
            "# text",         // 10
            "~~~~",           // 11
            "```one line```", // 12
            "## Deploy",      // 13
            "```sh",          // 14
            "```one line```", // 15
            "# comment",      // 16
            "```",            // 17
            "## End",         // 18
        ];
        assert_eq!(
            markdown_headings(&nested),
            ["L1-12| ## Setup", "L13-17| ## Deploy", "L18-18| ## End"]
        );
    }

    #[test]
    fn badly_written_markdown_fences_hide_no_headings() {
        // An example written with fences as long as the ones around it
        let same_length = [
            "```markdown",
            "```bash",
            "# comment",
            "```",
            "```",
            "# After",
        ];
        assert_eq!(markdown_headings(&same_length), ["L6-6| # After"]);
        // A closing fence is missing. The second one may also be meant to close the first
        // block, so what follows it stays visible, but not the text of the first block
        let missing = [
            "```bash", "ls", "# Before", "```bash", "# x", "```", "# After", "```bash", "# x",
            "```",
        ];
        assert_eq!(
            markdown_headings(&missing),
            ["L5-6| # x", "L7-8| # After", "L9-10| # x"]
        );
        // A closing fence is shorter than the opening one, or of the other kind
        for close in ["```", "~~~"] {
            let shorter = ["````bash", "ls", close, "# After", "```", "# x", "```"];
            assert_eq!(markdown_headings(&shorter), ["L4-7| # After"], "{close}");
        }
        // The same around an example that also holds a bare fence, so that pairing them
        // leaves the last one open
        let bare = [
            "```markdown",
            "```",
            "x",
            "```",
            "```sh",
            "ls",
            "```",
            "```",
            "# After",
        ];
        assert_eq!(markdown_headings(&bare), ["L9-9| # After"]);
        // Text after every closing fence
        let text = [
            "```bash", "ls", "``` done", "# After", "```sh", "ls", "``` done",
        ];
        assert_eq!(markdown_headings(&text), ["L4-7| # After"]);
    }

    #[test]
    fn markdown_examples_hold_any_number_of_code_blocks() {
        let blocks = [
            "# Doc",       // 1
            "## Example",  // 2
            "```markdown", // 3
            "# Title",     // 4
            "```bash",     // 5
            "# list",      // 6
            "```",         // 7
            "## Usage",    // 8
            "```[lang]",   // 9
            "# run",       // 10
            "```",         // 11
            "## Notes",    // 12
            "```bash",     // 13
            "run",         // 14
            "```",         // 15
            "end",         // 16
            "```",         // 17
            "## After",    // 18
            "text",        // 19
        ];
        assert_eq!(
            markdown_headings(&blocks),
            ["L1-19| # Doc", "L2-17| ## Example", "L18-19| ## After"]
        );
        // Without a fence left over, the example was never closed
        let mut open = blocks;
        open[16] = "";
        assert_eq!(
            markdown_headings(&open),
            [
                "L1-5| # Doc",
                "L2-5| ## Example",
                "L6-9| # list",
                "L8-9| ## Usage",
                "L10-19| # run",
                "L12-17| ## Notes",
                "L18-19| ## After",
            ]
        );
    }

    #[test]
    fn markdown_examples_open_with_any_name_of_the_language_or_none() {
        let example = |open: &'static str| {
            vec![
                "# Doc",       // 1
                "## Template", // 2
                open,          // 3
                "# Title",     // 4
                "```bash",     // 5
                "ls",          // 6
                "```",         // 7
                "## Usage",    // 8
                "```bash",     // 9
                "run",         // 10
                "```",         // 11
                "end",         // 12
                "```",         // 13
                "## After",    // 14
                "```sh",       // 15
                "plain",       // 16
                "```",         // 17
            ]
        };
        for open in [
            "```Markdown",
            "``` MD",
            "```{.markdown}",
            "```{.md .numberLines}",
            "```",
            "```text",
            "```Text",
        ] {
            assert_eq!(
                markdown_headings(&example(open)),
                ["L1-17| # Doc", "L2-13| ## Template", "L14-17| ## After"],
                "{open}"
            );
        }
        // Without a fence left over, or with several, the first block may never have been
        // closed, so what may be a real heading is shown
        for open in ["```", "```text"] {
            let mut lines = example(open);
            lines[14] = "```";
            assert!(
                markdown_headings(&lines).contains(&"L8-13| ## Usage".to_string()),
                "{open}"
            );
            lines[12] = "";
            assert!(
                markdown_headings(&lines).contains(&"L8-13| ## Usage".to_string()),
                "{open}"
            );
        }
    }

    #[test]
    fn text_of_an_unclosed_markdown_code_block_is_no_heading() {
        let unclosed = [
            "## Code",
            "```python",
            "def a():",
            "    # one",
            "    pass",
            "",
            "```python",
            "# two",
            "b()",
            "```",
            "## After",
        ];
        // The second block may be the text after the first
        assert_eq!(
            markdown_headings(&unclosed),
            ["L1-7| ## Code", "L8-11| # two", "L11-11| ## After"]
        );
        // A language after the marks does not close a block, however many bare fences follow
        let language = [
            "```sh",
            "ls",
            "```sh",
            "ls",
            "```",
            "```python",
            "x",
            "```sh",
            "# a",
            "```",
            "# Text",
            "```",
            "x",
            "```",
        ];
        assert_eq!(markdown_headings(&language), ["L11-14| # Text"]);
    }

    #[test]
    fn text_after_a_markdown_closing_fence_hides_no_later_heading() {
        // The next block starts with a bare fence, so two bare ones follow
        for close in ["```bash", "``` <!-- end -->", "``` done"] {
            let bare = [
                "# Setup", "```bash", "ls", close, "# Usage", "```", "plain", "```", "# API",
            ];
            assert_eq!(
                markdown_headings(&bare),
                ["L1-4| # Setup", "L5-8| # Usage", "L9-9| # API"],
                "{close}"
            );
            // The bare block's closing fence has text too, before another bare block
            let again = [
                "```bash", "ls", close, "# Usage", "```", "plain", close, "# API", "```", "x",
                "```", "# End",
            ];
            assert_eq!(
                markdown_headings(&again),
                ["L4-7| # Usage", "L8-11| # API", "L12-12| # End"],
                "{close}"
            );
        }
        // Closing marks at the end of a line of text
        let inline = [
            "```x = 1", "y = 2```", "text", "```x = 1", "y = 2```", "# Two", "```", "plain", "```",
            "# End",
        ];
        assert_eq!(markdown_headings(&inline), ["L6-9| # Two", "L10-10| # End"]);
    }

    #[test]
    fn a_stray_markdown_fence_hides_no_later_heading() {
        // A template in a shorter fence than the example in it, closed after its end
        let template = [
            "```markdown",
            "# Template",
            "```",
            "````",
            "```sh",
            "````",
            "## Changes",
            "```",
            "## Guidelines",
            "```",
        ];
        assert_eq!(
            markdown_headings(&template),
            ["L7-8| ## Changes", "L9-10| ## Guidelines"]
        );
    }

    #[test]
    fn js_regexes_and_nested_templates_do_not_shift_depth() {
        let js = [
            "export function isUrl(s) {",
            r"  if (/^https?:\/\//.test(s)) {",
            "    return true;",
            "  }",
            "  return false;",
            "}",
            "export function esc(s) {",
            r#"  return s.replace(/`/g, "x").split(/[/{]/);"#,
            "}",
            "export function quoted(s) {",
            r#"  return /["'{]/.test(s) && s.length / 2 > 1; // half / of it {"#,
            "}",
            "export function help(bin) {",
            "  return `${render({",
            r"    a: `Run \`${bin} {\``,",
            "    b: [`${bin} x`, `}`],",
            r"  })}\n`;",
            "}",
            "export function View({ a }) {",
            "  return a ? <b>{a}</b> : <i>{a / 2}</i>;",
            "}",
            "export function Wrap() {",
            "  return <p>{x => {",
            "    return <Row a={x} />; }}</p>;",
            "}",
            "export function after() {",
            "  return 1;",
            "}",
        ];
        for lang in [Language::JavaScript, Language::TypeScript] {
            assert_symbols(
                &js,
                lang,
                &[
                    ("isUrl", (1, 6)),
                    ("esc", (7, 9)),
                    ("quoted", (10, 12)),
                    ("help", (13, 18)),
                    ("View", (19, 21)),
                    ("Wrap", (22, 25)),
                    ("after", (26, 28)),
                ],
            );
        }
    }

    #[test]
    fn raw_strings_do_not_hide_the_functions_after_them() {
        let go = [
            "func First() string {",
            "\tsep := `\\`",
            "\treturn sep",
            "}",
            "func Second() string {",
            "\treturn `{`",
            "}",
            "func Third() int {",
            "\treturn 3",
            "}",
        ];
        let swift = [
            "func one() -> String {",
            "    let s = #\"a \"{ b\"#",
            "    return s",
            "}",
            "func two() -> String {",
            "    return \"\\(names[\"{\"] ?? \"{\")\"",
            "}",
            "func three() -> Int {",
            "    return 3",
            "}",
        ];
        for (lines, lang, names) in [
            (
                &go,
                Language::Go,
                [("First", 1, 4), ("Second", 5, 7), ("Third", 8, 10)],
            ),
            (
                &swift,
                Language::Swift,
                [("one", 1, 4), ("two", 5, 7), ("three", 8, 10)],
            ),
        ] {
            let expected = names.map(|(name, start, end)| (name, (start, end)));
            assert_symbols(lines, lang, &expected);
        }
    }

    #[test]
    fn code_in_comments_is_dead_and_code_in_strings_is_not() {
        let rust = [
            "impl Dense {",
            "    /*",
            "    pub(crate) fn gone(&self) -> usize {",
            "        1",
            "    }",
            "    */",
            "    /// Kept.",
            "    pub(crate) fn iter(&self) -> usize {",
            "        2",
            "    }",
            "}",
        ];
        let outline = extract_outline(&rust, Language::Rust).join("\n");
        assert!(!outline.contains("gone"), "{outline}");
        assert_symbols(&rust, Language::Rust, &[("iter", (7, 10))]);
        let js = [
            "run(`",
            "  function markersAt(time) {",
            "    return time;",
            "  }",
            "`);",
        ];
        let outline = extract_outline(&js, Language::JavaScript).join("\n");
        assert!(outline.contains("function markersAt(time)"), "{outline}");
    }

    #[test]
    fn js_template_text_does_not_end_a_declaration() {
        let js = [
            "export const findUser = (id) => sql`",
            "select *",
            "from users",
            "where id = ${id};",
            "`;",
            "export const box = (color) => css`",
            "  color: ${color};",
            "  .x { top: 0 }",
            "`",
            "export const rows = (items) => `",
            "${items.map((item) => {",
            "  return item.name;",
            "})}",
            "total",
            "`;",
            "export const after = () => 1;",
        ];
        assert_symbols(
            &js,
            Language::TypeScript,
            &[
                ("findUser", (1, 5)),
                ("box", (6, 9)),
                ("rows", (10, 15)),
                ("after", (16, 16)),
            ],
        );
    }

    #[test]
    fn js_arrow_bodies_on_the_next_line_are_kept_whole() {
        let js = [
            "export const Card = ({ title }) =>",
            "  title ? render(title) : null;",
            "export const total = (items, { tax = 0 } = {}) => // with tax",
            "  items.reduce((sum, item) => sum + item.price, 0) * tax",
            "const Panel = ({",
            "  title,",
            "  body,",
            "}) =>",
            "  title.map((t) => ({ t }))",
            "    .concat({ body });",
            "const file = (mixes, extra = {}) =>",
            "  new Blob([",
            "    pack({",
            "      mixes,",
            "    }),",
            "  ]);",
            "const clips = sets.flatMap((songs) =>",
            "  songs.map((song) => {",
            "    const a = song.a;",
            "    return a;",
            "  })",
            ")",
            "const own = ({ a }) =>",
            "{",
            "  return a;",
            "}",
            "const inline = ({ a }) => { return a.map((b) =>",
            "  b.c);",
            "}",
            "const last = ({ a }) =>",
            "  a.b({})",
        ];
        assert_symbols(
            &js,
            Language::TypeScript,
            &[
                ("Card", (1, 2)),
                ("total", (3, 4)),
                ("Panel", (5, 10)),
                ("file", (11, 16)),
                ("clips", (17, 22)),
                ("own", (23, 26)),
                ("inline", (27, 29)),
                ("last", (30, 31)),
            ],
        );
    }

    #[test]
    fn js_statements_are_not_listed_as_methods() {
        let js = [
            "test(\"x\", () => {",
            "  for(const job of jobs) {",
            "    work(job);",
            "  }",
            "  if(jobs.length) {",
            "    done();",
            "  }",
            "  else if (other) {",
            "    done();",
            "  }",
            "  while(true) {",
            "    break;",
            "  }",
            "});",
            "class Store {",
            "  returnAll(a) {",
            "    return a;",
            "  }",
            "  with(a) {",
            "    return a;",
            "  }",
            "}",
        ];
        let outline = extract_outline(&js, Language::JavaScript);
        assert_eq!(
            outline.iter().map(|l| l.trim_start()).collect::<Vec<_>>(),
            [
                "L15-22| class Store",
                "L16-18|   returnAll(a)",
                "L19-21|   with(a)",
            ]
        );
    }

    #[test]
    fn js_without_semicolons_ends_a_declaration_at_the_next_statement() {
        let js = [
            "const isCmd = shell => /cmd$/i.test(shell)",
            "const names = (list) =>",
            "  list.map(",
            "    x => x.name",
            "  )",
            "",
            "// Runs it",
            "const run = async ({ a }) => {",
            "  return a",
            "}",
            "class Last {",
            "  go()",
            "  {",
            "    return 1",
            "  }",
            "}",
        ];
        assert_symbols(
            &js,
            Language::JavaScript,
            &[
                ("isCmd", (1, 1)),
                ("names", (2, 5)),
                ("run", (8, 10)),
                ("Last", (11, 16)),
                ("go", (12, 15)),
            ],
        );
    }

    #[test]
    fn ts_methods_of_every_form_are_listed() {
        let ts = [
            "export class Api {",
            "  async load(",
            "    id: string,",
            "    { force }: { force: boolean },",
            "  ): Promise<void> {",
            "    return;",
            "  }",
            "  map<T>(x: T): T {",
            "    return x;",
            "  }",
            "  #secret(a) {",
            "    return a;",
            "  }",
            "  async *pages() {",
            "    yield 1;",
            "  }",
            "  get(key) {",
            "    return key;",
            "  }",
            "  static async [Symbol.iterator]() {",
            "    return 1;",
            "  }",
            "  get size() {",
            "    return 2;",
            "  }",
            "}",
            "export const useThing = (",
            "  a: string,",
            "): string => {",
            "  return a;",
            "};",
            "suite(() => {",
            "  it('renders', () => {",
            r#"    expect(html).toMatch(/<p class="[^"]*">\(/);"#,
            "  });",
            "  call(",
            "    first,",
            "  );",
            "  if (",
            "    first",
            "  ) {",
            "    second();",
            "  }",
            "});",
        ];
        assert_symbols(
            &ts,
            Language::TypeScript,
            &[
                ("load", (2, 7)),
                ("map", (8, 10)),
                ("secret", (11, 13)),
                ("pages", (14, 16)),
                ("iterator", (20, 22)),
                ("size", (23, 25)),
                ("useThing", (27, 31)),
            ],
        );
        let out = extract_outline(&ts, Language::TypeScript).join("\n");
        assert!(out.contains("L17-19|   get(key)"), "got: {out}");
        assert!(out.contains("L33-35|   it('renders'"), "got: {out}");
        // A call or a condition split over lines is not a method
        for text in ["call(", "if ("] {
            assert!(!out.contains(text), "{text}: {out}");
        }
    }

    #[test]
    fn c_like_functions_with_the_brace_on_its_own_line_are_listed() {
        let c = [
            "#include <stdio.h>",
            "static int add(int a, int b)",
            "{",
            "    if (a)",
            "    {",
            "        return a;",
            "    }",
            "    return b;",
            "}",
            "static int split(int first,",
            "                 int second)",
            "{",
            "    return first;",
            "}",
            "int declared(int a);",
            "int same(int first,",
            "         int second) {",
            "    return second;",
            "}",
            "int main(void)",
            "{",
            "    return add(1, 2);",
            "}",
        ];
        assert_symbols(
            &c,
            Language::CLike,
            &[
                ("add", (2, 9)),
                ("split", (10, 14)),
                ("same", (16, 19)),
                ("main", (20, 23)),
            ],
        );
        let out = extract_outline(&c, Language::CLike);
        assert_eq!(out.len(), 5, "got: {out:#?}");

        let cs = [
            "namespace Shop",
            "{",
            "    public class Cart",
            "    {",
            "        public Cart(int a) : base(a)",
            "        {",
            "        }",
            "        public int Total(int a)",
            "        {",
            "            return a;",
            "        }",
            "    }",
            "}",
        ];
        assert_symbols(&cs, Language::CLike, &[("Total", (8, 11))]);
        let out = extract_outline(&cs, Language::CLike).join("\n");
        assert!(out.contains("L5-7|     public Cart(int a)"), "got: {out}");
    }

    #[test]
    fn c_like_constructor_initializers_do_not_reach_the_next_function() {
        let kt = [
            "class JSObject : JSONObject {",
            "  constructor() : super()",
            "  constructor(json: String) : super(json) {}",
            "",
            "  override fun getString(key: String): String {",
            "    return key",
            "  }",
            "}",
        ];
        assert_symbols(&kt, Language::Kotlin, &[("getString", (5, 7))]);
        let out = extract_outline(&kt, Language::Kotlin).join("\n");
        assert!(!out.contains("constructor() :"), "got: {out}");

        let cpp = [
            "Foo::Foo(int a, int b)",
            "    : first(a),",
            "      second{b}",
            "{",
            "    run();",
            "}",
            "Foo::~Foo()",
            "{",
            "}",
        ];
        assert_eq!(
            extract_outline(&cpp, Language::CLike)
                .iter()
                .map(|entry| entry.trim())
                .collect::<Vec<_>>(),
            ["L1-6| Foo::Foo(int a, int b)", "L7-9| Foo::~Foo()"]
        );
    }

    #[test]
    fn python_text_in_triple_quotes_neither_ends_nor_starts_a_block() {
        let py = [
            "def query():",
            "    sql = \"\"\"",
            "SELECT 1",
            "def fake():",
            "from t",
            "\"\"\"",
            "    note = '#' + '''it's",
            "text'''  # \"\"\" only a comment",
            "    return sql",
            "",
            "def other():",
            "    return 3",
        ];
        assert_symbols(
            &py,
            Language::Python,
            &[("query", (1, 9)), ("other", (11, 12))],
        );
        assert_eq!(extract_outline(&py, Language::Python).len(), 2);
    }

    /// Whatever a statement holds, the functions around it keep their lines.
    #[test]
    fn python_statements_over_several_lines_do_not_end_a_block() {
        let statements = [
            "check(x,\n\"\"\"\\\ntext (\n        end\"\"\")",
            "check(x,\ny,\n    # ) no bracket\n)",
            "x = [\n\"(\", ')',\n]",
            "x = 'it\\\ndef fake(): (\\\n'",
            "x = r'\\' + \"(\\\"\"",
            "x = 1 + \\\n2",
            "x = f\"{'('}{y:>{w}}{{\" # (",
            "x = f\"{\", \".join(y)}{d[\"(\"]}\"",
            "x = f\"{y:%H:(}{y!r:'>3}\"",
            "x = Rf'''{\ny[\"\"\"\nclass Fake:\n\"\"\"]\n}(\n'''",
            "x = f'{\ny}'",
            "x = '{' + rb\"{\" + \"\\N{DASH}\" + f\"\\N{LEFT PARENTHESIS}\"",
            "x = f\"\\{y}(\"",
            "x = '''a'b\"\"\"\n'''\"(\"",
            // Left open, as while a file is edited: the next function still begins there
            "x = (1,",
            "x = f'{y(",
            "x = 'no end (",
        ];
        let lines_of = |text: &str| text.lines().count();
        for first in statements {
            for second in statements {
                let py = format!(
                    "import a\n\
                     @wrap(\n    1)\ndef one():\n    {first}\n\
                     async def two():\n    {second}\n\
                     class C:\n    def three(self):\n        {second}\n    def four(self):\n        {first}\n"
                );
                let one = 4 + lines_of(first);
                let two = one + 1 + lines_of(second);
                let three = two + 2 + lines_of(second);
                let four = three + 1 + lines_of(first);
                let lines: Vec<&str> = py.lines().collect();
                for (name, range) in [
                    ("one", (2, one)),
                    ("two", (one + 1, two)),
                    ("C", (two + 1, four)),
                    ("three", (two + 2, three)),
                    ("four", (three + 1, four)),
                ] {
                    let found = find_symbol_ranges(&lines, Language::Python, name);
                    assert_eq!(found, [range], "{name} in\n{py}");
                }
                // The import and these five
                let outline = extract_outline(&lines, Language::Python);
                assert_eq!(outline.len(), 6, "{outline:#?}\n{py}");
            }
        }
    }

    /// A file that is being edited: a mistake in one function leaves the others as they are.
    #[test]
    fn python_strings_nest_in_strings_with_the_same_quotes() {
        // Python 3.12 allows it. What the inner string holds is no code
        for inner in [
            "{g(\"\"\"color: #fff\"\"\")}",
            "{g(\"\"\"u\"v\"\"\")}",
            "{g(\"\"\"\n(\n#\n\"\"\")}",
            "{g(f\"\"\"{h(\"\"\"# {\"\"\")} #\"\"\")} {g(\"\"\"it's\"\"\")}",
            "{g(\"\"\"#\"\"\"):{w}}",
        ] {
            let py = format!(
                "def a():\n    return f\"\"\"\n{inner}\n\"\"\"\n\ndef b():\n    x = 0\n    return 1\n"
            );
            let lines: Vec<&str> = py.lines().collect();
            let end = inner.lines().count() + 3;
            let want = [("a", (1, end)), ("b", (end + 2, end + 4))];
            assert_symbols(&lines, Language::Python, &want);
        }
        // Without the `}` the quotes end the string, also when others follow
        let py = [
            "def a():",
            "    return f\"\"\"{g(\"\"\"",
            "def b():",
            "    \"\"\"T.\"\"\"",
            "    return f\"\"\"{x}\"\"\"",
            "def c():",
            "    return 1",
        ];
        let want = [("a", (1, 2)), ("b", (3, 5)), ("c", (6, 7))];
        assert_symbols(&py, Language::Python, &want);
    }

    /// What follows can end such a string by chance: a function in it says it is broken.
    #[test]
    fn a_python_string_left_open_takes_no_function_with_it() {
        let py = [
            "def a():",
            "    return f\"\"\"{x\"\"\"",
            "def b():",
            "    \"\"\"T. }\"\"\"",
            "    return 1",
        ];
        assert_symbols(&py, Language::Python, &[("a", (1, 2)), ("b", (3, 5))]);
    }

    #[test]
    fn python_counts_indentation_from_a_form_feed() {
        let py = [
            "def f():",
            "    pass",
            "\x0cdef h():",
            "    pass",
            "\x0c",
            "\x0c@dec",
            "def i():",
            "    pass",
            "class C:",
            "  \x0c    def m(self):",
            "        pass",
            "\x0c    def n(self):",
            "        pass",
        ];
        let want = [
            ("f", (1, 2)),
            ("h", (3, 4)),
            ("i", (6, 8)),
            ("C", (9, 13)),
            ("m", (10, 11)),
            ("n", (12, 13)),
        ];
        assert_symbols(&py, Language::Python, &want);
    }

    #[test]
    fn a_python_statement_left_open_costs_only_itself() {
        for broken in [
            "x = foo(1,",
            "x = {\"a\": [1",
            "x = f\"hi {name\"",
            "x = f'hi {name:>3'",
            "x = f\"\"\"\n<p>{name</p>\n\"\"\"",
            "x = f\"\"\"\n.a { color: red;\n{x!r\n{y:>3\n\"\"\"",
            "x = 1 + \\",
            // The text of a string is not code to go on with
            "x = foo(1, \"\"\"\ndef f():\n    pass\n\"\"\"",
        ] {
            let own = broken.lines().count();
            let py = format!(
                "def one():\n    {broken}\n    return x\n\n\
                 @app.route(\"/two\")\ndef two():\n    '''T.'''\n    return 2\n\n\
                 import os\nimport sys\n\ndef three():\n    {broken}\n    return x\n\n\
                 for a in b:\n    print(a)\n"
            );
            let lines: Vec<&str> = py.lines().collect();
            let two = own + 4;
            let find = |name| find_symbol_ranges(&lines, Language::Python, name);
            assert_eq!(find("one"), [(1, two - 2)], "{py}");
            assert_eq!(find("two"), [(two, two + 3)], "{py}");
            assert_eq!(find("three"), [(two + 8, two + 9 + own)], "{py}");
            let outline = extract_outline(&lines, Language::Python).join("\n");
            let imports = format!("L{}-{}| # 2 imports", two + 5, two + 6);
            assert!(outline.contains(&imports), "{outline}\n{py}");
        }
        // The statement is the last of its function
        let py = [
            "def a():",
            "    x = foo(1",
            "",
            "@b",
            "def b():",
            "    y = [1",
            "",
            "",
        ];
        assert_symbols(&py, Language::Python, &[("a", (1, 2)), ("b", (4, 6))]);
        // The decorators of the next one
        let py = [
            "def a():",
            "    x = foo(1, 2 == 3",
            "",
            "@mark(",
            "    'a, b',",
            "    [(1, 2)],",
            ")",
            "def b():",
            "    return 1",
            "class C(D:",
            "    @property",
            "    def c(self):",
            "        return 1",
        ];
        let want = [
            ("a", (1, 2)),
            ("b", (4, 9)),
            ("C", (10, 13)),
            ("c", (11, 13)),
        ];
        assert_symbols(&py, Language::Python, &want);
        // A conflict to resolve
        let py = [
            "def a():",
            "    x = 1",
            "<<<<<<< HEAD",
            "    y = 1",
            "=======",
            "    y = 2",
            ">>>>>>> feature",
            "    return x",
            "def b():",
            "    pass",
        ];
        assert_symbols(&py, Language::Python, &[("a", (1, 8)), ("b", (9, 10))]);
        // The next line is a definition, whatever came before it
        let py = ["def a():", "    x = 1 + \\", "def b():", "    return 2"];
        assert_symbols(&py, Language::Python, &[("a", (1, 2)), ("b", (3, 4))]);
        // No name of a character, and a byte-order mark
        let py = [
            "\u{feff}def a():",
            "    x = rf\"\"\"\\N{{ it's\"\"\"",
            "def b():",
            "    '''D.'''",
        ];
        assert_symbols(&py, Language::Python, &[("a", (1, 2)), ("b", (3, 4))]);
    }

    #[test]
    fn lines_outside_every_entry_get_a_row_for_each_run() {
        let py =
            "\u{feff}LIMIT = 5\n\nimport os\nos.x = '1'\ndef f():\n    pass\n\nif x:\n    f()\n\n";
        // A group is one row, and lone brackets are none
        let go = "package p\n\nconst (\n\tA = 1\n\n\tB = 2\n)\nvar c = 3\n\nfunc f() {\n}\n)\n";
        let md = "Never run on prod.\n\n# A\ntext\n";
        for (text, lang, (start, end), expected) in [
            (
                py,
                Language::Python,
                (1, 10),
                "L1| LIMIT = 5;L3| # 1 imports;L4| os.x = '1';L5-6| def f():;L8-9| if x:",
            ),
            // Only what the range asked for holds
            (py, Language::Python, (6, 8), "L5-6| def f():;L8| if x:"),
            (
                go,
                Language::Go,
                (1, 12),
                "L1| package p;L3-8| const (;L10-11| func f()",
            ),
            (
                md,
                Language::Markdown,
                (1, 4),
                "L1| Never run on prod.;L3-4| # A",
            ),
        ] {
            let lines: Vec<&str> = text.lines().collect();
            let entries = outline_overlapping(&lines, lang, start, end);
            let shown = with_uncovered(&lines, entries, start, end);
            let shown: Vec<&str> = shown.iter().map(|row| row.trim_start()).collect();
            assert_eq!(shown.join(";"), expected);
        }
    }

    #[test]
    fn a_function_that_fills_a_long_file_lists_what_is_declared_in_it() {
        let inner = |name: &str, lines: usize| {
            let body = "    go();\n".repeat(lines);
            format!("  function {name}(a) {{\n{body}  }}\n")
        };
        let part = inner("first", 98) + "  const x = { a: 1 };\n" + &inner("second", 98);
        let text = format!(
            "/** {{ */\nexport function setup(\n  root,\n) {{\n{part}}}\nfunction after() {{\n{}}}\n",
            inner("hidden", 3)
        );
        let lines: Vec<&str> = text.lines().collect();
        let rows = with_large_functions(
            &lines,
            Language::JavaScript,
            extract_outline(&lines, Language::JavaScript),
        );
        let rows: Vec<&str> = rows.iter().map(|row| row.trim_start()).collect();
        assert_eq!(
            rows,
            [
                "L1-206| export function setup(",
                "L5-104|   function first(a)",
                "L106-205|   function second(a)",
                "L207-213| function after()",
            ]
        );
        // Most of the file, and long: not with as much code after it, nor half as long
        let long = format!("{text}{}", "function b() {\n}\n".repeat(150));
        let short = text.replace(&"    go();\n".repeat(98), "    go();\n");
        for text in [long, short] {
            let lines: Vec<&str> = text.lines().collect();
            let rows = with_large_functions(
                &lines,
                Language::JavaScript,
                extract_outline(&lines, Language::JavaScript),
            );
            assert_eq!(rows, extract_outline(&lines, Language::JavaScript));
        }
        // A factory in a factory
        let text = format!("function outer() {{\n{text}}}\n");
        let lines: Vec<&str> = text.lines().collect();
        let rows = with_large_functions(
            &lines,
            Language::JavaScript,
            extract_outline(&lines, Language::JavaScript),
        )
        .join("\n");
        assert!(rows.contains("L6-105|     function first(a)"), "{rows}");
    }

    #[test]
    fn a_name_declared_only_in_a_function_is_found() {
        let js = "\
export function setup(root) {
  const draw = () => {
    function deep() {
      return 1;
    }
  };
  function pause() {
    draw();
  }
  pause();
}
function other() {
  function pause() {
  }
  function other() {
  }
}
class A {
  run() {
    function inRun() {
    }
  }
}
";
        let js: Vec<&str> = js.lines().collect();
        assert_symbols(
            &js,
            Language::JavaScript,
            &[
                ("draw", (2, 6)),
                ("deep", (3, 5)),
                ("inRun", (20, 21)),
                // The one outside comes first
                ("other", (12, 17)),
            ],
        );
        let find = |name| find_symbol_ranges(&js, Language::JavaScript, name);
        assert_eq!(find("pause"), [(7, 9), (13, 14)]);
        // Also at different depths, in the order of the file
        let nested = "\
function player() {
  function voice() {
    function stop() {
    }
  }
  function stop() {
    const stop = () => {
    };
  }
}
";
        let nested: Vec<&str> = nested.lines().collect();
        let stops = find_symbol_ranges(&nested, Language::TypeScript, "stop");
        assert_eq!(stops, [(3, 4), (6, 9)]);
        assert_eq!(find("root"), []);
        let rs = [
            "fn main() {",
            "    fn helper(a: u8) -> u8 {",
            "        a",
            "    }",
            "    helper(1);",
            "}",
        ];
        assert_symbols(&rs, Language::Rust, &[("helper", (2, 4))]);
        // A statement of a C-like language can look like a declaration, so nothing in a function
        // is searched there, and text in a string is none in any language
        let c = "\
int run(const char *path) {
    struct stat st;
    if (first(path) &&
        helper(path)) {
        go();
    }
}
";
        let go = "package a\nfunc run() {\n\tsrc := `\nfunc helper() {\n}\n`\n}\n";
        let js = "function run() {\n  const a = `\nfunction helper() {\n}\n`;\n}\n";
        let rs = "fn run() {\n    let a = \"\nfn helper() {\n}\n\";\n}\n";
        for (lang, text) in [
            (Language::CLike, c),
            (Language::CSharp, c),
            (Language::Kotlin, c),
            (Language::Go, go),
            (Language::JavaScript, js),
            (Language::Rust, rs),
        ] {
            let lines: Vec<&str> = text.lines().collect();
            for name in ["helper", "stat", "st"] {
                assert_eq!(
                    find_symbol_ranges(&lines, lang, name),
                    [],
                    "{lang:?} {name}"
                );
            }
        }
    }

    #[test]
    fn a_name_after_an_equals_sign_in_a_function_is_not_declared_there() {
        let rs = [
            "fn main() {",
            "    type Alias = Used;",
            "    pub(crate) fn helper(a: u8) -> u8 {",
            "        a",
            "    }",
            "}",
        ];
        let declared = [
            ("Alias", (2, 2)),
            ("helper", (3, 5)),
            ("helper(a: u8)", (3, 5)),
        ];
        assert_symbols(&rs, Language::Rust, &declared);
        assert_eq!(find_symbol_ranges(&rs, Language::Rust, "Used"), []);
        let swift = [
            "func run() {",
            "  typealias Alias = Used",
            "  func helper(_ a: Int = Used.max, b: Int = 1) -> Int {",
            "    a",
            "  }",
            "}",
        ];
        let declared = [("Alias", (2, 2)), ("helper", (3, 5)), ("helper()", (3, 5))];
        assert_symbols(&swift, Language::Swift, &declared);
        assert_eq!(find_symbol_ranges(&swift, Language::Swift, "Used"), []);
    }

    #[test]
    fn a_name_that_is_only_used_in_a_js_function_is_not_declared_there() {
        let js = "\
export function Items({ id }) {
  const [items, setItems] = useState([]);
  useEffect(() => {
    setItems((old) => {
      return old.concat(id);
    });
  }, [id]);
  const shown = items.map((item) => {
    return item.name;
  });
  const [state, dispatch] = useReducer((old, action) => {
    return old;
  }, {});
  const onSave: Handler = useCallback(async () => {
    setItems([]);
  }, []);
  async function pick(id = shown) {
  }
  class Row extends Base {
  }
  $(id).onclick = () => {
  };
  return items;
}
";
        let js: Vec<&str> = js.lines().collect();
        for lang in [Language::JavaScript, Language::TypeScript] {
            let declared = [
                ("shown", (8, 10)),
                ("dispatch", (11, 13)),
                ("onSave", (14, 16)),
                ("pick", (17, 18)),
                ("pick()", (17, 18)),
                ("Row", (19, 20)),
            ];
            assert_symbols(&js, lang, &declared);
            for used in [
                "items",
                "setItems",
                "useEffect",
                "useReducer",
                "useCallback",
                "Handler",
                "Base",
                "onclick",
                "id",
            ] {
                assert_eq!(find_symbol_ranges(&js, lang, used), [], "{used}");
            }
        }
    }

    #[test]
    fn a_title_a_macro_and_a_child_key_can_be_looked_up() {
        let js: &[&str] = &[
            "describe(\"cart\", () => {",
            "  it('adds one', () => {",
            "    f();",
            "  });",
            "});",
        ];
        let cpp: &[&str] = &[
            "TEST_F(ParserTest, HandlesEmpty) {",
            "  f();",
            "}",
            "API(char *) print(int a) {",
            "  f();",
            "}",
        ];
        let yaml: &[&str] = &[
            "env:",
            "  RELEASE_TAG: 1",
            "jobs:",
            "  release:",
            "    a: 1",
        ];
        for (lines, lang, name, range) in [
            (js, Language::JavaScript, "adds one", (2, 4)),
            (cpp, Language::CLike, "HandlesEmpty", (1, 3)),
            (cpp, Language::CLike, "print", (4, 6)),
            (yaml, Language::Yaml, "release", (4, 5)),
        ] {
            assert_eq!(find_symbol_ranges(lines, lang, name), [range], "{name}");
        }
    }

    #[test]
    fn a_name_after_parentheses_is_found() {
        let found = |lang, decl: &str, name: &str| {
            let line = format!("{decl} {{");
            !find_symbol_ranges(&[&line, "  f();", "}"], lang, name).is_empty()
        };
        for (lang, decls) in [
            (
                Language::CLike,
                &[
                    "__declspec(dllexport) int NAME(int a)",
                    "__attribute__((noinline)) static void NAME(int a)",
                    "static int __attribute__((noinline)) NAME(int a)",
                    "class __declspec(dllexport) NAME",
                    "struct alignas(16) NAME",
                    "struct __attribute__((packed)) NAME",
                    "class __attribute__((visibility(\"default\"))) NAME : public Base",
                    "std::function<void(int)> NAME(int a)",
                    "decltype(auto) NAME(int a)",
                    "virtual STDMETHODIMP_(void) NAME(int a)",
                    "explicit(true) NAME(int a)",
                    "__declspec(dllexport) void Foo::NAME(int a)",
                    "void (*NAME(int sig))(int)",
                    "static STACK_OF(OPENSSL_STRING) *NAME(X509_NAME *name)",
                    "decltype(x) &NAME(int a)",
                    "static NAN_METHOD(NAME)",
                    "FUNC(NAME)(int a)",
                    "public @Nullable(when = X) String NAME(int a)",
                ][..],
            ),
            (
                Language::CSharp,
                &[
                    "public (int a, int b) NAME()",
                    "public static (string, int) NAME(int a)",
                    "private Func<(int, int), string> NAME(int a)",
                    "public async Task<(int a, int b)> NAME()",
                    "public (int a, int b)[] NAME()",
                    "public (int a, int b)? NAME()",
                ],
            ),
            (
                Language::Kotlin,
                &[
                    "fun (Int).NAME(): Int",
                    "private fun <T> ((T) -> Unit).NAME(a: Int)",
                    "suspend fun List<(Int) -> Unit>.NAME()",
                ],
            ),
            (Language::Swift, &["nonisolated(unsafe) static func NAME()"]),
            (
                Language::Rust,
                &[
                    "pub(crate) fn NAME(a: i32)",
                    "pub(in crate::x) fn NAME(a: i32)",
                    "impl Fn(i32) for NAME",
                    "impl<F: Fn(i32)> NAME<F>",
                    "impl From<(i32, i32)> for NAME",
                ],
            ),
        ] {
            for decl in decls {
                assert!(
                    found(lang, &decl.replace("NAME", "target"), "target"),
                    "{decl}"
                );
            }
        }
        // Not what comes after the parameters
        for (lang, decl) in [
            (Language::CLike, "void f() throws NAME"),
            (Language::CLike, "void f(T a) requires NAME<T>"),
            (Language::CLike, "static int LIMIT(int NAME)"),
            (Language::Rust, "fn f(operator: Op, a: NAME)"),
            (
                Language::TypeScript,
                "function f(operator: string, NAME: number)",
            ),
            (Language::Python, "def f(operator, NAME)"),
            (Language::CLike, "Text(int size) : NAME(size)"),
            (
                Language::CLike,
                "explicit Text(int size) noexcept : NAME(size)",
            ),
            (Language::CLike, "__declspec(x) auto f(int a) -> NAME"),
            (Language::CLike, "__declspec(x) void f(NAME a)"),
            (
                Language::CSharp,
                "public (int a, int b) f(NAME c) where T : NAME",
            ),
            (Language::Swift, "func f(_ a: Int) async throws -> NAME"),
            (Language::Swift, "func f(_ a: Int) throws(NAME)"),
            (Language::Go, "func f(a int) NAME"),
            (Language::Go, "func f(a int) (NAME, error)"),
            (Language::Rust, "pub(crate) fn f(a: NAME) -> NAME"),
        ] {
            assert!(
                !found(lang, &decl.replace("NAME", "target"), "target"),
                "{decl}"
            );
        }
    }

    #[test]
    fn a_name_can_have_parentheses_and_a_heading_can_differ_in_case() {
        let rs: &[&str] = &["fn run() {}", "struct Run;", "fn Limit(a: u8) {}"];
        let md: &[&str] = &["## Quick start", "text", "## Install (macOS)", "text"];
        let java: &[&str] = &[
            "class A {",
            "  int parse(int a) {",
            "  }",
            "  int parse(String a) {",
            "  }",
            "}",
        ];
        let cpp: &[&str] = &[
            "struct A {",
            "  bool operator==(int v) const { return v; }",
            "  int operator()(int v) { return v; }",
            "  int operator()(char v) { return v; }",
            "};",
        ];
        for (lines, lang, name, expected) in [
            (cpp, Language::CLike, "operator()", &[(3, 3), (4, 4)][..]),
            (cpp, Language::CLike, "operator()(int v)", &[(3, 3)]),
            (cpp, Language::CLike, "operator()(int x)", &[(3, 3), (4, 4)]),
            (cpp, Language::CLike, "operator==(int v)", &[(2, 2)]),
            (rs, Language::Rust, "run", &[(1, 1)][..]),
            (rs, Language::Rust, "Run", &[(2, 2)]),
            (rs, Language::Rust, "limit", &[]),
            (rs, Language::Rust, "fn run()", &[(1, 1)]),
            (rs, Language::Rust, "Limit(", &[(3, 3)]),
            (md, Language::Markdown, "quick start", &[(1, 2)]),
            (md, Language::Markdown, "Install (macOS)", &[(3, 4)]),
            (java, Language::CLike, "parse(String", &[(4, 5)]),
            (java, Language::CLike, "parse()", &[(2, 3), (4, 5)]),
        ] {
            assert_eq!(find_symbol_ranges(lines, lang, name), expected, "{name}");
        }
    }

    #[test]
    fn every_part_of_an_objective_c_name_is_found() {
        let m = [
            "@interface Hello (Building)",
            "- (void)tableView:(UITableView *)table didSelectRowAtIndexPath:(NSIndexPath *)path;",
            "@end",
            "@implementation Hello",
            "- (void)tableView:(UITableView *)table didSelectRowAtIndexPath:(NSIndexPath *)path {",
            "}",
            "+ (instancetype)shared {",
            "}",
            "@end",
        ];
        for (name, last) in [
            ("tableView", Some((5, 6))),
            ("didSelectRowAtIndexPath", Some((5, 6))),
            ("shared", Some((7, 8))),
            ("tableView:", Some((5, 6))),
            ("didSelectRowAtIndexPath:", Some((5, 6))),
            ("tableView:didSelectRowAtIndexPath:", Some((5, 6))),
            ("shared:", None),
            ("Building", Some((1, 3))),
            ("table", None),
            ("path", None),
            ("UITableView", None),
        ] {
            let found = find_symbol_ranges(&m, Language::CLike, name);
            assert_eq!(found.last().copied(), last, "{name}");
        }
    }

    #[test]
    fn a_name_that_nothing_declares_is_not_found() {
        let rs: &[&str] = &["fn prune(a: [u8; LIMIT]) {}", "const run: u8 = 1;"];
        let json = &["{", "  \"abcdeeperx\": 3", "}"];
        let yaml = &["volumes:", "  a: 1"];
        for (lines, lang, name, closest) in [
            (rs, Language::Rust, "run", "[L1-L1] fn prune"),
            (rs, Language::Rust, "LIMIT", "[L1-L1] fn prune"),
            (json, Language::Json, "deeper", "[L2-L2] \"abcdeeperx"),
            (yaml, Language::Yaml, "vol", "[L1-L2] volumes"),
        ] {
            assert_eq!(find_symbol_ranges(lines, lang, name), [], "{name}");
            let suggestions = suggest_symbols(lines, lang, name, 3);
            assert!(suggestions[0].starts_with(closest), "{suggestions:?}");
        }
    }

    #[test]
    fn symbol_lookup_leaves_out_functions_that_only_use_the_name() {
        let rs = [
            "pub(crate) struct Kind;",
            "impl Kind {",
            "    fn new() -> Kind {",
            "        Kind",
            "    }",
            "}",
            "pub(crate) fn show(kind: Kind) {",
            "}",
            "pub(crate) fn only(user: Elsewhere) {",
            "}",
        ];
        assert_eq!(
            find_symbol_ranges(&rs, Language::Rust, "Kind"),
            vec![(1, 1), (2, 6)]
        );
        // Nothing here defines `Elsewhere`, so its uses are still the best answer
        assert_symbols(&rs, Language::Rust, &[("show", (7, 8))]);

        let go = [
            "type T struct {",
            "}",
            "func (t *T) M() int {",
            "}",
            "func Use(t T) {",
            "}",
        ];
        assert_eq!(
            find_symbol_ranges(&go, Language::Go, "T"),
            vec![(1, 2), (3, 4)]
        );

        let md = ["# Setup", "text", "# Install (Setup)", "text"];
        assert_eq!(
            find_symbol_ranges(&md, Language::Markdown, "Setup"),
            vec![(1, 2), (3, 4)]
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

    fn assert_text(text: &str, lang: Language, expected: &[(&str, (usize, usize))]) {
        assert_symbols(&text.lines().collect::<Vec<_>>(), lang, expected);
    }

    fn labels(text: &str, lang: Language) -> Vec<String> {
        extract_outline(&text.lines().collect::<Vec<_>>(), lang)
            .iter()
            .map(|entry| entry.trim_start().to_string())
            .collect()
    }

    #[test]
    fn type_aliases_and_statics_go_on_to_their_end() {
        let ts = "\
export type Foo = {
  a: string;
  b: number;
};
type Union =
  | A
  | B
type Last<T> = T extends string
  ? A
  : B
const x = 1
";
        assert_text(
            ts,
            Language::TypeScript,
            &[("Foo", (1, 4)), ("Union", (5, 7)), ("Last", (8, 10))],
        );
        let rs = "\
#[rustfmt::skip]
static TABLE: &[u8] = &[
    1, // ;
];
type Alias =
    u8;
static TEXT: &str = \"
;
\";
fn after() {}
";
        assert_text(
            rs,
            Language::Rust,
            &[
                ("TABLE", (1, 4)),
                ("Alias", (5, 6)),
                ("TEXT", (7, 9)),
                ("after", (10, 10)),
            ],
        );
        let swift = "\
typealias Handler = (
    Int
) -> Void
typealias Short = Int
struct A {}
";
        assert_text(
            swift,
            Language::Swift,
            &[("Handler", (1, 3)), ("Short", (4, 4)), ("A", (5, 5))],
        );
        let go = "type F func(\n\ta int,\n) error\n\ntype ID int\n";
        assert_text(go, Language::Go, &[("F", (1, 3)), ("ID", (5, 5))]);
    }

    #[test]
    fn objective_c_types_end_at_their_end_word() {
        let source = "\
@class Early;
API_AVAILABLE(macos(10.0)) @interface View : Base <P>
@property int x;
- (void)foo;
-(void)bare;
- untyped:(int)a;
@end
@implementation View
- (void)foo {
}
- (int)addTo:(int)a
        with:(int)b {
  return a
      -(b);
}
@end
@protocol One, Two;
@protocol Three <One>
- (void)last;
@end
";
        assert_text(
            source,
            Language::CLike,
            &[
                ("bare", (5, 5)),
                ("untyped", (6, 6)),
                ("addTo", (11, 15)),
                ("Two", (17, 17)),
                ("Three", (18, 20)),
            ],
        );
        let lines: Vec<&str> = source.lines().collect();
        assert_eq!(
            find_symbol_ranges(&lines, Language::CLike, "View"),
            [(2, 7), (8, 16)]
        );
        let java = "public @interface Mark {\n    String value();\n}\nclass After {\n}\n";
        assert_text(
            java,
            Language::CLike,
            &[("Mark", (1, 3)), ("After", (4, 5))],
        );
    }

    #[test]
    fn c_like_signatures_go_on_before_the_body() {
        let java = "\
public class A {
    public String load(String path)
            throws IOException {
        return \"\";
    }
    int get() { return a; }
    abstract void none(int a)
            throws IOException;
    void after() {
    }
}
";
        assert_text(
            java,
            Language::CLike,
            &[("load", (2, 5)), ("get", (6, 6)), ("after", (9, 10))],
        );
        let cs = "\
class A
{
    public T Get<T>(int a)
        where T : new()
    {
    }
    public int Next(int a) => a + 1;
    public int Long(int a) =>
        a + 1;
    public void After()
    {
    }
}
public record struct P(int X);
";
        assert_text(
            cs,
            Language::CSharp,
            &[
                ("Get", (3, 6)),
                ("Next", (7, 7)),
                ("Long", (8, 9)),
                ("After", (10, 12)),
                ("P", (14, 14)),
            ],
        );
        let cpp = "\
class A {
  int get() const { return a_; }
  A(int a,
    int b)
      : a_{a},
        b_(b) {
  }
  std::map<int, int> three(int a,
                           int b) {
    return {};
  }
  bool operator()(int a) const {
    return a;
  }
};
auto free(int a)
    -> int {
}
int declared(int a);
int last() {
}
";
        assert_text(
            cpp,
            Language::CLike,
            &[
                ("get", (2, 2)),
                ("three", (8, 11)),
                ("operator", (12, 14)),
                ("free", (16, 18)),
                ("last", (20, 21)),
            ],
        );
    }

    #[test]
    fn statements_are_no_c_like_functions() {
        let source = "\
class A {
  void run() {
  }
  int x = call(1) + size(2);
  Foo foo(1, 2);
  int y{size(3)};
};
MACRO(name)
int total = sum(1,
                2);
struct tail f(struct stat *buf);
";
        assert_eq!(
            labels(source, Language::CLike),
            [
                "L1-7| class A",
                "L2-3|   void run()",
                "L11| struct tail f(struct stat *buf);"
            ]
        );
    }

    #[test]
    fn c_typedefs_and_unions_are_listed() {
        let source = "\
typedef struct {
  int a;
} Foo;
int use(Foo *f) {
  return f->a;
}
typedef unsigned int u32;
typedef enum
{
  A
} Kind, *KindRef;
union U {
  int x;
};
typedef void (*callback)(int size);
typedef NS_ENUM(NSInteger, Mode) {
  ModeA,
};
typedef OLD(\"a very long note on what to use instead of it\", macos(10.0, 10.8)) unsigned long int
(*reader)(int size, unsigned long long offset, char *into);
";
        assert_text(
            source,
            Language::CLike,
            &[
                ("Foo", (1, 3)),
                ("use", (4, 6)),
                ("u32", (7, 7)),
                ("Kind", (8, 11)),
                ("KindRef", (8, 11)),
                ("U", (12, 14)),
                ("callback", (15, 15)),
                ("Mode", (16, 18)),
                ("reader", (19, 20)),
            ],
        );
        assert!(labels(source, Language::CLike).contains(&"L1-3| typedef struct { … } Foo".into()));
    }

    #[test]
    fn kotlin_declarations_without_a_body_end_with_their_line() {
        let source = "\
data class P(
    val x: Int,
)
class Q {
    fun a() {
    }
}
fun one(a: Int) = a + 1
fun two(a: Int) =
    when (a) {
        1 -> 2
        else -> 3
    }
object O : Base() {
    fun q() {
    }
}
fun <T> bound(a: T)
    where T : Any {
}
fun String.shout(): String = uppercase()
interface I {
    fun declared(a: Int): Int
    companion object {
    }
}
";
        assert_text(
            source,
            Language::Kotlin,
            &[
                ("P", (1, 3)),
                ("Q", (4, 7)),
                ("one", (8, 8)),
                ("two", (9, 13)),
                ("O", (14, 17)),
                ("bound", (18, 20)),
                ("shout", (21, 21)),
                ("declared", (23, 23)),
                ("companion", (24, 25)),
            ],
        );
    }

    #[test]
    fn go_type_groups_list_each_type() {
        let source = "\
package a

type (
\t// Reader reads.
\tReader struct {
\t\tx int
\t}
\tWriter interface{ W() }

\tPair[K comparable, V any] struct {
\t\tkey K
\t}
)

func after() {
}
";
        assert_text(
            source,
            Language::Go,
            &[
                ("Reader", (4, 7)),
                ("Writer", (8, 8)),
                ("Pair", (10, 12)),
                ("after", (15, 16)),
            ],
        );
        assert!(labels(source, Language::Go).contains(&"L3-13| type (".into()));
    }

    #[test]
    fn branches_of_a_condition_that_open_the_same_brace_hide_nothing() {
        let mut source = String::new();
        for i in 0..4 {
            source += &format!(
                "#ifdef X{i}\nint m{i}(int a) {{\n#else\nint m{i}(void) {{\n#endif\n  return 1;\n}}\n"
            );
        }
        source += "#define BEGIN {\nint last(int a) {\n#if 0\n  {\n#endif\n  return 2;\n}\n";
        assert_text(&source, Language::CLike, &[("last", (30, 35))]);
        let lines: Vec<&str> = source.lines().collect();
        assert_eq!(
            find_symbol_ranges(&lines, Language::CLike, "m2"),
            [(16, 21), (18, 21)]
        );
    }

    #[test]
    fn code_above_a_c_like_name_belongs_to_it() {
        let cpp = "\
int before;
template <typename T>
T most(T a) {
  return a;
}
static int
add(int a)
{
  return a;
}
struct
Point {
  int x;
};
";
        assert_text(
            cpp,
            Language::CLike,
            &[("most", (2, 5)), ("add", (6, 10)), ("Point", (11, 14))],
        );
        let cs = "\
[assembly: A]
class C
{
    [HttpGet(\"x\")]
    [Authorize]
    public int Z()
    {
    }
}
";
        assert_text(cs, Language::CSharp, &[("C", (2, 9)), ("Z", (4, 8))]);
    }

    #[test]
    fn common_forms_of_js_functions_are_listed() {
        let source = "\
const run = async function () {
  return 1;
};
class A {
  async* gen() {
    yield 1;
  }
  return(v) {
    return v;
  }
  handler = async () => {
    x();
  };
  #secret<T>(
    a: T,
  ): { b: T } {
    return { b: a };
  }
  field = 1;
  declared(a: string): Größe
  last() {
  }
}
var old = function () {
}
const values = [1, 2].map(double)
";
        assert_text(
            source,
            Language::TypeScript,
            &[
                ("run", (1, 3)),
                ("gen", (5, 7)),
                ("return", (8, 10)),
                ("handler", (11, 13)),
                ("secret", (14, 18)),
                ("declared", (20, 20)),
                ("last", (21, 22)),
                ("old", (24, 25)),
            ],
        );
        let labels = labels(source, Language::TypeScript).join("\n");
        assert!(!labels.contains("field") && !labels.contains("values"));
    }

    #[test]
    fn the_functions_in_a_wrapped_js_module_stay_listed() {
        let source = "\
var Subject = (function (_super) {
  function Subject() {
  }
  return Subject;
}(Base));
";
        assert_eq!(
            labels(source, Language::JavaScript),
            ["L2-3|   function Subject()"]
        );
    }

    #[test]
    fn js_imports_over_lines_are_one_entry_with_module_names() {
        let source = "\
import {
  a,
  b,
} from \"x\";
import c from \"c\"
import \"side\";
import type {
  T,
} from 't'
function f() {}
";
        assert_eq!(
            labels(source, Language::TypeScript),
            ["L1-9| // 4 imports (x, c, side, t)", "L10| function f() {}"]
        );
    }

    #[test]
    fn rust_unions_and_items_behind_an_attribute_are_listed() {
        let source = "\
#[test] fn one() {
    a();
}
pub union Bits {
    a: u8,
}
#[cfg(test)] mod tests {
    #[inline(always)] pub fn two() {
    }
}
extern \"C\" {
    pub safe fn three();
}
";
        assert_text(
            source,
            Language::Rust,
            &[
                ("one", (1, 3)),
                ("Bits", (4, 6)),
                ("tests", (7, 10)),
                ("two", (8, 9)),
                ("three", (12, 12)),
            ],
        );
        // The attribute names nothing
        let text = "#[cfg(test)] fn one() {\n}\nfn test() {\n}\n";
        assert_text(text, Language::Rust, &[("test", (3, 4))]);
    }

    #[test]
    fn indented_code_holds_no_markdown_heading() {
        let source = "\
# Title

## Install

    # install it
    make install

\t# tab
1. Step

   ### In the item

       # code in the item

- - nested

    ### Nested
text

   ## Use
";
        assert_eq!(
            labels(source, Language::Markdown),
            [
                "L1-20| # Title",
                "L3-19| ## Install",
                "L11-16| ### In the item",
                "L17-19| ### Nested",
                "L20-20| ## Use"
            ]
        );
        // A component of MDX indents text that is no code
        let mdx = "<Tabs>\n  <Tab>\n    ### Logs\n  </Tab>\n</Tabs>\n";
        assert_eq!(labels(mdx, Language::Markdown), ["L3-5| ### Logs"]);
    }

    #[test]
    fn underlined_markdown_headings_are_listed() {
        let source = "\
Install
-------

### Linux

apt

Usage of
the tool
===

##### Deep
- item
---
a | b
--|--
1 | 2

> quote
---
text

---
";
        assert_eq!(
            labels(source, Language::Markdown),
            [
                "L1-7| Install",
                "L4-7| ### Linux",
                "L8-23| Usage of the tool",
                "L12-23| ##### Deep"
            ]
        );
    }

    #[test]
    fn front_matter_and_html_comments_hold_no_markdown_heading() {
        let source = "\
---
# yaml comment
title: x
tags:
  - a
---
# A
<!--
# hidden
```
-->
<PRE>

# raw
</PRE>
```
<!--
```
## B
";
        assert_eq!(
            labels(source, Language::Markdown),
            ["L7-19| # A", "L19-19| ## B"]
        );
        // Text between two rules, and a comment without an end
        let text = "---\n# A\nsome text\n\n---\n<!-- open\n# B\n";
        assert_eq!(labels(text, Language::Markdown), ["L2-6| # A", "L7-7| # B"]);
    }

    #[test]
    fn json_levels_come_from_the_brackets() {
        for indent in ["\t", " ", "  ", "    ", "        "] {
            let text = [
                "{",
                "_\"a\": {",
                "__\"b\" : {",
                "___\"c\": {",
                "____\"d\": 1",
                "___}",
                "__}",
                "_}, // }",
                "",
                "_\"list\": [",
                "__\"Error: \\\"x\\\": y\"",
                "_],",
                "_\"q\\\": z\": 1",
                "}",
            ]
            .join("\n")
            .replace('_', indent);
            assert_eq!(
                labels(&text, Language::Json),
                [
                    "L2-8| \"a\": {",
                    "L3-7| \"b\": {",
                    "L10-12| \"list\": [",
                    "L13| \"q\\\": z\": 1"
                ],
                "{text}"
            );
            assert_text(
                &text,
                Language::Json,
                &[("b", (3, 7)), ("q\\\": z", (13, 13))],
            );
        }
    }
}
