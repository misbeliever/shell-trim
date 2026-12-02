use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::{Event, Recommendation, RecommendationReport, StatsSnapshot, fmt_num};

pub(in crate::telemetry) fn collect_recommendations(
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
                next_step: Some(if delta_enabled {
                    "Run: trm delta off".into()
                } else {
                    "Omit --delta for these reads".into()
                }),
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
                next_step: Some("Try: trm read --delta <file> · Enable by default: trm delta on".into()),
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
