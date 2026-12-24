use std::io::{self, IsTerminal, Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::audit::{self, AuditSummary};
use crate::cli::UiOptions;
use crate::context_audit::{self, ContextSnapshot};
use crate::style::{self, Theme};
use crate::telemetry::{self, StatsSnapshot};

mod recommendations;
mod render;
mod tabs;

use recommendations::{page_down_offset, recommendation_detail_lines};
use render::{render_frame, render_kpi_header, render_loading_frame};

const SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

const WINDOWS: &[(&str, Option<u64>)] = &[
    ("1h", Some(3_600)),
    ("24h", Some(86_400)),
    ("7d", Some(7 * 86_400)),
    ("30d", Some(30 * 86_400)),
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
            // -isig: Ctrl+C arrives as byte 3 so Drop restores the terminal
            .args(["-echo", "-icanon", "-isig", "min", "0", "time", "0"])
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
        Some("30d") => 3,
        Some("all") => 4,
        _ => 1, // default 24h
    };
    let mut tab: usize = 0; // Overview, Agents, Misses, Live, Context, Recommendations
    let mut scroll: usize = 0;
    let mut selected_recommendation = 0usize;
    let mut recommendation_detail = false;
    let mut paused = false;

    // Without a terminal no key can arrive to quit it
    if opts.once || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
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

    let mut stats = StatsSnapshot::default();
    let mut aud = AuditSummary::default();
    let mut ctx = ContextSnapshot::default();
    let mut data_win_idx = win_idx;
    let mut initial_loading = true;
    let mut ctx_loaded = false;
    let mut spinner_idx = 0usize;
    let mut last_spinner = Instant::now();
    let mut last_refresh = Instant::now();
    let mut last_size_check = Instant::now();
    let mut last_size = term_size();
    let mut needs_redraw = true;
    let mut last_frame = String::new();

    // Offload telemetry / session-log / context disk scans to a background worker
    // so startup and keypresses (tab switching, scrolling, window cycling, quit) stay <1ms instant.
    let (req_tx, req_rx) = std::sync::mpsc::channel::<(usize, bool)>();
    let (res_tx, res_rx) =
        std::sync::mpsc::channel::<(usize, StatsSnapshot, AuditSummary, Option<ContextSnapshot>)>();
    let _worker = std::thread::spawn(move || {
        let mut model_cache = telemetry::ModelTimelineCache::default();
        let mut audit_cache = audit::AuditCache::default();
        while let Ok(mut req) = req_rx.recv() {
            // Coalesce rapid `w` / `r` presses so we only scan the latest requested window.
            let mut include_ctx = req.1;
            while let Ok(newer) = req_rx.try_recv() {
                include_ctx |= newer.1;
                req = newer;
            }
            let secs = WINDOWS[req.0].1;
            let new_stats = telemetry::load_snapshot_with_cache(secs, &mut model_cache);
            let new_aud = audit::load_summary_with_cache(secs, &mut audit_cache);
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
    let mut refresh_in_flight = req_tx.send((win_idx, true)).is_ok();
    let mut action_message = String::new();
    let mut discard_refresh = false;

    let mut stdin = io::stdin();
    let mut buf = [0u8; 8];

    loop {
        while let Ok((resp_win, new_stats, new_aud, new_ctx)) = res_rx.try_recv() {
            refresh_in_flight = false;
            // Context audit has no time window — always apply it even if the user switched windows.
            if let Some(c) = new_ctx {
                ctx = c;
                ctx_loaded = true;
                needs_redraw = true;
            }
            if std::mem::take(&mut discard_refresh) {
                continue;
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
                if initial_loading {
                    initial_loading = false;
                    last_refresh = Instant::now();
                }
                needs_redraw = true;
            }
        }

        if initial_loading && last_spinner.elapsed() >= Duration::from_millis(80) {
            spinner_idx = (spinner_idx + 1) % SPINNER.len();
            last_spinner = Instant::now();
            needs_redraw = true;
        }

        if !initial_loading
            && !paused
            && !refresh_in_flight
            && last_refresh.elapsed() >= Duration::from_secs(2)
        {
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
            let mut frame = if initial_loading {
                render_loading_frame(
                    &theme,
                    tab,
                    WINDOWS[win_idx].0,
                    SPINNER[spinner_idx],
                    cols,
                    rows,
                )
            } else {
                let pending_win = (data_win_idx != win_idx).then_some(WINDOWS[win_idx].0);
                render_frame(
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
                )
            };
            if !initial_loading
                && tab == 5
                && !action_message.is_empty()
                && let Some((body, _)) = frame.trim_end_matches('\n').rsplit_once('\n')
            {
                frame = format!(
                    "{body}\n{}\n",
                    render::truncate(&action_message, cols.saturating_sub(1))
                );
            }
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
            Ok(0) => {
                let wait = if initial_loading || refresh_in_flight {
                    Duration::from_millis(16)
                } else {
                    Duration::from_millis(50)
                };
                std::thread::sleep(wait);
            }
            Ok(n) => {
                let slice = &buf[..n];
                // Ctrl+C may arrive together with other keys; ESC alone, as arrows start with it
                if slice == b"q" || slice == b"Q" || slice.contains(&3) || slice == [27] {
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
                    b"b" | [127] | [8] if tab == 5 && recommendation_detail => {
                        recommendation_detail = false;
                        scroll = 0;
                        action_message.clear();
                        needs_redraw = true;
                    }
                    b"\r" | b"\n" | b"R" if tab == 5 => {
                        let narrow = last_size.0.saturating_sub(1).max(20) < 108;
                        if (!narrow || recommendation_detail)
                            && let Some(action) = stats
                                .recommendations
                                .actions
                                .get(selected_recommendation)
                                .and_then(|rec| rec.action.as_ref())
                            && (slice != b"R" || action.can_choose_raw())
                        {
                            if matches!(action, telemetry::RecommendationAction::InspectMisses) {
                                tab = 2;
                                scroll = 0;
                                needs_redraw = true;
                                continue;
                            }
                            let result = action.apply(slice == b"R");
                            let refresh = result.is_ok()
                                || matches!(
                                    action,
                                    telemetry::RecommendationAction::Config(_)
                                        | telemetry::RecommendationAction::Preference(_)
                                );
                            action_message = match result {
                                Ok(()) => match action.follow_up() {
                                    Some(next) => format!("Applied. {next}"),
                                    None => "Recommendation applied.".into(),
                                },
                                Err(error) => error.chars().filter(|c| !c.is_control()).collect(),
                            };
                            if refresh {
                                // Ignore an in-flight snapshot built before the config was checked.
                                discard_refresh = refresh_in_flight;
                                stats = telemetry::load_snapshot(WINDOWS[win_idx].1);
                                data_win_idx = win_idx;
                                selected_recommendation = selected_recommendation
                                    .min(stats.recommendations.actions.len().saturating_sub(1));
                                recommendation_detail = false;
                                scroll = 0;
                            }
                            needs_redraw = true;
                        } else if slice != b"R"
                            && narrow
                            && !stats.recommendations.actions.is_empty()
                        {
                            recommendation_detail = !recommendation_detail;
                            scroll = 0;
                            needs_redraw = true;
                        }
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
                        if req_tx.send((win_idx, !ctx_loaded)).is_ok() {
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

#[cfg(test)]
mod tests {
    use super::tabs::render_live_tab;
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
    fn the_misses_tab_does_not_call_older_misses_none() {
        for (misses_count, expected) in [
            (0, "None detected in this window."),
            (3, "3 older misses are counted above but no longer listed."),
        ] {
            let mut stats = StatsSnapshot::default();
            stats.misses_count = misses_count;
            let tab = render_frame(
                &Theme { color: false },
                2,
                "all",
                None,
                0,
                0,
                false,
                false,
                120,
                40,
                &stats,
                &AuditSummary::default(),
                &ContextSnapshot::default(),
            );
            assert!(tab.contains(expected), "{tab}");
            assert_eq!(tab.contains("None detected"), misses_count == 0, "{tab}");
        }
    }

    #[test]
    fn no_tab_prints_control_characters_from_logs_or_project_files() {
        let evil = || "a\u{1b}]0;PWNED\u{7}\n\u{9b}2Jz".to_string();
        let now = telemetry::now_secs();
        let mut stats = StatsSnapshot::default();
        stats.misses_count = 1;
        stats.recent_misses = vec![evil()];
        stats.recent_events = vec![(now, evil(), evil(), evil(), 4, 3)];
        stats.large_passthroughs.push(telemetry::LargePassthrough {
            ts: now,
            cmd: evil(),
            lang: evil(),
            path: evil(),
            agent: evil(),
            model_key: evil(),
            total_lines: 9,
            raw_tokens: 999,
        });
        for map in [&mut stats.by_cmd, &mut stats.by_agent, &mut stats.by_model] {
            map.insert(evil(), telemetry::Bucket::default());
        }
        let aud = AuditSummary {
            by_model: vec![(evil(), 1, 2, 50.0)],
            recent_bypasses: vec![evil()],
            ..AuditSummary::default()
        };
        let ctx = ContextSnapshot {
            by_agent: vec![("agy".into(), 1, 2, 3)],
            skills_by_source: vec![(evil(), 1, 2)],
            enabled_skills: 1,
            disabled_plugins: vec![evil()],
            skipped_manual: 0,
            mcp_servers: vec![("repo".into(), evil(), evil())],
        };
        let mut found = Vec::new();
        for tab in 0..6 {
            for cols in [200, 90] {
                let frame = render_frame(
                    &Theme { color: false },
                    tab,
                    "24h",
                    None,
                    0,
                    0,
                    false,
                    false,
                    cols,
                    80,
                    &stats,
                    &aud,
                    &ctx,
                );
                for line in frame.lines() {
                    if line.chars().any(char::is_control) || line.starts_with("\u{9b}") {
                        found.push(format!("tab {tab}: {line:?}"));
                    }
                }
            }
        }
        assert!(found.is_empty(), "{}", found.join("\n"));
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
        assert!(overview.contains("EST. NET REDUCTION"));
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
            collecting: Vec::new(),
            completed: Vec::new(),
            actions: vec![telemetry::Recommendation {
                title: "Inspect YAML trim misses".into(),
                evidence: "1 of 5 trimmed YAML reads was followed by a raw retry.".into(),
                action: None,
                next_step: Some("Run: trm stats --by-lang --misses".into()),
            }],
            working_well: vec![telemetry::Recommendation {
                title: "rg --block".into(),
                evidence: "68 expansions, 0 follow-ups (0%).".into(),
                action: None,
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
                action: None,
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
            action: None,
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

    #[test]
    fn loading_frame_shows_tab_window_and_spinner_within_terminal_bounds() {
        let theme = Theme { color: false };
        for (cols, rows, tab, win) in [(100, 24, 0, "24h"), (60, 20, 2, "7d")] {
            let frame = render_loading_frame(&theme, tab, win, '⠋', cols, rows);
            let lines: Vec<&str> = frame.split_terminator('\n').collect();
            assert_eq!(lines.len(), rows, "{cols}x{rows}:\n{frame}");
            for line in &lines {
                assert!(
                    style::visible_width(line) <= cols.saturating_sub(1),
                    "overflow ({cols}x{rows}): {line}"
                );
            }
            if cols >= 84 {
                assert!(lines[0].contains(&format!("[{win}]")), "{frame}");
            }
            assert!(frame.contains('⠋'), "{frame}");
            assert!(
                frame.contains(&format!("Loading telemetry and session logs ({win})")),
                "{frame}"
            );
            let expected_tab = if cols < 74 {
                ["1 Over", "2 Agnt", "3 Miss"][tab]
            } else {
                ["1 Overview", "2 Agents", "3 Misses"][tab]
            };
            assert!(lines[0].contains(expected_tab), "{frame}");
        }
    }
}
