use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use crate::audit::{collect_jsonl_files, parse_iso8601_utc};
use crate::config::Config;
use crate::json::JsonParser;
use crate::telemetry::{Event, TrimMiss};

const EARLY_TURNS: usize = 3;

struct Turn {
    start: u64,
    end: Option<u64>,
    segment: usize,
    replayable: bool,
}

fn read_turns(
    path: &Path,
    sessions: &HashSet<&str>,
    buf: &mut Vec<u8>,
) -> Option<(String, Vec<Turn>)> {
    let mut id = None;
    let mut turns: Vec<Turn> = Vec::new();
    let mut active = None;
    let mut segment = 0;
    let mut reader = BufReader::with_capacity(256 * 1024, File::open(path).ok()?);
    loop {
        buf.clear();
        if reader.read_until(b'\n', buf).ok()? == 0 {
            break;
        }
        // Binary tool output in one line says nothing about turns
        let Ok(line) = std::str::from_utf8(buf) else {
            continue;
        };
        if ![
            "session_meta",
            "task_started",
            "task_complete",
            "turn_aborted",
            "compacted",
            "context_compacted",
        ]
        .iter()
        .any(|kind| line.contains(kind))
        {
            continue;
        }
        let Ok(row) = JsonParser::parse(line.trim_end()) else {
            continue;
        };
        let kind = row.get("type").and_then(|v| v.as_str());
        let payload = row.get("payload");
        let field = |key| payload.and_then(|v| v.get(key)).and_then(|v| v.as_str());
        let ts = row
            .get("timestamp")
            .and_then(|v| v.as_str())
            .and_then(parse_iso8601_utc);
        match (kind, field("type")) {
            (Some("session_meta"), _) => {
                let session = field("id").or_else(|| field("session_id"))?;
                if !sessions.contains(session) {
                    return None;
                }
                id = Some(session.to_owned());
            }
            (Some("event_msg"), Some("task_started")) => {
                let attribution = payload.and_then(|v| v.get("turn_attribution"));
                let trigger = attribution
                    .and_then(|v| v.get("turn_trigger"))
                    .and_then(|v| v.as_str());
                if trigger.is_some_and(|trigger| trigger != "user") {
                    continue;
                }
                active = field("turn_id").map(str::to_owned);
                turns.push(Turn {
                    start: ts.unwrap_or(u64::MAX),
                    end: None,
                    segment,
                    replayable: true,
                });
            }
            (Some("event_msg"), Some("task_complete" | "turn_aborted"))
                if active
                    .as_deref()
                    .is_some_and(|id| Some(id) == field("turn_id")) =>
            {
                turns.last_mut()?.end = ts;
                active = None;
            }
            (Some("compacted"), _) | (Some("event_msg"), Some("context_compacted")) => {
                segment = turns.len();
                if active.is_some() {
                    turns.last_mut()?.replayable = false;
                }
            }
            _ => {}
        }
    }
    Some((id?, turns))
}

fn position(turns: &[Turn], ts: u64) -> Option<(usize, usize)> {
    // Events carry whole seconds. Exclude seconds that touch a boundary.
    let mut matches = turns
        .iter()
        .enumerate()
        .filter(|(_, turn)| turn.start < ts && turn.end.is_some_and(|end| ts < end));
    let (index, turn) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let remaining = if turn.replayable {
        turns[index + 1..]
            .iter()
            .take_while(|next| next.segment == turn.segment)
            .count()
    } else {
        0
    };
    Some((index + 1, remaining))
}

#[derive(Default)]
pub(crate) struct TurnSavings {
    pub events: usize,
    pub matched: usize,
    pub gross: i64,
    pub matched_gross: i64,
    pub early_gross: i64,
    pub replay: i64,
    positive: i64,
    matched_positive: i64,
    early_positive: i64,
    pub early_events: HashSet<usize>,
    pub leaks: Vec<(usize, usize, usize)>,
}

impl TurnSavings {
    pub fn collect(events: &[Event], misses: &[TrimMiss]) -> Self {
        let sessions: HashSet<_> = events
            .iter()
            .filter(|e| e.agent == "codex")
            .filter_map(|e| e.session.as_deref())
            .collect();
        let mut timelines = HashMap::new();
        if !sessions.is_empty() {
            let mut files = Vec::new();
            match std::env::var("TRM_AUDIT_DIR") {
                Ok(custom) => {
                    if let Some(dir) = custom.strip_prefix("codex:") {
                        collect_jsonl_files(Path::new(dir), None, &mut files);
                    }
                }
                Err(_) => collect_jsonl_files(
                    &Config::home_dir().join(".codex/sessions"),
                    None,
                    &mut files,
                ),
            }
            let mut buf = Vec::new();
            for path in files {
                // Codex names each rollout after its session, so skip others unopened
                let name = path.file_name().map(|n| n.to_string_lossy());
                if !name.is_some_and(|name| sessions.iter().any(|s| name.contains(s))) {
                    continue;
                }
                if let Some((id, turns)) = read_turns(&path, &sessions, &mut buf) {
                    // Multiple transcripts for the same session are ambiguous.
                    timelines
                        .entry(id)
                        .and_modify(|v| *v = None)
                        .or_insert(Some(turns));
                }
            }
        }
        let locate = |agent: &str, session: Option<&str>, ts| {
            if agent != "codex" {
                return None;
            }
            position(timelines.get(session?)?.as_ref()?, ts)
        };
        let mut summary = Self {
            events: events.len(),
            ..Self::default()
        };
        for (index, e) in events.iter().enumerate() {
            let saved = e.raw_tokens as i64 - e.out_tokens as i64;
            summary.gross += saved;
            summary.positive += saved.max(0);
            if let Some((turn, remaining)) = locate(&e.agent, e.session.as_deref(), e.ts) {
                summary.matched += 1;
                summary.matched_gross += saved;
                summary.matched_positive += saved.max(0);
                if turn <= EARLY_TURNS {
                    summary.early_gross += saved;
                    summary.early_positive += saved.max(0);
                    summary.early_events.insert(index);
                }
                summary.replay = summary
                    .replay
                    .saturating_add(saved.saturating_mul(remaining as i64));
            }
        }
        for (index, miss) in misses.iter().enumerate() {
            if let Some((_, remaining)) = locate(&miss.agent, miss.session.as_deref(), miss.ts) {
                let impact = miss.wasted_tokens.saturating_mul(remaining);
                if impact > 0 {
                    summary.leaks.push((index, remaining, impact));
                }
            }
        }
        summary
            .leaks
            .sort_by_key(|&(_, _, impact)| std::cmp::Reverse(impact));
        summary
    }

    pub fn json(&self) -> String {
        let early_share = percent(self.early_positive, self.matched_positive)
            .map_or_else(|| "null".into(), |share| format!("{share:.1}"));
        let savings_coverage = percent(self.matched_positive, self.positive)
            .map_or_else(|| "null".into(), |share| format!("{share:.1}"));
        format!(
            "{{\"events\":{},\"matched_events\":{},\"gross_saved_tokens\":{},\"matched_gross_saved_tokens\":{},\"early_gross_saved_tokens\":{},\"early_turns\":{},\"modeled_replay_tokens\":{},\"early_savings_share_pct\":{early_share},\"savings_coverage_pct\":{savings_coverage}}}",
            self.events,
            self.matched,
            self.gross,
            self.matched_gross,
            self.early_gross,
            EARLY_TURNS,
            self.replay
        )
    }
}

fn percent(part: i64, total: i64) -> Option<f64> {
    (total > 0).then_some(part as f64 * 100.0 / total as f64)
}

pub(crate) fn render(summary: &crate::json::JsonValue) -> String {
    let n = |key| summary.get(key).and_then(|v| v.as_i64()).unwrap_or(0);
    let share = |key| {
        summary
            .get(key)
            .and_then(|v| v.as_f64())
            .map_or_else(|| "n/a".into(), |share| format!("{share:.1}%"))
    };
    format!(
        "Turn savings:\n  Matched events         {} of {} ({} of positive estimated savings)\n  First {} turns          {} of matched positive estimated savings\n  Modeled replay impact  {} tokens (observed later turns, before caching discounts)\n",
        n("matched_events"),
        n("events"),
        share("savings_coverage_pct"),
        n("early_turns"),
        share("early_savings_share_pct"),
        crate::style::fmt_compact_signed(n("modeled_replay_tokens") as isize)
    )
}
