use super::ReadCmdKind;

/// One command of a line, as the audit reads it.
pub(super) struct Classified {
    pub(super) kind: ReadCmdKind,
    pub(super) cmd: String,
    /// The words the command is given, without its redirects
    pub(super) words: Vec<String>,
    /// The form of the pipeline it starts, if it is piped into anything
    pub(super) piped: Option<&'static str>,
    /// Its output goes into a file, so `trm` would run the real tool and log nothing
    pub(super) saved: bool,
    /// The agent reads none of the output that `trm` could shorten
    pub(super) unread: bool,
    /// `trm` prints for it what the tool prints on its own
    pub(super) same: bool,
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
    let mut results = Vec::new();
    for stages in split_statements(cmd).unwrap_or_default() {
        let text = stages[0].trim();
        let Simple {
            words,
            stdout,
            stderr,
            reads_file,
        } = read_command(text);
        let Some((kind, same)) = classify_words(&words, stdout, reads_file) else {
            continue;
        };
        let piped = (stages.len() > 1).then(|| {
            if is_trm_kind(kind) {
                "trm_first"
            } else if stages[1..].iter().any(|stage| starts_with_trm(stage)) {
                "into_trm"
            } else {
                "native"
            }
        });
        // `trm` shortens a build's messages even if its stdout is thrown away
        let build = matches!(
            kind,
            ReadCmdKind::Cargo | ReadCmdKind::Swift | ReadCmdKind::TrmBuild
        );
        results.push(Classified {
            kind,
            cmd: text.to_string(),
            words,
            piped,
            saved: stdout == Goes::File,
            unread: stdout == Goes::File
                || stdout == Goes::Nowhere && !(build && stderr == Goes::Out),
            same,
        });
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

/// The words from the program on, after any `NAME=value`, `env`, `command` and `time`.
pub(super) fn from_program(words: &[String]) -> &[String] {
    let before = words
        .iter()
        .take_while(|w| is_assignment(w) || matches!(w.as_str(), "env" | "command" | "time"))
        .count();
    &words[before..]
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        let name = name.strip_suffix('+').unwrap_or(name);
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_alphanumeric() || c == '_')
    })
}

/// A program's name, whatever folder it is called from.
pub(super) fn program_name(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

pub(super) fn is_trm(word: &str) -> bool {
    matches!(program_name(word), "trm" | "strm")
}

fn starts_with_trm(stage: &str) -> bool {
    let words = read_command(stage).words;
    from_program(&words)
        .first()
        .is_some_and(|word| is_trm(word))
}

/// What to call a piped command in the report.
pub(super) fn piped_kind(kind: ReadCmdKind, words: &[String]) -> Option<&'static str> {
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
        trm => explicit_trm_telemetry_cmd(trm, words)?,
    })
}

/// Whether `trm` shortens what this tool prints when given these arguments. Each wrapper
/// answers for its own tool, as it does when it runs.
fn shortens(tool: &str, args: &[String]) -> bool {
    match tool {
        "git" => crate::git_cmd::shortens(args),
        "cargo" => crate::cargo_cmd::filters(args),
        "swift" | "swiftc" => crate::swift::filters(tool, args),
        "rg" => crate::search::shortens_rg(args),
        "find" => crate::fs_cmd::shortens_find(args),
        // A pattern can stand for several paths, and only one folder is shortened
        "ls" => {
            !args.iter().any(|arg| arg.contains(['*', '?', '[', '{']))
                && crate::fs_cmd::shortens_ls(args)
        }
        _ => false,
    }
}

/// Whether `trm` with these arguments prints what the tool they name prints on its own.
fn trm_prints_the_same(args: &[String]) -> bool {
    use crate::cli::{Command, ReadMode};
    // These print a part of a file as the real tool does
    if matches!(args[0].as_str(), "cat" | "head" | "tail" | "sed") {
        return true;
    }
    let (tool, run) = match crate::cli::parse(args) {
        Ok(Command::Read(read)) => {
            return matches!(read.mode, ReadMode::Raw)
                && read.range.is_none()
                && read.symbol.is_none()
                && read.head.is_none()
                && read.tail.is_none()
                && read.max_lines.is_none()
                && read.max_chars.is_none();
        }
        Ok(Command::Search(search)) if search.grep => {
            return !crate::search::limits_grep(&search);
        }
        Ok(Command::Search(search)) => return search.raw || !shortens("rg", &search.rg_args),
        // This asks for the whole history
        Ok(Command::Git(run)) if run.all && subcommand_is(&run.args, "log") => return true,
        Ok(Command::Git(run)) => ("git", run),
        Ok(Command::Cargo(run)) => ("cargo", run),
        Ok(Command::Swift(tool, run)) => (tool, run),
        Ok(Command::Ls(run)) => ("ls", run),
        Ok(Command::Find(run)) => ("find", run),
        // The help, or the real tool
        Ok(_) => return true,
        // A shell variable can stand for what `trm` cannot read here
        Err(_) => return false,
    };
    run.raw || !shortens(tool, &run.args)
}

fn subcommand_is(git_args: &[String], name: &str) -> bool {
    let args = crate::cli::git_subcommand_args(git_args);
    args.first().is_some_and(|first| first == name)
}

/// Whether the shell looks one of these names up here, so a function of that name runs.
pub(super) fn runs_by_name(words: &[String], names: &[&str]) -> bool {
    words
        .iter()
        .find(|word| !is_assignment(word) && *word != "time")
        .is_some_and(|word| names.contains(&word.as_str()))
}

/// What a command is, and whether `trm` prints for it what the tool prints on its own.
/// `None` for one that `trm` has nothing to do with.
fn classify_words(words: &[String], stdout: Goes, reads_file: bool) -> Option<(ReadCmdKind, bool)> {
    let [program, args @ ..] = from_program(words) else {
        return None;
    };
    let first = args.first().map(String::as_str);
    let program = program_name(program);
    let is_check = |args: &[String]| {
        matches!(crate::cli::git_subcommand_args(args), [verb, options @ ..]
            if verb == "diff" && crate::git_cmd::is_diff_check(options))
    };
    if is_trm(program) {
        let kind = match first? {
            "read" | "cat" | "head" | "tail" | "sed" => ReadCmdKind::TrmRead,
            "rg" | "grep" => ReadCmdKind::TrmRg,
            "ls" | "find" => ReadCmdKind::TrmFs,
            "swift" | "swiftc" | "cargo" => ReadCmdKind::TrmBuild,
            "git" if is_check(&args[1..]) => ReadCmdKind::GitCheck,
            "git" => ReadCmdKind::TrmGit,
            _ => return None,
        };
        return Some((kind, trm_prints_the_same(args)));
    }
    // `trm` would take its own flags (`--raw`) and not pass them to the tool
    let same = crate::cli::has_trm_flag(args) || !shortens(program, args);
    let starts_with =
        |words: &[&str]| args.len() >= words.len() && args.iter().zip(words).all(|(a, b)| a == b);
    let kind = match program {
        "git" if is_check(args) => ReadCmdKind::GitCheck,
        "git" if !same => ReadCmdKind::Git,
        "cargo" if !same || crate::cargo_cmd::streams(args) => ReadCmdKind::Cargo,
        "swift" if matches!(first, Some("build" | "test")) => ReadCmdKind::Swift,
        "swiftc" => ReadCmdKind::Swift,
        "pytest" => ReadCmdKind::Runner("pytest"),
        "python" | "python3" if starts_with(&["-m", "pytest"]) => ReadCmdKind::Runner("pytest"),
        "go" if first == Some("test") => ReadCmdKind::Runner("go test"),
        "jest" => ReadCmdKind::Runner("jest"),
        "vitest" => ReadCmdKind::Runner("vitest"),
        "npx" if first == Some("jest") => ReadCmdKind::Runner("jest"),
        "npx" if first == Some("vitest") => ReadCmdKind::Runner("vitest"),
        "npm" if first == Some("test") || starts_with(&["run", "test"]) => {
            ReadCmdKind::Runner("npm test")
        }
        "phpunit" => ReadCmdKind::Runner("phpunit"),
        "pest" => ReadCmdKind::Runner("pest"),
        "ls" => ReadCmdKind::Ls,
        // Not one that changes files
        "find"
            if !args
                .iter()
                .any(|a| a == "-delete" || a.starts_with("-exec") || a.starts_with("-ok")) =>
        {
            ReadCmdKind::Find
        }
        "rg" => ReadCmdKind::Rg,
        "grep" | "egrep" | "fgrep" if !args.is_empty() => ReadCmdKind::Grep,
        // With a file to read, and not a copy such as `cat a > b`
        "cat"
            if stdout != Goes::File && (reads_file || args.iter().any(|a| !a.starts_with('-'))) =>
        {
            ReadCmdKind::Cat
        }
        "head" if reads_file || has_file_arg_for_head_tail(args) => ReadCmdKind::Head,
        "tail" if reads_file || has_file_arg_for_head_tail(args) => ReadCmdKind::Tail,
        // Only `sed -n ...` file reading (not `sed -i` edits)
        "sed"
            if args
                .iter()
                .any(|a| matches!(a.as_str(), "-n" | "--quiet" | "--silent"))
                && !args.iter().any(|a| a.starts_with("-i"))
                && args.len() >= 3 =>
        {
            ReadCmdKind::SedRead
        }
        _ => return None,
    };
    Some((kind, same))
}

fn has_file_arg_for_head_tail(rest: &[String]) -> bool {
    let mut args = rest.iter();
    while let Some(arg) = args.next() {
        if arg == "-n" || arg == "-c" {
            args.next();
        } else if !arg.starts_with('-') {
            return true;
        }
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
    let (word, at, quoted) = read_word(bytes, at);
    Some((Heredoc { word, quoted, tabs }, at))
}

/// The word at `at` as bash reads it, where it ends, and whether a part of it was quoted.
/// What bash would expand stays as written, so a blank in `$(…)` does not end the word.
fn read_word(bytes: &[u8], mut at: usize) -> (Vec<u8>, usize, bool) {
    let (mut word, mut quoted, mut quote) = (Vec::new(), false, None);
    while let Some(&b) = bytes.get(at) {
        let in_double = quote == Some(b'"');
        if matches!(b, b'$' | b'`')
            && (in_double || quote.is_none())
            && let Some((end, _)) = nested(bytes, at, in_double)
        {
            word.extend_from_slice(&bytes[at..end]);
            at = end;
            continue;
        }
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
            None if b == b'$' && opens_ansi_quote(bytes, at + 1) => {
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
    (word, at.min(bytes.len()), quoted)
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
    if at == 0 || bytes.get(at) != Some(&b'\'') || bytes[at - 1] != b'$' {
        return false;
    }
    // `\$'…'` is a plain `$`, and `$$'…'` the shell's own number
    let before = &bytes[..at - 1];
    let backslashes = before.iter().rev().take_while(|&&b| b == b'\\').count();
    backslashes % 2 == 0 && before.last() != Some(&b'$')
}

/// The commands of a line, each as the stages of its pipeline. Splits at `&&`, `||`, `;`, `&`
/// and line ends, and at `|` and `|&`, but not where they are quoted, escaped or inside a
/// substitution. `None` if a `case` leaves unclear where a substitution ends: leaving such a
/// call out beats counting it in the wrong place.
fn split_statements(cmd: &str) -> Option<Vec<Vec<String>>> {
    let bytes = cmd.as_bytes();
    let mut statements = Vec::new();
    // The stages before the current one, then that one. Neither starts with blanks
    let (mut stages, mut stage) = (Vec::new(), Vec::new());
    let text = |stage: &mut Vec<u8>| String::from_utf8_lossy(&std::mem::take(stage)).into_owned();
    // Where a `>` or `<` ended: a `|` or `&` right after it belongs to that redirect
    let mut redirect = None;
    // Whether a word would start here: only there does a `#` open a comment
    let mut word_start = true;
    let mut i = 0;
    while i < bytes.len() {
        if let Some((end, clear)) = nested(bytes, i, false) {
            if !clear {
                return None;
            }
            stage.extend_from_slice(&bytes[i..end]);
            word_start = false;
            i = end;
            continue;
        }
        let (b, next) = (bytes[i], bytes.get(i + 1).copied());
        let mut end = i + 1;
        let mut ends_command = false;
        match b {
            // A backslash joins the next line to this one, or takes a character as it is
            b'\\' => {
                end = (i + 2).min(bytes.len());
                if next != Some(b'\n') {
                    stage.extend_from_slice(&bytes[i..end]);
                    word_start = false;
                }
            }
            b'#' if word_start => {
                let line = bytes[i..].iter().position(|&b| b == b'\n');
                end = line.map_or(bytes.len(), |len| i + len);
            }
            // A line that ends in a pipe goes on with the next one
            b'\n' if stage.is_empty() && !stages.is_empty() => {}
            b';' | b'\n' => ends_command = true,
            b'&' | b'|' if next == Some(b) => {
                ends_command = true;
                end += 1;
            }
            // `>|` and `2>|` redirect output, they do not pipe it. `|&` is one operator
            b'|' if redirect != Some(i) => {
                stages.push(text(&mut stage));
                end += usize::from(next == Some(b'&'));
                word_start = true;
            }
            // A lone `&` runs the command in the background and starts the next one. Not
            // `>&`, `<&` or `&>`, which redirect
            b'&' if redirect != Some(i) && next != Some(b'>') => ends_command = true,
            _ => {
                let blank = b.is_ascii_whitespace();
                if !(blank && stage.is_empty()) {
                    stage.push(b);
                }
                word_start = blank || matches!(b, b'<' | b'>');
                if matches!(b, b'<' | b'>') {
                    redirect = Some(end);
                }
            }
        }
        if ends_command {
            if !(stages.is_empty() && stage.is_empty()) {
                stages.push(text(&mut stage));
                statements.push(std::mem::take(&mut stages));
            }
            word_start = true;
        }
        i = end;
    }
    if !(stages.is_empty() && stage.is_empty()) {
        stages.push(text(&mut stage));
        statements.push(stages);
    }
    Some(statements)
}

/// A command without its redirects, and where those send its output.
pub(super) struct Simple {
    /// As the shell passes them, but with everything it would expand left as written
    pub(super) words: Vec<String>,
    pub(super) stdout: Goes,
    pub(super) stderr: Goes,
    /// `< file`
    reads_file: bool,
}

/// Reads the words of one command and its redirects, these in order as the shell does:
/// `2>&1 >f` still shows errors, `>f 2>&1` does not.
pub(super) fn read_command(cmd: &str) -> Simple {
    let bytes = cmd.as_bytes();
    // By descriptor; what stdin and those above stderr are is not known
    let mut fds = [Goes::Out; 10];
    let mut words = Vec::new();
    let mut reads_file = false;
    let mut i = 0;
    loop {
        while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
            i += 1;
        }
        let start = i;
        let mut word = Vec::new();
        // Up to a blank or a redirect. Parentheses, as in `<(a)`, are part of the word
        let operator = loop {
            let (part, end, _) = read_word(bytes, i);
            word.extend(part);
            i = end;
            let rest = &bytes[i..];
            let Some(b) = rest.first().filter(|b| !b.is_ascii_whitespace()) else {
                break None;
            };
            let parenthesis = usize::from(matches!(b, b'<' | b'>'));
            if rest.get(parenthesis) == Some(&b'(')
                && let Some((end, _)) = nested(bytes, i + parenthesis, false)
            {
                word.extend_from_slice(&bytes[i..end]);
                i = end;
                continue;
            }
            // The longest first. A heredoc's end word follows as a file does
            let operator = [
                "&>>", "&>", "<<<", "<<-", "<<", "<>", "<&", "<", ">>", ">|", ">&", ">",
            ]
            .into_iter()
            .find(|operator| rest.starts_with(operator.as_bytes()));
            if operator.is_some() {
                break operator;
            }
            word.push(*b);
            i += 1;
        };
        let written = &bytes[start..i];
        let Some(operator) = operator else {
            if written.is_empty() {
                break;
            }
            words.push(String::from_utf8_lossy(&word).into_owned());
            continue;
        };
        // Digits right before an operator name its descriptor. Before `&>` they are a word
        let mut fd = Some(usize::from(!operator.starts_with('<')));
        if !operator.starts_with('&')
            && !written.is_empty()
            && written.iter().all(u8::is_ascii_digit)
        {
            fd = match written {
                [n] => Some(usize::from(n - b'0')),
                _ => None,
            };
        } else if !written.is_empty() {
            words.push(String::from_utf8_lossy(&word).into_owned());
        }
        i += operator.len();
        while matches!(bytes.get(i), Some(b' ' | b'\t')) {
            i += 1;
        }
        let (target, end, _) = read_word(bytes, i);
        i = end;
        // An empty target: what reads `>(…)` is not known
        if target.is_empty()
            && matches!(bytes.get(i), Some(b'<' | b'>'))
            && bytes.get(i + 1) == Some(&b'(')
            && let Some((end, _)) = nested(bytes, i + 1, false)
        {
            i = end;
        }
        let descriptor = |name: &[u8]| match name {
            [n] if n.is_ascii_digit() => Some(fds[usize::from(n - b'0')]),
            _ => None,
        };
        let copies = operator.ends_with('&');
        let mut both = operator.starts_with('&');
        let goes = if copies && target == b"-" {
            Goes::Nowhere
        } else if copies
            && let Some(goes) = descriptor(target.strip_suffix(b"-").unwrap_or(&target))
        {
            goes
        } else if operator.starts_with('<') && operator != "<>" {
            reads_file |= operator == "<" && !target.is_empty();
            continue;
        } else {
            both |= copies;
            match target.as_slice() {
                b"" => Goes::Out,
                b"/dev/null" => Goes::Nowhere,
                b"/dev/stdout" => fds[1],
                b"/dev/stderr" => fds[2],
                path => match path.strip_prefix(b"/dev/fd/") {
                    Some(name) => descriptor(name).unwrap_or(Goes::Out),
                    None if path.starts_with(b"/dev/") || path.starts_with(b"/proc/") => Goes::Out,
                    None => Goes::File,
                },
            }
        };
        if both {
            (fds[1], fds[2]) = (goes, goes);
        } else if let Some(fd) = fd.filter(|&fd| fd > 0) {
            fds[fd] = goes;
        }
    }
    Simple {
        words,
        stdout: fds[1],
        stderr: fds[2],
        reads_file,
    }
}

/// Where the quotes, `${…}`, parentheses or backticks that open at `start` end, with all that
/// is nested in them: a `$(…)` inside double quotes has quotes of its own. `in_double` tells
/// that `start` is inside double quotes. The end of the command if nothing closes them, or if
/// a `case` in them makes that unclear, which the second value says: the `)` after one of its
/// patterns closes the pattern, not the substitution. `None` where nothing opens.
fn nested(bytes: &[u8], start: usize, in_double: bool) -> Option<(usize, bool)> {
    // What closes each open part. `{` stands for the `}` of a `${…}` inside double quotes,
    // where a `'` is an ordinary character
    let mut open: Vec<u8> = Vec::new();
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        let top = open.last().copied();
        let quoted = matches!(top, Some(b'"' | b'{')) || top.is_none() && in_double;
        let separates = |at: Option<&u8>| at.is_none_or(|b| b" \t\n;&|()`".contains(b));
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
            b'c' | b'e'
                if top == Some(b')')
                    && separates(Some(&bytes[i - 1]))
                    && separates(bytes.get(i + 4))
                    && (bytes[i..].starts_with(b"esac")
                        || bytes[i..].starts_with(b"case") && starts_command(&bytes[..i])) =>
            {
                return Some((bytes.len(), false));
            }
            // `;;` ends a branch
            b';' if top == Some(b')') && bytes.get(i + 1) == Some(&b';') => {
                return Some((bytes.len(), false));
            }
            _ => {}
        }
        i += 1;
        if open.is_empty() {
            // One byte is an ordinary character, which opens nothing
            return (i > start + 1).then_some((i.min(bytes.len()), true));
        }
    }
    Some((bytes.len(), true))
}

/// Whether the word after these bytes can be a keyword such as `case`, and is not only an
/// argument, as in `rg case src`. Yes where that is not certain, as after a `)`. A backtick
/// here is always a closing one, so part of a word.
fn starts_command(before: &[u8]) -> bool {
    const KEYWORDS: &[&[u8]] = &[
        b"if", b"then", b"elif", b"else", b"while", b"until", b"do", b"{", b"!", b"time",
    ];
    let blanks = before.iter().rev().take_while(|b| b" \t".contains(b));
    let before = &before[..before.len() - blanks.count()];
    let word = before.rsplit(|b| b" \t\n;&|()".contains(b)).next();
    word.is_none_or(|word| word.is_empty() || KEYWORDS.contains(&word))
}

/// The telemetry a run of `trm` with these words would leave.
pub(super) fn explicit_trm_telemetry_cmd(
    kind: ReadCmdKind,
    words: &[String],
) -> Option<&'static str> {
    match kind {
        ReadCmdKind::TrmRead => Some("read"),
        ReadCmdKind::TrmRg => Some("rg"),
        ReadCmdKind::TrmFs => Some("fs"),
        ReadCmdKind::TrmGit => Some("git"),
        ReadCmdKind::TrmBuild => match from_program(words).get(1).map(String::as_str) {
            Some("swift" | "swiftc") => Some("swift"),
            _ => Some("cargo"),
        },
        _ => None,
    }
}
