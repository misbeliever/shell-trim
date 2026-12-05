use std::collections::BTreeMap;

use crate::cli::StatsOptions;
use crate::style::{self, Cell, Theme};

use super::{
    Bucket, StatsLoad, compute_stats, fmt_age, fmt_num, format_repeated_operation, now_secs, pct,
    primary_log_path, repeated_operations, repeated_read_overlap, reset_logs, short_path,
};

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
        let reduction_json = format!(
            ",\"output_reduction\":{{\"token_counts_estimated\":true,\"sized_calls\":{},\"median_gross_tokens\":{},\"rg_all_calls\":{},\"rg_all_raw_share_pct\":{},\"net_pct_without_rg_all\":{}}}",
            snap.sized_calls,
            snap.median_reduction
                .map_or_else(|| "null".into(), |n| format!("{n:.1}")),
            snap.rg_all_calls,
            snap.rg_all_raw_share_pct
                .map_or_else(|| "null".into(), |n| format!("{n:.1}")),
            snap.net_pct_without_rg_all
                .map_or_else(|| "null".into(), |n| format!("{n:.1}"))
        );
        let turn_json = turns.as_ref().map_or_else(String::new, |summary| {
            let overlap_json = overlaps.iter().flatten().take(10).map(|(path, overlap)| {
                format!("{{\"path\":{},\"overlapping_reads\":{},\"overlapping_lines\":{},\"early_overlapping_lines\":{}}}",
                    crate::json::json_string(path), overlap.overlapping_reads,
                    overlap.overlapping_lines, overlap.early_overlapping_lines)
            }).collect::<Vec<_>>().join(",");
            format!(",\"turn_savings\":{},\"repeated_read_overlap_basis\":\"requested_ranges\",\"repeated_read_overlap\":[{overlap_json}]", summary.json())
        });
        outln!(
            "{{\"events\":{},\"raw_bytes\":{},\"out_bytes\":{},\"raw_tokens\":{},\"out_tokens\":{},\"gross_saved_tokens\":{},\"gross_saved_pct\":{:.1},\"trim_misses\":{},\"wasted_tokens\":{},\"outline_drilldowns\":{},\"delta_stubs\":{},\"stub_tokens_avoided\":{},\"delta_raw_followups\":{},\"net_saved_tokens\":{},\"net_saved_pct\":{:.1}{reduction_json}{turn_json}}}",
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
        theme.header_rule("trm stats", &format!("{} TRM events", snap.events_count))
    );
    outln!("  Estimated tool-output reduction (tokens estimated from bytes)");
    outln!(
        "  {:<16} {:>9} tokens  {}",
        theme.dim("Raw tool output:"),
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
        theme.bold("Net reduction:"),
        theme.bold(&fmt_signed(snap.net_saved)),
        theme.pct_color(snap.net_pct, &format!("{:>5.1}%", snap.net_pct)),
        theme.bar(snap.net_pct, 12)
    );
    let costs = crate::doctor::rule_block_costs();
    if !costs.is_empty() {
        let costs: Vec<String> = costs
            .iter()
            .map(|(agent, tokens)| format!("{agent} {tokens}"))
            .collect();
        outln!("  Rule blocks, estimated tokens in context (not subtracted above):");
        outln!("    {}", costs.join(", "));
    }
    if let Some(median) = snap.median_reduction {
        outln!(
            "  Median gross reduction: {median:.1} estimated tokens across {} calls with recorded baselines",
            snap.sized_calls
        );
    }
    if snap.rg_all_calls > 0 {
        if let Some(share) = snap.rg_all_raw_share_pct {
            outln!(
                "  rg --all calls: {}, {share:.1}% of recorded raw tool output",
                snap.rg_all_calls
            );
        } else {
            outln!(
                "  rg --all calls: {}, output size unknown",
                snap.rg_all_calls
            );
        }
        if let Some(pct) = snap.net_pct_without_rg_all {
            outln!("  Net reduction excluding rg --all and matching retry adjustments: {pct:.1}%");
        }
    }

    if snap.block_expansions > 0 {
        outln!(
            "  rg block expansions with no follow-up trm read: {} of {}",
            snap.turns_saved,
            snap.block_expansions
        );
    }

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

    let has_attribution = snap.by_model.keys().any(|k| k != "unknown");
    if opts.by_model || has_attribution {
        print_bucket_table(
            &theme,
            "TRM events by provider/model (includes piped runs)",
            "provider/model",
            &snap.by_model,
        )?;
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
            outln!("  No changes recommended for this window.");
        } else {
            for rec in &snap.recommendations.actions {
                outln!("\n{}", rec.title);
                outln!("  {}", rec.evidence);
                if let Some(next_step) = &rec.next_step {
                    outln!("  {next_step}");
                }
            }
        }
        if !snap.recommendations.collecting.is_empty() {
            outln!("\nCollecting data:");
            for trial in &snap.recommendations.collecting {
                outln!("  {trial}");
            }
        }
        if !snap.recommendations.completed.is_empty() {
            outln!("\nTrial results:");
            for trial in &snap.recommendations.completed {
                outln!("  {trial}");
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

fn fmt_signed(n: isize) -> String {
    if n < 0 {
        format!("-{}", fmt_num(n.unsigned_abs()))
    } else {
        fmt_num(n as usize)
    }
}
