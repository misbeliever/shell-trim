use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::json::JsonParser;
use crate::telemetry;

use super::{
    MIN_SHARED_BLOCK_BYTES, McpServerConfig, McpTransport, RuleItem, RuleOverlap, SkillItem,
};

pub(super) fn repo_ancestors(cwd: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut cur = Some(cwd.to_path_buf());
    while let Some(dir) = cur {
        let has_git = dir.join(".git").exists();
        out.push(dir.clone());
        if has_git {
            break;
        }
        cur = dir.parent().map(Path::to_path_buf);
    }
    out
}

pub(super) fn scan_rules<F>(
    home: &Path,
    ancestors: &[PathBuf],
    want_agent: &F,
    include_blocks: bool,
) -> Vec<RuleItem>
where
    F: Fn(&str) -> bool,
{
    let mut candidates: Vec<(&str, PathBuf, bool)> = Vec::new();

    if want_agent("codex") {
        candidates.push(("codex", home.join(".codex/AGENTS.md"), false));
    }
    if want_agent("agy") {
        candidates.push(("agy", home.join(".gemini/config/GEMINI.md"), false));
    }
    if want_agent("claude") {
        candidates.push(("claude", home.join(".claude/CLAUDE.md"), false));
    }
    if want_agent("copilot") {
        candidates.push((
            "copilot",
            home.join(".copilot/copilot-instructions.md"),
            false,
        ));
    }
    if want_agent("pi") {
        candidates.push(("pi", home.join(".pi/agent/AGENTS.md"), false));
    }
    if want_agent("cursor") {
        collect_dir_files(
            &home.join(".cursor/rules"),
            "mdc",
            "cursor",
            true,
            &mut candidates,
        );
    }

    if want_agent("repo") || include_blocks {
        for dir in ancestors {
            for file in ["AGENTS.md", "CLAUDE.md", "GEMINI.md"] {
                candidates.push(("repo", dir.join(file), false));
            }
            collect_dir_files(
                &dir.join(".cursor/rules"),
                "mdc",
                "repo",
                true,
                &mut candidates,
            );
            collect_dir_files(
                &dir.join(".agents/rules"),
                "md",
                "repo",
                true,
                &mut candidates,
            );
        }
    }

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (agent, path, check_frontmatter) in candidates {
        if agent == "repo"
            && !want_agent("repo")
            && !repo_rule_agents(&path)
                .iter()
                .any(|agent| want_agent(agent))
        {
            continue;
        }
        if !path.is_file() {
            continue;
        }
        let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if !seen.insert(key) {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        if check_frontmatter && is_opt_out_rule(&content) {
            continue;
        }
        let bytes = content.len();
        let tokens = telemetry::estimate_tokens_for_lang(bytes, "markdown");
        out.push(RuleItem {
            agent: agent.to_string(),
            path: path.to_string_lossy().into_owned(),
            bytes,
            tokens,
            has_trm: content.contains("<!-- trm:start -->"),
            blocks: if include_blocks {
                rule_blocks(&content)
            } else {
                BTreeMap::new()
            },
        });
    }

    out.sort_by_key(|r| std::cmp::Reverse(r.tokens));
    out
}

fn repo_rule_agents(path: &Path) -> &'static [&'static str] {
    match path.file_name().and_then(|name| name.to_str()) {
        Some("AGENTS.md") => &["codex", "pi"],
        Some("CLAUDE.md") => &["claude"],
        Some("GEMINI.md") => &["agy"],
        _ if path.extension().is_some_and(|ext| ext == "mdc") => &["cursor"],
        _ => &[],
    }
}

fn rule_blocks(content: &str) -> BTreeMap<String, usize> {
    let mut blocks = BTreeMap::new();
    let mut block = String::new();
    let mut start = 0;
    for (i, line) in content.lines().chain([""]).enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            if block.len() >= MIN_SHARED_BLOCK_BYTES {
                blocks.entry(std::mem::take(&mut block)).or_insert(start);
            }
            block.clear();
            continue;
        }
        if block.is_empty() {
            start = i + 1;
        }
        for word in trimmed.split_whitespace() {
            if !block.is_empty() {
                block.push(' ');
            }
            block.push_str(word);
        }
    }
    blocks
}

pub(super) fn rule_overlaps(rules: &[RuleItem]) -> Vec<RuleOverlap<'_>> {
    let mut overlaps = Vec::new();
    for repo in rules.iter().filter(|rule| rule.agent == "repo") {
        let agents = repo_rule_agents(Path::new(&repo.path));
        for global in rules
            .iter()
            .filter(|rule| agents.contains(&rule.agent.as_str()))
        {
            for (block, &repo_line) in &repo.blocks {
                if let Some(&global_line) = global.blocks.get(block) {
                    overlaps.push(RuleOverlap {
                        global,
                        repo,
                        global_line,
                        repo_line,
                        tokens: telemetry::estimate_tokens_for_lang(block.len(), "markdown"),
                    });
                }
            }
        }
    }
    overlaps.sort_by_key(|overlap| std::cmp::Reverse(overlap.tokens));
    overlaps
}

fn is_opt_out_rule(content: &str) -> bool {
    let Some(fm) = extract_frontmatter(content) else {
        return false;
    };
    for line in fm.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("alwaysApply:")
            && v.trim().eq_ignore_ascii_case("false")
        {
            return true;
        }
        if let Some(v) = t.strip_prefix("trigger:")
            && v.trim().eq_ignore_ascii_case("model_decision")
        {
            return true;
        }
    }
    false
}

fn collect_dir_files(
    dir: &Path,
    ext: &str,
    agent: &'static str,
    check_frontmatter: bool,
    out: &mut Vec<(&'static str, PathBuf, bool)>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some(ext) {
            out.push((agent, p, check_frontmatter));
        }
    }
}

fn load_agy_plugin_overrides(home: &Path) -> BTreeMap<String, bool> {
    let mut overrides = BTreeMap::new();
    for rel in [
        ".gemini/config/config.json",
        ".gemini/antigravity-cli/config.json",
    ] {
        let path = home.join(rel);
        let Ok(raw) = fs::read_to_string(path) else {
            continue;
        };
        let Ok(root) = JsonParser::parse(&raw) else {
            continue;
        };
        let Some(plugins) = root.get("plugins").and_then(|v| v.as_object()) else {
            continue;
        };
        for (name, cfg) in plugins {
            if let Some(enabled) = cfg.get("enabled").and_then(|v| v.as_bool()) {
                overrides.insert(name.clone(), enabled);
            }
        }
    }
    overrides
}

fn is_plugin_enabled(
    plugin_dir: &Path,
    dir_name: &str,
    overrides: &BTreeMap<String, bool>,
) -> bool {
    if let Some(&enabled) = overrides.get(dir_name) {
        return enabled;
    }
    for rel in [
        "plugin.json",
        ".antigravity-plugin/plugin.json",
        ".gemini-plugin/plugin.json",
    ] {
        let p = plugin_dir.join(rel);
        if let Ok(raw) = fs::read_to_string(p)
            && let Ok(val) = JsonParser::parse(&raw)
        {
            if val.get("disabled").and_then(|v| v.as_bool()) == Some(true)
                || val.get("enabled").and_then(|v| v.as_bool()) == Some(false)
            {
                return false;
            }
            break;
        }
    }
    true
}

pub(super) struct SkillScanResult {
    pub(super) skills: Vec<SkillItem>,
    pub(super) disabled_plugins: Vec<String>,
    pub(super) skipped_manual: usize,
    pub(super) skipped_excluded: usize,
}

fn load_skills_json_excludes(home: &Path, ancestors: &[PathBuf]) -> Vec<String> {
    let mut paths = vec![home.join(".gemini/config/skills.json")];
    for a in ancestors {
        paths.push(a.join(".agents/skills.json"));
    }
    let mut patterns = Vec::new();
    for path in paths {
        let Ok(raw) = fs::read_to_string(path) else {
            continue;
        };
        let Ok(root) = JsonParser::parse(&raw) else {
            continue;
        };
        collect_exclude_strings(root.get("exclude"), &mut patterns);
        for key in ["entries", "inherits"] {
            if let Some(arr) = root.get(key).and_then(|v| v.as_array()) {
                for item in arr {
                    collect_exclude_strings(item.get("exclude"), &mut patterns);
                }
            }
        }
    }
    patterns
}

fn collect_exclude_strings(val: Option<&crate::json::JsonValue>, out: &mut Vec<String>) {
    if let Some(arr) = val.and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str()
                && !s.is_empty()
            {
                out.push(s.to_string());
            }
        }
    }
}

// ponytail: simple glob/regex-prefix matcher; swap in regex crate only if complex patterns appear
fn matches_pattern(name: &str, pat: &str) -> bool {
    if name == pat {
        return true;
    }
    if let Some(prefix) = pat.strip_suffix(".*").or_else(|| pat.strip_suffix('*')) {
        return name.starts_with(prefix);
    }
    if let Some(suffix) = pat.strip_prefix(".*").or_else(|| pat.strip_prefix('*')) {
        return name.ends_with(suffix);
    }
    false
}

pub(super) fn scan_skills<F>(home: &Path, ancestors: &[PathBuf], want_agent: &F) -> SkillScanResult
where
    F: Fn(&str) -> bool,
{
    let mut dirs: Vec<(&str, String, PathBuf)> = Vec::new();
    let mut disabled_plugins = Vec::new();

    if want_agent("codex") || want_agent("agy") {
        dirs.push((
            "agents",
            "~/.agents".to_string(),
            home.join(".agents/skills"),
        ));
    }
    if want_agent("codex") {
        dirs.push(("codex", "~/.codex".to_string(), home.join(".codex/skills")));
    }
    if want_agent("agy") {
        dirs.push((
            "agy",
            "~/.gemini/config".to_string(),
            home.join(".gemini/config/skills"),
        ));
        dirs.push((
            "agy",
            "~/.gemini/skills".to_string(),
            home.join(".gemini/skills"),
        ));
        let overrides = load_agy_plugin_overrides(home);
        if let Ok(plugins) = fs::read_dir(home.join(".gemini/config/plugins")) {
            for p in plugins.flatten() {
                let path = p.path();
                if !path.is_dir() {
                    continue;
                }
                let dir_name = p.file_name().to_string_lossy().into_owned();
                if is_plugin_enabled(&path, &dir_name, &overrides) {
                    dirs.push(("agy", format!("plugin:{dir_name}"), path.join("skills")));
                } else {
                    disabled_plugins.push(dir_name);
                }
            }
        }
    }
    if want_agent("claude") {
        dirs.push((
            "claude",
            "~/.claude".to_string(),
            home.join(".claude/skills"),
        ));
    }
    if want_agent("cursor") {
        dirs.push((
            "cursor",
            "~/.cursor".to_string(),
            home.join(".cursor/skills"),
        ));
    }
    if want_agent("copilot") {
        dirs.push((
            "copilot",
            "~/.copilot".to_string(),
            home.join(".copilot/skills"),
        ));
    }
    if want_agent("pi") {
        dirs.push((
            "pi",
            "~/.pi/agent".to_string(),
            home.join(".pi/agent/skills"),
        ));
    }
    if want_agent("repo") {
        for a in ancestors {
            dirs.push(("repo", "repo:.agents".to_string(), a.join(".agents/skills")));
            dirs.push(("repo", "repo:.github".to_string(), a.join(".github/skills")));
        }
    }

    let excludes = load_skills_json_excludes(home, ancestors);
    let mut seen_paths = BTreeSet::new();
    let mut seen_names: BTreeSet<(&str, String)> = BTreeSet::new();
    let mut out = Vec::new();
    let mut skipped_manual = 0usize;
    let mut skipped_excluded = 0usize;

    for (agent, source, root) in dirs {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let skill_file = entry.path().join("SKILL.md");
            if !skill_file.is_file() {
                continue;
            }
            let key = fs::canonicalize(&skill_file).unwrap_or_else(|_| skill_file.clone());
            if !seen_paths.insert(key) {
                continue;
            }
            let Ok(content) = fs::read_to_string(&skill_file) else {
                continue;
            };
            let fallback_name = entry.file_name().to_string_lossy().into_owned();
            let (name, desc, model_invocable) = parse_skill_frontmatter(&content, &fallback_name);
            if !model_invocable {
                skipped_manual += 1;
                continue;
            }
            if excludes
                .iter()
                .any(|p| matches_pattern(&fallback_name, p) || matches_pattern(&name, p))
            {
                skipped_excluded += 1;
                continue;
            }
            if !seen_names.insert((agent, name.to_lowercase())) {
                continue;
            }
            let meta_bytes = name.len() + desc.len() + 3;
            let tokens = telemetry::estimate_tokens_for_lang(meta_bytes, "markdown");
            out.push(SkillItem {
                agent: agent.to_string(),
                source: source.clone(),
                name,
                bytes: meta_bytes,
                tokens,
                path: skill_file.to_string_lossy().into_owned(),
                body_tokens: telemetry::estimate_tokens_for_lang(
                    skill_parts(&content)
                        .map_or(content.as_str(), |(_, body)| body)
                        .trim()
                        .len(),
                    "markdown",
                ),
            });
        }
    }

    out.sort_by_key(|s| std::cmp::Reverse(s.tokens));
    disabled_plugins.sort();
    disabled_plugins.dedup();
    SkillScanResult {
        skills: out,
        disabled_plugins,
        skipped_manual,
        skipped_excluded,
    }
}

fn skill_parts(content: &str) -> Option<(&str, &str)> {
    let rest = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Some((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

fn extract_frontmatter(content: &str) -> Option<&str> {
    skill_parts(content).map(|(frontmatter, _)| frontmatter)
}

pub(super) fn parse_skill_frontmatter(
    content: &str,
    fallback_name: &str,
) -> (String, String, bool) {
    let Some(fm) = extract_frontmatter(content) else {
        return (fallback_name.to_string(), String::new(), true);
    };
    let mut name = fallback_name.to_string();
    let mut desc = String::new();
    let mut model_invocable = true;
    let lines: Vec<&str> = fm.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if let Some(val) = trimmed.strip_prefix("name:") {
            let v = val.trim().trim_matches('"').trim_matches('\'');
            if !v.is_empty() {
                name = v.to_string();
            }
        } else if let Some(val) = trimmed
            .strip_prefix("disable-model-invocation:")
            .or_else(|| trimmed.strip_prefix("disable_model_invocation:"))
        {
            if val.trim().eq_ignore_ascii_case("true") {
                model_invocable = false;
            }
        } else if let Some(val) = trimmed.strip_prefix("model_invocation:") {
            if val.trim().eq_ignore_ascii_case("false") {
                model_invocable = false;
            }
        } else if let Some(val) = trimmed.strip_prefix("description:") {
            let first = val.trim();
            if matches!(first, ">" | ">-" | "|" | "|-") {
                let mut parts = Vec::new();
                while i + 1 < lines.len() {
                    let next = lines[i + 1];
                    if next.starts_with(' ') || next.starts_with('\t') || next.trim().is_empty() {
                        if !next.trim().is_empty() {
                            parts.push(next.trim());
                        }
                        i += 1;
                    } else {
                        break;
                    }
                }
                desc = parts.join(" ");
            } else {
                desc = first.trim_matches('"').trim_matches('\'').to_string();
            }
        }
        i += 1;
    }
    (name, desc, model_invocable)
}

pub(super) fn scan_mcp_configs<F>(
    home: &Path,
    ancestors: &[PathBuf],
    want_agent: &F,
) -> Vec<McpServerConfig>
where
    F: Fn(&str) -> bool,
{
    let mut json_files: Vec<(&str, PathBuf)> = Vec::new();
    if want_agent("agy") {
        json_files.push(("agy", home.join(".gemini/config/mcp_config.json")));
        json_files.push(("agy", home.join(".gemini/antigravity/mcp_config.json")));
    }
    if want_agent("claude") {
        json_files.push(("claude", home.join(".claude.json")));
        json_files.push(("claude", home.join(".claude/settings.json")));
    }
    if want_agent("cursor") {
        json_files.push(("cursor", home.join(".cursor/mcp.json")));
    }
    if want_agent("copilot") {
        json_files.push(("copilot", home.join(".copilot/mcp-config.json")));
    }
    if want_agent("pi") {
        json_files.push(("pi", home.join(".pi/agent/mcp.json")));
    }
    if want_agent("repo") {
        for dir in ancestors {
            json_files.push(("repo", dir.join(".mcp.json")));
            json_files.push(("repo", dir.join(".cursor/mcp.json")));
        }
    }

    let mut out = Vec::new();
    let mut seen_files = BTreeSet::new();

    for (agent, path) in json_files {
        if !path.is_file() {
            continue;
        }
        let canon = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        // One file, one owner: run from home, `~/.cursor/mcp.json` is also a project path
        if !seen_files.insert(canon) {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        parse_mcp_json(agent, &path.to_string_lossy(), &raw, &mut out);
    }

    if want_agent("codex") {
        let codex_toml = home.join(".codex/config.toml");
        if codex_toml.is_file()
            && let Ok(raw) = fs::read_to_string(&codex_toml)
        {
            parse_codex_mcp_toml(&codex_toml.to_string_lossy(), &raw, &mut out);
        }
    }

    out
}

pub(super) fn parse_mcp_json(agent: &str, source: &str, raw: &str, out: &mut Vec<McpServerConfig>) {
    let Ok(root) = JsonParser::parse(raw) else {
        return;
    };
    let Some(servers) = root.get("mcpServers").and_then(|v| v.as_object()) else {
        return;
    };
    for (name, cfg) in servers {
        if cfg.get("disabled").and_then(|v| v.as_bool()) == Some(true) {
            continue;
        }
        if let Some(cmd) = cfg.get("command").and_then(|v| v.as_str()) {
            let args: Vec<String> = cfg
                .get("args")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let env: Vec<(String, String)> = cfg
                .get("env")
                .and_then(|v| v.as_object())
                .map(|pairs| {
                    pairs
                        .iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            out.push(McpServerConfig {
                agent: agent.to_string(),
                name: name.clone(),
                source: source.to_string(),
                transport: McpTransport::Stdio {
                    command: cmd.to_string(),
                    args,
                    env,
                },
            });
        } else if let Some(url) = cfg
            .get("url")
            .or_else(|| cfg.get("serverUrl"))
            .and_then(|v| v.as_str())
        {
            out.push(McpServerConfig {
                agent: agent.to_string(),
                name: name.clone(),
                source: source.to_string(),
                transport: McpTransport::Remote {
                    url: url.to_string(),
                },
            });
        }
    }
}

pub(super) fn parse_codex_mcp_toml(source: &str, raw: &str, out: &mut Vec<McpServerConfig>) {
    let mut current_name: Option<String> = None;
    let mut command: Option<String> = None;
    let mut args: Vec<String> = Vec::new();
    let mut url: Option<String> = None;
    let mut disabled = false;

    let mut flush = |name: &mut Option<String>,
                     cmd: &mut Option<String>,
                     args: &mut Vec<String>,
                     url: &mut Option<String>,
                     disabled: &mut bool| {
        if let Some(srv_name) = name.take()
            && !*disabled
        {
            if let Some(c) = cmd.take() {
                out.push(McpServerConfig {
                    agent: "codex".to_string(),
                    name: srv_name,
                    source: source.to_string(),
                    transport: McpTransport::Stdio {
                        command: c,
                        args: std::mem::take(args),
                        env: Vec::new(),
                    },
                });
            } else if let Some(u) = url.take() {
                out.push(McpServerConfig {
                    agent: "codex".to_string(),
                    name: srv_name,
                    source: source.to_string(),
                    transport: McpTransport::Remote { url: u },
                });
            }
        }
        *cmd = None;
        args.clear();
        *url = None;
        *disabled = false;
    };

    for raw_line in raw.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let hdr = line[1..line.len() - 1].trim();
            if let Some(rest) = hdr.strip_prefix("mcp_servers.") {
                if !rest.contains('.') {
                    flush(
                        &mut current_name,
                        &mut command,
                        &mut args,
                        &mut url,
                        &mut disabled,
                    );
                    current_name = Some(rest.trim_matches('"').trim_matches('\'').to_string());
                }
            } else {
                flush(
                    &mut current_name,
                    &mut command,
                    &mut args,
                    &mut url,
                    &mut disabled,
                );
            }
            continue;
        }
        if current_name.is_none() {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "command" => command = Some(val.trim_matches('"').trim_matches('\'').to_string()),
            "url" => url = Some(val.trim_matches('"').trim_matches('\'').to_string()),
            "enabled" if val == "false" => disabled = true,
            "args" => args = parse_toml_string_array(val),
            _ => {}
        }
    }
    flush(
        &mut current_name,
        &mut command,
        &mut args,
        &mut url,
        &mut disabled,
    );
}

fn parse_toml_string_array(val: &str) -> Vec<String> {
    let inner = val.trim().trim_start_matches('[').trim_end_matches(']');
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut esc = false;
    for ch in inner.chars() {
        if esc {
            cur.push(ch);
            esc = false;
            continue;
        }
        if let Some(q) = quote {
            if ch == '\\' && q == '"' {
                esc = true;
            } else if ch == q {
                quote = None;
                out.push(std::mem::take(&mut cur));
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        }
    }
    out
}
