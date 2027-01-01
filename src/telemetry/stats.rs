//! Reading the recorded events: savings, misses, recommendations and `trm stats`.

use super::store::*;
use crate::cli::LineRange;
use crate::context_audit::Homes;
use crate::json::json_string;
use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

mod recommendations;
mod report;

pub(super) use recommendations::collect_recommendations;
pub use report::run_stats;

type SessionModelTimeline = Vec<(u64, String, String)>;

pub const LARGE_PASSTHROUGH_MIN_TOKENS: usize = 300;

#[derive(Debug, Clone)]
pub struct LargePassthrough {
    pub ts: u64,
    pub cmd: String,
    pub lang: String,
    pub path: String,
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
    pub first_requested_mode: String,
    pub first_search_tuning: u8,
    pub first_config_profile: Option<String>,
    pub followup_mode: String,
    pub followup_range: Option<String>,
    pub total_lines: usize,
    pub delta_secs: u64,
    pub wasted_tokens: usize,
}

impl TrimMiss {
    pub fn json(&self) -> String {
        let range = self.followup_range.as_deref();
        format!(
            "{{\"ts\": {}, \"agent\": {}, \"model\": {}, \"cmd\": {}, \"path\": {}, \"first_mode\": {}, \"followup_mode\": {}, \"followup_range\": {}, \"total_lines\": {}, \"delta_secs\": {}, \"wasted_tokens_est\": {}}}",
            self.ts,
            json_string(&self.agent),
            json_string(&self.model_key),
            json_string(&self.cmd),
            json_string(&self.path),
            json_string(&self.first_mode),
            json_string(&self.followup_mode),
            range.map_or_else(|| "null".into(), json_string),
            self.total_lines,
            self.delta_secs,
            self.wasted_tokens,
        )
    }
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
        (total > 0).then_some(self.drilldowns as f64 * 100.0 / total as f64)
    }

    pub fn json(&self) -> String {
        let drilldown_pct = self
            .outline_drilldown_pct()
            .map_or_else(|| "null".into(), |pct| format!("{pct:.1}"));
        format!(
            "{{\"reads\": {}, \"raw_tokens_est\": {}, \"out_tokens_est\": {}, \"misses\": {}, \"wasted_tokens_est\": {}, \"drilldowns\": {}, \"outline_misses\": {}, \"outline_drilldown_pct\": {drilldown_pct}}}",
            self.reads,
            self.raw_tokens,
            self.out_tokens,
            self.misses,
            self.wasted_tokens,
            self.drilldowns,
            self.outline_misses
        )
    }
}

#[derive(Debug, Default, Clone)]
pub struct StatsSnapshot {
    pub(super) earlier_maps: Vec<Event>,
    pub(super) session_starts: BTreeMap<(String, String), u64>,
    pub events_count: usize,
    pub raw_tokens: usize,
    pub out_tokens: usize,
    pub gross_saved: isize,
    pub net_saved: isize,
    pub gross_pct: f64,
    pub net_pct: f64,
    pub median_reduction: Option<f64>,
    pub sized_calls: usize,
    pub rg_all_calls: usize,
    pub rg_all_raw_share_pct: Option<f64>,
    pub net_pct_without_rg_all: Option<f64>,
    pub wasted_tokens: usize,
    pub misses_count: usize,
    pub drilldowns: usize,
    pub daily_saved: [usize; 7], // last 7 days net tokens saved (oldest -> newest)
    pub(super) daily: DailySaved,
    pub by_cmd: BTreeMap<String, Bucket>,
    pub by_mode: BTreeMap<String, Bucket>,
    pub by_agent: BTreeMap<String, Bucket>,
    pub by_model: BTreeMap<String, Bucket>,
    pub by_lang: BTreeMap<String, Bucket>,
    pub recommendations: RecommendationReport,
    pub misses: Vec<TrimMiss>,
    pub large_passthroughs: Vec<LargePassthrough>,
    pub recent_misses: Vec<(u64, String)>,
    pub recent_events: Vec<(u64, String, String, String, usize, usize)>, // ts, agent, cmd, path, raw_tok, out_tok
}

impl StatsSnapshot {
    /// The net reduction without the calls that were printed unchanged, such as exact ranges.
    /// `None` if there are no others.
    pub fn shortened_pct(&self) -> Option<f64> {
        let (mut raw, mut net) = (0, 0);
        for (mode, bucket) in &self.by_mode {
            if !matches!(mode.as_str(), "raw" | "pass" | "slice") {
                raw += bucket.raw_tokens;
                net += bucket.raw_tokens as isize
                    - bucket.out_tokens as isize
                    - bucket.wasted_tokens as isize;
            }
        }
        (raw > 0).then(|| pct(net, raw))
    }

    /// Advance the chart without reloading and tallying seven days of events.
    pub(crate) fn advance_chart(&mut self, now: u64) -> bool {
        let bars = self.daily.bars(now);
        std::mem::replace(&mut self.daily_saved, bars) != bars
    }

    /// For misses that only the totals of older days still count.
    pub fn unlisted_misses(&self) -> Option<String> {
        let n = self.misses_count.saturating_sub(self.misses.len());
        let (s, are) = if n == 1 { ("", "is") } else { ("es", "are") };
        (n > 0).then(|| format!("{n} older miss{s} {are} counted above but no longer listed."))
    }
}

#[derive(Debug, Default, Clone)]
pub struct RecommendationReport {
    pub actions: Vec<Recommendation>,
    pub working_well: Vec<Recommendation>,
    pub collecting: Vec<String>,
    pub completed: Vec<String>,
}

impl RecommendationReport {
    /// The texts name agents, models and languages from the log.
    fn escape_controls(mut self) -> Self {
        let mut texts: Vec<&mut String> = Vec::new();
        texts.extend(self.collecting.iter_mut().chain(&mut self.completed));
        for item in self.actions.iter_mut().chain(&mut self.working_well) {
            texts.extend([&mut item.title, &mut item.evidence]);
            texts.extend(&mut item.next_step);
        }
        for text in texts {
            *text = crate::style::escape_controls(text);
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recommendation {
    pub title: String,
    pub evidence: String,
    pub next_step: Option<String>,
    pub action: Option<RecommendationAction>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecommendationAction {
    Preference(crate::repo_preferences::PreferenceAction),
    InspectMisses,
    Config(crate::config::ConfigAction),
}

impl RecommendationAction {
    pub fn follow_up(&self) -> Option<&'static str> {
        match self {
            Self::Preference(action) => action.follow_up(),
            _ => None,
        }
    }

    pub fn apply(&self) -> Result<(), String> {
        match self {
            Self::Preference(action) => action.apply(),
            Self::InspectMisses => Ok(()),
            Self::Config(action) => action.apply(),
        }
    }
}

#[derive(Default)]
pub struct RepeatedOperation<'a> {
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
                ("rg", _) => Some("Limit the search to the paths you need."),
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
}

fn repeated_read_overlap(events: &[Event]) -> Vec<(&str, ReadOverlap)> {
    let mut seen = BTreeMap::<_, Vec<(usize, usize)>>::new();
    let mut by_path = BTreeMap::<_, ReadOverlap>::new();
    for event in events {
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
        }
    }
    let mut ranked: Vec<_> = by_path.into_iter().collect();
    ranked.sort_by_key(|(_, overlap)| std::cmp::Reverse(overlap.overlapping_lines));
    ranked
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

/// How many days a report reads in full; older ones come from their totals.
const RECENT_DAYS: u64 = 14;
/// Days before the window searched for the start of a session and its map.
const LOOKBACK_DAYS: u64 = 7;

/// Save the totals of each finished day before `recent` that has none, or that got late
/// records since.
fn summarize_days(recent: u64, window: u64, model_cache: &mut ModelTimelineCache) {
    for day in days() {
        if day.number >= recent || day.records.is_none() || day.summarized {
            continue;
        }
        let Some((mut events, mut next)) = day_with_next(day.number) else {
            continue;
        };
        events.sort_by_key(|e| e.ts);
        let owned = events.len();
        // A retry just after midnight belongs to the call it repeats
        let end = events.last().map_or(0, |e| e.ts);
        next.retain(|e| e.ts >= end && e.ts - end <= window);
        next.sort_by_key(|e| e.ts);
        events.append(&mut next);
        // Sessions are deleted sooner than totals: name their models now
        enrich_models_from_sessions(&mut events, model_cache);
        let rows = match outdated_totals(&day) {
            Some(rows) => limit_saved(rows, &events[..owned]),
            None => tally(&events, owned, window, &mut StatsSnapshot::default()),
        };
        if !write_totals(&day, &rows) {
            return; // read-only here, as in a sandbox
        }
    }
}

/// Takes what one call may not count for out of rows saved before there was a limit. The
/// rows stay: the sessions that named their models can be gone by now.
fn limit_saved(mut rows: Rows, events: &[Event]) -> Rows {
    for event in events {
        let (bytes, tokens) = event.avoidable();
        if bytes == event.raw_bytes {
            continue;
        }
        let wanted = group(event);
        let row = rows
            .iter_mut()
            .filter(|(saved, _)| {
                let model_key = saved.model_key.clone();
                **saved
                    == (Group {
                        model_key,
                        ..wanted.clone()
                    })
            })
            .max_by_key(|(saved, counts)| (saved.model_key == wanted.model_key, counts.raw_bytes));
        if let Some((_, counts)) = row {
            counts.raw_bytes = counts.raw_bytes.saturating_sub(event.raw_bytes - bytes);
            counts.raw_tokens = counts.raw_tokens.saturating_sub(event.raw_tokens - tokens);
        }
    }
    rows
}

fn is_rg_all(e: &Event) -> bool {
    e.cmd == "rg" && e.path == "rg" && e.req_mode == "all"
}

/// The row of the totals that a call counts in.
fn group(e: &Event) -> Group {
    Group {
        cmd: e.cmd.clone(),
        agent: e.agent.clone(),
        model_key: e.model_key(),
        lang: e.lang.clone(),
        mode: e.display_mode().to_string(),
        rg_all: is_rg_all(e),
    }
}

/// Count the first `owned` events by group; the rest only show what followed them.
/// The single calls worth listing go to `snap`.
fn tally(
    events: &[Event],
    owned: usize,
    reread_window_secs: u64,
    snap: &mut StatsSnapshot,
) -> Rows {
    let mut reductions = Vec::new();
    let mut rows = Rows::new();
    for e in &events[..owned] {
        let counts = rows.entry(group(e)).or_default();
        let (raw_bytes, raw_tokens) = e.avoidable();
        counts.calls += 1;
        counts.raw_bytes += raw_bytes;
        counts.out_bytes += e.out_bytes;
        counts.raw_tokens += raw_tokens;
        counts.out_tokens += e.out_tokens;
        if e.raw_bytes > 0
            && !matches!(e.eff_mode.as_str(), "symbol" | "slice" | "delta" | "block")
            && !(e.cmd == "read" && e.range.is_some())
            && !(e.cmd == "git" && matches!(e.path.as_str(), "git:status" | "git:log"))
        {
            reductions.push(raw_tokens as isize - e.out_tokens as isize);
        }
        if e.display_mode() == "pass" && e.raw_tokens >= LARGE_PASSTHROUGH_MIN_TOKENS {
            snap.large_passthroughs.push(LargePassthrough {
                ts: e.ts,
                cmd: e.cmd.clone(),
                lang: e.lang.clone(),
                path: e.path.clone(),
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
            .enumerate()
            .rev()
            .take_while(|(_, e)| next.ts.saturating_sub(e.ts) <= reread_window_secs)
            .find(|(_, e)| {
                e.cmd == next.cmd
                    && e.agent == next.agent
                    && e.session == next.session
                    && if is_read {
                        e.path == next.path
                    } else {
                        e.fp == next.fp
                    }
            });
        let Some((_, e)) = previous.filter(|(at, _)| *at < owned) else {
            continue;
        };
        // `delta`: older versions printed a note in place of a file read before
        if matches!(e.eff_mode.as_str(), "raw" | "all" | "symbol" | "delta")
            || matches!(e.req_mode.as_str(), "raw" | "all")
        {
            continue;
        }

        // Polling a growing log can look like a retry even when every row was shown.
        if e.cmd == "rg"
            && e.eff_mode == "grouped"
            && next.req_mode == "all"
            && e.search_tuning & RG_COMPLETE_ROWS != 0
            && e.search_tuning & SEARCH_SINGLE_FILE != 0
            && next.search_tuning & SEARCH_SINGLE_FILE != 0
            && e.total_lines > 0
            && next.total_lines > e.total_lines
            && next.raw_bytes > e.raw_bytes
        {
            continue;
        }

        let coverage = if is_symbol {
            // Symbol events record the full-file baseline and bytes actually returned.
            Some(next.out_bytes as f64 / next.raw_bytes.max(1) as f64)
        } else {
            // A range is not read past its end. Then the next read may know the length of the
            // file, which has at least the lines asked for first
            let first_end = || LineRange::parse(e.range.as_deref()?).ok()?.end;
            let lines = match (e.total_lines, next.total_lines) {
                (0, 0) if is_read => first_end().unwrap_or(0),
                (0, lines) if is_read => lines,
                (lines, _) => lines,
            };
            range_coverage(next.range.as_deref(), lines)
        };
        let Some(coverage) = coverage else {
            continue;
        };
        let outline_followup = is_read && e.eff_mode == "outline";
        let drilldown = outline_followup && coverage < 0.85;
        if !drilldown && (is_symbol || (is_read && next.range.is_some() && coverage < 0.85)) {
            continue;
        }
        let counts = rows.entry(group(e)).or_default();
        if drilldown {
            counts.drilldowns += 1;
            continue;
        }
        counts.misses += 1;
        counts.outline_misses += usize::from(outline_followup);
        counts.wasted_tokens += e.out_tokens;
        if is_rg_all(e) || is_rg_all(next) {
            counts.rg_all_retry_waste += e.out_tokens;
        }

        let delta = next.ts.saturating_sub(e.ts);
        let followup_mode = if is_read { "raw" } else { &next.req_mode };
        let model_key = e.model_key();
        let who = format_agent_model(&e.agent, &model_key);
        snap.misses.push(TrimMiss {
            session: e.session.clone(),
            ts: e.ts,
            cmd: e.cmd.clone(),
            path: e.path.clone(),
            agent: e.agent.clone(),
            model_key,
            first_mode: e.eff_mode.clone(),
            first_requested_mode: e.req_mode.clone(),
            first_search_tuning: e.search_tuning,
            first_config_profile: e.config_profile.clone(),
            followup_mode: followup_mode.to_string(),
            followup_range: next.range.clone(),
            total_lines: e.total_lines,
            delta_secs: delta,
            wasted_tokens: e.out_tokens,
        });
        snap.recent_misses.push((
            e.ts,
            format!(
                "[{who}] {} ({} -> {followup_mode} in {delta}s, -{} tok)",
                short_path(&e.path),
                e.eff_mode,
                e.out_tokens
            ),
        ));
    }

    snap.sized_calls = reductions.len();
    if !reductions.is_empty() {
        reductions.sort_unstable();
        let mid = reductions.len() / 2;
        snap.median_reduction =
            Some((reductions[(reductions.len() - 1) / 2] as f64 + reductions[mid] as f64) / 2.0);
    }
    rows
}

/// The tokens saved on each of the last 7 days, oldest first. A call can cost more than it
/// saves, and a trimmed run that was repeated in full is wasted: both count against their day.
#[derive(Debug, Default, Clone)]
pub(super) struct DailySaved(Vec<(u64, isize)>);

impl DailySaved {
    fn add(&mut self, ts: u64, raw_tokens: usize, out_tokens: usize) {
        self.0.push((ts, raw_tokens as isize - out_tokens as isize));
    }

    fn bars(&self, now: u64) -> [usize; 7] {
        let mut totals = [0isize; 7];
        for &(ts, net) in &self.0 {
            let days_ago = now.saturating_sub(ts) / DAY_SECS;
            if days_ago < 7 {
                totals[6 - days_ago as usize] += net;
            }
        }
        totals.map(|saved| saved.max(0) as usize)
    }
}

/// Combine terminal launches only for reports. Retry matching and saved daily
/// totals still distinguish the original callers, including their sessions.
fn report_labels<'a>(agent: &'a str, model_key: &'a str) -> (&'a str, &'a str) {
    let label = match agent {
        "shell" | "rex" | "apple_terminal" | "iterm.app" | "ghostty" | "wezterm"
        | "warpterminal" | "tmux" | "vscode" => "terminal",
        _ => agent,
    };
    // Without model information the model key is the agent itself.
    (label, if model_key == agent { label } else { model_key })
}

/// Every figure of a report that is a sum. Returns the raw and printed bytes.
fn add_up(rows: &Rows, snap: &mut StatsSnapshot) -> (usize, usize) {
    let mut total = Counts::default();
    let mut rg_all = Counts::default();
    for (group, counts) in rows {
        total.add(counts);
        if group.rg_all {
            rg_all.add(counts);
        }
        let (agent, model) = report_labels(&group.agent, &group.model_key);
        for bucket in [
            snap.by_cmd.entry(group.cmd.clone()).or_default(),
            snap.by_mode.entry(group.mode.clone()).or_default(),
            snap.by_agent.entry(agent.to_owned()).or_default(),
            snap.by_model.entry(model.to_owned()).or_default(),
            snap.by_lang.entry(group.lang.clone()).or_default(),
        ] {
            bucket.reads += counts.calls;
            bucket.raw_tokens += counts.raw_tokens;
            bucket.out_tokens += counts.out_tokens;
            bucket.misses += counts.misses;
            bucket.wasted_tokens += counts.wasted_tokens;
            bucket.drilldowns += counts.drilldowns;
            bucket.outline_misses += counts.outline_misses;
        }
    }
    snap.events_count = total.calls;
    snap.raw_tokens = total.raw_tokens;
    snap.out_tokens = total.out_tokens;
    snap.misses_count = total.misses;
    snap.wasted_tokens = total.wasted_tokens;
    snap.drilldowns = total.drilldowns;

    snap.gross_saved = snap.raw_tokens as isize - snap.out_tokens as isize;
    snap.net_saved = snap.gross_saved - snap.wasted_tokens as isize;
    snap.gross_pct = pct(snap.gross_saved, snap.raw_tokens);
    snap.net_pct = pct(snap.net_saved, snap.raw_tokens);
    snap.rg_all_calls = rg_all.calls;
    if rg_all.calls > 0 {
        snap.rg_all_raw_share_pct =
            (snap.raw_tokens > 0).then(|| pct(rg_all.raw_tokens as isize, snap.raw_tokens));
        let remaining_raw = snap.raw_tokens - rg_all.raw_tokens;
        if remaining_raw > 0 {
            let remaining_net = snap.net_saved - rg_all.raw_tokens as isize
                + rg_all.out_tokens as isize
                + total.rg_all_retry_waste as isize;
            snap.net_pct_without_rg_all = Some(pct(remaining_net, remaining_raw));
        }
    }
    (total.raw_bytes, total.out_bytes)
}

fn compute_stats(
    cutoff: Option<u64>,
    agent_filter: Option<&str>,
    model_filter: Option<&str>,
    recommend: bool,
    every_record: bool,
) -> StatsLoad {
    let mut cache = ModelTimelineCache::default();
    compute_stats_with_cache(
        cutoff,
        agent_filter,
        model_filter,
        recommend,
        every_record,
        &mut cache,
    )
}

/// `every_record` reads single calls as far back as they are kept, not only recent ones.
fn compute_stats_with_cache(
    cutoff: Option<u64>,
    agent_filter: Option<&str>,
    model_filter: Option<&str>,
    recommend: bool,
    every_record: bool,
    model_cache: &mut ModelTimelineCache,
) -> StatsLoad {
    let now = now_secs();
    let reread_window_secs = crate::config::Config::load().reread_window_secs;
    let keep = crate::config::Config::history_days();
    let today = now / DAY_SECS;
    let recent = today.saturating_sub(keep.map_or(RECENT_DAYS, |days| days.min(RECENT_DAYS)));
    maintain_logs(Wait::UntilFree);
    summarize_days(recent, reread_window_secs, model_cache);
    if let Some(days) = keep {
        expire_records(today.saturating_sub(days));
    }
    let history = read_history(Query {
        cutoff,
        detail_from: if every_record { 0 } else { recent },
        lookback: if recommend { LOOKBACK_DAYS } else { 0 },
    });
    if !history.recorded {
        return StatsLoad::EmptyLog;
    }

    let mut earlier_maps = Vec::new();
    let mut session_starts = BTreeMap::new();
    let mut events: Vec<Event> = Vec::new();
    for event in history.events.iter().flat_map(|events| events.iter()) {
        if recommend && let Some(session) = event.session.as_ref().filter(|id| !id.is_empty()) {
            let start = session_starts
                .entry((event.agent.clone(), session.clone()))
                .or_insert(event.ts);
            *start = (*start).min(event.ts);
        }
        if cutoff.is_none_or(|cutoff| event.ts >= cutoff) {
            events.push(event.clone());
        } else if recommend && event.cmd == "map" {
            earlier_maps.push(event.clone());
        }
    }
    enrich_models_from_sessions(&mut events, model_cache);
    let wanted = |agent: &str, model_key: &str| {
        // Accept the displayed row as well as a specific original caller.
        let (row, model) = report_labels(agent, model_key);
        agent_filter.is_none_or(|af| row == af || agent.to_lowercase() == af)
            && model_filter.is_none_or(|mf| {
                model_key.to_lowercase().contains(mf) || (model != model_key && model.contains(mf))
            })
    };
    events.retain(|e| wanted(&e.agent, &e.model_key()));
    events.sort_by_key(|e| e.ts);

    let mut snap = StatsSnapshot {
        earlier_maps,
        session_starts,
        ..StatsSnapshot::default()
    };
    let mut rows = tally(&events, events.len(), reread_window_secs, &mut snap);
    for (_, totals) in history.totals {
        for (group, counts) in totals {
            if wanted(&group.agent, &group.model_key) {
                rows.entry(group).or_default().add(&counts);
            }
        }
    }
    if rows.is_empty() {
        return StatsLoad::EmptyFiltered;
    }
    let (total_raw_bytes, total_out_bytes) = add_up(&rows, &mut snap);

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
                        let label = short_path(location);
                        if e.cmd == "rg" {
                            label
                        } else {
                            format!("{} · {label}", e.path)
                        }
                    },
                ),
                e.avoidable().1,
                e.out_tokens,
            )
        })
        .collect();

    if recommend {
        let (config, trials) = crate::config::ConfigSnapshot::for_report();
        snap.recommendations =
            collect_recommendations(&events, &snap, &config, &trials).escape_controls();
    }

    StatsLoad::Ready {
        events,
        snap: Box::new(snap),
        raw_bytes: total_raw_bytes,
        out_bytes: total_out_bytes,
    }
}

pub fn load_snapshot(since_secs: Option<u64>, recommend: bool) -> StatsSnapshot {
    let mut cache = ModelTimelineCache::default();
    load_snapshot_with_cache(since_secs, &mut cache, recommend).0
}

pub fn load_snapshot_with_cache(
    since_secs: Option<u64>,
    model_cache: &mut ModelTimelineCache,
    recommend: bool,
) -> (StatsSnapshot, u64) {
    let now = now_secs();
    let cutoff = since_secs.map(|d| now.saturating_sub(d));
    let window = crate::config::Config::load().reread_window_secs;
    let load = compute_stats_with_cache(cutoff, None, None, recommend, false, model_cache);
    // Also periodically pick up changed model timelines and checkout preferences.
    let mut expires = (now + 60).min((now / DAY_SECS + 1) * DAY_SECS);
    let mut snap = match load {
        StatsLoad::Ready { snap, events, .. } => {
            if let (Some(first), Some(window)) = (events.first(), since_secs) {
                expires = expires.min(first.ts.saturating_add(window).saturating_add(1));
            }
            *snap
        }
        _ => StatsSnapshot::default(),
    };
    snap.daily = saved_by_day(now, window);
    snap.advance_chart(now);
    (snap, expires)
}

/// The net tokens saved on each of the last 7 days, oldest first, whatever window is shown.
fn saved_by_day(now: u64, reread_window_secs: u64) -> DailySaved {
    let history = read_history(Query {
        cutoff: Some(now.saturating_sub(7 * DAY_SECS)),
        detail_from: 0,
        lookback: 0,
    });
    let mut events: Vec<Event> = history
        .events
        .iter()
        .flat_map(|events| events.iter())
        .filter(|event| now.saturating_sub(event.ts) < 7 * DAY_SECS)
        .cloned()
        .collect();
    events.sort_by_key(|event| event.ts);
    let mut daily = DailySaved::default();
    for event in &events {
        daily.add(event.ts, event.avoidable().1, event.out_tokens);
    }
    let mut retries = StatsSnapshot::default();
    tally(&events, events.len(), reread_window_secs, &mut retries);
    for miss in &retries.misses {
        daily.add(miss.ts, 0, miss.wasted_tokens);
    }
    for (day, totals) in history.totals {
        // Of a day known only as a whole: it goes where most of it lies
        let noon = day * DAY_SECS + DAY_SECS / 2;
        for counts in totals.values() {
            let spent = counts.out_tokens + counts.wasted_tokens;
            daily.add(noon, counts.raw_tokens, spent);
        }
    }
    daily
}

#[derive(Default)]
struct CachedModelTimeline {
    path: Option<PathBuf>,
    len: u64,
    offset: u64,
    modified: Option<SystemTime>,
    current_ts: u64,
    current_provider: Option<String>,
    timeline: SessionModelTimeline,
    /// When a search last found no transcript, so a deleted session is not searched
    /// for on every refresh
    missing_since: Option<Instant>,
}

impl CachedModelTimeline {
    /// Codex compresses old chats and moves those that you archive.
    fn is_gone(&self) -> bool {
        self.path.as_ref().is_none_or(|path| !path.is_file())
    }
}

const MISSING_SESSION_RETRY: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct ModelTimelineCache {
    entries: BTreeMap<(String, String), CachedModelTimeline>,
    buf: Vec<u8>,
    loaded: bool,
    saved_at: Option<Instant>,
}

/// Saved timelines past this many keep the sessions most recently seen.
const SAVED_TIMELINES: usize = 2000;
/// `trm ui` refreshes every 2 s; saving that often would rewrite the file all day.
const SAVE_EVERY: Duration = Duration::from_secs(60);

impl ModelTimelineCache {
    /// What an earlier run read, so only bytes appended since then are read again.
    /// One line per session: agent, session, path, length, offset, modified, last
    /// timestamp, provider, then timestamp, provider and model per change; tab-separated.
    fn load_saved(&mut self, file: &std::path::Path) {
        let Ok(text) = fs::read_to_string(file) else {
            return;
        };
        for line in text.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() < 8 || !(f.len() - 8).is_multiple_of(3) {
                continue;
            }
            let modified = f[5].split_once('.').and_then(|(secs, nanos)| {
                let nanos = nanos.parse().ok().filter(|n| *n < 1_000_000_000)?;
                let since = Duration::new(secs.parse().ok()?, nanos);
                SystemTime::UNIX_EPOCH.checked_add(since)
            });
            let (Ok(len), Ok(offset), Ok(current_ts)) = (f[3].parse(), f[4].parse(), f[6].parse())
            else {
                continue;
            };
            let Some(timeline) = f[8..]
                .chunks(3)
                .map(|c| Some((c[0].parse().ok()?, c[1].to_string(), c[2].to_string())))
                .collect::<Option<SessionModelTimeline>>()
                // Saved by a version that took a placeholder for a model: read it again
                .filter(|timeline| timeline.iter().all(|(_, _, model)| names_a_model(model)))
            else {
                continue;
            };
            let entry = CachedModelTimeline {
                path: Some(PathBuf::from(f[2])),
                len,
                offset,
                modified,
                current_ts,
                current_provider: (!f[7].is_empty()).then(|| f[7].to_string()),
                timeline,
                missing_since: None,
            };
            self.entries
                .insert((f[0].to_string(), f[1].to_string()), entry);
        }
    }

    fn save(&self, file: &std::path::Path) {
        let mut kept: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, entry)| !entry.timeline.is_empty() || !entry.is_gone())
            .filter_map(|(key, entry)| Some((key, entry, entry.path.as_ref()?.to_str()?)))
            .collect();
        kept.sort_by_key(|(_, entry, _)| std::cmp::Reverse(entry.current_ts));
        let mut out = String::new();
        for ((agent, session), entry, path) in kept.into_iter().take(SAVED_TIMELINES) {
            let modified = entry
                .modified
                .and_then(|m| m.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or_else(
                    || "-".to_string(),
                    |d| format!("{}.{}", d.as_secs(), d.subsec_nanos()),
                );
            let mut fields = vec![
                agent.clone(),
                session.clone(),
                path.to_string(),
                entry.len.to_string(),
                entry.offset.to_string(),
                modified,
                entry.current_ts.to_string(),
                entry.current_provider.clone().unwrap_or_default(),
            ];
            for (ts, provider, model) in &entry.timeline {
                fields.extend([ts.to_string(), provider.clone(), model.clone()]);
            }
            // A field holding the separators cannot be read back: that session is read again
            if fields.iter().any(|f| f.contains(['\t', '\n', '\r'])) {
                continue;
            }
            out.push_str(&fields.join("\t"));
            out.push('\n');
        }
        if let Some(dir) = file.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = crate::install::atomic_write_mode(file, out.as_bytes(), 0o600);
    }
}

fn enrich_models_from_sessions(events: &mut [Event], cache: &mut ModelTimelineCache) {
    enrich_models_with(&Homes::find(), &model_cache_path(), events, cache);
}

/// Where the timelines are saved between runs. They name sessions and transcripts.
pub(super) fn model_cache_path() -> PathBuf {
    crate::config::Config::home_dir().join(".cache/trm/model-timelines-v1")
}

fn enrich_models_with(
    homes: &Homes,
    saved: &std::path::Path,
    events: &mut [Event],
    cache: &mut ModelTimelineCache,
) {
    if !std::mem::replace(&mut cache.loaded, true) {
        cache.load_saved(saved);
    }
    let mut refreshed: HashSet<(String, String)> = HashSet::new();
    let mut changed = false;

    for e in events.iter_mut() {
        if e.model != "unknown" {
            continue;
        }
        let Some(ref sid) = e.session else {
            continue;
        };
        let key = (e.agent.clone(), sid.clone());
        let entry = cache.entries.entry(key.clone()).or_default();
        // Without its transcript, only the part that was read is known
        let known = !entry.timeline.is_empty() && e.ts <= entry.current_ts;
        if !refreshed.contains(&key) && !(known && entry.is_gone()) {
            refreshed.insert(key);
            changed |= refresh_model_timeline(homes, &e.agent, sid, entry, &mut cache.buf);
        }
        if !known && entry.missing_since.is_some() {
            continue;
        }
        if let Some((prov, model)) = pick_model_at_ts(&entry.timeline, e.ts) {
            e.provider = prov.clone();
            e.model = model.clone();
        }
    }
    if changed && cache.saved_at.is_none_or(|at| at.elapsed() >= SAVE_EVERY) {
        cache.save(saved);
        cache.saved_at = Some(Instant::now());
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

fn resolve_session_transcript_path(
    homes: &Homes,
    agent: &str,
    session_id: &str,
) -> Option<PathBuf> {
    match agent {
        "agy" | "antigravity" => ["antigravity-cli", "antigravity"]
            .into_iter()
            .map(|client| {
                homes
                    .user
                    .join(".gemini")
                    .join(client)
                    .join("brain")
                    .join(session_id)
                    .join(".system_generated/logs/transcript.jsonl")
            })
            .find(|path| path.is_file()),
        "copilot" => {
            let p = homes
                .user
                .join(".copilot")
                .join("session-state")
                .join(session_id)
                .join("events.jsonl");
            p.exists().then_some(p)
        }
        "codex" => ["sessions", "archived_sessions"]
            .iter()
            .find_map(|folder| find_file_containing(&homes.codex.join(folder), session_id)),
        "claude" => find_file_containing(&homes.claude.join("projects"), session_id),
        "pi" => find_file_containing(
            &homes.user.join(".pi").join("agent").join("sessions"),
            session_id,
        ),
        _ => None,
    }
}

fn refresh_model_timeline(
    homes: &Homes,
    agent: &str,
    session_id: &str,
    entry: &mut CachedModelTimeline,
    buf: &mut Vec<u8>,
) -> bool {
    if entry.is_gone() {
        if entry
            .missing_since
            .is_some_and(|since| since.elapsed() < MISSING_SESSION_RETRY)
        {
            return false;
        }
        let Some(path) = resolve_session_transcript_path(homes, agent, session_id) else {
            entry.missing_since = Some(Instant::now());
            return false;
        };
        entry.path = Some(path);
        entry.len = 0;
        entry.offset = 0;
        entry.modified = None;
        entry.current_ts = 0;
        entry.current_provider = None;
        entry.timeline.clear();
    }
    entry.missing_since = None;
    let Some(path) = entry.path.as_deref() else {
        return false;
    };
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let len = meta.len();
    let modified = meta.modified().ok();
    if len == entry.len && modified == entry.modified {
        return false;
    }
    // Shorter than what was read, or the same length yet changed: rewritten
    if len < entry.offset || len <= entry.len {
        entry.offset = 0;
        entry.current_ts = 0;
        entry.current_provider = None;
        entry.timeline.clear();
    }
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    if entry.offset > 0 && file.seek(SeekFrom::Start(entry.offset)).is_err() {
        entry.offset = 0;
        entry.current_ts = 0;
        entry.current_provider = None;
        entry.timeline.clear();
        if file.seek(SeekFrom::Start(0)).is_err() {
            return false;
        }
    }
    let mut reader = BufReader::with_capacity(256 * 1024, file);
    loop {
        buf.clear();
        let Ok(n) = reader.read_until(b'\n', buf) else {
            break;
        };
        if n == 0 {
            break;
        }
        // A line still being written may hold the model before its provider
        if !buf.ends_with(b"\n") {
            break;
        }
        let line_bytes = &buf[..buf.len() - 1];
        let line_bytes = line_bytes.strip_suffix(b"\r").unwrap_or(line_bytes);
        scan_model_timeline_line(line_bytes, entry);
        entry.offset += n as u64;
    }
    entry.len = len;
    entry.modified = modified;
    true
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    if needle.len() > haystack.len() {
        return None;
    }
    let mut pos = 0;
    let limit = haystack.len() - needle.len();
    while pos <= limit {
        let rel = haystack[pos..=limit].iter().position(|&b| b == first)?;
        let at = pos + rel;
        if haystack[at..at + needle.len()] == *needle {
            return Some(at);
        }
        pos = at + 1;
    }
    None
}

fn find_json_str_value_bytes(line: &[u8], key_quoted: &[u8]) -> Option<String> {
    // An earlier mention may be a value, or a key with a non-string value: look on
    let mut from = 0;
    while let Some(rel) = find_bytes(&line[from..], key_quoted) {
        from += rel + key_quoted.len();
        if let Some(value) = json_str_value_at(line, from) {
            return Some(value);
        }
    }
    None
}

/// The string value after a key that ends right before `i`, if `: "…"` follows.
fn json_str_value_at(line: &[u8], mut i: usize) -> Option<String> {
    while i < line.len() && line[i].is_ascii_whitespace() {
        i += 1;
    }
    if line.get(i) != Some(&b':') {
        return None;
    }
    i += 1;
    while i < line.len() && line[i].is_ascii_whitespace() {
        i += 1;
    }
    if line.get(i) != Some(&b'"') {
        return None;
    }
    // Parse only up to the closing quote so we never UTF-8 validate a multi-MB line.
    let mut end = i + 1;
    while end < line.len() {
        match line[end] {
            b'\\' => end += 2,
            b'"' => {
                end += 1;
                break;
            }
            _ => end += 1,
        }
    }
    let slice = std::str::from_utf8(&line[i..end.min(line.len())]).ok()?;
    let (val, _) = crate::json::JsonParser::parse_string_at(slice, 0)?;
    Some(val)
}

fn scan_model_timeline_line(line: &[u8], entry: &mut CachedModelTimeline) {
    if let Some(ts_str) = find_json_str_value_bytes(line, b"\"timestamp\"")
        .or_else(|| find_json_str_value_bytes(line, b"\"created_at\""))
        && let Some(secs) = crate::audit::parse_iso8601_utc(&ts_str)
    {
        entry.current_ts = secs;
    }
    // Single pre-check covers both `"model"` and `"model_provider_id"`.
    if find_bytes(line, b"\"model").is_none() {
        return;
    }
    if let Some(p) = find_json_str_value_bytes(line, b"\"model_provider_id\"")
        && !p.is_empty()
    {
        entry.current_provider = Some(p.to_lowercase());
    }
    if let Some(m) = find_json_str_value_bytes(line, b"\"model\"")
        && names_a_model(&m)
    {
        let (prov, model) = if let Some((p, rest)) = m.split_once('/') {
            (
                entry
                    .current_provider
                    .clone()
                    .unwrap_or_else(|| p.to_lowercase()),
                rest.to_string(),
            )
        } else {
            let prov = entry
                .current_provider
                .clone()
                .unwrap_or_else(|| infer_provider(&m));
            (prov, m)
        };
        let changed = entry
            .timeline
            .last()
            .is_none_or(|(_, lp, lm)| *lp != prov || *lm != model);
        if changed {
            entry.timeline.push((entry.current_ts, prov, model));
        }
    }
}

/// Claude Code writes `<synthetic>` for messages that it made itself.
fn names_a_model(model: &str) -> bool {
    !model.is_empty() && model != "unknown" && !model.starts_with('<')
}

fn find_file_containing(dir: &std::path::Path, needle: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        // The entry's own type: a symlinked folder could loop back
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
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

pub(crate) fn format_agent_model(agent: &str, model_key: &str) -> String {
    if model_key.is_empty() || model_key == "unknown" || model_key == agent {
        agent.to_string()
    } else {
        format!("{agent} ({model_key})")
    }
}

/// A logged path or command as reports show it.
fn short_path(p: &str) -> String {
    let short = env::var("HOME")
        .ok()
        .and_then(|home| home_relative(p, &home));
    crate::style::escape_controls(short.as_deref().unwrap_or(p))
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
fn recommendation_texts_escape_control_characters() {
    let evil = || "m\u{1b}[8m\n".to_string();
    let item = || Recommendation {
        title: evil(),
        evidence: evil(),
        next_step: Some(evil()),
        action: None,
    };
    let report = RecommendationReport {
        actions: vec![item()],
        working_well: vec![item()],
        collecting: vec![evil()],
        completed: vec![evil()],
    }
    .escape_controls();
    let text = format!("{report:?}");
    // Debug output doubles the backslash of text that is already escaped
    assert_eq!(text.matches(r"m\\u{1b}[8m\\n").count(), 8, "{text}");
}

#[test]
fn format_agent_model_includes_resolved_model_only() {
    assert_eq!(
        format_agent_model("codex", "openai/gpt-6.3-astra"),
        "codex (openai/gpt-6.3-astra)"
    );
    assert_eq!(format_agent_model("codex", "codex"), "codex");
    assert_eq!(format_agent_model("codex", "unknown"), "codex");
    assert_eq!(format_agent_model("codex", ""), "codex");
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

#[cfg(test)]
mod cache_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn model_timelines_survive_between_runs() {
        let dir = env::temp_dir().join(format!("trm_model_saved_{}", std::process::id()));
        let homes = Homes::usual(dir.clone());
        let _ = fs::remove_dir_all(&dir);
        let sessions = dir.join(".codex/sessions");
        fs::create_dir_all(&sessions).unwrap();
        let file = sessions.join("rollout-saved-sid.jsonl");
        fs::write(
            &file,
            "{\"timestamp\":\"2026-12-18T00:00:00Z\",\"model_provider_id\":\"openrouter\",\"model\":\"gpt-5\"}\n",
        )
        .unwrap();
        let saved = dir.join("cache/model-timelines");
        let event = || {
            parse_event(r#"{"ts":1797552100,"agent":"codex","session":"saved-sid","cmd":"read","path":"a","lang":"rust","req_mode":"auto","eff_mode":"raw","raw_bytes":1,"out_bytes":1,"raw_tokens":1,"out_tokens":1}"#).unwrap()
        };
        let mut first = vec![event()];
        enrich_models_with(
            &homes,
            &saved,
            &mut first,
            &mut ModelTimelineCache::default(),
        );
        assert_eq!(
            (first[0].provider.as_str(), first[0].model.as_str()),
            ("openrouter", "gpt-5")
        );

        // A later run starts from what was saved, not from the start of the transcript
        let mut later = ModelTimelineCache::default();
        later.load_saved(&saved);
        let entry = &later.entries[&("codex".to_string(), "saved-sid".to_string())];
        assert_eq!(entry.offset, fs::metadata(&file).unwrap().len());
        assert_eq!(entry.timeline.len(), 1);
        let mut events = vec![event()];
        enrich_models_with(&homes, &saved, &mut events, &mut later);
        assert_eq!(events[0].model, "gpt-5");

        // A long-running process such as `trm ui` saves at most once a minute
        let append = |model: &str| {
            let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
            writeln!(
                f,
                "{{\"model_provider_id\":\"openai\",\"model\":\"{model}\"}}"
            )
            .unwrap();
        };
        append("gpt-6");
        enrich_models_with(&homes, &saved, &mut [event()], &mut later);
        let before = fs::read_to_string(&saved).unwrap();
        assert!(before.contains("gpt-6"));
        append("gpt-7");
        enrich_models_with(&homes, &saved, &mut [event()], &mut later);
        assert_eq!(fs::read_to_string(&saved).unwrap(), before);

        let _ = fs::remove_dir_all(&dir);
    }

    /// Codex compresses old chats and moves those that you archive.
    #[test]
    fn models_stay_known_when_the_transcript_goes() {
        let dir = env::temp_dir().join(format!("trm_model_gone_{}", std::process::id()));
        let homes = Homes::usual(dir.clone());
        let _ = fs::remove_dir_all(&dir);
        let (sessions, archived) = (
            dir.join(".codex/sessions"),
            dir.join(".codex/archived_sessions"),
        );
        fs::create_dir_all(&sessions).unwrap();
        fs::create_dir_all(&archived).unwrap();
        let file = sessions.join("rollout-gone-sid.jsonl");
        // 1797552000, and ten minutes later
        let text = "{\"timestamp\":\"2026-12-18T00:00:00Z\",\"model\":\"gpt-5\"}\n{\"timestamp\":\"2026-12-18T00:10:00Z\"}\n";
        fs::write(&file, text).unwrap();
        let saved = dir.join("cache/model-timelines");
        // Each run starts from what was saved
        let model_at = |ts: u64, saved: &std::path::Path| {
            let mut events = [parse_event(&format!(r#"{{"ts":{ts},"agent":"codex","session":"gone-sid","cmd":"read","path":"a","lang":"rust","req_mode":"auto","eff_mode":"raw","raw_bytes":1,"out_bytes":1,"raw_tokens":1,"out_tokens":1}}"#)).unwrap()];
            let mut cache = ModelTimelineCache::default();
            enrich_models_with(&homes, saved, &mut events, &mut cache);
            cache.save(saved);
            events[0].model.clone()
        };
        assert_eq!(model_at(1_797_552_100, &saved), "gpt-5");

        fs::rename(&file, sessions.join("rollout-gone-sid.jsonl.zst")).unwrap();
        for _ in 0..2 {
            assert_eq!(model_at(1_797_552_100, &saved), "gpt-5");
        }
        // After the part that was read, the model can have changed
        assert_eq!(model_at(1_797_559_000, &saved), "unknown");
        assert_eq!(model_at(1_797_552_100, &saved), "gpt-5");

        // An archived chat is read where it is now, also the first time
        let newer = text.replace("gpt-5", "gpt-6").replace("00:10", "03:00");
        fs::write(archived.join("rollout-gone-sid.jsonl"), newer).unwrap();
        assert_eq!(model_at(1_797_559_000, &saved), "gpt-6");
        assert_eq!(model_at(1_797_552_100, &dir.join("new")), "gpt-6");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn model_fields_after_a_non_string_mention_are_found() {
        for line in [
            r#"{"payload":{"model":null},"timestamp":"2026-12-18T00:00:00Z","model":"gpt-5"}"#,
            r#"{"args":["model"],"timestamp":"2026-12-18T00:00:00Z","model":"gpt-5"}"#,
        ] {
            let mut entry = CachedModelTimeline::default();
            scan_model_timeline_line(line.as_bytes(), &mut entry);
            assert_eq!(entry.timeline.len(), 1, "{line}");
            assert_eq!(entry.timeline[0].2, "gpt-5", "{line}");
            assert!(entry.current_ts > 0, "{line}");
        }
        let line = br#"{"note":""timestamp" is below","timestamp":"2026-12-18T00:00:00Z"}"#;
        let mut entry = CachedModelTimeline::default();
        scan_model_timeline_line(line, &mut entry);
        assert!(entry.current_ts > 0);
    }

    #[test]
    fn half_written_lines_add_nothing_to_the_model_timeline() {
        let dir = env::temp_dir().join(format!("trm_model_partial_{}", std::process::id()));
        let homes = Homes::usual(dir.clone());
        let sessions = dir.join(".codex/sessions");
        fs::create_dir_all(&sessions).unwrap();
        let file = sessions.join("rollout-part-sid.jsonl");
        fs::write(
            &file,
            r#"{"timestamp":"2026-12-18T00:00:00Z","model":"gpt-5""#,
        )
        .unwrap();
        let mut cache = ModelTimelineCache::default();
        let mut entry = CachedModelTimeline::default();
        refresh_model_timeline(&homes, "codex", "part-sid", &mut entry, &mut cache.buf);
        assert!(entry.timeline.is_empty(), "{:?}", entry.timeline);
        let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
        writeln!(f, r#","model_provider_id":"openrouter"}}"#).unwrap();
        drop(f);
        refresh_model_timeline(&homes, "codex", "part-sid", &mut entry, &mut cache.buf);
        assert_eq!(entry.timeline.len(), 1, "{:?}", entry.timeline);
        assert_eq!(entry.timeline[0].1, "openrouter");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_session_transcripts_are_not_searched_on_every_refresh() {
        let dir = env::temp_dir().join(format!("trm_model_missing_{}", std::process::id()));
        let homes = Homes::usual(dir.clone());
        let sessions = dir.join(".codex/sessions");
        fs::create_dir_all(&sessions).unwrap();
        let mut cache = ModelTimelineCache::default();
        let mut entry = CachedModelTimeline::default();
        refresh_model_timeline(&homes, "codex", "late-sid", &mut entry, &mut cache.buf);
        assert!(entry.path.is_none());
        // Appearing right after the miss, it is found once the miss has aged
        fs::write(
            sessions.join("rollout-late-sid.jsonl"),
            "{\"timestamp\":\"2026-12-18T00:00:00Z\",\"model\":\"gpt-5\"}\n",
        )
        .unwrap();
        refresh_model_timeline(&homes, "codex", "late-sid", &mut entry, &mut cache.buf);
        assert!(entry.path.is_none());
        entry.missing_since = entry.missing_since.map(|t| t - MISSING_SESSION_RETRY);
        refresh_model_timeline(&homes, "codex", "late-sid", &mut entry, &mut cache.buf);
        assert_eq!(entry.timeline.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn model_timeline_cache_handles_append_partial_line_and_truncation() {
        let dir = env::temp_dir().join(format!("trm_model_cache_test_{}", std::process::id()));
        let homes = Homes::usual(dir.clone());
        let sessions = dir.join(".codex/sessions/2026/12/18");
        fs::create_dir_all(&sessions).unwrap();
        let file = sessions.join("rollout-test-sid.jsonl");

        // Initial complete line + partial line without trailing newline.
        let line1 = r#"{"timestamp":"2026-12-18T00:00:00Z","model":"gpt-5"}"#;
        let partial_prefix = r#"{"timestamp":"2026-12-18T00:01:00Z","model":"gpt-5-"#;
        fs::write(&file, format!("{line1}\n{partial_prefix}")).unwrap();

        let mut cache = ModelTimelineCache::default();
        let entry = cache
            .entries
            .entry(("codex".into(), "test-sid".into()))
            .or_default();
        refresh_model_timeline(&homes, "codex", "test-sid", entry, &mut cache.buf);
        assert_eq!(entry.timeline.len(), 1);
        assert_eq!(entry.timeline[0].2, "gpt-5");
        assert_eq!(entry.offset, (line1.len() + 1) as u64);

        // Finish the partial line and append a third line.
        let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
        writeln!(f, r#"mini"}}"#).unwrap();
        writeln!(
            f,
            r#"{{"timestamp":"2026-12-18T00:02:00Z","model":"gpt-5-mini"}}"#
        )
        .unwrap();
        drop(f);

        refresh_model_timeline(&homes, "codex", "test-sid", entry, &mut cache.buf);
        assert_eq!(entry.timeline.len(), 2);
        assert_eq!(entry.timeline[0].2, "gpt-5");
        assert_eq!(entry.timeline[1].2, "gpt-5-mini");

        // Truncate/replace the file with a shorter timeline.
        fs::write(
            &file,
            "{\"timestamp\":\"2026-12-18T00:03:00Z\",\"model\":\"o3\"}\n",
        )
        .unwrap();
        refresh_model_timeline(&homes, "codex", "test-sid", entry, &mut cache.buf);
        assert_eq!(entry.timeline.len(), 1);
        assert_eq!(entry.timeline[0].2, "o3");

        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod daily_tests {
    use super::*;

    #[test]
    fn a_day_that_cost_more_than_it_saved_shows_nothing_saved() {
        let now = 1_797_552_100;
        let mut daily = DailySaved::default();
        for (days, raw, out) in [
            (8, 900, 0),
            (7, 900, 0),
            (6, 70, 0),
            (1, 500, 100),
            (1, 100, 1000),
            (0, 500, 100),
            (0, 10, 30),
        ] {
            daily.add(now - days * DAY_SECS, raw, out);
        }
        assert_eq!(daily.bars(now), [70, 0, 0, 0, 0, 0, 380]);
        assert_eq!(daily.bars(now + DAY_SECS - 1), daily.bars(now));
        assert_eq!(daily.bars(now + DAY_SECS), [0, 0, 0, 0, 0, 380, 0]);
    }
}
