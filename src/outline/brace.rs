use super::compact_signature;
use crate::lang::Language;

/// Pre-compute for each line its brace delta (`{` minus `}`), whether `{` appeared, and
/// whether it ends inside a JS template string. Braces in strings and comments are ignored.
fn scan_braces(lines: &[&str], lang: Language) -> Vec<(i32, bool, bool)> {
    let nested_block = matches!(lang, Language::Swift | Language::Rust);
    let rust = lang == Language::Rust;
    let js = matches!(lang, Language::TypeScript | Language::JavaScript);
    let mut out = Vec::with_capacity(lines.len());
    let mut block_depth: usize = 0;
    let mut in_triple = false;
    let mut in_backtick = false;
    // Rust strings may span lines: plain ones, and raw `r#"…"#` with this many hashes
    let mut in_double = false;
    let mut raw_hashes: Option<usize> = None;
    // The braces open inside each `${…}` of a JS template string, innermost last
    let mut templates: Vec<u32> = Vec::new();

    for raw in lines {
        let b = raw.as_bytes();
        let len = b.len();
        let mut i = 0;
        let mut delta: i32 = 0;
        let mut saw_open = false;
        if !rust {
            in_double = false;
        }
        let mut in_single = false;

        while i < len {
            if let Some(hashes) = raw_hashes {
                // No escapes inside: only `"` and the same number of `#` close it
                if b[i] == b'"' && b[i + 1..].iter().take_while(|&&c| c == b'#').count() >= hashes {
                    raw_hashes = None;
                    i += 1 + hashes;
                } else {
                    i += 1;
                }
                continue;
            }
            if block_depth > 0 {
                if nested_block && i + 1 < len && b[i] == b'/' && b[i + 1] == b'*' {
                    block_depth += 1;
                    i += 2;
                    continue;
                }
                if i + 1 < len && b[i] == b'*' && b[i + 1] == b'/' {
                    block_depth -= 1;
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if in_triple {
                if i + 2 < len && &b[i..i + 3] == b"\"\"\"" {
                    in_triple = false;
                    i += 3;
                    continue;
                }
                if b[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if in_backtick {
                if b[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if js && b[i..].starts_with(b"${") {
                    in_backtick = false;
                    templates.push(0);
                    i += 2;
                    continue;
                }
                if b[i] == b'`' {
                    in_backtick = false;
                }
                i += 1;
                continue;
            }
            if in_double {
                if b[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if b[i] == b'"' {
                    in_double = false;
                }
                i += 1;
                continue;
            }
            if in_single {
                if b[i] == b'\\' && i + 1 < len {
                    i += 2;
                    continue;
                }
                if b[i] == b'\'' {
                    in_single = false;
                }
                i += 1;
                continue;
            }

            // Rust raw strings `r"…"`, `r#"…"#`, `br"…"` and `cr"…"`, as filter.rs reads them
            if rust && b[i] == b'r' {
                let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
                let prefixed =
                    i > 0 && matches!(b[i - 1], b'b' | b'c') && (i < 2 || !ident(b[i - 2]));
                let after_ident = i > 0 && ident(b[i - 1]) && !prefixed;
                let hashes = b[i + 1..].iter().take_while(|&&c| c == b'#').count();
                if !after_ident && b.get(i + 1 + hashes) == Some(&b'"') {
                    raw_hashes = Some(hashes);
                    i += 2 + hashes;
                    continue;
                }
            }
            if i + 2 < len && &b[i..i + 3] == b"\"\"\"" {
                in_triple = true;
                i += 3;
                continue;
            }
            if b[i] == b'"' {
                in_double = true;
                i += 1;
                continue;
            }
            if b[i] == b'\'' {
                let is_lifetime = lang == Language::Rust
                    && i + 1 < len
                    && (b[i + 1].is_ascii_alphabetic() || b[i + 1] == b'_')
                    && !(i + 2 < len && b[i + 2] == b'\'');
                if !is_lifetime {
                    in_single = true;
                }
                i += 1;
                continue;
            }
            if b[i] == b'`' {
                in_backtick = true;
                i += 1;
                continue;
            }
            if i + 1 < len && b[i] == b'/' && b[i + 1] == b'/' {
                break;
            }
            if i + 1 < len && b[i] == b'/' && b[i + 1] == b'*' {
                block_depth = 1;
                i += 2;
                continue;
            }
            if js
                && b[i] == b'/'
                && let Some(end) = js_regex_end(raw, i)
            {
                i = end;
                continue;
            }
            if b[i] == b'{' {
                if let Some(open) = templates.last_mut() {
                    *open += 1;
                }
                delta += 1;
                saw_open = true;
            } else if b[i] == b'}' {
                if templates.last() == Some(&0) {
                    templates.pop();
                    in_backtick = true;
                } else {
                    if let Some(open) = templates.last_mut() {
                        *open -= 1;
                    }
                    delta -= 1;
                }
            }
            i += 1;
        }

        out.push((delta, saw_open, js && in_backtick));
    }

    out
}

/// Where the JS regex literal whose `/` is at `at` ends, or `None` if that `/` divides or
/// belongs to a JSX tag.
fn js_regex_end(line: &str, at: usize) -> Option<usize> {
    let before = line[..at].trim_end();
    let word = before
        .rsplit(|c: char| !c.is_alphanumeric() && c != '_' && c != '$')
        .next();
    let starts = match before.chars().next_back() {
        _ if matches!(word, Some("return" | "typeof" | "case")) => true,
        Some('<') => false,
        Some('>') => before.ends_with("=>"),
        last => crate::filter::is_regex_preceding_char(last),
    };
    let b = line.as_bytes();
    if !starts || b.get(at + 1) == Some(&b'>') {
        return None;
    }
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

/// Where the parameter list whose `(` is at byte `open` of line `idx` closes: that line,
/// and what follows the `)` on it.
fn params_end<'a>(
    lines: &[&'a str],
    lang: Language,
    idx: usize,
    open: usize,
) -> Option<(usize, &'a str)> {
    let js = matches!(lang, Language::TypeScript | Language::JavaScript);
    let mut depth = 0usize;
    let mut quote = None;
    for (end, line) in lines.iter().enumerate().skip(idx).take(SIGNATURE_MAX_LINES) {
        let b = line.as_bytes();
        let mut i = if end == idx { open } else { 0 };
        // Only a template string goes on over a line end
        quote = quote.filter(|&q| q == b'`');
        while i < b.len() {
            match (quote, b[i]) {
                (_, b'\\') => i += 1,
                (Some(q), c) => {
                    if c == q {
                        quote = None;
                    }
                }
                (None, c @ (b'"' | b'\'' | b'`')) => quote = Some(c),
                (None, b'/') if b.get(i + 1) == Some(&b'/') => break,
                (None, b'/') if js => {
                    if let Some(end) = js_regex_end(line, i) {
                        i = end;
                        continue;
                    }
                }
                (None, b'(') => depth += 1,
                (None, b')') => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some((end, line[i + 1..].trim()));
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
    None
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
fn c_signature_end(lines: &[&str], idx: usize, depth: i32) -> Option<usize> {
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
    let (mut end, rest) = params_end(lines, Language::CLike, idx, open)?;
    let mut text = strip_trailing_line_comment(rest, Language::CLike);
    let mut initializers = false;
    loop {
        let one_line = text.ends_with('}') && text.contains(") {");
        if text.starts_with('{') || text.ends_with('{') || one_line {
            return Some(end);
        }
        if text.contains([';', '=']) || end >= idx + SIGNATURE_MAX_LINES {
            return None;
        }
        // Constructor initializers go on after a comma
        initializers |= text.starts_with(':');
        let goes_on = initializers && text.ends_with(',');
        end += 1;
        while lines.get(end)?.trim().is_empty() {
            end += 1;
        }
        text = strip_trailing_line_comment(lines[end].trim(), Language::CLike);
        if !goes_on && !text.starts_with(['{', ':', ',']) {
            return None;
        }
    }
}

/// Find the 0-based closing line of a block starting at `start_idx` at `base_depth`, whose
/// signature ends at `sig_end`: braces up to there may belong to its parameters.
fn find_block_end(
    lines: &[&str],
    lang: Language,
    brace_info: &[(i32, bool, bool)],
    start_idx: usize,
    sig_end: usize,
    base_depth: i32,
) -> usize {
    let js = matches!(lang, Language::TypeScript | Language::JavaScript);
    let indent = |line: &str| line.len() - line.trim_start().len();
    let mut depth = base_depth;
    let mut opened = false;
    // A JS arrow function whose body starts below its `=>`: that body may be any
    // expression, so braces do not tell where it ends
    let expression = js
        && strip_trailing_line_comment(lines[sig_end].trim(), lang).ends_with("=>")
        && brace_info[start_idx..=sig_end]
            .iter()
            .map(|line| line.0)
            .sum::<i32>()
            == 0;
    for (i, &(delta, saw_open, in_template)) in brace_info.iter().enumerate().skip(start_idx) {
        if saw_open && !expression {
            opened = true;
        }
        depth += delta;
        if !opened && depth < base_depth {
            // Crossed an enclosing closing brace before opening one (e.g. protocol requirement)
            return start_idx;
        }
        // The text of a template string ends nothing
        if i < sig_end || in_template {
            continue;
        }
        if opened && depth <= base_depth {
            return i;
        }
        // A declaration that ends before any `{` (trait method, prototype, unit struct)
        if !opened
            && (!expression || depth == base_depth)
            && strip_trailing_line_comment(lines[i].trim(), lang).ends_with(';')
        {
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
        Language::CLike => classify_c_like(trimmed, depth),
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
    let brace_info = scan_braces(lines, lang);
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
        let (delta, ..) = brace_info[i];

        // Handle Go multi-line `import ( ... )`
        if lang == Language::Go && trimmed == "import (" && depth == 0 {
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

        let mut kind = if depth <= 2 {
            classify_brace_line(trimmed, lang, depth)
        } else {
            DeclKind::None
        };
        let mut sig_end = i;
        if depth <= 2 && matches!(kind, DeclKind::None | DeclKind::Callable) {
            let found = match lang {
                Language::TypeScript | Language::JavaScript => js_signature_end(lines, i, depth)
                    .or_else(|| {
                        let open = lines[i].find('(').filter(|_| kind == DeclKind::Callable)?;
                        let (end, rest) = params_end(lines, lang, i, open)?;
                        // Not a call whose callback holds the body
                        (rest.starts_with(['{', ':']) || rest.starts_with("=>")).then_some(end)
                    }),
                Language::CLike => c_signature_end(lines, i, depth),
                _ => None,
            };
            if let Some(end) = found {
                kind = DeclKind::Callable;
                sig_end = end;
            }
        }

        if kind == DeclKind::Import && depth == 0 {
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
                    let next_delta = brace_info[i].0;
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
                let indent = "  ".repeat(depth.max(0) as usize);
                out.push(format!(
                    "{:>11}| {indent}{}",
                    format!("L{}", i + 1),
                    trimmed
                ));
                depth += delta;
                i += 1;
            }
            DeclKind::Container => {
                let start_idx = find_brace_decorator_start(lines, i, lang);
                let end_idx = find_block_end(lines, lang, &brace_info, i, sig_end, depth);
                let range = if end_idx > start_idx {
                    format!("L{}-{}", start_idx + 1, end_idx + 1)
                } else {
                    format!("L{}", start_idx + 1)
                };
                let indent = "  ".repeat(depth.max(0) as usize);
                out.push(format!(
                    "{range:>11}| {indent}{}",
                    compact_signature(trimmed)
                ));
                depth += delta;
                i += 1;
            }
            DeclKind::Callable => {
                let start_idx = find_brace_decorator_start(lines, i, lang);
                let end_idx = find_block_end(lines, lang, &brace_info, i, sig_end, depth);
                let range = if end_idx > start_idx {
                    format!("L{}-{}", start_idx + 1, end_idx + 1)
                } else {
                    format!("L{}", start_idx + 1)
                };
                let indent = "  ".repeat(depth.max(0) as usize);
                out.push(format!(
                    "{range:>11}| {indent}{}",
                    compact_signature(trimmed)
                ));
                if end_idx > i {
                    // Skip the callable's body
                    for &(d, ..) in &brace_info[i..=end_idx] {
                        depth += d;
                    }
                    i = end_idx + 1;
                } else {
                    depth += delta;
                    i += 1;
                }
            }
            DeclKind::Property => {
                let indent = "  ".repeat(depth.max(0) as usize);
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
fn find_brace_decorator_start(lines: &[&str], decl_idx: usize, lang: Language) -> usize {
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
            paren_depth += brace_reverse_paren_delta(trimmed);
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
        let code_part = strip_trailing_line_comment(trimmed, lang);
        let closes_attr = match lang {
            Language::Rust => code_part.ends_with(']'),
            _ => code_part.ends_with(')'),
        };
        if closes_attr && line_indent >= decl_indent {
            let delta = brace_reverse_paren_delta(code_part);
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
        Language::TypeScript | Language::JavaScript | Language::Swift | Language::CLike => {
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
    let code = strip_trailing_line_comment(trimmed, lang);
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
        Language::TypeScript | Language::JavaScript | Language::Swift | Language::CLike => {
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

fn strip_trailing_line_comment(trimmed: &str, lang: Language) -> &str {
    let bytes = trimmed.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;
    while i < len {
        if (in_single || in_double || in_backtick) && bytes[i] == b'\\' && i + 1 < len {
            i += 2;
            continue;
        }
        if !in_double && !in_backtick && bytes[i] == b'\'' {
            // A Rust lifetime like `'a` opens no character literal, as in scan_braces
            let is_lifetime = lang == Language::Rust
                && !in_single
                && i + 1 < len
                && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
                && !(i + 2 < len && bytes[i + 2] == b'\'');
            if !is_lifetime {
                in_single = !in_single;
            }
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
        if !in_single
            && !in_double
            && !in_backtick
            && i + 1 < len
            && bytes[i] == b'/'
            && bytes[i + 1] == b'/'
        {
            return trimmed[..i].trim_end();
        }
        i += 1;
    }
    trimmed
}

/// Net `(closing - opening)` bracket count on a brace-language line (ignoring `//` comments and strings).
fn brace_reverse_paren_delta(trimmed: &str) -> i32 {
    let bytes = trimmed.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut delta = 0i32;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_backtick = false;

    while i < len {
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
        if in_single || in_double || in_backtick {
            i += 1;
            continue;
        }
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            break;
        }
        match bytes[i] {
            b')' | b']' | b'}' => delta += 1,
            b'(' | b'[' | b'{' => delta -= 1,
            _ => {}
        }
        i += 1;
    }
    delta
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
