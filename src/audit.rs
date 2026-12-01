use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::env;
use std::fs;
use std::hash::Hash;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::cli::AuditOptions;
use crate::json::JsonParser;
use crate::style::{self, Cell, Theme};

/// Pipelines, which the hook never rewrites, by form and by the kind of their first
/// command. They are not part of adoption.
#[derive(Debug, Default, Clone)]
pub struct Piped {
    counts: BTreeMap<(&'static str, &'static str), usize>,
}

/// How a pipeline relates to trm.
const PIPED_FORMS: [(&str, &str); 3] = [
    ("native", "native"),
    ("trm_first", "trm first"),
    ("into_trm", "into trm"),
];

impl Piped {
    pub fn add(&mut self, form: &'static str, kind: &'static str) {
        *self.counts.entry((form, kind)).or_default() += 1;
    }

    fn merge(&mut self, other: &Piped) {
        for (&key, n) in &other.counts {
            *self.counts.entry(key).or_default() += n;
        }
    }

    pub fn total(&self) -> usize {
        self.counts.values().sum()
    }

    fn of_form(&self, form: &str) -> impl Iterator<Item = (&'static str, usize)> {
        self.counts
            .iter()
            .filter(move |((f, _), _)| *f == form)
            .map(|(&(_, kind), &n)| (kind, n))
    }

    /// `{"total":N,"native":{"cargo":3},"trm_first":{...},"into_trm":{...}}`
    pub fn json(&self) -> String {
        let forms: Vec<String> = PIPED_FORMS
            .iter()
            .map(|(form, _)| {
                let kinds: Vec<String> = self
                    .of_form(form)
                    .map(|(kind, n)| format!("\"{kind}\":{n}"))
                    .collect();
                format!("\"{form}\":{{{}}}", kinds.join(","))
            })
            .collect();
        format!("{{\"total\":{},{}}}", self.total(), forms.join(","))
    }

    /// One line per form that has any: `native: cargo 3, grep 1`. With `top`, only that
    /// many kinds of each form, the most common first, and a count of the rest.
    pub fn breakdown(&self, top: Option<usize>) -> Vec<String> {
        PIPED_FORMS
            .iter()
            .filter_map(|(form, label)| {
                let mut kinds: Vec<(&str, usize)> = self.of_form(form).collect();
                if kinds.is_empty() {
                    return None;
                }
                let more = top.map_or(0, |top| kinds.len().saturating_sub(top));
                if top.is_some() {
                    kinds.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
                    kinds.truncate(top.unwrap_or(usize::MAX));
                }
                let listed: Vec<String> = kinds
                    .iter()
                    .map(|(kind, n)| format!("{kind} {n}"))
                    .collect();
                let rest = if more > 0 {
                    format!(" (+{more} more)")
                } else {
                    String::new()
                };
                Some(format!("{label}: {}{rest}", listed.join(", ")))
            })
            .collect()
    }

    /// `native: cargo 3, grep 1; trm first: cargo 2`
    fn text(&self) -> String {
        self.breakdown(None).join("; ")
    }
}

#[derive(Debug, Default, Clone)]
struct AuditBucket {
    piped: Piped,
    trm_read: usize,
    cat: usize,
    head: usize,
    tail: usize,
    sed_read: usize,
    trm_rg: usize,
    rg: usize,
    grep: usize,
    trm_build: usize,
    swift: usize,
    cargo: usize,
    trm_git: usize,
    git: usize,
    trm_fs: usize,
    ls: usize,
    find: usize,
}

impl AuditBucket {
    fn read_bypasses(&self) -> usize {
        self.cat + self.head + self.tail + self.sed_read
    }

    fn search_bypasses(&self) -> usize {
        self.rg + self.grep
    }

    fn build_bypasses(&self) -> usize {
        self.swift + self.cargo
    }

    fn fs_bypasses(&self) -> usize {
        self.ls + self.find
    }

    fn adopted(&self) -> usize {
        self.trm_read + self.trm_rg + self.trm_build + self.trm_git + self.trm_fs
    }

    fn bypasses(&self) -> usize {
        self.read_bypasses()
            + self.search_bypasses()
            + self.build_bypasses()
            + self.git
            + self.fs_bypasses()
    }

    fn total(&self) -> usize {
        self.adopted() + self.bypasses()
    }

    fn adoption_pct(&self) -> f64 {
        let t = self.total();
        if t == 0 {
            0.0
        } else {
            (self.adopted() as f64 / t as f64) * 100.0
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadCmdKind {
    TrmRead,
    Cat,
    Head,
    Tail,
    SedRead,
    TrmRg,
    Rg,
    Grep,
    TrmBuild,
    Swift,
    Cargo,
    TrmGit,
    Git,
    TrmFs,
    Ls,
    Find,
    Runner(&'static str),
}

#[derive(Debug, Clone)]
pub struct BypassSample {
    pub ts: Option<u64>,
    pub agent: String,
    pub model: String,
    pub kind: &'static str,
    pub cmd: String,
}

#[derive(Debug, Default, Clone)]
pub struct AuditSummary {
    pub files_scanned: usize,
    pub adopted: usize,
    pub bypasses: usize,
    pub adoption_pct: f64,
    pub by_agent: Vec<(String, usize, usize, f64)>, // name, adopted, total, pct
    pub by_model: Vec<(String, usize, usize, f64)>, // name, adopted, total, pct
    pub bypass_samples: Vec<BypassSample>,
    pub recent_bypasses: Vec<String>,
    pub runner_candidates: BTreeMap<&'static str, usize>,
    /// Not counted in `adopted`, `bypasses` or `adoption_pct`
    pub piped: Piped,
}

type ScanSessionsResult = (
    BTreeMap<String, AuditBucket>,
    BTreeMap<String, AuditBucket>,
    Vec<BypassSample>,
    BTreeMap<&'static str, usize>,
    usize,
    u64,
);

fn scan_sessions(
    cutoff: Option<u64>,
    exclude_undated: bool,
    agent_filter: Option<&str>,
) -> ScanSessionsResult {
    let home_path = crate::config::Config::home_dir();
    let now = crate::telemetry::now_secs();
    // An explicit cutoff uses transcript timestamps even for files restored with older mtimes.
    let file_cutoff = if exclude_undated { None } else { cutoff };

    let mut by_agent: BTreeMap<String, AuditBucket> = BTreeMap::new();
    let mut by_model: BTreeMap<String, AuditBucket> = BTreeMap::new();
    let mut samples: Vec<BypassSample> = Vec::new();
    let mut files_scanned = 0usize;
    let mut runner_candidates = BTreeMap::new();
    let mut calls = Calls::default();
    // Every event: a call before the cutoff still claims its own
    let hook_events = crate::telemetry::load_session_cmd_timestamps();

    let want_agent = |name: &str| -> bool { agent_filter.is_none_or(|f| f == name) };

    if let Ok(custom) = env::var("TRM_AUDIT_DIR") {
        if let Some((agent, dir)) = custom.split_once(':') {
            files_scanned += scan_dir(
                agent,
                Path::new(dir),
                file_cutoff,
                exclude_undated,
                &mut calls,
            );
        }
    } else {
        let dirs: &[(&str, PathBuf)] = &[
            ("codex", home_path.join(".codex").join("sessions")),
            ("claude", home_path.join(".claude").join("projects")),
            ("copilot", home_path.join(".copilot").join("session-state")),
            ("pi", home_path.join(".pi").join("agent").join("sessions")),
        ];
        for (agent, dir) in dirs {
            if want_agent(agent) && dir.exists() {
                files_scanned += scan_dir(agent, dir, file_cutoff, exclude_undated, &mut calls);
            }
        }
        if want_agent("agy") {
            let brain_dir = home_path
                .join(".gemini")
                .join("antigravity-cli")
                .join("brain");
            if let Ok(entries) = fs::read_dir(&brain_dir) {
                for entry in entries.flatten() {
                    let transcript = entry
                        .path()
                        .join(".system_generated")
                        .join("logs")
                        .join("transcript.jsonl");
                    if transcript.exists() && file_passes_cutoff(&transcript, file_cutoff) {
                        files_scanned += 1;
                        scan_file("agy", &transcript, true, exclude_undated, &mut calls);
                    }
                }
            }
        }
    }

    // Only now is it known when each call first ran. A call that only old files hold
    // stays out, as those files do
    mark_counted(&mut calls.all, cutoff, exclude_undated);
    count_calls(
        &calls.all,
        &hook_events,
        &mut by_agent,
        &mut by_model,
        &mut samples,
        &mut runner_candidates,
    );

    (
        by_agent,
        by_model,
        samples,
        runner_candidates,
        files_scanned,
        now,
    )
}

pub fn load_summary(since_secs: Option<u64>) -> AuditSummary {
    load_summary_inner(
        since_secs.map(|d| crate::telemetry::now_secs().saturating_sub(d)),
        false,
        Some(200),
    )
}

pub fn load_summary_full(cutoff: Option<u64>, exclude_undated: bool) -> AuditSummary {
    load_summary_inner(cutoff, exclude_undated, None)
}

fn load_summary_inner(
    cutoff: Option<u64>,
    exclude_undated: bool,
    sample_limit: Option<usize>,
) -> AuditSummary {
    let (by_agent, by_model, mut samples, runner_candidates, files_scanned, now) =
        scan_sessions(cutoff, exclude_undated, None);

    let mut adopted = 0usize;
    let mut bypasses = 0usize;
    let mut piped = Piped::default();
    for b in by_agent.values() {
        adopted += b.adopted();
        bypasses += b.bypasses();
        piped.merge(&b.piped);
    }
    let total = adopted + bypasses;
    let adoption_pct = if total == 0 {
        0.0
    } else {
        (adopted as f64 / total as f64) * 100.0
    };

    let mut agents: Vec<(String, usize, usize, f64)> = by_agent
        .into_iter()
        .filter(|(_, b)| b.total() > 0)
        .map(|(k, b)| (k, b.adopted(), b.total(), b.adoption_pct()))
        .collect();
    agents.sort_by_key(|a| std::cmp::Reverse(a.2));

    let mut models: Vec<(String, usize, usize, f64)> = by_model
        .into_iter()
        .filter(|(_, b)| b.total() > 0)
        .map(|(k, b)| (k, b.adopted(), b.total(), b.adoption_pct()))
        .collect();
    models.sort_by_key(|a| std::cmp::Reverse(a.2));

    samples.sort_by_key(|s| s.ts.unwrap_or(0));
    if let Some(limit) = sample_limit
        && samples.len() > limit
    {
        samples.drain(..samples.len() - limit);
    }
    let recent_bypasses: Vec<String> = samples
        .iter()
        .rev()
        .take(100)
        .map(|s| {
            let age =
                s.ts.map(|t| format!("{:>7} ", crate::telemetry::fmt_age(t, now)))
                    .unwrap_or_default();
            format!("{age}[{}/{}] ({}) {}", s.agent, s.model, s.kind, s.cmd)
        })
        .collect();

    AuditSummary {
        files_scanned,
        adopted,
        bypasses,
        adoption_pct,
        by_agent: agents,
        by_model: models,
        bypass_samples: samples,
        recent_bypasses,
        runner_candidates,
        piped,
    }
}

fn codex_usage(line: &str) -> Option<(Option<u64>, [u64; 3])> {
    if !line.contains("\"total_token_usage\"") {
        return None;
    }
    let record = JsonParser::parse(line).ok()?;
    let payload = record.get("payload")?;
    if record.get("type")?.as_str()? != "event_msg"
        || payload.get("type")?.as_str()? != "token_count"
    {
        return None;
    }
    let usage = payload.get("info")?.get("total_token_usage")?;
    let counter = |key| {
        let value = usage.get(key)?.as_f64()?;
        (value >= 0.0 && value.fract() == 0.0 && value < u64::MAX as f64).then_some(value as u64)
    };
    let input = counter("input_tokens")?;
    let cached = counter("cached_input_tokens")?;
    let output = counter("output_tokens")?;
    let timestamp = record
        .get("timestamp")
        .and_then(|value| value.as_str())
        .and_then(parse_iso8601_utc);
    Some((timestamp, [input.checked_sub(cached)?, cached, output]))
}

fn format_usage_tokens(tokens: u128) -> String {
    let digits = tokens.to_string();
    let mut exact = String::new();
    for (index, digit) in digits.bytes().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            exact.push(',');
        }
        exact.push(char::from(digit));
    }

    let (unit, suffix) = match tokens {
        0..1_000_000 => return exact,
        1_000_000..999_995_000 => (1_000_000, 'M'),
        _ => (1_000_000_000, 'B'),
    };
    let hundredth = unit / 100;
    let rounded = tokens / hundredth + u128::from(tokens % hundredth >= hundredth / 2);
    format!("{}.{:02}{suffix} ({exact})", rounded / 100, rounded % 100)
}

fn run_cost_audit(opts: &AuditOptions, cutoff: Option<u64>) -> Result<(), String> {
    let dir = match env::var("TRM_AUDIT_DIR") {
        Ok(custom) => custom.strip_prefix("codex:").map(PathBuf::from),
        Err(_) => Some(
            env::var_os("CODEX_HOME")
                .filter(|home| !home.is_empty())
                .map_or_else(
                    || crate::config::Config::home_dir().join(".codex"),
                    PathBuf::from,
                )
                .join("sessions"),
        ),
    };
    let mut files = Vec::new();
    if let Some(dir) = dir {
        collect_jsonl_files(&dir, None, &mut files);
    }

    let mut totals = [0u128; 3];
    let mut files_with_usage = 0;
    let mut files_unreadable = 0;
    for path in &files {
        let Ok(file) = fs::File::open(path) else {
            files_unreadable += 1;
            continue;
        };
        let mut previous = [0; 3];
        let mut in_window = false;
        for line in BufReader::new(file).lines() {
            let Ok(line) = line else {
                files_unreadable += 1;
                break;
            };
            let Some((timestamp, counters)) = codex_usage(&line) else {
                continue;
            };
            // A repeated snapshot adds zero. Keep the previous baseline if counters regress.
            if counters
                .iter()
                .zip(previous)
                .any(|(&current, prior)| current < prior)
            {
                continue;
            }
            if cutoff.is_none_or(|cutoff| timestamp.is_some_and(|ts| ts >= cutoff)) {
                for ((total, current), prior) in totals.iter_mut().zip(counters).zip(previous) {
                    *total += u128::from(current - prior);
                }
                in_window = true;
            }
            previous = counters;
        }
        files_with_usage += usize::from(in_window);
    }

    let [uncached, cached, output] = totals;
    let input = uncached + cached;
    let files_scanned = files.len();
    if opts.json {
        let cutoff_json = cutoff.map_or_else(|| "null".to_string(), |ts| ts.to_string());
        let usage = if files_with_usage == 0 {
            "null".to_string()
        } else {
            format!(
                "{{\"input_tokens\":{input},\"cached_input_tokens\":{cached},\"uncached_input_tokens\":{uncached},\"output_tokens\":{output}}}"
            )
        };
        outln!(
            "{{\"agent\":\"codex\",\"since_cutoff_unix_secs\":{cutoff_json},\"files_scanned\":{files_scanned},\"files_with_usage\":{files_with_usage},\"files_unreadable\":{files_unreadable},\"usage\":{usage}}}"
        );
    } else {
        outln!("Codex token usage recorded in transcripts");
        if let Some(ts) = cutoff {
            outln!("  Since: Unix timestamp {ts} (UTC, inclusive)");
        } else {
            outln!("  Since: all retained history");
        }
        outln!("  Transcripts with usage in range: {files_with_usage}/{files_scanned}");
        if files_unreadable > 0 {
            outln!("  Transcripts with read errors: {files_unreadable}");
        }
        if files_with_usage == 0 {
            outln!("  No recorded usage found in range.");
        } else {
            outln!("  Total input tokens:    {}", format_usage_tokens(input));
            outln!("  Cached input tokens:   {}", format_usage_tokens(cached));
            outln!("  Uncached input tokens: {}", format_usage_tokens(uncached));
            outln!("  Output tokens:         {}", format_usage_tokens(output));
        }
    }
    Ok(())
}

pub fn run_audit(opts: &AuditOptions) -> Result<(), String> {
    if opts.context {
        return crate::context_audit::run(opts);
    }
    let cutoff = opts.since.cutoff(crate::telemetry::now_secs());
    if opts.cost {
        return run_cost_audit(opts, cutoff);
    }
    let (by_agent, by_model, mut samples, _, files_scanned, now) = scan_sessions(
        cutoff,
        opts.since.excludes_undated(),
        opts.agent_filter.as_deref(),
    );

    let mut total = AuditBucket::default();
    for b in by_agent.values() {
        total.trm_read += b.trm_read;
        total.cat += b.cat;
        total.head += b.head;
        total.tail += b.tail;
        total.sed_read += b.sed_read;
        total.trm_rg += b.trm_rg;
        total.rg += b.rg;
        total.grep += b.grep;
        total.trm_build += b.trm_build;
        total.swift += b.swift;
        total.cargo += b.cargo;
        total.trm_git += b.trm_git;
        total.git += b.git;
        total.trm_fs += b.trm_fs;
        total.ls += b.ls;
        total.find += b.find;
        total.piped.merge(&b.piped);
    }

    if opts.json {
        let cutoff_json = cutoff.map_or_else(|| "null".to_string(), |ts| ts.to_string());
        outln!(
            "{{\"files_scanned\":{},\"since_cutoff_unix_secs\":{cutoff_json},\"trm_read\":{},\"cat\":{},\"head\":{},\"tail\":{},\"sed_read\":{},\"trm_rg\":{},\"rg\":{},\"grep\":{},\"trm_build\":{},\"swift\":{},\"cargo\":{},\"trm_git\":{},\"git\":{},\"trm_fs\":{},\"ls\":{},\"find\":{},\"adopted\":{},\"bypasses\":{},\"total\":{},\"adoption_pct\":{:.1},\"piped\":{}}}",
            files_scanned,
            total.trm_read,
            total.cat,
            total.head,
            total.tail,
            total.sed_read,
            total.trm_rg,
            total.rg,
            total.grep,
            total.trm_build,
            total.swift,
            total.cargo,
            total.trm_git,
            total.git,
            total.trm_fs,
            total.ls,
            total.find,
            total.adopted(),
            total.bypasses(),
            total.total(),
            total.adoption_pct(),
            total.piped.json()
        );
        return Ok(());
    }

    let theme = Theme::detect();
    let adopt_pct = total.adoption_pct();
    outln!(
        "{}",
        theme.header_rule(
            "trm audit",
            &format!(
                "{} session logs scanned, {} tracked non-piped shell commands",
                files_scanned,
                total.total()
            )
        )
    );
    if let Some(ts) = cutoff {
        outln!("  Since: Unix timestamp {ts} (UTC, inclusive)");
    } else {
        outln!("  Since: all retained history");
    }
    outln!(
        "  {:<21} {:>6}  {}  {}  {}",
        theme.bold("Adopted (trm):"),
        theme.bold(&total.adopted().to_string()),
        theme.pct_color(adopt_pct, &format!("{adopt_pct:>5.1}%")),
        theme.bar(adopt_pct, 12),
        theme.dim(&format!(
            "[read: {}, rg: {}, fs: {}, git: {}, build: {}]",
            total.trm_read, total.trm_rg, total.trm_fs, total.trm_git, total.trm_build
        ))
    );
    outln!(
        "  {:<21} {:>6}  {}",
        theme.dim("Bypassed (read):"),
        total.read_bypasses(),
        theme.dim(&format!(
            "(cat: {}, head: {}, tail: {}, sed -n: {})",
            total.cat, total.head, total.tail, total.sed_read
        ))
    );
    outln!(
        "  {:<21} {:>6}  {}",
        theme.dim("Bypassed (search/fs):"),
        total.search_bypasses() + total.fs_bypasses(),
        theme.dim(&format!(
            "(rg: {}, grep: {}, ls: {}, find: {})",
            total.rg, total.grep, total.ls, total.find
        ))
    );
    outln!(
        "  {:<21} {:>6}  {}",
        theme.dim("Bypassed (git/build):"),
        total.git + total.build_bypasses(),
        theme.dim(&format!(
            "(git: {}, swift/swiftc: {}, cargo: {})",
            total.git, total.swift, total.cargo
        ))
    );

    if total.piped.total() > 0 {
        outln!(
            "  {:<21} {:>6}  {}",
            theme.dim("Piped (not in adoption):"),
            total.piped.total(),
            theme.dim(&format!("({})", total.piped.text()))
        );
    }

    if !by_agent.is_empty() {
        print_audit_table(&theme, "By agent", "agent", &by_agent)?;
    }

    let has_known_model = by_model
        .keys()
        .any(|k| !k.ends_with("/unknown") && k != "unknown");
    if opts.by_model || (has_known_model && by_model.len() > 1) {
        print_audit_table(&theme, "By agent/model", "agent/model", &by_model)?;
    }

    if opts.bypasses {
        outln!("\nRecent bypassed commands:");
        if samples.is_empty() {
            outln!("  None found.");
        } else {
            samples.sort_by_key(|s| s.ts.unwrap_or(0));
            for s in samples.iter().rev().take(20) {
                let preview = if s.cmd.len() > 96 {
                    let mut end = 93;
                    while end > 0 && !s.cmd.is_char_boundary(end) {
                        end -= 1;
                    }
                    format!("{}…", &s.cmd[..end])
                } else {
                    s.cmd.clone()
                };
                let age =
                    s.ts.map(|t| format!("{:>7} ", crate::telemetry::fmt_age(t, now)))
                        .unwrap_or_default();
                outln!(
                    "  - {age}[{}/{}] ({}) {}",
                    s.agent,
                    s.model,
                    s.kind,
                    preview
                );
            }
        }
    }

    Ok(())
}

fn print_audit_table(
    theme: &Theme,
    title: &str,
    col_name: &str,
    map: &BTreeMap<String, AuditBucket>,
) -> Result<(), String> {
    outln!("\n{}", theme.bold(&format!("{title}:")));
    let mut rows_sorted: Vec<(&String, &AuditBucket)> =
        map.iter().filter(|(_, b)| b.total() > 0).collect();
    rows_sorted.sort_by_key(|a| std::cmp::Reverse(a.1.total()));
    if rows_sorted.is_empty() {
        outln!("  (no tracked commands)");
        return Ok(());
    }

    let headers: &[(&str, bool)] = &[
        (col_name, false),
        ("t.rd", true),
        ("cat", true),
        ("hd", true),
        ("tl", true),
        ("sed", true),
        ("t.rg", true),
        ("rg", true),
        ("grp", true),
        ("t.fs", true),
        ("ls", true),
        ("fnd", true),
        ("t.gt", true),
        ("git", true),
        ("t.bd", true),
        ("swft", true),
        ("crgo", true),
        ("adopt%", false),
    ];

    let mut table_rows: Vec<Vec<Cell>> = Vec::with_capacity(rows_sorted.len());
    for (k, b) in rows_sorted {
        let p = b.adoption_pct();
        let p_plain = format!("{p:>5.1}%");
        let adopt_rendered = format!("{} {}", theme.pct_color(p, &p_plain), theme.bar(p, 8));
        let adopt_cell = Cell::styled(adopt_rendered, p_plain.chars().count() + 9, false);

        table_rows.push(vec![
            Cell::left(k.clone()),
            Cell::right(b.trm_read.to_string()),
            Cell::right(b.cat.to_string()),
            Cell::right(b.head.to_string()),
            Cell::right(b.tail.to_string()),
            Cell::right(b.sed_read.to_string()),
            Cell::right(b.trm_rg.to_string()),
            Cell::right(b.rg.to_string()),
            Cell::right(b.grep.to_string()),
            Cell::right(b.trm_fs.to_string()),
            Cell::right(b.ls.to_string()),
            Cell::right(b.find.to_string()),
            Cell::right(b.trm_git.to_string()),
            Cell::right(b.git.to_string()),
            Cell::right(b.trm_build.to_string()),
            Cell::right(b.swift.to_string()),
            Cell::right(b.cargo.to_string()),
            adopt_cell,
        ]);
    }

    for line in style::render_table(theme, headers, &table_rows) {
        outln!("{line}");
    }
    Ok(())
}

fn file_passes_cutoff(path: &Path, cutoff: Option<u64>) -> bool {
    let Some(c) = cutoff else {
        return true;
    };
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let Ok(mtime) = meta.modified() else {
        return true;
    };
    let secs = mtime
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    secs >= c
}

pub(crate) fn collect_jsonl_files(dir: &Path, cutoff: Option<u64>, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_jsonl_files(&p, cutoff, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl")
            && file_passes_cutoff(&p, cutoff)
        {
            out.push(p);
        }
    }
}

fn session_id_for_transcript(agent: &str, path: &Path) -> Option<String> {
    match agent {
        "agy" | "antigravity" => path
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned()),
        "claude" => path.file_stem().map(|s| s.to_string_lossy().into_owned()),
        _ => None,
    }
}

fn shell_words(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cmd.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' && q == '"' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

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
    if words.get(idx).map(|s| s.rsplit('/').next().unwrap_or(s)) == Some("trm") {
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
        _ => true,
    }
}

/// Telemetry events by `(session, command)`, each list in time order.
type HookEvents = HashMap<(String, String), Vec<(u64, String)>>;

/// An event is recorded when a run ends, at most this long after its call.
const EVENT_WINDOW_SECS: u64 = 60;

/// The events that could be the record of this command, earliest first. Never one
/// from before the call, which would belong to an earlier command.
fn matching_events<'a>(
    events: &'a HookEvents,
    sessions: &[String],
    expected_cmd: &str,
    sub_cmd: &str,
    cwd: Option<&str>,
    call_ts: u64,
) -> Vec<(&'a (String, String), usize)> {
    let latest = call_ts.saturating_add(EVENT_WINDOW_SECS);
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
fn assign<E: Copy + Eq + Hash>(wants: &[Vec<E>]) -> Vec<bool> {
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

fn explicit_trm_telemetry_cmd(kind: ReadCmdKind, sub_cmd: &str) -> Option<&'static str> {
    match kind {
        ReadCmdKind::TrmRead => Some("read"),
        ReadCmdKind::TrmRg => Some("rg"),
        ReadCmdKind::TrmFs => Some("fs"),
        ReadCmdKind::TrmGit => Some("git"),
        ReadCmdKind::TrmBuild => {
            fn base(t: &str) -> &str {
                t.rsplit('/').next().unwrap_or(t)
            }
            let mut toks = sub_cmd.split_whitespace();
            let first = toks.next().map(base);
            let exec = if first == Some("trm") {
                toks.next().map(base)
            } else {
                first
            };
            match exec {
                Some("swift" | "swiftc") => Some("swift"),
                _ => Some("cargo"),
            }
        }
        _ => None,
    }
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

/// The `(call, segment)` pairs the hook turned into `trm` runs. All calls take part,
/// counted or not, so that none is credited with another's event.
fn hooked_segments(calls: &[Call], events: &HookEvents) -> HashSet<(usize, usize)> {
    // (whether it needs the hook, when, which segment) and the events it could be
    let mut wanting = Vec::new();
    for (index, call) in calls.iter().enumerate() {
        let (true, Some(call_ts)) = (
            matches!(call.agent.as_str(), "agy" | "antigravity" | "claude"),
            call.ts,
        ) else {
            continue;
        };
        for (part, segment) in classify_shell_command(&call.cmd).iter().enumerate() {
            let (kind, sub_cmd) = (&segment.kind, &segment.cmd);
            // The hook leaves a pipeline alone
            if segment.piped.is_some() {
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
            );
            if !found.is_empty() {
                wanting.push(((needs_hook, call_ts, index, part), found));
            }
        }
    }
    wanting.sort_by_key(|(order, _)| *order);
    let (order, wants): (Vec<_>, Vec<_>) = wanting.into_iter().unzip();
    order
        .into_iter()
        .zip(assign(&wants))
        .filter(|((needs_hook, ..), served)| *needs_hook && *served)
        .map(|((_, _, index, part), _)| (index, part))
        .collect()
}

/// Which calls the report counts: those a recent file holds, whose time (known at last) is
/// not before the cutoff. An undated one follows `exclude_undated`.
fn mark_counted(calls: &mut [Call], cutoff: Option<u64>, exclude_undated: bool) {
    for call in calls {
        let early = cutoff.is_some_and(|c| call.ts.map_or(exclude_undated, |ts| ts < c));
        call.counted = call.recent && !early;
    }
}

/// A shell command an agent ran.
struct Call {
    agent: String,
    ts: Option<u64>,
    /// Whether `ts` is the row's own time, not that of a row before it
    timed: bool,
    /// Whether a file new enough for the report holds the call
    recent: bool,
    /// Whether the report counts it
    counted: bool,
    model: String,
    cmd: String,
    cwd: Option<String>,
    /// Every session whose transcript holds the call: telemetry may name any of them
    sessions: Vec<String>,
}

#[derive(Default)]
struct Calls {
    all: Vec<Call>,
    /// Where each call with an ID sits in `all`
    by_id: HashMap<String, usize>,
}

impl Calls {
    /// Count a call once. A repeat adds its session, and the earliest timed copy says
    /// when and where the call was made, whichever file is read first.
    fn add(&mut self, id: Option<String>, call: Call) {
        let Some(id) = id else {
            self.all.push(call);
            return;
        };
        let Some(&at) = self.by_id.get(&id) else {
            self.by_id.insert(id, self.all.len());
            self.all.push(call);
            return;
        };
        let known = &mut self.all[at];
        known.recent |= call.recent;
        for session in &call.sessions {
            if !known.sessions.contains(session) {
                known.sessions.push(session.clone());
            }
        }
        // A row's own time beats a borrowed one; then the earlier wins
        let better = call.ts.is_some_and(|ts| {
            known
                .ts
                .is_none_or(|old| (!call.timed, ts) < (!known.timed, old))
        });
        if better {
            known.ts = call.ts;
            known.timed = call.timed;
            known.model = call.model;
            known.cmd = call.cmd;
            known.cwd = call.cwd.or_else(|| known.cwd.take());
        } else if known.cwd.is_none() {
            known.cwd = call.cwd;
        }
    }
}

/// Scan a folder of transcripts, returning how many are new enough for the report.
fn scan_dir(
    agent: &str,
    dir: &Path,
    file_cutoff: Option<u64>,
    exclude_undated: bool,
    calls: &mut Calls,
) -> usize {
    // Claude copies calls between files: an older one may hold a call's first record
    let read_cutoff = file_cutoff.filter(|_| agent != "claude");
    let mut files = Vec::new();
    collect_jsonl_files(dir, read_cutoff, &mut files);
    let mut recent_files = 0;
    for file in &files {
        let recent = file_passes_cutoff(file, file_cutoff);
        recent_files += usize::from(recent);
        scan_file(agent, file, recent, exclude_undated, calls);
    }
    recent_files
}

fn scan_file(agent: &str, path: &Path, recent: bool, exclude_undated: bool, calls: &mut Calls) {
    let Ok(content) = fs::read_to_string(path) else {
        return;
    };

    let session_id = session_id_for_transcript(agent, path);
    let mut current_model = "unknown".to_string();
    let mut current_ts: Option<u64> = None;

    for line in content.lines() {
        if let Some(m) = extract_json_string_field(line, "\"model\"")
            && !m.is_empty()
        {
            current_model = m;
        }
        let mut timed = false;
        if let Some(ts_str) = extract_json_string_field(line, "\"timestamp\"")
            .or_else(|| extract_json_string_field(line, "\"created_at\""))
        {
            if let Some(secs) = parse_iso8601_utc(&ts_str) {
                current_ts = Some(secs);
                timed = true;
            } else if exclude_undated {
                current_ts = None;
            }
        }

        // Only Claude's calls are read with their IDs
        let anonymous = |cmds: Vec<String>| cmds.into_iter().map(|cmd| (None, cmd)).collect();
        let cmds: Vec<(Option<String>, String)> = match agent {
            "agy" | "antigravity" => anonymous(extract_antigravity_cmds(line)),
            "codex" => anonymous(extract_codex_cmds(line)),
            "claude" => extract_claude_cmds(line),
            "copilot" => anonymous(extract_copilot_cmds(line)),
            "pi" => anonymous(extract_pi_cmds(line)),
            _ => Vec::new(),
        };

        // Claude records the working folder on each line; other agents do not
        let cwd = (agent == "claude")
            .then(|| extract_json_string_field(line, "\"cwd\""))
            .flatten();
        for (id, cmd) in cmds {
            let call = Call {
                agent: agent.to_string(),
                ts: current_ts,
                timed,
                recent,
                counted: false,
                model: current_model.clone(),
                cmd,
                cwd: cwd.clone(),
                sessions: session_id.clone().into_iter().collect(),
            };
            calls.add(id, call);
        }
    }
}

fn count_calls(
    calls: &[Call],
    hook_events: &HookEvents,
    by_agent: &mut BTreeMap<String, AuditBucket>,
    by_model: &mut BTreeMap<String, AuditBucket>,
    samples: &mut Vec<BypassSample>,
    runner_candidates: &mut BTreeMap<&'static str, usize>,
) {
    let hooked = hooked_segments(calls, hook_events);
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
            // A pipeline is reported on its own, not as adoption or a bypass
            if let Some(form) = segment.piped {
                if let Some(kind) = piped_kind(kind, &sub_cmd) {
                    ab.piped.add(form, kind);
                    mb.piped.add(form, kind);
                }
                continue;
            }
            match kind {
                ReadCmdKind::Runner(_) => unreachable!(),
                ReadCmdKind::TrmRead => {
                    ab.trm_read += 1;
                    mb.trm_read += 1;
                }
                ReadCmdKind::Cat => {
                    ab.cat += 1;
                    mb.cat += 1;
                    record_sample(samples, current_ts, agent, current_model, "cat", sub_cmd);
                }
                ReadCmdKind::Head => {
                    ab.head += 1;
                    mb.head += 1;
                    record_sample(samples, current_ts, agent, current_model, "head", sub_cmd);
                }
                ReadCmdKind::Tail => {
                    ab.tail += 1;
                    mb.tail += 1;
                    record_sample(samples, current_ts, agent, current_model, "tail", sub_cmd);
                }
                ReadCmdKind::SedRead => {
                    ab.sed_read += 1;
                    mb.sed_read += 1;
                    record_sample(samples, current_ts, agent, current_model, "sed -n", sub_cmd);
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
                ReadCmdKind::Grep => {
                    ab.grep += 1;
                    mb.grep += 1;
                    record_sample(samples, current_ts, agent, current_model, "grep", sub_cmd);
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
        cmd,
    });
}

fn extract_antigravity_cmds(line: &str) -> Vec<String> {
    if !line.contains("\"run_command\"") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(idx) = line[pos..].find("\"CommandLine\"") {
        let abs = pos + idx + "\"CommandLine\"".len();
        if let Some((val, next_pos)) = parse_json_value_after_colon(line, abs) {
            // Antigravity sometimes double-quotes the string inside CommandLine
            let unquoted = val
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(&val)
                .to_string();
            out.push(unquoted);
            pos = next_pos;
        } else {
            break;
        }
    }
    out
}

fn extract_codex_cmds(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    // 1. custom_tool_call with JS exec wrapper: tools.exec_command({cmd:"..."})
    if line.contains("\"custom_tool_call\"") && line.contains("exec_command") {
        if let Some(input) = extract_json_string_field(line, "\"input\"") {
            extract_js_cmd_literals(&input, &mut out);
        }
        return out;
    }
    // 2. function_call with exec_command / shell_command / shell
    if line.contains("\"function_call\"")
        && (line.contains("\"exec_command\"")
            || line.contains("\"shell_command\"")
            || line.contains("\"shell\""))
        && let Some(args_str) = extract_json_string_field(line, "\"arguments\"")
        && let Some(cmd) = extract_json_string_field(&args_str, "\"cmd\"")
            .or_else(|| extract_json_string_field(&args_str, "\"command\""))
    {
        out.push(cmd);
    }
    out
}

fn extract_js_cmd_literals(js: &str, out: &mut Vec<String>) {
    let mut pos = 0;
    while let Some(idx) = js[pos..].find("cmd:") {
        let mut i = pos + idx + 4;
        let bytes = js.as_bytes();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        if (quote == b'"' || quote == b'\'' || quote == b'`')
            && let Some((s, next_i)) = parse_quoted_str(js, i, quote)
        {
            out.push(s);
            pos = next_i;
            continue;
        }
        pos = i + 1;
    }
}

/// The Bash commands on one transcript row with their call IDs. Claude stores a call
/// again in `api-request-blob` rows, and a resumed session copies rows.
fn extract_claude_cmds(line: &str) -> Vec<(Option<String>, String)> {
    if !line.contains("\"Bash\"") || !line.contains("\"tool_use\"") {
        return Vec::new();
    }
    let row = JsonParser::parse(line).ok();
    let calls: Vec<_> = row
        .as_ref()
        .and_then(|row| row.get("message")?.get("content")?.as_array())
        .into_iter()
        .flatten()
        .filter(|item| {
            let is = |key, value| item.get(key).and_then(|v| v.as_str()) == Some(value);
            is("type", "tool_use") && is("name", "Bash")
        })
        .collect();
    // A row of another shape has no ids to tell calls apart
    if calls.is_empty() {
        return extract_all_command_fields(line)
            .into_iter()
            .map(|cmd| (None, cmd))
            .collect();
    }
    calls
        .into_iter()
        .filter_map(|call| {
            let cmd = call.get("input")?.get("command")?.as_str()?;
            let id = call.get("id").and_then(|v| v.as_str());
            Some((id.map(str::to_string), cmd.to_string()))
        })
        .collect()
}

fn extract_copilot_cmds(line: &str) -> Vec<String> {
    if !line.contains("\"tool.execution_start\"") {
        return Vec::new();
    }
    if !(line.contains("\"toolName\":\"bash\"")
        || line.contains("\"toolName\":\"shell\"")
        || line.contains("\"toolName\":\"powershell\""))
    {
        return Vec::new();
    }
    extract_all_command_fields(line)
}

fn extract_pi_cmds(line: &str) -> Vec<String> {
    if !line.contains("\"toolCall\"") || !line.contains("\"bash\"") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(idx) = line[pos..].find("\"type\":\"toolCall\"") {
        let start = pos + idx;
        // Find next `"name"` and verify it's `"bash"` before extracting `"command"`
        let window_end = (start + 4096).min(line.len());
        let mut slice_end = window_end;
        while slice_end > start && !line.is_char_boundary(slice_end) {
            slice_end -= 1;
        }
        let slice = &line[start..slice_end];
        if slice.contains("\"name\":\"bash\"")
            && let Some(cmd_idx) = slice.find("\"command\"")
            && let Some((val, _)) =
                parse_json_value_after_colon(slice, cmd_idx + "\"command\"".len())
        {
            out.push(val);
        }
        pos = start + "\"type\":\"toolCall\"".len();
    }
    out
}

fn extract_all_command_fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(idx) = line[pos..].find("\"command\"") {
        let abs = pos + idx + "\"command\"".len();
        if let Some((val, next_pos)) = parse_json_value_after_colon(line, abs) {
            out.push(val);
            pos = next_pos;
        } else {
            break;
        }
    }
    out
}

/// One command of a line, as the audit reads it.
struct Classified {
    kind: ReadCmdKind,
    cmd: String,
    /// The form of the pipeline it starts, if it is piped into anything
    piped: Option<&'static str>,
}

/// Split a shell command line into segments and classify file-reading commands.
/// Distinguishes file reads (`cat foo.rs`, `head -n 50 foo.rs`, `sed -n '1,50p' foo.rs`)
/// from piped filters (`rg foo | head -n 10`), heredoc writes (`cat <<EOF > f`), and edits (`sed -i`).
/// A pipeline counts once, for its first command.
fn classify_shell_command(cmd: &str) -> Vec<Classified> {
    if has_case_in_substitution(cmd) {
        return Vec::new();
    }
    let mut results = Vec::new();
    // Split on top-level `&&`, `||`, `;`, `\n` (keeping pipelines intact so we know what's piped!)
    for stmt in split_shell_statements(cmd) {
        let stages = pipe_stages(&stmt);
        let trimmed = stages[0].trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(kind) = classify_single_command(trimmed) {
            let piped = (stages.len() > 1).then(|| {
                if is_trm_kind(kind) {
                    "trm_first"
                } else if stages[1..].iter().any(|stage| starts_with_trm(stage)) {
                    "into_trm"
                } else {
                    "native"
                }
            });
            results.push(Classified {
                kind,
                cmd: trimmed.to_string(),
                piped,
            });
        }
    }
    results
}

fn is_trm_kind(kind: ReadCmdKind) -> bool {
    matches!(
        kind,
        ReadCmdKind::TrmRead
            | ReadCmdKind::TrmRg
            | ReadCmdKind::TrmBuild
            | ReadCmdKind::TrmGit
            | ReadCmdKind::TrmFs
    )
}

/// Whether a pipeline stage runs `trm`, after any `NAME=value` words.
fn starts_with_trm(stage: &str) -> bool {
    stage
        .split_whitespace()
        .find(|word| !word.contains('='))
        .and_then(|word| Path::new(word).file_name())
        .is_some_and(|name| name == "trm" || name == "strm")
}

/// What to call a piped command in the report.
fn piped_kind(kind: ReadCmdKind, cmd: &str) -> Option<&'static str> {
    Some(match kind {
        ReadCmdKind::Cat => "cat",
        ReadCmdKind::Head => "head",
        ReadCmdKind::Tail => "tail",
        ReadCmdKind::SedRead => "sed",
        ReadCmdKind::Rg => "rg",
        ReadCmdKind::Grep => "grep",
        ReadCmdKind::Swift => "swift",
        ReadCmdKind::Cargo => "cargo",
        ReadCmdKind::Git => "git",
        ReadCmdKind::Ls => "ls",
        ReadCmdKind::Find => "find",
        ReadCmdKind::Runner(_) => return None,
        trm => explicit_trm_telemetry_cmd(trm, cmd)?,
    })
}

fn classify_single_command(cmd: &str) -> Option<ReadCmdKind> {
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    if tokens.is_empty() {
        return None;
    }

    // Skip leading env assignments (`FOO=bar`), `env`, `command`, `time`
    let mut idx = 0;
    while idx < tokens.len() {
        let t = tokens[idx];
        if (t.contains('=') && !t.starts_with('-')) || t == "env" || t == "command" || t == "time" {
            idx += 1;
            continue;
        }
        break;
    }
    if idx >= tokens.len() {
        return None;
    }

    let bin = Path::new(tokens[idx])
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(tokens[idx]);
    let rest = &tokens[idx + 1..];

    match bin {
        "trm" | "strm" => match rest.first().copied() {
            Some("read") | Some("cat") | Some("head") | Some("tail") | Some("sed") => {
                Some(ReadCmdKind::TrmRead)
            }
            Some("rg") | Some("grep") => Some(ReadCmdKind::TrmRg),
            Some("ls") | Some("find") => Some(ReadCmdKind::TrmFs),
            Some("swift") | Some("swiftc") | Some("cargo") => Some(ReadCmdKind::TrmBuild),
            Some("git") => Some(ReadCmdKind::TrmGit),
            _ => None,
        },
        "pytest" => Some(ReadCmdKind::Runner("pytest")),
        "python" | "python3" if rest.starts_with(&["-m", "pytest"]) => {
            Some(ReadCmdKind::Runner("pytest"))
        }
        "go" if rest.starts_with(&["test"]) => Some(ReadCmdKind::Runner("go test")),
        "jest" => Some(ReadCmdKind::Runner("jest")),
        "vitest" => Some(ReadCmdKind::Runner("vitest")),
        "npx" if rest.starts_with(&["jest"]) => Some(ReadCmdKind::Runner("jest")),
        "npx" if rest.starts_with(&["vitest"]) => Some(ReadCmdKind::Runner("vitest")),
        "npm" if rest.starts_with(&["test"]) || rest.starts_with(&["run", "test"]) => {
            Some(ReadCmdKind::Runner("npm test"))
        }
        "phpunit" => Some(ReadCmdKind::Runner("phpunit")),
        "pest" => Some(ReadCmdKind::Runner("pest")),
        "ls" => Some(ReadCmdKind::Ls),
        "find" => {
            // Ignore mutating find invocations (`-delete`, `-exec`, `-execdir`)
            let mutating = rest
                .iter()
                .any(|t| matches!(*t, "-delete" | "-exec" | "-execdir" | "-ok"));
            if mutating {
                None
            } else {
                Some(ReadCmdKind::Find)
            }
        }
        "git" => match rest.first().copied() {
            Some("status") => {
                let already_compact = rest[1..]
                    .iter()
                    .any(|a| *a == "-s" || *a == "--short" || a.starts_with("--porcelain"));
                if already_compact {
                    None
                } else {
                    Some(ReadCmdKind::Git)
                }
            }
            Some("log") => {
                let already_compact = rest[1..].iter().any(|a| {
                    *a == "--oneline" || a.starts_with("--format") || a.starts_with("--pretty")
                });
                if already_compact {
                    None
                } else {
                    Some(ReadCmdKind::Git)
                }
            }
            Some("diff") => {
                let already_compact = rest[1..].iter().any(|a| {
                    matches!(
                        *a,
                        "--stat" | "--shortstat" | "--numstat" | "--name-only" | "--name-status"
                    )
                });
                if already_compact {
                    None
                } else {
                    Some(ReadCmdKind::Git)
                }
            }
            _ => None,
        },
        "swift" => match rest.first().copied() {
            Some("build") | Some("test") => Some(ReadCmdKind::Swift),
            _ => None,
        },
        "swiftc" => Some(ReadCmdKind::Swift),
        "cargo" => match rest.first().copied() {
            Some("build") | Some("test") | Some("check") | Some("clippy") | Some("b")
            | Some("c") => Some(ReadCmdKind::Cargo),
            _ => None,
        },
        "rg" => Some(ReadCmdKind::Rg),
        "grep" | "egrep" | "fgrep" => {
            if !rest.is_empty() {
                Some(ReadCmdKind::Grep)
            } else {
                None
            }
        }
        "cat" => {
            // Ignore heredoc / redirection writes like `cat <<EOF > file`
            if rest
                .iter()
                .any(|t| t.starts_with("<<") || matches!(*t, ">" | ">>" | ">|"))
            {
                return None;
            }
            // Must have at least one non-flag file argument
            if rest.iter().any(|t| !t.starts_with('-')) {
                Some(ReadCmdKind::Cat)
            } else {
                None
            }
        }
        "head" => {
            if has_file_arg_for_head_tail(rest) {
                Some(ReadCmdKind::Head)
            } else {
                None
            }
        }
        "tail" => {
            if has_file_arg_for_head_tail(rest) {
                Some(ReadCmdKind::Tail)
            } else {
                None
            }
        }
        "sed" => {
            // Only count `sed -n ...` file reading (not `sed -i` edits)
            let has_n = rest
                .iter()
                .any(|t| *t == "-n" || *t == "--quiet" || *t == "--silent");
            let has_i = rest.iter().any(|t| t.starts_with("-i"));
            if has_n && !has_i && rest.len() >= 3 {
                Some(ReadCmdKind::SedRead)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn has_file_arg_for_head_tail(rest: &[&str]) -> bool {
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i];
        if t == "-n" || t == "-c" {
            i += 2;
            continue;
        }
        if t.starts_with('-') {
            i += 1;
            continue;
        }
        return true;
    }
    false
}

fn split_shell_statements(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let bytes = cmd.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut nest = Nesting::default();

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            let ch = cmd[i..].chars().next().unwrap();
            cur.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if in_double {
            if b == b'\\' && i + 1 < bytes.len() {
                let ch = cmd[i + 1..].chars().next().unwrap();
                cur.push('\\');
                cur.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            let ch = cmd[i..].chars().next().unwrap();
            cur.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'\'' {
            in_single = true;
            cur.push('\'');
            i += 1;
            continue;
        }
        if b == b'"' {
            in_double = true;
            cur.push('"');
            i += 1;
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            // An escaped separator is an argument's; a backslash at a line end joins lines
            let next = cmd[i + 1..].chars().next().unwrap();
            if next == '\n' {
                cur.push(' ');
            } else {
                cur.push('\\');
                cur.push(next);
            }
            i += 1 + next.len_utf8();
            continue;
        }
        // A line that ends in a pipe goes on with the next one: the same scanner decides
        if b == b'\n' && ends_in_open_pipe(&cur) {
            cur.push(' ');
            i += 1;
            continue;
        }
        // Inside a substitution nothing separates commands
        if matches!(b, b'(' | b')' | b'`') || !nest.top() {
            nest.feed(b);
            let ch = cmd[i..].chars().next().unwrap();
            cur.push(ch);
            i += ch.len_utf8();
            continue;
        }
        // A comment runs to the end of the line
        if b == b'#' && (cur.is_empty() || cur.ends_with(char::is_whitespace)) {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // A lone `&` runs the command in the background and starts the next one. Not
        // `&&`, `|&`, `>&`, `<&` or `&>`, which are parts of other operators
        if b == b'&' && bytes.get(i + 1) != Some(&b'&') && !part_of_operator(&cur, bytes.get(i + 1))
        {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
            i += 1;
            continue;
        }
        if b == b';' || b == b'\n' {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
            i += 1;
            continue;
        }
        if i + 1 < bytes.len()
            && ((b == b'&' && bytes[i + 1] == b'&') || (b == b'|' && bytes[i + 1] == b'|'))
        {
            if !cur.trim().is_empty() {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
            i += 2;
            continue;
        }
        let ch = cmd[i..].chars().next().unwrap();
        cur.push(ch);
        i += ch.len_utf8();
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// Where a scanner is inside `$(…)`, `(…)`, `<(…)`, `>(…)` or backticks. What stands there
/// belongs to the substitution, not to the command line around it.
#[derive(Default)]
struct Nesting {
    depth: usize,
    backtick: bool,
}

impl Nesting {
    fn top(&self) -> bool {
        self.depth == 0 && !self.backtick
    }

    /// Take in an unquoted, unescaped byte.
    fn feed(&mut self, b: u8) {
        match b {
            b'(' => self.depth += 1,
            b')' => self.depth = self.depth.saturating_sub(1),
            b'`' => self.backtick = !self.backtick,
            _ => {}
        }
    }
}

/// Whether a substitution holds an unquoted `case` or `esac`, or a `;;`. The `)` after a
/// case pattern closes the pattern, which the scanners do not tell from the
/// substitution's own, so such a command is left unclassified. That also skips a harmless
/// `$(rg case src)`: leaving an unclear call out beats counting it in the wrong place.
fn has_case_in_substitution(cmd: &str) -> bool {
    let bytes = cmd.as_bytes();
    let (mut in_single, mut in_double) = (false, false);
    let mut nest = Nesting::default();
    let mut word = String::new();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_single || in_double {
            // Quoted text is never a keyword
            match (in_single, b) {
                (true, b'\'') => in_single = false,
                (false, b'\\') => i += 1,
                (false, b'"') => in_double = false,
                _ => {}
            }
            i += 1;
            continue;
        }
        let keyword = !nest.top() && matches!(word.as_str(), "case" | "esac");
        match b {
            b'\'' | b'"' | b'\\' => {
                word.push('x');
                match b {
                    b'\'' => in_single = true,
                    b'"' => in_double = true,
                    _ => i += 1,
                }
            }
            b'(' | b')' | b'`' | b';' | b'|' | b'&' | b'\n' | b' ' | b'\t' => {
                if keyword {
                    return true;
                }
                word.clear();
                // `;;` ends a case branch
                if b == b';' && bytes.get(i + 1) == Some(&b';') && !nest.top() {
                    return true;
                }
                nest.feed(b);
            }
            _ => word.push(b as char),
        }
        i += 1;
    }
    !nest.top() && matches!(word.as_str(), "case" | "esac")
}

/// Whether the text so far ends right after a `|` or `|&` that pipes. Looked into only
/// when it could be, so a long command is not scanned over and over.
fn ends_in_open_pipe(text: &str) -> bool {
    if !matches!(text.trim_end().as_bytes().last(), Some(b'|' | b'&')) {
        return false;
    }
    let stages = pipe_stages(text);
    stages.len() > 1 && stages[stages.len() - 1].trim().is_empty()
}

/// Whether a `&` after `before` and ahead of `next` belongs to `|&`, `>&`, `<&` or `&>`.
fn part_of_operator(before: &str, next: Option<&u8>) -> bool {
    next == Some(&b'>') || before.ends_with(['>', '<']) || ends_in_open_pipe(before)
}

/// The stages of a pipeline, split at each `|` or `|&` that is not quoted, escaped or part
/// of `>|`.
fn pipe_stages(stmt: &str) -> Vec<&str> {
    let bytes = stmt.as_bytes();
    let (mut in_single, mut in_double) = (false, false);
    let (mut stages, mut start, mut i) = (Vec::new(), 0, 0);
    // Where the last `>` that redirects stood: an escaped or quoted one is text
    let mut redirect_at = usize::MAX;
    let mut nest = Nesting::default();
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            in_single = b != b'\'';
        } else if in_double {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
            } else if b == b'"' {
                in_double = false;
            }
        } else if b == b'\'' {
            in_single = true;
        } else if b == b'"' {
            in_double = true;
        } else if b == b'\\' {
            // The next character is an argument's, whatever it is
            i += 1;
        } else if matches!(b, b'(' | b')' | b'`') {
            nest.feed(b);
        } else if b == b'>' {
            redirect_at = i;
        } else if b == b'|' && nest.top() && redirect_at.wrapping_add(1) != i {
            // `>|` and `2>|` redirect output, they do not pipe it. `|&` is one operator
            stages.push(&stmt[start..i]);
            let end = i + 1 + usize::from(bytes.get(i + 1) == Some(&b'&'));
            start = end;
            i = end;
            continue;
        }
        i += 1;
    }
    stages.push(&stmt[start..]);
    stages
}

fn extract_json_string_field(line: &str, key_quoted: &str) -> Option<String> {
    let idx = line.find(key_quoted)?;
    let (val, _) = parse_json_value_after_colon(line, idx + key_quoted.len())?;
    Some(val)
}

fn parse_json_value_after_colon(s: &str, mut i: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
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
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    parse_quoted_str(s, i, b'"')
}

fn parse_quoted_str(s: &str, start: usize, quote: u8) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&quote) {
        return None;
    }
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == quote {
            return Some((out, i + 1));
        }
        if b == b'\\' {
            i += 1;
            if i >= bytes.len() {
                return None;
            }
            match bytes[i] {
                b'"' => out.push('"'),
                b'\'' => out.push('\''),
                b'`' => out.push('`'),
                b'\\' => out.push('\\'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'u' if i + 4 < bytes.len() => {
                    let hex = &s[i + 1..i + 5];
                    if let Ok(code) = u32::from_str_radix(hex, 16)
                        && let Some(ch) = char::from_u32(code)
                    {
                        out.push(ch);
                    }
                    i += 4;
                }
                other => out.push(other as char),
            }
            i += 1;
            continue;
        }
        let ch = s[i..].chars().next()?;
        out.push(ch);
        i += ch.len_utf8();
    }
    None
}

/// Parse a transcript timestamp to whole Unix seconds, assuming UTC if no offset is present.
pub(crate) fn parse_iso8601_utc(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19
        || !s.is_ascii()
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let fields = [
        &s[0..4],
        &s[5..7],
        &s[8..10],
        &s[11..13],
        &s[14..16],
        &s[17..19],
    ];
    if fields
        .iter()
        .any(|field| !field.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: u64 = s[11..13].parse().ok()?;
    let min: u64 = s[14..16].parse().ok()?;
    let sec: u64 = s[17..19].parse().ok()?;
    let days_in_month = match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return None,
    };
    if !(1..=days_in_month).contains(&day) || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let mut zone = &s[19..];
    if let Some(fraction) = zone.strip_prefix('.') {
        let digits = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        zone = &fraction[digits..];
    }
    let offset = match zone.as_bytes() {
        b"" | b"Z" => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2]
            if [h1, h2, m1, m2].iter().all(|b| b.is_ascii_digit()) =>
        {
            let hours: i64 = zone[1..3].parse().ok()?;
            let minutes: i64 = zone[4..6].parse().ok()?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            let seconds = hours * 3_600 + minutes * 60;
            if *sign == b'-' { -seconds } else { seconds }
        }
        _ => return None,
    };
    // Howard Hinnant's days-from-civil algorithm (days since 1970-01-01)
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    u64::try_from(days * 86_400 + (hour * 3_600 + min * 60 + sec) as i64 - offset).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn promotes_hook_rewritten_bypasses_when_telemetry_matches() {
        let events: HookEvents = HashMap::from([
            (
                ("sess-1".into(), "cargo".into()),
                vec![(1_005, "cargo:test".into())],
            ),
            (("sess-1".into(), "rg".into()), vec![(1_005, "rg".into())]),
        ]);
        let call = |cmd: &str, session: &str, ts: u64| Call {
            agent: "agy".into(),
            ts: Some(ts),
            timed: true,
            recent: true,
            counted: true,
            model: "unknown".into(),
            cmd: cmd.into(),
            cwd: None,
            sessions: vec![session.into()],
        };
        let calls = [
            // Pre-hook command with a matching `trm cargo` event: credited
            call("cargo test --offline", "sess-1", 1_000),
            // The event is already taken
            call("cargo test --offline", "sess-1", 1_002),
            // `egrep` is never rewritten, and a search needs its working folder
            call("egrep token src && rg token src", "sess-1", 1_000),
            // The event belongs to another session
            call("cargo test --offline", "other-sess", 1_000),
        ];
        assert_eq!(hooked_segments(&calls, &events), HashSet::from([(0, 0)]));

        // Never matched backwards into a later command, nor after the window
        for ts in [1_006, 944] {
            let late = [call("cargo test", "sess-1", ts)];
            assert!(hooked_segments(&late, &events).is_empty(), "{ts}");
        }

        // Executable-token classification: `trm cargo test swift_fixture` is cargo, not swift
        assert_eq!(
            explicit_trm_telemetry_cmd(ReadCmdKind::TrmBuild, "trm cargo test swift_fixture"),
            Some("cargo")
        );
        assert_eq!(
            explicit_trm_telemetry_cmd(ReadCmdKind::TrmBuild, "trm swift test"),
            Some("swift")
        );
    }

    #[test]
    fn an_escaped_pipe_or_a_redirect_with_a_bar_is_not_a_pipeline() {
        let piped = |cmd: &str| -> Vec<Option<&'static str>> {
            classify_shell_command(cmd)
                .iter()
                .map(|c| c.piped)
                .collect()
        };
        // Bash passes `a|b` as the pattern, and `>|` is a redirect
        assert_eq!(piped(r"rg a\|b src"), [None]);
        assert_eq!(piped("cargo test >| log.txt"), [None]);
        assert_eq!(piped("cargo test 2>| log.txt"), [None]);
        // A real pipe next to an escape is still one
        assert_eq!(piped(r"rg a\\|b src | head"), [Some("native")]);
        assert_eq!(piped(r"rg a\|b src | head"), [Some("native")]);
        assert_eq!(piped("cargo test | tail"), [Some("native")]);
        assert_eq!(piped("cargo test |& tail"), [Some("native")]);
        assert_eq!(piped("rg a <<< x | tail"), [Some("native")]);
        // The stage after `|&`, or after a bar at a line end, is still a stage
        assert_eq!(piped("cargo test |& trm"), [Some("into_trm")]);
        assert_eq!(piped("cargo test |\n  trm"), [Some("into_trm")]);
        assert_eq!(piped("cargo test |&\n  trm"), [Some("into_trm")]);
        assert_eq!(piped("cargo test | \n trm pipe"), [Some("into_trm")]);
        assert_eq!(piped("trm cargo test |\n  tail"), [Some("trm_first")]);
        assert_eq!(piped("cargo test |\n  tail"), [Some("native")]);
        // After a line end without a bar, the next line is its own command
        assert_eq!(piped("cargo test\ntrm cargo build"), [None, None]);
        // A bar that is escaped, quoted or part of `>|` or `||` does not continue the line
        for ended_by in [
            r"rg foo\|",
            "rg 'foo|'",
            "rg \"foo|\"",
            "rg foo >|",
            "rg foo ||",
        ] {
            let kinds: Vec<_> = classify_shell_command(&format!("{ended_by}\ntrm git status"))
                .iter()
                .map(|c| (c.kind, c.piped))
                .collect();
            assert!(
                kinds.contains(&(ReadCmdKind::TrmGit, None)),
                "{ended_by:?}: {kinds:?}"
            );
        }
        // The backslash makes `>` part of the pattern, so the bar after it is a pipe
        assert_eq!(piped(r"rg foo\>| trm"), [Some("into_trm")]);
        assert_eq!(piped(r"rg foo\> | tail"), [Some("native")]);
        assert_eq!(piped("rg 'a>'| tail"), [Some("native")]);
        assert_eq!(piped("rg foo >| out"), [None]);
        assert_eq!(piped("rg foo 2>| out"), [None]);
        assert_eq!(piped("rg foo > | tail"), [Some("native")]);
        let continued = classify_shell_command("rg foo\\>|\n trm");
        assert_eq!(continued.len(), 1);
        assert_eq!(continued[0].piped, Some("into_trm"));
        // A redirect's bar does not continue the line
        let kinds: Vec<_> = classify_shell_command("rg foo >|\ntrm git status")
            .iter()
            .map(|c| (c.kind, c.piped))
            .collect();
        assert!(kinds.contains(&(ReadCmdKind::TrmGit, None)), "{kinds:?}");
        // A real one still does, even after spaces
        let joined = classify_shell_command("rg foo |   \n trm");
        assert_eq!(joined.len(), 1);
        assert_eq!(joined[0].piped, Some("into_trm"));
        let after_escape = classify_shell_command("rg foo\\\\|\n trm");
        assert_eq!(after_escape.len(), 1);
        assert_eq!(after_escape[0].piped, Some("into_trm"));
        assert_eq!(piped("rg 'a|b' src"), [None]);
        // An escaped separator, and a line continued after a backslash, keep one command
        assert!(classify_shell_command(r"echo a\; cargo test").is_empty());
        assert!(classify_shell_command(r"echo a\&\& cargo test").is_empty());
        let continued = classify_shell_command("cargo test \\\n --lib");
        assert_eq!(continued.len(), 1);
        assert!(continued[0].cmd.contains("--lib"), "{}", continued[0].cmd);
        assert_eq!(piped("cargo test \\\n --lib | tail"), [Some("native")]);
    }

    /// Which commands start a pipeline, and whether it goes on, as the audit reads
    /// them and as bash runs them. `rg` and `trm` are functions that write down whether
    /// their input and output are pipes.
    #[test]
    fn pipelines_are_read_as_bash_runs_them() {
        use std::process::{Command, Stdio};
        let dir = std::env::temp_dir().join(format!("trm_bash_scan_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let functions = r#"
note() {
    i=-; o=-
    [ -p /dev/fd/0 ] && i=in
    [ -p /dev/fd/1 ] && o=out
    printf '%s\t%s\t%s\t%s\n' "$1" "$2" "$i" "$o" >> "$NOTES"
    # Keep the read end open until the upstream command has probed its output.
    if [ "$i" = in ]; then
        while IFS= read -r line; do :; done
    fi
}
rg() { note rg "$1"; return "$RC"; }
trm() { note trm "$1"; return "$RC"; }
tail() { note tail "$1"; return "$RC"; }
"#;
        let separators = [
            " | ",
            "|",
            " |& ",
            " |&\n",
            " |\n",
            " | \n  ",
            " ||\n",
            " || ",
            " && ",
            " &&\n",
            " ; ",
            ";",
            "\n",
            "\n\n",
            " & ",
            " &\n",
            // (`> out | tail` is left out: the output goes to the file, not to the pipe)
            " 2>| out; ",
            " 2>&1 | ",
            " &> out; ",
            " >&2; ",
            " >out;",
            " >out\n",
            " \\| ",
            " \\>| ",
            " \\>|\n",
            " \\|\n",
            " '|' ",
            " \"|\" ",
            " '|'\n",
            " \\\n",
            " \\\n| ",
            " ; | ",
            " # | ",
            " #\n",
            " 2>&1; ",
            // Here-strings can also give stdin a pipe on newer Bash versions,
            // so the descriptor probe cannot distinguish them from upstream stages.
            " a\\\n| ",
            " ( ",
            " ) | ",
            " {",
            " }",
        ];
        // `TRM_FULL_SCAN_TEST=1` runs every combination (about 20 seconds)
        let full = std::env::var_os("TRM_FULL_SCAN_TEST").is_some();
        let all_firsts = [
            "rg a",
            "trm git status",
            "rg 'a;b'",
            "rg \"a | b\"",
            "rg a\\;b",
            "rg a\\&b",
            "rg a#b",
            "RC=$RC rg a",
            "rg a 2>&1",
            // A pipe or `;` inside a substitution belongs to it
            "rg $(echo a | cat)",
            "rg `echo a | cat`",
            "rg $(echo a; echo b)",
            "rg <(echo a | cat)",
            "trm git status $(echo a && echo b)",
            // (not `rg a >/dev/null | tail`: the output goes to the file, not to the pipe)
            "rg a --x",
            "rg \"a && b\"",
            "rg a\\ b",
            "rg 'a#b'",
            "trm git status 2>&1",
            "rg a 2>/dev/null",
        ];
        let all_seconds = ["tail", "trm git status", "trm", "rg b", "tail | rg c"];
        let firsts = if full {
            &all_firsts[..]
        } else {
            &all_firsts[..10]
        };
        let seconds = if full {
            &all_seconds[..]
        } else {
            &all_seconds[..2]
        };
        let mut compared = 0;
        let mut runs = 0;
        let mut wrong = Vec::new();
        // How many of each tracked command start a pipeline, and whether it goes on
        type Starts = std::collections::BTreeMap<(&'static str, bool), usize>;
        for &first in firsts {
            for &second in seconds {
                for sep in separators {
                    let cmd = format!("{first}{sep}{second}");
                    let mut truth = Starts::new();
                    let mut ran = false;
                    // What the stand-in commands wrote down, for a failure message
                    let mut written = String::new();
                    // A command after `||` runs only when the one before fails
                    for rc in ["0", "1"] {
                        // A file of its own, so a background job cannot write into the next run
                        runs += 1;
                        let notes = dir.join(format!("notes{runs}"));
                        let out = Command::new("bash")
                            .arg("-c")
                            // `wait`: a command run with `&` finishes before the notes are read
                            .arg(format!("{functions}\n{cmd}\nwait"))
                            .env("RC", rc)
                            .env("NOTES", &notes)
                            .current_dir(&dir)
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                        let Ok(status) = out else { return };
                        if status.code() == Some(2) {
                            ran = false;
                            break;
                        }
                        ran = true;
                        let mut run = Starts::new();
                        let text = fs::read_to_string(&notes).unwrap_or_default();
                        written.push_str(&format!("rc={rc}: {:?}\n", text));
                        for line in text.lines() {
                            let mut f = line.split('\t');
                            let (name, arg) = (f.next().unwrap(), f.next().unwrap());
                            let (input, output) = (f.next() == Some("in"), f.next() == Some("out"));
                            let name = match (name, arg) {
                                ("rg", _) => "rg",
                                ("trm", "git") => "trm git",
                                _ => continue,
                            };
                            // Only the first command of a pipeline
                            if !input {
                                *run.entry((name, output)).or_default() += 1;
                            }
                        }
                        // Over both runs, the most of each that ran
                        for (key, n) in run {
                            let most = truth.entry(key).or_default();
                            *most = (*most).max(n);
                        }
                    }
                    if !ran {
                        continue;
                    }
                    let mut ours = Starts::new();
                    for c in classify_shell_command(&cmd) {
                        // Leave out `NAME=value` words before the command
                        let mut w = c.cmd.split_whitespace().skip_while(|w| w.contains('='));
                        let name = match (w.next(), w.next()) {
                            (Some("rg"), _) => "rg",
                            (Some("trm"), Some("git")) => "trm git",
                            _ => continue,
                        };
                        *ours.entry((name, c.piped.is_some())).or_default() += 1;
                    }
                    compared += 1;
                    if ours != truth {
                        wrong.push(format!(
                            "{cmd:?}\n    audit {ours:?}\n    bash  {truth:?}\n    {}",
                            written.trim_end().replace('\n', "\n    ")
                        ));
                    }
                }
            }
        }
        let _ = fs::remove_dir_all(&dir);
        assert!(compared > 500, "only {compared} commands were compared");
        assert!(
            wrong.is_empty(),
            "{} of {compared} differ:\n{}",
            wrong.len(),
            wrong
                .iter()
                .take(12)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }

    #[test]
    fn operators_inside_a_substitution_belong_to_it() {
        let read = |cmd: &str| -> Vec<(ReadCmdKind, Option<&'static str>)> {
            classify_shell_command(cmd)
                .iter()
                .map(|c| (c.kind, c.piped))
                .collect()
        };
        let direct = [(ReadCmdKind::TrmBuild, None)];
        // The pipe, `&&`, `;`, `&` and newline are inside, so the command is one direct one
        for inside in [
            "printf '%s\\n' smoke | head -n 1",
            "a |& b",
            "a && b",
            "a || b",
            "a; b",
            "a & b",
            "a\nb",
            "a |\n b",
            "echo ')' | head",
            "echo \"$(b | c)\" | head",
        ] {
            for open_close in [("$(", ")"), ("`", "`"), ("<(", ")"), (">(", ")")] {
                let cmd = format!("trm cargo test -- {}{inside}{}", open_close.0, open_close.1);
                assert_eq!(read(&cmd), direct, "{cmd:?}");
            }
        }
        // The command after a substitution still ends and pipes as usual
        assert_eq!(
            read("trm cargo test $(a | b) | tail"),
            [(ReadCmdKind::TrmBuild, Some("trm_first"))]
        );
        assert_eq!(
            read("trm cargo test $(a | b) && trm git status"),
            [(ReadCmdKind::TrmBuild, None), (ReadCmdKind::TrmGit, None)]
        );
        assert_eq!(
            read("cargo test `a | b` | trm"),
            [(ReadCmdKind::Cargo, Some("into_trm"))]
        );
        // Nested, and a closing bracket in quotes does not end it
        assert_eq!(read("trm cargo test $(a $(b | c) | d)"), direct);
        assert_eq!(read("trm cargo test $(echo ')' | head)"), direct);
        // An escaped bracket opens nothing
        assert_eq!(
            read(r"trm cargo test \$\(a | b\)"),
            [(ReadCmdKind::TrmBuild, Some("trm_first"))]
        );
    }

    #[test]
    fn a_case_inside_a_substitution_is_left_unclassified() {
        let found = |cmd: &str| classify_shell_command(cmd).len();
        // The `)` after a pattern closes the pattern, not the substitution
        for cmd in [
            "trm cargo test -- $(case x in x) printf smoke | head -n 1;; esac)",
            "trm cargo test -- $(echo a; case x in x) echo b;; esac)",
            "trm cargo test -- `case x in x) echo b;; esac`",
            "trm cargo test -- $(a | case x in x) echo b;; esac)",
            // An unquoted `case` anywhere in a substitution: left out rather than guessed
            "trm cargo test -- $(rg case src | head -n 1)",
            "trm cargo test -- $(echo case)",
            "trm cargo test -- $(echo a; echo esac)",
        ] {
            assert_eq!(found(cmd), 0, "{cmd}");
        }
        // Quoted, or outside a substitution, the word is ordinary
        for cmd in [
            "trm cargo test -- $(echo 'case x in x) y;; esac')",
            "trm cargo test -- $(echo \"case\")",
            "trm cargo test case",
            "trm cargo test -- $(printf '%s' a | head)",
        ] {
            assert_eq!(found(cmd), 1, "{cmd}");
        }
    }

    #[test]
    fn a_long_command_is_read_in_linear_time() {
        use std::time::Instant;
        // Ordinary words, a long run of bars and a long run of `&` and newlines
        for command in [
            "rg word ".repeat(15_000),
            format!("rg a{}", " | tail".repeat(8_000)),
            format!("rg a{}", " & rg b".repeat(8_000)),
            format!("rg a{}", "\nrg b".repeat(8_000)),
        ] {
            let start = Instant::now();
            let found = classify_shell_command(&command).len();
            let took = start.elapsed();
            assert!(found >= 1);
            assert!(
                took.as_secs_f64() < 2.0,
                "{} bytes took {took:?}",
                command.len()
            );
        }
    }

    // ---- A seeded check of how calls merge and how events are given out ----------------
    //
    // The model below is written from the contract, not from the code: it merges copies
    // by the stated rule, then credits segments by trying every assignment of events.

    #[derive(Clone, Debug)]
    struct CopyFx {
        id: Option<&'static str>,
        agent: &'static str,
        cmd: &'static str,
        ts: Option<u64>,
        /// The row had its own time (otherwise the time was a neighbour's)
        timed: bool,
        recent: bool,
        session: &'static str,
    }

    #[derive(Clone, Debug)]
    struct EventFx {
        session: &'static str,
        cmd: &'static str,
        identity: &'static str,
        ts: u64,
    }

    #[derive(Debug)]
    struct Fixture {
        /// In the order the files were read
        copies: Vec<CopyFx>,
        events: Vec<EventFx>,
        cutoff: Option<u64>,
        exclude_undated: bool,
    }

    /// `(needs the hook, event kind, what the event must name)` for each segment that can
    /// take an event, by command. Piped commands and commands with no tracked part have none.
    fn fixture_segments(cmd: &str) -> Vec<(usize, bool, &'static str, &'static str)> {
        type Segments = &'static [(bool, &'static str, &'static str)];
        let table: &[(&str, Segments)] = &[
            ("cargo test", &[(true, "cargo", "test")]),
            ("cargo build", &[(true, "cargo", "build")]),
            ("trm cargo test", &[(false, "cargo", "test")]),
            ("cat f", &[(true, "read", "")]),
            (
                "cargo test && cargo build",
                &[(true, "cargo", "test"), (true, "cargo", "build")],
            ),
            (
                "cargo test && trm cargo build",
                &[(true, "cargo", "test"), (false, "cargo", "build")],
            ),
            ("cargo test | tail", &[]),
            ("echo hi", &[]),
        ];
        table
            .iter()
            .find(|(known, _)| *known == cmd)
            .unwrap_or_else(|| panic!("unknown fixture command {cmd}"))
            .1
            .iter()
            .enumerate()
            .map(|(part, &(hook, kind, arg))| (part, hook, kind, arg))
            .collect()
    }

    /// What the audit's data holds after reading the fixture's copies in order.
    fn fixture_calls(fx: &Fixture) -> Calls {
        let mut calls = Calls::default();
        for copy in &fx.copies {
            calls.add(
                copy.id.map(str::to_string),
                Call {
                    agent: copy.agent.to_string(),
                    ts: copy.ts,
                    timed: copy.timed,
                    recent: copy.recent,
                    counted: false,
                    model: "model".into(),
                    cmd: copy.cmd.to_string(),
                    cwd: None,
                    sessions: vec![copy.session.to_string()],
                },
            );
        }
        mark_counted(&mut calls.all, fx.cutoff, fx.exclude_undated);
        calls
    }

    /// The merged calls as the contract says: `(ts, cmd, sessions, recent, counted)`.
    #[allow(clippy::type_complexity)]
    fn model_merge(
        fx: &Fixture,
    ) -> Vec<(Option<u64>, &'static str, Vec<&'static str>, bool, bool)> {
        let mut groups: Vec<Vec<&CopyFx>> = Vec::new();
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for copy in &fx.copies {
            match copy.id.and_then(|id| seen.get(id).copied()) {
                Some(at) => groups[at].push(copy),
                None => {
                    if let Some(id) = copy.id {
                        seen.insert(id, groups.len());
                    }
                    groups.push(vec![copy]);
                }
            }
        }
        groups
            .into_iter()
            .map(|group| {
                // Its own time beats a borrowed one, then the earlier time; a tie keeps the
                // first copy read, and a copy with no time never wins over one with
                let winner = group
                    .iter()
                    .min_by_key(|c| (c.ts.is_none(), !c.timed, c.ts))
                    .copied()
                    .unwrap();
                let mut sessions: Vec<&'static str> = group.iter().map(|c| c.session).collect();
                sessions.sort_unstable();
                sessions.dedup();
                let recent = group.iter().any(|c| c.recent);
                let early = fx
                    .cutoff
                    .is_some_and(|c| winner.ts.map_or(fx.exclude_undated, |ts| ts < c));
                (winner.ts, winner.cmd, sessions, recent, recent && !early)
            })
            .collect()
    }

    /// How much the segments of a fixture competed, as the model sees it.
    #[derive(Debug, Default, Clone, Copy)]
    struct Contention {
        /// Two segments could each take the same event
        shared_event: bool,
        /// A segment had an event it could take, and went without
        denied: bool,
    }

    /// The `(call, segment)` pairs the hook is credited with, by trying assignments.
    fn model_credited(fx: &Fixture) -> (HashSet<(usize, usize)>, Contention) {
        let merged = model_merge(fx);
        let agents: Vec<&str> = {
            // The agent of a merged call is that of its first copy
            let mut firsts = Vec::new();
            let mut seen = HashSet::new();
            for copy in &fx.copies {
                if copy.id.is_none_or(|id| seen.insert(id)) {
                    firsts.push(copy.agent);
                }
            }
            firsts
        };
        // Every segment that may take an event, in the order they are served
        struct Segment {
            call: usize,
            part: usize,
            hook: bool,
            ts: u64,
            candidates: Vec<usize>,
        }
        let mut segments = Vec::new();
        for (call, (ts, cmd, sessions, _, _)) in merged.iter().enumerate() {
            let (Some(ts), true) = (ts, matches!(agents[call], "claude" | "agy" | "antigravity"))
            else {
                continue;
            };
            for (part, hook, kind, arg) in fixture_segments(cmd) {
                let candidates = fx
                    .events
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| {
                        let names = match e.identity.split_once(':') {
                            Some((_, sub)) => sub.is_empty() || sub == arg,
                            None => true,
                        };
                        e.cmd == kind
                            && sessions.contains(&e.session)
                            && (*ts..=*ts + 60).contains(&e.ts)
                            && (kind != "cargo" || names)
                    })
                    .map(|(at, _)| at)
                    .collect();
                segments.push(Segment {
                    call,
                    part,
                    hook,
                    ts: *ts,
                    candidates,
                });
            }
        }
        // Explicit `trm` commands first, then by time, then in the order read
        segments.sort_by_key(|s| (s.hook, s.ts, s.call, s.part));

        // Whether every segment in `chosen` can be given a different event
        fn servable(chosen: &[&Segment], at: usize, used: &mut Vec<usize>) -> bool {
            let Some(segment) = chosen.get(at) else {
                return true;
            };
            for &event in &segment.candidates {
                if !used.contains(&event) {
                    used.push(event);
                    if servable(chosen, at + 1, used) {
                        used.pop();
                        return true;
                    }
                    used.pop();
                }
            }
            false
        }
        let mut served: Vec<&Segment> = Vec::new();
        for segment in &segments {
            served.push(segment);
            if !servable(&served, 0, &mut Vec::new()) {
                served.pop();
            }
        }
        let contention = Contention {
            shared_event: segments.iter().enumerate().any(|(at, a)| {
                segments[at + 1..]
                    .iter()
                    .any(|b| a.candidates.iter().any(|e| b.candidates.contains(e)))
            }),
            denied: segments.iter().any(|s| {
                !s.candidates.is_empty()
                    && !served.iter().any(|v| (v.call, v.part) == (s.call, s.part))
            }),
        };
        let credited = served
            .iter()
            .filter(|s| s.hook)
            .map(|s| (s.call, s.part))
            .collect();
        (credited, contention)
    }

    fn fixture_events(fx: &Fixture) -> HookEvents {
        let mut events = HookEvents::new();
        for e in &fx.events {
            events
                .entry((e.session.to_string(), e.cmd.to_string()))
                .or_default()
                .push((e.ts, e.identity.to_string()));
        }
        for list in events.values_mut() {
            list.sort_by_key(|(ts, _)| *ts);
        }
        events
    }

    /// Run the audit's code on the fixture and compare it with the model.
    fn check_fixture(fx: &Fixture) -> Result<(HashSet<(usize, usize)>, Contention), String> {
        let calls = fixture_calls(fx);
        let merged = model_merge(fx);
        let seen: Vec<_> = calls
            .all
            .iter()
            .map(|c| {
                let mut sessions: Vec<&str> = c.sessions.iter().map(String::as_str).collect();
                sessions.sort_unstable();
                (c.ts, c.cmd.as_str(), sessions, c.recent, c.counted)
            })
            .collect();
        let expected: Vec<_> = merged
            .iter()
            .map(|(ts, cmd, sessions, recent, counted)| {
                (*ts, *cmd, sessions.clone(), *recent, *counted)
            })
            .collect();
        if seen != expected {
            return Err(format!(
                "merged calls differ\n  audit {seen:?}\n  model {expected:?}"
            ));
        }
        let got = hooked_segments(&calls.all, &fixture_events(fx));
        let (want, contention) = model_credited(fx);
        if got != want {
            return Err(format!("credit differs\n  audit {got:?}\n  model {want:?}"));
        }
        Ok((got, contention))
    }

    fn copy(
        id: Option<&'static str>,
        cmd: &'static str,
        ts: Option<u64>,
        session: &'static str,
    ) -> CopyFx {
        CopyFx {
            id,
            agent: "claude",
            cmd,
            ts,
            timed: ts.is_some(),
            recent: true,
            session,
        }
    }

    fn event(session: &'static str, cmd: &'static str, identity: &'static str, ts: u64) -> EventFx {
        EventFx {
            session,
            cmd,
            identity,
            ts,
        }
    }

    #[test]
    fn a_call_before_the_cutoff_keeps_the_event_it_made() {
        // 2026-12-01: the call before the window did not claim its event, so the next
        // identical call in the window was credited with it, and its own was missed
        let fx = Fixture {
            copies: vec![
                copy(Some("old"), "cargo test", Some(1000), "s1"),
                copy(Some("new"), "cargo test", Some(1020), "s1"),
            ],
            events: vec![
                event("s1", "cargo", "cargo:test", 1015),
                event("s1", "cargo", "cargo:test", 1025),
            ],
            cutoff: Some(1010),
            exclude_undated: true,
        };
        let (credited, _) = check_fixture(&fx).unwrap_or_else(|e| panic!("{e}\n{fx:?}"));
        assert_eq!(credited, HashSet::from([(0, 0), (1, 0)]));
    }

    #[test]
    fn a_call_two_sessions_hold_leaves_the_other_call_its_event() {
        // 2026-12-01: the shared call took the earliest event of either session, which
        // was the only one the call in `s2` could use
        let fx = Fixture {
            copies: vec![
                copy(Some("shared"), "cargo test", Some(1000), "s1"),
                copy(Some("shared"), "cargo test", Some(1000), "s2"),
                copy(Some("only"), "cargo test", Some(1005), "s2"),
            ],
            events: vec![
                event("s2", "cargo", "cargo:test", 1006),
                event("s1", "cargo", "cargo:test", 1010),
            ],
            cutoff: None,
            exclude_undated: false,
        };
        let (credited, _) = check_fixture(&fx).unwrap_or_else(|e| panic!("{e}\n{fx:?}"));
        assert_eq!(credited, HashSet::from([(0, 0), (1, 0)]));
    }

    #[test]
    fn identical_calls_at_one_time_are_served_in_the_order_they_were_read() {
        // One event, two identical commands at the same time: the first read is credited
        let fx = Fixture {
            copies: vec![
                copy(Some("a"), "cargo test", Some(1000), "s1"),
                copy(Some("b"), "cargo test", Some(1000), "s1"),
            ],
            events: vec![event("s1", "cargo", "cargo:test", 1003)],
            cutoff: None,
            exclude_undated: false,
        };
        let (credited, _) = check_fixture(&fx).unwrap_or_else(|e| panic!("{e}\n{fx:?}"));
        assert_eq!(credited, HashSet::from([(0, 0)]));
    }

    /// A small generator with a fixed seed: no dependency, and the same inputs everywhere.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }

        fn pick<T: Copy>(&mut self, items: &[T]) -> T {
            items[self.below(items.len() as u64) as usize]
        }
    }

    fn random_fixture(seed: u64) -> Fixture {
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let sessions = ["s1", "s2", "s3"];
        let commands = [
            "cargo test",
            "cargo build",
            "trm cargo test",
            "cat f",
            "cargo test && cargo build",
            "cargo test && trm cargo build",
            "cargo test | tail",
            "echo hi",
        ];
        let ids = ["a", "b", "c", "d"];
        let mut copies = Vec::new();
        for call in 0..1 + dice.below(5) {
            let id = if dice.below(5) == 0 {
                None
            } else {
                Some(ids[call as usize % ids.len()])
            };
            let cmd = dice.pick(&commands);
            let base = 1000 + dice.below(40);
            let agent = if dice.below(8) == 0 {
                "codex"
            } else {
                "claude"
            };
            // Copies of one call: resumed sessions and stored requests
            for _ in 0..1 + dice.below(3) {
                let timed = dice.below(3) != 0;
                let ts = match dice.below(6) {
                    0 => None,
                    1 => Some(base + dice.below(90)),
                    _ => Some(base),
                };
                copies.push(CopyFx {
                    id,
                    agent,
                    cmd,
                    ts,
                    timed: timed && ts.is_some(),
                    recent: dice.below(4) != 0,
                    session: dice.pick(&sessions),
                });
                if id.is_none() {
                    break;
                }
            }
        }
        let kinds = [
            ("cargo", "cargo:test"),
            ("cargo", "cargo:build"),
            ("cargo", "cargo"),
            ("read", "f"),
        ];
        let events = (0..dice.below(9))
            .map(|_| {
                let (cmd, identity) = dice.pick(&kinds);
                EventFx {
                    session: dice.pick(&sessions),
                    cmd,
                    identity,
                    ts: 995 + dice.below(150),
                }
            })
            .collect();
        Fixture {
            copies,
            events,
            cutoff: (dice.below(2) == 0).then(|| 1000 + dice.below(60)),
            exclude_undated: dice.below(2) == 0,
        }
    }

    #[test]
    fn merging_and_event_credit_match_a_model_on_random_histories() {
        let (mut credited_somewhere, mut shared, mut denied) = (0, 0, 0);
        for seed in 1..=1500 {
            let fx = random_fixture(seed);
            match check_fixture(&fx) {
                Ok((credited, contention)) => {
                    credited_somewhere += usize::from(!credited.is_empty());
                    shared += usize::from(contention.shared_event);
                    denied += usize::from(contention.denied);
                }
                Err(difference) => panic!("seed {seed}: {difference}\n{fx:#?}"),
            }
        }
        println!(
            "1500 histories: {credited_somewhere} credit someone, {shared} share an event, {denied} deny someone"
        );
        // The generator must reach the interesting cases, or the check proves little:
        // segments that could take the same event, and one that went without
        assert!(credited_somewhere > 300, "credited: {credited_somewhere}");
        assert!(shared > 100, "segments sharing an event: {shared}");
        assert!(denied > 50, "segments denied an event: {denied}");
    }

    #[test]
    fn assignment_serves_as_many_as_it_can_and_earlier_ones_first() {
        // The first would take what only the second can use, and moves over
        assert_eq!(assign(&[vec![1, 2], vec![1]]), [true, true]);
        // A chain of three such moves
        assert_eq!(
            assign(&[vec![1, 2], vec![2, 3], vec![3, 4], vec![1]]),
            [true; 4]
        );
        // Too few events: the earlier ones keep theirs
        assert_eq!(assign(&[vec![1], vec![1], vec![1, 2]]), [true, false, true]);
        assert_eq!(assign::<u8>(&[vec![], vec![]]), [false, false]);
    }
}
