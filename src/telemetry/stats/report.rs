use std::collections::BTreeMap;

use crate::cli::StatsOptions;
use crate::style::{self, Cell, Theme};

use super::{
    Bucket, StatsLoad, compute_stats, fmt_age, fmt_num, now_secs, pct, primary_log_path,
    repeated_operations, repeated_read_overlap, reset_logs, short_path,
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
        opts.recommend || opts.misses,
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
            "{{\"events\":{},\"raw_bytes\":{},\"out_bytes\":{},\"raw_tokens\":{},\"out_tokens\":{},\"gross_saved_tokens\":{},\"gross_saved_pct\":{:.1},\"trim_misses\":{},\"wasted_tokens\":{},\"outline_drilldowns\":{},\"delta_stubs\":{},\"stub_tokens_avoided\":{},\"delta_raw_followups\":{},\"repeated_line_reads\":{},\"repeated_line_tokens\":{},\"net_saved_tokens\":{},\"net_saved_pct\":{:.1}{reduction_json}{turn_json}}}",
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
            snap.repeated_line_reads,
            snap.repeated_line_tokens,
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
    if snap.repeated_line_reads > 0 {
        let reads = snap.repeated_line_reads;
        outln!(
            "  {:<16} {:>9} tokens  {}",
            theme.dim("Repeated lines:"),
            fmt_num(snap.repeated_line_tokens),
            theme.dim(&format!(
                "({reads} range read{} resent unchanged lines the session already had)",
                if reads == 1 { "" } else { "s" }
            ))
        );
    }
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
        let unlisted = snap.unlisted_misses();
        if snap.misses.is_empty() && unlisted.is_none() {
            outln!("  None detected.");
        } else {
            for m in snap.misses.iter().rev().take(20) {
                let mut followup = m.followup_mode.clone();
                if m.cmd == "read" {
                    let range = m.followup_range.as_deref().unwrap_or("full");
                    followup.push_str(&format!("({range})"));
                }
                let who = super::format_agent_model(&m.agent, &m.model_key);
                outln!(
                    "  - {:>7} [{}] {} [{} -> {followup} after {}s, -{} tok]",
                    fmt_age(m.ts, now),
                    who,
                    short_path(&m.path),
                    m.first_mode,
                    m.delta_secs,
                    m.wasted_tokens
                );
            }
            if let Some(note) = unlisted {
                outln!("  {note}");
            }
        }
    }

    if let Some(turns) = turns {
        let summary = crate::json::JsonParser::parse(&turns.json())?;
        crate::output::text(format_args!("\n{}", crate::turn_savings::render(&summary)))?;
        if !turns.leaks.is_empty() {
            print_title(&theme, "Trim misses by modeled replay impact")?;
            let rows: Vec<Vec<Cell>> = turns
                .leaks
                .iter()
                .take(5)
                .map(|&(index, remaining, impact)| {
                    let miss = &snap.misses[index];
                    vec![
                        path_cell(&theme, &miss.path),
                        Cell::right(fmt_num(impact)),
                        Cell::right(fmt_num(miss.wasted_tokens)),
                        Cell::right(remaining.to_string()),
                    ]
                })
                .collect();
            let headers = [
                ("operation", false),
                ("replay_tok", true),
                ("wasted", true),
                ("later turns", true),
            ];
            for line in style::render_table(&theme, &headers, &rows) {
                outln!("{line}");
            }
        }
        if let Some(overlaps) = overlaps.filter(|rows| !rows.is_empty()) {
            print_title(&theme, "Requested-range overlap in the same session")?;
            outln!(
                "  {}",
                theme.dim("before output limits; files may have changed; early = lines in matched early turns")
            );
            let rows: Vec<Vec<Cell>> = overlaps
                .iter()
                .take(10)
                .map(|(path, overlap)| {
                    vec![
                        path_cell(&theme, path),
                        Cell::right(fmt_num(overlap.overlapping_lines)),
                        Cell::right(overlap.overlapping_reads.to_string()),
                        Cell::right(fmt_num(overlap.early_overlapping_lines)),
                    ]
                })
                .collect();
            let headers = [
                ("file", false),
                ("lines", true),
                ("reads", true),
                ("early", true),
            ];
            for line in style::render_table(&theme, &headers, &rows) {
                outln!("{line}");
            }
        }
        let repeated = repeated_operations(&events);
        if !repeated.is_empty() {
            print_title(&theme, "Repeated operations by output tokens")?;
            let top = &repeated[..repeated.len().min(10)];
            let rows: Vec<Vec<Cell>> = top
                .iter()
                .map(|op| {
                    vec![
                        path_cell(&theme, op.path),
                        Cell::left(op.match_kind),
                        Cell::right(op.calls.to_string()),
                        Cell::right(fmt_num(op.out_tokens)),
                        Cell::right(op.explicit_raw.to_string()),
                        Cell::right(op.explicit_all.to_string()),
                        Cell::right(op.automatic_passthroughs.to_string()),
                    ]
                })
                .collect();
            let headers = [
                ("operation", false),
                ("match", false),
                ("calls", true),
                ("out_tok", true),
                ("raw", true),
                ("all", true),
                ("pass", true),
            ];
            for line in style::render_table(&theme, &headers, &rows) {
                outln!("{line}");
            }
            let mut tips: Vec<&str> = Vec::new();
            for tip in top.iter().filter_map(|op| op.suggestion) {
                if !tips.contains(&tip) {
                    tips.push(tip);
                }
            }
            for tip in tips {
                print_item(&theme, &theme.cyan("→"), tip)?;
            }
        }
        let recommendations = &snap.recommendations;
        print_title(&theme, "Recommendations")?;
        if events.len() < 10 {
            outln!(
                "  (low sample size: {} commands — collect 20+ commands for reliable tuning)",
                events.len()
            );
        }
        if recommendations.actions.is_empty() {
            print_item(
                &theme,
                &theme.green("✓"),
                "No changes recommended for this window.",
            )?;
        } else {
            for (index, rec) in recommendations.actions.iter().enumerate() {
                if index > 0 {
                    outln!();
                }
                outln!("  {} {}", theme.amber("●"), theme.bold(&rec.title));
                for line in prose(&theme, &rec.evidence) {
                    outln!("    {line}");
                }
                // Never wrapped: it is a command to copy
                if let Some(next_step) = &rec.next_step {
                    outln!("    {}", theme.cyan(next_step));
                }
            }
        }
        for (title, mark, items) in [
            (
                "Collecting data",
                theme.dim("○"),
                &recommendations.collecting,
            ),
            ("Trial results", theme.cyan("•"), &recommendations.completed),
        ] {
            if !items.is_empty() {
                print_title(&theme, title)?;
                for item in items {
                    print_item(&theme, &mark, item)?;
                }
            }
        }
        if !recommendations.working_well.is_empty() {
            print_title(&theme, "Working well")?;
            for item in &recommendations.working_well {
                let text = format!("{} — {}", item.title, item.evidence);
                print_item(&theme, &theme.green("✓"), &text)?;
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

const PROSE_WIDTH: usize = 76;
const PATH_WIDTH: usize = 44;

fn print_title(theme: &Theme, title: &str) -> Result<(), String> {
    outln!("\n{}", theme.bold(&format!("{title}:")));
    Ok(())
}

/// Wrapped for a person at a terminal; a pipe gets the sentence whole.
fn prose(theme: &Theme, text: &str) -> Vec<String> {
    if theme.color {
        style::wrap_words(text, PROSE_WIDTH)
    } else {
        vec![text.to_string()]
    }
}

fn print_item(theme: &Theme, mark: &str, text: &str) -> Result<(), String> {
    for (index, line) in prose(theme, text).iter().enumerate() {
        let mark = if index == 0 { mark } else { " " };
        outln!("  {mark} {line}");
    }
    Ok(())
}

/// A path or command label. Cut only on a terminal: a pipe may need all of it.
fn path_cell(theme: &Theme, label: &str) -> Cell {
    let label = short_path(label);
    // A control character in a logged name must not break the table or drive the terminal
    let label: String = label.chars().fold(String::new(), |mut out, ch| {
        if ch.is_control() {
            out.extend(ch.escape_default());
        } else {
            out.push(ch);
        }
        out
    });
    Cell::left(if !theme.color {
        label
    } else if label.starts_with(['/', '~']) {
        style::keep_end(&label, PATH_WIDTH)
    } else {
        style::truncate_ansi(&label, PATH_WIDTH)
    })
}

fn fmt_signed(n: isize) -> String {
    if n < 0 {
        format!("-{}", fmt_num(n.unsigned_abs()))
    } else {
        fmt_num(n as usize)
    }
}
