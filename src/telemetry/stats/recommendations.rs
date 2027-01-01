use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::config::{
    ConfigChange, ConfigSnapshot, ConfigTrial, RECOMMENDED_RG_PER_FILE, RECOMMENDED_RG_TOTAL,
    TrialPhase,
};
use crate::telemetry::{RG_DEFAULT_LIMITS, RG_PER_FILE_CAP_HIT, RG_TOTAL_CAP_HIT};

use crate::repo_preferences::PreferenceSnapshot;

use super::{
    Event, Recommendation, RecommendationAction, RecommendationReport, StatsSnapshot, fmt_num,
};

pub(in crate::telemetry) fn collect_recommendations(
    events: &[Event],
    snap: &StatsSnapshot,
    snapshot: &ConfigSnapshot,
    config_trials: &BTreeMap<String, ConfigTrial>,
) -> RecommendationReport {
    let mut report = RecommendationReport::default();
    let misses = &snap.misses;
    let config = &snapshot.settings;
    let action = |change| snapshot.action(change).map(RecommendationAction::Config);
    let profiles: BTreeMap<_, _> = ["outline", "search-limits"]
        .into_iter()
        .filter_map(|key| Some((key, snapshot.trial_profile(key)?)))
        .collect();
    let applies = |key: &str, ts: u64, profile: Option<&str>| {
        profiles
            .get(key)
            .is_some_and(|active| profile == Some(active.as_str()))
            && config_trials
                .get(key)
                .is_none_or(|trial| trial.phase(ts, profile) == Some(TrialPhase::After))
    };

    let (bursts, eligible_sessions, repos) =
        discovery_bursts(events, &snap.earlier_maps, &snap.session_starts);
    if bursts >= 3 {
        for (root, count) in repos {
            let Some(preference) =
                PreferenceSnapshot::load(&root).filter(|preference| preference.value().is_none())
            else {
                continue;
            };
            let target = display_path(&root);
            report.actions.push(Recommendation {
                title: format!("Enable map for {}", repo_name(&root)),
                evidence: format!(
                    "{count} sessions in {target} had at least 4 discovery calls across 3+ files in their first 3 recorded minutes without a covering map ({eligible_sessions} qualifying sessions overall). Enabling starts the trial and adds a note to the checkout's AGENTS.md, and to its CLAUDE.md if Claude Code has instructions of its own there, asking agents to run trm map at the start of a session."
                ),
                next_step: Some(format!("Run: trm map on {}", shell_quote(&target))),
                action: Some(RecommendationAction::Preference(preference.action("on"))),
            });
        }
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
                    action: Some(RecommendationAction::InspectMisses),
                    next_step: Some(format!("Run: trm stats --agent {agent} --misses")),
                });
            }
        }
    }

    // 2. Model-level high miss rate
    for (model, b) in &snap.by_model {
        // An event without a model is counted under its agent, which has its own entry above
        if model == "unknown" || snap.by_agent.contains_key(model) {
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
                    action: Some(RecommendationAction::InspectMisses),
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
    let candidate_min = 201usize.max(config.outline_lines.saturating_add(1));
    let mut outline_miss_counts = BTreeMap::new();
    for miss in misses.iter().filter(|m| {
        m.cmd == "read"
            && m.first_mode == "outline"
            && m.first_requested_mode == "auto"
            && applies("outline", m.ts, m.first_config_profile.as_deref())
    }) {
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
    if config.outline_lines < 260 {
        for event in events.iter().filter(|event| {
            event.cmd == "read"
                && event.req_mode == "auto"
                && applies("outline", event.ts, event.config_profile.as_deref())
                && event.eff_mode == "outline"
                && event.range.is_none()
                && (candidate_min..=260).contains(&event.total_lines)
                && !(config.outline_bytes != 0
                    && event.raw_bytes >= config.outline_bytes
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
            action: action(ConfigChange::OutlineThreshold),
            next_step: Some("Consider: outline_lines = 260".into()),
        });
    }

    for root in events
        .iter()
        .filter_map(|event| {
            let path = Path::new(&event.path);
            if !path.is_absolute() {
                return None;
            }
            let dir = if event.cmd == "map" {
                path
            } else {
                path.parent()?
            };
            crate::repo_preferences::root(dir)
        })
        .collect::<BTreeSet<_>>()
    {
        if let Some(preference) = PreferenceSnapshot::load(root)
            && let Some(("on", since)) = preference.value()
        {
            let (mapped, unmapped, used) = map_trial(events, &snap.session_starts, root, since);
            let name = repo_name(root);
            if mapped.0 >= 5 && unmapped.0 >= 5 {
                let with = mapped.1 / mapped.0;
                let without = unmapped.1 / unmapped.0;
                let evidence = format!(
                    "Average recorded discovery output including map cost in a matched agent/model cohort: ~{with} tokens in {} sessions with an early map, vs ~{without} in {} without one.",
                    mapped.0, unmapped.0
                );
                if with.saturating_mul(100) > without.saturating_mul(120) {
                    report.actions.push(Recommendation {
                        title: format!("Turn map off for {name}"),
                        evidence,
                        next_step: Some(format!(
                            "Run: trm map off {}",
                            shell_quote(&display_path(root))
                        )),
                        action: Some(RecommendationAction::Preference(preference.action("off"))),
                    });
                } else if with.saturating_mul(120) < without.saturating_mul(100) {
                    report.working_well.push(Recommendation {
                        title: format!("Map in {name}"),
                        evidence,
                        next_step: None,
                        action: None,
                    });
                } else {
                    report.collecting.push(format!(
                        "{name} · map · {evidence} No clear difference yet."
                    ));
                }
            } else if used == 0 && !crate::install::has_map_note(root) {
                report.actions.push(Recommendation {
                    title: format!("Tell agents to run map in {name}"),
                    evidence: "Map is on, but no agent has used it, and neither CLAUDE.md nor AGENTS.md asks for it. Applying adds that note and keeps the trial's start.".into(),
                    next_step: Some(format!(
                        "Run: trm map on {}",
                        shell_quote(&display_path(root))
                    )),
                    action: Some(RecommendationAction::Preference(preference.action("on"))),
                });
            } else if used == 0 {
                report.collecting.push(format!(
                    "{name} · map · waiting for first use in a new agent session"
                ));
            } else {
                report.collecting.push(format!(
                    "{name} · map · {} comparable sessions with an early map, {} without (need 5 each)",
                    mapped.0, unmapped.0
                ));
            }
        }
    }

    // 5. `trm rg` cap pressure (--all / --raw escalations)
    // grep shares the search command bucket but does not use ripgrep's defaults.
    let rg_total = events
        .iter()
        .filter(|e| {
            e.cmd == "rg"
                && e.path == "rg"
                && e.search_tuning & RG_DEFAULT_LIMITS != 0
                && applies("search-limits", e.ts, e.config_profile.as_deref())
        })
        .count();
    let mut raisable = 0;
    if config.rg_max_total < RECOMMENDED_RG_TOTAL {
        raisable |= RG_TOTAL_CAP_HIT;
    }
    if config.rg_per_file < RECOMMENDED_RG_PER_FILE {
        raisable |= RG_PER_FILE_CAP_HIT;
    }
    let mut rg_misses = 0;
    let mut cap_hits = 0;
    for miss in misses.iter().filter(|m| {
        m.cmd == "rg"
            && m.path == "rg"
            && applies("search-limits", m.ts, m.first_config_profile.as_deref())
    }) {
        let binding = miss.first_search_tuning & (RG_TOTAL_CAP_HIT | RG_PER_FILE_CAP_HIT);
        if binding != 0 && binding & raisable == binding {
            rg_misses += 1;
            cap_hits |= binding;
        }
    }
    if rg_total >= 5 && (rg_misses as f64 / rg_total as f64) >= 0.15 {
        let rate = (rg_misses as f64 / rg_total as f64) * 100.0;
        let total = cap_hits & RG_TOTAL_CAP_HIT != 0;
        let per_file = cap_hits & RG_PER_FILE_CAP_HIT != 0;
        let limit = match (total, per_file) {
            (true, true) => {
                format!("{RECOMMENDED_RG_TOTAL} total and {RECOMMENDED_RG_PER_FILE} per file")
            }
            (true, false) => format!("{RECOMMENDED_RG_TOTAL} total"),
            _ => format!("{RECOMMENDED_RG_PER_FILE} per file"),
        };
        report.actions.push(Recommendation {
            title: "Review rg search limits".into(),
            evidence: format!(
                "{rg_misses} of {rg_total} searches that used default match limits hit a cap and were followed by --all or --raw ({rate:.0}%)."
            ),
            action: action(ConfigChange::SearchLimits { total, per_file }),
            next_step: Some(format!("Raise the default match limit to {limit}.")),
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
                    action: Some(RecommendationAction::InspectMisses),
                    next_step: Some("Run: trm stats --by-lang --misses".into()),
                });
            }
        }
    }

    for (key, label, search_flag) in [
        ("outline", "Outline threshold", 0),
        ("search-limits", "Search limits", RG_DEFAULT_LIMITS),
    ] {
        if let Some(trial) = config_trials.get(key) {
            let eligible = |event: &&Event| {
                event.raw_bytes > 0
                    && if search_flag == 0 {
                        event.cmd == "read"
                            && event.req_mode == "auto"
                            && event.range.is_none()
                            && (201..=260).contains(&event.total_lines)
                            && event.total_lines > config.small_lines
                            && has_outline(&event.lang)
                            && !crate::read::is_agent_instruction(&event.path)
                            && !(config.outline_bytes > 0
                                && event.raw_bytes >= config.outline_bytes
                                && matches!(event.lang.as_str(), "markdown" | "json" | "yaml"))
                    } else {
                        event.cmd == "rg"
                            && event.path == "rg"
                            && event.search_tuning & search_flag != 0
                    }
            };
            append_trial_result(
                &mut report,
                label,
                trial,
                events.iter().filter(eligible),
                misses,
            );
        }
    }

    report
}

#[derive(Default)]
struct TrialSample {
    calls: usize,
    retries: usize,
    output_tokens: usize,
}

impl TrialSample {
    fn summary(&self) -> String {
        format!(
            "{} calls, {:.0} estimated output tokens per call, {} retries ({:.0}%)",
            self.calls,
            self.output_tokens as f64 / self.calls as f64,
            self.retries,
            100.0 * self.retries as f64 / self.calls as f64
        )
    }
}

/// Whether `trm read` can outline what telemetry calls this language.
fn has_outline(lang: &str) -> bool {
    lang == "c-like" || crate::lang::Language::from_ext(lang).supports_outline()
}

fn append_trial_result<'a>(
    report: &mut RecommendationReport,
    label: &str,
    trial: &crate::config::ConfigTrial,
    events: impl Iterator<Item = &'a Event>,
    misses: &[super::TrimMiss],
) {
    const MIN_SAMPLE: usize = 10;
    let mut retries = BTreeMap::new();
    for miss in misses {
        *retries
            .entry((
                miss.ts,
                &miss.agent,
                &miss.session,
                &miss.cmd,
                &miss.path,
                &miss.first_requested_mode,
                &miss.first_mode,
                miss.total_lines,
            ))
            .or_insert(0usize) += 1;
    }
    let mut before = TrialSample::default();
    let mut after = TrialSample::default();
    for event in events {
        let sample = match trial.phase(event.ts, event.config_profile.as_deref()) {
            Some(TrialPhase::Before) => &mut before,
            Some(TrialPhase::After) => &mut after,
            None => continue,
        };
        sample.calls += 1;
        sample.output_tokens += event.out_tokens;
        if let Some(matches) = retries.get_mut(&(
            event.ts,
            &event.agent,
            &event.session,
            &event.cmd,
            &event.path,
            &event.req_mode,
            &event.eff_mode,
            event.total_lines,
        )) && *matches > 0
        {
            *matches -= 1;
            sample.retries += 1;
        }
    }
    if after.calls < MIN_SAMPLE {
        report
            .collecting
            .push(format!("{label} · {} fresh eligible calls", after.calls));
    } else if before.calls < MIN_SAMPLE {
        report.completed.push(format!(
            "{label} · after: {}. Earlier sample too small for comparison ({} of {MIN_SAMPLE} calls in this window).",
            after.summary(), before.calls
        ));
    } else {
        report.completed.push(format!(
            "{label} · before: {}. After: {}.",
            before.summary(),
            after.summary()
        ));
    }
}

// Observed output over the first three recorded minutes. Use the same cohort rules
// on both sides and leave sessions with unrecorded output out of the comparison.
type Sample = (usize, usize);

fn map_trial(
    events: &[Event],
    starts: &BTreeMap<(String, String), u64>,
    repo: &Path,
    since: u64,
) -> (Sample, Sample, usize) {
    let mut sessions = BTreeMap::<_, Vec<&Event>>::new();
    for event in events {
        if let Some(session) = event.session.as_deref().filter(|id| !id.is_empty()) {
            sessions
                .entry((event.agent.as_str(), session))
                .or_default()
                .push(event);
        }
    }
    let mut cohorts = BTreeMap::<_, (Sample, Sample)>::new();
    let mut used = 0;
    for (key, session) in sessions {
        let start = session[0].ts;
        if start <= since || starts.get(&(key.0.into(), key.1.into())) != Some(&start) {
            continue;
        }
        let model = session[0].model_key();
        let mut map = None;
        let mut calls = 0;
        let mut tokens = 0;
        let mut complete = true;
        let mut read_in_repo = false;
        for event in session
            .into_iter()
            .take_while(|event| event.ts.saturating_sub(start) <= 180)
        {
            let path = Path::new(&event.path);
            match event.cmd.as_str() {
                "map" if calls == 0 && map.is_none() && path == repo => {
                    map = event.map_output_tokens;
                    complete &= map.is_some();
                    used += 1;
                }
                "map" => complete = false,
                "read" if !crate::read::is_agent_instruction(&event.path) => {
                    calls += 1;
                    tokens += event.out_tokens;
                    read_in_repo |= path.starts_with(repo);
                    complete &= path.is_absolute()
                        && path.parent().and_then(crate::repo_preferences::root) == Some(repo)
                        && event.raw_bytes > 0;
                }
                "grep" | "rg" => {
                    calls += 1;
                    tokens += event.out_tokens;
                    complete &= event.raw_bytes > 0
                        && event.search_tuning & crate::telemetry::SEARCH_SINGLE_FILE != 0
                        && event.location.as_deref().is_some_and(|location| {
                            let path = Path::new(location);
                            path.is_absolute() && crate::repo_preferences::root(path) == Some(repo)
                        });
                }
                // Filesystem events currently carry display labels rather than verified targets.
                "fs" => {
                    calls += 1;
                    complete = false;
                }
                _ => {}
            }
        }
        if read_in_repo && complete {
            let (mapped, unmapped) = cohorts.entry((key.0, model)).or_default();
            let sample = if let Some(cost) = map {
                tokens += cost;
                mapped
            } else {
                unmapped
            };
            sample.0 += 1;
            sample.1 += tokens;
        }
    }
    let (mapped, unmapped) = cohorts
        .into_values()
        .max_by_key(|(mapped, unmapped)| (mapped.0.min(unmapped.0), mapped.0 + unmapped.0))
        .unwrap_or_default();
    (mapped, unmapped, used)
}

fn display_path(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

fn repo_name(path: &Path) -> String {
    display_path(path.file_name().map(Path::new).unwrap_or(path))
}

fn shell_quote(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\\''"))
}

fn discovery_bursts(
    events: &[Event],
    earlier_maps: &[Event],
    starts: &BTreeMap<(String, String), u64>,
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
            // A session can be older than the first of its calls in the window
            let start = starts.get(&(key.0.into(), key.1.into()));
            (
                start.copied().unwrap_or(e.ts),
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
            "fs" | "grep" | "rg" => *calls += 1,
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
