use std::io::{self, Read};

use crate::config::Config;
use crate::json::{JsonParser, JsonValue, json_string};
use crate::search::is_shortenable_grep;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookTarget {
    Agy,
    Claude,
}

pub fn run(target: HookTarget) -> Result<(), String> {
    let mut input = String::new();
    io::stdin()
        .read_to_string(&mut input)
        .map_err(|e| format!("failed to read hook stdin: {e}"))?;

    if input.trim().is_empty() {
        return Ok(());
    }

    let out = render_hook_output(target, &input);
    if !out.is_empty() {
        crate::output::write_flush(format!("{out}\n").as_bytes())?;
    }
    Ok(())
}

pub(crate) fn render_hook_output(target: HookTarget, input: &str) -> String {
    let Ok(val) = JsonParser::parse(input) else {
        return match target {
            HookTarget::Agy => "{\"decision\":\"allow\"}".to_string(),
            HookTarget::Claude => String::new(),
        };
    };

    match target {
        HookTarget::Claude => {
            // Auto mode runs a rewritten command but refuses the other calls Claude made in
            // the same response, which then cost a turn: there, rewrite only what `trm`
            // shortens a lot
            let auto = val.get("permission_mode").and_then(JsonValue::as_str) == Some("auto");
            // A matcher such as `*` also sends the calls of other tools
            let bash = val
                .get("tool_name")
                .is_none_or(|t| t.as_str() == Some("Bash"));
            let cmd = val
                .get("tool_input")
                .and_then(|v| v.get("command"))
                .and_then(certain_text);
            cmd.filter(|_| bash)
                .and_then(|c| rewrite_parts_with(c, false, claude_functions()))
                .filter(|(_, changed)| !auto || changed.iter().any(|c| shortens_a_lot(c)))
                .and_then(|(rewritten, _)| claude_input_with(input, &rewritten))
                .map(|updated| {
                    format!(
                        "{{\"hookSpecificOutput\":{{\"hookEventName\":\"PreToolUse\",\"updatedInput\":{updated}}}}}"
                    )
                })
                .unwrap_or_default()
        }
        HookTarget::Agy => {
            let call = val.get("toolCall");
            let shell = call
                .and_then(|v| v.get("name"))
                .is_none_or(|name| name.as_str() == Some("run_command"));
            let cmd = call
                .and_then(|v| v.get("args"))
                .and_then(|v| v.get("CommandLine"))
                .and_then(certain_text);
            // Agy prepends a notice whenever a hook overwrites arguments, so change only what
            // is sure to be shortened. It merges these keys into the arguments it has
            match cmd
                .filter(|_| shell)
                .and_then(|c| rewrite_parts_with(c, true, &[]))
                .map(|(r, _)| r)
            {
                Some(rewritten) => format!(
                    "{{\"decision\":\"allow\",\"overwrite\":{{\"CommandLine\":{}}}}}",
                    json_string(&rewritten)
                ),
                None => "{\"decision\":\"allow\"}".to_string(),
            }
        }
    }
}

/// The text of a command, unless part of it was no valid Unicode and is lost.
fn certain_text(command: &JsonValue) -> Option<&str> {
    command.as_str().filter(|text| !text.contains('\u{fffd}'))
}

/// The input Claude Code sent, with another command. It replaces the whole input with the
/// hook's, so the timeout and every other field come back byte for byte.
fn claude_input_with(hook_input: &str, command: &str) -> Option<String> {
    let whole = JsonParser::value_span(hook_input, 0, "tool_input")?;
    let old = JsonParser::value_span(hook_input, whole.start, "command")?;
    Some(format!(
        "{}{}{}",
        &hook_input[whole.start..old.start],
        json_string(command),
        &hook_input[old.end..whole.end]
    ))
}

/// The names Claude Code's shell defines as functions, which run its own tools: `grep` skips
/// ignored files and binaries, and `find` takes other options than the system's. `rg` is one
/// only where none is installed. `trm` cannot run a function, so through it these would
/// search other files, or fail.
pub(crate) fn claude_functions() -> &'static [&'static str] {
    if crate::install::ripgrep_available() {
        &["grep", "find"]
    } else {
        &["grep", "find", "rg"]
    }
}

/// What the hooks make of a command where every name runs the program on `PATH`.
pub fn rewrite_shell_command(cmd: &str) -> Option<String> {
    rewrite_parts_with(cmd, false, &[]).map(|(rewritten, _)| rewritten)
}

/// Whether `trm` shortens this rewritten command enough to be worth a turn in Claude Code's
/// auto mode: builds and tests, and Git diffs and history.
fn shortens_a_lot(command: &str) -> bool {
    let Some(words) = shell_words(command) else {
        return false;
    };
    let [trm, tool, args @ ..] = words.as_slice() else {
        return false;
    };
    if trm != "trm" {
        return false;
    }
    match tool.as_str() {
        // Without `fmt --check`, which prints little
        "cargo" => crate::cargo_cmd::streams(args) && crate::cargo_cmd::filters_here(args),
        "swift" | "swiftc" => crate::swift::filters(tool, args),
        "git" => matches!(
            args.get(crate::git_cmd::chdir_prefix_len(args))
                .map(String::as_str),
            Some("diff" | "show" | "log")
        ),
        _ => false,
    }
}

/// The rewritten command, and each command in it that was changed. `surely` leaves out those
/// `trm` may print as they are. The names in `functions` stay as written: the agent's shell
/// runs something of its own for them.
fn rewrite_parts_with(
    cmd: &str,
    surely: bool,
    functions: &[&str],
) -> Option<(String, Vec<String>)> {
    if cmd.is_empty() || cmd.contains('\n') || cmd.contains('`') || cmd.contains("$(") {
        return None;
    }

    let parts = split_commands(cmd)?;
    // `2>&1` stays only where `trm` keeps the order the tool printed its two streams in
    let merges = |part: &str| matches!(merged_streams(part), (rest, true) if !streams_cargo(rest));
    if parts.iter().any(|(part, _)| merges(part)) {
        return None;
    }
    // A chain, and a full path, are rewritten only on a line of commands known to leave
    // the shell as it was, so a name still runs the tool `trm` runs. Anything else could
    // change that: `PATH`, a function, `eval`, `source` and so on. `functions` are the names
    // that never ran it
    let plain = !cmd.contains("${")
        && !cmd.contains("$[")
        && parts
            .iter()
            .all(|(part, _)| is_plain_step(merged_streams(part).0));
    if !plain && parts.len() > 1 {
        return None;
    }
    let mut changed = Vec::new();
    let mut rewritten = String::with_capacity(cmd.len());

    for (part, separator) in parts {
        // Only the blanks the shell splits on: another space is part of a word. A last
        // `2>&1` stays after the command, as written
        let s = merged_streams(&part).0.trim_matches([' ', '\t']);
        let direct = plain.then(|| by_name(s)).flatten().unwrap_or(s);
        // A full path runs the program itself, whatever functions there are
        let function = s
            .split([' ', '\t'])
            .next()
            .is_some_and(|name| functions.contains(&name));
        let wrapped = (!function && should_wrap(direct, surely)).then(|| format!("trm {direct}"));
        let command = wrapped.as_deref().unwrap_or(s);
        // Where `grep` is the agent's own, `trm grep` also searches the files that one
        // skips, and a limit could cut the real match behind theirs
        let limited = if functions.contains(&"grep") && s.starts_with("trm ") {
            None
        } else {
            limit_grep(command)
        };
        match limited.or(wrapped) {
            // The blanks around the command stay as written
            Some(new) => {
                let start = part.len() - part.trim_start_matches([' ', '\t']).len();
                rewritten.push_str(&part[..start]);
                rewritten.push_str(&new);
                rewritten.push_str(&part[start + s.len()..]);
                changed.push(new);
            }
            None => rewritten.push_str(&part),
        }
        rewritten.push_str(separator);
    }

    (!changed.is_empty()).then_some((rewritten, changed))
}

/// The command before a last `2>&1`, and whether there was one.
fn merged_streams(part: &str) -> (&str, bool) {
    let end = part.trim_end_matches([' ', '\t']);
    match end.strip_suffix("2>&1") {
        Some(rest) if rest.ends_with([' ', '\t']) => (rest, true),
        _ => (part, false),
    }
}

/// Whether this is a cargo command `trm` filters as its output arrives.
fn streams_cargo(command: &str) -> bool {
    let mut words = command.split([' ', '\t']).filter(|w| !w.is_empty());
    let cargo = words.next() == Some("cargo");
    let args: Vec<String> = words.map(str::to_string).collect();
    cargo && crate::cargo_cmd::streams(&args)
}

/// Commands that cannot give another command's name a new meaning: the wrapped tools,
/// builtins that change no names, and common programs, which run in a process of their own.
const PLAIN_COMMANDS: &[&str] = &[
    "cat", "head", "tail", "sed", "rg", "grep", "ls", "find", "git", "cargo", "swift", "swiftc",
    "trm", "cd", "echo", "pwd", "true", "false", "wc", "mkdir", "cp", "mv", "rm", "touch", "chmod",
    "date", "sleep", "make", "npm", "npx", "node", "python", "python3", "pytest", "go",
];

/// Whether this is one of those commands, or nothing, with no grouping, function or
/// background job around it.
fn is_plain_step(part: &str) -> bool {
    let step = part.trim_matches([' ', '\t']);
    let name = step.split([' ', '\t']).next().unwrap_or_default();
    let name = name
        .strip_prefix("/usr/bin/")
        .or_else(|| name.strip_prefix("/bin/"))
        .unwrap_or(name);
    if !(step.is_empty() || PLAIN_COMMANDS.contains(&name)) {
        return false;
    }
    let mut quote = None;
    let mut chars = step.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == '\\' => _ = chars.next(),
            Some(_) => {}
            None if c == '\\' => _ = chars.next(),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if "(){}&".contains(c) => return false,
            None => {}
        }
    }
    true
}

/// `/usr/bin/sed …` as `sed …`, when the `sed` that `trm` would find on `PATH` is that very
/// file. Another one there, such as GNU `sed` from Homebrew, may not read the same flags.
// shortcut: this reads the hook's own `PATH`; pass the full path on to the wrapper if an
// agent's shell is ever found to search another one
fn by_name(seg: &str) -> Option<&str> {
    let named = seg
        .strip_prefix("/usr/bin/")
        .or_else(|| seg.strip_prefix("/bin/"))?;
    let name = named.split([' ', '\t']).next()?;
    let written = &seg[..seg.len() - named.len() + name.len()];
    for dir in std::env::split_paths(&std::env::var_os("PATH")?) {
        // What a relative entry holds depends on where the command runs
        if !dir.is_absolute() {
            return None;
        }
        let found = dir.join(name);
        if crate::sys::is_executable_file(&found) {
            let same = std::fs::canonicalize(found).ok()? == std::fs::canonicalize(written).ok()?;
            return same.then_some(named);
        }
    }
    None
}

/// Pipes and redirects never get this far, so this grep output goes straight to the
/// agent and can be shortened when its flags are known to be safe.
fn limit_grep(cmd: &str) -> Option<String> {
    let args = cmd.strip_prefix("trm grep ")?;
    let chosen = args.split_whitespace().any(|a| {
        matches!(a, "--all" | "--raw" | "--max" | "--max-chars")
            || a.starts_with("--max=")
            || a.starts_with("--max-chars=")
    });
    if chosen || !is_shortenable_grep(args.split_whitespace()) {
        return None;
    }
    let cfg = Config::load();
    Some(format!(
        "trm grep --max {} --max-chars {} {args}",
        cfg.rg_max_total,
        cfg.rg_max_chars.max(20)
    ))
}

/// The commands of a line, each with the `&&` or `;` written after it, or `None` when the
/// line holds a pipe, a redirect, a comment or the `;;` of a `case`.
fn split_commands(cmd: &str) -> Option<Vec<(String, &'static str)>> {
    let mut parts = Vec::new();
    let mut buf = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            buf.push(ch);
            if ch == '\\' && q == '"' {
                if let Some(next) = chars.next() {
                    buf.push(next);
                }
            } else if ch == q {
                quote = None;
            }
        } else if ch == '\\' {
            // An escaped quote must not open a string that would hide a later pipe
            buf.push(ch);
            buf.extend(chars.next());
        } else if ch == '$' && chars.peek() == Some(&'\'') {
            return None; // $'…' has its own escaping rules
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
            buf.push(ch);
        } else if ch == '2' && buf.ends_with([' ', '\t']) && ends_with_merge(chars.clone()) {
            // A last `2>&1`; the caller decides whether the command may keep it
            buf.push_str("2>&1");
            chars.nth(2);
        } else if matches!(ch, '|' | '>' | '<') {
            return None;
        } else if ch == '#'
            && buf
                .chars()
                .next_back()
                .is_none_or(|c| matches!(c, ' ' | '\t'))
        {
            return None; // a comment: a command after it would not run
        } else if ch == '&' && chars.peek() == Some(&'&') {
            chars.next();
            parts.push((std::mem::take(&mut buf), "&&"));
        } else if ch == ';' {
            if matches!(chars.peek(), Some(';' | '&')) {
                return None;
            }
            parts.push((std::mem::take(&mut buf), ";"));
        } else {
            buf.push(ch);
        }
    }

    if quote.is_some() {
        return None;
    }
    parts.push((buf, ""));
    Some(parts)
}

/// Whether `>&1` comes next, and after it only blanks before the command ends.
fn ends_with_merge(mut rest: impl Iterator<Item = char>) -> bool {
    rest.by_ref().take(3).eq(">&1".chars())
        && match rest.find(|c| !matches!(c, ' ' | '\t')) {
            None | Some(';') => true,
            Some('&') => rest.next() == Some('&'),
            Some(_) => false,
        }
}

/// The words the shell passes for this text, or `None` unless each is certain without
/// expanding anything. Quotes, `\` and words joined from both are read as bash and zsh both
/// read them. What the shell would expand or treat specially is not: variables,
/// substitutions, globs, `~`, braces, operators, comments, `!`, and zsh's `=cmd`, `^`, `#`
/// and `''` inside single quotes (`RC_QUOTES`).
pub(crate) fn shell_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut chars = text.chars().peekable();
    loop {
        while chars.next_if(|&c| c == ' ' || c == '\t').is_some() {}
        if chars.peek().is_none() {
            return Some(words);
        }
        let mut word = String::new();
        let mut started = false;
        while let Some(c) = chars.next_if(|&c| c != ' ' && c != '\t') {
            match c {
                '\'' => {
                    loop {
                        match chars.next()? {
                            '\'' => break,
                            c => word.push(c),
                        }
                    }
                    if chars.peek() == Some(&'\'') {
                        return None;
                    }
                }
                '"' => loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            c @ ('$' | '`' | '"' | '\\') => word.push(c),
                            '\n' => return None,
                            c => word.extend(['\\', c]),
                        },
                        '$' | '`' | '!' => return None,
                        c => word.push(c),
                    }
                },
                '\\' => match chars.next()? {
                    '\n' => return None,
                    c => word.push(c),
                },
                '=' if !started => return None,
                '$' | '`' | '*' | '?' | '[' | '#' | '~' | '{' | '}' | '(' | ')' | '<' | '>'
                | '|' | ';' | '&' | '!' | '^' | '\n' => return None,
                c => word.push(c),
            }
            started = true;
        }
        words.push(word);
    }
}

/// Whether `trm` shortens what this command prints, by the test each wrapper applies to its
/// own arguments. What it would only pass on stays as written: that saves nothing, and an
/// alias such as `cat=bat`, which the shell looks up for the first word alone, may know
/// options the system's program does not. With `surely`, what depends on the output, or on
/// the folder and the environment, is left too: the audit asks without it about commands
/// that ran elsewhere.
fn should_wrap(seg: &str, surely: bool) -> bool {
    // Where an argument would need expanding to know what it becomes, the command stays as
    // written
    let Some(words) = shell_words(seg) else {
        return false;
    };
    let [program, args @ ..] = words.as_slice() else {
        return false;
    };
    // A quoted name may still be a function of the shell. `trm` would take its own flags
    // (`--raw`) and not pass them on
    if !seg.starts_with(program.as_str()) || crate::cli::has_trm_flag(args) {
        return false;
    }
    if surely && program == "cargo" && !crate::cargo_cmd::filters_here(args) {
        return false;
    }
    match program.as_str() {
        "git" => crate::git_cmd::shortens(args),
        "cargo" => crate::cargo_cmd::filters(args),
        "swift" => crate::swift::filters(program, args),
        "rg" => crate::search::shortens_rg(args),
        // A native `--max` is grep's own `--max-count`, which is not on this list either
        "grep" => !args.is_empty() && is_shortenable_grep(args.iter().map(String::as_str)),
        "ls" if surely => crate::fs_cmd::shortens_ls(args),
        "ls" => crate::fs_cmd::may_shorten_ls(args),
        "find" => crate::fs_cmd::shortens_find(args),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_raw_commands_and_chains_safely() {
        assert_eq!(
            rewrite_shell_command("ls -l src && cargo test"),
            Some("trm ls -l src && trm cargo test".to_string())
        );
        assert_eq!(
            rewrite_shell_command("ls \"résumé\" && cargo test"),
            Some("trm ls \"résumé\" && trm cargo test".to_string())
        );
        assert_eq!(
            rewrite_shell_command("git show HEAD"),
            Some("trm git show HEAD".to_string())
        );
        assert_eq!(rewrite_shell_command("git show HEAD:src/main.rs"), None);
        assert_eq!(rewrite_shell_command("ls a | trm"), None);
        assert_eq!(
            rewrite_shell_command("rg \"foo|bar\" src/"),
            Some("trm rg \"foo|bar\" src/".to_string())
        );
        assert_eq!(rewrite_shell_command("trm rg foo src/"), None);
    }

    #[test]
    fn leaves_commands_with_words_trm_would_take_for_itself() {
        // `trm` would read these as its own flags, so the tool would not get them
        for cmd in [
            "cargo test --raw --help",
            "cargo build --no-stats",
            "cargo check \"--raw\"",
            "swift build --raw",
            "swiftc --raw main.swift",
            "cargo test '--all'",
            "ls --all",
            "find . --raw",
            "rg foo --all",
            "grep foo --raw a.rs",
            // The shell joins, unescapes or expands these into `--raw`
            "cargo test --r''aw --help",
            "git diff --r\"\"aw",
            "git diff \\--raw",
            "cargo test --r{a,}w",
            "cargo test --ra? --help",
            // A variable could hold `--raw`
            "cargo test $F *.rs",
            "cargo test \"$F\"",
            // With zsh's extended globs, every name but these
            "cargo test ^*.rs",
            // A quoted `--` is not the end of options
            "cargo test \"a -- b\" --raw --help foo*",
            "cargo test 'x -- y' --raw z*.rs",
            "grep \"a -- b\" --max 5 foo f",
            // With a file named `--raw`, these globs are it: a POSIX class, an escaped `]`,
            // zsh's `x#` (no `x` or more) and bash's `nocaseglob`
            "cargo test --r[[:alpha:]]w",
            "cargo test --r[a\\]]w",
            "cargo test --rx#aw",
            "cargo test --RA?",
        ] {
            assert_eq!(rewrite_shell_command(cmd), None, "{cmd}");
        }
        // After `--` every word reaches the tool
        for (cmd, rewritten) in [
            ("cargo test -- --raw", "trm cargo test -- --raw"),
            (
                "cargo clippy --all-targets",
                "trm cargo clippy --all-targets",
            ),
            ("git diff -- --raw", "trm git diff -- --raw"),
            // Only the command with the joined flag stays as written: it fails as it would
            // have, and the chain stops there
            (
                "cargo test --r''aw --help && cargo check",
                "cargo test --r''aw --help && trm cargo check",
            ),
            // Quotes and escapes that cannot hide a flag
            ("cargo test \"a\"b '*'", "trm cargo test \"a\"b '*'"),
        ] {
            assert_eq!(
                rewrite_shell_command(cmd).as_deref(),
                Some(rewritten),
                "{cmd}"
            );
        }
    }

    #[test]
    fn git_is_wrapped_exactly_when_the_wrapper_shortens_it() {
        let cases: &[(&str, bool)] = &[
            ("git log", true),
            ("git log my-pr", false),
            ("git log -p", false),
            ("git log --oneline", false),
            ("git diff --word-diff", false),
            ("git show --color-words", false),
            ("git diff --binary", false),
            ("git log -5", true),
            ("git log -n 20", true),
            ("git log --max-count=3", true),
            ("git log -5 --stat", false),
            ("git log -n 5 HEAD", false),
            ("git log main..HEAD", false),
            ("git log --grep=\"two words\"", false),
            ("git log ''", false),
            ("git log \"\"", false),
            ("git status", true),
            ("git status --branch", true),
            ("git status -uno", true),
            ("git status -s", false),
            ("git status -sb", false),
            ("git status -z", false),
            ("git status --short", false),
            ("git status --porcelain=v2", false),
            ("git status --null", false),
            ("git diff", true),
            ("git diff --cached", true),
            ("git diff --check", false),
            ("git diff --quiet", false),
            ("git diff --exit-code -s", false),
            ("git diff --exit-code", true),
            // Git's own `--raw`, which trm would read as its flag
            ("git diff --raw", false),
            ("git diff --cached --raw", false),
            ("git show --raw", false),
            ("git diff --all", false),
            ("git diff --no-stats", false),
            ("git status --raw", false),
            ("git diff -- --raw", true),
            ("git diff HEAD~1 -- src/a.rs", false),
            ("git diff HEAD -- src/a.rs", true),
            ("git diff -- 'src/a b.rs'", true),
            ("git diff -- \"src/a b.rs\"", true),
            ("git diff -- --stat", true),
            ("git diff my--stat-branch", true),
            ("git diff --stat -- a", false),
            ("git diff --stat", false),
            ("git diff --name-only", false),
            ("git diff --numstat", false),
            // What the shell passes is not what is written
            ("git diff --st\\at", false),
            ("git diff --'stat'", false),
            ("git diff '--stat'", false),
            ("git diff --st*", false),
            ("git diff *", false),
            ("git diff -- *.rs", false),
            ("git diff ~/x", false),
            ("git diff {a,b}", false),
            ("git diff a#b", false),
            ("git diff =cmd", false),
            ("git diff 'unfinished", false),
            ("git diff \"a $B\"", false),
            // Quotes the shell only joins: the same words reach git
            ("git diff a'b'", true),
            ("git show", true),
            ("git show HEAD", true),
            ("git show HEAD:src/main.rs", false),
            ("git show -- a:b", true),
            ("git show --stat", false),
            ("git show -s", false),
            ("git show --format=%H", false),
            ("git show $REV", false),
            ("git branch", false),
            ("git -C dir status", false),
            ("git -C dir diff", true),
            ("git -C dir log", false),
            ("git statusx", false),
        ];
        for &(command, wrapped) in cases {
            let rewritten = rewrite_shell_command(command);
            assert_eq!(
                rewritten.as_deref() == Some(&format!("trm {command}")),
                wrapped,
                "{command}: {rewritten:?}"
            );
            // The wrapper makes the same decision from the same arguments
            if wrapped {
                let args = shell_words(&command[4..]).unwrap();
                assert!(crate::git_cmd::shortens(&args), "{command}");
            }
        }
    }

    #[test]
    fn only_blanks_and_tabs_are_left_out_of_a_command() {
        // A no-break space is part of the word, so it is not the command written
        for command in [
            "git log\u{a0}",
            "git log \u{a0}",
            "git\u{a0}log",
            "git log\u{2003}",
        ] {
            assert_eq!(rewrite_shell_command(command), None, "{command:?}");
        }
        // Other commands of the line keep what they have
        assert_eq!(
            rewrite_shell_command("  ls a\u{a0} &&\tgit status \t").as_deref(),
            Some("  trm ls a\u{a0} &&\ttrm git status \t")
        );
    }

    #[test]
    fn rewrites_a_chain_only_when_every_command_is_plain() {
        for (command, rewritten) in [
            ("cd /r; ls -l a;ls", "cd /r; trm ls -l a;trm ls"),
            (
                "echo ====== ; sed -n 1,5p f; git log;",
                "echo ====== ; sed -n 1,5p f; trm git log;",
            ),
            ("git status -s; cargo test", "git status -s; trm cargo test"),
            ("cargo test 2>&1", "trm cargo test 2>&1"),
            (
                "cd x && cargo clippy --all-targets -- -D warnings 2>&1",
                "cd x && trm cargo clippy --all-targets -- -D warnings 2>&1",
            ),
            (
                "cargo build --release\t2>&1 ; echo done",
                "trm cargo build --release\t2>&1 ; echo done",
            ),
            (
                "cargo check 2>&1&&cargo test 2>&1",
                "trm cargo check 2>&1&&trm cargo test 2>&1",
            ),
            ("echo a#b; ls f1", "echo a#b; trm ls f1"),
            (
                "mkdir -p x && npm ci && cargo test",
                "mkdir -p x && npm ci && trm cargo test",
            ),
            (
                "ls 'a;b' && ls 'f(1)'; true",
                "trm ls 'a;b' && trm ls 'f(1)'; true",
            ),
            ("echo a\\;b; ls F", "echo a\\;b; trm ls F"),
        ] {
            assert_eq!(
                rewrite_shell_command(command).as_deref(),
                Some(rewritten),
                "{command}"
            );
        }
        for command in [
            "ls a; ls b | head",
            "ls a; ls b > out",
            "ls a & ls b; ls c",
            "case x in x) ls a;; esac",
            "echo 'ls a; ls b'",
            "export PATH=/x; ls f",
            "PATH=/x; ls f",
            "unset PATH; ls f",
            "source env.sh; ls f",
            ". ./env.sh; ls f",
            "eval x; ls f",
            "alias ls=x; ls f",
            "hash -p /bin/echo ls; ls f",
            "printf -v PATH x; ls f",
            "ls() { :; }; ls f",
            "ls () ( : ); ls f",
            "function ls { :; }; ls f",
            "if true; then PATH=/x; fi; ls f",
            "for i in 1; do :; ls f; done",
            "{ ls f; }",
            "echo ${v:-a}; ls f",
            "echo $[PATH=1]; ls f",
            "echo hi # note; ls f",
            "cargo fmt --check 2>&1",
            "cargo run 2>&1",
            "ls f 2>&1",
            "cargo test 2>&1 | tail -30",
            "cargo test 2>&1 > out",
            "cargo test 2>&1 &",
            "cargo test 2>&1 2>&1",
            "cargo test 2>&1x",
            "cargo test 2>/dev/null",
            "cargo test 1>&2",
            "cargo test >&2",
            "/usr/bin/cargo test 2>&1",
            "ls f 2>&1; cargo test 2>&1",
            "ls f # note",
            "true;# ls f",
            "true && export PATH=/x && ls f",
            "export A=1 && cargo test",
            "source env.sh && cargo test",
            "echo ${v:-a&&ls b}",
            "ls a & ls b && ls",
            "./build.sh && cargo test",
        ] {
            assert_eq!(rewrite_shell_command(command), None, "{command}");
        }
    }

    #[test]
    fn reads_only_literal_words() {
        let words = |list: &[&str]| Some(list.iter().map(|w| w.to_string()).collect::<Vec<_>>());
        assert_eq!(shell_words(""), words(&[]));
        assert_eq!(
            shell_words("  a -b\t'c d'  \"e f\" g=h x:y a]b "),
            words(&["a", "-b", "c d", "e f", "g=h", "x:y", "a]b"])
        );
        // Quotes and `\` join into one word, and a quoted `--` is not the end of options
        assert_eq!(
            shell_words("--r''aw \\--raw \"a -- b\" 'a\"b' \"c'd\" \"\" '*'"),
            words(&["--raw", "--raw", "a -- b", "a\"b", "c'd", "", "*"])
        );
        // Inside single quotes nothing is read
        assert_eq!(shell_words("'a$b\\c*'"), words(&["a$b\\c*"]));
        // What the shell expands, or bash and zsh may read differently
        for text in [
            "'a", "\"a", "a\\", "$a", "\"$a\"", "\"`a`\"", "\"!a\"", "\"a\\\"", "*", "a?", "[a]",
            "f#1", "~", "~/x", "{a,b}", "a{,b}", "~user", "a~", "#a", "=a", "^a", "a;b", "a|b",
            "a>b", "a&b", "(a)", "a b'", "'a''b'",
        ] {
            assert_eq!(shell_words(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_long_pattern_is_left_as_written_at_once() {
        // Reading every way 100 stars could spread over a flag took minutes
        let commands = [
            format!("ls {}x", "*".repeat(100)),
            format!("ls {}x", "*".repeat(10_000)),
            format!("ls {}x", "*-".repeat(5_000)),
        ];
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(
                commands
                    .iter()
                    .map(|c| rewrite_shell_command(c))
                    .collect::<Vec<_>>(),
            );
        });
        let rewritten = receive
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("the hook did not answer within two seconds");
        assert_eq!(rewritten, [None, None, None]);
    }

    /// The words bash and zsh pass for each text, as `trm` reads them.
    #[test]
    #[cfg(unix)]
    fn reads_words_as_bash_and_zsh_pass_them() {
        let texts = [
            "a -b 'c d' \"e f\" g=h x:y",
            "--r''aw --r\"\"aw \\--raw '--'raw \"--\"r'a'w",
            "cargo test \"a -- b\" --raw --help",
            "'a\"b' \"c'd\" 'it'\"'\"'s'",
            "\"a\\\"b\" \"a\\\\b\" \"a\\b\" \"a\\$b\" \"a\\`b\" a\\ b a\\\\b",
            "'' \"\" x'' ''x '*' \"?\" \\[a]",
            "a\u{a0}b résumé \"é\" %a @b +c ,d a]b",
            "\"tab\there\" 'a\tb'",
        ];
        for shell in shells() {
            for text in texts {
                let expected = shell_words(text).unwrap_or_else(|| panic!("{text:?}"));
                let out = shell_command(shell, &format!("printf '%s\\0' {text}"))
                    .current_dir(std::env::temp_dir())
                    .output()
                    .unwrap();
                assert!(out.status.success(), "{shell} {text:?}");
                let passed: Vec<String> = String::from_utf8(out.stdout)
                    .unwrap()
                    .split_terminator('\0')
                    .map(String::from)
                    .collect();
                assert_eq!(passed, expected, "{shell} {text:?}");
            }
        }
    }

    /// The shells on this machine that Claude Code may run commands with.
    #[cfg(unix)]
    fn shells() -> Vec<&'static str> {
        ["bash", "zsh"]
            .into_iter()
            .filter(|shell| {
                std::process::Command::new(shell)
                    .args(["-c", "true"])
                    .output()
                    .is_ok_and(|o| o.status.success())
            })
            .collect()
    }

    /// The shell running this text, without the user's startup files.
    #[cfg(unix)]
    fn shell_command(shell: &str, text: &str) -> std::process::Command {
        let mut command = std::process::Command::new(shell);
        command.args([if shell == "zsh" { "-fc" } else { "-c" }, text]);
        command
    }

    /// What the hook promises, checked with the shells that run the commands: a rewritten
    /// command passes each tool, through `trm`, the words the command as written passed it,
    /// and `trm` takes none of them for itself; a command with a word that needs expanding
    /// or that `trm` would take stays as written.
    #[test]
    #[cfg(unix)]
    fn rewrites_pass_the_same_words_in_bash_and_zsh() {
        use std::os::unix::fs::PermissionsExt;
        let rewritten = [
            "ls \"a b\"",
            "git diff \"a b.rs\" 'c d.rs'",
            "git diff 'it'\"'\"'s.rs' résumé.txt a\u{a0}b",
            "cargo test \"a -- b\" c.rs '*'",
            "git diff -- --raw",
            "git -C src diff",
            // Only the listing is rewritten
            "cat a.rs && ls -l",
            "grep -rn \"foo|bar\" src",
            "grep -n \"foo\\|bar\" a.rs",
            "rg 'fn \\w+' src",
            "ls -la src",
            "find src -name a.rs",
            "cargo test -- --raw",
            "cargo build 2>&1",
            "cd src && cargo clippy -- -D warnings",
            "echo a\\;b; ls src",
            "git diff -- \"src/a b.rs\"",
            "git show HEAD",
            "swift build",
            // Only `cargo check` is rewritten: the native `cargo test` keeps its `--raw`
            "cargo test --r''aw --help && cargo check",
        ];
        let stars = format!("ls {}x", "*".repeat(100));
        let as_written = [
            // `trm` would take these flags for itself
            "cargo test --raw --help",
            "cargo test --r''aw --help",
            "cargo test \"a -- b\" --raw --help",
            "cargo check \"--raw\"",
            "cargo test \\--raw",
            "cargo test --r\"\"aw",
            "cargo test '--all'",
            "cargo test --no-stats",
            "swift build --raw",
            "ls --all",
            "grep foo --raw a.rs",
            "grep \"a -- b\" --max 5 foo f",
            "git diff --raw",
            // What these become depends on expanding them
            "cargo test \"a -- b\" --raw --help foo*",
            "cargo test --r[[:alpha:]]w",
            "cargo test --r[a\\]]w",
            "cargo test --rx#aw",
            "cargo test --RA?",
            "cargo test --r{a,}w",
            "ls \"$F\"",
            "git diff $F a.rs",
            "ls ~/x",
            "ls *.rs",
            "git diff src/*.rs",
            "cargo test -- foo*",
            "ls ^a",
            "ls 'a''b'",
            "ls f#1",
            &stars,
        ];
        let dir = std::env::temp_dir().join(format!("trm_hook_contract_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let calls = dir.join("calls");
        // Each program, `trm` too, writes down the words it was given
        for program in [
            "trm", "cat", "head", "tail", "sed", "grep", "rg", "ls", "find", "cargo", "git",
            "swift",
        ] {
            let path = bin.join(program);
            std::fs::write(
                &path,
                "#!/bin/sh\n{ printf '%s\\0' \"${0##*/}\" \"$@\"; printf '\\n'; } >> \"$CALLS\"\n",
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let run = |shell: &str, text: &str| -> Vec<Vec<String>> {
            let _ = std::fs::remove_file(&calls);
            let status = shell_command(shell, text)
                .current_dir(&dir)
                .stdout(std::process::Stdio::null())
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .env("CALLS", &calls)
                .status()
                .unwrap();
            assert!(status.success(), "{shell}: {text}");
            std::fs::read_to_string(&calls)
                .unwrap_or_default()
                .lines()
                .map(|line| line.split_terminator('\0').map(String::from).collect())
                .collect()
        };
        for shell in shells() {
            for command in rewritten {
                let through_trm = rewrite_shell_command(command)
                    .unwrap_or_else(|| panic!("not rewritten: {command}"));
                let mut via_trm = 0;
                let passed: Vec<Vec<String>> = run(shell, &through_trm)
                    .into_iter()
                    .map(|mut call| {
                        if call[0] != "trm" {
                            return call;
                        }
                        via_trm += 1;
                        call.remove(0);
                        // The limits the hook adds to grep are its own
                        if call[0] == "grep" && call.get(1).is_some_and(|w| w == "--max") {
                            call.drain(1..5);
                        }
                        let options = call.iter().take_while(|w| *w != "--");
                        assert!(
                            !crate::cli::has_trm_flag(&call)
                                && !(call[0] == "grep"
                                    && options.clone().any(|w| w.starts_with("--max"))),
                            "{shell}: {command} -> {through_trm}: trm would take from {call:?}"
                        );
                        call
                    })
                    .collect();
                assert!(via_trm > 0, "{shell}: {command} -> {through_trm}");
                assert_eq!(
                    passed,
                    run(shell, command),
                    "{shell}: {command} -> {through_trm}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        for command in as_written {
            assert_eq!(rewrite_shell_command(command), None, "{command}");
        }
    }

    #[test]
    fn limits_grep_only_when_output_reaches_the_agent() {
        for cmd in [
            "grep -rnE \"unwrap|panic\" src \"--include=*.rs\"",
            "trm grep -rn foo .",
        ] {
            let out = rewrite_shell_command(cmd).unwrap();
            assert!(out.starts_with("trm grep --max "), "{out}");
            assert!(out.contains(" --max-chars "), "{out}");
            assert!(out.ends_with(cmd.split_once("grep ").unwrap().1), "{out}");
        }
        for cmd in [
            "grep foo . | wc -l",
            "trm grep foo . > out.txt",
            "grep a\\\"b f | grep c\\\"d",
            "grep $'a\\'b' f | wc -l",
            "trm grep --all foo .",
            "trm grep foo . --raw",
            "trm grep --max 5 foo .",
            "grep -e -- -o f",
            // grep reads these as its own --max-count: the command stays native
            "grep -rn --max 5 foo .",
            "grep foo f --max=5",
            "grep \"--max\" 5 foo f",
            "grep --max-chars 40 foo f",
            "trm grep -o foo f",
            "grep --line-buffered x log",
            "grep -c foo f",
            "tail -f log",
            "tail -n 5 -F log",
            "tail --follow=name log",
        ] {
            assert_eq!(rewrite_shell_command(cmd), None, "{cmd}");
        }
    }

    #[test]
    fn renders_claude_and_agy_hook_contracts() {
        let claude_in = r#"{"tool_input":{"command":"ls -la src/"}}"#;
        let claude_out = render_hook_output(HookTarget::Claude, claude_in);
        assert!(claude_out.contains("updatedInput"));
        assert!(claude_out.contains("trm ls -la src/"));

        let agy_in = r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"git diff"}}}"#;
        let agy_out = render_hook_output(HookTarget::Agy, agy_in);
        assert!(agy_out.contains("\"decision\":\"allow\""));
        assert!(agy_out.contains("\"CommandLine\":\"trm git diff\""));

        let unchanged = r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"echo ok"}}}"#;
        assert_eq!(
            render_hook_output(HookTarget::Agy, unchanged),
            "{\"decision\":\"allow\"}"
        );
    }

    #[test]
    fn agy_hook_skips_zero_savings_passthroughs() {
        let agy = |cmd: &str| {
            let input = format!(
                "{{\"toolCall\":{{\"name\":\"run_command\",\"args\":{{\"CommandLine\":{}}}}}}}",
                json_string(cmd)
            );
            render_hook_output(HookTarget::Agy, &input)
        };
        for passthrough in [
            "cat Cargo.toml",
            "head -20 src/main.rs",
            "tail -20 src/main.rs",
            "sed -n '1,20p' src/main.rs",
            "swiftc a.swift",
            "swift build --show-bin-path",
            "cargo test -- --nocapture",
            "cargo testfoo",
            "rg --json foo",
            "rg -c foo",
            "rg -l foo",
            "rg --files",
            "ls",
            "ls src",
            "ls -t",
            "ls -l a b",
            "find",
            "find . -ls",
            "find . -print",
            "find . -name x -delete",
        ] {
            assert_eq!(
                agy(passthrough),
                "{\"decision\":\"allow\"}",
                "{passthrough}"
            );
        }
        assert_eq!(
            agy("rg foo src/"),
            r#"{"decision":"allow","overwrite":{"CommandLine":"trm rg foo src/"}}"#
        );
        // Unlike Claude Code's shell, this one runs the system's `find`
        assert_eq!(
            agy("find . -name x"),
            r#"{"decision":"allow","overwrite":{"CommandLine":"trm find . -name x"}}"#
        );
        assert!(agy("grep -rn foo .").contains("trm grep --max "));
        assert_eq!(
            agy("git diff"),
            r#"{"decision":"allow","overwrite":{"CommandLine":"trm git diff"}}"#
        );
        assert_eq!(
            agy("cargo test"),
            r#"{"decision":"allow","overwrite":{"CommandLine":"trm cargo test"}}"#
        );
        assert_eq!(
            agy("cat Cargo.toml && cargo test"),
            r#"{"decision":"allow","overwrite":{"CommandLine":"cat Cargo.toml && trm cargo test"}}"#
        );
    }

    #[test]
    fn auto_mode_rewrites_only_commands_trm_shortens_a_lot() {
        let claude = |mode: &str, cmd: &str| {
            let input = format!(
                "{{\"permission_mode\":\"{mode}\",\"tool_input\":{{\"command\":{}}}}}",
                json_string(cmd)
            );
            render_hook_output(HookTarget::Claude, &input)
        };
        for (cmd, in_auto) in [
            ("cargo test", Some("trm cargo test")),
            ("cargo build 2>&1", Some("trm cargo build 2>&1")),
            ("cd src && cargo clippy", Some("cd src && trm cargo clippy")),
            (
                "cat Cargo.toml && cargo check",
                Some("cat Cargo.toml && trm cargo check"),
            ),
            ("swift test", Some("trm swift test")),
            ("swift build", Some("trm swift build")),
            ("git diff", Some("trm git diff")),
            ("git log", Some("trm git log")),
            ("git -C src diff", Some("trm git -C src diff")),
            ("git -C a -C b show", Some("trm git -C a -C b show")),
            ("git show HEAD", Some("trm git show HEAD")),
            // Returned exactly or close to it: not worth the turn other calls would cost
            ("sed -n 1,5p a.rs", None),
            ("cat a.rs", None),
            ("git status", None),
            ("ls -la", None),
            // Neither a build nor a test
            ("cargo fmt --check", None),
            // Only `ls` would change here
            ("trm cargo test && ls -l", None),
            // `trm` would take `--raw` for itself
            ("cargo test --raw --help", None),
            (
                "cargo test --r''aw --help && cargo check",
                Some("cargo test --r''aw --help && trm cargo check"),
            ),
            ("cargo test --r''aw --help", None),
            ("cargo test \"a -- b\" --raw --help foo*", None),
            // The wrapper passes these through whole: nothing to save
            ("cargo test -- --nocapture", None),
            ("cargo test -- --show-output", None),
            ("cargo test -- \"--nocapture\"", None),
            ("cargo test -- '--show-output'", None),
            ("swiftc main.swift", None),
            ("swift build --show-bin-path", None),
            ("swift test \"--list-tests\"", None),
            // Quoted, a pattern is a literal word the test binary reads
            ("cargo test -- 'foo*'", Some("trm cargo test -- 'foo*'")),
            // What these become depends on expanding them, so they stay as written
            ("cargo test -- foo*", None),
            ("swift test --filter Foo.*", None),
            ("cargo build --target-dir ~/out", None),
            ("cargo test $FLAGS", None),
            ("cargo test -- --exact=a*", None),
            ("cargo test -- --no*", None),
            ("cargo test \"a $B\"", None),
            ("echo cargo test", None),
        ] {
            let out = claude("auto", cmd);
            match in_auto {
                Some(rewritten) => assert_eq!(
                    out,
                    format!(
                        "{{\"hookSpecificOutput\":{{\"hookEventName\":\"PreToolUse\",\"updatedInput\":{{\"command\":{}}}}}}}",
                        json_string(rewritten)
                    ),
                    "{cmd}"
                ),
                None => assert_eq!(out, "", "{cmd}"),
            }
            // Other modes rewrite whatever the hook rewrites
            let default = claude("default", cmd);
            assert_eq!(
                default.is_empty(),
                rewrite_shell_command(cmd).is_none(),
                "{cmd}"
            );
        }
        // Each of these is rewritten outside auto mode, so auto mode is what leaves them
        for cmd in [
            "git status",
            "ls -la",
            "ls",
            "rg foo src",
            "cargo fmt --check",
        ] {
            assert!(!claude("plan", cmd).is_empty(), "{cmd}");
        }
    }

    /// Claude Code replaces the whole input with the hook's
    #[test]
    fn claude_gets_every_other_field_back_byte_for_byte() {
        for (before, after) in [
            ("", ""),
            (r#""timeout":600000,"run_in_background":true,"#, ""),
            ("", r#","dangerouslyDisableSandbox":true,"description":"x""#),
            // As written, whatever it is
            (
                r#" "n" : [1.0, 1e3, 12345678901234567890, "\ud800 \u00e9\/"] ,"#,
                r#" , "command2":{"command":"cargo test"} "#,
            ),
        ] {
            for (command, rewritten) in [
                (r#""cargo test""#, r#""trm cargo test""#),
                (
                    r#""\u0063argo test \"a\/b\"""#,
                    r#""trm cargo test \"a/b\"""#,
                ),
            ] {
                let input = |c: &str| format!("{{{before}\"command\":{c}{after}}}");
                assert_eq!(
                    render_hook_output(
                        HookTarget::Claude,
                        &format!(
                            "{{\"tool_name\":\"Bash\",\"tool_input\": {} ,\"cwd\":\"/\"}}",
                            input(command)
                        )
                    ),
                    format!(
                        "{{\"hookSpecificOutput\":{{\"hookEventName\":\"PreToolUse\",\"updatedInput\":{}}}}}",
                        input(rewritten)
                    )
                );
            }
        }
        // What cannot be given back as it was sent stays as it is
        for input in [
            r#"{"tool_input":{"command":"cargo test","command":"cargo test"}}"#,
            r#"{"tool_input":{"command":"cargo test"},"tool_input":{"command":"cargo test"}}"#,
            r#"{"tool_input":{"command":"cargo test '\ud800'"}}"#,
        ] {
            assert_eq!(render_hook_output(HookTarget::Claude, input), "", "{input}");
        }
    }

    #[test]
    fn only_the_shell_tools_are_rewritten() {
        for (tool, rewritten) in [("Bash", true), ("mcp__ssh__run", false), ("Bash2", false)] {
            let input =
                format!(r#"{{"tool_name":"{tool}","tool_input":{{"command":"cargo test"}}}}"#);
            let out = render_hook_output(HookTarget::Claude, &input);
            assert_eq!(!out.is_empty(), rewritten, "{tool}: {out}");
        }
        for (tool, rewritten) in [("run_command", true), ("other", false)] {
            let input = format!(
                r#"{{"toolCall":{{"name":"{tool}","args":{{"CommandLine":"cargo test"}}}}}}"#
            );
            let out = render_hook_output(HookTarget::Agy, &input);
            assert_eq!(out.contains("overwrite"), rewritten, "{tool}: {out}");
        }
    }

    /// A rewrite of what `trm` only passes on saves nothing. It can break a command: an alias
    /// such as `ls=eza` or `cat=bat` no longer applies after `trm`
    #[test]
    fn leaves_what_trm_would_only_pass_on() {
        for command in [
            "cat a.rs",
            "cat -r 1:2 a.rs",
            "cat '~/a.rs'",
            "head -n1 '~/a.rs'",
            "tail -n1 \\~/a.rs",
            "sed -n 1p '~/a.rs'",
            "ls --tree -L 1 src",
            "ls -l --git src",
            "ls -t",
            "ls a b",
            "rg",
            "rg --help",
            "rg -h",
            "rg --version",
            "rg --json foo",
            "rg -c foo",
            "rg -o foo",
            "rg --files",
            "rg -l foo",
            "rg -n",
            // Options only `trm rg` has
            "rg --max 5 foo .",
            "rg --max=5 foo .",
            "rg --max-chars 40 foo",
            "rg --per-file 2 foo",
            "rg --per-file=2 foo",
            "rg --block foo",
            "rg foo --no-block",
            "rg --all foo",
            "find",
            "find . -ls",
            "find . -exec rm x ';'",
            "cargo test -- --nocapture",
            "cargo testfoo",
            "cargo fmt",
            "cargo",
            "swiftc a.swift",
            "swift build --show-bin-path",
            "swift testfoo",
            "\"ls\" -l",
            "g'it' status",
        ] {
            assert_eq!(rewrite_shell_command(command), None, "{command}");
        }
        for command in [
            "ls",
            "ls -la src",
            "ls -1",
            "find . -name x",
            "rg foo",
            "rg -n --hidden -g '*.rs' foo src",
            // These are the pattern, not options
            "rg -e --max src",
            "rg -- --help",
            "cargo test foo",
            "cargo fmt --check",
            "cargo fmt -- --check",
            "swift test",
        ] {
            assert_eq!(
                rewrite_shell_command(command),
                Some(format!("trm {command}")),
                "{command}"
            );
        }
    }

    #[test]
    fn hook_fails_open_on_malformed_or_unexpected_json() {
        for bad in ["{not valid json", "null", "[]", r#"{"toolCall":{}}"#] {
            assert_eq!(
                render_hook_output(HookTarget::Agy, bad),
                "{\"decision\":\"allow\"}",
                "agy hook must fail open for input: {bad}"
            );
            assert_eq!(
                render_hook_output(HookTarget::Claude, bad),
                "",
                "claude hook must fail open for input: {bad}"
            );
        }
    }
}
