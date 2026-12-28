use std::fs;

use crate::config::Config;
use crate::install::{Agent, CLAUDE_HOOK_SCRIPT, HookRun, agents, claude_hook_state};
use crate::style::{Theme, escape_controls, truncate_chars};

/// A file that is no config at all would fill the screen.
const MAX_PROBLEMS: usize = 10;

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
    agents()
        .into_iter()
        .map(|agent| match rule_status(agent.name, &agent.rules) {
            // Present, though out of date: what the report records is whether a block exists
            "stale" => (agent.name, "installed"),
            status => (agent.name, status),
        })
        .collect()
}

/// Each agent with a rule block and the estimated tokens that block holds.
pub fn rule_block_costs() -> Vec<(&'static str, usize)> {
    agents()
        .into_iter()
        .filter_map(|agent| Some((agent.name, rule_tokens(&agent.rules)?)))
        .collect()
}

fn rule_tokens(path: &std::path::Path) -> Option<usize> {
    crate::install::installed_rule_tokens(&fs::read_to_string(path).ok()?)
}

/// Says that Claude Code's commands are rewritten only when every part of the hook is there.
fn report_claude_hook(t: &Theme) -> Result<(), String> {
    let line = |badge: String, label: &str, text: &str| {
        crate::output::line(format_args!("  [{badge}] {label:<22} {text}"))
    };
    let (settings_path, script_path) = crate::install::claude_hook_paths();
    let state = claude_hook_state(&settings_path, &script_path);
    let run = state.as_ref().ok().and_then(|state| state.run);

    let script = fs::read(&script_path).ok();
    let script_ok = script.as_deref() == Some(CLAUDE_HOOK_SCRIPT.as_bytes())
        && crate::sys::is_executable_file(&script_path);
    let (badge, text) = if script_ok {
        (t.green("ok "), "script installed and executable")
    } else if script_path.exists() {
        let text = if script.as_deref() == Some(CLAUDE_HOOK_SCRIPT.as_bytes()) {
            "script installed but not executable — run 'trm install --hook'"
        } else {
            "script is not the one this trm installs — run 'trm install --hook'"
        };
        (t.amber("fix"), text)
    } else if run == Some(HookRun::Script) {
        let text = "settings.json runs a script that is missing — run 'trm install --hook'";
        (t.amber("fix"), text)
    } else if matches!(run, Some(HookRun::Direct | HookRun::Program)) {
        let text = "no script: settings.json runs 'trm hook claude' itself";
        (t.dim("---"), text)
    } else {
        let text = "script not installed (optional: 'trm install --hook')";
        (t.dim("---"), text)
    };
    line(badge, "claude hook", text)?;

    let label = "claude hook settings";
    let fix = |text: &str| line(t.amber("fix"), label, text);
    let state = match state {
        Ok(state) => state,
        Err(error) => {
            return fix(&format!("cannot verify settings: {error}"));
        }
    };
    if state.disabled && state.named {
        return fix("\"disableAllHooks\" in settings.json turns every hook off");
    }
    if state.gone {
        return fix(
            "settings.json names trm by a path that is gone, relative or in a folder not in use — run 'trm install --hook'",
        );
    }
    let Some(run) = run else {
        let (badge, text) = if state.elsewhere {
            let text = "trm's hook is under a matcher other than Bash — run 'trm install --hook'";
            (t.amber("fix"), text)
        } else if state.named {
            let text = "settings.json names trm's hook in an entry trm does not know — see /hooks";
            (t.amber("fix"), text)
        } else {
            let text = "not configured for PreToolUse/Bash — run 'trm install --hook'";
            (t.dim("---"), text)
        };
        return line(badge, label, text);
    };
    // Only an entry with the full path of `trm` does without it
    if run != HookRun::Program && !crate::install::on_path("trm") {
        return fix("configured, but it runs 'trm', which is not on PATH");
    }
    let text = "configured for PreToolUse/Bash in settings.json";
    line(t.green("ok "), label, text)?;
    if run == HookRun::Script && !script_ok {
        return Ok(());
    }
    let auto = claude_default_mode(&settings_path).as_deref() == Some("auto");
    let text = if auto {
        "in Auto (your default) only cargo, swift and git diff/show/log are rewritten"
    } else {
        "rewrites in Manual, Accept edits and Plan; in Auto only cargo, swift and git diff/show/log"
    };
    line(t.dim("inf"), "claude hook modes", text)
}

fn report_agy_hook(t: &Theme) -> Result<(), String> {
    let path = crate::install::agy_hooks_path();
    let (badge, text) = match crate::install::agy_hook_current(&path) {
        Ok(Some(true)) if !crate::install::on_path("trm") => {
            let text = "installed, but it runs 'trm', which is not on PATH".to_string();
            (t.amber("fix"), text)
        }
        Ok(Some(true)) => {
            let text = "active in ~/.gemini/config/hooks.json".to_string();
            (t.green("ok "), text)
        }
        Ok(Some(false)) => {
            let text = "the entry in ~/.gemini/config/hooks.json is not the one this trm installs — run 'trm install --hook --only agy'";
            (t.amber("fix"), text.to_string())
        }
        Ok(None) => {
            let text = "not installed (optional: 'trm install --hook --only agy')".to_string();
            (t.dim("---"), text)
        }
        Err(error) => (t.amber("fix"), format!("cannot verify hooks: {error}")),
    };
    outln!("  [{badge}] {:<12} {text}", "agy hook");
    Ok(())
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
    for Agent {
        name: agent,
        rules: path,
        ..
    } in agents()
    {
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

    report_claude_hook(&t)?;
    report_agy_hook(&t)?;

    // 3. Config & telemetry
    outln!("\n{}", t.bold("Config & Telemetry:"));
    let cfg_path = Config::path();
    let cfg = Config::load();
    let values = format!(
        "outline>{}L, rg max={}/{}",
        cfg.outline_lines, cfg.rg_max_total, cfg.rg_per_file
    );
    match Config::problems() {
        Ok(Some(problems)) => {
            let badge = if problems.is_empty() {
                t.green("ok ")
            } else {
                t.amber("fix")
            };
            outln!("  [{badge}] config: {} ({values})", cfg_path.display());
            for problem in problems.iter().take(MAX_PROBLEMS) {
                let problem = escape_controls(problem);
                let problem = truncate_chars(&problem, 200).unwrap_or(problem);
                outln!("        {problem}");
            }
            if problems.len() > MAX_PROBLEMS {
                outln!("        and {} more", problems.len() - MAX_PROBLEMS);
            }
        }
        Ok(None) => outln!(
            "  [{}] config: defaults ({values}) — optional {}",
            t.dim("def"),
            cfg_path.display()
        ),
        Err(_) if cfg_path.starts_with(&home) && !Config::has_home() => outln!(
            "  [{}] config: defaults ({values}), because HOME names no folder",
            t.amber("fix")
        ),
        Err(error) => outln!(
            "  [{}] config: {} cannot be read, so its settings have no effect: {error}",
            t.amber("fix"),
            cfg_path.display()
        ),
    }

    let log_path = crate::telemetry::primary_log_path();
    let lines = crate::telemetry::recorded_events();
    if log_path.starts_with(&home) && !Config::has_home() {
        outln!(
            "  [{}] telemetry: nothing is recorded, because HOME names no folder",
            t.dim("---")
        );
    } else if lines > 0 || log_path.exists() {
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
