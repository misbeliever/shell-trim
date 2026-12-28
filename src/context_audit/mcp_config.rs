//! The MCP servers that agents are configured to start.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use crate::json::{JsonParser, JsonValue};

use super::discovery::{add_readers, in_view};
use super::{Homes, McpServerConfig, McpTransport, toml};

/// Settings of a local server that change neither what is started nor how.
const NO_EFFECT: &[&str] = &[
    "alwaysAllow",
    "alwaysLoad",
    "autoApprove",
    "default_tools_approval_mode",
    "description",
    "directTools",
    "disabledTools",
    "disabled_tools",
    "enabled_tools",
    "idleTimeout",
    "lifecycle",
    "required",
    "startup_timeout_ms",
    "startup_timeout_sec",
    "supports_parallel_tool_calls",
    "timeout",
    "tool_timeout_sec",
    "tools",
    "trust",
];

pub(super) fn scan_mcp_configs<F>(
    homes: &Homes,
    ancestors: &[PathBuf],
    want_agent: &F,
) -> Vec<McpServerConfig>
where
    F: Fn(&str) -> bool,
{
    let home = &homes.user;
    let mut files: Vec<(&'static str, Vec<&'static str>, PathBuf)> = [
        ("agy", home.join(".gemini/config/mcp_config.json")),
        ("agy", home.join(".gemini/antigravity/mcp_config.json")),
        ("claude", homes.claude_json.clone()),
        ("claude", homes.claude.join("settings.json")),
        ("cursor", home.join(".cursor/mcp.json")),
        ("copilot", home.join(".copilot/mcp-config.json")),
        ("pi", home.join(".pi/agent/mcp.json")),
    ]
    .map(|(agent, file)| (agent, vec![agent], file))
    .into();
    for dir in ancestors {
        files.push(("repo", vec!["claude", "copilot"], dir.join(".mcp.json")));
        files.push(("repo", vec!["cursor"], dir.join(".cursor/mcp.json")));
    }
    files.sort_by_key(|(agent, readers, _)| !in_view(want_agent, agent, readers));
    files.push(("codex", vec!["codex"], homes.codex.join("config.toml")));

    let mut out: Vec<McpServerConfig> = Vec::new();
    // The servers in `out` that each file defines
    let mut seen_files: BTreeMap<PathBuf, std::ops::Range<usize>> = BTreeMap::new();

    for (agent, readers, path) in files {
        if !path.is_file() {
            continue;
        }
        let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        // One file, one owner: run from home, `~/.cursor/mcp.json` is also a project path
        if let Some(servers) = seen_files.get(&canon) {
            for server in &mut out[servers.clone()] {
                add_readers(&mut server.readers, &readers);
            }
            continue;
        }
        if !in_view(want_agent, agent, &readers) {
            continue;
        }
        let Ok(raw) = fs::read(&path) else {
            continue;
        };
        let first = out.len();
        for (name, folder, transport) in read_servers(agent, &raw, ancestors) {
            out.push(McpServerConfig {
                agent: agent.to_string(),
                readers: readers.clone(),
                name,
                source: path.to_string_lossy().into_owned(),
                folder,
                transport,
            });
        }
        seen_files.insert(canon, first..out.len());
    }

    out
}

/// The servers that a configuration file of this agent turns on, each with the folder it was
/// saved for, if not for all.
pub(super) fn read_servers(
    agent: &str,
    raw: &[u8],
    ancestors: &[PathBuf],
) -> Vec<(String, Option<PathBuf>, McpTransport)> {
    let table = if agent == "codex" {
        "mcp_servers"
    } else {
        "mcpServers"
    };
    // One entry stands for servers that the file has and this could not tell apart
    let unread = |why: String| vec![(table.to_string(), None, McpTransport::Unread(why))];
    let mentions = raw.windows(table.len()).any(|w| w == table.as_bytes());
    let parsed = match std::str::from_utf8(raw) {
        Ok(text) if agent == "codex" => toml::parse(text),
        Ok(text) => JsonParser::parse(text.strip_prefix('\u{feff}').unwrap_or(text))
            .map_err(|_| "it is not valid JSON".to_string()),
        Err(_) => Err("it is not UTF-8 text".to_string()),
    };
    let root = match parsed {
        Ok(root) => root,
        Err(why) if mentions => return unread(format!("cannot read this file, {why}")),
        Err(_) => return Vec::new(),
    };
    let mut entries: Vec<(&String, Option<PathBuf>, &JsonValue)> = Vec::new();
    let everywhere = root.get(table).map(|servers| (None, servers));
    let here = (agent == "claude").then(|| own_project_servers(&root, ancestors));
    for (folder, servers) in here.into_iter().flatten().chain(everywhere) {
        let Some(servers) = servers.as_object() else {
            return unread(format!("cannot read this file, {table:?} is not a table"));
        };
        // One for this project replaces one of the same name for all of them
        let known = entries.len();
        for (name, entry) in servers.iter() {
            if !entries[..known].iter().any(|(other, ..)| *other == name) {
                entries.push((name, folder.clone(), entry));
            }
        }
    }
    entries
        .into_iter()
        .filter(|(.., entry)| !is_off(agent, entry))
        .map(|(name, folder, entry)| {
            let transport = read_server(agent, entry).unwrap_or_else(McpTransport::Unread);
            (name.clone(), folder, transport)
        })
        .collect()
}

/// `claude mcp add` without a scope saves a server for one folder, which is the working folder
/// or the root of its repository. Gives that folder with them.
fn own_project_servers<'a>(
    root: &'a JsonValue,
    ancestors: &[PathBuf],
) -> Vec<(Option<PathBuf>, &'a JsonValue)> {
    let folder = ancestors.first();
    let repo = ancestors.last().filter(|dir| dir.join(".git").exists());
    let mut names: Vec<PathBuf> = Vec::new();
    for dir in [folder, repo].into_iter().flatten() {
        for name in [Some(dir.clone()), fs::canonicalize(dir).ok()] {
            names.extend(name.filter(|name| !names.contains(name)));
        }
    }
    let projects = root.get("projects");
    names
        .into_iter()
        .filter_map(|name| {
            let servers = projects?.get(name.to_str()?)?.get("mcpServers")?;
            Some((Some(name), servers))
        })
        .collect()
}

fn is_off(agent: &str, entry: &JsonValue) -> bool {
    let is = |key: &str, value: bool| entry.get(key).and_then(JsonValue::as_bool) == Some(value);
    if agent == "codex" {
        is("enabled", false)
    } else {
        is("disabled", true)
    }
}

/// How to start a server or where it is. An error says what in the entry is not understood: a
/// command run without it could be another one than the agent runs.
fn read_server(agent: &str, entry: &JsonValue) -> Result<McpTransport, String> {
    let settings = entry.as_object().ok_or("its entry is not a table")?;
    let Some(command) = entry.get("command") else {
        let url = ["url", "serverUrl", "httpUrl"]
            .iter()
            .find_map(|key| entry.get(key)?.as_str());
        return match url {
            Some(url) => Ok(McpTransport::Remote {
                url: url.to_string(),
            }),
            None => Err("it has no command".to_string()),
        };
    };
    let text = |key: &str, value: &JsonValue| match value {
        JsonValue::Str(text) => Ok(text.clone()),
        _ => Err(format!("its {key:?} is not text")),
    };
    let command = text("command", command)?;
    if command.is_empty() {
        return Err("it has no command".to_string());
    }
    let (mut args, mut env, mut cwd) = (Vec::new(), Vec::new(), None);
    for (key, value) in settings {
        match key.as_str() {
            "command" => {}
            "args" => {
                let list = value.as_array().ok_or("its \"args\" are not a list")?;
                args = list
                    .iter()
                    .map(|arg| text("args", arg))
                    .collect::<Result<_, _>>()?;
            }
            "env" => {
                for (name, value) in value.as_object().ok_or("its \"env\" is not a table")? {
                    // The system takes no other name
                    if name.is_empty() || name.contains(['=', '\0']) {
                        return Err(format!("its \"env\" has the name {name:?}"));
                    }
                    env.push((name.clone(), text("env", value)?));
                }
            }
            "cwd" => cwd = Some(text("cwd", value)?),
            "type" if matches!(value.as_str(), Some("stdio" | "local")) => {}
            // The server gets this whole environment anyway
            "env_vars"
                if value
                    .as_array()
                    .is_some_and(|v| v.iter().all(|v| v.as_str().is_some())) => {}
            "enabled" if agent == "codex" && value.as_bool().is_some() => {}
            "disabled" if agent != "codex" && value.as_bool().is_some() => {}
            key if NO_EFFECT.contains(&key) => {}
            key => return Err(format!("trm does not know its setting {key:?}")),
        }
    }
    Ok(McpTransport::Stdio {
        command,
        args,
        env,
        cwd,
    })
}
