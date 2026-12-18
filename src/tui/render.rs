use crate::audit::AuditSummary;
use crate::context_audit::ContextSnapshot;
use crate::style::{self, Theme};
use crate::telemetry::StatsSnapshot;

use super::WINDOWS;
use super::recommendations::{RecommendationView, render_recommendations_tab};
use super::tabs::{
    render_agents_tab, render_context_tab, render_live_tab, render_misses_tab, render_overview_tab,
};

fn push_top_bar(
    t: &Theme,
    tab: usize,
    win_label: &str,
    pending_win: Option<&str>,
    paused: bool,
    w: usize,
    lines: &mut Vec<String>,
) {
    // 1. Top navigation bar with highlighted active tab pill + window selector pills
    let tabs: [&str; 6] = if w < 74 {
        ["1 Over", "2 Agnt", "3 Miss", "4 Live", "5 Ctx", "6 Rec"]
    } else {
        [
            "1 Overview",
            "2 Agents",
            "3 Misses",
            "4 Live",
            "5 Context",
            "6 Recommend",
        ]
    };
    let tab_bar: Vec<String> = tabs
        .iter()
        .enumerate()
        .map(|(i, name)| {
            if i == tab {
                t.pill(name)
            } else {
                t.dim(&format!(" {name} "))
            }
        })
        .collect();
    let win_pills: Vec<String> = if w < 78 {
        vec![t.brand(&format!("[{win_label}]"))]
    } else {
        WINDOWS
            .iter()
            .map(|(lbl, _)| {
                if *lbl == win_label {
                    t.brand(&format!("[{lbl}]"))
                } else {
                    t.dim(lbl)
                }
            })
            .collect()
    };
    let pending_badge = pending_win
        .map(|p| format!(" {}", t.dim(&format!("→{p}…"))))
        .unwrap_or_default();
    let pause_badge = if paused {
        format!(" {}", t.amber("[PAUSED]"))
    } else {
        String::new()
    };
    let left_hdr = format!("{}  {}", t.brand("trm"), tab_bar.join(" "));
    let right_hdr = if w >= 84 {
        format!(
            "{} {}{pending_badge}{pause_badge}",
            t.dim("w:"),
            win_pills.join(" ")
        )
    } else {
        format!("{}{pending_badge}{pause_badge}", win_pills.join(" "))
    };
    let left_vis = style::visible_width(&left_hdr);
    let right_vis = style::visible_width(&right_hdr);
    if left_vis + right_vis + 2 <= w {
        let gap = " ".repeat(w - left_vis - right_vis);
        lines.push(format!("{left_hdr}{gap}{right_hdr}"));
    } else if left_vis + right_vis < w {
        lines.push(format!("{left_hdr} {right_hdr}"));
    } else {
        lines.push(left_hdr);
    }
    lines.push(t.dim(&"─".repeat(w)));
}

fn finish_frame(lines: Vec<String>, w: usize, rows: usize) -> String {
    // Clip every line to terminal width so no line can soft-wrap and scroll the header off-screen.
    let mut clipped: Vec<String> = lines
        .into_iter()
        .map(|l| style::truncate_ansi(&l, w))
        .collect();
    clipped.truncate(rows);

    let mut out = clipped.join("\n");
    out.push('\n');
    out
}

pub fn render_loading_frame(
    t: &Theme,
    tab: usize,
    win_label: &str,
    spinner: char,
    cols: usize,
    rows: usize,
) -> String {
    let w = cols.saturating_sub(1).max(20);
    let mut lines: Vec<String> = Vec::new();
    push_top_bar(t, tab, win_label, None, false, w, &mut lines);
    lines.push(String::new());
    lines.push(format!(
        "  {} {}",
        t.brand(&spinner.to_string()),
        t.dim(&format!(
            "Loading telemetry and session logs ({win_label})…"
        ))
    ));
    while lines.len() < rows.saturating_sub(2) {
        lines.push(String::new());
    }
    lines.push(t.dim(&"─".repeat(w)));
    lines.push(t.dim("  [1-6/←→] view  [w] time  [q] quit"));
    finish_frame(lines, w, rows)
}

#[allow(clippy::too_many_arguments)]
pub fn render_frame(
    t: &Theme,
    tab: usize,
    win_label: &str,
    pending_win: Option<&str>,
    scroll: usize,
    selected_recommendation: usize,
    recommendation_detail: bool,
    paused: bool,
    cols: usize,
    rows: usize,
    stats: &StatsSnapshot,
    aud: &AuditSummary,
    ctx: &ContextSnapshot,
) -> String {
    // Always leave 1 trailing column free so no terminal's pending-wrap (`xenl`)
    // or `\x1b[K` can ever clip the rightmost character (even at <= 60 columns).
    let w = cols.saturating_sub(1).max(20);
    let mut lines: Vec<String> = Vec::new();

    push_top_bar(t, tab, win_label, pending_win, paused, w, &mut lines);

    // 2. KPI Header Cards (4 side-by-side cards on wide terminals, compact 2-line fallback on narrow)
    let kpi_lines = render_kpi_header(t, w, stats, aud, ctx);
    lines.extend(kpi_lines);
    lines.push(t.dim(&"─".repeat(w)));

    let header_rows = lines.len();
    let body_budget = rows.saturating_sub(header_rows + 2).max(4);
    let bar_w = if w >= 150 {
        18
    } else if w >= 110 {
        12
    } else {
        10
    };
    let name_w = (w / 3).clamp(28, 64);
    let mut body: Vec<String> = Vec::new();

    match tab {
        0 => render_overview_tab(t, w, bar_w, name_w, stats, aud, &mut body),
        1 => render_agents_tab(t, bar_w, name_w, stats, &mut body),
        2 => render_misses_tab(t, w, stats, aud, &mut body),
        3 => render_live_tab(t, w, paused, stats, &mut body),
        4 => render_context_tab(t, ctx, &mut body),
        _ => render_recommendations_tab(
            t,
            w,
            RecommendationView {
                selected: selected_recommendation,
                detail_scroll: scroll,
                show_detail: recommendation_detail,
                viewport: body_budget,
            },
            &stats.recommendations,
            &mut body,
        ),
    }

    let total_body = body.len();
    let max_scroll = total_body.saturating_sub(body_budget);
    let offset = if tab == 5 && w < 108 && !recommendation_detail {
        selected_recommendation.min(max_scroll)
    } else if tab == 5 && w >= 108 {
        0
    } else {
        scroll.min(max_scroll)
    };
    for line in body.into_iter().skip(offset).take(body_budget) {
        lines.push(line);
    }

    while lines.len() < rows.saturating_sub(2) {
        lines.push(String::new());
    }
    lines.push(t.dim(&"─".repeat(w)));

    let footer_left = if tab == 5 && w < 108 {
        if recommendation_detail {
            "  [1-6/←→] view  [b] list  [↑↓/PgUp/Dn] scroll  [w] time  [q] quit"
        } else {
            "  [1-6/←→] view  [↑↓] select  [Enter] details  [w] time  [q] quit"
        }
    } else if tab == 5 {
        "  [1-6/←→] view  [↑↓] select  [PgUp/Dn] details  [w] time  [r] refresh  [q] quit"
    } else if tab == 3 {
        "  [1-6/←→] view  [w] time  [p] pause  [↑↓/PgUp/Dn] scroll  [r] refresh  [q] quit"
    } else {
        "  [1-6/←→] view  [w] time  [↑↓/PgUp/Dn] scroll  [r] refresh  [q] quit"
    };
    let footer_right = if total_body > body_budget {
        let start = offset + 1;
        let end = (offset + body_budget).min(total_body);
        format!("{start}-{end}/{total_body}  ")
    } else {
        String::new()
    };
    let fl_w = footer_left.chars().count();
    let fr_w = footer_right.chars().count();
    if !footer_right.is_empty() && fl_w + fr_w < w {
        let pad = " ".repeat(w - fl_w - fr_w);
        lines.push(format!(
            "{}{pad}{}",
            t.dim(footer_left),
            t.dim(&footer_right)
        ));
    } else {
        lines.push(t.dim(footer_left));
    }

    finish_frame(lines, w, rows)
}

pub(super) fn render_kpi_header(
    t: &Theme,
    w: usize,
    stats: &StatsSnapshot,
    aud: &AuditSummary,
    ctx: &ContextSnapshot,
) -> Vec<String> {
    if w < 92 || !t.color {
        let net_str = format!(
            "{} tok ({:.1}%)",
            style::fmt_compact_signed(stats.net_saved),
            stats.net_pct
        );
        let adopt_str = format!(
            "{}/{} ({:.1}%) +{} piped",
            aud.adopted,
            aud.adopted + aud.bypasses,
            aud.adoption_pct,
            aud.piped.total()
        );
        let turn0_str = ctx
            .by_agent
            .first()
            .map(|(a, _, _, tot)| format!("{a}: {} tok", style::fmt_compact(*tot)))
            .unwrap_or_else(|| "0 tok".into());
        return vec![
            format!(
                "  {} {}  {}    {} {}  {}",
                t.dim("Est. net reduction:"),
                t.pct_color(stats.net_pct, &net_str),
                t.bar(stats.net_pct, 10),
                t.dim("Non-piped adoption:"),
                t.pct_color(aud.adoption_pct, &adopt_str),
                t.bar(aud.adoption_pct, 10)
            ),
            format!(
                "  {} {}   {} {}   {} {}   {} {}   {} {}   {} {}",
                t.dim("TRM events:"),
                stats.events_count,
                t.dim("Possible misses:"),
                if stats.misses_count > 0 {
                    t.red(&stats.misses_count.to_string())
                } else {
                    t.green("0")
                },
                t.dim("Waste:"),
                format!("{} tok", style::fmt_compact(stats.wasted_tokens)),
                t.dim("1-call rg:"),
                t.green(&stats.turns_saved.to_string()),
                t.dim("Context:"),
                t.cyan(&turn0_str),
                t.dim("7d:"),
                t.green(&sparkline(&stats.daily_saved))
            ),
        ];
    }

    let card_w = ((w.saturating_sub(3)) / 4).max(20);
    let inner = card_w.saturating_sub(2);

    let net_val = format!(
        "{} ({:.1}%)",
        style::fmt_compact_signed(stats.net_saved),
        stats.net_pct
    );
    let card1 = make_card(
        t,
        card_w,
        "EST. NET REDUCTION",
        &t.pct_color(stats.net_pct, &truncate(&net_val, inner)),
        &format!(
            "{} {}",
            t.bar(stats.net_pct, 8),
            t.green(&sparkline(&stats.daily_saved))
        ),
    );

    let adopt_val = format!(
        "{:.1}% ({}/{})",
        aud.adoption_pct,
        aud.adopted,
        aud.adopted + aud.bypasses
    );
    let card2 = make_card(
        t,
        card_w,
        "NON-PIPED ADOPTION",
        &t.pct_color(aud.adoption_pct, &truncate(&adopt_val, inner)),
        &format!(
            "{} {}",
            t.bar(aud.adoption_pct, 8),
            t.dim(&format!(
                "{} logs, {} piped",
                aud.files_scanned,
                aud.piped.total()
            ))
        ),
    );

    let miss_colored = if stats.misses_count > 0 {
        t.red(&format!("{} miss", stats.misses_count))
    } else {
        t.green("0 miss")
    };
    let card3 = make_card(
        t,
        card_w,
        "HEALTH",
        &format!(
            "{miss_colored} · {}",
            t.dim(&format!(
                "{} waste",
                style::fmt_compact(stats.wasted_tokens)
            ))
        ),
        &format!(
            "{} events · {} rg1",
            stats.events_count,
            t.green(&stats.turns_saved.to_string())
        ),
    );

    let (t0_top, t0_sub) = if let Some((agent, _, _, tot)) = ctx.by_agent.first() {
        (
            t.cyan(&format!("{agent}: {} tok", style::fmt_compact(*tot))),
            t.dim(&format!(
                "{} skills · {} mcp",
                ctx.enabled_skills,
                ctx.mcp_servers.len()
            )),
        )
    } else {
        (t.dim("none"), t.dim("0 skills · 0 mcp"))
    };
    let card4 = make_card(t, card_w, "INITIAL CONTEXT", &t0_top, &t0_sub);

    (0..card1.len())
        .map(|i| format!("{} {} {} {}", card1[i], card2[i], card3[i], card4[i]))
        .collect()
}

fn make_card(t: &Theme, width: usize, title: &str, line1: &str, line2: &str) -> Vec<String> {
    let inner = width.saturating_sub(2);
    let title_pad = inner.saturating_sub(title.chars().count() + 1);
    let top = format!("╭─{}{}╮", title, "─".repeat(title_pad));
    let bot = format!("╰{}╯", "─".repeat(inner));
    let v = t.dim("│");
    vec![
        t.dim(&top),
        format!("{v}{}{v}", pad_ansi(line1, inner)),
        format!("{v}{}{v}", pad_ansi(line2, inner)),
        t.dim(&bot),
    ]
}

fn pad_ansi(s: &str, inner: usize) -> String {
    let vis = style::visible_width(s);
    if vis + 1 >= inner {
        return format!(" {s}");
    }
    format!(" {s}{}", " ".repeat(inner - vis - 1))
}

pub(super) fn join_columns(
    left: &[String],
    right: &[String],
    left_w: usize,
    gap: usize,
) -> Vec<String> {
    let rows = left.len().max(right.len());
    let gap_str = " ".repeat(gap);
    let mut out = Vec::with_capacity(rows);
    for i in 0..rows {
        let l = left.get(i).map(|s| s.as_str()).unwrap_or("");
        let r = right.get(i).map(|s| s.as_str()).unwrap_or("");
        let lv = style::visible_width(l);
        let pad = " ".repeat(left_w.saturating_sub(lv));
        if r.is_empty() {
            out.push(l.to_string());
        } else {
            out.push(format!("{l}{pad}{gap_str}{r}"));
        }
    }
    out
}

fn sparkline(values: &[usize]) -> String {
    const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let max = values.iter().copied().max().unwrap_or(0);
    if max == 0 {
        return "▁".repeat(values.len().max(7));
    }
    values
        .iter()
        .map(|&v| {
            let idx = ((v as f64 / max as f64) * 7.0).round() as usize;
            BARS[idx.min(7)]
        })
        .collect()
}

pub(super) fn truncate(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if s.chars().count() <= max {
        return s.to_string();
    }
    let take = max.saturating_sub(1);
    let prefix: String = s.chars().take(take).collect();
    format!("{prefix}…")
}
