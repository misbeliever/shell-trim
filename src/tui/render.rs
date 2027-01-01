use crate::audit::AuditSummary;
use crate::context_audit::ContextSnapshot;
use crate::style::{self, Theme, pad_right, plain_width, truncate_ansi};
use crate::telemetry::StatsSnapshot;

use super::recommendations::{
    RecommendationView, render_all_recommendations, render_recommendations_tab,
};
use super::tabs::{
    render_agents_tab, render_context_tab, render_live_tab, render_misses_tab, render_overview_tab,
};
use super::{TAB_WORDS, WINDOWS};

const TAB_NAMES: [&str; 6] = [
    "1 Overview",
    "2 Agents",
    "3 Misses",
    "4 Live",
    "5 Context",
    "6 Recommend",
];
const SHORT_TAB_NAMES: [&str; 6] = ["1 Over", "2 Agnt", "3 Miss", "4 Live", "5 Ctx", "6 Rec"];

/// The smallest screen with room for the tabs, a line of content and the keys.
const MIN_COLS: usize = 20;
const MIN_ROWS: usize = 6;
/// Lines of content to keep before the figures at the top get any.
const MIN_BODY: usize = 4;

/// From this width on, the Recommend tab shows the list and the details side by side.
pub(super) fn is_wide(cols: usize) -> bool {
    cols > 108
}

/// A screen, and how far its content can be scrolled.
pub(super) struct Frame {
    pub(super) text: String,
    pub(super) max_scroll: usize,
}

fn too_small(cols: usize, rows: usize) -> Option<String> {
    if cols >= MIN_COLS && rows >= MIN_ROWS {
        return None;
    }
    let note = format!("trm ui needs at least {MIN_COLS}x{MIN_ROWS}");
    let w = cols.saturating_sub(1);
    Some(finish_frame(style::wrap_words(&note, w), w, rows))
}

fn push_top_bar(
    t: &Theme,
    tab: usize,
    win_label: &str,
    pending_win: Option<&str>,
    paused: bool,
    w: usize,
    lines: &mut Vec<String>,
) {
    // 1. Top navigation bar with highlighted active tab pill + window selector pills. The
    // window and the pause say what the figures mean, so the tab names give way to them.
    let tab_bar = |names: &[&str; 6], gap: &str| {
        let tabs: Vec<String> = names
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
        format!("{}  {}", t.brand("trm"), tabs.join(gap))
    };
    let long = tab_bar(&TAB_NAMES, " ");
    let short = tab_bar(&SHORT_TAB_NAMES, "");
    let mut numbers = ["1", "2", "3", "4", "5", "6"];
    numbers[tab.min(5)] = SHORT_TAB_NAMES[tab.min(5)];
    let numbers = tab_bar(&numbers, "");

    let window = t.brand(&format!("[{win_label}]"));
    let pills: Vec<String> = WINDOWS
        .iter()
        .map(|(label, _)| {
            if *label == win_label {
                window.clone()
            } else {
                t.dim(label)
            }
        })
        .collect();
    let pending = pending_win
        .map(|p| format!(" {}", t.dim(&format!("→{p}…"))))
        .unwrap_or_default();
    let pause = |badge: &str| {
        if paused {
            format!(" {}", t.amber(badge))
        } else {
            String::new()
        }
    };
    let state = format!("{pending}{}", pause("[PAUSED]"));
    let all = format!("{}{state}", pills.join(" "));
    let one = format!("{window}{state}");
    let least = format!("{window}{pending}{}", pause("[P]"));
    let candidates = [
        (&long, format!("{} {all}", t.dim("w:"))),
        (&long, all),
        (&long, one.clone()),
        (&short, one),
        (&short, least.clone()),
        (&numbers, least.clone()),
    ];
    let fitting = candidates.iter().find_map(|(left, right)| {
        let gap = w.checked_sub(style::visible_width(left) + style::visible_width(right))?;
        (gap > 0).then(|| format!("{left}{}{right}", " ".repeat(gap)))
    });
    lines.push(fitting.unwrap_or_else(|| format!("{least} {numbers}")));
    lines.push(t.dim(&"─".repeat(w)));
}

fn finish_frame(lines: Vec<String>, w: usize, rows: usize) -> String {
    // Clip every line to terminal width so no line can soft-wrap and scroll the header off-screen.
    let mut clipped: Vec<String> = lines.into_iter().map(|l| truncate_ansi(&l, w)).collect();
    clipped.truncate(rows);

    let mut out = clipped.join("\n");
    out.push('\n');
    out
}

pub(super) fn render_loading_frame(
    t: &Theme,
    tab: usize,
    win_label: &str,
    spinner: char,
    cols: usize,
    rows: usize,
) -> String {
    if let Some(note) = too_small(cols, rows) {
        return note;
    }
    let w = cols - 1;
    let mut lines: Vec<String> = Vec::new();
    push_top_bar(t, tab, win_label, None, false, w, &mut lines);
    lines.push(String::new());
    lines.push(format!(
        "  {} {}",
        t.brand(&spinner.to_string()),
        t.dim(&if tab == 5 {
            format!("Loading recommendations ({win_label})…")
        } else {
            format!("Loading telemetry and session logs ({win_label})…")
        })
    ));
    while lines.len() < rows.saturating_sub(2) {
        lines.push(String::new());
    }
    lines.push(t.dim(&"─".repeat(w)));
    lines.push(t.dim(&key_help(&["[1-6/←→] view", "[w] time"], w)));
    finish_frame(lines, w, rows)
}

/// The keys, without the last of them where there is no room, but always with the one that
/// quits.
fn key_help(keys: &[&str], w: usize) -> String {
    let help = |shown: usize| format!("  {}", [&keys[..shown], &["[q] quit"]].concat().join("  "));
    (1..=keys.len())
        .rev()
        .map(help)
        .find(|help| plain_width(help) <= w)
        .unwrap_or_else(|| help(0))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_frame(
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
    aud: Option<&AuditSummary>,
    ctx: &ContextSnapshot,
) -> Frame {
    if let Some(text) = too_small(cols, rows) {
        return Frame {
            text,
            max_scroll: 0,
        };
    }
    // Always leave 1 trailing column free so no terminal's pending-wrap (`xenl`)
    // or `\x1b[K` can ever clip the rightmost character (even at <= 60 columns).
    let w = cols - 1;
    let mut lines: Vec<String> = Vec::new();

    push_top_bar(t, tab, win_label, pending_win, paused, w, &mut lines);

    // 2. KPI Header Cards (4 side-by-side cards on wide terminals, compact lines on narrow)
    let room = rows.saturating_sub(lines.len() + 1 + MIN_BODY + 2);
    let kpi_lines = render_kpi_header(t, w, room, stats, aud, ctx);
    if !kpi_lines.is_empty() {
        lines.extend(kpi_lines);
        lines.push(t.dim(&"─".repeat(w)));
    }

    let body_budget = rows - lines.len() - 2;
    let bar_w = if w >= 150 {
        18
    } else if w >= 110 {
        12
    } else {
        10
    };
    let name_w = (w / 3).clamp(28, 64);
    let mut body: Vec<String> = Vec::new();

    // Where the view starts by itself, and the steps that scroll only the details
    let mut first = 0;
    let mut inner = 0;
    match tab {
        0 => render_overview_tab(t, w, bar_w, name_w, stats, aud, &mut body),
        1 => render_agents_tab(t, bar_w, name_w, stats, &mut body),
        2 => render_misses_tab(t, w, stats, aud, &mut body),
        3 => render_live_tab(t, w, paused, stats, &mut body),
        4 => render_context_tab(t, ctx, &mut body),
        _ => {
            inner = render_recommendations_tab(
                t,
                w,
                RecommendationView {
                    selected: selected_recommendation,
                    scroll,
                    show_detail: recommendation_detail,
                    wide: is_wide(cols),
                    viewport: body_budget,
                },
                &stats.recommendations,
                &mut body,
            );
            if !is_wide(cols) && !recommendation_detail {
                first = selected_recommendation;
            }
        }
    }

    let total_body = body.len() + inner;
    let last = total_body.saturating_sub(body_budget);
    let first = first.min(last);
    let offset = first.saturating_add(scroll).min(last);
    let skipped = offset.saturating_sub(inner);
    for line in body.into_iter().skip(skipped).take(body_budget) {
        lines.push(line);
    }

    while lines.len() < rows.saturating_sub(2) {
        lines.push(String::new());
    }
    lines.push(t.dim(&"─".repeat(w)));

    let keys: &[&str] = if tab == 5 && !is_wide(cols) {
        if recommendation_detail {
            &[
                "[1-6/←→] view",
                "[b] list",
                "[↑↓/PgUp/Dn] scroll",
                "[w] time",
            ]
        } else {
            &[
                "[1-6/←→] view",
                "[↑↓] select",
                "[Enter] details",
                "[w] time",
            ]
        }
    } else if tab == 5 {
        &[
            "[1-6/←→] view",
            "[↑↓] select",
            "[PgUp/Dn] scroll",
            "[w] time",
            "[r] refresh",
        ]
    } else if tab == 3 {
        &[
            "[1-6/←→] view",
            "[w] time",
            "[p] pause",
            "[↑↓/PgUp/Dn] scroll",
            "[r] refresh",
        ]
    } else {
        &[
            "[1-6/←→] view",
            "[w] time",
            "[↑↓/PgUp/Dn] scroll",
            "[r] refresh",
        ]
    };
    let footer_right = if total_body > body_budget {
        let start = offset + 1;
        let end = (offset + body_budget).min(total_body);
        format!("{start}-{end}/{total_body}  ")
    } else {
        String::new()
    };
    let left_w = w.saturating_sub(plain_width(&footer_right) + 1);
    let footer_left = pad_right(&key_help(keys, left_w), left_w);
    lines.push(t.dim(&format!("{footer_left} {footer_right}")));

    Frame {
        text: finish_frame(lines, w, rows),
        max_scroll: last - first,
    }
}

/// A tab for a reader without a screen, such as an agent: every row, and none of them cut.
pub(super) fn render_page(
    t: &Theme,
    tab: usize,
    win_label: &str,
    stats: &StatsSnapshot,
    aud: &AuditSummary,
    ctx: &ContextSnapshot,
) -> String {
    const UNCUT: usize = 100_000;
    let mut lines = vec![format!("trm ui {} -s {win_label}", TAB_WORDS[tab])];
    lines.extend(compact_figures(t, 100, stats, Some(aud), ctx));
    lines.push(String::new());
    let mut body = Vec::new();
    match tab {
        // Narrow enough for one table below the other
        0 => render_overview_tab(t, 100, 10, UNCUT, stats, Some(aud), &mut body),
        1 => render_agents_tab(t, 10, UNCUT, stats, &mut body),
        2 => render_misses_tab(t, UNCUT, stats, Some(aud), &mut body),
        3 => render_live_tab(t, UNCUT, false, stats, &mut body),
        4 => render_context_tab(t, ctx, &mut body),
        _ => render_all_recommendations(t, UNCUT, &stats.recommendations, &mut body),
    }
    // These two titles name keys
    match tab {
        3 => body[0] = t.bold("Live events:"),
        4 => body[0] = t.bold("Initial context by agent:"),
        _ => {}
    }
    lines.extend(body);
    let others: Vec<&str> = TAB_WORDS
        .into_iter()
        .filter(|w| *w != TAB_WORDS[tab])
        .collect();
    lines.push(String::new());
    lines.push(t.dim(&format!("Other tabs: trm ui {}", others.join(" | "))));
    lines.join("\n") + "\n"
}

/// At most `room` lines.
fn render_kpi_header(
    t: &Theme,
    w: usize,
    room: usize,
    stats: &StatsSnapshot,
    aud: Option<&AuditSummary>,
    ctx: &ContextSnapshot,
) -> Vec<String> {
    if room >= 4
        && t.color
        && let Some(cards) = figure_cards(t, w, stats, aud, ctx)
    {
        return cards;
    }
    let mut lines = compact_figures(t, w, stats, aud, ctx);
    lines.truncate(room);
    lines
}

/// The figures as four cards side by side, or `None` if one of them would not fit its card.
fn figure_cards(
    t: &Theme,
    w: usize,
    stats: &StatsSnapshot,
    aud: Option<&AuditSummary>,
    ctx: &ContextSnapshot,
) -> Option<Vec<String>> {
    let card_w = w.saturating_sub(3) / 4;

    let shortened = stats.shortened_pct();
    let saved = style::fmt_compact_signed(stats.net_saved);
    let net_val = match shortened {
        Some(pct) => format!("{saved} · {pct:.0}% of shortened"),
        None => format!("{saved} tok"),
    };
    let card1 = make_card(
        t,
        card_w,
        "EST. NET REDUCTION",
        &t.pct_color(shortened.unwrap_or(stats.net_pct), &net_val),
        &format!(
            "{} {} {}",
            t.dim(&format!("{:.1}% of all", stats.net_pct)),
            t.dim("7d"),
            t.green(&sparkline(&stats.daily_saved))
        ),
    )?;

    let card2 = if let Some(aud) = aud {
        let adopt_val = format!(
            "{:.1}% ({}/{})",
            aud.adoption_pct,
            aud.adopted,
            aud.adopted + aud.bypasses
        );
        make_card(
            t,
            card_w,
            "NON-PIPED ADOPTION",
            &t.pct_color(aud.adoption_pct, &adopt_val),
            &format!(
                "{} {}",
                t.bar(aud.adoption_pct, 8),
                t.dim(&format!(
                    "{} logs, {} piped",
                    aud.files_scanned,
                    aud.piped.total()
                ))
            ),
        )?
    } else {
        make_card(
            t,
            card_w,
            "NON-PIPED ADOPTION",
            &t.dim("Loading audit…"),
            "",
        )?
    };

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
        &format!("{} events", stats.events_count),
    )?;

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
    let card4 = make_card(t, card_w, "INITIAL CONTEXT", &t0_top, &t0_sub)?;

    let rows = (0..card1.len())
        .map(|i| format!("{} {} {} {}", card1[i], card2[i], card3[i], card4[i]))
        .collect();
    Some(rows)
}

/// The figures of the cards one after another, the most important first. None is cut where
/// a new line has room for it.
fn compact_figures(
    t: &Theme,
    w: usize,
    stats: &StatsSnapshot,
    aud: Option<&AuditSummary>,
    ctx: &ContextSnapshot,
) -> Vec<String> {
    let net = format!(
        "{} tok ({:.1}%)",
        style::fmt_compact_signed(stats.net_saved),
        stats.net_pct
    );
    let context = ctx
        .by_agent
        .first()
        .map(|(a, _, _, tot)| format!("{a}: {} tok", style::fmt_compact(*tot)))
        .unwrap_or_else(|| "0 tok".into());
    let misses = stats.misses_count.to_string();
    let with_bar = |label: &str, pct: f64, value: &str| {
        let figure = format!("{} {}", t.dim(label), t.pct_color(pct, value));
        let barred = format!("{figure}  {}", t.bar(pct, 10));
        if style::visible_width(&barred) + 2 <= w {
            barred
        } else {
            figure
        }
    };
    let shortened = stats.shortened_pct().map(|pct| {
        let value = t.pct_color(pct, &format!("{pct:.1}%"));
        format!("{} {value}", t.dim("Of shortened output:"))
    });
    let figures = [
        with_bar("Est. net reduction:", stats.net_pct, &net),
        shortened.unwrap_or_default(),
        format!(
            "{} {}",
            t.dim("7d:"),
            t.green(&sparkline(&stats.daily_saved))
        ),
        if let Some(aud) = aud {
            let adoption = format!(
                "{}/{} ({:.1}%) +{} piped",
                aud.adopted,
                aud.adopted + aud.bypasses,
                aud.adoption_pct,
                aud.piped.total()
            );
            with_bar("Non-piped adoption:", aud.adoption_pct, &adoption)
        } else {
            t.dim("Non-piped adoption: Loading audit…")
        },
        format!("{} {}", t.dim("TRM events:"), stats.events_count),
        format!(
            "{} {}",
            t.dim("Possible misses:"),
            if stats.misses_count > 0 {
                t.red(&misses)
            } else {
                t.green(&misses)
            }
        ),
        format!(
            "{} {} tok",
            t.dim("Waste:"),
            style::fmt_compact(stats.wasted_tokens)
        ),
        format!("{} {}", t.dim("Context:"), t.cyan(&context)),
    ];
    let mut lines: Vec<String> = Vec::new();
    for figure in figures.into_iter().filter(|figure| !figure.is_empty()) {
        match lines.last_mut() {
            Some(line) if style::visible_width(line) + 3 + style::visible_width(&figure) <= w => {
                line.push_str("   ");
                line.push_str(&figure);
            }
            _ => lines.push(format!("  {figure}")),
        }
    }
    lines
}

/// `None` if the title or a line is wider than the card.
fn make_card(
    t: &Theme,
    width: usize,
    title: &str,
    line1: &str,
    line2: &str,
) -> Option<Vec<String>> {
    let inner = width.checked_sub(2)?;
    let left = |text: &str| inner.checked_sub(1 + style::visible_width(text));
    let top = format!("╭─{title}{}╮", "─".repeat(left(title)?));
    let bot = format!("╰{}╯", "─".repeat(inner));
    let v = t.dim("│");
    Some(vec![
        t.dim(&top),
        format!("{v} {line1}{}{v}", " ".repeat(left(line1)?)),
        format!("{v} {line2}{}{v}", " ".repeat(left(line2)?)),
        t.dim(&bot),
    ])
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
