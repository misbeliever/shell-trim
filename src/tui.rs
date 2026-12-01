use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::audit::{self, AuditSummary};
use crate::cli::UiOptions;
use crate::context_audit::{self, ContextSnapshot};
use crate::style::{self, Cell, Theme};
use crate::telemetry::{self, StatsSnapshot};

const WINDOWS: &[(&str, Option<u64>)] = &[
    ("1h", Some(3_600)),
    ("24h", Some(86_400)),
    ("7d", Some(7 * 86_400)),
    ("all", None),
];

const NUM_TABS: usize = 6;

struct RawTermGuard {
    saved_stty: Option<String>,
}

impl RawTermGuard {
    fn enter() -> Self {
        let saved_stty = Command::new("stty")
            .arg("-g")
            .stdin(Stdio::inherit())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());

        let _ = Command::new("stty")
            .args(["-echo", "-icanon", "min", "0", "time", "2"])
            .status();

        let mut out = io::stdout();
        let _ = write!(out, "\x1b[?1049h\x1b[?25l");
        let _ = out.flush();

        Self { saved_stty }
    }
}

impl Drop for RawTermGuard {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = write!(out, "\x1b[?25h\x1b[?1049l");
        let _ = out.flush();
        if let Some(ref saved) = self.saved_stty {
            let _ = Command::new("stty").arg(saved).status();
        } else {
            let _ = Command::new("stty").arg("sane").status();
        }
    }
}

pub fn run(opts: &UiOptions) -> Result<(), String> {
    let mut win_idx = match opts.since_label.as_deref() {
        Some("1h") => 0,
        Some("7d") => 2,
        Some("all") => 3,
        _ => 1, // default 24h
    };
    let mut tab: usize = 0; // Overview, Agents, Misses, Live, Context, Recommendations
    let mut scroll: usize = 0;
    let mut selected_recommendation = 0usize;
    let mut recommendation_detail = false;
    let mut paused = false;

    if opts.once {
        let theme = Theme::detect();
        let (label, secs) = WINDOWS[win_idx];
        let stats = telemetry::load_snapshot(secs);
        let aud = audit::load_summary(secs);
        let ctx = context_audit::load_snapshot();
        let (cols, rows) = term_size();
        let frame = render_frame(
            &theme,
            tab,
            label,
            None,
            scroll,
            selected_recommendation,
            recommendation_detail,
            paused,
            cols,
            rows,
            &stats,
            &aud,
            &ctx,
        );
        crate::output::write_flush(frame.as_bytes())?;
        return Ok(());
    }

    let _guard = RawTermGuard::enter();
    let theme = Theme { color: true };

    let mut stats = telemetry::load_snapshot(WINDOWS[win_idx].1);
    let mut aud = audit::load_summary(WINDOWS[win_idx].1);
    let mut ctx = context_audit::load_snapshot();
    let mut data_win_idx = win_idx;
    let mut last_refresh = Instant::now();
    let mut last_size_check = Instant::now();
    let mut last_size = term_size();
    let mut needs_redraw = true;
    let mut last_frame = String::new();

    // Offload telemetry / session-log / context disk scans to a background worker
    // so keypresses (tab switching, scrolling, window cycling, quit) stay <1ms instant.
    let (req_tx, req_rx) = std::sync::mpsc::channel::<(usize, bool)>();
    let (res_tx, res_rx) =
        std::sync::mpsc::channel::<(usize, StatsSnapshot, AuditSummary, Option<ContextSnapshot>)>();
    let _worker = std::thread::spawn(move || {
        while let Ok(mut req) = req_rx.recv() {
            // Coalesce rapid `w` / `r` presses so we only scan the latest requested window.
            let mut include_ctx = req.1;
            while let Ok(newer) = req_rx.try_recv() {
                include_ctx |= newer.1;
                req = newer;
            }
            let secs = WINDOWS[req.0].1;
            let new_stats = telemetry::load_snapshot(secs);
            let new_aud = audit::load_summary(secs);
            let new_ctx = if include_ctx {
                Some(context_audit::load_snapshot())
            } else {
                None
            };
            if res_tx.send((req.0, new_stats, new_aud, new_ctx)).is_err() {
                break;
            }
        }
    });
    let mut refresh_in_flight = false;

    let mut stdin = io::stdin();
    let mut buf = [0u8; 8];

    loop {
        while let Ok((resp_win, new_stats, new_aud, new_ctx)) = res_rx.try_recv() {
            refresh_in_flight = false;
            // Context audit has no time window — always apply it even if the user switched windows.
            if let Some(c) = new_ctx {
                ctx = c;
                needs_redraw = true;
            }
            if resp_win == win_idx {
                let previous_recommendation = stats
                    .recommendations
                    .actions
                    .get(selected_recommendation)
                    .cloned();
                stats = new_stats;
                let next_selection = selected_recommendation
                    .min(stats.recommendations.actions.len().saturating_sub(1));
                select_recommendation(
                    &mut selected_recommendation,
                    &mut scroll,
                    next_selection,
                    stats.recommendations.actions.len(),
                );
                if previous_recommendation
                    != stats
                        .recommendations
                        .actions
                        .get(selected_recommendation)
                        .cloned()
                {
                    scroll = 0;
                }
                if stats.recommendations.actions.is_empty() {
                    recommendation_detail = false;
                }
                aud = new_aud;
                data_win_idx = resp_win;
                needs_redraw = true;
            }
        }

        if !paused && !refresh_in_flight && last_refresh.elapsed() >= Duration::from_secs(2) {
            if req_tx.send((win_idx, false)).is_ok() {
                refresh_in_flight = true;
            }
            last_refresh = Instant::now();
        }

        if last_size_check.elapsed() >= Duration::from_millis(300) {
            let cur_size = term_size();
            last_size_check = Instant::now();
            if cur_size != last_size {
                last_size = cur_size;
                needs_redraw = true;
            }
        }

        if needs_redraw {
            let (cols, rows) = last_size;
            let pending_win = (data_win_idx != win_idx).then_some(WINDOWS[win_idx].0);
            let frame = render_frame(
                &theme,
                tab,
                WINDOWS[data_win_idx].0,
                pending_win,
                scroll,
                selected_recommendation,
                recommendation_detail,
                paused,
                cols,
                rows,
                &stats,
                &aud,
                &ctx,
            );
            if frame != last_frame {
                let mut painted = String::with_capacity(frame.len() + 256);
                painted.push_str("\x1b[?2026h\x1b[H");
                for (idx, line) in frame.lines().enumerate() {
                    if idx > 0 {
                        painted.push('\n');
                    }
                    painted.push_str(line);
                    if style::visible_width(line) < cols {
                        painted.push_str("\x1b[K");
                    }
                }
                painted.push_str("\x1b[J\x1b[?2026l");
                let mut out = io::stdout();
                let closed = out
                    .write_all(painted.as_bytes())
                    .and_then(|()| out.flush())
                    .is_err_and(|e| e.kind() == io::ErrorKind::BrokenPipe);
                if closed {
                    break;
                }
                last_frame = frame;
            }
            needs_redraw = false;
        }

        match stdin.read(&mut buf) {
            Ok(0) => {}
            Ok(n) => {
                let slice = &buf[..n];
                if slice == b"q" || slice == b"Q" || slice == [3] || slice == [27] {
                    break;
                }
                match slice {
                    b"1" => {
                        tab = 0;
                        scroll = 0;
                        needs_redraw = true;
                    }
                    b"2" => {
                        tab = 1;
                        scroll = 0;
                        needs_redraw = true;
                    }
                    b"3" => {
                        tab = 2;
                        scroll = 0;
                        needs_redraw = true;
                    }
                    b"4" => {
                        tab = 3;
                        scroll = 0;
                        needs_redraw = true;
                    }
                    b"5" => {
                        tab = 4;
                        scroll = 0;
                        recommendation_detail = false;
                        needs_redraw = true;
                    }
                    b"6" => {
                        tab = 5;
                        scroll = 0;
                        recommendation_detail = false;
                        needs_redraw = true;
                    }
                    b"\t" | b"l" | b"\x1b[C" => {
                        tab = (tab + 1) % NUM_TABS;
                        scroll = 0;
                        recommendation_detail = false;
                        needs_redraw = true;
                    }
                    b"h" | b"\x1b[D" | b"\x1b[Z" => {
                        tab = (tab + NUM_TABS - 1) % NUM_TABS;
                        scroll = 0;
                        recommendation_detail = false;
                        needs_redraw = true;
                    }
                    b"j" | b"\x1b[B" => {
                        if tab == 5
                            && recommendation_detail
                            && last_size.0.saturating_sub(1).max(20) < 108
                        {
                            scroll = scroll.saturating_add(1);
                        } else if tab == 5 {
                            let next_selection = selected_recommendation.saturating_add(1);
                            select_recommendation(
                                &mut selected_recommendation,
                                &mut scroll,
                                next_selection,
                                stats.recommendations.actions.len(),
                            );
                        } else {
                            scroll = scroll.saturating_add(1);
                        }
                        needs_redraw = true;
                    }
                    b"k" | b"\x1b[A" => {
                        if tab == 5
                            && recommendation_detail
                            && last_size.0.saturating_sub(1).max(20) < 108
                        {
                            scroll = scroll.saturating_sub(1);
                        } else if tab == 5 {
                            let next_selection = selected_recommendation.saturating_sub(1);
                            select_recommendation(
                                &mut selected_recommendation,
                                &mut scroll,
                                next_selection,
                                stats.recommendations.actions.len(),
                            );
                        } else {
                            scroll = scroll.saturating_sub(1);
                        }
                        needs_redraw = true;
                    }
                    b"\r" | b"\n"
                        if tab == 5
                            && last_size.0.saturating_sub(1).max(20) < 108
                            && !stats.recommendations.actions.is_empty() =>
                    {
                        recommendation_detail = !recommendation_detail;
                        scroll = 0;
                        needs_redraw = true;
                    }
                    b"\x1b[6~" | [4] => {
                        if tab == 5
                            && !recommendation_detail
                            && last_size.0.saturating_sub(1).max(20) < 108
                        {
                            let next_selection = selected_recommendation.saturating_add(10);
                            select_recommendation(
                                &mut selected_recommendation,
                                &mut scroll,
                                next_selection,
                                stats.recommendations.actions.len(),
                            );
                        } else if tab == 5 && last_size.0.saturating_sub(1).max(20) >= 108 {
                            let w = last_size.0.saturating_sub(1).max(20);
                            let list_w = (w / 3).clamp(32, 44);
                            let detail_w = w.saturating_sub(list_w + 3);
                            let detail_lines = stats
                                .recommendations
                                .actions
                                .get(selected_recommendation)
                                .map(|rec| recommendation_detail_lines(&theme, rec, detail_w).len())
                                .unwrap_or(1);
                            let header_rows =
                                3 + render_kpi_header(&theme, w, &stats, &aud, &ctx).len();
                            let viewport = last_size.1.saturating_sub(header_rows + 2).max(4);
                            scroll = page_down_offset(scroll, detail_lines, viewport);
                        } else {
                            scroll = scroll.saturating_add(10);
                        }
                        needs_redraw = true;
                    }
                    b"\x1b[5~" | [21] => {
                        if tab == 5
                            && !recommendation_detail
                            && last_size.0.saturating_sub(1).max(20) < 108
                        {
                            let next_selection = selected_recommendation.saturating_sub(10);
                            select_recommendation(
                                &mut selected_recommendation,
                                &mut scroll,
                                next_selection,
                                stats.recommendations.actions.len(),
                            );
                        } else {
                            scroll = scroll.saturating_sub(10);
                        }
                        needs_redraw = true;
                    }
                    b"g" | b"\x1b[H" => {
                        scroll = 0;
                        needs_redraw = true;
                    }
                    b"p" | b"P" => {
                        paused = !paused;
                        needs_redraw = true;
                    }
                    b"w" | b"W" => {
                        win_idx = (win_idx + 1) % WINDOWS.len();
                        scroll = 0;
                        if req_tx.send((win_idx, false)).is_ok() {
                            refresh_in_flight = true;
                        }
                        last_refresh = Instant::now();
                        needs_redraw = true;
                    }
                    b"r" | b"R" => {
                        if req_tx.send((win_idx, true)).is_ok() {
                            refresh_in_flight = true;
                        }
                        last_refresh = Instant::now();
                        needs_redraw = true;
                    }
                    _ => {}
                }
            }
            Err(_) => break,
        }
    }

    Ok(())
}

fn term_size() -> (usize, usize) {
    if let Ok(out) = Command::new("stty")
        .arg("size")
        .stdin(Stdio::inherit())
        .output()
        && out.status.success()
        && let Some(sz) = parse_stty_size(&out.stdout)
    {
        return sz;
    }
    if let Ok(tty) = std::fs::File::open("/dev/tty")
        && let Ok(out) = Command::new("stty")
            .arg("size")
            .stdin(Stdio::from(tty))
            .output()
        && out.status.success()
        && let Some(sz) = parse_stty_size(&out.stdout)
    {
        return sz;
    }
    (100, 30)
}

fn select_recommendation(
    selected: &mut usize,
    detail_scroll: &mut usize,
    requested: usize,
    count: usize,
) {
    let next = requested.min(count.saturating_sub(1));
    if next != *selected {
        *selected = next;
        *detail_scroll = 0;
    }
}

fn parse_stty_size(stdout: &[u8]) -> Option<(usize, usize)> {
    let s = String::from_utf8_lossy(stdout);
    let mut it = s.split_whitespace();
    let r = it.next()?.parse::<usize>().ok()?;
    let c = it.next()?.parse::<usize>().ok()?;
    if r == 0 || c == 0 {
        return None;
    }
    Some((c.max(20), r.max(12)))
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
            "  [1-6/←→] view  [Enter] list  [↑↓/PgUp/Dn] scroll  [w] time  [q] quit"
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

fn render_kpi_header(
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
                t.dim("Net Saved:"),
                t.pct_color(stats.net_pct, &net_str),
                t.bar(stats.net_pct, 10),
                t.dim("Adoption:"),
                t.pct_color(aud.adoption_pct, &adopt_str),
                t.bar(aud.adoption_pct, 10)
            ),
            format!(
                "  {} {}   {} {}   {} {}   {} {}   {} {}   {} {}",
                t.dim("Cmds:"),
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
        "NET SAVED",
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
        "ADOPTION",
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
            "{} cmd · {} rg1",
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

fn join_columns(left: &[String], right: &[String], left_w: usize, gap: usize) -> Vec<String> {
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

fn render_overview_tab(
    t: &Theme,
    w: usize,
    bar_w: usize,
    name_w: usize,
    stats: &StatsSnapshot,
    aud: &AuditSummary,
    body: &mut Vec<String>,
) {
    let recommendation_count = stats.recommendations.actions.len();
    body.push(if recommendation_count == 0 {
        t.dim("Recommendations: 0  ·  press 6 to view")
    } else {
        t.amber(&format!(
            "Recommendations: {recommendation_count}  ·  press 6 to view"
        ))
    });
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

    let mut right_col = Vec::new();
    right_col.push(t.bold("Command adoption by agent/model:"));
    if aud.by_model.is_empty() {
        right_col.push(t.dim("  No agent session logs found in this window."));
    } else {
        let col_name_w = if w >= 108 { 24 } else { name_w };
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
                    Cell::left(truncate(name, col_name_w)),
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
            .max(34);
        right_col.push(String::new());
        right_col.push(t.bold(&format!(
            "Piped commands, not in adoption ({}):",
            aud.piped.total()
        )));
        for line in aud.piped.breakdown(Some(3)) {
            right_col.push(t.dim(&format!("  {}", truncate(&line, width - 2))));
        }
    }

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

fn render_agents_tab(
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
    body.push(t.bold("Tool output and savings by provider/model:"));
    let headers_m: &[(&str, bool)] = &[
        ("provider/model", false),
        ("calls", true),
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
                Cell::left(truncate(model, name_w)),
                Cell::right(b.reads.to_string()),
                Cell::right(style::fmt_compact_signed(net)),
                bar_cell,
            ]
        })
        .collect();
    body.extend(style::render_table(t, headers_m, &rows_m));
}

fn render_misses_tab(
    t: &Theme,
    w: usize,
    stats: &StatsSnapshot,
    aud: &AuditSummary,
    body: &mut Vec<String>,
) {
    body.push(t.bold("Possible trim misses (recent retries):"));
    if stats.recent_misses.is_empty() {
        body.push(t.green("  None detected in this window."));
    } else {
        for m in &stats.recent_misses {
            body.push(format!(
                "  {} {}",
                t.dim("?"),
                truncate(m, w.saturating_sub(6))
            ));
        }
    }
    body.push(String::new());
    body.push(t.bold("Detected bypasses (from session logs):"));
    if aud.recent_bypasses.is_empty() {
        body.push(t.green("  No bypasses detected in this window."));
    } else {
        for b in &aud.recent_bypasses {
            body.push(format!(
                "  {} {}",
                t.amber("!"),
                truncate(b, w.saturating_sub(6))
            ));
        }
    }
    body.push(String::new());
    body.push(t.bold(&format!(
        "Large untrimmed automatic outputs (>= {} tokens):",
        telemetry::LARGE_PASSTHROUGH_MIN_TOKENS
    )));
    if stats.large_passthroughs.is_empty() {
        body.push(t.green("  No large outputs passed through untrimmed."));
    } else {
        let now = telemetry::now_secs();
        let max_line = w.saturating_sub(6);
        for lp in &stats.large_passthroughs {
            let age = telemetry::fmt_age(lp.ts, now);
            let prefix = format!(
                "{:>7} {:>6} tok  [{}:{}]  ",
                age,
                style::fmt_compact(lp.raw_tokens),
                lp.cmd,
                lp.lang
            );
            let path_budget = max_line.saturating_sub(prefix.chars().count()).max(16);
            let target = compact_target(&lp.path, path_budget);
            let line = format!("{prefix}{target}");
            body.push(format!("  {} {}", t.amber("·"), truncate(&line, max_line)));
        }
    }
}

struct RecommendationView {
    selected: usize,
    detail_scroll: usize,
    show_detail: bool,
    viewport: usize,
}

fn recommendation_detail_lines(
    t: &Theme,
    rec: &telemetry::Recommendation,
    width: usize,
) -> Vec<String> {
    let text_width = width.saturating_sub(2);
    let mut detail = vec![t.bold(&rec.title), String::new(), t.dim("Why it appeared:")];
    detail.extend(
        wrap_words(&rec.evidence, text_width)
            .into_iter()
            .map(|line| format!("  {line}")),
    );
    if let Some(next_step) = &rec.next_step {
        detail.push(String::new());
        detail.push(t.dim("Next step:"));
        detail.extend(
            wrap_words(next_step, text_width)
                .into_iter()
                .map(|line| format!("  {}", t.cyan(&line))),
        );
    }
    detail
}

fn page_down_offset(offset: usize, content_lines: usize, viewport: usize) -> usize {
    offset
        .saturating_add(10)
        .min(content_lines.saturating_sub(viewport))
}

fn render_recommendations_tab(
    t: &Theme,
    w: usize,
    view: RecommendationView,
    report: &telemetry::RecommendationReport,
    body: &mut Vec<String>,
) {
    let RecommendationView {
        selected,
        detail_scroll,
        show_detail,
        viewport,
    } = view;
    let selected = selected.min(report.actions.len().saturating_sub(1));
    if w >= 108 {
        let list_w = (w / 3).clamp(32, 44);
        let detail_w = w.saturating_sub(list_w + 3);
        let mut list = vec![t.bold(&format!("Recommendations ({})", report.actions.len()))];
        if report.actions.is_empty() {
            list.push(t.dim("  No recommendations for this window."));
        }
        for (idx, rec) in report.actions.iter().enumerate() {
            let marker = if idx == selected {
                t.cyan("›")
            } else {
                " ".to_string()
            };
            let title = truncate(&rec.title, list_w.saturating_sub(4));
            let title = if idx == selected {
                t.cyan(&title)
            } else {
                title
            };
            list.push(format!(" {marker} {title}"));
        }
        append_working_well(t, &mut list, &report.working_well, list_w);

        let detail = report
            .actions
            .get(selected)
            .map(|rec| recommendation_detail_lines(t, rec, detail_w))
            .unwrap_or_else(|| vec![t.dim("No recommendation selected.")]);
        let visible_list: Vec<String> = list.into_iter().skip(selected).take(viewport).collect();
        let detail_scroll = detail_scroll.min(detail.len().saturating_sub(viewport));
        let visible_detail: Vec<String> = detail
            .into_iter()
            .skip(detail_scroll)
            .take(viewport)
            .collect();
        body.extend(join_columns(&visible_list, &visible_detail, list_w, 3));
    } else if show_detail && let Some(rec) = report.actions.get(selected) {
        body.push(t.bold(&format!(
            "Recommendation {}/{}",
            selected + 1,
            report.actions.len()
        )));
        body.push(String::new());
        body.push(t.bold(&rec.title));
        body.push(String::new());
        body.push(t.dim("Why it appeared:"));
        body.extend(
            wrap_words(&rec.evidence, w.saturating_sub(4))
                .into_iter()
                .map(|line| format!("  {line}")),
        );
        if let Some(next_step) = &rec.next_step {
            body.push(String::new());
            body.push(t.dim("Next step:"));
            body.extend(
                wrap_words(next_step, w.saturating_sub(4))
                    .into_iter()
                    .map(|line| format!("  {}", t.cyan(&line))),
            );
        }
        append_working_well(t, body, &report.working_well, w);
    } else {
        body.push(t.bold(&format!("Recommendations ({})", report.actions.len())));
        if report.actions.is_empty() {
            body.push(t.dim("  No recommendations for this window."));
        }
        for (idx, rec) in report.actions.iter().enumerate() {
            let marker = if idx == selected {
                t.cyan("›")
            } else {
                " ".to_string()
            };
            let title = truncate(&rec.title, w.saturating_sub(5));
            let title = if idx == selected {
                t.cyan(&title)
            } else {
                title
            };
            body.push(format!(" {marker} {title}"));
        }
        append_working_well(t, body, &report.working_well, w);
    }
}

fn append_working_well(
    t: &Theme,
    body: &mut Vec<String>,
    items: &[telemetry::Recommendation],
    width: usize,
) {
    if items.is_empty() {
        return;
    }
    body.push(String::new());
    body.push(t.bold("Low retry rates:"));
    for item in items {
        let line = format!("{}: {}", item.title, item.evidence);
        body.extend(
            wrap_words(&line, width.saturating_sub(2))
                .into_iter()
                .map(|line| format!("  {}", t.green(&line))),
        );
    }
}

fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

fn render_live_tab(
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
            let saved = *rtok as isize - *otok as isize;
            let p = if *rtok == 0 {
                0.0
            } else {
                (saved as f64 / *rtok as f64) * 100.0
            };
            let age = telemetry::fmt_age(*ts, now);
            let continued = path.split_once(" · ").filter(|(command, _)| {
                (command.starts_with("git:") || command.starts_with("cargo:"))
                    && path.chars().count() > w.saturating_sub(fixed_w)
            });
            let command_fits = continued
                .is_none_or(|(command, _)| command.chars().count() <= w.saturating_sub(fixed_w));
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
                "  {} {:<agent_w$} {:<mode_w$} {:>6}->{:<6} {}  {}",
                t.dim(&format!("{age:>7}")),
                truncate(agent, agent_w),
                truncate(mode, mode_w),
                style::fmt_compact(*rtok),
                style::fmt_compact(*otok),
                t.pct_color(p, &format!("{p:>5.1}%")),
                truncate(&target, target_w)
            ));
            if let Some((_, location)) = continued {
                let mut chars = if command_fits { location } else { path }.chars();
                loop {
                    let line: String = chars.by_ref().take(w.saturating_sub(4).max(1)).collect();
                    if line.is_empty() {
                        break;
                    }
                    body.push(t.dim(&format!("    {line}")));
                }
            }
        }
    }
}

fn render_context_tab(t: &Theme, ctx: &ContextSnapshot, body: &mut Vec<String>) {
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
            ctx.disabled_plugins.join(", ")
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

fn compact_target(s: &str, max_w: usize) -> String {
    if s.chars().count() <= max_w {
        return s.to_string();
    }
    if !s.contains('/')
        || s.starts_with("rg:")
        || s.starts_with("git:")
        || s.starts_with("cargo:")
        || s.starts_with("swift")
    {
        return truncate(s, max_w);
    }
    let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 1 {
        return truncate(s, max_w);
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut used = 1usize; // leading "…"
    for seg in parts.iter().rev() {
        let seg_len = 1 + seg.chars().count(); // "/seg"
        if !kept.is_empty() && used + seg_len > max_w {
            break;
        }
        kept.push(seg);
        used += seg_len;
    }
    kept.reverse();
    let candidate = format!("…/{}", kept.join("/"));
    truncate(&candidate, max_w)
}

fn truncate(s: &str, max: usize) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_live_rows_keep_operations_and_distinct_checkout_paths() {
        let theme = Theme { color: false };
        let mut stats = StatsSnapshot::default();
        stats.recent_events.extend(
            [
                ("git:raw", "git:diff", "~/work/shell-trim"),
                ("cargo:trimmed", "cargo:test", "~/sandbox/shell-trim"),
            ]
            .map(|(mode, command, path)| {
                (
                    0,
                    "codex".into(),
                    mode.into(),
                    format!("{command} · {path}"),
                    4,
                    3,
                )
            }),
        );
        let mut body = Vec::new();
        render_live_tab(&theme, 79, false, &stats, &mut body);
        assert!(body[1].ends_with("git:diff"));
        assert_eq!(body[2], "    ~/work/shell-trim");
        assert!(body[3].ends_with("cargo:test"));
        assert_eq!(body[4], "    ~/sandbox/shell-trim");

        body.clear();
        render_live_tab(&theme, 130, false, &stats, &mut body);
        assert_eq!(body.len(), 3);
        assert!(body[1].ends_with("git:diff · ~/work/shell-trim"));
    }

    #[test]
    fn the_overview_shows_piped_commands_by_form() {
        let t = Theme { color: false };
        let mut piped = audit::Piped::default();
        for _ in 0..3 {
            piped.add("native", "cargo");
        }
        for kind in ["grep", "grep", "rg", "ls", "cat"] {
            piped.add("native", kind);
        }
        piped.add("trm_first", "cargo");
        piped.add("into_trm", "git");
        let aud = AuditSummary {
            piped,
            ..AuditSummary::default()
        };
        for cols in [60, 80, 120, 160] {
            let overview = render_frame(
                &t,
                0,
                "24h",
                None,
                0,
                0,
                false,
                false,
                cols,
                40,
                &StatsSnapshot::default(),
                &aud,
                &ContextSnapshot::default(),
            );
            for expected in [
                "Piped commands",
                "native: cargo 3, grep 2, cat 1 (+2 more)",
                "trm first: cargo 1",
                "into trm: git 1",
            ] {
                // A narrow screen may cut a line, but it keeps what names the form
                let shown = if cols < 100 {
                    &expected[..expected.len().min(18)]
                } else {
                    expected
                };
                assert!(overview.contains(shown), "{cols}: {expected}\n{overview}");
            }
            for line in overview.lines() {
                assert!(style::visible_width(line) < cols, "{cols}: {line:?}");
            }
        }
        // Nothing piped, nothing said
        let quiet = render_frame(
            &t,
            0,
            "24h",
            None,
            0,
            0,
            false,
            false,
            120,
            40,
            &StatsSnapshot::default(),
            &AuditSummary::default(),
            &ContextSnapshot::default(),
        );
        assert!(!quiet.contains("Piped commands"), "{quiet}");
    }

    #[test]
    fn renders_kpi_cards_and_context_tab_cleanly() {
        let t = Theme { color: true };
        let stats = StatsSnapshot::default();
        let aud = AuditSummary::default();
        let ctx = ContextSnapshot {
            by_agent: vec![("agy".into(), 160, 2800, 2960)],
            skills_by_source: vec![("~/.agents".into(), 32, 2800)],
            enabled_skills: 32,
            disabled_plugins: vec!["genomics".into()],
            skipped_manual: 16,
            mcp_servers: vec![("codex".into(), "node_repl".into(), "stdio: node".into())],
        };

        let overview = render_frame(
            &t,
            0,
            "24h",
            Some("7d"),
            0,
            0,
            false,
            false,
            120,
            30,
            &stats,
            &aud,
            &ctx,
        );
        assert!(overview.contains("NET SAVED"));
        assert!(overview.contains("INITIAL CONTEXT"));
        assert!(overview.contains("agy: 3.0K tok"));
        assert!(overview.contains("[24h]"));
        assert!(overview.contains("→7d…"));

        let context = render_frame(
            &t, 4, "24h", None, 0, 0, false, true, 120, 30, &stats, &aud, &ctx,
        );
        assert!(context.contains("[PAUSED]"));
        assert!(context.contains("Initial context by agent"));
        assert!(context.contains("node_repl"));

        // Long plugin list + 60-col terminal must leave 1-col right margin (< 60) and stay <= rows
        let wide_ctx = ContextSnapshot {
            disabled_plugins: (0..12)
                .map(|i| format!("very-long-disabled-plugin-name-{i}"))
                .collect(),
            ..ctx
        };
        let narrow = render_frame(
            &t, 4, "24h", None, 0, 0, false, false, 60, 20, &stats, &aud, &wide_ctx,
        );
        let narrow_lines: Vec<&str> = narrow.lines().collect();
        assert!(
            narrow_lines.len() <= 20,
            "exceeded rows: {}",
            narrow_lines.len()
        );
        assert!(
            narrow_lines[0].contains("5 Ctx"),
            "top tab bar missing: {}",
            narrow_lines[0]
        );
        for (idx, line) in narrow_lines.iter().enumerate() {
            let vw = style::visible_width(line);
            assert!(
                vw < 60,
                "line {idx} hit right edge at 60 cols ({vw}): {line:?}"
            );
        }

        // End-to-end narrow size parsing (40x20) -> render_frame stays strictly < 40 cols
        let (c40, r20) = parse_stty_size(b"20 40\n").unwrap();
        assert_eq!((c40, r20), (40, 20));
        let tiny = render_frame(
            &t, 4, "24h", None, 0, 0, false, false, c40, r20, &stats, &aud, &wide_ctx,
        );
        for (idx, line) in tiny.lines().enumerate() {
            let vw = style::visible_width(line);
            assert!(vw < 40, "line {idx} overflowed 40 cols ({vw}): {line:?}");
        }
    }

    #[test]
    fn recommendation_tab_shows_narrow_list_and_enter_details() {
        let t = Theme { color: true };
        let mut stats = StatsSnapshot::default();
        stats.recommendations = telemetry::RecommendationReport {
            actions: vec![telemetry::Recommendation {
                title: "Inspect YAML trim misses".into(),
                evidence: "1 of 5 trimmed YAML reads was followed by a raw retry.".into(),
                next_step: Some("Run: trm stats --by-lang --misses".into()),
            }],
            working_well: vec![telemetry::Recommendation {
                title: "rg --block".into(),
                evidence: "68 expansions, 0 follow-ups (0%).".into(),
                next_step: None,
            }],
        };
        let aud = AuditSummary::default();
        let ctx = ContextSnapshot::default();

        let overview = render_frame(
            &t, 0, "24h", None, 0, 0, false, false, 60, 20, &stats, &aud, &ctx,
        );
        assert!(overview.contains("Recommendations: 1"), "got: {overview}");

        let list = render_frame(
            &t, 5, "24h", None, 0, 0, false, false, 60, 20, &stats, &aud, &ctx,
        );
        assert!(list.contains("Inspect YAML trim misses"), "got: {list}");
        assert!(list.contains("Enter"), "got: {list}");
        assert!(!list.contains("1 of 5 trimmed YAML reads"), "got: {list}");
        for (idx, line) in list.lines().enumerate() {
            assert!(
                style::visible_width(line) < 60,
                "line {idx} exceeded 60 columns: {line:?}"
            );
        }

        let detail = render_frame(
            &t, 5, "24h", None, 0, 0, true, false, 60, 20, &stats, &aud, &ctx,
        );
        assert!(
            detail.contains("1 of 5 trimmed YAML reads"),
            "got: {detail}"
        );
        assert!(
            detail.contains("Run: trm stats --by-lang --misses"),
            "got: {detail}"
        );
        for (idx, line) in detail.lines().enumerate() {
            assert!(
                style::visible_width(line) < 60,
                "line {idx} exceeded 60 columns: {line:?}"
            );
        }

        let wide = render_frame(
            &t, 5, "24h", None, 0, 0, false, false, 140, 30, &stats, &aud, &ctx,
        );
        assert!(wide.contains("1 of 5 trimmed YAML reads"), "got: {wide}");
        assert!(
            wide.contains("Run: trm stats --by-lang --misses"),
            "got: {wide}"
        );
        assert!(wide.contains("68 expansions, 0 follow-ups"), "got: {wide}");
    }

    #[test]
    fn wide_recommendation_selection_keeps_details_in_view() {
        let t = Theme { color: true };
        let mut stats = StatsSnapshot::default();
        stats.recommendations.actions = (0..8)
            .map(|idx| telemetry::Recommendation {
                title: format!("Recommendation {idx}"),
                evidence: format!("distinctive evidence for recommendation {idx}"),
                next_step: Some(format!("Run: command-{idx}")),
            })
            .collect();
        let mut selected = 6;
        let mut detail_scroll = 7;
        select_recommendation(&mut selected, &mut detail_scroll, 7, 8);
        assert_eq!((selected, detail_scroll), (7, 0));

        let frame = render_frame(
            &t,
            5,
            "24h",
            None,
            detail_scroll,
            selected,
            false,
            false,
            120,
            14,
            &stats,
            &AuditSummary::default(),
            &ContextSnapshot::default(),
        );
        assert!(frame.contains("Recommendation 7"), "got: {frame}");
        assert!(
            frame.contains("distinctive evidence for recommendation 7"),
            "got: {frame}"
        );
    }

    #[test]
    fn recommendation_detail_wraps_within_indented_width() {
        let text = "covering those files.";
        let rec = telemetry::Recommendation {
            title: "Map".into(),
            evidence: text.into(),
            next_step: Some(text.into()),
        };
        let lines = recommendation_detail_lines(&Theme { color: false }, &rec, text.len());
        assert!(
            lines
                .iter()
                .all(|line| style::visible_width(line) <= text.len())
        );
        assert_eq!(
            lines.iter().filter(|line| line.trim() == "files.").count(),
            2
        );
    }

    #[test]
    fn page_down_clamps_recommendation_details_to_last_full_page() {
        let first_page = page_down_offset(0, 6, 4);
        assert_eq!(first_page, 2);
        assert_eq!(page_down_offset(first_page, 6, 4), 2);
        assert_eq!(page_down_offset(0, 3, 4), 0);
    }
}
