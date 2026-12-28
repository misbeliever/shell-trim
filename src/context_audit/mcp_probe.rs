use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::json::{JsonParser, JsonValue, json_string};
use crate::telemetry;

use super::{McpServerConfig, McpTransport};

/// How long a server has to start and list all of its tools.
const TIME: Duration = Duration::from_secs(3);

pub(super) struct McpProbeResult {
    pub(super) status: String,
    pub(super) tools_count: Option<usize>,
    pub(super) schema_tokens: Option<usize>,
    pub(super) tools: Vec<(String, usize)>, // (tool_name, tokens)
}

impl McpProbeResult {
    /// No figure, and why.
    pub(super) fn unmeasured(status: String) -> Self {
        Self {
            status,
            tools_count: None,
            schema_tokens: None,
            tools: Vec::new(),
        }
    }
}

/// The command to run for a server, just as its agent would run it, or why that is not known.
fn launch(server: &McpServerConfig, folder: &Path) -> Result<Command, String> {
    // ponytail: stdio-only MCP probe; add HTTP/SSE transport if needed
    let (command, args, env, cwd) = match &server.transport {
        McpTransport::Remote { url } => return Err(format!("remote skipped ({url})")),
        McpTransport::Unread(why) => return Err(format!("skipped: {why}")),
        McpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => (command, args, env, cwd),
    };
    let fill = |text: &String| fill_variables(server, text);
    let skipped = |why: &str| Err(format!("skipped: {why}"));
    let program = fill(command)?;
    // Those of no folder start in your home folder, where the name would mean another file
    let of_a_folder = server.is_project_command() || server.folder.is_some();
    if program.contains('/') && !Path::new(&program).is_absolute() && !of_a_folder {
        return skipped("its command is a relative path");
    }
    let folder = match cwd {
        Some(cwd) => PathBuf::from(fill(cwd)?),
        None => folder.to_path_buf(),
    };
    if !folder.is_absolute() {
        return skipped("its working folder is a relative path");
    }
    let mut cmd = Command::new(program);
    for arg in args {
        cmd.arg(fill(arg)?);
    }
    for (name, value) in env {
        cmd.env(name, fill(value)?);
    }
    cmd.current_dir(folder);
    Ok(cmd)
}

/// The text with each `${NAME}` and `${NAME:-default}` filled in, as Claude Code does. Codex
/// passes text on as written, and what the others make of a `$` is not known here.
fn fill_variables(server: &McpServerConfig, text: &str) -> Result<String, String> {
    if server.agent == "codex" {
        return Ok(text.to_string());
    }
    let claude = server.readers.contains(&"claude");
    let mut filled = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('$') {
        filled.push_str(before);
        rest = after;
        let braced = after
            .strip_prefix('{')
            .and_then(|text| text.split_once('}'));
        let variable = after.starts_with(|c: char| c == '{' || c == '_' || c.is_alphabetic());
        // To Claude Code `$NAME` is plain text
        if !variable || claude && !after.starts_with('{') {
            filled.push('$');
            continue;
        }
        let Some((inside, after)) = braced.filter(|_| claude) else {
            return Err("skipped: it uses variables that trm does not fill in".into());
        };
        let (name, default) = match inside.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inside, None),
        };
        let value = std::env::var(name).ok().or(default.map(str::to_string));
        filled.push_str(&value.ok_or_else(|| format!("skipped: ${{{name}}} is not set here"))?);
        rest = after;
    }
    filled.push_str(rest);
    Ok(filled)
}

pub(super) fn probe_mcp_server(server: &McpServerConfig, folder: &Path) -> McpProbeResult {
    let mut cmd = match launch(server, folder) {
        Ok(cmd) => cmd,
        Err(status) => return McpProbeResult::unmeasured(status),
    };
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // Its own process group, so stopping it also stops what a wrapper started
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let stop = |child: &mut std::process::Child| {
        #[cfg(unix)]
        crate::sys::kill_process_group(child.id());
        let _ = child.kill();
        let _ = child.wait();
    };

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return McpProbeResult::unmeasured(format!("spawn err: {e}")),
    };

    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        stop(&mut child);
        return McpProbeResult::unmeasured("no stdin or stdout".into());
    };

    // Every message with an id, until the output ends
    let (tx, rx) = mpsc::channel::<(u64, JsonValue)>();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else {
                break;
            };
            if let Ok(message) = JsonParser::parse(line.trim())
                && let Some(id) = message.get("id").and_then(|v| v.as_u64())
                && tx.send((id, message)).is_err()
            {
                break;
            }
        }
    });

    // Requests go through a thread of their own: a server that stops reading would block the
    // write, and nothing here would look at the time. Stopping the server ends it
    let (send, requests) = mpsc::channel::<String>();
    thread::spawn(move || {
        for request in requests {
            if stdin.write_all(request.as_bytes()).is_err() {
                break;
            }
        }
    });
    let send = |request: String| _ = send.send(request);
    send(concat!(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{},\"clientInfo\":{\"name\":\"trm\",\"version\":\"",
        env!("CARGO_PKG_VERSION"),
        "\"}}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n",
    ).to_string());

    let started = Instant::now();
    let mut tools: Vec<(String, usize)> = Vec::new();
    // The page asked for. A server can give its tools in several
    let mut page = 2;
    let result = loop {
        let left = TIME.saturating_sub(started.elapsed());
        let message = match rx.recv_timeout(left) {
            Ok((id, message)) if id == page => message,
            Ok(_) => continue,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                break Err(format!("timeout {}s", TIME.as_secs()));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err("closed before tools/list".into());
            }
        };
        if let Some(err) = message.get("error") {
            let text = err.get("message").and_then(|m| m.as_str());
            break Err(text.unwrap_or("tools/list error").to_string());
        }
        let Some(listed) = message
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(|t| t.as_array())
        else {
            continue;
        };
        tools.extend(listed.iter().map(|tool| {
            let name = tool.get("name").and_then(|n| n.as_str()).unwrap_or("?");
            let bytes = tool.to_compact_string().len();
            let tokens = telemetry::estimate_tokens_for_lang(bytes, "json");
            (name.to_string(), tokens)
        }));
        let cursor = message
            .get("result")
            .and_then(|r| r.get("nextCursor"))
            .and_then(|c| c.as_str())
            .filter(|cursor| !cursor.is_empty());
        let Some(cursor) = cursor else {
            break Ok(());
        };
        page += 1;
        send(format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{page},\"method\":\"tools/list\",\"params\":{{\"cursor\":{}}}}}\n",
            json_string(cursor)
        ));
    };
    stop(&mut child);

    match result {
        Ok(()) => McpProbeResult {
            status: format!("ok {}ms", started.elapsed().as_millis()),
            tools_count: Some(tools.len()),
            schema_tokens: Some(tools.iter().map(|(_, t)| *t).sum()),
            tools,
        },
        // Some of the tools are no figure for the server
        Err(why) if page > 2 => {
            McpProbeResult::unmeasured(format!("{why} after {} tools", tools.len()))
        }
        Err(why) => McpProbeResult::unmeasured(why),
    }
}
