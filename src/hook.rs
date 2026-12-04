use std::io::{self, Read};

use crate::cli::{is_follow_flag, is_trm_limit};
use crate::config::Config;
use crate::json::{JsonParser, JsonValue, json_string};
use crate::search::is_shortenable_grep;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookTarget {
    Agy,
    Claude,
}

const PREFIXES: &[&str] = &[
    "cat ",
    "head ",
    "tail ",
    "sed -n ",
    "rg ",
    "grep ",
    "ls ",
    "find ",
    "swift build",
    "swift test",
    "swiftc ",
    "cargo build",
    "cargo test",
    "cargo check",
    "cargo clippy",
];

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
            // Auto mode reviews the command Claude submitted, and can refuse one that a
            // hook then changed: leave it as it is
            if val.get("permission_mode").and_then(JsonValue::as_str) == Some("auto") {
                return String::new();
            }
            let cmd = val
                .get("tool_input")
                .and_then(|v| v.get("command"))
                .and_then(JsonValue::as_str);
            match cmd.and_then(rewrite_shell_command) {
                Some(rewritten) => format!(
                    "{{\"hookSpecificOutput\":{{\"hookEventName\":\"PreToolUse\",\"updatedInput\":{{\"command\":{}}}}}}}",
                    json_string(&rewritten)
                ),
                None => String::new(),
            }
        }
        HookTarget::Agy => {
            let cmd = val
                .get("toolCall")
                .and_then(|v| v.get("args"))
                .and_then(|v| v.get("CommandLine"))
                .and_then(JsonValue::as_str);
            match cmd.and_then(rewrite_shell_command) {
                Some(rewritten) => format!(
                    "{{\"decision\":\"allow\",\"overwrite\":{{\"CommandLine\":{}}}}}",
                    json_string(&rewritten)
                ),
                None => "{\"decision\":\"allow\"}".to_string(),
            }
        }
    }
}

pub fn rewrite_shell_command(cmd: &str) -> Option<String> {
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
    // change that: `PATH`, a function, `eval`, `source` and so on
    let plain = !cmd.contains("${")
        && !cmd.contains("$[")
        && parts
            .iter()
            .all(|(part, _)| is_plain_step(merged_streams(part).0));
    if !plain && parts.len() > 1 {
        return None;
    }
    let mut changed = false;
    let mut rewritten = String::with_capacity(cmd.len());

    for (part, separator) in parts {
        // Only the blanks the shell splits on: another space is part of a word. A last
        // `2>&1` stays after the command, as written
        let s = merged_streams(&part).0.trim_matches([' ', '\t']);
        let direct = plain.then(|| by_name(s)).flatten().unwrap_or(s);
        let wrapped = should_wrap(direct).then(|| format!("trm {direct}"));
        let command = wrapped.as_deref().unwrap_or(s);
        match limit_grep(command).or(wrapped) {
            // The blanks around the command stay as written
            Some(new) => {
                let start = part.len() - part.trim_start_matches([' ', '\t']).len();
                rewritten.push_str(&part[..start]);
                rewritten.push_str(&new);
                rewritten.push_str(&part[start + s.len()..]);
                changed = true;
            }
            None => rewritten.push_str(&part),
        }
        rewritten.push_str(separator);
    }

    changed.then_some(rewritten)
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
    words.next() == Some("cargo")
        && words
            .next()
            .is_some_and(|sub| crate::cargo_cmd::STREAMED.contains(&sub))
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
        if is_program(&found) {
            let same = std::fs::canonicalize(found).ok()? == std::fs::canonicalize(written).ok()?;
            return same.then_some(named);
        }
    }
    None
}

fn is_program(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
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

/// The words the shell passes for this text, or `None` unless that is certain: each is
/// plain (letters, digits and `_ . / : = , @ % + -`, not starting with `=`) or a whole,
/// nonempty quoted word. Escapes, expansions, globs, braces, `~`, `#`, empty and mixed
/// quoting are not read, as bash and zsh may disagree about them.
fn plain_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut rest = text.trim_start_matches([' ', '\t']);
    while !rest.is_empty() {
        let end = match rest.chars().next()? {
            quote @ ('\'' | '"') => {
                let inner = &rest[1..];
                let close = inner.find(quote)?;
                let word = &inner[..close];
                // Inside double quotes these still mean something
                let reads_inside = quote == '"' && word.contains(['$', '`', '\\', '!']);
                if word.is_empty() || reads_inside {
                    return None;
                }
                words.push(word.to_string());
                close + 2
            }
            _ => {
                let end = rest.find([' ', '\t']).unwrap_or(rest.len());
                let word = &rest[..end];
                let plain = |c: char| c.is_ascii_alphanumeric() || "_./:=,@%+-".contains(c);
                if word.starts_with('=') || !word.chars().all(plain) {
                    return None;
                }
                words.push(word.to_string());
                end
            }
        };
        // A quote must end the word
        rest = &rest[end..];
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            return None;
        }
        rest = rest.trim_start_matches([' ', '\t']);
    }
    Some(words)
}

fn should_wrap(seg: &str) -> bool {
    if seg.is_empty() || seg.starts_with("trm ") {
        return false;
    }
    if seg == "ls" || seg == "find" {
        return true;
    }
    // The wrapper says which git forms it shortens
    if let Some(args) = seg.strip_prefix("git ") {
        // Words the shell could read differently are left alone
        return plain_words(args).is_some_and(|args| {
            // `trm` would take its own flags (`--raw`) and not pass them to git
            !crate::cli::has_trm_flag(&args) && crate::git_cmd::shortens(&args)
        });
    }
    if !PREFIXES.iter().any(|p| seg.starts_with(p)) {
        return false;
    }
    // A native `--max` is grep's own `--max-count`; as `trm grep` it would change meaning
    if let Some(args) = seg.strip_prefix("grep ")
        && (!is_shortenable_grep(args.split_whitespace())
            || args
                .split_whitespace()
                .take_while(|a| *a != "--")
                .any(|a| is_trm_limit(a.trim_matches(['"', '\'']))))
    {
        return false;
    }
    if seg.starts_with("tail ") && seg.split_whitespace().any(is_follow_flag) {
        return false;
    }
    if seg.starts_with("find ")
        && [" -delete", " -exec", " -execdir", " -ok"]
            .iter()
            .any(|f| seg.contains(f))
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_raw_commands_and_chains_safely() {
        assert_eq!(
            rewrite_shell_command("cat src/main.rs && cargo test"),
            Some("trm cat src/main.rs && trm cargo test".to_string())
        );
        assert_eq!(
            rewrite_shell_command("cat \"résumé.txt\" && cargo test"),
            Some("trm cat \"résumé.txt\" && trm cargo test".to_string())
        );
        assert_eq!(
            rewrite_shell_command("git show HEAD"),
            Some("trm git show HEAD".to_string())
        );
        assert_eq!(rewrite_shell_command("git show HEAD:src/main.rs"), None);
        assert_eq!(rewrite_shell_command("cat a.txt | trm"), None);
        assert_eq!(
            rewrite_shell_command("rg \"foo|bar\" src/"),
            Some("trm rg \"foo|bar\" src/".to_string())
        );
        assert_eq!(rewrite_shell_command("trm rg foo src/"), None);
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
            ("git diff a'b'", false),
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
                let args = plain_words(&command[4..]).unwrap();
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
            rewrite_shell_command("  cat a\u{a0} &&\tgit status \t").as_deref(),
            Some("  trm cat a\u{a0} &&\ttrm git status \t")
        );
    }

    #[test]
    fn rewrites_a_chain_only_when_every_command_is_plain() {
        for (command, rewritten) in [
            ("cd /r; cat a;ls", "cd /r; trm cat a;trm ls"),
            (
                "echo ====== ; sed -n 1,5p f;",
                "echo ====== ; trm sed -n 1,5p f;",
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
            ("echo a#b; cat f#1", "echo a#b; trm cat f#1"),
            (
                "mkdir -p x && npm ci && cargo test",
                "mkdir -p x && npm ci && trm cargo test",
            ),
            (
                "cat 'a;b' && cat 'f(1)'; true",
                "trm cat 'a;b' && trm cat 'f(1)'; true",
            ),
            ("echo a\\;b; cat $F *.rs", "echo a\\;b; trm cat $F *.rs"),
        ] {
            assert_eq!(
                rewrite_shell_command(command).as_deref(),
                Some(rewritten),
                "{command}"
            );
        }
        for command in [
            "cat a; cat b | head",
            "cat a; cat b > out",
            "cat a & cat b; cat c",
            "case x in x) cat a;; esac",
            "echo 'cat a; cat b'",
            "export PATH=/x; cat f",
            "PATH=/x; cat f",
            "unset PATH; cat f",
            "source env.sh; cat f",
            ". ./env.sh; cat f",
            "eval x; cat f",
            "alias cat=x; cat f",
            "hash -p /bin/echo cat; cat f",
            "printf -v PATH x; cat f",
            "cat() { :; }; cat f",
            "cat () ( : ); cat f",
            "function cat { :; }; cat f",
            "if true; then PATH=/x; fi; cat f",
            "for i in 1; do :; cat f; done",
            "{ cat f; }",
            "echo ${v:-a}; cat f",
            "echo $[PATH=1]; cat f",
            "echo hi # note; cat f",
            "cargo fmt --check 2>&1",
            "cargo run 2>&1",
            "cat f 2>&1",
            "cargo test 2>&1 | tail -30",
            "cargo test 2>&1 > out",
            "cargo test 2>&1 &",
            "cargo test 2>&1 2>&1",
            "cargo test 2>&1x",
            "cargo test 2>/dev/null",
            "cargo test 1>&2",
            "cargo test >&2",
            "/usr/bin/cargo test 2>&1",
            "cat f 2>&1; cargo test 2>&1",
            "cat f # note",
            "true;# cat f",
            "true && export PATH=/x && cat f",
            "export A=1 && cargo test",
            "source env.sh && cargo test",
            "echo ${v:-a&&cat b}",
            "cat a & cat b && ls",
            "./build.sh && cargo test",
        ] {
            assert_eq!(rewrite_shell_command(command), None, "{command}");
        }
    }

    #[test]
    fn reads_only_the_words_it_is_sure_of() {
        let words = |text| plain_words(text);
        assert_eq!(words(""), Some(vec![]));
        assert_eq!(
            words("  a -b\t'c d'  \"e f\" g=h x:y "),
            ["a", "-b", "c d", "e f", "g=h", "x:y"]
                .map(String::from)
                .to_vec()
                .into()
        );
        // A quote of one kind holds the other kind
        assert_eq!(
            words("'a\"b' \"c'd\""),
            Some(vec!["a\"b".into(), "c'd".into()])
        );
        for text in [
            "a\\b", "''", "\"\"", "a'b'", "'a'b", "--'x'", "'a", "\"a", "$a", "\"$a\"", "\"`a`\"",
            "\"!a\"", "\"a\\\"", "*", "a?", "[a]", "{a,b}", "~", "a~", "#a", "a;b", "a|b", "a>b",
            "a&b", "(a)", "=a", "a b'",
        ] {
            assert_eq!(words(text), None, "{text:?}");
        }
        // Inside single quotes nothing is read
        assert_eq!(words("'a$b\\c*'"), Some(vec!["a$b\\c*".into()]));
    }

    #[test]
    fn limits_grep_only_when_output_reaches_the_agent() {
        for cmd in [
            "grep -rnE \"unwrap|panic\" src --include=*.rs",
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
        let claude_in = r#"{"tool_input":{"command":"rg foo src/"}}"#;
        let claude_out = render_hook_output(HookTarget::Claude, claude_in);
        assert!(claude_out.contains("updatedInput"));
        assert!(claude_out.contains("trm rg foo src/"));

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
