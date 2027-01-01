use std::io::{self, IsTerminal, Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::audit::{self, AuditSummary};
use crate::cli::UiOptions;
use crate::context_audit::{self, ContextSnapshot};
use crate::style::{self, Theme};
use crate::telemetry::{self, StatsSnapshot};

mod recommendations;
mod refresh;
mod render;
mod tabs;

use refresh::{Refresh, Workers};
use render::{is_wide, render_frame, render_loading_frame};

const SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

pub(crate) const WINDOWS: &[(&str, Option<u64>)] = &[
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
        let _ = write!(out, "\x1b[?1049h\x1b[?25l\x1b[?1004h");
        let _ = out.flush();

        Self { saved_stty }
    }
}

impl Drop for RawTermGuard {
    fn drop(&mut self) {
        let mut out = io::stdout();
        let _ = write!(out, "\x1b[?1004l\x1b[?25h\x1b[?1049l");
        let _ = out.flush();
        if let Some(ref saved) = self.saved_stty {
            let _ = Command::new("stty").arg(saved).status();
        } else {
            let _ = Command::new("stty").arg("sane").status();
        }
    }
}

const STATS_INTERVAL: Duration = Duration::from_secs(2);

pub fn run(opts: &UiOptions) -> Result<(), String> {
    let since = opts.since_label.as_deref().unwrap_or("24h");
    let mut win_idx = WINDOWS
        .iter()
        .position(|(label, _)| *label == since)
        .ok_or_else(|| format!("unknown window '{since}'"))?;
    let mut tab: usize = 0; // Overview, Agents, Misses, Live, Context, Recommendations
    let mut place = Place::default();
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
            place.scroll,
            place.selected,
            recommendation_detail,
            paused,
            cols,
            rows,
            &stats,
            Some(&aud),
            &ctx,
        );
        crate::output::write_flush(frame.text.as_bytes())?;
        return Ok(());
    }

    crate::sys::note_ending_signals();
    let guard = RawTermGuard::enter();
    let theme = Theme::detect();

    let mut stats = StatsSnapshot::default();
    let mut audit_result = None;
    let mut loading_recommendations = false;
    let mut ctx = ContextSnapshot::default();
    let mut data_win_idx = win_idx;
    let mut initial_loading = true;
    let mut spinner_idx = 0usize;
    let mut last_spinner = Instant::now();
    let mut last_refresh = Instant::now();
    let mut last_size_check = Instant::now();
    let mut last_size = term_size();
    let mut needs_redraw = true;
    let mut last_frame = String::new();

    let mut workers = Workers::start();
    workers.request(win_idx, tab, Refresh::Full);
    let mut action_message = String::new();

    let mut stdin = io::stdin();
    let mut buf = [0u8; 64];
    let mut typed: Vec<u8> = Vec::new();
    let mut typed_at = Instant::now();
    let mut typed_together = 0;
    let mut key_reported = false;

    while crate::sys::ending_signal().is_none() {
        while let Ok((window, summary)) = workers.summaries.try_recv() {
            if window == win_idx {
                audit_result = Some((window, summary));
                needs_redraw = true;
            }
        }
        while let Some(update) = workers.update() {
            // Context audit has no time window — always apply it even if the user switched windows.
            if let Some(c) = update.context {
                ctx = c;
                needs_redraw = true;
            }
            if update.window == win_idx {
                if update.recommended && !workers.pending() {
                    loading_recommendations = false;
                    needs_redraw = true;
                }
                // Ages on the Live and Misses tabs change without new data.
                needs_redraw |= matches!(tab, 2 | 3);
                let Some(mut new_stats) = update.stats else {
                    needs_redraw |= stats.advance_chart(telemetry::now_secs());
                    continue;
                };
                let selected = |stats: &StatsSnapshot, place: &Place| {
                    // The evidence changes with every call that agents make
                    let selected = stats.recommendations.actions.get(place.selected);
                    selected.map(|rec| rec.title.clone())
                };
                let before = selected(&stats, &place);
                if !update.recommended && data_win_idx == update.window {
                    new_stats.recommendations = std::mem::take(&mut stats.recommendations);
                }
                stats = new_stats;
                let last = stats.recommendations.actions.len().saturating_sub(1);
                place.selected = place.selected.min(last);
                if before != selected(&stats, &place) {
                    place.scroll = 0;
                }
                if stats.recommendations.actions.is_empty() {
                    recommendation_detail = false;
                }
                data_win_idx = update.window;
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
            && !workers.pending()
            && last_refresh.elapsed() >= STATS_INTERVAL
        {
            workers.request(win_idx, tab, Refresh::Tick);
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
            let mut frame = if initial_loading || tab == 5 && loading_recommendations {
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
                let frame = render_frame(
                    &theme,
                    tab,
                    WINDOWS[data_win_idx].0,
                    pending_win,
                    place.scroll,
                    place.selected,
                    recommendation_detail,
                    paused,
                    cols,
                    rows,
                    &stats,
                    audit_result
                        .as_ref()
                        .filter(|(w, _)| *w == data_win_idx)
                        .map(|(_, summary)| summary),
                    &ctx,
                );
                // Further would only have to be scrolled back unseen
                place.scroll = place.scroll.min(frame.max_scroll);
                frame.text
            };
            if !initial_loading
                && !loading_recommendations
                && tab == 5
                && !action_message.is_empty()
                && let Some((body, _)) = frame.trim_end_matches('\n').rsplit_once('\n')
            {
                frame = format!(
                    "{body}\n{}\n",
                    style::truncate_ansi(&action_message, cols.saturating_sub(1))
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

        // One key per turn, so each meets the screen that the one before it led to
        let Some(key) = next_key(&mut typed) else {
            match stdin.read(&mut buf) {
                Ok(0) => {
                    // The rest of an arrow key follows at once: what still waits is Esc alone
                    if typed == b"\x1b" && typed_at.elapsed() >= ESC_WAIT {
                        break;
                    }
                    if typed_at.elapsed() >= ESC_WAIT {
                        typed.clear();
                    }
                    let wait = if !typed.is_empty() || initial_loading || workers.pending() {
                        Duration::from_millis(16)
                    } else {
                        Duration::from_millis(300)
                    };
                    // Input was reported, but there was none: do not ask again at once
                    if key_reported {
                        std::thread::sleep(wait.min(Duration::from_millis(50)));
                    }
                    key_reported = crate::sys::wait_for_key(wait);
                }
                Ok(n) => {
                    key_reported = false;
                    typed.extend_from_slice(&buf[..n]);
                    typed_at = Instant::now();
                    typed_together = n;
                    // Ctrl+C also ends when many keys wait before it
                    if buf[..n].contains(&3) {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
            continue;
        };
        let slice = key.as_slice();
        if matches!(slice, b"q" | b"Q" | b"\x1b") {
            break;
        }
        // Terminals that report focus say when someone comes back: then also check the session
        // logs. Without focus the figures go on, as in a pane next to an agent. A manual pause
        // stays, and neither report is a user action.
        if matches!(slice, b"\x1b[O" | b"\x1b[I") {
            if slice == b"\x1b[I" && !paused && !initial_loading {
                workers.request(win_idx, tab, Refresh::Resume);
                loading_recommendations = tab == 5;
                last_refresh = Instant::now();
                needs_redraw = true;
            }
            continue;
        }
        if !action_message.is_empty() {
            action_message.clear();
            needs_redraw = true;
        }
        let wide = is_wide(last_size.0);
        // The arrow and page keys move the selection only where there is a list
        let items = if tab == 5 && (wide || !recommendation_detail) {
            stats.recommendations.actions.len()
        } else {
            0
        };
        let previous_tab = tab;
        match slice {
            b"1" => {
                tab = 0;
                place.scroll = 0;
                needs_redraw = true;
            }
            b"2" => {
                tab = 1;
                place.scroll = 0;
                needs_redraw = true;
            }
            b"3" => {
                tab = 2;
                place.scroll = 0;
                needs_redraw = true;
            }
            b"4" => {
                tab = 3;
                place.scroll = 0;
                needs_redraw = true;
            }
            b"5" => {
                tab = 4;
                place.scroll = 0;
                recommendation_detail = false;
                needs_redraw = true;
            }
            b"6" => {
                tab = 5;
                place.scroll = 0;
                recommendation_detail = false;
                needs_redraw = true;
            }
            b"\t" | b"l" | b"\x1b[C" | b"\x1bOC" => {
                tab = (tab + 1) % NUM_TABS;
                place.scroll = 0;
                recommendation_detail = false;
                needs_redraw = true;
            }
            b"h" | b"\x1b[D" | b"\x1bOD" | b"\x1b[Z" => {
                tab = (tab + NUM_TABS - 1) % NUM_TABS;
                place.scroll = 0;
                recommendation_detail = false;
                needs_redraw = true;
            }
            b"j" | b"\x1b[B" | b"\x1bOB" => {
                place.step(1, items, wide);
                needs_redraw = true;
            }
            b"k" | b"\x1b[A" | b"\x1bOA" => {
                place.step(-1, items, wide);
                needs_redraw = true;
            }
            b"b" | [127] | [8] if tab == 5 && recommendation_detail => {
                recommendation_detail = false;
                place.scroll = 0;
                needs_redraw = true;
            }
            b"\r" | b"\n" if tab == 5 => {
                if loading_recommendations {
                    action_message = "Press the key again to apply.".into();
                    needs_redraw = true;
                    continue;
                }
                if (wide || recommendation_detail)
                    && let Some(action) = stats
                        .recommendations
                        .actions
                        .get(place.selected)
                        .and_then(|rec| rec.action.as_ref())
                {
                    if matches!(action, telemetry::RecommendationAction::InspectMisses) {
                        tab = 2;
                        workers.request(win_idx, tab, Refresh::Tab);
                        place.scroll = 0;
                        needs_redraw = true;
                        continue;
                    }
                    // Pasted text, or a key pressed before its screen was seen, edits no file
                    if typed_together > 1 {
                        action_message = "Press the key again to apply.".into();
                        needs_redraw = true;
                        continue;
                    }
                    let result = action.apply();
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
                        workers.request(win_idx, tab, Refresh::Applied);
                        loading_recommendations = true;
                        recommendation_detail = false;
                        place.scroll = 0;
                    }
                    needs_redraw = true;
                } else if !wide && !stats.recommendations.actions.is_empty() {
                    recommendation_detail = !recommendation_detail;
                    place.scroll = 0;
                    needs_redraw = true;
                }
            }
            b"\x1b[6~" | [4] => {
                place.step(10, items, wide);
                needs_redraw = true;
            }
            b"\x1b[5~" | [21] => {
                place.step(-10, items, wide);
                needs_redraw = true;
            }
            b"g" | b"\x1b[H" => {
                place.scroll = 0;
                needs_redraw = true;
            }
            b"p" | b"P" => {
                paused = !paused;
                if !paused && !initial_loading {
                    workers.request(win_idx, tab, Refresh::Resume);
                    loading_recommendations = tab == 5;
                    last_refresh = Instant::now();
                }
                needs_redraw = true;
            }
            b"w" | b"W" => {
                win_idx = (win_idx + 1) % WINDOWS.len();
                place.scroll = 0;
                workers.request(win_idx, tab, Refresh::Window);
                loading_recommendations = tab == 5;
                last_refresh = Instant::now();
                needs_redraw = true;
            }
            b"r" | b"R" => {
                workers.request(win_idx, tab, Refresh::Full);
                loading_recommendations = tab == 5;
                last_refresh = Instant::now();
                needs_redraw = true;
            }
            _ => {}
        }
        if tab != previous_tab {
            loading_recommendations = tab == 5;
            workers.request(win_idx, tab, Refresh::Tab);
        }
    }

    drop(guard);
    if let Some(signal) = crate::sys::ending_signal() {
        crate::sys::end_by_signal(signal);
    }
    Ok(())
}

/// How long the rest of a key's bytes may take, as over a slow connection.
const ESC_WAIT: Duration = Duration::from_millis(50);

/// Take the first key from the bytes typed so far: one byte, or a whole escape sequence.
/// `None` if there is none, or only the start of a sequence.
fn next_key(typed: &mut Vec<u8>) -> Option<Vec<u8>> {
    let len = match typed.as_slice() {
        [] | [27] => return None,
        // Esc twice, or Esc and a character, as Alt sends
        [27, 27, ..] => 1,
        [27, b'O'] => return None,
        [27, b'O', ..] => 3,
        [27, b'[', rest @ ..] => {
            let end = rest.iter().position(|byte| !(0x20..0x40).contains(byte))?;
            // Anything but a letter or a sign such as `~` is no end: it is a key of its own
            2 + end + usize::from((0x40..0x7f).contains(&rest[end]))
        }
        [27, ..] => 2,
        _ => 1,
    };
    Some(typed.drain(..len).collect())
}

/// Where the user is in a tab: the selected recommendation, and how far the view is scrolled
/// from where that puts it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Place {
    selected: usize,
    scroll: usize,
}

impl Place {
    /// Move by an arrow key, or by a page key for more than one step. In a list of `items`
    /// the selection moves; past its last one the view scrolls on, and back the same way.
    /// On a `wide` screen the page keys always scroll, for the details beside the list.
    fn step(&mut self, by: isize, items: usize, wide: bool) {
        let page = by.unsigned_abs() > 1;
        let on_last = self.selected + 1 >= items;
        let selects = items > 0 && !(wide && page) && (!on_last || (by < 0 && self.scroll == 0));
        if !selects {
            self.scroll = self.scroll.saturating_add_signed(by);
            return;
        }
        let next = self.selected.saturating_add_signed(by).min(items - 1);
        if next != self.selected {
            *self = Self {
                selected: next,
                scroll: 0,
            };
        }
    }
}

fn term_size() -> (usize, usize) {
    if let Some(size) = crate::sys::terminal_size() {
        return size;
    }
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

fn parse_stty_size(stdout: &[u8]) -> Option<(usize, usize)> {
    let s = String::from_utf8_lossy(stdout);
    let mut it = s.split_whitespace();
    let r = it.next()?.parse::<usize>().ok()?;
    let c = it.next()?.parse::<usize>().ok()?;
    if r == 0 || c == 0 {
        return None;
    }
    Some((c, r))
}

#[cfg(test)]
mod tests {
    use super::recommendations::recommendation_detail_lines;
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
    fn pending_audit_shows_usable_stats_without_claiming_zero_adoption() {
        let mut stats = StatsSnapshot::default();
        stats.events_count = 57;
        for (color, width) in [(true, 150), (false, 80)] {
            for tab in [0, 2] {
                let frame = render_frame(
                    &Theme { color },
                    tab,
                    "24h",
                    None,
                    0,
                    0,
                    false,
                    false,
                    width,
                    36,
                    &stats,
                    None,
                    &ContextSnapshot::default(),
                )
                .text;
                assert!(
                    frame.contains("Loading audit…") && frame.contains("57"),
                    "{frame}"
                );
                for misleading in ["0/0", "No bypasses detected", "No agent session logs"] {
                    assert!(!frame.contains(misleading), "{frame}");
                }
            }
        }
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
                Some(&AuditSummary::default()),
                &ContextSnapshot::default(),
            )
            .text;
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
        stats.recent_misses = vec![(now, evil())];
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
            bypass_samples: vec![audit::BypassSample {
                ts: None,
                agent: evil(),
                model: evil(),
                kind: "rg",
                cmd: evil(),
            }],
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
                    Some(&aud),
                    &ctx,
                )
                .text;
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
                Some(&aud),
                &ContextSnapshot::default(),
            )
            .text;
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
            Some(&AuditSummary::default()),
            &ContextSnapshot::default(),
        )
        .text;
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
            Some(&aud),
            &ctx,
        )
        .text;
        assert!(overview.contains("EST. NET REDUCTION"));
        assert!(overview.contains("INITIAL CONTEXT"));
        assert!(overview.contains("agy: 3.0K tok"));
        assert!(overview.contains("[24h]"));
        assert!(overview.contains("→7d…"));

        let context = render_frame(
            &t,
            4,
            "24h",
            None,
            0,
            0,
            false,
            true,
            120,
            30,
            &stats,
            Some(&aud),
            &ctx,
        )
        .text;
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
            &t,
            4,
            "24h",
            None,
            0,
            0,
            false,
            false,
            60,
            20,
            &stats,
            Some(&aud),
            &wide_ctx,
        )
        .text;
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
            &t,
            4,
            "24h",
            None,
            0,
            0,
            false,
            false,
            c40,
            r20,
            &stats,
            Some(&aud),
            &wide_ctx,
        )
        .text;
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
                title: "A setting".into(),
                evidence: "68 calls, 0 follow-ups (0%).".into(),
                action: None,
                next_step: None,
            }],
        };
        let aud = AuditSummary::default();
        let ctx = ContextSnapshot::default();

        let overview = render_frame(
            &t,
            0,
            "24h",
            None,
            0,
            0,
            false,
            false,
            60,
            20,
            &stats,
            Some(&aud),
            &ctx,
        )
        .text;
        assert!(!overview.contains("Recommendations:"), "got: {overview}");

        let list = render_frame(
            &t,
            5,
            "24h",
            None,
            0,
            0,
            false,
            false,
            60,
            20,
            &stats,
            Some(&aud),
            &ctx,
        )
        .text;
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
            &t,
            5,
            "24h",
            None,
            0,
            0,
            true,
            false,
            60,
            20,
            &stats,
            Some(&aud),
            &ctx,
        )
        .text;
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
            &t,
            5,
            "24h",
            None,
            0,
            0,
            false,
            false,
            140,
            30,
            &stats,
            Some(&aud),
            &ctx,
        )
        .text;
        assert!(wide.contains("1 of 5 trimmed YAML reads"), "got: {wide}");
        assert!(
            wide.contains("Run: trm stats --by-lang --misses"),
            "got: {wide}"
        );
        assert!(wide.contains("68 calls, 0 follow-ups"), "got: {wide}");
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
        let mut place = Place {
            selected: 6,
            scroll: 7,
        };
        place.step(1, 8, true);
        assert_eq!((place.selected, place.scroll), (7, 0));

        let frame = render_frame(
            &t,
            5,
            "24h",
            None,
            place.scroll,
            place.selected,
            false,
            false,
            120,
            14,
            &stats,
            Some(&AuditSummary::default()),
            &ContextSnapshot::default(),
        )
        .text;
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

    /// Every screen that keys can lead to, from the top to where nothing moves any more.
    fn walk(cols: usize, rows: usize, stats: &StatsSnapshot, page: isize) -> Vec<String> {
        let mut place = Place::default();
        let mut screens = Vec::new();
        for step in [1, page] {
            loop {
                let frame = render_frame(
                    &Theme { color: false },
                    5,
                    "24h",
                    None,
                    place.scroll,
                    place.selected,
                    false,
                    false,
                    cols,
                    rows,
                    stats,
                    Some(&AuditSummary::default()),
                    &ContextSnapshot::default(),
                );
                place.scroll = place.scroll.min(frame.max_scroll);
                screens.push(frame.text);
                let before = place.clone();
                place.step(step, stats.recommendations.actions.len(), is_wide(cols));
                place.scroll = place.scroll.min(frame.max_scroll);
                if place == before {
                    break;
                }
            }
        }
        // The way back needs no step more than the way there
        for _ in 0..screens.len() {
            place.step(-1, stats.recommendations.actions.len(), is_wide(cols));
        }
        assert_eq!(place, Place::default(), "{cols}x{rows}");
        screens
    }

    #[test]
    fn every_line_of_the_recommend_tab_can_be_reached() {
        let item = |name: String| telemetry::Recommendation {
            title: name.clone(),
            evidence: "long evidence ".repeat(40) + &name + "ends",
            action: None,
            next_step: None,
        };
        for actions in [0, 1, 30] {
            let mut stats = StatsSnapshot::default();
            let report = &mut stats.recommendations;
            report.actions = (0..actions).map(|n| item(format!("action-{n}."))).collect();
            report.working_well = (0..9).map(|n| item(format!("well-{n}."))).collect();
            report.collecting = (0..20).map(|n| format!("trial-{n}.")).collect();
            report.completed = (0..9).map(|n| format!("result-{n}.")).collect();
            for (cols, rows) in [(80, 24), (120, 24), (120, 30), (200, 60), (40, 8), (130, 7)] {
                let seen = walk(cols, rows, &stats, 10).concat();
                let mut wanted: Vec<String> =
                    (0..actions).map(|n| format!("action-{n}.")).collect();
                if is_wide(cols) && actions > 0 {
                    wanted.push(format!("action-{}.ends", actions - 1));
                }
                wanted.extend((0..9).map(|n| format!("well-{n}.")));
                wanted.extend((0..20).map(|n| format!("trial-{n}.")));
                wanted.extend((0..9).map(|n| format!("result-{n}.")));
                for line in wanted {
                    assert!(seen.contains(&line), "{cols}x{rows}, {actions}: {line}");
                }
            }
        }
    }

    #[test]
    fn a_frame_fits_every_screen_and_names_its_window() {
        let mut stats = StatsSnapshot::default();
        let bucket = |name: &str| (name.to_string(), telemetry::Bucket::default());
        stats.events_count = 1_234_567;
        stats.by_agent = [bucket("codex"), bucket("漢字漢字漢字漢字漢字漢字漢字漢字")].into();
        stats.by_cmd = [bucket("read")].into();
        stats.misses_count = 40;
        stats.recent_misses = vec![(0, "漢字 🚀 ".repeat(30)); 40];
        stats.recent_events = vec![
            (
                0,
                "漢字エージェント漢字エージェント".into(),
                "git:raw".into(),
                format!("git:diff · /x/{}", "ファイル/".repeat(30)),
                4,
                3
            );
            60
        ];
        stats.daily_saved = [1, 2, 3, 4, 5, 6, 7];
        for cols in (1..=26)
            .chain((30..=170).step_by(9))
            .chain([79, 80, 81, 92, 93, 109])
        {
            for rows in [1, 5, 6, 8, 12, 13, 24, 50] {
                for tab in 0..6 {
                    let color = (cols / 2 + tab) % 2 == 0;
                    let paused = cols % 2 == 0;
                    let pending = (cols % 3 == 0).then_some("30d");
                    let screen = render_frame(
                        &Theme { color },
                        tab,
                        "24h",
                        pending,
                        0,
                        0,
                        false,
                        paused,
                        cols,
                        rows,
                        &stats,
                        Some(&AuditSummary::default()),
                        &ContextSnapshot::default(),
                    )
                    .text;
                    let at = format!("{cols}x{rows}, tab {tab}:\n{screen}");
                    assert!(screen.lines().count() <= rows, "{at}");
                    for line in screen.lines() {
                        assert!(style::visible_width(line) < cols.max(2), "{at}");
                    }
                    let top = screen.lines().next().unwrap_or_default();
                    if cols < 20 || rows < 6 {
                        assert!(!screen.contains("[24h]"), "{at}");
                        continue;
                    }
                    assert_eq!(screen.lines().count(), rows, "{at}");
                    assert!(top.contains("[24h]"), "{at}");
                    assert_eq!(top.contains("30d…"), pending.is_some(), "{at}");
                    assert_eq!(top.contains("[P"), paused, "{at}");
                    let keys = screen.lines().last().unwrap_or_default();
                    assert!(keys.contains("[q] quit"), "{at}");
                    // At the usual size no figure is cut
                    let mut parts = screen.split('\u{1b}');
                    let mut screen = parts.next().unwrap_or_default().to_string();
                    for part in parts {
                        screen.push_str(part.split_once('m').map_or("", |(_, text)| text));
                    }
                    if cols >= 80 && rows >= 24 {
                        assert!(
                            screen.contains("▁▂▃▄▅▆▇") || screen.contains("▂▃▄▅▆▇█"),
                            "{at}"
                        );
                        assert!(
                            screen.contains("Context: 0 tok") || screen.contains("INITIAL CONTEXT"),
                            "{at}"
                        );
                        assert!(
                            screen.contains("+0 piped") || screen.contains("logs, 0 piped"),
                            "{at}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_cards_are_shown_only_where_every_figure_fits() {
        let mut stats = StatsSnapshot::default();
        stats.net_saved = 3_400_000;
        stats.net_pct = 61.5;
        let bucket = |raw_tokens, out_tokens| telemetry::Bucket {
            raw_tokens,
            out_tokens,
            ..telemetry::Bucket::default()
        };
        stats.by_mode = [("slice", bucket(900, 900)), ("grouped", bucket(1000, 268))]
            .map(|(mode, bucket)| (mode.to_string(), bucket))
            .into();
        stats.events_count = 506;
        stats.misses_count = 73;
        stats.wasted_tokens = 1_300_000;
        stats.daily_saved = [1, 2, 3, 4, 5, 6, 7];
        let mut aud = AuditSummary {
            files_scanned: 1,
            adopted: 1200,
            bypasses: 34,
            adoption_pct: 97.2,
            ..AuditSummary::default()
        };
        for _ in 0..30 {
            aud.piped.add("native", "cargo");
        }
        let ctx = ContextSnapshot {
            by_agent: vec![("claude".into(), 160, 2800, 2960)],
            enabled_skills: 32,
            ..ContextSnapshot::default()
        };
        for cols in 80..=170 {
            let screen = render_frame(
                &Theme { color: true },
                0,
                "24h",
                None,
                0,
                0,
                false,
                false,
                cols,
                24,
                &stats,
                Some(&aud),
                &ctx,
            )
            .text;
            let plain: Vec<String> = screen
                .lines()
                .map(|line| {
                    let mut parts = line.split('\u{1b}');
                    let first = parts.next().unwrap_or_default().to_string();
                    first
                        + &parts
                            .map(|part| part.split_once('m').map_or("", |(_, text)| text))
                            .collect::<String>()
                })
                .collect();
            let at = format!("{cols}:\n{}", plain[..8].join("\n"));
            let cards = plain[2].starts_with('╭');
            assert_eq!(cards, cols >= 116, "{at}");
            let head = plain[2..6].join("\n");
            for figure in [
                "61.5%",
                "(1200/1234)",
                "1200/1234 (97.2%)",
                "30 piped",
                "506",
                "73",
            ]
            .iter()
            .chain(&["1.3M", "claude: 3.0K tok", "▂▃▄▅▆▇█"])
            .chain(&[if cards { "73% of shortened" } else { "73.2%" }])
            {
                let other_form = if cards {
                    figure.contains("97.2%)")
                } else {
                    figure.ends_with("1234)")
                };
                assert!(other_form || head.contains(figure), "{figure}, {at}");
            }
            if cards {
                let borders = |line: &str| -> Vec<usize> {
                    line.chars()
                        .enumerate()
                        .filter(|(_, c)| "╭╮│╰╯".contains(*c))
                        .map(|(i, _)| i)
                        .collect()
                };
                assert_eq!(borders(&plain[2]).len(), 8, "{at}");
                for line in &plain[3..6] {
                    assert_eq!(borders(line), borders(&plain[2]), "{at}");
                }
            }
        }
    }

    #[test]
    fn typed_bytes_are_taken_key_by_key() {
        let keys = |typed: &[u8]| {
            let mut typed = typed.to_vec();
            let mut keys = Vec::new();
            while let Some(key) = next_key(&mut typed) {
                keys.push(String::from_utf8_lossy(&key).replace('\x1b', "^"));
            }
            (keys, typed)
        };
        for (typed, expected, waiting) in [
            (&b"jj"[..], &["j", "j"][..], &b""[..]),
            (b"\x1b[B\x1b[B\x1b[B", &["^[B", "^[B", "^[B"], b""),
            (b"\x1b[6~w\x1bOA", &["^[6~", "w", "^OA"], b""),
            // The end of a sequence can come with the next read
            (b"j\x1b", &["j"], b"\x1b"),
            (b"j\x1b[", &["j"], b"\x1b["),
            (b"\x1b[1;5", &[], b"\x1b[1;5"),
            (b"\x1b[1;5B1", &["^[1;5B", "1"], b""),
            (b"\x1b\x1b[A", &["^", "^[A"], b""),
            (b"\x1bj", &["^j"], b""),
            (b"\x1b[\x1b[A", &["^[", "^[A"], b""),
        ] {
            let (found, rest) = keys(typed);
            assert_eq!(found, expected, "{typed:?}");
            assert_eq!(rest, waiting, "{typed:?}");
        }
        // Whatever arrives, every byte is taken once and nothing hangs
        let mut seed = 7u32;
        for _ in 0..20_000 {
            let bytes: Vec<u8> = (0..8)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    b"\x1b[OAB~;1jq\x03\xe6"[(seed >> 16) as usize % 12]
                })
                .collect();
            let mut typed = bytes.clone();
            let mut taken = Vec::new();
            while let Some(key) = next_key(&mut typed) {
                assert!(!key.is_empty());
                taken.extend(key);
            }
            taken.extend(&typed);
            assert_eq!(taken, bytes);
        }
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
            assert!(lines[0].contains(&format!("[{win}]")), "{frame}");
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
