use std::path::Path;

use super::ReadCmdKind;

pub(super) fn shell_words(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' && q == '"' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// One command of a line, as the audit reads it.
pub(super) struct Classified {
    pub(super) kind: ReadCmdKind,
    pub(super) cmd: String,
    /// The form of the pipeline it starts, if it is piped into anything
    pub(super) piped: Option<&'static str>,
}

/// Split a shell command line into segments and classify file-reading commands.
/// Distinguishes file reads (`cat foo.rs`, `head -n 50 foo.rs`, `sed -n '1,50p' foo.rs`)
/// from piped filters (`rg foo | head -n 10`), heredoc writes (`cat <<EOF > f`), and edits (`sed -i`).
/// A pipeline counts once, for its first command.
pub(super) fn classify_shell_command(cmd: &str) -> Vec<Classified> {
    if has_case_in_substitution(cmd) {
        return Vec::new();
    }
    let mut results = Vec::new();
    // Split on top-level `&&`, `||`, `;`, `\n` (keeping pipelines intact so we know what's piped!)
    for stmt in split_shell_statements(cmd) {
        let stages = pipe_stages(&stmt);
        let trimmed = stages[0].trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(kind) = classify_single_command(trimmed) {
            let piped = (stages.len() > 1).then(|| {
                if is_trm_kind(kind) {
                    "trm_first"
                } else if stages[1..].iter().any(|stage| starts_with_trm(stage)) {
                    "into_trm"
                } else {
                    "native"
                }
            });
            results.push(Classified {
                kind,
                cmd: trimmed.to_string(),
                piped,
            });
        }
    }
    results
}

fn is_trm_kind(kind: ReadCmdKind) -> bool {
    matches!(
        kind,
        ReadCmdKind::TrmRead
            | ReadCmdKind::TrmRg
            | ReadCmdKind::TrmBuild
            | ReadCmdKind::TrmGit
            | ReadCmdKind::TrmFs
    )
}

/// Whether a pipeline stage runs `trm`, after any `NAME=value` words.
fn starts_with_trm(stage: &str) -> bool {
    stage
        .split_whitespace()
        .find(|word| !word.contains('='))
        .and_then(|word| Path::new(word).file_name())
        .is_some_and(|name| name == "trm" || name == "strm")
}

/// What to call a piped command in the report.
pub(super) fn piped_kind(kind: ReadCmdKind, cmd: &str) -> Option<&'static str> {
    Some(match kind {
        ReadCmdKind::Cat => "cat",
        ReadCmdKind::Head => "head",
        ReadCmdKind::Tail => "tail",
        ReadCmdKind::SedRead => "sed",
        ReadCmdKind::Rg => "rg",
        ReadCmdKind::Grep => "grep",
        ReadCmdKind::Swift => "swift",
        ReadCmdKind::Cargo => "cargo",
        ReadCmdKind::Git => "git",
        ReadCmdKind::Ls => "ls",
        ReadCmdKind::Find => "find",
        ReadCmdKind::Runner(_) => return None,
        trm => explicit_trm_telemetry_cmd(trm, cmd)?,
    })
}

fn classify_single_command(cmd: &str) -> Option<ReadCmdKind> {
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }

    // Skip leading env assignments (`FOO=bar`), `env`, `command`, `time`
    let mut idx = 0;
    while idx < tokens.len() {
        let t = tokens[idx];
        if (t.contains('=') && !t.starts_with('-')) || t == "env" || t == "command" || t == "time" {
            idx += 1;
            continue;
        }
        break;
    }
    if idx >= tokens.len() {
        return None;
    }

    let bin = Path::new(tokens[idx])
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(tokens[idx]);
    let rest = &tokens[idx + 1..];

    match bin {
        "trm" | "strm" => match rest.first().copied() {
            Some("read") | Some("cat") | Some("head") | Some("tail") | Some("sed") => {
                Some(ReadCmdKind::TrmRead)
            }
            Some("rg") | Some("grep") => Some(ReadCmdKind::TrmRg),
            Some("ls") | Some("find") => Some(ReadCmdKind::TrmFs),
            Some("swift") | Some("swiftc") | Some("cargo") => Some(ReadCmdKind::TrmBuild),
            Some("git") => Some(ReadCmdKind::TrmGit),
            _ => None,
        },
        "pytest" => Some(ReadCmdKind::Runner("pytest")),
        "python" | "python3" if rest.starts_with(&["-m", "pytest"]) => {
            Some(ReadCmdKind::Runner("pytest"))
        }
        "go" if rest.starts_with(&["test"]) => Some(ReadCmdKind::Runner("go test")),
        "jest" => Some(ReadCmdKind::Runner("jest")),
        "vitest" => Some(ReadCmdKind::Runner("vitest")),
        "npx" if rest.starts_with(&["jest"]) => Some(ReadCmdKind::Runner("jest")),
        "npx" if rest.starts_with(&["vitest"]) => Some(ReadCmdKind::Runner("vitest")),
        "npm" if rest.starts_with(&["test"]) || rest.starts_with(&["run", "test"]) => {
            Some(ReadCmdKind::Runner("npm test"))
        }
        "phpunit" => Some(ReadCmdKind::Runner("phpunit")),
        "pest" => Some(ReadCmdKind::Runner("pest")),
        "ls" => Some(ReadCmdKind::Ls),
        "find" => {
            // Ignore mutating find invocations (`-delete`, `-exec`, `-execdir`)
            let mutating = rest
                .iter()
                .any(|t| matches!(*t, "-delete" | "-exec" | "-execdir" | "-ok"));
            if mutating {
                None
            } else {
                Some(ReadCmdKind::Find)
            }
        }
        "git" => match rest.first().copied() {
            Some("status") => {
                let already_compact = rest[1..]
                    .iter()
                    .any(|a| *a == "-s" || *a == "--short" || a.starts_with("--porcelain"));
                if already_compact {
                    None
                } else {
                    Some(ReadCmdKind::Git)
                }
            }
            Some("log") => {
                let already_compact = rest[1..].iter().any(|a| {
                    *a == "--oneline" || a.starts_with("--format") || a.starts_with("--pretty")
                });
                if already_compact {
                    None
                } else {
                    Some(ReadCmdKind::Git)
                }
            }
            Some("diff") => {
                let already_compact = rest[1..].iter().any(|a| {
                    matches!(
                        *a,
                        "--stat" | "--shortstat" | "--numstat" | "--name-only" | "--name-status"
                    )
                });
                if already_compact {
                    None
                } else {
                    Some(ReadCmdKind::Git)
                }
            }
            _ => None,
        },
        "swift" => match rest.first().copied() {
            Some("build") | Some("test") => Some(ReadCmdKind::Swift),
            _ => None,
        },
        "swiftc" => Some(ReadCmdKind::Swift),
        "cargo" => match rest.first().copied() {
            Some("build") | Some("test") | Some("check") | Some("clippy") | Some("b")
            | Some("c") => Some(ReadCmdKind::Cargo),
            _ => None,
        },
        "rg" => Some(ReadCmdKind::Rg),
        "grep" | "egrep" | "fgrep" => {
            if !rest.is_empty() {
                Some(ReadCmdKind::Grep)
            } else {
                None
            }
        }
        "cat" => {
            // Ignore heredoc / redirection writes like `cat <<EOF > file`
            if rest
                .iter()
                .any(|t| t.starts_with("<<") || matches!(*t, ">" | ">>" | ">|"))
            {
                return None;
            }
            // Must have at least one non-flag file argument
            if rest.iter().any(|t| !t.starts_with('-')) {
                Some(ReadCmdKind::Cat)
            } else {
                None
            }
        }
        "head" => {
            if has_file_arg_for_head_tail(rest) {
                Some(ReadCmdKind::Head)
            } else {
                None
            }
        }
        "tail" => {
            if has_file_arg_for_head_tail(rest) {
                Some(ReadCmdKind::Tail)
            } else {
                None
            }
        }
        "sed" => {
            // Only count `sed -n ...` file reading (not `sed -i` edits)
            let has_n = rest
                .iter()
                .any(|t| *t == "-n" || *t == "--quiet" || *t == "--silent");
            let has_i = rest.iter().any(|t| t.starts_with("-i"));
            if has_n && !has_i && rest.len() >= 3 {
                Some(ReadCmdKind::SedRead)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn has_file_arg_for_head_tail(rest: &[&str]) -> bool {
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i];
        if t == "-n" || t == "-c" {
            i += 2;
            continue;
        }
        if t.starts_with('-') {
            i += 1;
            continue;
        }
        return true;
    }
    false
}

fn split_shell_statements(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let bytes = cmd.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut nest = Nesting::default();

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            let ch = cmd[i..].chars().next().unwrap();
            cur.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if in_double {
            if b == b'\\' && i + 1 < bytes.len() {
                let ch = cmd[i + 1..].chars().next().unwrap();
                cur.push('\\');
                cur.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            let ch = cmd[i..].chars().next().unwrap();
            cur.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'\'' {
            in_single = true;
            cur.push('\'');
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = true;
            cur.push('"');
            i += 1;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            // An escaped separator is an argument's; a backslash at a line end joins lines
            let next = cmd[i + 1..].chars().next().unwrap();
            if next == '\n' {
                cur.push(' ');
            } else {
                cur.push('\\');
                cur.push(next);
            }
            i += 1 + next.len_utf8();
            continue;
        }
        // A line that ends in a pipe goes on with the next one: the same scanner decides
        if b == b'\n' && ends_in_open_pipe(&cur) {
            cur.push(' ');
            i += 1;
            continue;
        }
        // Inside a substitution nothing separates commands
        if matches!(b, b'(' | b')' | b'`') || !nest.top() {
            nest.feed(b);
            let ch = cmd[i..].chars().next().unwrap();
            cur.push(ch);
            i += ch.len_utf8();
            continue;
        }
        // A comment runs to the end of the line
        if b == b'#' && (cur.is_empty() || cur.ends_with(char::is_whitespace)) {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // A lone `&` runs the command in the background and starts the next one. Not
        // `&&`, `|&`, `>&`, `<&` or `&>`, which are parts of other operators
        if b == b'&' && bytes.get(i + 1) != Some(&b'&') && !part_of_operator(&cur, bytes.get(i + 1))
        {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
            i += 1;
            continue;
        }
        if b == b';' || b == b'\n' {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
            i += 1;
            continue;
        }
        if i + 1 < bytes.len()
            && ((b == b'&' && bytes[i + 1] == b'&') || (b == b'|' && bytes[i + 1] == b'|'))
        {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
            i += 2;
            continue;
        }
        let ch = cmd[i..].chars().next().unwrap();
        cur.push(ch);
        i += ch.len_utf8();
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// Where a scanner is inside `$(…)`, `(…)`, `<(…)`, `>(…)` or backticks. What stands there
/// belongs to the substitution, not to the command line around it.
#[derive(Default)]
struct Nesting {
    depth: usize,
    backtick: bool,
}

impl Nesting {
    fn top(&self) -> bool {
        self.depth == 0 && !self.backtick
    }

    /// Take in an unquoted, unescaped byte.
    fn feed(&mut self, b: u8) {
        match b {
            b'(' => self.depth += 1,
            b')' => self.depth = self.depth.saturating_sub(1),
            b'`' => self.backtick = !self.backtick,
            _ => {}
        }
    }
}

/// Whether a substitution holds an unquoted `case` or `esac`, or a `;;`. The `)` after a
/// case pattern closes the pattern, which the scanners do not tell from the
/// substitution's own, so such a command is left unclassified. That also skips a harmless
/// `$(rg case src)`: leaving an unclear call out beats counting it in the wrong place.
fn has_case_in_substitution(cmd: &str) -> bool {
    let bytes = cmd.as_bytes();
    let (mut in_single, mut in_double) = (false, false);
    let mut nest = Nesting::default();
    let mut word = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single || in_double {
            // Quoted text is never a keyword
            match (in_single, b) {
                (true, b'\'') => in_single = false,
                (false, b'\\') => i += 1,
                (false, b'"') => in_double = false,
                _ => {}
            }
            i += 1;
            continue;
        }
        let keyword = !nest.top() && matches!(word.as_str(), "case" | "esac");
        match b {
            b'\'' | b'"' | b'\\' => {
                word.push('x');
                match b {
                    b'\'' => in_single = true,
                    b'"' => in_double = true,
                    _ => i += 1,
                }
            }
            b'(' | b')' | b'`' | b';' | b'|' | b'&' | b'\n' | b' ' | b'\t' => {
                if keyword {
                    return true;
                }
                word.clear();
                // `;;` ends a case branch
                if b == b';' && bytes.get(i + 1) == Some(&b';') && !nest.top() {
                    return true;
                }
                nest.feed(b);
            }
            _ => word.push(b as char),
        }
        i += 1;
    }
    !nest.top() && matches!(word.as_str(), "case" | "esac")
}

/// Whether the text so far ends right after a `|` or `|&` that pipes. Looked into only
/// when it could be, so a long command is not scanned over and over.
fn ends_in_open_pipe(text: &str) -> bool {
    if !matches!(text.trim_end().as_bytes().last(), Some(b'|' | b'&')) {
        return false;
    }
    let stages = pipe_stages(text);
    stages.len() > 1 && stages[stages.len() - 1].trim().is_empty()
}

/// Whether a `&` after `before` and ahead of `next` belongs to `|&`, `>&`, `<&` or `&>`.
fn part_of_operator(before: &str, next: Option<&u8>) -> bool {
    next == Some(&b'>') || before.ends_with(['>', '<']) || ends_in_open_pipe(before)
}

/// The stages of a pipeline, split at each `|` or `|&` that is not quoted, escaped or part
/// of `>|`.
fn pipe_stages(stmt: &str) -> Vec<&str> {
    let bytes = stmt.as_bytes();
    let (mut in_single, mut in_double) = (false, false);
    let (mut stages, mut start, mut i) = (Vec::new(), 0, 0);
    // Where the last `>` that redirects stood: an escaped or quoted one is text
    let mut redirect_at = usize::MAX;
    let mut nest = Nesting::default();
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            in_single = b != b'\'';
        } else if in_double {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
            } else if b == b'"' {
                in_double = false;
            }
        } else if b == b'\'' {
            in_single = true;
        } else if b == b'"' {
            in_double = true;
        } else if b == b'\\' {
            // The next character is an argument's, whatever it is
            i += 1;
        } else if matches!(b, b'(' | b')' | b'`') {
            nest.feed(b);
        } else if b == b'>' {
            redirect_at = i;
        } else if b == b'|' && nest.top() && redirect_at.wrapping_add(1) != i {
            // `>|` and `2>|` redirect output, they do not pipe it. `|&` is one operator
            stages.push(&stmt[start..i]);
            let end = i + 1 + usize::from(bytes.get(i + 1) == Some(&b'&'));
            start = end;
            i = end;
            continue;
        }
        i += 1;
    }
    stages.push(&stmt[start..]);
    stages
}

pub(super) fn explicit_trm_telemetry_cmd(kind: ReadCmdKind, sub_cmd: &str) -> Option<&'static str> {
    match kind {
        ReadCmdKind::TrmRead => Some("read"),
        ReadCmdKind::TrmRg => Some("rg"),
        ReadCmdKind::TrmFs => Some("fs"),
        ReadCmdKind::TrmGit => Some("git"),
        ReadCmdKind::TrmBuild => {
            fn base(t: &str) -> &str {
                t.rsplit('/').next().unwrap_or(t)
            }
            let mut toks = sub_cmd.split_whitespace();
            let first = toks.next().map(base);
            let exec = if first == Some("trm") {
                toks.next().map(base)
            } else {
                first
            };
            match exec {
                Some("swift" | "swiftc") => Some("swift"),
                _ => Some("cargo"),
            }
        }
        _ => None,
    }
}
