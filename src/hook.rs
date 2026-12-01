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
    "git status",
    "git diff",
    "git log",
    "git show",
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

    let parts = split_and_outside_quotes(cmd)?;
    let mut changed = false;
    let mut new_parts = Vec::with_capacity(parts.len());

    for part in parts {
        let s = part.trim();
        let wrapped = should_wrap(s).then(|| format!("trm {s}"));
        let command = wrapped.as_deref().unwrap_or(s);
        match limit_grep(command).or(wrapped) {
            Some(new) => {
                new_parts.push(new);
                changed = true;
            }
            None => new_parts.push(s.to_string()),
        }
    }

    if changed {
        Some(new_parts.join(" && "))
    } else {
        None
    }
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

fn split_and_outside_quotes(cmd: &str) -> Option<Vec<String>> {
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
        } else if matches!(ch, '|' | '>' | '<' | ';') {
            return None;
        } else if ch == '&' && chars.peek() == Some(&'&') {
            chars.next();
            parts.push(std::mem::take(&mut buf));
        } else {
            buf.push(ch);
        }
    }

    if quote.is_some() {
        return None;
    }
    parts.push(buf);
    Some(parts)
}

fn should_wrap(seg: &str) -> bool {
    if seg.is_empty() || seg.starts_with("trm ") {
        return false;
    }
    if seg == "ls" || seg == "find" {
        return true;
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
    if seg.starts_with("git diff")
        && [
            "--stat",
            "--name-only",
            "--numstat",
            "--shortstat",
            "--name-status",
        ]
        .iter()
        .any(|f| seg.contains(f))
    {
        return false;
    }
    if seg.starts_with("git status")
        && [" -s", "--short", "--porcelain"]
            .iter()
            .any(|f| seg.contains(f))
    {
        return false;
    }
    if seg.starts_with("git log")
        && [
            "--oneline",
            "--stat",
            "--format",
            "--pretty",
            "-p",
            "--patch",
        ]
        .iter()
        .any(|f| seg.contains(f))
    {
        return false;
    }
    if let Some(after_show) = seg.strip_prefix("git show") {
        let rest: Vec<&str> = after_show.split_whitespace().collect();
        if rest.iter().any(|a| {
            matches!(
                *a,
                "-s" | "--no-patch"
                    | "--oneline"
                    | "--stat"
                    | "--shortstat"
                    | "--numstat"
                    | "--name-only"
                    | "--name-status"
            ) || a.starts_with("--format")
                || a.starts_with("--pretty")
                || (!a.starts_with('-') && a.contains(':'))
        }) {
            return false;
        }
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
