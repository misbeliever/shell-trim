use crate::audit::AuditSummary;
use crate::context_audit::ContextSnapshot;
use crate::style::{
    self, Cell, Theme, escape_controls, pad_right, plain_width, split_at_width, truncate_ansi,
};
use crate::telemetry::{self, StatsSnapshot};

use super::render::join_columns;

pub(super) fn render_overview_tab(
    t: &Theme,
    w: usize,
    bar_w: usize,
    name_w: usize,
    stats: &StatsSnapshot,
    aud: Option<&AuditSummary>,
    body: &mut Vec<String>,
) {
    body.push(t.dim("Estimated tool-output reduction · tokens estimated from bytes"));
    if let Some(median) = stats.median_reduction {
        body.push(t.dim(&format!(
            "Median gross reduction: {median:.1} tok ({} sized calls)",
            stats.sized_calls
        )));
    }
    if stats.rg_all_calls > 0 {
        let share = stats.rg_all_raw_share_pct.map_or_else(
            || "output size unknown".into(),
            |share| format!("{share:.1}% of recorded raw output"),
        );
        body.push(t.dim(&format!("rg --all calls: {} · {share}", stats.rg_all_calls)));
        if let Some(pct) = stats.net_pct_without_rg_all {
            body.push(t.dim(&format!("Net reduction without rg --all: {pct:.1}%")));
        }
    }
    body.push(String::new());
    let mut left_col = Vec::new();
    left_col.push(t.bold("Tool output and savings by command:"));
    if stats.by_cmd.is_empty() {
        left_col.push(t.dim("  No trm telemetry in this window."));
    } else {
        let mut rows_v: Vec<_> = stats.by_cmd.iter().collect();
        rows_v.sort_by_key(|a| std::cmp::Reverse(a.1.raw_tokens));
        let headers: &[(&str, bool)] = &[
            ("cmd", false),
            ("calls", true),
            ("raw_tok", true),
            ("out_tok", true),
            ("miss", true),
            ("output saved %", false),
        ];
        let table_rows: Vec<Vec<Cell>> = rows_v
            .into_iter()
            .map(|(cmd, b)| {
                let net =
                    (b.raw_tokens as isize - b.out_tokens as isize) - b.wasted_tokens as isize;
                let p = if b.raw_tokens == 0 {
                    0.0
                } else {
                    (net as f64 / b.raw_tokens as f64) * 100.0
                };
                let p_plain = format!("{p:>5.1}%");
                let net_cell = Cell::styled(
                    format!("{} {}", t.pct_color(p, &p_plain), t.bar(p, bar_w)),
                    p_plain.chars().count() + 1 + bar_w,
                    false,
                );
                vec![
                    Cell::left(cmd.clone()),
                    Cell::right(b.reads.to_string()),
                    Cell::right(style::fmt_compact(b.raw_tokens)),
                    Cell::right(style::fmt_compact(b.out_tokens)),
                    Cell::right(b.misses.to_string()),
                    net_cell,
                ]
            })
            .collect();
        left_col.extend(style::render_table(t, headers, &table_rows));
    }

    let right_col = match aud {
        Some(audit) => adoption_column(t, w, name_w, bar_w, audit),
        None => vec![t.dim("Loading audit…")],
    };
    let left_w = left_col
        .iter()
        .map(|l| style::visible_width(l))
        .max()
        .unwrap_or(0);
    let right_w = right_col
        .iter()
        .map(|l| style::visible_width(l))
        .max()
        .unwrap_or(0);
    if w >= 108 && left_w + right_w + 3 <= w {
        body.extend(join_columns(&left_col, &right_col, left_w, 3));
    } else {
        body.extend(left_col);
        body.push(String::new());
        body.extend(right_col);
    }
}

fn audit_time(audit: &AuditSummary) -> String {
    format!(
        "Audit at {:02}:{:02}:{:02} UTC",
        audit.as_of / 3600 % 24,
        audit.as_of / 60 % 60,
        audit.as_of % 60
    )
}

fn adoption_column(
    t: &Theme,
    w: usize,
    name_w: usize,
    bar_w: usize,
    aud: &AuditSummary,
) -> Vec<String> {
    let col_name_w = if w >= 108 { 24 } else { name_w };
    let mut right_col = Vec::new();
    right_col.push(t.bold("Command adoption by agent/model:"));
    right_col.push(t.dim(&audit_time(aud)));
    if aud.exact > 0 {
        right_col.push(t.dim(&format!("Exact output outside adoption: {}", aud.exact)));
    }
    if aud.git_checks > 0 {
        right_col.push(t.dim(&format!("Git checks outside adoption: {}", aud.git_checks)));
    }
    if aud.compressed > 0 {
        right_col.push(t.dim(&format!(
            "Compressed Codex logs, not read: {}",
            aud.compressed
        )));
    }
    if aud.by_model.is_empty() {
        right_col.push(t.dim("  No agent session logs found in this window."));
    } else {
        let col_bar_w = if w >= 108 { 10 } else { bar_w };
        let headers: &[(&str, bool)] =
            &[("agent/model", false), ("trm/tot", true), ("adopt%", false)];
        let table_rows: Vec<Vec<Cell>> = aud
            .by_model
            .iter()
            .map(|(name, adopted, total, p)| {
                let p_plain = format!("{p:>5.1}%");
                let bar_cell = Cell::styled(
                    format!("{} {}", t.pct_color(*p, &p_plain), t.bar(*p, col_bar_w)),
                    p_plain.chars().count() + 1 + col_bar_w,
                    false,
                );
                vec![
                    Cell::left(truncate_ansi(&escape_controls(name), col_name_w)),
                    Cell::right(format!("{adopted}/{total}")),
                    bar_cell,
                ]
            })
            .collect();
        right_col.extend(style::render_table(t, headers, &table_rows));
    }
    // Pipelines are not in adoption: say how many there are, and of what form
    if aud.piped.total() > 0 {
        let width = right_col
            .iter()
            .map(|l| style::visible_width(l))
            .max()
            .unwrap_or(0)
            .max(34)
            .max(col_name_w);
        right_col.push(String::new());
        right_col.push(t.bold(&format!(
            "Piped commands, not in adoption ({}):",
            aud.piped.total()
        )));
        for line in aud.piped.breakdown(Some(3)) {
            right_col.push(t.dim(&format!("  {}", truncate_ansi(&line, width - 2))));
        }
    }

    right_col
}

pub(super) fn render_agents_tab(
    t: &Theme,
    bar_w: usize,
    name_w: usize,
    stats: &StatsSnapshot,
    body: &mut Vec<String>,
) {
    body.push(t.bold("Tool output and savings by agent:"));
    let headers_a: &[(&str, bool)] = &[
        ("agent", false),
        ("calls", true),
        ("raw_tok", true),
        ("out_tok", true),
        ("miss", true),
        ("output saved %", false),
    ];
    let rows_a: Vec<Vec<Cell>> = stats
        .by_agent
        .iter()
        .map(|(agent, b)| {
            let net = (b.raw_tokens as isize - b.out_tokens as isize) - b.wasted_tokens as isize;
            let p = if b.raw_tokens == 0 {
                0.0
            } else {
                (net as f64 / b.raw_tokens as f64) * 100.0
            };
            let p_plain = format!("{p:>5.1}%");
            let bar_cell = Cell::styled(
                format!("{} {}", t.pct_color(p, &p_plain), t.bar(p, bar_w)),
                p_plain.chars().count() + 1 + bar_w,
                false,
            );
            vec![
                Cell::left(agent.clone()),
                Cell::right(b.reads.to_string()),
                Cell::right(style::fmt_compact(b.raw_tokens)),
                Cell::right(style::fmt_compact(b.out_tokens)),
                Cell::right(b.misses.to_string()),
                bar_cell,
            ]
        })
        .collect();
    body.extend(style::render_table(t, headers_a, &rows_a));

    body.push(String::new());
    body.push(t.bold("TRM events by provider/model (includes piped runs)"));
    let headers_m: &[(&str, bool)] = &[
        ("provider/model", false),
        ("events", true),
        ("saved", true),
        ("output saved %", false),
    ];
    let rows_m: Vec<Vec<Cell>> = stats
        .by_model
        .iter()
        .map(|(model, b)| {
            let net = (b.raw_tokens as isize - b.out_tokens as isize) - b.wasted_tokens as isize;
            let p = if b.raw_tokens == 0 {
                0.0
            } else {
                (net as f64 / b.raw_tokens as f64) * 100.0
            };
            let p_plain = format!("{p:>5.1}%");
            let bar_cell = Cell::styled(
                format!("{} {}", t.pct_color(p, &p_plain), t.bar(p, bar_w)),
                p_plain.chars().count() + 1 + bar_w,
                false,
            );
            vec![
                Cell::left(truncate_ansi(&escape_controls(model), name_w)),
                Cell::right(b.reads.to_string()),
                Cell::right(style::fmt_compact_signed(net)),
                bar_cell,
            ]
        })
        .collect();
    body.extend(style::render_table(t, headers_m, &rows_m));
}

pub(super) fn render_misses_tab(
    t: &Theme,
    w: usize,
    stats: &StatsSnapshot,
    aud: Option<&AuditSummary>,
    body: &mut Vec<String>,
) {
    body.push(t.bold("Possible trim misses (recent retries):"));
    let now = telemetry::now_secs();
    let unlisted = stats.unlisted_misses();
    if stats.recent_misses.is_empty() && unlisted.is_none() {
        body.push(t.green("  None detected in this window."));
    } else {
        for (ts, text) in &stats.recent_misses {
            let m = format!("{:>7} {text}", telemetry::fmt_age(*ts, now));
            body.push(format!(
                "  {} {}",
                t.dim("?"),
                truncate_ansi(&escape_controls(&m), w.saturating_sub(6))
            ));
        }
        if let Some(note) = unlisted {
            body.push(format!("  {}", t.dim(&note)));
        }
    }
    body.push(String::new());
    if let Some(aud) = aud {
        let latest = if aud.bypass_samples.len() > 100 {
            ", latest 100".to_string()
        } else {
            String::new()
        };
        body.push(t.bold(&format!("Detected bypasses (from session logs{latest}):")));
        body.push(t.dim(&audit_time(aud)));
        if aud.bypass_samples.is_empty() {
            body.push(t.green("  No bypasses detected in this window."));
        } else {
            for sample in aud.bypass_samples.iter().rev().take(100) {
                let age = sample
                    .ts
                    .map(|ts| format!("{:>7} ", telemetry::fmt_age(ts, now)))
                    .unwrap_or_default();
                let cmd = truncate_ansi(&sample.cmd, crate::audit::COMMAND_CHARS);
                let b = format!(
                    "{age}[{}/{}] ({}) {}",
                    sample.agent, sample.model, sample.kind, cmd
                );
                body.push(format!(
                    "  {} {}",
                    t.amber("!"),
                    truncate_ansi(&escape_controls(&b), w.saturating_sub(6))
                ));
            }
        }
    } else {
        body.push(t.dim("Detected bypasses: Loading audit…"));
    }
    body.push(String::new());
    body.push(t.bold(&format!(
        "Large untrimmed automatic outputs (>= {} tokens):",
        telemetry::LARGE_PASSTHROUGH_MIN_TOKENS
    )));
    if stats.large_passthroughs.is_empty() {
        body.push(t.green("  No recent large outputs passed through untrimmed."));
    } else {
        let now = telemetry::now_secs();
        let max_line = w.saturating_sub(6);
        let rows = &stats.large_passthroughs;
        for lp in rows.iter().take(100) {
            let age = telemetry::fmt_age(lp.ts, now);
            let prefix = format!(
                "{:>7} {:>6} tok  [{}:{}]  ",
                age,
                style::fmt_compact(lp.raw_tokens),
                escape_controls(&lp.cmd),
                escape_controls(&lp.lang)
            );
            let path_budget = max_line.saturating_sub(plain_width(&prefix)).max(16);
            let target = compact_target(&escape_controls(&lp.path), path_budget);
            let line = format!("{prefix}{target}");
            body.push(format!(
                "  {} {}",
                t.amber("·"),
                truncate_ansi(&line, max_line)
            ));
        }
        if rows.len() > 100 {
            body.push(t.dim(&format!("  {} older ones not shown", rows.len() - 100)));
        }
    }
}

pub(super) fn render_live_tab(
    t: &Theme,
    w: usize,
    paused: bool,
    stats: &StatsSnapshot,
    body: &mut Vec<String>,
) {
    let hdr = if paused {
        "Live events. Paused. Press 'p' to resume."
    } else {
        "Live events. Refreshes every 2s. Press 'p' to pause."
    };
    body.push(t.bold(hdr));
    if stats.recent_events.len() < stats.events_count {
        body.push(t.dim(&format!(
            "  The latest {} of {} events in this window.",
            stats.recent_events.len(),
            stats.events_count
        )));
    }
    if stats.recent_events.is_empty() {
        body.push(t.dim("  No trm events in this window."));
    } else {
        let now = telemetry::now_secs();
        let (agent_w, mode_w) = if w < 95 {
            (20usize, 12usize)
        } else if w < 130 {
            (30usize, 14usize)
        } else {
            (36usize, 14usize)
        };
        let fixed_w = 35 + agent_w + mode_w;
        let target_w = w.saturating_sub(fixed_w).max(16);
        for (ts, agent, mode, path, rtok, otok) in &stats.recent_events {
            let [agent, mode, path] = [agent, mode, path].map(|text| escape_controls(text));
            let path = path.as_str();
            let saved = *rtok as isize - *otok as isize;
            let p = if *rtok == 0 {
                0.0
            } else {
                (saved as f64 / *rtok as f64) * 100.0
            };
            let age = telemetry::fmt_age(*ts, now);
            let continued = path.split_once(" · ").filter(|(command, _)| {
                (command.starts_with("git:") || command.starts_with("cargo:"))
                    && plain_width(path) > w.saturating_sub(fixed_w)
            });
            let command_fits = continued
                .is_none_or(|(command, _)| plain_width(command) <= w.saturating_sub(fixed_w));
            let target = continued.map_or_else(
                || compact_target(path, target_w),
                |(command, _)| {
                    if command_fits {
                        command.into()
                    } else {
                        String::new()
                    }
                },
            );
            body.push(format!(
                "  {} {} {} {:>6}->{:<6} {}  {}",
                t.dim(&format!("{age:>7}")),
                pad_right(&truncate_ansi(&agent, agent_w), agent_w),
                pad_right(&truncate_ansi(&mode, mode_w), mode_w),
                style::fmt_compact(*rtok),
                style::fmt_compact(*otok),
                t.pct_color(p, &format!("{p:>5.1}%")),
                truncate_ansi(&target, target_w)
            ));
            if let Some((_, location)) = continued {
                let mut rest = if command_fits { location } else { path };
                while !rest.is_empty() {
                    let line;
                    (line, rest) = split_at_width(rest, w.saturating_sub(4));
                    body.push(t.dim(&format!("    {line}")));
                }
            }
        }
    }
}

pub(super) fn render_context_tab(t: &Theme, ctx: &ContextSnapshot, body: &mut Vec<String>) {
    body.push(t.bold("Initial context by agent (press 'r' to rescan):"));
    if ctx.by_agent.is_empty() {
        body.push(t.dim("  No agent rules or skills detected."));
    } else {
        let headers: &[(&str, bool)] = &[
            ("agent", false),
            ("rules", true),
            ("skills", true),
            ("total", true),
        ];
        let rows: Vec<Vec<Cell>> = ctx
            .by_agent
            .iter()
            .map(|(a, r, s, tot)| {
                let tot_str = format!("{} tok", style::fmt_compact(*tot));
                vec![
                    Cell::left(a.clone()),
                    Cell::right(style::fmt_compact(*r)),
                    Cell::right(style::fmt_compact(*s)),
                    Cell::styled(t.bold(&tot_str), tot_str.chars().count(), true),
                ]
            })
            .collect();
        body.extend(style::render_table(t, headers, &rows));
    }

    body.push(String::new());
    body.push(t.bold(&format!(
        "Enabled skills by source ({}):",
        ctx.enabled_skills
    )));
    if !ctx.disabled_plugins.is_empty() {
        body.push(t.dim(&format!(
            "  skipped {} disabled plugins: {}",
            ctx.disabled_plugins.len(),
            escape_controls(&ctx.disabled_plugins.join(", "))
        )));
    }
    if ctx.skipped_manual > 0 {
        body.push(t.dim(&format!(
            "  skipped {} user-only skills (disable-model-invocation)",
            ctx.skipped_manual
        )));
    }
    if ctx.skills_by_source.is_empty() {
        body.push(t.dim("  No enabled skills found."));
    } else {
        let headers: &[(&str, bool)] = &[("source", false), ("skills", true), ("tokens", true)];
        let rows: Vec<Vec<Cell>> = ctx
            .skills_by_source
            .iter()
            .map(|(src, cnt, tok)| {
                vec![
                    Cell::left(src.clone()),
                    Cell::right(cnt.to_string()),
                    Cell::right(style::fmt_compact(*tok)),
                ]
            })
            .collect();
        body.extend(style::render_table(t, headers, &rows));
    }

    body.push(String::new());
    body.push(t.bold(&format!(
        "Configured MCP servers ({}):",
        ctx.mcp_servers.len()
    )));
    if ctx.mcp_servers.is_empty() {
        body.push(t.dim("  No MCP servers found."));
    } else {
        let headers: &[(&str, bool)] = &[("agent", false), ("server", false), ("transport", false)];
        let rows: Vec<Vec<Cell>> = ctx
            .mcp_servers
            .iter()
            .map(|(a, name, tr)| {
                vec![
                    Cell::left(a.clone()),
                    Cell::left(name.clone()),
                    Cell::left(tr.clone()),
                ]
            })
            .collect();
        body.extend(style::render_table(t, headers, &rows));
        body.push(
            t.dim("  For live MCP schema token counts, run `trm audit --context --probe-mcp`."),
        );
    }
}

fn compact_target(s: &str, max_w: usize) -> String {
    if plain_width(s) <= max_w {
        return s.to_string();
    }
    if !s.contains('/')
        || s.starts_with("rg:")
        || s.starts_with("git:")
        || s.starts_with("cargo:")
        || s.starts_with("swift")
    {
        return truncate_ansi(s, max_w);
    }
    let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 1 {
        return truncate_ansi(s, max_w);
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut used = 1usize; // leading "…"
    for seg in parts.iter().rev() {
        let seg_len = 1 + plain_width(seg); // "/seg"
        if !kept.is_empty() && used + seg_len > max_w {
            break;
        }
        kept.push(seg);
        used += seg_len;
    }
    kept.reverse();
    let candidate = format!("…/{}", kept.join("/"));
    truncate_ansi(&candidate, max_w)
}
