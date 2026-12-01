//! Reading the recorded events: savings, misses, recommendations and `trm stats`.

use super::store::*;
use crate::cli::{LineRange, StatsOptions};
use crate::style::{self, Cell, Theme};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

type SessionModelTimeline = Vec<(u64, String, String)>;

pub const LARGE_PASSTHROUGH_MIN_TOKENS: usize = 300;

#[derive(Debug, Clone)]
pub struct LargePassthrough {
    pub ts: u64,
    pub cmd: String,
    pub lang: String,
    pub path: String,
    pub agent: String,
    pub model_key: String,
    pub total_lines: usize,
    pub raw_tokens: usize,
}

#[derive(Debug, Clone)]
pub struct TrimMiss {
    pub session: Option<String>,
    pub ts: u64,
    pub cmd: String,
    pub path: String,
    pub agent: String,
    pub model_key: String,
    pub first_mode: String,
    pub followup_mode: String,
    pub followup_range: Option<String>,
    pub total_lines: usize,
    pub delta_secs: u64,
    pub wasted_tokens: usize,
}

#[derive(Debug, Default, Clone)]
pub struct Bucket {
    pub reads: usize,
    pub raw_tokens: usize,
    pub out_tokens: usize,
    pub misses: usize,
    pub wasted_tokens: usize,
    pub drilldowns: usize,
    pub outline_misses: usize,
}

impl Bucket {
    pub fn outline_drilldown_pct(&self) -> Option<f64> {
        let total = self.drilldowns + self.outline_misses;
        (total > 0).then(|| self.drilldowns as f64 * 100.0 / total as f64)
    }
}

#[derive(Debug, Default, Clone)]
pub struct StatsSnapshot {
    pub(super) earlier_maps: Vec<Event>,
    pub events_count: usize,
    pub raw_tokens: usize,
    pub out_tokens: usize,
    pub gross_saved: isize,
    pub net_saved: isize,
    pub gross_pct: f64,
    pub net_pct: f64,
    pub wasted_tokens: usize,
    pub misses_count: usize,
    pub drilldowns: usize,
    pub delta_stubs: usize,
    pub stub_tokens_avoided: usize,
    pub delta_raw_followups: usize,
    pub turns_saved: usize,
    pub daily_saved: Vec<usize>, // last 7 days net tokens saved (oldest -> newest)
    pub by_cmd: BTreeMap<String, Bucket>,
    pub by_mode: BTreeMap<String, Bucket>,
    pub by_agent: BTreeMap<String, Bucket>,
    pub by_model: BTreeMap<String, Bucket>,
    pub by_lang: BTreeMap<String, Bucket>,
    pub recommendations: RecommendationReport,
    pub misses: Vec<TrimMiss>,
    pub large_passthroughs: Vec<LargePassthrough>,
    pub recent_misses: Vec<String>,
    pub recent_events: Vec<(u64, String, String, String, usize, usize)>, // ts, agent, cmd, path, raw_tok, out_tok
}

#[derive(Debug, Default, Clone)]
pub struct RecommendationReport {
    pub actions: Vec<Recommendation>,
    pub working_well: Vec<Recommendation>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recommendation {
    pub title: String,
    pub evidence: String,
    pub next_step: Option<String>,
}

#[derive(Default)]
pub struct RepeatedOperation<'a> {
    pub cmd: &'a str,
    pub path: &'a str,
    pub match_kind: &'static str,
    pub calls: usize,
    pub out_tokens: usize,
    pub explicit_raw: usize,
    pub explicit_all: usize,
    pub automatic_passthroughs: usize,
    pub suggestion: Option<&'static str>,
}

pub fn repeated_operations(events: &[Event]) -> Vec<RepeatedOperation<'_>> {
    let mut groups = BTreeMap::new();
    for e in events
        .iter()
        // A search without a fingerprint cannot be told apart from any other search
        .filter(|e| e.path != "<stdin>" && e.cmd != "pipe" && !(e.cmd == "rg" && e.fp.is_none()))
    {
        let key = (
            e.cmd.as_str(),
            e.fp.is_some(),
            e.fp.as_deref().unwrap_or(&e.path),
        );
        let group = groups.entry(key).or_insert_with(|| RepeatedOperation {
            cmd: &e.cmd,
            path: &e.path,
            match_kind: if e.fp.is_some() {
                "invocation"
            } else if e.cmd == "read" {
                "file"
            } else {
                "legacy label"
            },
            suggestion: match (e.cmd.as_str(), e.path.as_str()) {
                ("git", "git:diff") => {
                    Some("Use git diff --stat or limit the diff to relevant paths.")
                }
                ("rg", _) => Some("Limit the search path or use --block for focused matches."),
                ("read", path) if crate::read::is_agent_instruction(path) => {
                    Some("Use trm audit --context to review instruction size and overlap.")
                }
                ("read", _) => {
                    Some("Use a symbol or line range when you only need part of the file.")
                }
                _ => None,
            },
            ..RepeatedOperation::default()
        });
        group.calls += 1;
        group.out_tokens += e.out_tokens;
        match e.req_mode.as_str() {
            "raw" => group.explicit_raw += 1,
            "all" => group.explicit_all += 1,
            "auto" if e.display_mode() == "pass" => group.automatic_passthroughs += 1,
            _ => {}
        }
    }
    let mut ranked: Vec<_> = groups
        .into_values()
        .filter(|op| op.calls > 1 && op.out_tokens >= LARGE_PASSTHROUGH_MIN_TOKENS)
        .collect();
    ranked.sort_by_key(|op| std::cmp::Reverse(op.out_tokens));
    ranked
}

#[derive(Default)]
struct ReadOverlap {
    overlapping_reads: usize,
    overlapping_lines: usize,
    early_overlapping_lines: usize,
}

fn repeated_read_overlap<'a>(
    events: &'a [Event],
    early_events: &std::collections::HashSet<usize>,
) -> Vec<(&'a str, ReadOverlap)> {
    let mut seen = BTreeMap::<_, Vec<(usize, usize)>>::new();
    let mut by_path = BTreeMap::<_, ReadOverlap>::new();
    for (index, event) in events.iter().enumerate() {
        if event.cmd != "read" || event.eff_mode != "raw" || event.path == "<stdin>" {
            continue;
        }
        let Some(session) = event
            .session
            .as_deref()
            .filter(|session| !session.is_empty())
        else {
            continue;
        };
        let Some(range) = event
            .range
            .as_deref()
            .and_then(|range| LineRange::parse(range).ok())
        else {
            continue;
        };
        let Some(end) = range.end else { continue };
        let end = if event.total_lines == 0 {
            end
        } else {
            end.min(event.total_lines)
        };
        let start = range.start;
        if end < start {
            continue;
        }

        // The stored intervals are sorted and disjoint, so overlap is counted once per read.
        let intervals = seen
            .entry((event.agent.as_str(), session, event.path.as_str()))
            .or_default();
        let first = intervals.partition_point(|&(_, right)| right.saturating_add(1) < start);
        let last = intervals.partition_point(|&(left, _)| left <= end.saturating_add(1));
        let mut shared = 0usize;
        for &(left, right) in &intervals[first..last] {
            let lo = left.max(start);
            let hi = right.min(end);
            if lo <= hi {
                shared = shared.saturating_add(hi - lo + 1);
            }
        }
        let merged_start = intervals
            .get(first)
            .filter(|_| first < last)
            .map_or(start, |&(left, _)| left.min(start));
        let merged_end = if first < last {
            intervals[last - 1].1.max(end)
        } else {
            end
        };
        intervals.splice(first..last, [(merged_start, merged_end)]);
        if shared > 0 {
            let overlap = by_path.entry(event.path.as_str()).or_default();
            overlap.overlapping_reads += 1;
            overlap.overlapping_lines = overlap.overlapping_lines.saturating_add(shared);
            if early_events.contains(&index) {
                overlap.early_overlapping_lines =
                    overlap.early_overlapping_lines.saturating_add(shared);
            }
        }
    }
    let mut ranked: Vec<_> = by_path.into_iter().collect();
    ranked.sort_by_key(|(_, overlap)| std::cmp::Reverse(overlap.overlapping_lines));
    ranked
}

pub fn format_repeated_operation(
    label: &str,
    match_kind: &str,
    calls: usize,
    tokens: usize,
    modes: (usize, usize, usize),
    suggestion: Option<&str>,
) -> String {
    let (raw, all, pass) = modes;
    let hint = suggestion.map_or(String::new(), |s| format!("  {s}"));
    format!(
        "  {} tok over {calls} calls  {label} [{match_kind}; raw {raw}, all {all}, auto passthrough {pass}]{hint}",
        fmt_num(tokens)
    )
}

enum StatsLoad {
    EmptyLog,
    EmptyFiltered,
    Ready {
        events: Vec<Event>,
        snap: Box<StatsSnapshot>,
        raw_bytes: usize,
        out_bytes: usize,
    },
}

fn compute_stats(
    cutoff: Option<u64>,
    agent_filter: Option<&str>,
    model_filter: Option<&str>,
    reread_window_secs: u64,
    recommend: bool,
) -> StatsLoad {
    let raw = read_all_logs();
    if raw.trim().is_empty() {
        return StatsLoad::EmptyLog;
    }

    let now = now_secs();
    let mut earlier_maps = Vec::new();
    let mut events: Vec<Event> = raw
        .lines()
        .filter_map(parse_event)
        .filter_map(|event| {
            if cutoff.is_none_or(|cutoff| event.ts >= cutoff) {
                Some(event)
            } else {
                if recommend && event.cmd == "map" {
                    earlier_maps.push(event);
                }
                None
            }
        })
        .collect();
    enrich_models_from_sessions(&mut events);
    events.retain(|e| {
        agent_filter.is_none_or(|af| e.agent.to_lowercase() == af)
            && model_filter.is_none_or(|mf| e.model_key().to_lowercase().contains(mf))
    });
    if events.is_empty() {
        return StatsLoad::EmptyFiltered;
    }
    events.sort_by_key(|e| e.ts);

    let mut total_raw_bytes = 0usize;
    let mut total_out_bytes = 0usize;
    let mut snap = StatsSnapshot {
        earlier_maps,
        events_count: events.len(),
        ..StatsSnapshot::default()
    };

    for e in &events {
        total_raw_bytes += e.raw_bytes;
        total_out_bytes += e.out_bytes;
        snap.raw_tokens += e.raw_tokens;
        snap.out_tokens += e.out_tokens;
        let dmode = e.display_mode().to_string();
        for b in [
            snap.by_cmd.entry(e.cmd.clone()).or_default(),
            snap.by_mode.entry(dmode).or_default(),
            snap.by_agent.entry(e.agent.clone()).or_default(),
            snap.by_model.entry(e.model_key()).or_default(),
            snap.by_lang.entry(e.lang.clone()).or_default(),
        ] {
            b.reads += 1;
            b.raw_tokens += e.raw_tokens;
            b.out_tokens += e.out_tokens;
        }
        if e.eff_mode == "delta" {
            snap.delta_stubs += 1;
            snap.stub_tokens_avoided += e.raw_tokens.saturating_sub(e.out_tokens);
        }
        if e.display_mode() == "pass" && e.raw_tokens >= LARGE_PASSTHROUGH_MIN_TOKENS {
            snap.large_passthroughs.push(LargePassthrough {
                ts: e.ts,
                cmd: e.cmd.clone(),
                lang: e.lang.clone(),
                path: e.path.clone(),
                agent: e.agent.clone(),
                model_key: e.model_key(),
                total_lines: e.total_lines,
                raw_tokens: e.raw_tokens,
            });
        }
    }
    snap.large_passthroughs.sort_by(|a, b| {
        b.ts.cmp(&a.ts)
            .then_with(|| b.raw_tokens.cmp(&a.raw_tokens))
    });

    for (i, next) in events.iter().enumerate() {
        let is_read = next.cmd == "read";
        let explicit_retry = matches!(next.req_mode.as_str(), "raw" | "all");
        let is_symbol = is_read && next.eff_mode == "symbol";
        let is_followup = if is_read {
            is_symbol || (next.eff_mode == "raw" && (explicit_retry || next.range.is_some()))
        } else {
            explicit_retry && next.fp.is_some()
        };
        if !is_followup || next.path == "<stdin>" {
            continue;
        }
        let previous = events[..i]
            .iter()
            .rev()
            .take_while(|e| next.ts.saturating_sub(e.ts) <= reread_window_secs)
            .find(|e| {
                e.cmd == next.cmd
                    && e.agent == next.agent
                    && e.session == next.session
                    && if is_read {
                        e.path == next.path
                    } else {
                        e.fp == next.fp
                    }
            });
        let Some(e) = previous else { continue };
        if e.eff_mode == "delta" {
            if is_read && next.req_mode == "raw" && next.range.is_none() {
                snap.delta_raw_followups += 1;
            }
            continue;
        }
        if matches!(e.eff_mode.as_str(), "raw" | "all" | "symbol")
            || matches!(e.req_mode.as_str(), "raw" | "all")
        {
            continue;
        }

        let coverage = if is_symbol {
            // Symbol events record the full-file baseline and bytes actually returned.
            Some(next.out_bytes as f64 / next.raw_bytes.max(1) as f64)
        } else {
            range_coverage(next.range.as_deref(), e.total_lines)
        };
        let Some(coverage) = coverage else {
            continue;
        };
        let outline_followup = is_read && e.eff_mode == "outline";
        let drilldown = outline_followup && coverage < 0.85;
        if !drilldown && (is_symbol || (is_read && next.range.is_some() && coverage < 0.85)) {
            continue;
        }
        for bucket in [
            snap.by_cmd.entry(e.cmd.clone()).or_default(),
            snap.by_mode
                .entry(e.display_mode().to_string())
                .or_default(),
            snap.by_agent.entry(e.agent.clone()).or_default(),
            snap.by_model.entry(e.model_key()).or_default(),
            snap.by_lang.entry(e.lang.clone()).or_default(),
        ] {
            if drilldown {
                bucket.drilldowns += 1;
            } else {
                bucket.misses += 1;
                bucket.outline_misses += usize::from(outline_followup);
                bucket.wasted_tokens += e.out_tokens;
            }
        }
        if drilldown {
            snap.drilldowns += 1;
            continue;
        }

        let delta = next.ts.saturating_sub(e.ts);
        let followup_mode = if is_read { "raw" } else { &next.req_mode };
        snap.misses_count += 1;
        snap.wasted_tokens += e.out_tokens;
        snap.misses.push(TrimMiss {
            session: e.session.clone(),
            ts: e.ts,
            cmd: e.cmd.clone(),
            path: e.path.clone(),
            agent: e.agent.clone(),
            model_key: e.model_key(),
            first_mode: e.eff_mode.clone(),
            followup_mode: followup_mode.to_string(),
            followup_range: next.range.clone(),
            total_lines: e.total_lines,
            delta_secs: delta,
            wasted_tokens: e.out_tokens,
        });
        snap.recent_misses.push(format!(
            "{:>7} [{}] {} ({} -> {followup_mode} in {delta}s, -{} tok)",
            fmt_age(e.ts, now),
            e.agent,
            short_path(&e.path),
            e.eff_mode,
            e.out_tokens
        ));
    }

    snap.gross_saved = snap.raw_tokens as isize - snap.out_tokens as isize;
    snap.net_saved = snap.gross_saved - snap.wasted_tokens as isize;
    snap.gross_pct = pct(snap.gross_saved, snap.raw_tokens);
    snap.net_pct = pct(snap.net_saved, snap.raw_tokens);

    // Count verified `rg:block` turns saved (not followed by a `read` within window)
    for (i, e) in events.iter().enumerate() {
        if e.cmd == "rg" && e.eff_mode == "block" {
            let followed_by_read = events[i + 1..]
                .iter()
                .take_while(|n| n.ts.saturating_sub(e.ts) <= reread_window_secs)
                .any(|n| n.cmd == "read" && n.agent == e.agent && n.session == e.session);
            if !followed_by_read {
                snap.turns_saved += 1;
            }
        }
    }

    // 7-day savings sparkline buckets (oldest -> newest)
    let mut daily = vec![0usize; 7];
    for e in &events {
        let age = now.saturating_sub(e.ts);
        let days_ago = (age / 86_400) as usize;
        if days_ago < 7 {
            let saved = e.raw_tokens.saturating_sub(e.out_tokens);
            daily[6 - days_ago] += saved;
        }
    }
    snap.daily_saved = daily;

    snap.recent_misses.reverse();
    snap.recent_events = events
        .iter()
        .rev()
        .take(120)
        .map(|e| {
            let grep = e.cmd == "rg" && e.path == "grep";
            let command = if grep { "grep" } else { &e.cmd };
            let mode_label = format!("{command}:{}", e.display_mode());
            let actor = if e.model != "unknown" {
                format!("{}/{}", e.agent, e.model)
            } else {
                e.agent.clone()
            };
            (
                e.ts,
                actor,
                mode_label,
                e.location.as_deref().map_or_else(
                    || {
                        if grep {
                            "target unavailable".to_string()
                        } else {
                            short_path(&e.path)
                        }
                    },
                    |location| {
                        let mut label = String::new();
                        for ch in short_path(location).chars() {
                            if ch.is_control() {
                                label.extend(ch.escape_default());
                            } else {
                                label.push(ch);
                            }
                        }
                        if e.cmd == "rg" {
                            label
                        } else {
                            format!("{} · {label}", e.path)
                        }
                    },
                ),
                e.raw_tokens,
                e.out_tokens,
            )
        })
        .collect();

    if recommend {
        let config = crate::config::Config::load();
        snap.recommendations = collect_recommendations(
            &events,
            &snap,
            config.delta,
            config.outline_lines,
            config.outline_bytes,
        );
    }

    StatsLoad::Ready {
        events,
        snap: Box::new(snap),
        raw_bytes: total_raw_bytes,
        out_bytes: total_out_bytes,
    }
}

pub fn load_snapshot(since_secs: Option<u64>) -> StatsSnapshot {
    let cutoff = since_secs.map(|d| now_secs().saturating_sub(d));
    let window = crate::config::Config::load().reread_window_secs;
    match compute_stats(cutoff, None, None, window, true) {
        StatsLoad::Ready { snap, .. } => *snap,
        _ => StatsSnapshot::default(),
    }
}

pub fn load_report_stats(cutoff: Option<u64>) -> (StatsSnapshot, Vec<Event>) {
    let window = crate::config::Config::load().reread_window_secs;
    match compute_stats(cutoff, None, None, window, false) {
        StatsLoad::Ready { snap, events, .. } => (*snap, events),
        _ => (StatsSnapshot::default(), Vec::new()),
    }
}

pub fn run_stats(opts: &StatsOptions) -> Result<(), String> {
    let lp = primary_log_path();

    if opts.reset {
        outln!("trm stats reset ({})", reset_logs()?.display());
        return Ok(());
    }

    let (events, snap, total_raw_bytes, total_out_bytes) = match compute_stats(
        opts.since.cutoff(now_secs()),
        opts.agent_filter.as_deref(),
        opts.model_filter.as_deref(),
        opts.reread_window_secs,
        opts.recommend,
    ) {
        StatsLoad::EmptyLog => {
            if opts.json {
                outln!("{{\"events\":0,\"gross_saved_tokens\":0,\"net_saved_tokens\":0}}");
            } else {
                outln!("No telemetry recorded yet ({}).", lp.display());
                outln!("Run 'trm read <file>' to start tracking savings.");
            }
            return Ok(());
        }
        StatsLoad::EmptyFiltered => {
            if opts.json {
                outln!("{{\"events\":0,\"gross_saved_tokens\":0,\"net_saved_tokens\":0}}");
            } else {
                outln!("No events in selected window/filter.");
            }
            return Ok(());
        }
        StatsLoad::Ready {
            events,
            snap,
            raw_bytes,
            out_bytes,
        } => (events, snap, raw_bytes, out_bytes),
    };

    let now = now_secs();
    let turns = opts
        .recommend
        .then(|| crate::turn_savings::TurnSavings::collect(&events, &snap.misses));

    let overlaps = turns
        .as_ref()
        .map(|turns| repeated_read_overlap(&events, &turns.early_events));

    if opts.json {
        let turn_json = turns.as_ref().map_or_else(String::new, |summary| {
            let overlap_json = overlaps.iter().flatten().take(10).map(|(path, overlap)| {
                format!("{{\"path\":{},\"overlapping_reads\":{},\"overlapping_lines\":{},\"early_overlapping_lines\":{}}}",
                    crate::json::json_string(path), overlap.overlapping_reads,
                    overlap.overlapping_lines, overlap.early_overlapping_lines)
            }).collect::<Vec<_>>().join(",");
            format!(",\"turn_savings\":{},\"repeated_read_overlap_basis\":\"requested_ranges\",\"repeated_read_overlap\":[{overlap_json}]", summary.json())
        });
        outln!(
            "{{\"events\":{},\"raw_bytes\":{},\"out_bytes\":{},\"raw_tokens\":{},\"out_tokens\":{},\"gross_saved_tokens\":{},\"gross_saved_pct\":{:.1},\"trim_misses\":{},\"wasted_tokens\":{},\"outline_drilldowns\":{},\"delta_stubs\":{},\"stub_tokens_avoided\":{},\"delta_raw_followups\":{},\"net_saved_tokens\":{},\"net_saved_pct\":{:.1}{turn_json}}}",
            snap.events_count,
            total_raw_bytes,
            total_out_bytes,
            snap.raw_tokens,
            snap.out_tokens,
            snap.gross_saved,
            snap.gross_pct,
            snap.misses_count,
            snap.wasted_tokens,
            snap.drilldowns,
            snap.delta_stubs,
            snap.stub_tokens_avoided,
            snap.delta_raw_followups,
            snap.net_saved,
            snap.net_pct
        );
        return Ok(());
    }

    let theme = Theme::detect();
    outln!(
        "{}",
        theme.header_rule("trm stats", &format!("{} commands", snap.events_count))
    );
    outln!(
        "  {:<16} {:>9} tokens  {}",
        theme.dim("Raw input:"),
        fmt_num(snap.raw_tokens),
        theme.dim(&format!("({})", crate::style::fmt_bytes(total_raw_bytes)))
    );
    outln!(
        "  {:<16} {:>9} tokens  {}",
        theme.dim("Trimmed output:"),
        fmt_num(snap.out_tokens),
        theme.dim(&format!("({})", crate::style::fmt_bytes(total_out_bytes)))
    );
    outln!(
        "  {:<16} {:>9} tokens  {}  {}",
        theme.dim("Gross saved:"),
        fmt_signed(snap.gross_saved),
        theme.pct_color(snap.gross_pct, &format!("{:>5.1}%", snap.gross_pct)),
        theme.bar(snap.gross_pct, 12)
    );
    let waste_str = if snap.wasted_tokens > 0 {
        theme.red(&fmt_num(snap.wasted_tokens))
    } else {
        fmt_num(snap.wasted_tokens)
    };
    outln!(
        "  {:<16} {:>9} tokens  {}",
        theme.dim("Re-read waste:"),
        waste_str,
        theme.dim(&format!(
            "({} possible trim misses, {} outline drill-downs)",
            snap.misses_count, snap.drilldowns
        ))
    );
    outln!(
        "  {:<16} {:>9} tokens  {}  {}",
        theme.bold("Net saved:"),
        theme.bold(&fmt_signed(snap.net_saved)),
        theme.pct_color(snap.net_pct, &format!("{:>5.1}%", snap.net_pct)),
        theme.bar(snap.net_pct, 12)
    );

    if snap.delta_stubs > 0 {
        outln!(
            "  Delta stubs: {} ({} --raw follow-ups)",
            snap.delta_stubs,
            snap.delta_raw_followups
        );
    }

    if snap.by_cmd.len() > 1 {
        print_bucket_table(&theme, "By command", "cmd", &snap.by_cmd)?;
    }

    print_bucket_table(&theme, "By mode", "mode", &snap.by_mode)?;

    if opts.by_agent || snap.by_agent.len() > 1 {
        print_bucket_table(&theme, "By agent", "agent", &snap.by_agent)?;
    }

    let has_known_model = snap.by_model.keys().any(|k| k != "unknown");
    if opts.by_model || has_known_model {
        print_bucket_table(&theme, "By model", "provider/model", &snap.by_model)?;
    }

    if opts.by_lang {
        print_bucket_table(&theme, "By language", "lang", &snap.by_lang)?;
        for (lang, bucket) in &snap.by_lang {
            if let Some(rate) = bucket.outline_drilldown_pct() {
                outln!(
                    "  {lang} outline drill-down rate: {rate:.1}% (targeted {}, possible misses {})",
                    bucket.drilldowns,
                    bucket.outline_misses
                );
            }
        }
    }

    if opts.misses {
        outln!(
            "\nPossible trim misses (raw or full follow-up within {}s):",
            opts.reread_window_secs
        );
        if snap.misses.is_empty() {
            outln!("  None detected.");
        } else {
            for m in snap.misses.iter().rev().take(20) {
                let rng = m.followup_range.as_deref().unwrap_or("full");
                let who = if m.model_key != "unknown" {
                    format!("{} ({})", m.agent, m.model_key)
                } else {
                    m.agent.clone()
                };
                outln!(
                    "  - {:>7} [{}] {} [{} -> raw({}) after {}s, -{} tok]",
                    fmt_age(m.ts, now),
                    who,
                    short_path(&m.path),
                    m.first_mode,
                    rng,
                    m.delta_secs,
                    m.wasted_tokens
                );
            }
        }
    }

    if let Some(turns) = turns {
        let summary = crate::json::JsonParser::parse(&turns.json())?;
        crate::output::text(format_args!("\n{}", crate::turn_savings::render(&summary)))?;
        if !turns.leaks.is_empty() {
            outln!("\nTrim misses by modeled replay impact:");
            for &(index, remaining, impact) in turns.leaks.iter().take(5) {
                let miss = &snap.misses[index];
                outln!(
                    "  {}: {} modeled replay tokens ({} wasted × {} later turns)",
                    short_path(&miss.path),
                    impact,
                    miss.wasted_tokens,
                    remaining
                );
            }
        }
        if let Some(overlaps) = overlaps.filter(|rows| !rows.is_empty()) {
            outln!(
                "\nRequested-range overlap in the same session (before output limits; files may have changed):"
            );
            for (path, overlap) in overlaps.iter().take(10) {
                outln!(
                    "  {}: {} overlapping requested lines across {} reads ({} in matched early turns)",
                    short_path(path),
                    overlap.overlapping_lines,
                    overlap.overlapping_reads,
                    overlap.early_overlapping_lines
                );
            }
        }
        let repeated = repeated_operations(&events);
        if !repeated.is_empty() {
            outln!("\nRepeated operations by output tokens:");
            for op in repeated.iter().take(10) {
                outln!(
                    "{}",
                    format_repeated_operation(
                        &short_path(op.path),
                        op.match_kind,
                        op.calls,
                        op.out_tokens,
                        (op.explicit_raw, op.explicit_all, op.automatic_passthroughs),
                        op.suggestion,
                    )
                );
            }
        }
        outln!("\nRecommendations:");
        if events.len() < 10 {
            outln!(
                "  (low sample size: {} commands — collect 20+ commands for reliable tuning)",
                events.len()
            );
        }
        if snap.recommendations.actions.is_empty() {
            outln!("  All metrics look healthy — no threshold adjustments needed.");
        } else {
            for rec in &snap.recommendations.actions {
                outln!("\n{}", rec.title);
                outln!("  {}", rec.evidence);
                if let Some(next_step) = &rec.next_step {
                    outln!("  {next_step}");
                }
            }
        }
        if !snap.recommendations.working_well.is_empty() {
            outln!("\nWorking well:");
            for item in &snap.recommendations.working_well {
                outln!("  {} — {}", item.title, item.evidence);
            }
        }
    }

    Ok(())
}

pub(super) fn collect_recommendations(
    events: &[Event],
    snap: &StatsSnapshot,
    delta_enabled: bool,
    outline_threshold: usize,
    outline_bytes: usize,
) -> RecommendationReport {
    let mut report = RecommendationReport::default();
    let misses = &snap.misses;

    let mut delta_hurts = false;
    if snap.delta_stubs >= 5 {
        let rate = snap.delta_raw_followups as f64 / snap.delta_stubs as f64;
        if rate >= 0.30 {
            delta_hurts = true;
            report.actions.push(Recommendation {
                title: "Review delta read usefulness".into(),
                evidence: format!(
                    "{} of {} delta stubs were followed by --raw reprints ({:.0}%).",
                    snap.delta_raw_followups,
                    snap.delta_stubs,
                    rate * 100.0
                ),
                next_step: Some(
                    "Consider: delta = false under [read] in your active config".into(),
                ),
            });
        }
    }
    if !delta_enabled && !delta_hurts {
        let (repeats, tokens, eligible) = delta_candidates(events);
        if repeats >= 5 && tokens >= 1_500 {
            report.actions.push(Recommendation {
                title: "Try delta for repeated full reads".into(),
                evidence: format!(
                    "{repeats} of {eligible} eligible automatic full reads repeated at the same size within 15m (~{} tokens).",
                    fmt_num(tokens)
                ),
                next_step: Some("Consider: delta = true under [read] in your active config".into()),
            });
        }
    }
    let (bursts, eligible_sessions, repos) = discovery_bursts(events, &snap.earlier_maps);
    if bursts >= 3 {
        let mut repos: Vec<_> = repos.into_iter().collect();
        repos.sort_by(|(a, a_count), (b, b_count)| b_count.cmp(a_count).then_with(|| a.cmp(b)));
        let mut scope: Vec<_> = repos
            .iter()
            .take(3)
            .map(|(root, count)| {
                let name = root
                    .file_name()
                    .unwrap_or(root.as_os_str())
                    .to_string_lossy();
                let name: String = name.chars().filter(|c| !c.is_control()).collect();
                format!("{name} ({count})")
            })
            .collect();
        let other = bursts - repos.iter().take(3).map(|(_, count)| count).sum::<usize>();
        if other > 0 {
            scope.push(format!("{other} other or unidentified"));
        }
        report.actions.push(Recommendation {
            title: "Run trm map before exploring a repo".into(),
            evidence: format!(
                "{bursts} of {eligible_sessions} sessions with qualifying discovery activity had at least 4 calls across 3+ files in their first 3 recorded minutes without an earlier map covering those files. Sessions by repo: {}.",
                scope.join(", ")
            ),
            next_step: Some("Run: trm map".into()),
        });
    }

    // 1. Agent-level high miss rate
    for (agent, b) in &snap.by_agent {
        let trimmed_reads = b.reads;
        if trimmed_reads >= 5 && b.misses > 0 {
            let miss_rate = (b.misses as f64 / trimmed_reads as f64) * 100.0;
            if miss_rate >= 20.0 {
                report.actions.push(Recommendation {
                    title: format!("Review {agent} retry patterns"),
                    evidence: format!(
                        "{} of {} calls were followed by a raw retry ({miss_rate:.0}%, {} wasted tokens).",
                        b.misses,
                        trimmed_reads,
                        fmt_num(b.wasted_tokens)
                    ),
                    next_step: Some(format!("Run: trm stats --agent {agent} --misses")),
                });
            }
        }
    }

    // 2. Model-level high miss rate
    for (model, b) in &snap.by_model {
        if model == "unknown" {
            continue;
        }
        if b.reads >= 5 && b.misses > 0 {
            let miss_rate = (b.misses as f64 / b.reads as f64) * 100.0;
            if miss_rate >= 20.0 {
                report.actions.push(Recommendation {
                    title: format!("Review {model} retry patterns"),
                    evidence: format!(
                        "{} of {} calls were followed by a raw retry ({miss_rate:.0}%).",
                        b.misses, b.reads
                    ),
                    next_step: Some(
                        "Consider wider ranges or a higher outline threshold for this model."
                            .into(),
                    ),
                });
            }
        }
    }

    // 3. Outline threshold check for candidate files that raising to 260 changes
    let mut mid_outline_total = 0usize;
    let mut mid_outline_misses = 0usize;
    let candidate_min = 201usize.max(outline_threshold.saturating_add(1));
    let mut outline_miss_counts = BTreeMap::new();
    for miss in misses
        .iter()
        .filter(|m| m.cmd == "read" && m.first_mode == "outline")
    {
        *outline_miss_counts
            .entry((
                miss.ts,
                miss.session.clone(),
                miss.agent.clone(),
                miss.model_key.clone(),
                miss.path.clone(),
                miss.total_lines,
            ))
            .or_insert(0usize) += 1;
    }
    if outline_threshold < 260 {
        for event in events.iter().filter(|event| {
            event.cmd == "read"
                && event.req_mode == "auto"
                && event.eff_mode == "outline"
                && event.range.is_none()
                && (candidate_min..=260).contains(&event.total_lines)
                && !(outline_bytes != 0
                    && event.raw_bytes >= outline_bytes
                    && matches!(event.lang.as_str(), "markdown" | "json" | "yaml")
                    && !(event.lang == "markdown"
                        && crate::read::is_agent_instruction(&event.path)))
        }) {
            mid_outline_total += 1;
            let key = (
                event.ts,
                event.session.clone(),
                event.agent.clone(),
                event.model_key(),
                event.path.clone(),
                event.total_lines,
            );
            let matched = outline_miss_counts.entry(key).or_insert(0usize);
            if *matched > 0 {
                *matched -= 1;
                mid_outline_misses += 1;
            }
        }
    }
    if mid_outline_total >= 4 && (mid_outline_misses as f64 / mid_outline_total as f64) >= 0.25 {
        report.actions.push(Recommendation {
            title: format!("Review the outline threshold for {candidate_min}–260 line files"),
            evidence: format!(
                "{mid_outline_misses} of {mid_outline_total} outlined reads in this range were followed by a raw retry."
            ),
            next_step: Some("Consider: outline_lines = 260".into()),
        });
    }

    // 4. Low-yield minimal mode per language
    let mut min_by_lang: BTreeMap<&str, (usize, usize, usize)> = BTreeMap::new();
    for e in events {
        if e.cmd == "read" && e.eff_mode == "minimal" {
            let entry = min_by_lang.entry(e.lang.as_str()).or_default();
            entry.0 += 1;
            entry.1 += e.raw_tokens;
            entry.2 += e.out_tokens;
        }
    }
    for (lang, (cnt, rtok, otok)) in min_by_lang {
        if cnt >= 5 && rtok > 0 {
            let saved_pct = ((rtok as f64 - otok as f64) / rtok as f64) * 100.0;
            if saved_pct < 5.0 {
                report.actions.push(Recommendation {
                    title: format!("Review minimal mode for {lang} files"),
                    evidence: format!(
                        "Minimal mode saved only {saved_pct:.1}% across {cnt} reads."
                    ),
                    next_step: Some("Try outline or raw mode for these files.".into()),
                });
            }
        }
    }

    // 5. `trm rg` cap pressure (--all / --raw escalations)
    let rg_total = events.iter().filter(|e| e.cmd == "rg").count();
    let rg_misses = misses
        .iter()
        .filter(|m| m.first_mode == "grouped" || m.first_mode == "files")
        .count();
    if rg_total >= 5 && (rg_misses as f64 / rg_total as f64) >= 0.15 {
        let rate = (rg_misses as f64 / rg_total as f64) * 100.0;
        report.actions.push(Recommendation {
            title: "Review rg search limits".into(),
            evidence: format!(
                "{rg_misses} of {rg_total} searches needed --all or --raw ({rate:.0}%)."
            ),
            next_step: Some("Consider raising --per-file (6) or --max (50).".into()),
        });
    }

    // 6. Per-language high miss rate tuning
    let mut lang_reads: BTreeMap<&str, usize> = BTreeMap::new();
    let mut path_lang: BTreeMap<&str, &str> = BTreeMap::new();
    for e in events {
        if e.cmd == "read" {
            path_lang.insert(e.path.as_str(), e.lang.as_str());
            if e.eff_mode != "raw" && e.eff_mode != "pass" && e.eff_mode != "slice" {
                *lang_reads.entry(e.lang.as_str()).or_insert(0) += 1;
            }
        }
    }
    let mut lang_misses: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for m in misses {
        if m.cmd == "read"
            && let Some(&lang) = path_lang.get(m.path.as_str())
        {
            let entry = lang_misses.entry(lang).or_default();
            entry.0 += 1;
            entry.1 += m.wasted_tokens;
        }
    }
    for (lang, reads) in lang_reads {
        if reads >= 5
            && let Some(&(mcnt, wasted)) = lang_misses.get(lang)
            && mcnt > 0
        {
            let rate = (mcnt as f64 / reads as f64) * 100.0;
            if rate >= 20.0 {
                report.actions.push(Recommendation {
                    title: format!("Inspect {lang} trim misses"),
                    evidence: format!(
                        "{mcnt} of {reads} trimmed {lang} reads were followed by a raw retry ({rate:.0}%, {} wasted tokens).",
                        fmt_num(wasted)
                    ),
                    next_step: Some("Run: trm stats --by-lang --misses".into()),
                });
            }
        }
    }

    // 8. `rg --block` effectiveness check
    let rg_block_total = events
        .iter()
        .filter(|e| e.cmd == "rg" && e.eff_mode == "block")
        .count();
    let rg_block_misses = misses
        .iter()
        .filter(|m| m.cmd == "rg" && m.first_mode == "block")
        .count();
    if rg_block_total >= 5 {
        let block_rate = (rg_block_misses as f64 / rg_block_total as f64) * 100.0;
        if block_rate >= 25.0 {
            report.actions.push(Recommendation {
                title: "Review rg --block context".into(),
                evidence: format!(
                    "{rg_block_misses} of {rg_block_total} block expansions were followed by raw retries ({block_rate:.0}%)."
                ),
                next_step: Some("Try --no-block or add -C context.".into()),
            });
        } else if block_rate < 10.0 {
            report.working_well.push(Recommendation {
                title: "rg --block".into(),
                evidence: format!(
                    "{rg_block_total} expansions, {rg_block_misses} follow-ups ({block_rate:.0}%)."
                ),
                next_step: None,
            });
        }
    }

    report
}

// Stats supplies events in timestamp order.
fn delta_candidates(events: &[Event]) -> (usize, usize, usize) {
    let mut previous = BTreeMap::new();
    let mut repeats = 0;
    let mut tokens = 0;
    let mut eligible = 0;
    for e in events {
        let Some(session) = e.session.as_deref().filter(|s| !s.is_empty()) else {
            continue;
        };
        if e.cmd != "read"
            || e.eff_mode != "raw"
            || !matches!(e.req_mode.as_str(), "auto" | "raw")
            || e.range.is_some()
            || e.path.is_empty()
            || matches!(e.path.as_str(), "-" | "<stdin>")
            || crate::read::is_agent_instruction(&e.path)
        {
            continue;
        }
        let key = (e.agent.as_str(), session, e.path.as_str());
        // Matching byte counts conservatively excludes reads that appear truncated.
        if e.raw_bytes != e.out_bytes {
            previous.remove(&key);
            continue;
        }
        let prior = previous.insert(key, e);
        if e.req_mode == "auto" {
            eligible += 1;
            if prior.is_some_and(|prior| {
                e.raw_bytes == prior.raw_bytes
                    && e.ts.saturating_sub(prior.ts) <= crate::read_delta::TTL_SECS
            }) {
                repeats += 1;
                tokens += e.raw_tokens;
            }
        }
    }
    (repeats, tokens, eligible)
}

fn discovery_bursts(
    events: &[Event],
    earlier_maps: &[Event],
) -> (usize, usize, BTreeMap<PathBuf, usize>) {
    let mut prior_roots = BTreeMap::<_, BTreeSet<_>>::new();
    for map in earlier_maps {
        if let Some(session) = map.session.as_deref()
            && Path::new(&map.path).is_absolute()
        {
            prior_roots
                .entry((map.agent.as_str(), session))
                .or_default()
                .insert(map.path.as_str());
        }
    }
    let mut sessions = BTreeMap::new();
    for e in events {
        let Some(session) = e.session.as_deref().filter(|s| !s.is_empty()) else {
            continue;
        };
        let key = (e.agent.as_str(), session);
        let (start, calls, files, early_map_roots) = sessions.entry(key).or_insert_with(|| {
            (
                e.ts,
                0,
                BTreeSet::new(),
                prior_roots.remove(&key).unwrap_or_default(),
            )
        });
        if e.ts.saturating_sub(*start) > 180 {
            continue;
        }
        match e.cmd.as_str() {
            "map" if *calls == 0 && Path::new(&e.path).is_absolute() => {
                early_map_roots.insert(e.path.as_str());
            }
            "fs" | "rg" => *calls += 1,
            "read"
                if !e.path.is_empty()
                    && !matches!(e.path.as_str(), "-" | "<stdin>")
                    && !crate::read::is_agent_instruction(&e.path) =>
            {
                *calls += 1;
                files.insert(e.path.as_str());
            }
            _ => {}
        }
    }
    let candidates: Vec<_> = sessions
        .values()
        .filter(|(_, calls, files, _)| *calls >= 4 && files.len() >= 3)
        .collect();
    let eligible = candidates.len();
    let bursts = candidates.into_iter().filter(|(_, _, files, roots)| {
        !roots
            .iter()
            .any(|root| files.iter().all(|file| Path::new(file).starts_with(root)))
    });
    let mut count = 0;
    let mut repos = BTreeMap::new();
    let mut roots_by_dir = BTreeMap::new();
    for (_, _, files, _) in bursts {
        count += 1;
        let mut roots = files.iter().map(|file| {
            let dir = Path::new(file).parent().filter(|dir| dir.is_absolute())?;
            // shortcut: infer from local Git checkouts until telemetry records repo identity.
            roots_by_dir
                .entry(dir)
                .or_insert_with(|| dir.ancestors().find(|dir| dir.join(".git").exists()))
                .as_ref()
                .copied()
        });
        if let Some(Some(root)) = roots.next()
            && roots.all(|other| other == Some(root))
        {
            *repos.entry(root.to_path_buf()).or_default() += 1;
        }
    }
    (count, eligible, repos)
}

fn enrich_models_from_sessions(events: &mut [Event]) {
    let home_path = crate::config::Config::home_dir();
    let mut cache: BTreeMap<(String, String), SessionModelTimeline> = BTreeMap::new();

    for e in events.iter_mut() {
        if e.model != "unknown" {
            continue;
        }
        let Some(ref sid) = e.session else {
            continue;
        };
        let key = (e.agent.clone(), sid.clone());
        let timeline = cache
            .entry(key)
            .or_insert_with(|| resolve_session_model_timeline(&home_path, &e.agent, sid));
        if let Some((prov, model)) = pick_model_at_ts(timeline, e.ts) {
            e.provider = prov.clone();
            e.model = model.clone();
        }
    }
}

fn pick_model_at_ts(timeline: &[(u64, String, String)], ts: u64) -> Option<(&String, &String)> {
    if timeline.is_empty() {
        return None;
    }
    // Latest model transition whose timestamp is <= event.ts (fallback to earliest if ts precedes all)
    let mut chosen = &timeline[0];
    for entry in timeline {
        if entry.0 <= ts {
            chosen = entry;
        } else {
            break;
        }
    }
    Some((&chosen.1, &chosen.2))
}

fn resolve_session_model_timeline(
    home: &std::path::Path,
    agent: &str,
    session_id: &str,
) -> Vec<(u64, String, String)> {
    let candidate: Option<PathBuf> = match agent {
        "agy" | "antigravity" => {
            let p = home
                .join(".gemini")
                .join("antigravity-cli")
                .join("brain")
                .join(session_id)
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            p.exists().then_some(p)
        }
        "copilot" => {
            let p = home
                .join(".copilot")
                .join("session-state")
                .join(session_id)
                .join("events.jsonl");
            p.exists().then_some(p)
        }
        "codex" => find_file_containing(&home.join(".codex").join("sessions"), session_id),
        "claude" => find_file_containing(&home.join(".claude").join("projects"), session_id),
        "pi" => find_file_containing(&home.join(".pi").join("agent").join("sessions"), session_id),
        _ => None,
    };

    match candidate {
        Some(path) => extract_model_timeline(&path),
        None => Vec::new(),
    }
}

fn find_file_containing(dir: &std::path::Path, needle: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_file_containing(&p, needle) {
                return Some(found);
            }
        } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl")
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.contains(needle))
        {
            return Some(p);
        }
    }
    None
}

fn extract_model_timeline(path: &std::path::Path) -> Vec<(u64, String, String)> {
    use std::io::{BufRead, BufReader};
    let Ok(file) = fs::File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);

    let mut timeline: Vec<(u64, String, String)> = Vec::new();
    let mut current_ts: u64 = 0;
    let mut current_provider: Option<String> = None;

    for line in reader.lines().map_while(Result::ok) {
        if let Some(ts_str) = find_json_str_value(&line, "\"timestamp\"")
            .or_else(|| find_json_str_value(&line, "\"created_at\""))
            && let Some(secs) = crate::audit::parse_iso8601_utc(&ts_str)
        {
            current_ts = secs;
        }
        if let Some(p) = find_json_str_value(&line, "\"model_provider_id\"")
            && !p.is_empty()
        {
            current_provider = Some(p.to_lowercase());
        }
        if let Some(m) = find_json_str_value(&line, "\"model\"")
            && !m.is_empty()
            && m != "unknown"
        {
            let (prov, model) = if let Some((p, rest)) = m.split_once('/') {
                (
                    current_provider.clone().unwrap_or_else(|| p.to_lowercase()),
                    rest.to_string(),
                )
            } else {
                let prov = current_provider
                    .clone()
                    .unwrap_or_else(|| infer_provider(&m));
                (prov, m)
            };
            let changed = timeline
                .last()
                .is_none_or(|(_, lp, lm)| *lp != prov || *lm != model);
            if changed {
                timeline.push((current_ts, prov, model));
            }
        }
    }

    timeline
}

fn find_json_str_value(line: &str, key_quoted: &str) -> Option<String> {
    let idx = line.find(key_quoted)?;
    let bytes = line.as_bytes();
    let mut i = idx + key_quoted.len();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if bytes.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let (val, _) = crate::json::JsonParser::parse_string_at(line, i)?;
    Some(val)
}

fn print_bucket_table(
    theme: &Theme,
    title: &str,
    col_name: &str,
    map: &BTreeMap<String, Bucket>,
) -> Result<(), String> {
    outln!("\n{}", theme.bold(&format!("{title}:")));
    let mut rows_sorted: Vec<(&String, &Bucket)> = map.iter().collect();
    rows_sorted.sort_by_key(|a| std::cmp::Reverse(a.1.raw_tokens));

    let headers: &[(&str, bool)] = &[
        (col_name, false),
        ("calls", true),
        ("raw_tok", true),
        ("out_tok", true),
        ("misses", true),
        ("drill", true),
        ("net%", false),
    ];

    let mut table_rows: Vec<Vec<Cell>> = Vec::with_capacity(rows_sorted.len());
    for (k, b) in rows_sorted {
        let net = (b.raw_tokens as isize - b.out_tokens as isize) - b.wasted_tokens as isize;
        let p = pct(net, b.raw_tokens);
        let p_plain = format!("{p:>5.1}%");
        let miss_plain = b.misses.to_string();
        let miss_cell = if b.misses > 0 {
            Cell::styled(theme.red(&miss_plain), miss_plain.len(), true)
        } else {
            Cell::right(miss_plain)
        };
        let net_rendered = format!("{} {}", theme.pct_color(p, &p_plain), theme.bar(p, 8));
        // Visible width: `p_plain` (6 chars) + 1 space + 8 bar chars = 15
        let net_cell = Cell::styled(net_rendered, p_plain.chars().count() + 9, false);

        table_rows.push(vec![
            Cell::left(k.clone()),
            Cell::right(b.reads.to_string()),
            Cell::right(style::fmt_compact(b.raw_tokens)),
            Cell::right(style::fmt_compact(b.out_tokens)),
            miss_cell,
            Cell::right(b.drilldowns.to_string()),
            net_cell,
        ]);
    }

    for line in style::render_table(theme, headers, &table_rows) {
        outln!("{line}");
    }
    Ok(())
}

pub(super) fn range_coverage(range: Option<&str>, total_lines: usize) -> Option<f64> {
    if total_lines == 0 {
        return None;
    }
    let Some(r_str) = range else {
        return Some(1.0);
    };
    let r = LineRange::parse(r_str).ok()?;
    let end = r.end.unwrap_or(total_lines).min(total_lines);
    let span = end.saturating_sub(r.start) + 1;
    Some(span as f64 / total_lines as f64)
}

fn pct(saved: isize, total: usize) -> f64 {
    if total == 0 {
        0.0
    } else {
        (saved as f64 / total as f64) * 100.0
    }
}

fn short_path(p: &str) -> String {
    env::var("HOME")
        .ok()
        .and_then(|home| home_relative(p, &home))
        .unwrap_or_else(|| p.to_string())
}

fn home_relative(path: &str, home: &str) -> Option<String> {
    if home.is_empty() {
        return None;
    }
    let home = home.trim_end_matches('/');
    let rest = path.strip_prefix(home)?;
    (rest.is_empty() || rest.starts_with('/')).then(|| format!("~{rest}"))
}

#[test]
fn shortens_only_paths_inside_home() {
    assert_eq!(
        home_relative("/Users/alex", "/Users/alex").as_deref(),
        Some("~")
    );
    assert_eq!(
        home_relative("/Users/alex/project", "/Users/alex/").as_deref(),
        Some("~/project")
    );
    assert_eq!(
        home_relative("/Users/alex-work/project", "/Users/alex"),
        None
    );
}

pub(crate) fn fmt_age(ts: u64, now: u64) -> String {
    let diff = now.saturating_sub(ts);
    if diff < 60 {
        format!("{diff}s ago")
    } else if diff < 3_600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3_600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

fn fmt_num(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

fn fmt_signed(n: isize) -> String {
    if n < 0 {
        format!("-{}", fmt_num(n.unsigned_abs()))
    } else {
        fmt_num(n as usize)
    }
}
