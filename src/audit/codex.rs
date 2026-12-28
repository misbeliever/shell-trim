//! Finds the shell commands in Codex transcripts. Codex runs its tools from small
//! JavaScript programs, and most sessions save a helper to run commands with:
//! `store("r", "async(cmd)=>…tools.exec_command({cmd})…")`, then `eval(load("r"))("ls")`.

use std::collections::HashMap;

use crate::json::{JsonParser, JsonValue};

use super::scan::{Found, extract_json_string_field, parse_quoted_str};

/// The strings a session saved with `store("name", "…")`, by name.
pub(super) type Saved = HashMap<String, String>;

/// Whether a row can hold a command: only then is it worth parsing.
pub(super) fn may_run_commands(line: &str) -> bool {
    let has = |word: &str| line.contains(word);
    has("\"local_shell_call\"")
        || has("\"function_call\"") && (has("exec_command") || has("shell"))
        || has("\"custom_tool_call\"") && (has("exec_command") || has("store(") || has("load("))
}

/// The commands of one row, each with an id that a forked session's copy of it has too.
pub(super) fn extract_codex_cmds(row: &JsonValue, saved: &mut Saved) -> Vec<Found> {
    // Old versions wrote the item without a wrapper
    let item = row.get("payload").unwrap_or(row);
    let text = |key: &str| item.get(key).and_then(JsonValue::as_str);
    let mut cmds = Vec::new();
    match text("type") {
        // A patch can hold a script, which does not run
        Some("custom_tool_call") if text("name") != Some("apply_patch") => {
            extract_js_cmds(text("input").unwrap_or_default(), saved, &mut cmds);
        }
        Some("function_call")
            if matches!(
                text("name"),
                Some("exec_command" | "shell_command" | "shell")
            ) =>
        {
            let args = JsonParser::parse(text("arguments").unwrap_or_default()).ok();
            let cmd = args
                .as_ref()
                .and_then(|args| args.get("cmd").or_else(|| args.get("command")));
            cmds.extend(cmd.and_then(command_text));
        }
        Some("local_shell_call") => {
            let cmd = item.get("action").and_then(|action| action.get("command"));
            cmds.extend(cmd.and_then(command_text));
        }
        _ => {}
    }
    let call = text("call_id").or_else(|| text("id"));
    let found = cmds.into_iter().enumerate().map(|(at, cmd)| {
        // With the command: were an id used twice, two different ones stay two
        (call.map(|call| format!("codex {call} {at} {cmd}")), cmd)
    });
    found.collect()
}

/// A command as a shell line: it is a text, or a list of words such as `["bash","-lc","…"]`.
fn command_text(cmd: &JsonValue) -> Option<String> {
    if let Some(text) = cmd.as_str() {
        return Some(text.to_string());
    }
    let words: Option<Vec<&str>> = cmd.as_array()?.iter().map(JsonValue::as_str).collect();
    match words?.as_slice() {
        [] => None,
        [shell, "-c" | "-lc", script, ..]
            if matches!(shell.rsplit('/').next(), Some("bash" | "zsh" | "sh")) =>
        {
            Some(script.to_string())
        }
        words => {
            let words: Vec<String> = words
                .iter()
                .map(|word| crate::git_cmd::quote_argument(word))
                .collect();
            Some(words.join(" "))
        }
    }
}

/// What one tool call printed, as the agent got it.
#[derive(Clone)]
pub(super) struct Output {
    pub(super) call: String,
    pub(super) ts: Option<u64>,
    pub(super) bytes: usize,
    /// Tokens Codex left out, if it cut the output
    pub(super) hidden: Option<usize>,
}

/// Read in place, without decoding: this is most of a transcript.
pub(super) fn extract_codex_output(line: &str, ts: Option<u64>) -> Option<Output> {
    const CUT: &str = "Warning: truncated output (original token count: ";
    if !line.contains("_call_output\"") {
        return None;
    }
    let start = line.find("\"output\":")?;
    let call = extract_json_string_field(&line[..start], "\"call_id\"")?;
    // Quotes inside a JSON string are escaped, so these are the row's own fields
    let mut at = start + "\"output\":".len();
    if !line[at..].starts_with('"') {
        at = next_text(line, at).unwrap_or(line.len());
    }
    let (mut bytes, mut hidden) = (0, None);
    while at < line.len() {
        let (text, end) = json_string_len(line, at)?;
        bytes += text;
        // Codex starts a text it cut with this line, and counts four bytes as a token
        if let Some(rest) = line[at + 1..].strip_prefix(CUT)
            && let Some((count, _)) = rest.split_once(")\\n")
            && let Ok(count) = count.parse::<usize>()
        {
            *hidden.get_or_insert(0) += count.saturating_sub(text / 4);
        }
        at = next_text(line, end).unwrap_or(line.len());
    }
    Some(Output {
        call,
        ts,
        bytes,
        hidden,
    })
}

/// Where the string of the next `"text":"…"` starts.
fn next_text(line: &str, at: usize) -> Option<usize> {
    let field = "\"text\":\"";
    Some(at + line[at..].find(field)? + field.len() - 1)
}

/// How many bytes the JSON string at `at` stands for, and where the text after it starts.
fn json_string_len(line: &str, at: usize) -> Option<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut pos = at + 1;
    let mut len = 0;
    loop {
        let special = bytes[pos..]
            .iter()
            .position(|b| matches!(b, b'"' | b'\\'))?;
        len += special;
        pos += special;
        if bytes[pos] == b'"' {
            return Some((len, pos + 1));
        }
        if *bytes.get(pos + 1)? != b'u' {
            len += 1;
            pos += 2;
            continue;
        }
        let code = u32::from_str_radix(line.get(pos + 2..pos + 6)?, 16).ok()?;
        len += match code {
            0..0x80 => 1,
            // Half of a pair that stands for four bytes
            0x80..0x800 | 0xd800..0xe000 => 2,
            _ => 3,
        };
        pos += 6;
    }
}

/// Words that a value follows, so a `/` after one opens a pattern.
const BEFORE_VALUE: &[&str] = &[
    "await",
    "case",
    "delete",
    "do",
    "else",
    "in",
    "instanceof",
    "new",
    "of",
    "return",
    "throw",
    "typeof",
    "void",
    "yield",
];

/// The commands written out in a program: `cmd:"…"`, and what it gives a saved helper.
/// Reads only these forms, not all of JavaScript, so anything else is left out.
///
/// A quote or a `/` that nothing closes is no string or pattern but was misread: the scan
/// goes on right after it, so that it does not hide the commands behind it.
fn extract_js_cmds(js: &str, saved: &mut Saved, out: &mut Vec<String>) {
    let bytes = js.as_bytes();
    let is_name = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || !b.is_ascii();
    // The last byte that was code and not blank. A key follows `{` or `,`
    let mut before = b';';
    // Where the last name in the code ends, and the name, unless it is that of a property
    let mut name_end = 0;
    let name = |end: usize| match bytes[..end].iter().rposition(|&b| !is_name(b)) {
        Some(at) if bytes[at] == b'.' => "",
        Some(at) => &js[at + 1..end],
        None => &js[..end],
    };
    // Whether each open `(` holds a condition, and whether the last closed one did: what
    // follows that is a statement, not an operator
    let (mut conditions, mut after_condition) = (Vec::new(), false);
    // Nothing on the line up to here closes a pattern
    let mut no_pattern = 0;
    // For each `${` of a template that is open, how many braces are open in it
    let mut templates: Vec<usize> = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let b = bytes[pos];
        let rest = &bytes[pos..];
        let starts_name = pos == 0 || !is_name(bytes[pos - 1]);
        if b.is_ascii_whitespace() {
            pos += 1;
            continue;
        }
        if rest.starts_with(b"//") {
            pos = line_end(bytes, pos);
            continue;
        }
        if rest.starts_with(b"/*") {
            let end = js[pos + 2..].find("*/");
            pos = end.map_or(bytes.len(), |len| pos + len + 4);
            continue;
        }
        // `/` after a value divides; anywhere else it opens a pattern
        if b == b'/' && pos >= no_pattern {
            let divides = match before {
                b')' => !after_condition,
                b']' | b'}' | b'"' => true,
                b'+' => js[..pos].trim_end().ends_with("++"),
                b'-' => js[..pos].trim_end().ends_with("--"),
                _ => is_name(before) && !BEFORE_VALUE.contains(&name(name_end)),
            };
            if !divides {
                if let Some(end) = pattern_end(bytes, pos) {
                    pos = end;
                    before = b'"';
                    continue;
                }
                no_pattern = line_end(bytes, pos);
            }
        }
        if matches!(before, b'{' | b',')
            && let Some(value) = after_cmd_key(js, pos)
        {
            pos = value;
            before = b':';
            if let Some((cmd, end)) = js_string(js, pos) {
                out.push(cmd);
                pos = end;
                before = b'"';
            }
        } else if matches!(b, b'"' | b'\'') {
            pos = string_end(bytes, pos).unwrap_or(pos + 1);
            before = b'"';
        } else if b == b'`' || b == b'}' && templates.last() == Some(&0) {
            // The text of a template, up to its end or to the next code in it
            if b == b'}' {
                templates.pop();
            }
            before = b'"';
            let Some(end) = template_text_end(bytes, pos + 1) else {
                // Nor does anything close the templates around this one
                templates.clear();
                pos += 1;
                continue;
            };
            pos = end;
            if bytes[..pos].ends_with(b"${") {
                templates.push(0);
                before = b'(';
            }
        } else if starts_name && rest.starts_with(b"store(") {
            pos += 6;
            before = b'(';
            conditions.push(false);
            let Some((name, end)) = js_string(js, pos) else {
                continue;
            };
            let Some(value) = after(js, end, ",") else {
                continue;
            };
            pos = value;
            before = b'(';
            match js_string(js, value) {
                // Part of a longer expression, the string is not what gets saved
                Some((text, end)) if after(js, end, ")").is_some() => {
                    saved.insert(name, text);
                    pos = end;
                }
                _ => _ = saved.remove(&name),
            }
        } else if starts_name && rest.starts_with(b"eval(") {
            pos += 5;
            before = b'(';
            conditions.push(false);
            let Some((name, end)) = loaded_name(js, pos) else {
                continue;
            };
            let Some(argument) = after(js, end, ")").and_then(|end| after(js, end, "(")) else {
                continue;
            };
            pos = argument;
            if !saved.get(&name).is_some_and(|code| runs_its_argument(code)) {
                continue;
            }
            if let Some((cmd, end)) = js_string(js, argument) {
                out.push(cmd);
                pos = end;
            } else if let Some((name, end)) = loaded_name(js, argument) {
                out.extend(saved.get(&name).cloned());
                pos = end;
            }
        } else {
            if let Some(open) = templates.last_mut() {
                match b {
                    b'{' => *open += 1,
                    b'}' => *open -= 1,
                    _ => {}
                }
            }
            match b {
                b'(' => {
                    let word = if is_name(before) { name(name_end) } else { "" };
                    conditions.push(matches!(word, "if" | "for" | "while" | "with"));
                }
                b')' => after_condition = conditions.pop() == Some(true),
                // Outside a string only misread code has one: its quote was escaped there
                b'\\' => pos += 1,
                _ if is_name(b) => name_end = pos + 1,
                _ => {}
            }
            before = b;
            pos += 1;
        }
    }
}

/// Where the value starts of a key `cmd`, `"cmd"` or `'cmd'` at `at`.
fn after_cmd_key(js: &str, at: usize) -> Option<usize> {
    ["cmd", "\"cmd\"", "'cmd'"]
        .iter()
        .find_map(|key| after(js, after(js, at, key)?, ":"))
}

fn line_end(bytes: &[u8], at: usize) -> usize {
    let line = bytes[at..].iter().position(|&b| b == b'\n');
    line.map_or(bytes.len(), |len| at + len)
}

/// Where the text after the string at `at` starts, if its line closes it.
fn string_end(bytes: &[u8], at: usize) -> Option<usize> {
    let mut end = at + 1;
    while end < bytes.len() && bytes[end] != b'\n' {
        if bytes[end] == bytes[at] {
            return Some(end + 1);
        }
        end += 1 + usize::from(bytes[end] == b'\\');
    }
    None
}

/// Where the text after the pattern `/…/` at `at` starts, if its line closes it.
fn pattern_end(bytes: &[u8], at: usize) -> Option<usize> {
    let mut in_class = false;
    let mut end = at + 1;
    while end < bytes.len() && bytes[end] != b'\n' {
        match bytes[end] {
            b'\\' => end += 1,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class => return Some(end + 1),
            _ => {}
        }
        end += 1;
    }
    None
}

/// Where the text of a template ends that starts at `at`: after its last `` ` ``, or after
/// the `${` of the next code in it.
fn template_text_end(bytes: &[u8], at: usize) -> Option<usize> {
    let mut end = at;
    while end < bytes.len() {
        match bytes[end] {
            b'\\' => end += 1,
            b'`' => return Some(end + 1),
            b'$' if bytes.get(end + 1) == Some(&b'{') => return Some(end + 2),
            _ => {}
        }
        end += 1;
    }
    None
}

/// Where the text after `token` starts, if that is what comes next.
fn after(js: &str, at: usize, token: &str) -> Option<usize> {
    let rest = js.get(at..)?.trim_start().strip_prefix(token)?;
    Some(js.len() - rest.len())
}

/// The string written at `at`, and where the text after it starts.
fn js_string(js: &str, at: usize) -> Option<(String, usize)> {
    if let Some(start) = after(js, at, "String.raw`") {
        let bytes = js.as_bytes();
        let mut end = start;
        while *bytes.get(end)? != b'`' {
            end += 1 + usize::from(bytes[end] == b'\\');
        }
        return Some((js[start..end].to_string(), end + 1));
    }
    let start = js.len() - js.get(at..)?.trim_start().len();
    match js.as_bytes().get(start) {
        Some(&quote @ (b'"' | b'\'' | b'`')) => parse_quoted_str(js, start, quote),
        _ => None,
    }
}

/// The name in a `load("name")` at `at`, and where the text after it starts.
fn loaded_name(js: &str, at: usize) -> Option<(String, usize)> {
    let (name, end) = js_string(js, after(js, at, "load(")?)?;
    Some((name, after(js, end, ")")?))
}

/// Whether this is a function that runs its first argument as a shell command, just as it
/// was given: `async(cmd,…)=>…exec_command({cmd,…})` or `c=>…exec_command({cmd:c})`.
fn runs_its_argument(code: &str) -> bool {
    let is_name = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    let head = code.trim_start();
    let head = head.strip_prefix("async").unwrap_or(head).trim_start();
    let head = head.strip_prefix('(').unwrap_or(head).trim_start();
    let first = &head[..head.find(|c| !is_name(c)).unwrap_or(head.len())];
    if first.is_empty() || !code.contains("exec_command") {
        return false;
    }
    code.match_indices("cmd").any(|(at, _)| {
        let before = code[..at].trim_end();
        let next = code[at + 3..].trim_start();
        if !before.ends_with(['{', ',']) {
            return false;
        }
        let given = match next.strip_prefix(':') {
            Some(value) => value.trim_start().strip_prefix(first),
            None => (first == "cmd").then_some(next),
        };
        given.is_some_and(|rest| rest.trim_start().starts_with([',', '}']))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmds(js: &str) -> Vec<String> {
        let mut out = Vec::new();
        extract_js_cmds(js, &mut Saved::new(), &mut out);
        out
    }

    #[test]
    fn only_functions_that_run_their_first_argument_are_helpers() {
        for code in [
            "async(cmd)=>text(await tools.exec_command({cmd}))",
            "async (cmd, p = {}) => { let r = await tools.exec_command({ ...p, cmd, }); }",
            "async(cmd='x',n)=>tools.exec_command({cmd,n})",
            "c=>tools.exec_command({cmd:c,yield_time_ms:9})",
            "async($c)=>tools.exec_command({cmd : $c })",
        ] {
            assert!(runs_its_argument(code), "{code}");
        }
        for code in [
            "",
            "cargo test",
            "async(cmd)=>tools.write_stdin({cmd})",
            "async(id,cmd)=>tools.exec_command({cmd})",
            "async(code)=>tools.exec_command({cmd:codes})",
            "async(code)=>tools.exec_command({cmd:'python3 -c '+code})",
            "async(cmd)=>tools.exec_command({cmd:'cd x; '+cmd})",
            "async({cmd})=>tools.exec_command({cmd})",
            "async()=>tools.exec_command({cmd:'ls'})",
        ] {
            assert!(!runs_its_argument(code), "{code}");
        }
    }

    #[test]
    fn output_is_measured_as_the_text_it_stands_for() {
        let read = |output: &str| {
            let row = format!(
                r#"{{"type":"x_call_output","call_id":"a","output":{output},"metadata":{{}}}}"#
            );
            for (at, _) in row.char_indices() {
                extract_codex_output(&row[..at], None);
            }
            extract_codex_output(&row, None).map(|output| (output.bytes, output.hidden))
        };
        for text in [
            "",
            "plain",
            r#"\"text\":\"no\" \\"#,
            r"\u0007\u00e9\u20ac\ud83d\ude00\n\/é€😀",
        ] {
            let decoded = crate::json::JsonParser::parse(&format!("\"{text}\"")).unwrap();
            let len = decoded.as_str().unwrap().len();
            assert_eq!(read(&format!("\"{text}\"")), Some((len, None)), "{text}");
            let items =
                format!(r#"[{{"type":"i","image_url":"z"}},{{"type":"t","text":"{text}"}}]"#);
            assert_eq!(read(&items), Some((len, None)), "{text}");
        }
        assert_eq!(read("null"), Some((0, None)));
        assert_eq!(read("[]"), Some((0, None)));
        // A count that is not one is no cut
        let warning = "Warning: truncated output (original token count: ";
        assert_eq!(read(&format!("\"{warning}many)\\n\"")), Some((55, None)));
        assert_eq!(read(&format!("\"{warning}20)\\n\"")), Some((53, Some(7))));
    }

    #[test]
    fn a_quote_in_a_pattern_or_a_division_hides_no_command() {
        for code in [
            "return /'/.test(x);",
            "x = typeof /'/;",
            "for (const x of /'/[y](z)) {}",
            "if (a && (b)) /'/.test(x);",
            "while(store('a','b'))/'/.exec(x);",
            // Divisions, some with a quote after them on the line
            "a = b / 2; c = 'd' / 2;",
            "a = (b) / 2; c = 'd / 2';",
            "a = o.return / 2; c = 'd / 2';",
            "a = o.if(b) / 2; c = 'd / 2';",
            "a = b++ / 2; c = 'd / 2';",
            "a = b[0] / 2; c = 'd / 2';",
            // Misread, and closed by nothing before the command
            "a = {} /'/;",
            "a = + / 2;",
            "a = \\'`;",
        ] {
            let js = format!("{code} tools.exec_command({{cmd:\"rg a\"}})");
            assert_eq!(cmds(&js), ["rg a"], "{js}");
        }
        // Not where it is text
        for js in [
            "return /{cmd:'ls'}/;",
            "if (a) /{cmd:'ls'}/.test(b)",
            "(a) / b; '{cmd:\"ls\"}'",
        ] {
            assert!(cmds(js).is_empty(), "{js}");
        }
    }

    #[test]
    fn unfinished_and_unusual_programs_do_not_panic() {
        assert_eq!(cmds("{cmd:é, cmd:'ls'}"), ["ls"]);
        let program = r#"store("r",`async(cmd)=>tools.exec_command({cmd})`);eval(load("r"))(String.raw`é \` b`); eval(load('r'))('ls é')"#;
        assert_eq!(cmds(program), [r"é \` b", "ls é"]);
        for (at, _) in program.char_indices() {
            cmds(&program[..at]);
            cmds(&program[at..]);
        }
        // A long program is read once, not again from every word
        for word in [
            "store(",
            "eval(",
            "cmd:",
            "{cmd:'",
            "eval(load(",
            "store('a',",
            "`",
            "`${",
            "/*",
            "/[",
            "\\",
            "\\\"",
            "\"\\'",
            "+/",
            "return/",
            "if(",
            "`${}",
            "}",
        ] {
            let start = std::time::Instant::now();
            cmds(&word.repeat(50_000));
            assert!(start.elapsed().as_secs() < 20, "{word}");
        }
    }
}
