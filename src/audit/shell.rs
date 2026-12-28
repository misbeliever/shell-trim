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
    /// Its output goes into a file, so `trm` would run the real tool and log nothing
    pub(super) saved: bool,
    /// The agent reads none of the output that `trm` could shorten
    pub(super) unread: bool,
}

/// Where a command's output goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Goes {
    /// To the agent, or to a place this scan does not know
    Out,
    File,
    /// `/dev/null`, or closed
    Nowhere,
}

/// Split a shell command line into segments and classify file-reading commands.
/// Distinguishes file reads (`cat foo.rs`, `head -n 50 foo.rs`, `sed -n '1,50p' foo.rs`)
/// from piped filters (`rg foo | head -n 10`), heredoc writes (`cat <<EOF > f`), and edits (`sed -i`).
/// A pipeline counts once, for its first command.
pub(super) fn classify_shell_command(cmd: &str) -> Vec<Classified> {
    // A heredoc's lines are a command's input, not commands
    let cmd = &without_heredoc_bodies(cmd);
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
            let (stdout, stderr) = output_goes(trimmed);
            // `trm` shortens a build's messages even if its stdout is thrown away
            let build = matches!(
                kind,
                ReadCmdKind::Cargo | ReadCmdKind::Swift | ReadCmdKind::TrmBuild
            );
            results.push(Classified {
                kind,
                cmd: trimmed.to_string(),
                piped,
                saved: stdout == Goes::File,
                unread: stdout == Goes::File
                    || stdout == Goes::Nowhere && !(build && stderr == Goes::Out),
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

/// Whether this `trm` call prints what the tool it names would print on its own.
pub(super) fn runs_exact(cmd: &str) -> bool {
    let words = shell_words(cmd);
    let Some(at) = words.iter().position(|word| {
        Path::new(word)
            .file_name()
            .is_some_and(|name| name == "trm" || name == "strm")
    }) else {
        return false;
    };
    let args = &words[at + 1..];
    match args.first().map(String::as_str) {
        Some("cat" | "head" | "tail" | "sed") => true,
        Some("grep") => matches!(
            crate::cli::parse(args),
            Ok(crate::cli::Command::Search(search))
                if search.max_total.is_none() && search.max_chars.is_none()
        ),
        _ => false,
    }
}

/// Whether the shell looks one of these names up here, so a function of that name runs.
pub(super) fn runs_by_name(cmd: &str, names: &[&str]) -> bool {
    shell_words(cmd)
        .iter()
        .find(|word| !word.contains('=') && *word != "time")
        .is_some_and(|word| names.contains(&word.as_str()))
}

/// Whether this `ls` or `trm ls` prints what plain `ls` would: `trm` shortens long listings
/// of one folder, and nothing that goes into a file.
pub(super) fn ls_prints_the_same(cmd: &str) -> bool {
    let words = shell_words(cmd);
    let Some(at) = words.iter().position(|word| {
        Path::new(word)
            .file_name()
            .is_some_and(|name| name == "ls" || name == "find")
    }) else {
        return false;
    };
    if words[at].ends_with("find") {
        return false;
    }
    let mut args = Vec::new();
    let mut rest = words[at + 1..].iter();
    while let Some(word) = rest.next() {
        if word.starts_with("2>") {
            // Where errors go changes nothing; the file may be the next word
            if word.ends_with('>') {
                rest.next();
            }
        } else if word.contains(['>', '*', '?', '[', '{']) {
            // Into a file, or a pattern that stands for several paths
            return true;
        } else if !crate::cli::has_trm_flag(std::slice::from_ref(word)) {
            args.push(word.clone());
        }
    }
    !crate::fs_cmd::shortens_ls(&args)
}

/// The words the command is given: `2>&1`, `> out` and `2>/dev/null` are the shell's.
fn without_redirects(words: &[String]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let sign = word.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&');
        if !sign.starts_with(['>', '<']) {
            kept.push(word.clone());
        } else if sign.trim_start_matches(['>', '<', '|', '&']).is_empty() {
            words.next(); // the file is a word of its own
        }
    }
    kept
}

fn classify_git(words: &[String], wrapped: bool) -> Option<ReadCmdKind> {
    let args = crate::cli::git_subcommand_args(words);
    if let [verb, options @ ..] = args
        && verb == "diff"
        && crate::git_cmd::is_diff_check(options)
    {
        return Some(ReadCmdKind::GitCheck);
    }
    if wrapped {
        return Some(ReadCmdKind::TrmGit);
    }

    // Keep global Git options out of native adoption tracking. They are only
    // skipped above to recognize checks. What `trm` prints as Git does misses nothing: the
    // wrapper says which, as it does for the hook.
    let args = without_redirects(words);
    let shortened = matches!(
        args.first().map(String::as_str),
        Some("status" | "log" | "diff")
    ) && !crate::cli::has_trm_flag(&args)
        && crate::git_cmd::shortens(&args);
    shortened.then_some(ReadCmdKind::Git)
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

    if bin == "git" {
        return classify_git(shell_words(cmd).get(idx + 1..)?, false);
    }
    if matches!(bin, "trm" | "strm") && rest.first() == Some(&"git") {
        return classify_git(shell_words(cmd).get(idx + 2..)?, true);
    }

    match bin {
        "trm" | "strm" => match rest.first().copied() {
            Some("read") | Some("cat") | Some("head") | Some("tail") | Some("sed") => {
                Some(ReadCmdKind::TrmRead)
            }
            Some("rg") | Some("grep") => Some(ReadCmdKind::TrmRg),
            Some("ls") | Some("find") => Some(ReadCmdKind::TrmFs),
            Some("swift") | Some("swiftc") | Some("cargo") => Some(ReadCmdKind::TrmBuild),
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

/// The command without the lines that feed its heredocs. Each `<<WORD` stays, so a
/// `cat <<EOF > f` still reads as a write.
fn without_heredoc_bodies(cmd: &str) -> String {
    let bytes = cmd.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    // The open `(` of the command line, then of each `$(…)` inside double quotes
    let mut code = vec![0usize];
    let mut in_double = false;
    // Braces open in a `${…}` outside quotes, where `<<` is text, and `$[…]`, where it shifts
    let (mut braces, mut brackets) = (0usize, 0usize);
    // The heredocs whose lines have not come yet
    let mut waiting: Vec<Heredoc> = Vec::new();
    // The next `))`, looked for again only once the scan has passed it: looking from every
    // `((` would take quadratic time. A `((` with none after it opens subshells
    let (mut close, mut searched) = (None, false);
    // Parentheses open in a `((…))` or `$((…))`, where a `<<` shifts
    let mut arithmetic = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        let mut end = i + 1;
        let opens = bytes[i..].starts_with(b"$((") || !in_double && bytes[i..].starts_with(b"((");
        if opens && arithmetic == 0 && (!searched || close.is_some_and(|at| at < i)) {
            searched = true;
            close = bytes[i..]
                .windows(2)
                .position(|pair| pair == b"))")
                .map(|at| i + at);
        }
        if arithmetic > 0 {
            match b {
                b'(' => arithmetic += 1,
                b')' => arithmetic -= 1,
                _ => {}
            }
        } else if opens && close.is_some() {
            arithmetic = 2;
            end = i + 2 + usize::from(b == b'$');
        } else if b == b'\\' {
            end += 1;
        } else if in_double {
            if b == b'"' {
                in_double = false;
            } else if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
                code.push(0);
                in_double = false;
                end += 1;
            }
        } else if b == b'\'' {
            let escapes = opens_ansi_quote(bytes, i);
            while end < bytes.len() && bytes[end] != b'\'' {
                end += 1 + usize::from(escapes && bytes[end] == b'\\');
            }
            end += 1;
        } else if b == b'"' {
            in_double = true;
        } else if bytes[i..].starts_with(b"${") {
            braces += 1;
            end = i + 2;
        } else if b == b'}' {
            braces = braces.saturating_sub(1);
        } else if bytes[i..].starts_with(b"$[") {
            brackets += 1;
            end = i + 2;
        } else if b == b'[' && brackets > 0 {
            brackets += 1;
        } else if b == b']' {
            brackets = brackets.saturating_sub(1);
        } else if b == b'#' && (i == 0 || b" \t\n;&|(".contains(&bytes[i - 1])) {
            while end < bytes.len() && bytes[end] != b'\n' {
                end += 1;
            }
        } else if b == b'(' {
            *code.last_mut().unwrap() += 1;
        } else if b == b')' {
            let depth = code.last_mut().unwrap();
            if *depth > 0 {
                *depth -= 1;
            } else if code.len() > 1 {
                code.pop();
                in_double = true;
            }
        } else if bytes[i..].starts_with(b"<<<") {
            end = i + 3;
        } else if braces == 0
            && brackets == 0
            && bytes[i..].starts_with(b"<<")
            && let Some((heredoc, after)) = heredoc_start(bytes, i + 2)
        {
            waiting.push(heredoc);
            end = after;
        } else if b == b'\n' && !waiting.is_empty() {
            out.push(b'\n');
            for heredoc in waiting.drain(..) {
                // With an unquoted end word a last `\` joins the next line to this one
                let mut joined = Vec::new();
                while end < bytes.len() {
                    let line_end = bytes[end..]
                        .iter()
                        .position(|&b| b == b'\n')
                        .map_or(bytes.len(), |at| end + at);
                    let mut line = &bytes[end..line_end];
                    while heredoc.tabs && line.first() == Some(&b'\t') {
                        line = &line[1..];
                    }
                    end = line_end + 1;
                    joined.extend_from_slice(line);
                    let backslashes = line.iter().rev().take_while(|&&b| b == b'\\').count();
                    if !heredoc.quoted && backslashes % 2 == 1 {
                        joined.pop();
                        continue;
                    }
                    if joined == heredoc.word {
                        break;
                    }
                    joined.clear();
                }
            }
            i = end;
            continue;
        }
        let end = end.min(bytes.len());
        out.extend_from_slice(&bytes[i..end]);
        i = end;
    }
    String::from_utf8_lossy(&out).into_owned()
}

struct Heredoc {
    word: Vec<u8>,
    /// Part of the end word was quoted, so the lines are taken as they are
    quoted: bool,
    /// `<<-` allows tabs before the end word
    tabs: bool,
}

/// The heredoc whose `<<` ends at `at`, and where its end word stops. Shifts such as `1<<2`
/// are inside `((…))`, which is skipped before this.
fn heredoc_start(bytes: &[u8], mut at: usize) -> Option<(Heredoc, usize)> {
    let tabs = bytes.get(at) == Some(&b'-');
    at += usize::from(tabs);
    while matches!(bytes.get(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    // Any word, as bash reads it: up to a blank, a line end or `;&|<>()`
    if bytes.get(at).is_none_or(|b| b" \t\n;&|<>()".contains(b)) {
        return None;
    }
    let (mut word, mut quoted, mut quote) = (Vec::new(), false, None);
    while let Some(&b) = bytes.get(at) {
        match quote {
            // `$'…'`, with its escapes decoded
            Some(b'$') if b == b'\'' => quote = None,
            Some(b'$') if b == b'\\' => at = ansi_escape(bytes, at + 1, &mut word),
            Some(b'$') => word.push(b),
            Some(q) if b == q => quote = None,
            // In `"…"` a `\` escapes only these, and a line end goes with it
            Some(b'"')
                if b == b'\\' && bytes.get(at + 1).is_some_and(|n| b"$`\"\\\n".contains(n)) =>
            {
                at += 1;
                word.extend(bytes.get(at).filter(|&&n| n != b'\n'));
            }
            Some(_) => word.push(b),
            None if b == b'\'' || b == b'"' => (quote, quoted) = (Some(b), true),
            None if b == b'$' && bytes.get(at + 1) == Some(&b'\'') => {
                (quote, quoted) = (Some(b'$'), true);
                at += 1;
            }
            // A `\` before a line end joins the lines
            None if b == b'\\' && bytes.get(at + 1) == Some(&b'\n') => at += 1,
            None if b == b'\\' => {
                quoted = true;
                at += 1;
                word.extend(bytes.get(at));
            }
            None if b" \t\n;&|<>()".contains(&b) => break,
            None => word.push(b),
        }
        at += 1;
    }
    Some((Heredoc { word, quoted, tabs }, at))
}

/// Adds to `word` what the `$'…'` escape whose letter is at `at` stands for, as bash
/// decodes it, and returns where the escape ends.
fn ansi_escape(bytes: &[u8], at: usize, word: &mut Vec<u8>) -> usize {
    let Some(&letter) = bytes.get(at) else {
        return at;
    };
    // Up to `max` digits in `radix`, `skip` bytes after the letter: where they end, and
    // their value
    let number = |skip: usize, max: usize, radix: u32| {
        let start = at + skip;
        let digits = bytes[start.min(bytes.len())..]
            .iter()
            .take(max)
            .take_while(|&&b| char::from(b).is_digit(radix))
            .count();
        let text = std::str::from_utf8(&bytes[start..start + digits]).unwrap_or_default();
        (start + digits - 1, u32::from_str_radix(text, radix).ok())
    };
    let (end, code) = match letter {
        b'0'..=b'7' => number(0, 3, 8),
        b'x' => number(1, 2, 16),
        b'u' => number(1, 4, 16),
        b'U' => number(1, 8, 16),
        b'c' => (at + 1, bytes.get(at + 1).map(|&c| u32::from(c & 0x1f))),
        b'a' => (at, Some(7)),
        b'b' => (at, Some(8)),
        b'e' | b'E' => (at, Some(27)),
        b'f' => (at, Some(12)),
        b'n' => (at, Some(10)),
        b'r' => (at, Some(13)),
        b't' => (at, Some(9)),
        b'v' => (at, Some(11)),
        b'\\' | b'\'' | b'"' | b'?' => (at, Some(u32::from(letter))),
        _ => (at, None),
    };
    match (letter, code) {
        (b'u' | b'U', Some(code)) => {
            let c = char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER);
            word.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        }
        // Octal and `\x` give a byte
        (_, Some(code)) => word.push(code as u8),
        // Bash keeps an escape it does not know, and `\x` without digits, as written
        (_, None) => word.extend_from_slice(&[b'\\', letter]),
    }
    end
}

/// Whether the quote at `at` opens `$'…'`, where a backslash escapes the next character.
fn opens_ansi_quote(bytes: &[u8], at: usize) -> bool {
    if at == 0 || bytes[at - 1] != b'$' {
        return false;
    }
    // `\$'…'` is a plain `$`, and `$$'…'` the shell's own number
    let before = &bytes[..at - 1];
    let backslashes = before.iter().rev().take_while(|&&b| b == b'\\').count();
    backslashes % 2 == 0 && before.last() != Some(&b'$')
}

fn split_shell_statements(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let bytes = cmd.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut ansi = false;
    let mut in_double = false;
    let mut nest = Nesting::default();

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if ansi && b == b'\\' && i + 1 < bytes.len() {
                let ch = cmd[i + 1..].chars().next().unwrap();
                cur.push('\\');
                cur.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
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
            ansi = opens_ansi_quote(bytes, i);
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
    let mut ansi = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single || in_double {
            // Quoted text is never a keyword
            match (in_single, b) {
                (true, b'\\') if ansi => i += 1,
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
                    b'\'' => {
                        in_single = true;
                        ansi = opens_ansi_quote(bytes, i);
                    }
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
    let mut ansi = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if ansi && b == b'\\' {
                i += 1;
            }
            in_single = b != b'\'';
        } else if in_double {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
            } else if b == b'"' {
                in_double = false;
            }
        } else if b == b'\'' {
            in_single = true;
            ansi = opens_ansi_quote(bytes, i);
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

/// Where the redirects of one command send its stdout and stderr, taken in order as the
/// shell does: `2>&1 >f` still shows errors, `>f 2>&1` does not.
pub(super) fn output_goes(cmd: &str) -> (Goes, Goes) {
    let bytes = cmd.as_bytes();
    // By descriptor; what stdin and those above stderr are is not known
    let mut fds = [Goes::Out; 10];
    // Where the word before a `>` starts, which may be a descriptor, and the last `&` or `<`
    let (mut word_at, mut operator_at) = (0, usize::MAX);
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(end) = past_nested(bytes, i) {
            i = end;
            continue;
        }
        if b == b'\\' {
            i += 1;
        } else if b == b'>' && bytes.get(i + 1) != Some(&b'(') {
            let before = (operator_at.wrapping_add(1) == i).then(|| bytes[operator_at]);
            let fd = match &bytes[word_at..i] {
                [] => Some(1),
                [n] if n.is_ascii_digit() => Some(usize::from(n - b'0')),
                n if n.iter().all(u8::is_ascii_digit) => None,
                // The end of a word, which `>` cuts off
                _ => Some(1),
            };
            i += 1;
            while matches!(bytes.get(i), Some(b'>' | b'|')) {
                i += 1;
            }
            let copies = bytes.get(i) == Some(&b'&');
            i += usize::from(copies);
            let (target, end) = redirect_target(bytes, i);
            i = end;
            word_at = i;
            let descriptor = |name: &[u8]| match name {
                [n] if n.is_ascii_digit() => Some(fds[usize::from(n - b'0')]),
                _ => None,
            };
            let mut both = before == Some(b'&');
            let goes = if copies && target == b"-" {
                Goes::Nowhere
            } else if copies
                && let Some(goes) = descriptor(target.strip_suffix(b"-").unwrap_or(&target))
            {
                goes
            } else {
                both |= copies;
                match target.as_slice() {
                    b"" => Goes::Out,
                    b"/dev/null" => Goes::Nowhere,
                    b"/dev/stdout" => fds[1],
                    b"/dev/stderr" => fds[2],
                    path => match path.strip_prefix(b"/dev/fd/") {
                        Some(name) => descriptor(name).unwrap_or(Goes::Out),
                        None if path.starts_with(b"/dev/") || path.starts_with(b"/proc/") => {
                            Goes::Out
                        }
                        None => Goes::File,
                    },
                }
            };
            if both {
                (fds[1], fds[2]) = (goes, goes);
            } else if let Some(fd) = fd
                // `<>` opens stdin
                && before != Some(b'<')
            {
                fds[fd] = goes;
            }
            continue;
        } else if b.is_ascii_whitespace() || matches!(b, b'&' | b'<') {
            word_at = i + 1;
            if matches!(b, b'&' | b'<') {
                operator_at = i;
            }
        }
        i += 1;
    }
    (fds[1], fds[2])
}

/// The word a redirect names, without its outer quotes, and where it ends. Empty before
/// anything but a word, such as `>(…)`.
fn redirect_target(bytes: &[u8], mut at: usize) -> (Vec<u8>, usize) {
    while matches!(bytes.get(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    let mut word = Vec::new();
    while let Some(&b) = bytes.get(at) {
        if b" \t\n;&|<>()`".contains(&b) {
            break;
        }
        if let Some(end) = past_nested(bytes, at) {
            word.extend_from_slice(&bytes[at + 1..end.max(at + 2) - 1]);
            at = end;
            continue;
        }
        at += usize::from(b == b'\\');
        word.extend(bytes.get(at));
        at += 1;
    }
    (word, at.min(bytes.len()))
}

/// Where the quotes, `${…}`, brackets or backticks that open at `start` end, with all that
/// is nested in them: a `$(…)` inside double quotes has quotes of its own. The end of the
/// command if nothing closes them, or if a `case` in them makes that unclear.
fn past_nested(bytes: &[u8], start: usize) -> Option<usize> {
    // What closes each open part. `{` stands for the `}` of a `${…}` inside double quotes,
    // where a `'` is an ordinary character
    let mut open: Vec<u8> = Vec::new();
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        let top = open.last().copied();
        let quoted = matches!(top, Some(b'"' | b'{'));
        match b {
            b'\\' if top.is_some() => i += 1,
            b'`' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'`' {
                    i += 1 + usize::from(bytes[i] == b'\\');
                }
            }
            b'\'' if !quoted => {
                let ansi = opens_ansi_quote(bytes, i);
                i += 1;
                while i < bytes.len() && bytes[i] != b'\'' {
                    i += 1 + usize::from(ansi && bytes[i] == b'\\');
                }
            }
            b'"' if top == Some(b'"') => drop(open.pop()),
            b'"' => open.push(b'"'),
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                open.push(if quoted { b'{' } else { b'}' });
                i += 1;
            }
            b'$' if bytes.get(i + 1) == Some(&b'(') => {
                open.push(b')');
                i += 1;
            }
            b'(' if !quoted && top != Some(b'}') => open.push(b')'),
            b')' if top == Some(b')') => drop(open.pop()),
            b'}' if matches!(top, Some(b'{' | b'}')) => drop(open.pop()),
            b'#' if top == Some(b')') && b" \t\n;&|(".contains(&bytes[i - 1]) => {
                while i + 1 < bytes.len() && bytes[i + 1] != b'\n' {
                    i += 1;
                }
            }
            b'c' if top == Some(b')')
                && b" \t\n;&|(".contains(&bytes[i - 1])
                && bytes[i..].starts_with(b"case")
                && bytes.get(i + 4).is_none_or(u8::is_ascii_whitespace) =>
            {
                return Some(bytes.len());
            }
            _ => {}
        }
        i += 1;
        if open.is_empty() {
            // One byte is an ordinary character, which opens nothing
            return (i > start + 1).then_some(i.min(bytes.len()));
        }
    }
    Some(bytes.len())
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
