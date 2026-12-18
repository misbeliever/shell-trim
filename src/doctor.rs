use std::fs;
use std::path::PathBuf;

use crate::config::Config;
use crate::style::Theme;

fn agent_rule_files(home: &std::path::Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        ("codex", home.join(".codex/AGENTS.md")),
        ("agy", home.join(".gemini/config/GEMINI.md")),
        ("claude", home.join(".claude/CLAUDE.md")),
        ("copilot", home.join(".copilot/copilot-instructions.md")),
        ("pi", home.join(".pi/agent/AGENTS.md")),
        ("cursor", home.join(".cursor/rules/trm.mdc")),
    ]
}

fn rule_status(agent: &str, path: &std::path::Path) -> &'static str {
    use crate::install::{RuleBlock, rule_block_state};
    if !path.exists() {
        return "not_installed";
    }
    let Ok(content) = fs::read_to_string(path) else {
        return "unreadable";
    };
    match rule_block_state(agent, &content) {
        RuleBlock::Missing => "no_block",
        RuleBlock::Current => "installed",
        RuleBlock::Stale => "stale",
        RuleBlock::Damaged => "needs_fix",
    }
}

/// The permission mode Claude Code starts in, as set in its settings.
fn claude_default_mode(settings: &std::path::Path) -> Option<String> {
    let text = fs::read_to_string(settings).ok()?;
    let json = crate::json::JsonParser::parse(&text).ok()?;
    let mode = json.get("permissions")?.get("defaultMode")?.as_str()?;
    Some(mode.to_string())
}

pub fn installed_agents() -> Vec<(&'static str, &'static str)> {
    let home = Config::home_dir();
    agent_rule_files(&home)
        .into_iter()
        .map(|(agent, path)| match rule_status(agent, &path) {
            // Present, though out of date: what the report records is whether a block exists
            "stale" => (agent, "installed"),
            status => (agent, status),
        })
        .collect()
}

/// Each agent with a rule block and the estimated tokens that block holds.
pub fn rule_block_costs() -> Vec<(&'static str, usize)> {
    agent_rule_files(&Config::home_dir())
        .into_iter()
        .filter_map(|(agent, path)| Some((agent, rule_tokens(&path)?)))
        .collect()
}

fn rule_tokens(path: &std::path::Path) -> Option<usize> {
    crate::install::installed_rule_tokens(&fs::read_to_string(path).ok()?)
}

pub fn run() -> Result<(), String> {
    let t = Theme::detect();
    let home = Config::home_dir();

    outln!(
        "{}",
        t.header_rule("trm doctor", "environment & rules health check")
    );

    // 1. Dependencies in PATH
    outln!("\n{}", t.bold("Binaries:"));
    for bin in ["trm", "rg", "git", "swift", "cargo"] {
        // An older trm earlier on PATH keeps agents on it after an upgrade
        let copies = if bin == "trm" {
            crate::install::path_copies(bin)
        } else {
            Vec::new()
        };
        if copies.len() > 1 {
            outln!(
                "  [{}] trm  {} copies of trm on PATH; agents and the hook run the first:",
                t.amber("fix"),
                copies.len()
            );
            for copy in &copies {
                outln!("        {}", copy.display());
            }
            outln!("        Remove the ones you do not use, such as an old build in ~/.cargo/bin.");
            continue;
        }
        let ok = crate::install::on_path(bin);
        let badge = if ok { t.green("ok ") } else { t.amber("n/a") };
        outln!("  [{badge}] {bin}");
        if bin == "rg" && !ok {
            outln!("        {}", crate::install::RIPGREP_HINT);
        }
    }

    // 2. Agent rule files
    outln!("\n{}", t.bold("Agent Rules:"));
    for (agent, path) in agent_rule_files(&home) {
        let cost = rule_tokens(&path).map_or_else(String::new, |tokens| {
            format!(" (about {tokens} tokens in context)")
        });
        match rule_status(agent, &path) {
            "not_installed" => outln!("  [{}] {:<12} not installed", t.dim("---"), agent),
            "unreadable" => outln!("  [{}] {:<12} unreadable", t.red("err"), agent),
            "stale" => outln!(
                "  [{}] {:<12} out of date — run 'trm install'{cost}",
                t.amber("fix"),
                agent
            ),
            "installed" => outln!(
                "  [{}] {:<12} installed cleanly{cost}",
                t.green("ok "),
                agent
            ),
            "needs_fix" => outln!(
                "  [{}] {:<12} damaged trm markers — 'trm install' will not edit this file; fix them by hand",
                t.red("err"),
                agent
            ),
            _ => outln!(
                "  [{}] {:<12} file exists, no trm block — run 'trm install'",
                t.amber("off"),
                agent
            ),
        }
    }

    let hook_path = home.join(".claude/hooks/trm-rewrite.sh");
    if hook_path.exists() {
        if crate::sys::is_executable_file(&hook_path) {
            outln!(
                "  [{}] {:<22} script installed and executable",
                t.green("ok "),
                "claude hook"
            );
        } else {
            outln!(
                "  [{}] {:<22} script installed but not executable — run 'trm install --hook'",
                t.amber("fix"),
                "claude hook"
            );
        }
    } else {
        outln!(
            "  [{}] {:<22} script not installed (optional: 'trm install --hook')",
            t.dim("---"),
            "claude hook"
        );
    }

    let claude_settings_path = home.join(".claude/settings.json");
    match crate::install::claude_hook_configured(&claude_settings_path, &hook_path) {
        Ok(true) => {
            outln!(
                "  [{}] {:<22} configured for PreToolUse/Bash in settings.json",
                t.green("ok "),
                "claude hook settings"
            );
            let auto = claude_default_mode(&claude_settings_path).as_deref() == Some("auto");
            outln!(
                "  [{}] {:<22} {}",
                t.dim("inf"),
                "claude hook modes",
                if auto {
                    "in Auto (your default) only cargo, swift and git diff/show/log are rewritten"
                } else {
                    "rewrites in Manual, Accept edits and Plan; in Auto only cargo, swift and git diff/show/log"
                }
            );
        }
        Ok(false) => outln!(
            "  [{}] {:<22} not configured for PreToolUse/Bash — run 'trm install --hook'",
            t.dim("---"),
            "claude hook settings"
        ),
        Err(error) => outln!(
            "  [{}] {:<22} cannot verify settings: {error}",
            t.amber("fix"),
            "claude hook settings"
        ),
    }

    let agy_hooks_path = home.join(".gemini/config/hooks.json");
    if agy_hooks_path.exists()
        && fs::read_to_string(&agy_hooks_path).is_ok_and(|s| s.contains("trm-rewrite"))
    {
        outln!(
            "  [{}] {:<12} active in ~/.gemini/config/hooks.json",
            t.green("ok "),
            "agy hook"
        );
    } else {
        outln!(
            "  [{}] {:<12} not installed (optional: 'trm install --hook --only agy')",
            t.dim("---"),
            "agy hook"
        );
    }

    // 3. Config & telemetry
    outln!("\n{}", t.bold("Config & Telemetry:"));
    let cfg_path = Config::path();
    let cfg = Config::load();
    if cfg_path.exists() {
        outln!(
            "  [{}] config: {} (outline>{}L, rg max={}/{})",
            t.green("ok "),
            cfg_path.display(),
            cfg.outline_lines,
            cfg.rg_max_total,
            cfg.rg_per_file
        );
    } else {
        outln!(
            "  [{}] config: defaults (outline>{}L, rg max={}/{}) — optional {}",
            t.dim("def"),
            cfg.outline_lines,
            cfg.rg_max_total,
            cfg.rg_per_file,
            cfg_path.display()
        );
    }

    let log_path = home.join(".local/share/trm/events.jsonl");
    if log_path.exists() {
        let lines = fs::read_to_string(&log_path)
            .map(|s| s.lines().count())
            .unwrap_or(0);
        outln!(
            "  [{}] telemetry: {} ({lines} events)",
            t.green("ok "),
            log_path.display()
        );
    } else {
        outln!(
            "  [{}] telemetry: not created yet ({})",
            t.dim("---"),
            log_path.display()
        );
    }

    Ok(())
}
