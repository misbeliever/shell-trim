use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::path::Path;

use super::shell::{
    classify_shell_command, explicit_trm_telemetry_cmd, ls_prints_the_same, piped_kind,
    runs_by_name, runs_exact, shell_words,
};
use super::{AuditBucket, BypassSample, Call, ReadCmdKind};

/// The fingerprint `trm` logged if this call ran as a search in `cwd`. The command
/// goes through the hook rewrite and trm's own parser; anything the shell expands
/// differently gives another value, so the call stays uncredited.
fn search_identity(sub_cmd: &str, cwd: &str) -> Option<String> {
    let command =
        crate::hook::rewrite_shell_command(sub_cmd).unwrap_or_else(|| sub_cmd.to_string());
    let words = shell_words(&command);
    let trm = words
        .iter()
        .position(|w| w.rsplit('/').next() == Some("trm"))?;
    let Ok(crate::cli::Command::Search(search)) = crate::cli::parse(&words[trm + 1..]) else {
        return None;
    };
    let engine = if search.grep { "grep" } else { "rg" };
    crate::telemetry::logged_search_fingerprint(Path::new(cwd), engine, &search.rg_args)
}

fn event_matches_sub_cmd(
    expected_cmd: &str,
    identity: &str,
    sub_cmd: &str,
    cwd: Option<&str>,
) -> bool {
    let words = shell_words(sub_cmd);
    let mut idx = 0;
    while idx < words.len() {
        let w = words[idx].as_str();
        if (w.contains('=') && !w.starts_with('-')) || matches!(w, "env" | "command" | "time") {
            idx += 1;
        } else {
            break;
        }
    }
    let program = |at: usize| words.get(at).and_then(|word| word.rsplit('/').next());
    if matches!(program(idx), Some("trm" | "strm")) {
        idx += 1;
    }
    let args = words.get(idx + 1..).unwrap_or(&[]);
    match expected_cmd {
        "rg" => cwd
            .and_then(|cwd| search_identity(sub_cmd, cwd))
            .is_some_and(|expected| expected == identity),
        "git" | "cargo" | "swift" => identity
            .split_once(':')
            .is_none_or(|(_, sub)| sub.is_empty() || args.iter().any(|a| a == sub)),
        // `ls` or `find`, then its arguments
        "fs" => identity.split(':').next() == program(idx),
        _ => true,
    }
}

/// Telemetry events by `(session, command)`, each list in time order.
pub(super) type HookEvents = HashMap<(String, String), Vec<(u64, String)>>;

/// An event is recorded when a run ends. How long after its call that may be, if the
/// transcript does not say when the call ended.
const EVENT_WINDOW_SECS: u64 = 60;

/// The events that could be the record of this command, earliest first. Never one
/// from before the call or after its end, which would belong to another command.
fn matching_events<'a>(
    events: &'a HookEvents,
    sessions: &[String],
    expected_cmd: &str,
    sub_cmd: &str,
    cwd: Option<&str>,
    call_ts: u64,
    latest: u64,
) -> Vec<(&'a (String, String), usize)> {
    let mut found = Vec::new();
    for session in sessions {
        let key = (session.clone(), expected_cmd.to_string());
        let Some((key, entries)) = events.get_key_value(&key) else {
            continue;
        };
        let first = entries.partition_point(|(t, _)| *t < call_ts);
        for (at, (t, identity)) in entries.iter().enumerate().skip(first) {
            if *t > latest {
                break;
            }
            if event_matches_sub_cmd(expected_cmd, identity, sub_cmd, cwd) {
                found.push((*t, key, at));
            }
        }
    }
    found.sort_by_key(|&(t, ..)| t);
    found.into_iter().map(|(_, key, at)| (key, at)).collect()
}

/// Give each item at most one event it wants, and each event to at most one item, so
/// that as many items as possible get one. Earlier items are served first and never
/// lose theirs, though it may be exchanged for another they want.
pub(super) fn assign<E: Copy + Eq + Hash>(wants: &[Vec<E>]) -> Vec<bool> {
    let mut holder: HashMap<E, usize> = HashMap::new();
    let mut held: Vec<Option<E>> = vec![None; wants.len()];
    for start in 0..wants.len() {
        // Search for a free event, moving holders to others they want
        let mut reached: HashMap<E, usize> = HashMap::new();
        let mut queue = VecDeque::from([start]);
        'search: while let Some(item) = queue.pop_front() {
            for &event in &wants[item] {
                if reached.contains_key(&event) {
                    continue;
                }
                reached.insert(event, item);
                if let Some(&other) = holder.get(&event) {
                    queue.push_back(other);
                    continue;
                }
                let mut free = event;
                loop {
                    let taker = reached[&free];
                    holder.insert(free, taker);
                    match held[taker].replace(free) {
                        Some(given_up) => free = given_up,
                        None => break 'search,
                    }
                }
            }
        }
    }
    held.iter().map(Option::is_some).collect()
}

/// What a command counts as, if the hook rewrote it and left this telemetry.
fn hooked_form(kind: ReadCmdKind) -> Option<(&'static str, ReadCmdKind)> {
    Some(match kind {
        ReadCmdKind::Cat | ReadCmdKind::Head | ReadCmdKind::Tail | ReadCmdKind::SedRead => {
            ("read", ReadCmdKind::TrmRead)
        }
        ReadCmdKind::Rg | ReadCmdKind::Grep => ("rg", ReadCmdKind::TrmRg),
        ReadCmdKind::Ls | ReadCmdKind::Find => ("fs", ReadCmdKind::TrmFs),
        ReadCmdKind::Git => ("git", ReadCmdKind::TrmGit),
        ReadCmdKind::Swift => ("swift", ReadCmdKind::TrmBuild),
        ReadCmdKind::Cargo => ("cargo", ReadCmdKind::TrmBuild),
        _ => return None,
    })
}

/// Agents whose commands `trm hook` can rewrite.
pub(super) fn has_hook(agent: &str) -> bool {
    matches!(agent, "agy" | "antigravity" | "claude")
}

/// The `(call, segment)` pairs the hook turned into `trm` runs. All calls take part,
/// counted or not, so that none is credited with another's event.
pub(super) fn hooked_segments(calls: &[Call], events: &HookEvents) -> HashSet<(usize, usize)> {
    // (whether it needs the hook, whether only an older hook rewrote it, its last moment,
    // when, which segment) and the events it could be
    let mut wanting = Vec::new();
    let claude_functions = crate::hook::claude_functions();
    for (index, call) in calls.iter().enumerate() {
        let (true, Some(call_ts)) = (has_hook(&call.agent), call.ts) else {
            continue;
        };
        let latest = call
            .end
            .filter(|&end| end >= call_ts)
            .unwrap_or_else(|| call_ts.saturating_add(EVENT_WINDOW_SECS));
        for (part, segment) in classify_shell_command(&call.cmd).iter().enumerate() {
            let (kind, sub_cmd) = (&segment.kind, &segment.cmd);
            // The hook leaves a pipeline alone, and a saved run logs nothing
            if segment.piped.is_some() || segment.saved {
                continue;
            }
            // Explicit `trm` calls claim first, so one can never mask a nearby bypass
            let (needs_hook, expected_cmd) =
                if let Some(cmd) = explicit_trm_telemetry_cmd(*kind, sub_cmd) {
                    (false, cmd)
                } else if let Some((cmd, _)) = hooked_form(*kind)
                    // Both the full command and this segment must be rewritable
                    && crate::hook::rewrite_shell_command(&call.cmd).is_some()
                    && crate::hook::rewrite_shell_command(sub_cmd).is_some()
                {
                    (true, cmd)
                } else {
                    continue;
                };
            let found = matching_events(
                events,
                &call.sessions,
                expected_cmd,
                sub_cmd,
                call.cwd.as_deref(),
                call_ts,
                latest,
            );
            if !found.is_empty() {
                // The hook leaves Claude's own `find` alone, so it claims last: the event may
                // be that of `/usr/bin/find` after it
                let older_hook =
                    needs_hook && call.agent == "claude" && runs_by_name(sub_cmd, claude_functions);
                // A quick call inside a slow one is served first: it has fewer to take
                wanting.push((
                    (needs_hook, older_hook, latest, call_ts, index, part),
                    found,
                ));
            }
        }
    }
    wanting.sort_by_key(|(order, _)| *order);
    let (order, wants): (Vec<_>, Vec<_>) = wanting.into_iter().unzip();
    order
        .into_iter()
        .zip(assign(&wants))
        .filter(|((needs_hook, ..), served)| *needs_hook && *served)
        .map(|((.., index, part), _)| (index, part))
        .collect()
}

pub(super) fn count_calls(
    calls: &[Call],
    hook_events: &HookEvents,
    by_agent: &mut BTreeMap<String, AuditBucket>,
    by_model: &mut BTreeMap<String, AuditBucket>,
    samples: &mut Vec<BypassSample>,
    runner_candidates: &mut BTreeMap<&'static str, usize>,
) {
    let hooked = hooked_segments(calls, hook_events);
    let claude_functions = crate::hook::claude_functions();
    for (index, call) in calls.iter().enumerate() {
        if !call.counted {
            continue;
        }
        let (agent, current_ts) = (call.agent.as_str(), call.ts);
        let current_model = call.model.as_str();
        for (part, segment) in classify_shell_command(&call.cmd).into_iter().enumerate() {
            let (raw_kind, sub_cmd) = (segment.kind, segment.cmd);
            let kind = match hooked_form(raw_kind) {
                Some((_, promoted)) if hooked.contains(&(index, part)) => promoted,
                _ => raw_kind,
            };
            if let ReadCmdKind::Runner(name) = kind {
                *runner_candidates.entry(name).or_default() += 1;
                continue;
            }
            let ab = by_agent.entry(agent.to_string()).or_default();
            let mb = by_model
                .entry(format!("{agent}/{current_model}"))
                .or_default();
            if kind == ReadCmdKind::GitCheck {
                ab.git_checks += 1;
                mb.git_checks += 1;
                continue;
            }
            // A pipeline is reported on its own, not as adoption or a bypass
            if let Some(form) = segment.piped {
                if let Some(kind) = piped_kind(kind, &sub_cmd) {
                    ab.piped.add(form, kind);
                    mb.piped.add(form, kind);
                }
                continue;
            }
            // The hook may have limited a plain grep, which then did save
            let exact = segment.unread
                || match raw_kind {
                    ReadCmdKind::Cat
                    | ReadCmdKind::Head
                    | ReadCmdKind::Tail
                    | ReadCmdKind::SedRead => true,
                    ReadCmdKind::Grep => {
                        !(kind == ReadCmdKind::TrmRg
                            && crate::hook::rewrite_shell_command(&sub_cmd)
                                .is_some_and(|cmd| cmd.starts_with("trm grep --max")))
                    }
                    ReadCmdKind::TrmRead | ReadCmdKind::TrmRg => runs_exact(&sub_cmd),
                    ReadCmdKind::Ls | ReadCmdKind::TrmFs => ls_prints_the_same(&sub_cmd),
                    // The hook leaves it alone too; an older one that did not is credited
                    ReadCmdKind::Find | ReadCmdKind::Rg => {
                        agent == "claude"
                            && kind == raw_kind
                            && runs_by_name(&sub_cmd, claude_functions)
                    }
                    _ => false,
                };
            if exact {
                for bucket in [ab, mb] {
                    match raw_kind {
                        ReadCmdKind::Cat => bucket.cat += 1,
                        ReadCmdKind::Head => bucket.head += 1,
                        ReadCmdKind::Tail => bucket.tail += 1,
                        ReadCmdKind::SedRead => bucket.sed_read += 1,
                        ReadCmdKind::Grep => bucket.grep += 1,
                        ReadCmdKind::Ls => bucket.ls_exact += 1,
                        ReadCmdKind::Rg
                        | ReadCmdKind::Git
                        | ReadCmdKind::Swift
                        | ReadCmdKind::Cargo
                        | ReadCmdKind::Find
                            if segment.unread =>
                        {
                            bucket.saved += 1
                        }
                        ReadCmdKind::Find => bucket.find_own += 1,
                        ReadCmdKind::Rg => bucket.rg_own += 1,
                        _ => bucket.trm_exact += 1,
                    }
                }
                continue;
            }
            match kind {
                ReadCmdKind::Runner(_)
                | ReadCmdKind::GitCheck
                | ReadCmdKind::Cat
                | ReadCmdKind::Head
                | ReadCmdKind::Tail
                | ReadCmdKind::SedRead
                | ReadCmdKind::Grep => unreachable!(),
                ReadCmdKind::TrmRead => {
                    ab.trm_read += 1;
                    mb.trm_read += 1;
                }
                ReadCmdKind::TrmRg => {
                    ab.trm_rg += 1;
                    mb.trm_rg += 1;
                }
                ReadCmdKind::Rg => {
                    ab.rg += 1;
                    mb.rg += 1;
                    record_sample(samples, current_ts, agent, current_model, "rg", sub_cmd);
                }
                ReadCmdKind::TrmBuild => {
                    ab.trm_build += 1;
                    mb.trm_build += 1;
                }
                ReadCmdKind::Swift => {
                    ab.swift += 1;
                    mb.swift += 1;
                    record_sample(samples, current_ts, agent, current_model, "swift", sub_cmd);
                }
                ReadCmdKind::Cargo => {
                    ab.cargo += 1;
                    mb.cargo += 1;
                    record_sample(samples, current_ts, agent, current_model, "cargo", sub_cmd);
                }
                ReadCmdKind::TrmGit => {
                    ab.trm_git += 1;
                    mb.trm_git += 1;
                }
                ReadCmdKind::Git => {
                    ab.git += 1;
                    mb.git += 1;
                    record_sample(samples, current_ts, agent, current_model, "git", sub_cmd);
                }
                ReadCmdKind::TrmFs => {
                    ab.trm_fs += 1;
                    mb.trm_fs += 1;
                }
                ReadCmdKind::Ls => {
                    ab.ls += 1;
                    mb.ls += 1;
                    record_sample(samples, current_ts, agent, current_model, "ls", sub_cmd);
                }
                ReadCmdKind::Find => {
                    ab.find += 1;
                    mb.find += 1;
                    record_sample(samples, current_ts, agent, current_model, "find", sub_cmd);
                }
            }
        }
    }
}

fn record_sample(
    samples: &mut Vec<BypassSample>,
    ts: Option<u64>,
    agent: &str,
    model: &str,
    kind: &'static str,
    cmd: String,
) {
    samples.push(BypassSample {
        ts,
        agent: agent.to_string(),
        model: model.to_string(),
        kind,
        // A quoted argument may span lines; a report lists each command on one
        cmd: cmd.replace(['\n', '\r'], " "),
    });
}
