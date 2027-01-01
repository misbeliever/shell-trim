use std::collections::{BTreeMap, HashMap, HashSet};

mod codex;
mod matching;
mod report;
mod scan;
mod shell;
#[cfg(test)]
mod tests;

pub use report::{load_summary, load_summary_full, refresh_summary, run_audit};
pub use scan::AuditCache;
pub(crate) use scan::{collect_jsonl_files, parse_iso8601_utc};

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

/// How much tool output an agent read, and how much its own limit hid from it.
#[derive(Debug, Default, Clone)]
struct OutputTotals {
    calls: usize,
    bytes: usize,
    cut_calls: usize,
    hidden_tokens: usize,
}

impl OutputTotals {
    fn of(outputs: &[codex::Output], cutoff: Option<u64>, exclude_undated: bool) -> Self {
        let mut totals = Self::default();
        // A forked session repeats the calls before it
        let mut seen = HashSet::new();
        for output in outputs {
            if is_early(output.ts, cutoff, exclude_undated) || !seen.insert(&output.call) {
                continue;
            }
            totals.calls += 1;
            totals.bytes += output.bytes;
            totals.cut_calls += usize::from(output.hidden.is_some());
            totals.hidden_tokens += output.hidden.unwrap_or(0);
        }
        totals
    }

    /// As Codex counts them
    fn tokens(&self) -> usize {
        self.bytes / 4
    }
}

#[derive(Debug, Default, Clone)]
struct AuditBucket {
    piped: Piped,
    /// Known for Codex only
    output: OutputTotals,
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
    git_checks: usize,
    /// `trm cat`, `head`, `tail`, `sed`, unlimited `trm grep`, short `trm ls`, and any
    /// `trm` run whose output went to a file or nowhere
    trm_exact: usize,
    trm_fs: usize,
    /// Listings `trm ls` shortens
    ls: usize,
    /// Those it prints as they are
    ls_exact: usize,
    find: usize,
    /// Other native calls whose output went to a file or nowhere
    saved: usize,
    /// Claude Code's `find`, a function of its shell that runs another tool than `trm find`
    find_own: usize,
    /// Its `rg` where none is installed, which is such a function too
    rg_own: usize,
}

impl AuditBucket {
    /// Calls whose output is what the command alone prints, with or without `trm`, and the
    /// ones `trm` cannot stand in for: they are neither adoption nor bypasses
    fn exact(&self) -> usize {
        self.cat
            + self.head
            + self.tail
            + self.sed_read
            + self.grep
            + self.ls_exact
            + self.find_own
            + self.rg_own
            + self.trm_exact
            + self.saved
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
        self.rg + self.build_bypasses() + self.git + self.fs_bypasses()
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
    GitCheck,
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
    pub as_of: u64,
    pub files_scanned: usize,
    /// Codex's compressed logs of the window, which `trm` cannot read
    pub compressed: usize,
    pub adopted: usize,
    pub bypasses: usize,
    pub adoption_pct: f64,
    pub by_agent: Vec<(String, usize, usize, f64)>, // name, adopted, total, pct
    pub by_model: Vec<(String, usize, usize, f64)>, // name, adopted, total, pct
    pub bypass_samples: Vec<BypassSample>,
    pub runner_candidates: BTreeMap<&'static str, usize>,
    /// Not counted in `adopted`, `bypasses` or `adoption_pct`
    pub piped: Piped,
    /// Git diff checks outside the adoption denominator.
    pub git_checks: usize,
    /// Exact-output calls, outside the adoption denominator too
    pub exact: usize,
}

/// Which calls the report counts: those whose time (known at last) is not before the cutoff.
/// An undated one follows `exclude_undated`, and stays out if it surely ran before.
fn mark_counted(calls: &mut [Call], cutoff: Option<u64>, exclude_undated: bool) {
    for call in calls {
        let latest = call.no_later_than.filter(|_| !exclude_undated);
        call.counted = !is_early(call.ts.or(latest), cutoff, exclude_undated);
    }
}

fn is_early(ts: Option<u64>, cutoff: Option<u64>, exclude_undated: bool) -> bool {
    cutoff.is_some_and(|c| ts.map_or(exclude_undated, |ts| ts < c))
}

/// A shell command an agent ran.
#[derive(Clone)]
struct Call {
    agent: String,
    ts: Option<u64>,
    /// Whether `ts` is the row's own time, not that of a row before it
    timed: bool,
    /// When its result came back, if the transcript says so
    end: Option<u64>,
    /// For a call without a time: when a later one started, if the chat says so
    no_later_than: Option<u64>,
    /// Whether the report counts it
    counted: bool,
    model: String,
    cmd: String,
    // A cached transcript and all its replays share the parse, including empty results.
    classified: std::sync::Arc<std::sync::OnceLock<Vec<shell::Classified>>>,
    cwd: Option<String>,
    /// Every session whose transcript holds the call: telemetry may name any of them
    sessions: Vec<String>,
}

impl Call {
    fn segments(&self) -> &[shell::Classified] {
        self.classified
            .get_or_init(|| shell::classify_shell_command(&self.cmd))
    }
}

/// When a call ended and which row says so, in the order they are trusted: the result of a
/// call moved to the background comes at once, and the notice when it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum End {
    Notice(u64),
    Result(u64),
}

#[derive(Default)]
struct Calls {
    all: Vec<Call>,
    outputs: Vec<codex::Output>,
    /// Where each call with an ID sits in `all`
    by_id: HashMap<String, usize>,
    /// When the calls with an ID ended
    ends: HashMap<String, End>,
}

impl Calls {
    /// The first notice of a call's end counts, or else its first result: a stored or
    /// resumed copy comes later.
    fn add_end(&mut self, id: &str, end: End) {
        let known = self.ends.entry(id.to_string()).or_insert(end);
        *known = end.min(*known);
    }

    /// Tell each call when it ended, once every file is read: the first copy of a call
    /// and its result can be in different files.
    fn set_ends(&mut self) {
        for (id, &at) in &self.by_id {
            self.all[at].end = self.ends.get(id).map(|end| match *end {
                End::Notice(end) | End::Result(end) => end,
            });
        }
    }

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
        known.no_later_than = known
            .no_later_than
            .into_iter()
            .chain(call.no_later_than)
            .min();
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
            known.classified = call.classified;
            known.cwd = call.cwd.or_else(|| known.cwd.take());
        } else if known.cwd.is_none() {
            known.cwd = call.cwd;
        }
    }
}
