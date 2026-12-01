use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::cli::{LineRange, StatsOptions};
use crate::config::Config;
use crate::style::{self, Cell, Theme};

#[derive(Debug, Clone)]
pub struct Event {
    pub ts: u64,
    pub cmd: String,
    pub agent: String,
    pub session: Option<String>,
    pub provider: String,
    pub model: String,
    pub path: String,
    pub fp: Option<String>,
    pub lang: String,
    pub req_mode: String,
    pub eff_mode: String,
    pub range: Option<String>,
    pub total_lines: usize,
    pub raw_bytes: usize,
    pub out_bytes: usize,
    pub raw_tokens: usize,
    pub out_tokens: usize,
    pub map_output_tokens: Option<usize>,
}

impl Event {
    fn model_key(&self) -> String {
        if self.provider == "unknown" && self.model == "unknown" {
            "unknown".to_string()
        } else if self.provider == "unknown" {
            self.model.clone()
        } else if self.model == "unknown" {
            format!("{}/unknown", self.provider)
        } else {
            format!("{}/{}", self.provider, self.model)
        }
    }

    /// Distinguishes explicit `--raw` from ranged slices (`slice`) and auto
    /// small/never-expand passthroughs (`pass`) for display and `by_mode` rollups.
    pub fn display_mode(&self) -> &str {
        if self.eff_mode == "raw" {
            if self.range.is_some() {
                "slice"
            } else if self.req_mode == "raw" {
                "raw"
            } else {
                "pass"
            }
        } else {
            &self.eff_mode
        }
    }
}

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
    earlier_maps: Vec<Event>,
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

/// Index of logged `trm` executions keyed by `(session_id, cmd)` -> sorted `(ts, identity)`
/// entries: the search fingerprint for `rg`, otherwise the logged path.
/// Used by `audit` to recognize pre-hook raw commands that `trm hook` rewrote at runtime.
pub(crate) fn load_session_cmd_timestamps(
    cutoff: Option<u64>,
) -> std::collections::HashMap<(String, String), Vec<(u64, String)>> {
    flush_fallback_into_primary();
    maintain_logs();
    let fallback_lock = telemetry_lock(true);
    let include_fallback = fallback_lock.is_some();
    // Archived logs can be read without the fallback lock. Exclude live
    // fallback files in that case so a concurrent migration cannot double-count.
    let _lock = fallback_lock.or_else(|| primary_telemetry_lock(true));
    let mut index: std::collections::HashMap<(String, String), Vec<(u64, String)>> =
        std::collections::HashMap::new();
    let mut raw = String::new();
    let lp = primary_log_path();
    if let Some(s) = read_log(&lp) {
        raw.push_str(&s);
    }
    for path in migrated_log_paths() {
        if let Some(s) = read_log(&path) {
            raw.push_str(&s);
        }
    }
    if include_fallback {
        for path in [fallback_log_path(), legacy_fallback_log_path()]
            .into_iter()
            .flatten()
            .chain(claimed_fallback_paths())
        {
            if let Some(s) = read_log(&path) {
                raw.push_str(&s);
            }
        }
    }
    for ev in raw
        .lines()
        .filter_map(parse_event)
        .filter(|e| cutoff.is_none_or(|c| e.ts >= c))
    {
        // A search is identified by its fingerprint; without one it matches no call
        let identity = if ev.cmd == "rg" { ev.fp } else { Some(ev.path) };
        if let (Some(sid), Some(identity)) = (ev.session, identity) {
            index
                .entry((sid, ev.cmd))
                .or_default()
                .push((ev.ts, identity));
        }
    }
    for v in index.values_mut() {
        v.sort_by_key(|(ts, _)| *ts);
    }
    index
}

fn compute_stats(
    cutoff: Option<u64>,
    agent_filter: Option<&str>,
    model_filter: Option<&str>,
    reread_window_secs: u64,
    recommend: bool,
) -> StatsLoad {
    flush_fallback_into_primary();
    maintain_logs();
    let fallback_lock = telemetry_lock(true);
    let include_fallback = fallback_lock.is_some();
    // Archived logs can be read without the fallback lock. Exclude live
    // fallback files in that case so a concurrent migration cannot double-count.
    let _lock = fallback_lock.or_else(|| primary_telemetry_lock(true));
    let lp = primary_log_path();
    let fb = fallback_log_path();
    let mut raw = String::new();
    if let Some(s) = read_log(&lp) {
        raw.push_str(&s);
    }
    for path in migrated_log_paths() {
        if let Some(s) = read_log(&path) {
            raw.push_str(&s);
        }
    }
    if include_fallback {
        for path in [fb, legacy_fallback_log_path()]
            .into_iter()
            .flatten()
            .chain(claimed_fallback_paths())
        {
            if let Some(s) = read_log(&path) {
                raw.push_str(&s);
            }
        }
    }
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
            let mode_label = format!("{}:{}", e.cmd, e.display_mode());
            let actor = if e.model != "unknown" {
                format!("{}/{}", e.agent, e.model)
            } else {
                e.agent.clone()
            };
            (
                e.ts,
                actor,
                mode_label,
                short_path(&e.path),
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

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub(crate) fn detect_agent() -> String {
    if let Some(a) = non_empty_env("TRM_AGENT") {
        let lower = a.to_lowercase();
        return if lower == "antigravity" {
            "agy".into()
        } else {
            lower
        };
    }
    if non_empty_env("ANTIGRAVITY_AGENT").is_some()
        || non_empty_env("ANTIGRAVITY_CONVERSATION_ID").is_some()
    {
        return "agy".into();
    }
    if non_empty_env("CODEX_THREAD_ID").is_some()
        || non_empty_env("CODEX_SANDBOX").is_some()
        || non_empty_env("CODEX_CI").is_some()
        || non_empty_env("CODEX_CLI").is_some()
    {
        return "codex".into();
    }
    if non_empty_env("CLAUDECODE").is_some() || non_empty_env("CLAUDE_CODE_ENTRYPOINT").is_some() {
        return "claude".into();
    }
    if non_empty_env("COPILOT_CLI").is_some()
        || non_empty_env("GITHUB_COPILOT_CLI").is_some()
        || non_empty_env("COPILOT_SESSION_ID").is_some()
    {
        return "copilot".into();
    }
    if non_empty_env("PI_CODING_AGENT").is_some()
        || non_empty_env("PI_SESSION_ID").is_some()
        || non_empty_env("PI_AGENT_DIR").is_some()
    {
        return "pi".into();
    }
    if non_empty_env("CURSOR_AGENT").is_some() || non_empty_env("CURSOR_TRACE_ID").is_some() {
        return "cursor".into();
    }
    if non_empty_env("OPENCODE_SESSION_ID").is_some() {
        return "opencode".into();
    }
    if non_empty_env("AIDER_MODEL").is_some() {
        return "aider".into();
    }
    if let Some(tp) = non_empty_env("TERM_PROGRAM") {
        return tp.to_lowercase();
    }
    "shell".into()
}

pub(crate) fn detect_session() -> Option<String> {
    non_empty_env("TRM_SESSION")
        .or_else(|| non_empty_env("ANTIGRAVITY_CONVERSATION_ID"))
        .or_else(|| non_empty_env("CODEX_THREAD_ID"))
        .or_else(|| non_empty_env("CLAUDE_SESSION_ID"))
        .or_else(|| non_empty_env("CLAUDE_CODE_SESSION_ID"))
        .or_else(|| non_empty_env("COPILOT_SESSION_ID"))
        .or_else(|| non_empty_env("PI_SESSION_ID"))
        .or_else(|| non_empty_env("OPENCODE_SESSION_ID"))
}

fn detect_provider_and_model() -> (String, String) {
    let explicit_provider = non_empty_env("TRM_PROVIDER").map(|s| s.to_lowercase());
    if let Some(m) = non_empty_env("TRM_MODEL") {
        if let Some((p, rest)) = m.split_once('/') {
            return (
                explicit_provider.unwrap_or_else(|| p.to_lowercase()),
                rest.to_string(),
            );
        }
        let prov = explicit_provider.unwrap_or_else(|| infer_provider(&m));
        return (prov, m);
    }

    let candidates: &[(&str, &str)] = &[
        ("CODEX_MODEL", "openai"),
        ("OPENAI_MODEL", "openai"),
        ("ANTHROPIC_MODEL", "anthropic"),
        ("CLAUDE_MODEL", "anthropic"),
        ("GEMINI_MODEL", "google"),
        ("GOOGLE_MODEL", "google"),
        ("AIDER_MODEL", "unknown"),
        ("OLLAMA_MODEL", "ollama"),
    ];
    for &(var, default_prov) in candidates {
        if let Some(m) = non_empty_env(var) {
            if let Some((p, rest)) = m.split_once('/') {
                return (
                    explicit_provider.unwrap_or_else(|| p.to_lowercase()),
                    rest.to_string(),
                );
            }
            let prov = explicit_provider.unwrap_or_else(|| {
                if default_prov == "unknown" {
                    infer_provider(&m)
                } else {
                    default_prov.to_string()
                }
            });
            return (prov, m);
        }
    }

    (
        explicit_provider.unwrap_or_else(|| "unknown".into()),
        "unknown".into(),
    )
}

fn infer_provider(model: &str) -> String {
    let low = model.to_lowercase();
    if low.contains("claude")
        || low.contains("sonnet")
        || low.contains("opus")
        || low.contains("haiku")
    {
        "anthropic".into()
    } else if low.starts_with("gpt")
        || low.starts_with("o1")
        || low.starts_with("o3")
        || low.starts_with("o4")
        || low.contains("codex")
    {
        "openai".into()
    } else if low.contains("gemini") {
        "google".into()
    } else if low.contains("kimi") {
        "moonshot".into()
    } else if low.contains("deepseek") {
        "deepseek".into()
    } else if low.contains("qwen") {
        "qwen".into()
    } else {
        "unknown".into()
    }
}

fn primary_log_path() -> PathBuf {
    if let Ok(p) = env::var("TRM_LOG_PATH") {
        return PathBuf::from(p);
    }
    Config::home_dir()
        .join(".local")
        .join("share")
        .join("trm")
        .join("events.jsonl")
}

fn fallback_log_path() -> Option<PathBuf> {
    if env::var("TRM_LOG_PATH").is_ok() {
        return None;
    }
    Some(PathBuf::from(format!("/tmp/trm-telemetry-{}", effective_uid())).join("events.jsonl"))
}

fn legacy_fallback_log_path() -> Option<PathBuf> {
    if env::var("TRM_LOG_PATH").is_ok() {
        return None;
    }
    let user = env::var("USER").unwrap_or_else(|_| "default".into());
    Some(PathBuf::from(format!("/tmp/trm-events-{user}.jsonl")))
}

fn claimed_fallback_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let Some(fallback) = fallback_log_path() else {
        return paths;
    };
    if let Some(parent) = fallback.parent()
        && let Ok(entries) = fs::read_dir(parent)
    {
        paths.extend(entries.flatten().map(|entry| entry.path()).filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with("events.jsonl.")
                    && name.to_string_lossy().ends_with(".flushing")
            })
        }));
    }
    if let Some(legacy) = legacy_fallback_log_path()
        && let Some(parent) = legacy.parent()
        && let Ok(entries) = fs::read_dir(parent)
    {
        let prefix = format!(
            "{}.",
            legacy.file_name().unwrap_or_default().to_string_lossy()
        );
        paths.extend(entries.flatten().map(|entry| entry.path()).filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with(&prefix)
                    && name.to_string_lossy().ends_with(".flushing")
            })
        }));
    }
    paths
}

fn migrated_log_paths() -> Vec<PathBuf> {
    migrated_log_paths_for(
        primary_log_path().parent(),
        env::var("TRM_LOG_PATH").is_err(),
    )
}

fn migrated_log_paths_for(dir: Option<&Path>, enabled: bool) -> Vec<PathBuf> {
    if !enabled {
        return Vec::new();
    }
    dir.map_or_else(Vec::new, migrated_log_paths_in)
}

fn migrated_log_paths_in(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().is_some_and(|name| {
                name.to_string_lossy().starts_with("events.migrated-")
                    && name.to_string_lossy().ends_with(".jsonl")
            })
        })
        .collect()
}

#[cfg(unix)]
pub(crate) fn effective_uid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: geteuid has no preconditions and does not access memory.
    unsafe { geteuid() }
}

#[cfg(not(unix))]
fn effective_uid() -> u32 {
    0
}

fn prepare_log_path(path: &Path) -> bool {
    if env::var("TRM_LOG_PATH").is_err()
        && path == primary_log_path()
        && let Some(default_dir) = path.parent()
    {
        return prepare_private_dir(default_dir);
    }
    if fallback_log_path().as_deref() == Some(path) {
        return path.parent().is_some_and(prepare_private_dir);
    }
    if env::var("TRM_LOG_PATH").is_ok()
        && let Some(parent) = path.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return false;
    }
    true
}

fn prepare_private_dir(path: &Path) -> bool {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    if builder.create(path).is_err() && !path.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let Ok(meta) = fs::symlink_metadata(path) else {
            return false;
        };
        if !meta.is_dir() || meta.uid() != effective_uid() {
            return false;
        }
        if meta.mode() & 0o777 != 0o700
            && fs::set_permissions(path, fs::Permissions::from_mode(0o700)).is_err()
        {
            return false;
        }
    }
    true
}

fn open_log(path: &Path) -> Option<File> {
    if !prepare_log_path(path) {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(if cfg!(target_os = "macos") {
                0x100
            } else {
                0x20000
            });
    }
    let file = options.open(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.uid() != effective_uid() {
            return None;
        }
        if meta.mode() & 0o777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .ok()?;
        }
    }
    Some(file)
}

fn open_log_readonly(path: &Path) -> Option<File> {
    if !prepare_log_path(path)
        || !fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
    {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(if cfg!(target_os = "macos") {
            0x100 | 0x4
        } else {
            0x20000 | 0x800
        });
    }
    let file = options.open(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.uid() != effective_uid() {
            return None;
        }
        if meta.mode() & 0o777 != 0o600 {
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .ok()?;
        }
    }
    Some(file)
}

fn read_log(path: &Path) -> Option<String> {
    let mut file = open_log_readonly(path)?;
    let mut content = String::new();
    file.read_to_string(&mut content).ok()?;
    Some(content)
}

#[cfg(unix)]
fn owned_regular_file(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.file_type().is_file() && meta.uid() == effective_uid())
}

#[cfg(test)]
fn claim_legacy_fallback(path: &Path, claimed: &Path) -> bool {
    if !owned_regular_file(path) || fs::rename(path, claimed).is_err() {
        return false;
    }
    owned_regular_file(claimed)
}

#[cfg(not(unix))]
fn owned_regular_file(path: &Path) -> bool {
    path.is_file()
}

fn append_line(path: &Path, line: &str) -> bool {
    let lock = if path == primary_log_path() {
        telemetry_lock(false).or_else(|| primary_telemetry_lock(false))
    } else {
        telemetry_lock(false)
    };
    let Some(_lock) = lock else {
        return false;
    };
    // Keep the JSON and its delimiter together even when writers use different locks.
    let mut record = String::with_capacity(line.len() + 1);
    record.push_str(line);
    record.push('\n');
    let Some(mut file) = open_log(path) else {
        return false;
    };
    if file.write_all(record.as_bytes()).is_err() {
        return false;
    }
    let oversized = file
        .metadata()
        .is_ok_and(|meta| meta.len() > MAX_LOG_BYTES as u64);
    drop(_lock);
    if oversized {
        maintain_logs();
    }
    true
}

fn move_fallback(fallback: &Path, dir: &Path) -> bool {
    if !owned_regular_file(fallback) {
        return false;
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let migrated = dir.join(format!(
        "events.migrated-{}-{nonce}.jsonl",
        std::process::id()
    ));
    if fs::rename(fallback, &migrated).is_err() {
        return false;
    }
    if !owned_regular_file(&migrated) {
        let _ = fs::rename(&migrated, fallback);
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if fs::set_permissions(&migrated, fs::Permissions::from_mode(0o600)).is_err() {
            let _ = fs::rename(&migrated, fallback);
            return false;
        }
    }
    true
}

struct TelemetryLock(File);

impl Drop for TelemetryLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            flock(self.0.as_raw_fd(), 8);
        }
    }
}

#[cfg(unix)]
use std::os::fd::AsRawFd;

#[cfg(unix)]
unsafe extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

fn telemetry_lock(shared: bool) -> Option<TelemetryLock> {
    let primary = primary_log_path();
    let Some(fallback) = fallback_log_path() else {
        return primary_telemetry_lock_for(&primary, env::var("TRM_LOG_PATH").is_err(), shared);
    };
    let dir = fallback.parent()?;
    if !prepare_private_dir(dir) {
        return None;
    }
    lock_file(dir.join(".telemetry.lock"), shared)
}

fn primary_telemetry_lock(shared: bool) -> Option<TelemetryLock> {
    let primary = primary_log_path();
    primary_telemetry_lock_for(&primary, env::var("TRM_LOG_PATH").is_err(), shared)
}

fn primary_telemetry_lock_for(
    primary: &Path,
    private_default_dir: bool,
    shared: bool,
) -> Option<TelemetryLock> {
    let parent = primary.parent()?;
    let ready = if private_default_dir {
        prepare_private_dir(parent)
    } else {
        fs::create_dir_all(parent).is_ok()
    };
    if !ready {
        return None;
    }
    lock_file(parent.join(".events.lock"), shared)
}

fn lock_file(path: PathBuf, shared: bool) -> Option<TelemetryLock> {
    let file = if shared {
        open_log_readonly(&path).or_else(|| open_log(&path))?
    } else {
        open_log(&path)?
    };
    #[cfg(unix)]
    {
        if unsafe { flock(file.as_raw_fd(), if shared { 1 } else { 2 }) } != 0 {
            return None;
        }
    }
    Some(TelemetryLock(file))
}

/// Move fallback logs into separate permanent files. Readers use the same lock,
/// so each event is visible in exactly one location throughout the move.
fn flush_fallback_into_primary() {
    let Some(_) = fallback_log_path() else {
        return;
    };
    let primary = primary_log_path();
    let Some(_lock) = telemetry_lock(false) else {
        return;
    };
    if !prepare_log_path(&primary) {
        return;
    }
    let Some(dir) = primary.parent() else { return };
    for fallback in [fallback_log_path(), legacy_fallback_log_path()] {
        let Some(fallback) = fallback else { continue };
        // Legacy paths are verified before and after the rename; EXDEV leaves source intact.
        move_fallback(&fallback, dir);
    }
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Empirical bytes-per-token factor scaled by 10 for integer fixed-point math.
pub fn bytes_per_token_x10(lang: &str) -> usize {
    match lang {
        "json" => 32,
        "yaml" | "toml" | "sql" => 35,
        "git" | "search" | "fs" | "cargo" | "swiftc" => 37,
        "swift" | "rust" | "ts" | "js" | "go" | "c-like" | "python" | "shell" => 38,
        "markdown" | "text" => 42,
        _ => 40,
    }
}

pub fn estimate_tokens_for_lang(bytes: usize, lang: &str) -> usize {
    if bytes == 0 {
        return 0;
    }
    (bytes * 10).div_ceil(bytes_per_token_x10(lang))
}

#[allow(clippy::too_many_arguments)]
pub fn log_read_event(
    path: &str,
    lang: &str,
    req_mode: &str,
    eff_mode: &str,
    range: Option<String>,
    total_lines: usize,
    raw_bytes: usize,
    out_bytes: usize,
) {
    if env::var("TRM_NO_TELEMETRY").as_deref() == Ok("1") {
        return;
    }
    let (provider, model) = detect_provider_and_model();
    let ev = Event {
        ts: now_secs(),
        cmd: "read".into(),
        agent: detect_agent(),
        session: detect_session(),
        provider,
        model,
        path: path.into(),
        fp: None,
        lang: lang.into(),
        req_mode: req_mode.into(),
        eff_mode: eff_mode.into(),
        range,
        total_lines,
        raw_bytes,
        out_bytes,
        raw_tokens: estimate_tokens_for_lang(raw_bytes, lang),
        out_tokens: estimate_tokens_for_lang(out_bytes, lang),
        map_output_tokens: None,
    };

    let line = serialize_event(&ev);
    let primary = primary_log_path();
    if !append_line(&primary, &line)
        && let Some(fb) = fallback_log_path()
    {
        let _ = append_line(&fb, &line);
    }
}

// NUL separates cwd, program, and argv without ambiguity. OS paths and argv cannot contain it.
pub fn command_fingerprint(program: &str, args: &[String]) -> Option<String> {
    let cwd = env::current_dir().ok()?;
    let cwd = fs::canonicalize(&cwd).unwrap_or(cwd);
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for part in [cwd.as_os_str().as_encoded_bytes(), program.as_bytes()]
        .into_iter()
        .chain(args.iter().map(|arg| arg.as_bytes()))
    {
        for byte in part.iter().copied().chain([0]) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    Some(format!("{hash:016x}"))
}

fn search_fingerprint(key: &[u8; 16], cwd: &Path, engine: &str, args: &[String]) -> String {
    use std::hash::Hasher;

    // SipHash is a keyed hash; std offers no other way to choose the key
    #[allow(deprecated)]
    let mut hash = {
        let half = |at: usize| u64::from_le_bytes(key[at..at + 8].try_into().unwrap_or_default());
        std::hash::SipHasher::new_with_keys(half(0), half(8))
    };
    let cwd = fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    for part in [cwd.as_os_str().as_encoded_bytes(), engine.as_bytes()]
        .into_iter()
        .chain(args.iter().map(|arg| arg.as_bytes()))
    {
        hash.write(part);
        hash.write_u8(0);
    }
    format!("{:016x}", hash.finish())
}

/// The fingerprint a search run in `cwd` would have been logged with. Never creates
/// the key.
pub(crate) fn logged_search_fingerprint(
    cwd: &Path,
    engine: &str,
    args: &[String],
) -> Option<String> {
    Some(search_fingerprint(
        &read_fingerprint_key()?,
        cwd,
        engine,
        args,
    ))
}

fn fingerprint_key_paths() -> Vec<PathBuf> {
    [Some(primary_log_path()), fallback_log_path()]
        .into_iter()
        .flatten()
        .map(|log| log.with_file_name("fingerprint.key"))
        .collect()
}

fn read_key_file(path: &Path) -> Option<[u8; 16]> {
    let mut bytes = Vec::new();
    open_log_readonly(path)?.read_to_end(&mut bytes).ok()?;
    bytes.try_into().ok()
}

fn read_fingerprint_key() -> Option<[u8; 16]> {
    fingerprint_key_paths()
        .iter()
        .find_map(|path| read_key_file(path))
}

/// This user's random key beside the log, created on first use.
/// A sandbox that cannot write there uses the fallback directory.
fn fingerprint_key() -> Option<[u8; 16]> {
    if let Some(key) = read_fingerprint_key() {
        return Some(key);
    }
    let mut key = [0u8; 16];
    File::open("/dev/urandom").ok()?.read_exact(&mut key).ok()?;
    fingerprint_key_paths().iter().find_map(|path| {
        let ready = if env::var("TRM_LOG_PATH").is_ok() {
            fs::create_dir_all(path.parent()?).is_ok()
        } else {
            prepare_private_dir(path.parent()?)
        };
        if !ready {
            return None;
        }
        // Linking a finished file is atomic and never replaces another process's key
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        if write_private_new(&temp, &key).is_ok() {
            let _ = fs::hard_link(&temp, path);
        }
        let _ = fs::remove_file(&temp);
        read_key_file(path)
    })
}

fn write_private_new(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

/// All local logs together stay under this size; the oldest records go first.
const MAX_LOG_BYTES: usize = 10 * 1024 * 1024;

/// Remove stored search text and enforce the size limit across every log copy.
/// `true` only if every existing copy was reached and is now clean.
fn maintain_logs() -> bool {
    // The same locks writers use. Without a fallback both names are one file.
    let shared_lock = telemetry_lock(false);
    let primary_lock = fallback_log_path()
        .is_some()
        .then(|| primary_telemetry_lock(false))
        .flatten();
    if shared_lock.is_none() && primary_lock.is_none() {
        return false;
    }
    let all_locked =
        shared_lock.is_some() && (fallback_log_path().is_none() || primary_lock.is_some());
    // A folder that cannot be listed may hide older copies
    let listed = [Some(primary_log_path()), fallback_log_path()]
        .into_iter()
        .flatten()
        .filter_map(|log| log.parent().map(Path::to_path_buf))
        .all(|dir| match fs::read_dir(dir) {
            Ok(_) => true,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        });
    let mut paths = vec![primary_log_path()];
    paths.extend(migrated_log_paths());
    if shared_lock.is_some() {
        paths.extend(
            [fallback_log_path(), legacy_fallback_log_path()]
                .into_iter()
                .flatten(),
        );
        paths.extend(claimed_fallback_paths());
    }
    let pruned = prune_logs(&paths, MAX_LOG_BYTES);
    all_locked && listed && pruned
}

/// A record without its search text; `None` drops a record that cannot be cleaned.
fn without_search_text(line: &str) -> Option<String> {
    if !line.contains("\"path\":\"rg:") {
        return Some(line.to_string());
    }
    let event = parse_event(line)?;
    Some(if event.cmd == "rg" {
        serialize_event(&event) // parsing already removed the text
    } else {
        line.to_string()
    })
}

/// Above `limit` bytes in total, keeps the newest records up to four fifths of it, so
/// that not every later append rewrites the logs. `false` if any existing log could
/// not be read or rewritten.
fn prune_logs(paths: &[PathBuf], limit: usize) -> bool {
    let mut complete = true;
    let mut logs = Vec::new();
    for path in paths {
        let mut bytes = Vec::new();
        match fs::symlink_metadata(path) {
            Err(e) => {
                complete &= e.kind() == std::io::ErrorKind::NotFound;
                continue;
            }
            // A link or another user's file is not a log trm writes
            Ok(_) if !owned_regular_file(path) => continue,
            Ok(_) => {}
        }
        if !open_log_readonly(path).is_some_and(|mut file| file.read_to_end(&mut bytes).is_ok()) {
            complete = false;
            continue;
        }
        let lines: Vec<String> = String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(without_search_text)
            .collect();
        logs.push((path, bytes, lines));
    }

    let total: usize = logs.iter().flat_map(|l| &l.2).map(|l| l.len() + 1).sum();
    if total > limit {
        let mut newest: Vec<(u64, usize, usize)> = Vec::new();
        for (file, (_, _, lines)) in logs.iter().enumerate() {
            for (at, line) in lines.iter().enumerate() {
                let ts = parse_event(line).map_or(0, |e| e.ts);
                newest.push((ts, file, at));
            }
        }
        newest.sort_by(|a, b| b.cmp(a));
        let mut budget = limit / 5 * 4;
        let mut keep: Vec<Vec<bool>> = logs.iter().map(|l| vec![false; l.2.len()]).collect();
        for (_, file, at) in newest {
            let size = logs[file].2[at].len() + 1;
            if size > budget {
                break;
            }
            budget -= size;
            keep[file][at] = true;
        }
        for (log, keep) in logs.iter_mut().zip(keep) {
            let mut keep = keep.into_iter();
            log.2.retain(|_| keep.next() == Some(true));
        }
    }

    for (path, original, lines) in logs {
        let mut contents = lines.join("\n");
        if !contents.is_empty() {
            contents.push('\n');
        }
        if contents.as_bytes() == original {
            continue;
        }
        if contents.is_empty() {
            complete &= fs::remove_file(path).is_ok();
            continue;
        }
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        if write_private_new(&temp, contents.as_bytes()).is_err()
            || fs::rename(&temp, path).is_err()
        {
            let _ = fs::remove_file(&temp);
            complete = false;
        }
    }
    complete
}

#[allow(clippy::too_many_arguments)]
pub fn log_search_event(
    engine: &str,
    args: &[String],
    req_mode: &str,
    eff_mode: &str,
    total_lines: usize,
    raw_bytes: usize,
    out_bytes: usize,
) {
    if env::var("TRM_NO_TELEMETRY").as_deref() == Ok("1") {
        return;
    }
    let key = fingerprint_key();
    // Until one cleanup of older search text has fully succeeded, every search retries.
    // The marker is separate from the key: an interrupted cleanup leaves it missing.
    // Named after the log: several custom logs may share one folder
    let mut marker = primary_log_path().into_os_string();
    marker.push(".search-text-removed");
    let marker = PathBuf::from(marker);
    if !marker.exists() && maintain_logs() {
        let _ = write_private_new(&marker, b"");
    }
    // The search text is never written: the engine labels the event, and retries are
    // matched by a keyed hash that cannot be guessed against without the local key
    log_cmd_event(
        "rg",
        engine,
        key.zip(env::current_dir().ok())
            .map(|(key, cwd)| search_fingerprint(&key, &cwd, engine, args)),
        "search",
        req_mode,
        eff_mode,
        total_lines,
        raw_bytes,
        out_bytes,
    );
}

#[allow(clippy::too_many_arguments)]
pub fn log_cmd_event(
    cmd: &str,
    path: &str,
    fp: Option<String>,
    lang: &str,
    req_mode: &str,
    eff_mode: &str,
    total_lines: usize,
    raw_bytes: usize,
    out_bytes: usize,
) {
    if env::var("TRM_NO_TELEMETRY").as_deref() == Ok("1") {
        return;
    }
    let (provider, model) = detect_provider_and_model();
    // Map output is orientation overhead and has no untrimmed baseline.
    let map_output_tokens = (cmd == "map").then(|| estimate_tokens_for_lang(out_bytes, lang));
    let out_bytes = if map_output_tokens.is_some() {
        0
    } else {
        out_bytes
    };
    let ev = Event {
        ts: now_secs(),
        cmd: cmd.into(),
        agent: detect_agent(),
        session: detect_session(),
        provider,
        model,
        path: path.into(),
        fp,
        lang: lang.into(),
        req_mode: req_mode.into(),
        eff_mode: eff_mode.into(),
        range: None,
        total_lines,
        raw_bytes,
        out_bytes,
        raw_tokens: estimate_tokens_for_lang(raw_bytes, lang),
        out_tokens: estimate_tokens_for_lang(out_bytes, lang),
        map_output_tokens,
    };

    let line = serialize_event(&ev);
    let primary = primary_log_path();
    if !append_line(&primary, &line)
        && let Some(fb) = fallback_log_path()
    {
        let _ = append_line(&fb, &line);
    }
}

pub fn run_stats(opts: &StatsOptions) -> Result<(), String> {
    let lp = primary_log_path();
    let fb = fallback_log_path();

    if opts.reset {
        let Some(_lock) = telemetry_lock(false) else {
            return Err("could not lock telemetry logs for reset".into());
        };
        reset_telemetry_files(&lp, fb.as_deref())?;
        outln!("trm stats reset ({})", lp.display());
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

fn reset_telemetry_files(primary: &Path, fallback: Option<&Path>) -> Result<(), String> {
    remove_if_present(primary)?;
    if fallback.is_none() {
        return Ok(());
    }
    if !env::var("TRM_LOG_PATH").is_ok()
        && let Some(dir) = primary.parent()
    {
        match fs::read_dir(dir) {
            Ok(entries) => {
                for entry in entries {
                    let path = entry
                        .map_err(|e| format!("could not list telemetry logs: {e}"))?
                        .path();
                    if path.file_name().is_some_and(|name| {
                        name.to_string_lossy().starts_with("events.migrated-")
                            && name.to_string_lossy().ends_with(".jsonl")
                    }) {
                        remove_if_present(&path)?;
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("could not list telemetry logs: {e}")),
        }
    }
    remove_if_present(fallback.unwrap())?;
    if let Some(legacy) = legacy_fallback_log_path() {
        remove_if_present(&legacy)?;
    }
    for claimed in claimed_fallback_paths() {
        if owned_regular_file(&claimed) {
            remove_if_present(&claimed)?;
        }
    }
    Ok(())
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(_) => fs::remove_file(path)
            .map_err(|e| format!("could not remove telemetry log {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "could not inspect telemetry log {}: {e}",
            path.display()
        )),
    }
}

fn collect_recommendations(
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

type SessionModelTimeline = Vec<(u64, String, String)>;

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

fn range_coverage(range: Option<&str>, total_lines: usize) -> Option<f64> {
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
    if let Ok(home) = env::var("HOME")
        && let Some(rest) = p.strip_prefix(&home)
    {
        return format!("~{rest}");
    }
    p.to_string()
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

fn serialize_event(e: &Event) -> String {
    let jstr = crate::json::json_string;
    let range_json = match &e.range {
        Some(r) => jstr(r),
        None => "null".to_string(),
    };
    let session_json = match &e.session {
        Some(s) => jstr(s),
        None => "null".to_string(),
    };
    let fp_json = e.fp.as_deref().map_or_else(|| "null".to_string(), jstr);
    let total_lines_json = if e.total_lines == 0 {
        "null".to_string()
    } else {
        e.total_lines.to_string()
    };
    let map_cost_json = e.map_output_tokens.map_or_else(String::new, |tokens| {
        format!(",\"map_output_tokens\":{tokens}")
    });
    format!(
        "{{\"ts\":{},\"cmd\":{},\"agent\":{},\"session\":{},\"provider\":{},\"model\":{},\"path\":{},\"fp\":{fp_json},\"lang\":{},\"req_mode\":{},\"eff_mode\":{},\"range\":{},\"total_lines\":{},\"raw_bytes\":{},\"out_bytes\":{},\"raw_tokens\":{},\"out_tokens\":{}{map_cost_json}}}",
        e.ts,
        jstr(&e.cmd),
        jstr(&e.agent),
        session_json,
        jstr(&e.provider),
        jstr(&e.model),
        jstr(&e.path),
        jstr(&e.lang),
        jstr(&e.req_mode),
        jstr(&e.eff_mode),
        range_json,
        total_lines_json,
        e.raw_bytes,
        e.out_bytes,
        e.raw_tokens,
        e.out_tokens
    )
}

fn parse_event(line: &str) -> Option<Event> {
    use crate::json::{JsonParser, JsonValue};
    let obj = JsonParser::parse(line.trim()).ok()?;
    let mut event = Event {
        ts: obj.get("ts").and_then(JsonValue::as_u64)?,
        cmd: obj.get("cmd").and_then(JsonValue::as_str)?.to_string(),
        agent: match obj
            .get("agent")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
        {
            "antigravity" => "agy".to_string(),
            other => other.to_string(),
        },
        session: obj
            .get("session")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        provider: obj
            .get("provider")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
            .to_string(),
        model: obj
            .get("model")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
            .to_string(),
        path: obj.get("path").and_then(JsonValue::as_str)?.to_string(),
        fp: obj
            .get("fp")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        lang: obj.get("lang").and_then(JsonValue::as_str)?.to_string(),
        req_mode: obj.get("req_mode").and_then(JsonValue::as_str)?.to_string(),
        eff_mode: obj.get("eff_mode").and_then(JsonValue::as_str)?.to_string(),
        range: obj
            .get("range")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        total_lines: obj
            .get("total_lines")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0) as usize,
        raw_bytes: obj.get("raw_bytes").and_then(JsonValue::as_u64)? as usize,
        out_bytes: obj.get("out_bytes").and_then(JsonValue::as_u64)? as usize,
        raw_tokens: obj.get("raw_tokens").and_then(JsonValue::as_u64)? as usize,
        out_tokens: obj.get("out_tokens").and_then(JsonValue::as_u64)? as usize,
        map_output_tokens: obj
            .get("map_output_tokens")
            .and_then(JsonValue::as_u64)
            .and_then(|tokens| usize::try_from(tokens).ok()),
    };
    // `status` and `log` never captured the full output: older versions guessed its
    // size, so such savings are dropped while the use still counts
    if event.cmd == "git" && matches!(event.path.as_str(), "git:status" | "git:log") {
        event.raw_bytes = event.out_bytes;
        event.raw_tokens = event.out_tokens;
    }
    // Older versions stored `rg:<pattern>` and an unkeyed fingerprint of it
    if event.cmd == "rg" && event.path.starts_with("rg:") {
        event.path = "rg".to_string();
        event.fp = None;
    }
    Some(event)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_slice_totals_serialize_as_null_and_skip_coverage() {
        let event = Event {
            ts: 1,
            cmd: "read".into(),
            agent: "codex".into(),
            session: None,
            provider: "unknown".into(),
            model: "unknown".into(),
            path: "large.log".into(),
            fp: None,
            lang: "text".into(),
            req_mode: "auto".into(),
            eff_mode: "raw".into(),
            range: Some("tail:5".into()),
            total_lines: 0,
            raw_bytes: 10,
            out_bytes: 10,
            raw_tokens: 2,
            out_tokens: 2,
            map_output_tokens: None,
        };
        let json = serialize_event(&event);
        assert!(json.contains("\"total_lines\":null"));
        assert_eq!(parse_event(&json).unwrap().total_lines, 0);
        assert_eq!(range_coverage(Some("1-5"), 0), None);
        assert_eq!(range_coverage(Some("tail:5"), 10_000), None);
    }

    #[test]
    fn the_size_limit_covers_every_log_copy_oldest_first() {
        let dir = env::temp_dir().join(format!("trm_log_prune_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let record = |ts: u64, path: &str| {
            format!(
                r#"{{"ts":{ts},"cmd":"rg","agent":"a","session":null,"provider":"p","model":"m","path":"{path}","fp":"ffff","lang":"search","req_mode":"auto","eff_mode":"raw","range":null,"total_lines":1,"raw_bytes":1,"out_bytes":1,"raw_tokens":1,"out_tokens":1}}"#
            )
        };
        let primary = dir.join("events.jsonl");
        let migrated = dir.join("events.migrated-1-1.jsonl");
        let ancient = dir.join("events.migrated-0-0.jsonl");
        fs::write(&primary, record(40, "rg") + "\n" + &record(20, "rg") + "\n").unwrap();
        fs::write(&migrated, record(30, "rg:secret-text") + "\n{\"torn").unwrap();
        fs::write(&ancient, record(10, "rg:secret-text") + "\n").unwrap();
        // Room for two records once pruned to four fifths
        let one = record(40, "rg").len() + 1;
        let paths = [primary.clone(), migrated.clone(), ancient.clone()];
        prune_logs(&paths, one * 3);

        let kept = fs::read_to_string(&primary).unwrap();
        assert!(
            kept.contains("\"ts\":40") && !kept.contains("\"ts\":20"),
            "{kept}"
        );
        let older = fs::read_to_string(&migrated).unwrap();
        assert!(older.contains("\"ts\":30"), "{older}");
        assert!(
            !older.contains("secret-text") && !older.contains("ffff"),
            "{older}"
        );
        assert!(!ancient.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn private_log_open_creates_and_repairs_permissions() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let dir = env::temp_dir().join(format!("trm_log_privacy_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let private_dir = dir.join("trm");
        fs::create_dir(&private_dir).unwrap();
        fs::set_permissions(&private_dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(prepare_private_dir(&private_dir));
        assert_eq!(fs::metadata(&private_dir).unwrap().mode() & 0o777, 0o700);

        let path = private_dir.join("events.jsonl");
        {
            let mut file = open_log(&path).unwrap();
            writeln!(file, "old event").unwrap();
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        {
            let mut file = open_log(&path).unwrap();
            assert_eq!(file.metadata().unwrap().mode() & 0o777, 0o600);
            writeln!(file, "new event").unwrap();
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "old event\nnew event\n");
        assert_eq!(fs::metadata(&path).unwrap().uid(), effective_uid());
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn private_log_open_rejects_symlink_without_touching_target() {
        let dir = env::temp_dir().join(format!("trm_log_symlink_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target");
        let link = dir.join("events.jsonl");
        fs::write(&target, "keep me\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(open_log(&link).is_none());
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep me\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn new_fallback_log_rejects_symlink_without_touching_target() {
        let dir = env::temp_dir().join(format!("trm_fallback_symlink_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target");
        let link = dir.join("events.jsonl");
        fs::write(&target, "keep me\n").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(!append_line(&link, "event"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep me\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn legacy_fallback_symlink_is_not_claimed() {
        let dir = env::temp_dir().join(format!("trm_legacy_symlink_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target");
        let legacy = dir.join("legacy.jsonl");
        let claimed = dir.join("legacy.jsonl.claimed");
        fs::write(&target, "keep me\n").unwrap();
        std::os::unix::fs::symlink(&target, &legacy).unwrap();
        assert!(!claim_legacy_fallback(&legacy, &claimed));
        assert!(
            fs::symlink_metadata(&legacy)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!claimed.exists());
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep me\n");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn fallback_migration_is_one_atomic_permanent_file() {
        use std::os::unix::fs::PermissionsExt;

        let dir = env::temp_dir().join(format!("trm_atomic_migration_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("fallback.jsonl");
        fs::write(&source, "{\"event\":1}\n").unwrap();

        assert!(move_fallback(&source, &dir));
        assert!(!source.exists());
        let migrated = migrated_log_paths_in(&dir);
        assert_eq!(migrated.len(), 1);
        assert_eq!(fs::read_to_string(&migrated[0]).unwrap(), "{\"event\":1}\n");
        assert_eq!(
            fs::metadata(&migrated[0]).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn fallback_migration_leaves_symlink_source_and_target_untouched() {
        let dir = env::temp_dir().join(format!("trm_atomic_symlink_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target.jsonl");
        let source = dir.join("fallback.jsonl");
        fs::write(&target, "keep\n").unwrap();
        std::os::unix::fs::symlink(&target, &source).unwrap();

        assert!(!move_fallback(&source, &dir));
        assert!(
            fs::symlink_metadata(&source)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep\n");
        assert!(migrated_log_paths_in(&dir).is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn log_override_does_not_discover_default_migrated_logs() {
        let dir = env::temp_dir().join(format!("trm_migrated_override_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("events.migrated-old.jsonl"), "default history\n").unwrap();

        assert!(migrated_log_paths_for(Some(&dir), false).is_empty());
        assert_eq!(migrated_log_paths_for(Some(&dir), true).len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn primary_lock_creates_fresh_private_home_before_locking() {
        use std::os::unix::fs::PermissionsExt;

        let home = env::temp_dir().join(format!("trm_fresh_home_{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let primary = home.join(".local/share/trm/events.jsonl");
        let _lock = primary_telemetry_lock_for(&primary, true, false).unwrap();
        assert_eq!(
            fs::metadata(primary.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let mut file = open_log(&primary).unwrap();
        writeln!(file, "first event").unwrap();
        assert_eq!(fs::read_to_string(&primary).unwrap(), "first event\n");
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn reset_reports_file_deletion_errors() {
        let dir = env::temp_dir().join(format!("trm_reset_error_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let primary = dir.join("events.jsonl");
        fs::create_dir(&primary).unwrap();

        assert!(reset_telemetry_files(&primary, None).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_language_token_estimation_scales_as_expected() {
        assert_eq!(estimate_tokens_for_lang(0, "json"), 0);
        assert_eq!(estimate_tokens_for_lang(0, "markdown"), 0);

        let bytes = 3_800;
        let json_tok = estimate_tokens_for_lang(bytes, "json");
        let rust_tok = estimate_tokens_for_lang(bytes, "rust");
        let md_tok = estimate_tokens_for_lang(bytes, "markdown");
        assert!(json_tok > rust_tok, "json={json_tok} rust={rust_tok}");
        assert!(rust_tok > md_tok, "rust={rust_tok} md={md_tok}");
        assert_eq!(rust_tok, 1_000);
    }

    #[test]
    fn recommendations_flag_high_miss_rate_language_and_rg_block() {
        let mut events = Vec::new();
        for i in 0..5 {
            events.push(Event {
                fp: None,
                ts: 100 + i,
                cmd: "read".into(),
                agent: "codex".into(),
                session: None,
                provider: "openai".into(),
                model: "gpt-5".into(),
                path: format!("/tmp/f{i}.swift"),
                lang: "swift".into(),
                req_mode: "auto".into(),
                eff_mode: "outline".into(),
                range: None,
                total_lines: 400,
                raw_bytes: 8000,
                out_bytes: 800,
                raw_tokens: 2000,
                out_tokens: 200,
                map_output_tokens: None,
            });
            events.push(Event {
                fp: None,
                ts: 200 + i,
                cmd: "rg".into(),
                agent: "codex".into(),
                session: None,
                provider: "openai".into(),
                model: "gpt-5".into(),
                path: format!("q{i}"),
                lang: "search".into(),
                req_mode: "auto".into(),
                eff_mode: "block".into(),
                range: None,
                total_lines: 20,
                raw_bytes: 1000,
                out_bytes: 300,
                raw_tokens: 250,
                out_tokens: 75,
                map_output_tokens: None,
            });
        }
        let misses = vec![TrimMiss {
            session: None,
            ts: 101,
            cmd: "read".into(),
            path: "/tmp/f0.swift".into(),
            agent: "codex".into(),
            model_key: "openai/gpt-5".into(),
            first_mode: "outline".into(),
            followup_mode: "raw".into(),
            followup_range: None,
            total_lines: 400,
            delta_secs: 10,
            wasted_tokens: 200,
        }];
        let recommendations = collect_recommendations(
            &events,
            &StatsSnapshot {
                misses,
                ..StatsSnapshot::default()
            },
            false,
            260,
            10_240,
        );
        assert!(
            recommendations.actions.iter().any(|recommendation| {
                recommendation.title == "Inspect swift trim misses"
                    && recommendation
                        .evidence
                        .contains("1 of 5 trimmed swift reads")
                    && recommendation
                        .next_step
                        .as_deref()
                        .is_some_and(|step| step.contains("trm stats --by-lang --misses"))
            }),
            "got: {recommendations:?}"
        );
        assert!(
            recommendations
                .working_well
                .iter()
                .any(|item| item.title == "rg --block" && item.evidence.contains("5 expansions")),
            "got: {recommendations:?}"
        );
    }

    #[test]
    fn outline_recommendation_uses_matched_reads_and_effective_threshold() {
        let mut events = Vec::new();
        let mut misses = Vec::new();
        for (idx, total_lines) in [210, 230, 230, 230, 230].into_iter().enumerate() {
            let event = Event {
                ts: 100 + idx as u64,
                cmd: "read".into(),
                agent: "codex".into(),
                session: Some("session".into()),
                provider: "openai".into(),
                model: "gpt-5".into(),
                path: format!("/tmp/read-{idx}.yaml"),
                fp: None,
                lang: "yaml".into(),
                req_mode: "auto".into(),
                eff_mode: "outline".into(),
                range: None,
                total_lines,
                raw_bytes: 1_000,
                out_bytes: 500,
                raw_tokens: 250,
                out_tokens: 125,
                map_output_tokens: None,
            };
            misses.push(TrimMiss {
                ts: event.ts,
                cmd: event.cmd.clone(),
                path: event.path.clone(),
                agent: event.agent.clone(),
                session: event.session.clone(),
                model_key: event.model_key(),
                first_mode: "outline".into(),
                followup_mode: "raw".into(),
                followup_range: None,
                total_lines,
                delta_secs: 1,
                wasted_tokens: event.out_tokens,
            });
            events.push(event);
        }
        let mut explicit = events[1].clone();
        explicit.ts = 200;
        explicit.path = "/tmp/explicit.yaml".into();
        explicit.req_mode = "outline".into();
        let mut byte_triggered = events[2].clone();
        byte_triggered.ts = 201;
        byte_triggered.path = "/tmp/bytes.yaml".into();
        byte_triggered.raw_bytes = 10_240;
        for event in [explicit, byte_triggered] {
            let mut miss = misses[1].clone();
            miss.ts = event.ts;
            miss.path = event.path.clone();
            misses.push(miss);
            events.push(event);
        }
        let snap = StatsSnapshot {
            misses,
            ..StatsSnapshot::default()
        };

        let report = collect_recommendations(&events, &snap, false, 220, 1_024);
        let outline = report
            .actions
            .iter()
            .find(|item| item.title.contains("outline threshold"))
            .unwrap();
        assert_eq!(
            outline.title,
            "Review the outline threshold for 221–260 line files"
        );
        assert_eq!(
            outline.evidence,
            "4 of 4 outlined reads in this range were followed by a raw retry."
        );
        assert_eq!(
            outline.next_step.as_deref(),
            Some("Consider: outline_lines = 260")
        );

        let report = collect_recommendations(&events, &snap, false, 260, 1_024);
        assert!(
            !report
                .actions
                .iter()
                .any(|item| item.title.contains("outline threshold"))
        );
    }

    #[test]
    fn delta_recommendation_requires_enough_stubs_and_raw_followups() {
        for (delta_stubs, delta_raw_followups, expected) in [
            (4, 4, None),
            (5, 1, None),
            (5, 2, Some("2 of 5 delta stubs")),
            (10, 3, Some("3 of 10 delta stubs")),
        ] {
            let snap = StatsSnapshot {
                delta_stubs,
                delta_raw_followups,
                ..StatsSnapshot::default()
            };
            let report = collect_recommendations(&[], &snap, false, 260, 10_240);
            let hint = report.actions.iter().find(|hint| {
                hint.next_step
                    .as_deref()
                    .is_some_and(|step| step.contains("delta = false"))
            });
            assert_eq!(hint.is_some(), expected.is_some());
            if let Some(expected) = expected {
                assert!(hint.unwrap().evidence.contains(expected));
            }
        }
    }

    #[test]
    fn recommends_delta_and_map_for_repeated_qualifying_activity() {
        let read = Event {
            ts: 100,
            cmd: "read".into(),
            agent: "codex".into(),
            session: Some("first".into()),
            provider: "unknown".into(),
            model: "unknown".into(),
            path: "src/main.rs".into(),
            fp: None,
            lang: "rust".into(),
            req_mode: "auto".into(),
            eff_mode: "raw".into(),
            range: None,
            total_lines: 20,
            raw_bytes: 1200,
            out_bytes: 1200,
            raw_tokens: 300,
            out_tokens: 300,
            map_output_tokens: None,
        };
        let mut repeats = vec![read.clone(); 6];
        repeats[0].req_mode = "raw".into();
        repeats[5].ts += crate::read_delta::TTL_SECS;
        let snap = StatsSnapshot::default();
        let recommends_delta = |events: &[Event], enabled| {
            collect_recommendations(events, &snap, enabled, 260, 10_240)
                .actions
                .iter()
                .any(|hint| {
                    hint.next_step
                        .as_deref()
                        .is_some_and(|step| step.contains("delta = true"))
                })
        };
        assert!(recommends_delta(&repeats, false));
        let delta = collect_recommendations(&repeats, &snap, false, 260, 10_240)
            .actions
            .into_iter()
            .find(|hint| {
                hint.next_step
                    .as_deref()
                    .is_some_and(|step| step.contains("delta = true"))
            })
            .unwrap();
        assert!(
            delta
                .evidence
                .contains("5 of 5 eligible automatic full reads repeated at the same size")
        );
        assert!(!recommends_delta(&repeats, true));
        assert!(!recommends_delta(&repeats[..5], false));
        repeats[5].ts += 1;
        assert!(!recommends_delta(&repeats, false));
        repeats[5].ts -= 1;
        repeats[2].path = "AGENTS.md".into();
        assert!(!recommends_delta(&repeats, false));

        let mut exploration = Vec::new();
        for session in ["first", "second", "third"] {
            for (cmd, path) in [
                ("fs", "ls:."),
                ("read", "src/main.rs"),
                ("read", "src/lib.rs"),
                ("read", "Cargo.toml"),
            ] {
                exploration.push(Event {
                    cmd: cmd.into(),
                    path: path.into(),
                    session: Some(session.into()),
                    ..read.clone()
                });
            }
        }
        let recommends_map = |events: &[Event]| {
            collect_recommendations(events, &snap, false, 260, 10_240)
                .actions
                .iter()
                .any(|hint| hint.next_step.as_deref() == Some("Run: trm map"))
        };
        assert!(recommends_map(&exploration));
        let map = collect_recommendations(&exploration, &snap, false, 260, 10_240)
            .actions
            .into_iter()
            .find(|hint| hint.next_step.as_deref() == Some("Run: trm map"))
            .unwrap();
        assert!(
            map.evidence
                .contains("3 of 3 sessions with qualifying discovery activity")
        );
        assert!(!recommends_map(&exploration[..8]));
        exploration[11].ts += 181;
        assert!(!recommends_map(&exploration));
    }
}
