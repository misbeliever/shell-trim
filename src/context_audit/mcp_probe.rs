use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use crate::json::JsonParser;
use crate::telemetry;

use super::McpTransport;

pub(super) struct McpProbeResult {
    pub(super) status: String,
    pub(super) tools_count: Option<usize>,
    pub(super) schema_tokens: Option<usize>,
    pub(super) tools: Vec<(String, usize)>, // (tool_name, tokens)
}

pub(super) fn probe_mcp_server(transport: &McpTransport, folder: &Path) -> McpProbeResult {
    let (command, args, env_pairs) = match transport {
        // ponytail: stdio-only MCP probe; add HTTP/SSE transport if needed
        McpTransport::Remote { url } => {
            return McpProbeResult {
                status: format!("remote skipped ({url})"),
                tools_count: None,
                schema_tokens: None,
                tools: Vec::new(),
            };
        }
        McpTransport::Stdio { command, args, env } => (command, args, env),
    };

    let mut cmd = Command::new(command);
    cmd.args(args)
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in env_pairs {
        cmd.env(k, v);
    }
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
        Err(e) => {
            return McpProbeResult {
                status: format!("spawn err: {e}"),
                tools_count: None,
                schema_tokens: None,
                tools: Vec::new(),
            };
        }
    };

    let mut stdin = child.stdin.take();
    let Some(stdout) = child.stdout.take() else {
        stop(&mut child);
        return McpProbeResult {
            status: "no stdout".into(),
            tools_count: None,
            schema_tokens: None,
            tools: Vec::new(),
        };
    };

    let (tx, rx) = mpsc::channel::<Result<Vec<(String, usize)>, String>>();
    thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(l) = line else {
                break;
            };
            let trimmed = l.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(val) = JsonParser::parse(trimmed) else {
                continue;
            };
            if val.get("id").and_then(|v| v.as_u64()) != Some(2) {
                continue;
            }
            if let Some(err) = val.get("error") {
                let msg = err
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("tools/list error")
                    .to_string();
                let _ = tx.send(Err(msg));
                return;
            }
            if let Some(tools) = val
                .get("result")
                .and_then(|r| r.get("tools"))
                .and_then(|t| t.as_array())
            {
                let parsed: Vec<(String, usize)> = tools
                    .iter()
                    .map(|tool| {
                        let name = tool
                            .get("name")
                            .and_then(|n| n.as_str())
                            .unwrap_or("?")
                            .to_string();
                        let bytes = tool.to_compact_string().len();
                        (name, telemetry::estimate_tokens_for_lang(bytes, "json"))
                    })
                    .collect();
                let _ = tx.send(Ok(parsed));
                return;
            }
        }
        let _ = tx.send(Err("closed before tools/list".into()));
    });

    if let Some(ref mut w) = stdin {
        let reqs = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{},\"clientInfo\":{\"name\":\"trm\",\"version\":\"",
            env!("CARGO_PKG_VERSION"),
            "\"}}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n",
        );
        let _ = w.write_all(reqs.as_bytes());
        let _ = w.flush();
    }

    let started = Instant::now();
    let recv = rx.recv_timeout(Duration::from_secs(3));
    drop(stdin);
    stop(&mut child);

    match recv {
        Ok(Ok(tools)) => {
            let count = tools.len();
            let total_tok: usize = tools.iter().map(|(_, t)| *t).sum();
            McpProbeResult {
                status: format!("ok {}ms", started.elapsed().as_millis()),
                tools_count: Some(count),
                schema_tokens: Some(total_tok),
                tools,
            }
        }
        Ok(Err(e)) => McpProbeResult {
            status: e,
            tools_count: None,
            schema_tokens: None,
            tools: Vec::new(),
        },
        Err(_) => McpProbeResult {
            status: "timeout 3s".into(),
            tools_count: None,
            schema_tokens: None,
            tools: Vec::new(),
        },
    }
}
