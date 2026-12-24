use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};

use crate::cli::AuditOptions;
use crate::json::json_string;
use crate::style::{Theme, escape_controls, fmt_compact};

use super::discovery::{repo_ancestors, rule_overlaps, scan_mcp_configs, scan_rules, scan_skills};
use super::mcp_probe::{McpProbeResult, probe_mcp_server};
use super::{
    AgentTax, LARGE_RULE_TOKENS, LARGE_SKILL_BODY_TOKENS, McpServerConfig, McpTransport, RuleItem,
    RuleOverlap, SkillItem, compute_agent_taxes,
};

/// Why servers have no token figure.
#[derive(Debug, Clone, Copy, Default)]
struct Unmeasured {
    not_started: usize,
    /// Only local (stdio) servers can be measured
    remote: usize,
    /// Started, then errored or timed out
    failed: usize,
}

impl Unmeasured {
    fn count(probed: &[(McpServerConfig, Option<McpProbeResult>)]) -> Self {
        let mut counts = Self::default();
        for (server, probe) in probed {
            match probe {
                Some(result) if result.schema_tokens.is_some() => {}
                _ if matches!(server.transport, McpTransport::Remote { .. }) => counts.remote += 1,
                Some(result) if !result.status.starts_with("skipped") => counts.failed += 1,
                _ => counts.not_started += 1,
            }
        }
        counts
    }

    fn total(&self) -> usize {
        self.not_started + self.remote + self.failed
    }

    /// The reasons that apply, such as `1 not started, 1 failed`.
    fn reasons(&self) -> String {
        [
            (self.not_started, "not started"),
            (self.remote, "remote"),
            (self.failed, "failed"),
        ]
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, reason)| format!("{count} {reason}"))
        .collect::<Vec<_>>()
        .join(", ")
    }
}

/// Refuse an approval that names no project server, or more than one.
fn check_approvals(approved: &[String], project_names: &[String]) -> Result<(), String> {
    for name in approved {
        match project_names.iter().filter(|n| *n == name).count() {
            1 => {}
            0 => {
                return Err(format!(
                    "--approve-mcp {name:?}: no project server has that name (project servers: {project_names:?}); nothing was started"
                ));
            }
            defined => {
                return Err(format!(
                    "--approve-mcp {name:?}: defined {defined} times in project files, so approval cannot tell them apart; rename one. Nothing was started"
                ));
            }
        }
    }
    Ok(())
}

/// What the user needs to judge a skipped server. Text is quoted so that it cannot
/// control the terminal; environment values stay hidden.
fn describe_skipped(server: &McpServerConfig, defined: usize) -> String {
    let McpTransport::Stdio { command, args, env } = &server.transport else {
        return String::new();
    };
    let mut entry = format!(
        "  {:?} from {:?}\n    command: {command:?} {args:?}",
        server.name, server.source
    );
    if !env.is_empty() {
        let names: Vec<&String> = env.iter().map(|(name, _)| name).collect();
        entry.push_str(&format!("\n    environment: {names:?}"));
    }
    if defined > 1 {
        entry.push_str(&format!(
            "\n    defined {defined} times: rename one, approval by name cannot tell them apart"
        ));
    }
    entry
}

pub fn run(opts: &AuditOptions) -> Result<(), String> {
    let home = crate::config::Config::home_dir();
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let ancestors = repo_ancestors(&cwd);

    let want_agent = |a: &str| opts.agent_filter.as_ref().is_none_or(|f| f == a);

    let rules = scan_rules(&home, &ancestors, &want_agent, true);
    let overlaps = rule_overlaps(&rules);
    let large_rules: Vec<_> = rules
        .iter()
        .filter(|r| r.tokens >= LARGE_RULE_TOKENS)
        .collect();
    let skill_scan = scan_skills(&home, &ancestors, &want_agent);
    let skills = skill_scan.skills;
    let mut heavy_skills: Vec<_> = skills
        .iter()
        .filter(|s| s.body_tokens >= LARGE_SKILL_BODY_TOKENS)
        .collect();
    heavy_skills.sort_by_key(|s| std::cmp::Reverse(s.body_tokens));
    let disabled_plugins = skill_scan.disabled_plugins;
    let servers = scan_mcp_configs(&home, &ancestors, &want_agent);

    let mut probed: Vec<(McpServerConfig, Option<McpProbeResult>)> =
        Vec::with_capacity(servers.len());
    let mut top_tools: Vec<(String, usize)> = Vec::new();

    // A project file is someone else's text: its commands run only when named
    let project_names: Vec<String> = servers
        .iter()
        .filter(|s| s.is_project_command())
        .map(|s| s.name.clone())
        .collect();
    // Every approval must pick exactly one definition, before anything starts
    check_approvals(&opts.approve_mcp, &project_names)?;
    // `--probe-mcp` starts your own servers; an approval starts only what it names
    let probing = opts.probe_mcp || !opts.approve_mcp.is_empty();
    let mut not_started = Vec::new();

    for srv in servers {
        let approved = srv.is_project_command() && opts.approve_mcp.contains(&srv.name);
        let wanted = approved || (opts.probe_mcp && !srv.is_project_command());
        let probe = if wanted || (probing && srv.is_project_command()) {
            let defined = project_names.iter().filter(|n| **n == srv.name).count();
            let res = if !wanted {
                not_started.push(describe_skipped(&srv, defined));
                McpProbeResult {
                    status: "skipped: project server, not approved".into(),
                    tools_count: None,
                    schema_tokens: None,
                    tools: Vec::new(),
                }
            } else {
                // Your own servers start with your home folder as the working
                // directory. They still inherit this environment, `PATH` included
                let folder = if srv.is_project_command() {
                    &cwd
                } else {
                    &home
                };
                probe_mcp_server(&srv.transport, folder)
            };
            for (tname, tok) in &res.tools {
                top_tools.push((format!("{}/{tname}", srv.name), *tok));
            }
            Some(res)
        } else {
            None
        };
        probed.push((srv, probe));
    }

    top_tools.sort_by_key(|t| std::cmp::Reverse(t.1));

    let rules_tokens: usize = rules.iter().map(|r| r.tokens).sum();
    let skills_tokens: usize = skills.iter().map(|s| s.tokens).sum();
    let mcp_tokens: usize = probed
        .iter()
        .filter_map(|(_, p)| p.as_ref().and_then(|r| r.schema_tokens))
        .sum();
    let total_tokens = rules_tokens + skills_tokens + mcp_tokens;
    let unmeasured = Unmeasured::count(&probed);
    let agent_taxes = compute_agent_taxes(
        &home,
        &rules,
        &skills,
        &probed,
        opts.agent_filter.as_deref(),
    );

    if opts.json {
        print_json(
            total_tokens,
            rules_tokens,
            skills_tokens,
            mcp_tokens,
            unmeasured,
            &agent_taxes,
            &rules,
            &skills,
            &disabled_plugins,
            &probed,
            &top_tools,
            &large_rules,
            &overlaps,
            &heavy_skills,
            opts.all,
        )?;
        return Ok(());
    }

    let t = Theme::detect();
    let subtitle = if probing {
        "turn-0 rules, skills & live MCP schemas"
    } else {
        "turn-0 rules, skills & MCP configs (offline)"
    };
    outln!("{}", t.header_rule("trm audit --context", subtitle));
    outln!("\n{}", t.bold("Turn-0 tax by agent:"));
    if agent_taxes.is_empty() {
        outln!("  (no configured agents detected)");
    } else {
        outln!(
            "  {:<13} {:>7}  {:>7}  {:>7}  {:>9}",
            "agent",
            "rules",
            "skills",
            "mcp",
            "total"
        );
        for row in &agent_taxes {
            let mcp_cell = if probing {
                fmt_compact(row.mcp_tok)
            } else {
                "-".to_string()
            };
            outln!(
                "  {:<13} {:>7}  {:>7}  {:>7}  {:>9}",
                row.agent,
                fmt_compact(row.rules_tok),
                fmt_compact(row.skills_tok),
                mcp_cell,
                t.bold(&format!("{} tok", fmt_compact(row.total())))
            );
        }
    }
    if probing && unmeasured.total() > 0 {
        outln!(
            "  MCP and total figures are partial: {} of {} servers were not measured ({}).",
            unmeasured.total(),
            probed.len(),
            unmeasured.reasons()
        );
    }
    outln!();

    outln!(
        "{}",
        t.bold(&format!(
            "Always-on rules ({} files, {} tok):",
            rules.len(),
            fmt_compact(rules_tokens)
        ))
    );
    if rules.is_empty() {
        outln!("  (none detected)");
    } else {
        let rule_cap = if opts.all { rules.len() } else { 12 };
        for r in rules.iter().take(rule_cap) {
            let tag = if r.has_trm { " [trm]" } else { "" };
            let readers = if r.agent == "repo" {
                format!("  ({})", r.readers.join(", "))
            } else {
                String::new()
            };
            outln!(
                "  {:<12} {:>6} tok   {}{readers}{tag}",
                r.agent,
                fmt_compact(r.tokens),
                display_path(&r.path, &home)
            );
        }
        if !opts.all && rules.len() > 12 {
            outln!(
                "  ... +{} more rules (use --all to list all)",
                rules.len() - 12
            );
        }
    }

    let finding_limit = if opts.all { usize::MAX } else { 10 };
    if !large_rules.is_empty() {
        outln!("\n{}", t.bold("Large always-on rule files"));
        outln!("  Review these startup rules for detail that can move to a reference file.");
        for rule in large_rules.iter().take(finding_limit) {
            outln!(
                "  {:>6} tok   {}",
                fmt_compact(rule.tokens),
                display_path(&rule.path, &home)
            );
        }
    }
    if !overlaps.is_empty() {
        outln!("\n{}", t.bold("Repeated global and repo rule blocks"));
        for overlap in overlaps.iter().take(finding_limit) {
            outln!(
                "  {:>6} tok   {}:{} and {}:{}",
                fmt_compact(overlap.tokens),
                display_path(&overlap.global.path, &home),
                overlap.global_line,
                display_path(&overlap.repo.path, &home),
                overlap.repo_line,
            );
        }
    }
    if !heavy_skills.is_empty() {
        outln!("\n{}", t.bold("Large skill bodies (loaded on demand)"));
        outln!("  Consider moving reference material into files read only when needed.");
        for skill in heavy_skills.iter().take(finding_limit) {
            outln!(
                "  {:>6} tok   {}",
                fmt_compact(skill.body_tokens),
                display_path(&skill.path, &home)
            );
        }
    }
    if [large_rules.len(), overlaps.len(), heavy_skills.len()]
        .into_iter()
        .any(|count| count > finding_limit)
    {
        outln!("  Use --all to see the remaining findings.");
    }

    outln!(
        "\n{}",
        t.bold(&format!(
            "Skills metadata ({} enabled skills, {} tok frontmatter):",
            skills.len(),
            fmt_compact(skills_tokens)
        ))
    );
    if !disabled_plugins.is_empty() {
        outln!(
            "  (skipped {} disabled plugins: {})",
            disabled_plugins.len(),
            escape_controls(&disabled_plugins.join(", "))
        );
    }
    if skill_scan.skipped_manual > 0 || skill_scan.skipped_excluded > 0 {
        let mut notes = Vec::new();
        if skill_scan.skipped_manual > 0 {
            notes.push(format!(
                "{} user-only (disable-model-invocation)",
                skill_scan.skipped_manual
            ));
        }
        if skill_scan.skipped_excluded > 0 {
            notes.push(format!(
                "{} excluded via skills.json",
                skill_scan.skipped_excluded
            ));
        }
        outln!("  (skipped {})", notes.join(", "));
    }
    if skills.is_empty() {
        outln!("  (none detected)");
    } else {
        let mut by_src: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        for s in &skills {
            let entry = by_src.entry(s.source.as_str()).or_default();
            entry.0 += 1;
            entry.1 += s.tokens;
        }
        let mut src_rows: Vec<(&str, usize, usize)> = by_src
            .into_iter()
            .map(|(src, (cnt, tok))| (src, cnt, tok))
            .collect();
        src_rows.sort_by_key(|r| std::cmp::Reverse(r.2));

        outln!("  By source:");
        for (src, cnt, tok) in src_rows {
            outln!(
                "    {:<28} {:>3} skills  {:>6} tok",
                escape_controls(src),
                cnt,
                fmt_compact(tok)
            );
        }

        outln!("  Skills:");
        let skill_cap = if opts.all { skills.len() } else { 8 };
        for s in skills.iter().take(skill_cap) {
            outln!(
                "    {:<28} {:>6} tok   {}",
                escape_controls(&s.source),
                fmt_compact(s.tokens),
                escape_controls(&s.name)
            );
        }
        if !opts.all && skills.len() > 8 {
            outln!(
                "    ... +{} more skills (use --all to list all)",
                skills.len() - 8
            );
        }
    }

    outln!(
        "\n{}",
        t.bold(&format!("MCP servers ({} configured):", probed.len()))
    );
    if probed.is_empty() {
        outln!("  (none detected)");
    } else {
        for (srv, probe) in &probed {
            let src = display_path(&srv.source, &home);
            let name = escape_controls(&srv.name);
            match probe {
                Some(p) => {
                    let tools = p
                        .tools_count
                        .map_or("-".to_string(), |n| format!("{n} tools"));
                    let tok = p
                        .schema_tokens
                        .map_or("-".to_string(), |n| format!("{} tok", fmt_compact(n)));
                    outln!(
                        "  {:<12} {:<20} {:>9}  {:>9}  [{}]  ({src})",
                        srv.agent,
                        name,
                        tools,
                        tok,
                        escape_controls(&p.status)
                    );
                }
                None => {
                    let kind = match &srv.transport {
                        McpTransport::Stdio { command, .. } => format!("stdio: {command}"),
                        McpTransport::Remote { .. } => "remote".to_string(),
                    };
                    let kind = escape_controls(&kind);
                    outln!("  {:<12} {name:<20} {kind:<22} ({src})", srv.agent);
                }
            }
        }
        if !opts.probe_mcp {
            outln!(
                "  Tip: run `trm audit --context --probe-mcp` to measure exact MCP schema tokens."
            );
        }
    }

    if !not_started.is_empty() {
        outln!(
            "\n{}",
            t.bold("Not started: servers defined by project files")
        );
        for entry in &not_started {
            outln!("{entry}");
        }
        outln!("  These commands run as you. Read one, then allow it: --approve-mcp <name>");
    }

    if !top_tools.is_empty() {
        outln!("\n{}", t.bold("Top heaviest MCP tools:"));
        let tool_cap = if opts.all { top_tools.len() } else { 10 };
        for (name, tok) in top_tools.iter().take(tool_cap) {
            outln!("  {:>6} tok   {}", fmt_compact(*tok), escape_controls(name));
        }
    }

    Ok(())
}

/// A path as the text report shows it.
fn display_path(path: &str, home: &Path) -> String {
    let h = home.to_string_lossy();
    if !h.is_empty() && path.starts_with(h.as_ref()) {
        escape_controls(&format!("~{}", &path[h.len()..]))
    } else {
        escape_controls(path)
    }
}

fn readers_json(readers: &[&str]) -> String {
    let names: Vec<String> = readers.iter().map(|agent| json_string(agent)).collect();
    format!("[{}]", names.join(", "))
}

#[allow(clippy::too_many_arguments)]
fn print_json(
    total_tokens: usize,
    rules_tokens: usize,
    skills_tokens: usize,
    mcp_tokens: usize,
    unmeasured: Unmeasured,
    agent_taxes: &[AgentTax],
    rules: &[RuleItem],
    skills: &[SkillItem],
    disabled_plugins: &[String],
    probed: &[(McpServerConfig, Option<McpProbeResult>)],
    top_tools: &[(String, usize)],
    large_rules: &[&RuleItem],
    overlaps: &[RuleOverlap<'_>],
    heavy_skills: &[&SkillItem],
    show_all: bool,
) -> Result<(), String> {
    outln!("{{");
    outln!("  \"total_tokens_est\": {total_tokens},");
    outln!("  \"rules_tokens_est\": {rules_tokens},");
    outln!("  \"skills_tokens_est\": {skills_tokens},");
    outln!("  \"mcp_tokens_est\": {mcp_tokens},");
    outln!("  \"mcp_unmeasured_servers\": {},", unmeasured.total());
    outln!("  \"mcp_not_started_servers\": {},", unmeasured.not_started);
    outln!("  \"mcp_remote_servers\": {},", unmeasured.remote);
    outln!("  \"mcp_failed_servers\": {},", unmeasured.failed);
    outln!("  \"by_agent\": [");
    for (i, a) in agent_taxes.iter().enumerate() {
        let comma = if i + 1 < agent_taxes.len() { "," } else { "" };
        outln!(
            "    {{\"agent\": {}, \"rules_tokens_est\": {}, \"skills_tokens_est\": {}, \"mcp_tokens_est\": {}, \"total_tokens_est\": {}}}{comma}",
            json_string(a.agent),
            a.rules_tok,
            a.skills_tok,
            a.mcp_tok,
            a.total(),
        );
    }
    outln!("  ],");
    outln!("  \"rules\": [");
    for (i, r) in rules.iter().enumerate() {
        let comma = if i + 1 < rules.len() { "," } else { "" };
        outln!(
            "    {{\"agent\": {}, \"path\": {}, \"bytes\": {}, \"tokens_est\": {}, \"has_trm\": {}, \"read_by\": {}}}{comma}",
            json_string(&r.agent),
            json_string(&r.path),
            r.bytes,
            r.tokens,
            r.has_trm,
            readers_json(&r.readers),
        );
    }
    outln!("  ],");
    let disabled_json: Vec<String> = disabled_plugins.iter().map(|s| json_string(s)).collect();
    outln!("  \"disabled_plugins\": [{}],", disabled_json.join(", "));
    outln!("  \"skills_count\": {},", skills.len());
    let skill_limit = if show_all {
        skills.len()
    } else {
        skills.len().min(20)
    };
    outln!("  \"skills\": [");
    for (i, s) in skills.iter().take(skill_limit).enumerate() {
        let comma = if i + 1 < skill_limit { "," } else { "" };
        outln!(
            "    {{\"agent\": {}, \"source\": {}, \"name\": {}, \"bytes\": {}, \"tokens_est\": {}, \"read_by\": {}}}{comma}",
            json_string(&s.agent),
            json_string(&s.source),
            json_string(&s.name),
            s.bytes,
            s.tokens,
            readers_json(&s.readers),
        );
    }
    outln!("  ],");
    let finding_limit = if show_all { usize::MAX } else { 10 };
    let large_rule_json = large_rules
        .iter()
        .take(finding_limit)
        .map(|r| {
            format!(
                "{{\"path\": {}, \"tokens_est\": {}}}",
                json_string(&r.path),
                r.tokens
            )
        })
        .collect::<Vec<_>>();
    let overlap_json = overlaps.iter().take(finding_limit).map(|r| format!(
        "{{\"global_path\": {}, \"global_line\": {}, \"repo_path\": {}, \"repo_line\": {}, \"shared_tokens_est\": {}}}",
        json_string(&r.global.path), r.global_line, json_string(&r.repo.path), r.repo_line, r.tokens
    )).collect::<Vec<_>>();
    let heavy_skill_json = heavy_skills
        .iter()
        .take(finding_limit)
        .map(|s| {
            format!(
                "{{\"name\": {}, \"path\": {}, \"body_tokens_est\": {}}}",
                json_string(&s.name),
                json_string(&s.path),
                s.body_tokens
            )
        })
        .collect::<Vec<_>>();
    outln!("  \"large_rule_files\": [{}],", large_rule_json.join(", "));
    outln!("  \"repeated_rule_blocks\": [{}],", overlap_json.join(", "));
    outln!(
        "  \"heavy_skill_bodies\": [{}],",
        heavy_skill_json.join(", ")
    );
    outln!("  \"mcp_servers\": [");
    for (i, (srv, probe)) in probed.iter().enumerate() {
        let comma = if i + 1 < probed.len() { "," } else { "" };
        let tools_json = probe
            .as_ref()
            .and_then(|p| p.tools_count)
            .map_or("null".into(), |n| n.to_string());
        let tok_json = probe
            .as_ref()
            .and_then(|p| p.schema_tokens)
            .map_or("null".into(), |n| n.to_string());
        let status_json = probe
            .as_ref()
            .map_or("null".into(), |p| json_string(&p.status));
        outln!(
            "    {{\"agent\": {}, \"name\": {}, \"source\": {}, \"tools\": {tools_json}, \"schema_tokens_est\": {tok_json}, \"status\": {status_json}, \"read_by\": {}}}{comma}",
            json_string(&srv.agent),
            json_string(&srv.name),
            json_string(&srv.source),
            readers_json(&srv.readers),
        );
    }
    outln!("  ],");
    let tool_limit = if show_all {
        top_tools.len()
    } else {
        top_tools.len().min(15)
    };
    outln!("  \"top_mcp_tools\": [");
    for (i, (name, tok)) in top_tools.iter().take(tool_limit).enumerate() {
        let comma = if i + 1 < tool_limit { "," } else { "" };
        outln!(
            "    {{\"tool\": {}, \"tokens_est\": {tok}}}{comma}",
            json_string(name)
        );
    }
    outln!("  ]");
    outln!("}}");
    Ok(())
}
