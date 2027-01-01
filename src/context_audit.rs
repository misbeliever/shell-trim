use std::collections::BTreeMap;
use std::env;
use std::path::PathBuf;

mod discovery;
mod imports;
mod mcp_config;
mod mcp_probe;
mod report;
mod toml;

pub(crate) use discovery::claude_instructions_at;
use discovery::{repo_ancestors, scan_rules, scan_skills};
pub(crate) use imports::is_blank;
use mcp_config::scan_mcp_configs;
pub use report::run;

use mcp_probe::McpProbeResult;

const LARGE_RULE_TOKENS: usize = 1_000;
const LARGE_SKILL_BODY_TOKENS: usize = 2_000;
const MIN_SHARED_BLOCK_BYTES: usize = 160;

/// Your home folder, and the ones of the agents that a variable can move.
pub(crate) struct Homes {
    pub(crate) user: PathBuf,
    pub(crate) codex: PathBuf,
    pub(crate) claude: PathBuf,
    /// Claude Code's `.claude.json`, which is next to its usual folder, but inside another one
    claude_json: PathBuf,
}

impl Homes {
    pub(crate) fn find() -> Homes {
        let usual = Homes::usual(crate::config::Config::home_dir());
        let claude = crate::config::claude_home();
        let moved = env::var_os("CLAUDE_CONFIG_DIR").is_some_and(|dir| !dir.is_empty());
        Homes {
            codex: crate::config::codex_home(),
            claude_json: if moved {
                claude.join(".claude.json")
            } else {
                usual.claude_json
            },
            claude,
            user: usual.user,
        }
    }

    pub(crate) fn usual(user: PathBuf) -> Homes {
        Homes {
            codex: user.join(".codex"),
            claude: user.join(".claude"),
            claude_json: user.join(".claude.json"),
            user,
        }
    }
}

struct RuleItem {
    /// Whose folder the file is in, or `repo`
    agent: String,
    /// The agents that load it when a session starts
    readers: Vec<&'static str>,
    path: String,
    bytes: usize,
    tokens: usize,
    has_trm: bool,
    blocks: BTreeMap<String, usize>,
}

struct SkillItem {
    agent: String,
    readers: Vec<&'static str>,
    source: String,
    name: String,
    bytes: usize,
    tokens: usize,
    path: String,
    body_tokens: usize,
}

struct RuleOverlap<'a> {
    global: &'a RuleItem,
    repo: &'a RuleItem,
    global_line: usize,
    repo_line: usize,
    tokens: usize,
}

#[derive(Clone)]
enum McpTransport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
        cwd: Option<String>,
    },
    Remote {
        url: String,
    },
    /// Not understood, and why. Never started
    Unread(String),
}

#[derive(Clone)]
struct McpServerConfig {
    agent: String,
    readers: Vec<&'static str>,
    name: String,
    source: String,
    /// The folder it was saved for, if not for all of them
    folder: Option<PathBuf>,
    transport: McpTransport,
}

impl McpServerConfig {
    /// A command taken from a file inside the project being audited.
    fn is_project_command(&self) -> bool {
        self.agent == "repo" && !matches!(self.transport, McpTransport::Remote { .. })
    }

    /// How the agent reaches it, for the lists.
    fn kind(&self) -> String {
        match &self.transport {
            McpTransport::Stdio { command, .. } => format!("stdio: {command}"),
            McpTransport::Remote { .. } => "remote".to_string(),
            McpTransport::Unread(why) => format!("not read: {why}"),
        }
    }
}

struct AgentTax {
    agent: &'static str,
    rules_tok: usize,
    skills_tok: usize,
    mcp_tok: usize,
}

impl AgentTax {
    fn total(&self) -> usize {
        self.rules_tok + self.skills_tok + self.mcp_tok
    }
}

#[derive(Debug, Default, Clone)]
pub struct ContextSnapshot {
    pub by_agent: Vec<(String, usize, usize, usize)>, // (agent, rules_tok, skills_tok, total_tok)
    pub skills_by_source: Vec<(String, usize, usize)>, // (source, count, tokens)
    pub enabled_skills: usize,
    pub disabled_plugins: Vec<String>,
    pub skipped_manual: usize,
    pub mcp_servers: Vec<(String, String, String)>, // (agent, name, transport)
}

pub fn load_snapshot() -> ContextSnapshot {
    let homes = Homes::find();
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let ancestors = repo_ancestors(&cwd);
    let want_all = |_: &str| true;

    let rules = scan_rules(&homes, &ancestors, &want_all, false);
    let skill_scan = scan_skills(&homes, &ancestors, &want_all);
    let servers = scan_mcp_configs(&homes, &ancestors, &want_all);
    let probed: Vec<(McpServerConfig, Option<McpProbeResult>)> =
        servers.into_iter().map(|s| (s, None)).collect();

    let taxes = compute_agent_taxes(&homes, &rules, &skill_scan.skills, &probed, None);
    let by_agent = taxes
        .into_iter()
        .map(|a| (a.agent.to_string(), a.rules_tok, a.skills_tok, a.total()))
        .collect();

    let mut by_src: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for s in &skill_scan.skills {
        let entry = by_src.entry(s.source.clone()).or_default();
        entry.0 += 1;
        entry.1 += s.tokens;
    }
    let mut skills_by_source: Vec<(String, usize, usize)> = by_src
        .into_iter()
        .map(|(src, (cnt, tok))| (src, cnt, tok))
        .collect();
    skills_by_source.sort_by_key(|r| std::cmp::Reverse(r.2));

    let mcp_servers = probed
        .into_iter()
        .map(|(srv, _)| {
            let kind = srv.kind();
            (srv.agent, srv.name, kind)
        })
        .collect();

    ContextSnapshot {
        by_agent,
        skills_by_source,
        enabled_skills: skill_scan.skills.len(),
        disabled_plugins: skill_scan.disabled_plugins,
        skipped_manual: skill_scan.skipped_manual,
        mcp_servers,
    }
}

fn agent_dir_exists(homes: &Homes, agent: &str) -> bool {
    match agent {
        "agy" => homes.user.join(".gemini").is_dir(),
        "codex" => homes.codex.is_dir(),
        "claude" => homes.claude.is_dir(),
        "cursor" | "copilot" | "pi" => homes.user.join(format!(".{agent}")).is_dir(),
        _ => false,
    }
}

fn compute_agent_taxes(
    homes: &Homes,
    rules: &[RuleItem],
    skills: &[SkillItem],
    probed: &[(McpServerConfig, Option<McpProbeResult>)],
    filter: Option<&str>,
) -> Vec<AgentTax> {
    const AGENTS: &[&str] = &["agy", "codex", "claude", "cursor", "copilot", "pi"];
    let mut rows = Vec::new();

    for &agent in AGENTS {
        if let Some(f) = filter
            && f != agent
        {
            continue;
        }
        let has_own = rules.iter().any(|r| r.agent == agent)
            || skills.iter().any(|s| s.agent == agent)
            || probed.iter().any(|(srv, _)| srv.agent == agent)
            || agent_dir_exists(homes, agent);
        if !has_own && filter != Some(agent) {
            continue;
        }

        let rules_tok = rules
            .iter()
            .filter(|r| r.readers.contains(&agent))
            .map(|r| r.tokens)
            .sum();
        let skills_tok = skills
            .iter()
            .filter(|s| s.readers.contains(&agent))
            .map(|s| s.tokens)
            .sum();
        let mcp_tok = probed
            .iter()
            .filter(|(srv, _)| srv.readers.contains(&agent))
            .filter_map(|(_, p)| p.as_ref().and_then(|res| res.schema_tokens))
            .sum();
        rows.push(AgentTax {
            agent,
            rules_tok,
            skills_tok,
            mcp_tok,
        });
    }

    if rows.is_empty() && filter.is_none_or(|f| f == "repo") {
        let rules_tok: usize = rules
            .iter()
            .filter(|r| r.agent == "repo")
            .map(|r| r.tokens)
            .sum();
        let skills_tok: usize = skills
            .iter()
            .filter(|s| s.agent == "repo")
            .map(|s| s.tokens)
            .sum();
        let mcp_tok: usize = probed
            .iter()
            .filter(|(srv, _)| srv.agent == "repo")
            .filter_map(|(_, p)| p.as_ref().and_then(|res| res.schema_tokens))
            .sum();
        if rules_tok + skills_tok + mcp_tok > 0 {
            rows.push(AgentTax {
                agent: "repo",
                rules_tok,
                skills_tok,
                mcp_tok,
            });
        }
    }

    rows.sort_by_key(|row| std::cmp::Reverse(row.total()));
    rows
}

#[cfg(test)]
mod tests {
    use super::discovery::parse_skill_frontmatter;
    use super::mcp_config::read_servers;
    use super::mcp_probe::probe_mcp_server;
    use super::*;
    use std::fs;

    #[test]
    fn extracts_skill_frontmatter_and_mcp_configs() {
        let skill = "---\nname: demo-skill\ndescription: >-\n  Multi line description\n  for testing.\n---\n# Body\n";
        let (name, desc, invocable) = parse_skill_frontmatter(skill, "fallback");
        assert_eq!(name, "demo-skill");
        assert_eq!(desc, "Multi line description for testing.");
        assert!(invocable);

        let manual =
            "---\nname: slash-only\ndisable-model-invocation: true\ndescription: hidden\n---\n";
        assert!(!parse_skill_frontmatter(manual, "x").2);

        let mut servers = read_servers(
            "claude",
            br#"{"mcpServers":{"fs":{"command":"npx","args":["-y","server"]},"off":{"command":"x","disabled":true}}}"#,
            &[],
        );
        servers.extend(read_servers(
            "codex",
            b"[mcp_servers.gh]\ncommand = \"gh-mcp\"\nargs = [\"stdio\"]\n",
            &[],
        ));
        assert_eq!(servers.len(), 2);
        assert_eq!(servers[0].0, "fs");
        assert_eq!(servers[1].0, "gh");
    }

    #[test]
    fn probes_mock_stdio_mcp_server() {
        let script = r#"IFS= read -r line
case "$line" in
    *"\"version\":\"$TRM_TEST_VERSION\""*) ;;
    *) exit 1 ;;
esac
read line; read line
echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"alpha","description":"Runs alpha","inputSchema":{"type":"object"}}]}}'"#;
        let transport = McpTransport::Stdio {
            command: "sh".into(),
            args: vec!["-c".into(), script.into()],
            env: vec![("TRM_TEST_VERSION".into(), env!("CARGO_PKG_VERSION").into())],
            cwd: None,
        };
        let server = McpServerConfig {
            agent: "codex".into(),
            readers: vec!["codex"],
            name: "mock".into(),
            source: String::new(),
            folder: None,
            transport,
        };
        let res = probe_mcp_server(&server, &std::env::temp_dir());
        assert!(res.status.starts_with("ok "), "status={}", res.status);
        assert_eq!(res.tools_count, Some(1));
        assert!(res.schema_tokens.unwrap_or(0) > 0);
        assert_eq!(res.tools[0].0, "alpha");
    }

    #[test]
    fn filters_disabled_plugins_with_config_overrides() {
        let dir = std::env::temp_dir().join(format!("trm_plugin_filter_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cfg_dir = dir.join(".gemini/config");
        let plugins = cfg_dir.join("plugins");
        fs::create_dir_all(plugins.join("off_default/skills/hidden")).unwrap();
        fs::create_dir_all(plugins.join("on_override/skills/shown")).unwrap();
        fs::create_dir_all(plugins.join("off_override/skills/muted")).unwrap();

        fs::write(
            plugins.join("off_default/plugin.json"),
            r#"{"disabled":true}"#,
        )
        .unwrap();
        fs::write(
            plugins.join("on_override/plugin.json"),
            r#"{"disabled":true}"#,
        )
        .unwrap();
        fs::write(
            plugins.join("off_override/plugin.json"),
            r#"{"name":"off_override"}"#,
        )
        .unwrap();
        fs::write(
            cfg_dir.join("config.json"),
            r#"{"plugins":{"on_override":{"enabled":true},"off_override":{"enabled":false}}}"#,
        )
        .unwrap();

        let skill_md = "---\nname: s\ndescription: d\n---\n";
        fs::write(plugins.join("off_default/skills/hidden/SKILL.md"), skill_md).unwrap();
        fs::write(plugins.join("on_override/skills/shown/SKILL.md"), skill_md).unwrap();
        fs::write(plugins.join("off_override/skills/muted/SKILL.md"), skill_md).unwrap();

        let scan = scan_skills(&Homes::usual(dir.clone()), &[], &|a| a == "agy");
        assert_eq!(scan.skills.len(), 1);
        assert_eq!(scan.skills[0].source, "plugin:on_override");
        assert_eq!(
            scan.disabled_plugins,
            vec!["off_default".to_string(), "off_override".to_string()]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skips_manual_excluded_and_duplicate_named_skills() {
        let dir = std::env::temp_dir().join(format!("trm_skill_truth_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cfg_dir = dir.join(".gemini/config");
        let p1 = cfg_dir.join("plugins/p1/skills");
        let p2 = cfg_dir.join("plugins/p2/skills");
        fs::create_dir_all(p1.join("uv")).unwrap();
        fs::create_dir_all(p2.join("uv")).unwrap();
        fs::create_dir_all(p1.join("manual")).unwrap();
        fs::create_dir_all(p1.join("exp-beta")).unwrap();

        fs::write(cfg_dir.join("skills.json"), r#"{"exclude":["exp-*"]}"#).unwrap();
        fs::write(
            p1.join("uv/SKILL.md"),
            "---\nname: uv\ndescription: dup1\n---\n",
        )
        .unwrap();
        fs::write(
            p2.join("uv/SKILL.md"),
            "---\nname: uv\ndescription: dup2\n---\n",
        )
        .unwrap();
        fs::write(
            p1.join("manual/SKILL.md"),
            "---\nname: manual\ndisable-model-invocation: true\ndescription: hidden\n---\n",
        )
        .unwrap();
        fs::write(
            p1.join("exp-beta/SKILL.md"),
            "---\nname: exp-beta\ndescription: skip\n---\n",
        )
        .unwrap();

        let scan = scan_skills(&Homes::usual(dir.clone()), &[], &|a| a == "agy");
        assert_eq!(
            scan.skills.len(),
            1,
            "expected only 1 deduplicated uv skill"
        );
        assert_eq!(scan.skills[0].name, "uv");
        assert_eq!(scan.skipped_manual, 1);
        assert_eq!(scan.skipped_excluded, 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn attributes_turn_zero_tax_by_agent() {
        let rules = vec![
            RuleItem {
                agent: "agy".into(),
                readers: vec!["agy"],
                path: "GEMINI.md".into(),
                bytes: 400,
                tokens: 100,
                has_trm: true,
                blocks: BTreeMap::new(),
            },
            RuleItem {
                agent: "codex".into(),
                readers: vec!["codex"],
                path: "AGENTS.md".into(),
                bytes: 400,
                tokens: 100,
                has_trm: true,
                blocks: BTreeMap::new(),
            },
            RuleItem {
                agent: "claude".into(),
                readers: vec!["claude"],
                path: "CLAUDE.md".into(),
                bytes: 400,
                tokens: 100,
                has_trm: true,
                blocks: BTreeMap::new(),
            },
        ];
        let skills = vec![
            SkillItem {
                agent: "agents".into(),
                readers: vec!["agy", "codex"],
                source: "~/.agents".into(),
                name: "shared".into(),
                bytes: 800,
                tokens: 200,
                path: String::new(),
                body_tokens: 0,
            },
            SkillItem {
                agent: "agy".into(),
                readers: vec!["agy"],
                source: "plugin:demo".into(),
                name: "agy-only".into(),
                bytes: 2000,
                tokens: 500,
                path: String::new(),
                body_tokens: 0,
            },
            SkillItem {
                agent: "claude".into(),
                readers: vec!["claude"],
                source: "~/.claude".into(),
                name: "claude-only".into(),
                bytes: 80,
                tokens: 20,
                path: String::new(),
                body_tokens: 0,
            },
        ];
        let taxes = compute_agent_taxes(
            &Homes::usual("/nonexistent".into()),
            &rules,
            &skills,
            &[],
            None,
        );
        assert_eq!(taxes.len(), 3);
        assert_eq!(taxes[0].agent, "agy");
        assert_eq!(taxes[0].skills_tok, 700);
        assert_eq!(taxes[1].agent, "codex");
        assert_eq!(taxes[1].skills_tok, 200);
        assert_eq!(taxes[2].agent, "claude");
        assert_eq!(taxes[2].skills_tok, 20);
    }
}
