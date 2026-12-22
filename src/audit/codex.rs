//! Finds the shell commands in Codex transcripts. Codex runs its tools from small
//! JavaScript programs, and most sessions save a helper to run commands with:
//! `store("r", "async(cmd)=>…tools.exec_command({cmd})…")`, then `eval(load("r"))("ls")`.

use std::collections::HashMap;

use super::scan::{extract_json_string_field, parse_quoted_str};

/// The strings a session saved with `store("name", "…")`, by name.
pub(super) type Saved = HashMap<String, String>;

pub(super) fn extract_codex_cmds(line: &str, saved: &mut Saved) -> Vec<String> {
    let mut out = Vec::new();
    // 1. custom_tool_call with a JS program
    if line.contains("\"custom_tool_call\"")
        && ["exec_command", "store(", "load("]
            .iter()
            .any(|word| line.contains(word))
    {
        if let Some(input) = extract_json_string_field(line, "\"input\"") {
            extract_js_cmds(&input, saved, &mut out);
        }
        return out;
    }
    // 2. function_call with exec_command / shell_command / shell
    if line.contains("\"function_call\"")
        && (line.contains("\"exec_command\"")
            || line.contains("\"shell_command\"")
            || line.contains("\"shell\""))
        && let Some(args_str) = extract_json_string_field(line, "\"arguments\"")
        && let Some(cmd) = extract_json_string_field(&args_str, "\"cmd\"")
            .or_else(|| extract_json_string_field(&args_str, "\"command\""))
    {
        out.push(cmd);
    }
    out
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

/// The commands written out in a program: `cmd:"…"`, and what it gives a saved helper.
/// Reads only these forms, not JavaScript, so anything else is left out.
fn extract_js_cmds(js: &str, saved: &mut Saved, out: &mut Vec<String>) {
    let bytes = js.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        let rest = &bytes[pos..];
        if rest.starts_with(b"cmd:") {
            pos += 4;
            if let Some((cmd, end)) = js_string(js, pos) {
                out.push(cmd);
                pos = end;
            }
        } else if rest.starts_with(b"store(") {
            pos += 6;
            let Some((name, end)) = js_string(js, pos) else {
                continue;
            };
            let Some(value) = after(js, end, ",") else {
                continue;
            };
            pos = value;
            match js_string(js, value) {
                // Part of a longer expression, the string is not what gets saved
                Some((text, end)) if after(js, end, ")").is_some() => {
                    saved.insert(name, text);
                    pos = end;
                }
                _ => _ = saved.remove(&name),
            }
        } else if rest.starts_with(b"eval(") {
            pos += 5;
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
            pos += 1;
        }
    }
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
    fn unfinished_and_unusual_programs_do_not_panic() {
        assert_eq!(cmds("cmd:é cmd:'ls'"), ["ls"]);
        let program = r#"store("r",`async(cmd)=>tools.exec_command({cmd})`);eval(load("r"))(String.raw`é \` b`); eval(load('r'))('ls é')"#;
        assert_eq!(cmds(program), [r"é \` b", "ls é"]);
        for (at, _) in program.char_indices() {
            cmds(&program[..at]);
            cmds(&program[at..]);
        }
        // A long program is read once, not again from every word
        for word in ["store(", "eval(", "cmd:", "eval(load(", "store('a',", "`"] {
            let start = std::time::Instant::now();
            cmds(&word.repeat(50_000));
            assert!(start.elapsed().as_secs() < 5, "{word}");
        }
    }
}
