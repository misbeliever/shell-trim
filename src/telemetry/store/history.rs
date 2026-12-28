//! Filed records: one file per UTC day under `history/`, and the totals that outlive them.
//!
//! Commands append to one small log. From time to time its records move into day files.
//! `.filing` and `.filed` make that move safe to interrupt at any point: until the first
//! becomes the second, the old files count and the day files end at their earlier length;
//! after that, the day files count and the old files only wait for deletion.

use super::maintenance::{remove_if_present, unfiled_logs, without_search_text};
use super::{
    Event, fallback_log_path, migrated_log_paths_in, move_fallback, now_secs, open_log,
    open_log_readonly, owned_regular_file, parse_event, prepare_private_dir, primary_log_path,
    primary_telemetry_lock, read_log, telemetry_lock, write_private_new,
};
use crate::json::{JsonParser, JsonValue, json_string};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

pub(in crate::telemetry) const DAY_SECS: u64 = 86_400;
/// About thirty busy days of records. More than this in one day is a runaway script,
/// which must not fill the disk; other days are never touched to make room.
const MAX_DAY_BYTES: u64 = if cfg!(test) { 4_000 } else { 50 * 1024 * 1024 };
const FILING: &str = ".filing";
const FILED: &str = ".filed";
const STAGE: &str = ".filing.tmp";

/// The calls that one row of totals adds up.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::telemetry) struct Group {
    pub cmd: String,
    pub agent: String,
    pub model_key: String,
    pub lang: String,
    pub mode: String,
    pub rg_all: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(in crate::telemetry) struct Counts {
    pub calls: usize,
    pub raw_bytes: usize,
    pub out_bytes: usize,
    pub raw_tokens: usize,
    pub out_tokens: usize,
    pub misses: usize,
    pub wasted_tokens: usize,
    pub drilldowns: usize,
    pub outline_misses: usize,
    pub rg_all_retry_waste: usize,
    pub delta_stubs: usize,
    pub stub_tokens_avoided: usize,
    pub delta_raw_followups: usize,
    pub repeated_line_reads: usize,
    pub repeated_line_tokens: usize,
    pub block_expansions: usize,
    pub turns_saved: usize,
}

impl Counts {
    fn fields(&mut self) -> [(&'static str, &mut usize); 17] {
        [
            ("calls", &mut self.calls),
            ("raw_bytes", &mut self.raw_bytes),
            ("out_bytes", &mut self.out_bytes),
            ("raw_tokens", &mut self.raw_tokens),
            ("out_tokens", &mut self.out_tokens),
            ("misses", &mut self.misses),
            ("wasted_tokens", &mut self.wasted_tokens),
            ("drilldowns", &mut self.drilldowns),
            ("outline_misses", &mut self.outline_misses),
            ("rg_all_retry_waste", &mut self.rg_all_retry_waste),
            ("delta_stubs", &mut self.delta_stubs),
            ("stub_tokens_avoided", &mut self.stub_tokens_avoided),
            ("delta_raw_followups", &mut self.delta_raw_followups),
            ("repeated_line_reads", &mut self.repeated_line_reads),
            ("repeated_line_tokens", &mut self.repeated_line_tokens),
            ("block_expansions", &mut self.block_expansions),
            ("turns_saved", &mut self.turns_saved),
        ]
    }

    pub fn add(&mut self, other: &Counts) {
        let mut other = other.clone();
        for ((_, sum), (_, n)) in self.fields().into_iter().zip(other.fields()) {
            *sum += *n;
        }
    }
}

pub(in crate::telemetry) type Rows = BTreeMap<Group, Counts>;

/// Totals of one day and the size of the records file they were made from.
struct Totals {
    records_bytes: u64,
    rows: Rows,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::telemetry) struct Day {
    pub number: u64,
    /// Readable bytes of the full records; `None` once only the totals are left.
    pub records: Option<u64>,
    /// The totals cover everything recorded for the day.
    pub summarized: bool,
}

/// Which days a report needs, and in which form.
#[derive(Clone, Copy)]
pub(in crate::telemetry) struct Query {
    pub cutoff: Option<u64>,
    /// Days before this one are read from their totals when those are complete.
    pub detail_from: u64,
    /// Days of records before the cutoff to read as well.
    pub lookback: u64,
}

#[derive(Default)]
pub(in crate::telemetry) struct History {
    pub recorded: bool,
    pub events: Vec<Arc<Vec<Event>>>,
    /// Of whole days, by their number
    pub totals: Vec<(u64, Rows)>,
}

/// `None` when `TRM_LOG_PATH` names one log: it stays the single file it was named as.
fn history_dir() -> Option<PathBuf> {
    fallback_log_path()?;
    Some(primary_log_path().parent()?.join("history"))
}

/// `YYYY-MM-DD` for a number of days since 1970-01-01.
fn day_name(number: u64) -> String {
    let z = number + 719_468;
    let era = z / 146_097;
    let of_era = z % 146_097;
    let year_of_era = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let day_of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn day_number(name: &str) -> Option<u64> {
    if name.len() != 10 {
        return None;
    }
    crate::audit::parse_iso8601_utc(&format!("{name}T00:00:00Z")).map(|secs| secs / DAY_SECS)
}

fn records_path(history: &Path, day: u64) -> PathBuf {
    history.join(format!("{}.jsonl", day_name(day)))
}

fn totals_path(history: &Path, day: u64) -> PathBuf {
    history.join(format!("{}.totals.jsonl", day_name(day)))
}

fn sync_dir(dir: &Path) -> bool {
    File::open(dir).is_ok_and(|dir| dir.sync_all().is_ok())
}

/// The days and old files a journal names: `day <name> <length>` and `source <name>`.
#[derive(Default)]
struct Journal {
    days: BTreeMap<u64, u64>,
    sources: Vec<String>,
}

fn read_journal(path: &Path) -> Option<Journal> {
    let text = read_log(path)?;
    let mut journal = Journal::default();
    for line in text.lines() {
        if let Some((name, len)) = line.strip_prefix("day ").and_then(|l| l.split_once(' ')) {
            journal.days.insert(day_number(name)?, len.parse().ok()?);
        } else {
            let name = line.strip_prefix("source ")?;
            if !name.starts_with("events.migrated-") || name.contains('/') {
                return None;
            }
            journal.sources.push(name.to_string());
        }
    }
    Some(journal)
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Undo or finish an interrupted move. `false` if that was not possible.
fn resume(logs: &Path, history: &Path) -> bool {
    let filing = history.join(FILING);
    if exists(&filing) {
        let Some(journal) = read_journal(&filing) else {
            return false;
        };
        for (day, len) in journal.days {
            let path = records_path(history, day);
            if !exists(&path) {
                continue;
            }
            let undone = if len == 0 {
                fs::remove_file(&path).is_ok()
            } else {
                open_for_truncation(&path)
                    .is_some_and(|file| file.set_len(len).is_ok() && file.sync_all().is_ok())
            };
            if !undone {
                return false;
            }
        }
        if !sync_dir(history) || fs::remove_file(&filing).is_err() {
            return false;
        }
    }
    let filed = history.join(FILED);
    if exists(&filed) {
        let Some(journal) = read_journal(&filed) else {
            return false;
        };
        for name in journal.sources {
            if remove_if_present(&logs.join(name)).is_err() {
                return false;
            }
        }
        // The old files must be gone for good before the note that they are done with
        if !sync_dir(logs) || fs::remove_file(&filed).is_err() {
            return false;
        }
    }
    true
}

fn open_for_truncation(path: &Path) -> Option<File> {
    let mut options = OpenOptions::new();
    options.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(crate::sys::O_NOFOLLOW);
    }
    options.open(path).ok()
}

/// Move the records of the main log, older archives and `fallbacks` into day files.
/// Both telemetry locks must be held. `false` leaves every record where it can be read.
pub(super) fn file_records(logs: &Path, fallbacks: &[PathBuf], today: u64) -> bool {
    let history = logs.join("history");
    if !prepare_private_dir(&history) || !resume(logs, &history) {
        return false;
    }
    // Under a new name first: a writer may start the next log at any time
    for log in std::iter::once(&logs.join("events.jsonl")).chain(fallbacks) {
        move_fallback(log, logs);
    }
    // The journal names them, so the new names must reach the disk before it does
    if !sync_dir(logs) {
        return false;
    }
    let mut sources = migrated_log_paths_in(logs);
    sources.sort_unstable();
    let mut names = Vec::new();
    let mut by_day = BTreeMap::<u64, String>::new();
    for path in &sources {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.contains('\n') || !owned_regular_file(path) {
            continue;
        }
        let Some(text) = read_log(path) else {
            continue;
        };
        names.push(name);
        for line in text.lines().filter_map(without_search_text) {
            // Unreadable records and impossible dates are kept with today's
            let day = parse_event(&line)
                .map(|event| event.ts / DAY_SECS)
                .filter(|day| *day <= today + 1)
                .unwrap_or(today);
            let records = by_day.entry(day).or_default();
            records.push_str(&line);
            records.push('\n');
        }
    }
    if names.is_empty() {
        return true;
    }

    let mut journal = String::new();
    by_day.retain(|day, records| {
        let path = records_path(&history, *day);
        let len = fs::symlink_metadata(&path).map_or(0, |meta| meta.len());
        // The day is closed: its totals are final and its records already expired
        if len == 0 && exists(&totals_path(&history, *day)) {
            return false;
        }
        let room = usize::try_from(MAX_DAY_BYTES.saturating_sub(len)).unwrap_or(usize::MAX);
        if records.len() > room {
            let end = records.as_bytes()[..room].iter().rposition(|b| *b == b'\n');
            records.truncate(end.map_or(0, |at| at + 1));
        }
        journal.push_str(&format!("day {} {len}\n", day_name(*day)));
        true
    });
    for name in names {
        journal.push_str(&format!("source {name}\n"));
    }
    let (stage, filing) = (history.join(STAGE), history.join(FILING));
    if remove_if_present(&stage).is_err()
        || write_private_new(&stage, journal.as_bytes()).is_err()
        || fs::rename(&stage, &filing).is_err()
        || !sync_dir(&history)
    {
        return false;
    }
    let written = by_day.iter().all(|(day, records)| {
        open_log(&records_path(&history, *day)).is_some_and(|mut file| {
            file.write_all(records.as_bytes()).is_ok() && file.sync_all().is_ok()
        })
    });
    let filed = written
        && sync_dir(&history)
        && fs::rename(&filing, history.join(FILED)).is_ok()
        && sync_dir(&history);
    // Deletes the old files, or takes back a move that failed halfway
    resume(logs, &history) && filed
}

/// Whether today already has a day file, so that small logs can wait.
pub(super) fn filed_today(logs: &Path, today: u64) -> bool {
    exists(&records_path(&logs.join("history"), today))
}

struct CachedDay<T> {
    len: u64,
    modified: Option<SystemTime>,
    value: Arc<T>,
    used: Instant,
}

type Cached<T> = BTreeMap<PathBuf, CachedDay<T>>;
/// Days that left the window of an open dashboard are let go after this long.
const UNUSED: Duration = Duration::from_secs(300);

/// Day files rarely change, so a dashboard reads each one once.
static RECORDS: Mutex<Cached<Vec<Event>>> = Mutex::new(BTreeMap::new());
static TOTALS: Mutex<Cached<Totals>> = Mutex::new(BTreeMap::new());

fn cached<T>(
    cache: &Mutex<Cached<T>>,
    path: &Path,
    len: u64,
    parse: impl FnOnce(&str) -> Option<T>,
) -> Option<Arc<T>> {
    let modified = fs::symlink_metadata(path).ok()?.modified().ok();
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|_, day| day.used.elapsed() < UNUSED);
    if let Some(day) = cache.get_mut(path)
        && (day.len, day.modified) == (len, modified)
    {
        day.used = Instant::now();
        return Some(day.value.clone());
    }
    let mut bytes = Vec::new();
    let mut file = open_log_readonly(path)?.take(len);
    file.read_to_end(&mut bytes).ok()?;
    let value = Arc::new(parse(&String::from_utf8_lossy(&bytes))?);
    let day = CachedDay {
        len,
        modified,
        value: value.clone(),
        used: Instant::now(),
    };
    cache.insert(path.to_path_buf(), day);
    Some(value)
}

fn day_events(history: &Path, day: &Day) -> Option<Arc<Vec<Event>>> {
    cached(
        &RECORDS,
        &records_path(history, day.number),
        day.records?,
        |text| Some(text.lines().filter_map(parse_event).collect()),
    )
}

fn day_totals(history: &Path, day: u64) -> Option<Arc<Totals>> {
    let path = totals_path(history, day);
    let len = fs::symlink_metadata(&path).ok()?.len();
    cached(&TOTALS, &path, len, parse_totals)
}

fn serialize_totals(records_bytes: u64, rows: &Rows) -> String {
    let mut out = format!(
        "{{\"records_bytes\":{records_bytes},\"rows\":{}}}\n",
        rows.len()
    );
    for (group, counts) in rows {
        out.push_str(&format!(
            "{{\"cmd\":{},\"agent\":{},\"model\":{},\"lang\":{},\"mode\":{},\"rg_all\":{}",
            json_string(&group.cmd),
            json_string(&group.agent),
            json_string(&group.model_key),
            json_string(&group.lang),
            json_string(&group.mode),
            group.rg_all
        ));
        for (name, n) in counts.clone().fields() {
            if *n > 0 {
                out.push_str(&format!(",\"{name}\":{n}"));
            }
        }
        out.push_str("}\n");
    }
    out
}

/// `None` unless every row can be read: damaged totals must not pass for a day's history.
fn parse_totals(text: &str) -> Option<Totals> {
    let mut lines = text.lines();
    let head = JsonParser::parse(lines.next()?).ok()?;
    let mut rows = Rows::new();
    for line in lines {
        let row = JsonParser::parse(line).ok()?;
        let label = |key| Some(row.get(key)?.as_str()?.to_string());
        let group = Group {
            cmd: label("cmd")?,
            agent: label("agent")?,
            model_key: label("model")?,
            lang: label("lang")?,
            mode: label("mode")?,
            rg_all: row.get("rg_all")?.as_bool()?,
        };
        let mut counts = Counts::default();
        for (name, n) in counts.fields() {
            *n = row.get(name).and_then(JsonValue::as_u64).unwrap_or(0) as usize;
        }
        rows.insert(group, counts);
    }
    (rows.len() as u64 == head.get("rows")?.as_u64()?).then_some(Totals {
        records_bytes: head.get("records_bytes")?.as_u64()?,
        rows,
    })
}

fn days_in(history: &Path) -> Vec<Day> {
    let mut days = BTreeMap::<u64, Day>::new();
    let undone = read_journal(&history.join(FILING)).unwrap_or_default().days;
    for entry in fs::read_dir(history).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str().and_then(|name| name.strip_suffix(".jsonl")) else {
            continue;
        };
        let (name, totals) = match name.strip_suffix(".totals") {
            Some(name) => (name, true),
            None => (name, false),
        };
        let Some(number) = day_number(name) else {
            continue;
        };
        let day = days.entry(number).or_insert(Day {
            number,
            records: None,
            summarized: false,
        });
        if !totals {
            let len = undone
                .get(&number)
                .copied()
                .or_else(|| entry.metadata().ok().map(|meta| meta.len()));
            day.records = len.filter(|len| *len > 0);
        }
    }
    for day in days.values_mut() {
        day.summarized = day_totals(history, day.number)
            .is_some_and(|totals| day.records.is_none_or(|len| len == totals.records_bytes));
    }
    days.into_values().collect()
}

pub(in crate::telemetry) fn days() -> Vec<Day> {
    let _lock = telemetry_lock(true).or_else(|| primary_telemetry_lock(true));
    history_dir().map_or_else(Vec::new, |dir| days_in(&dir))
}

/// Records of `day`, and separately those of the day after it.
pub(in crate::telemetry) fn day_with_next(number: u64) -> Option<(Vec<Event>, Vec<Event>)> {
    let _lock = telemetry_lock(true).or_else(|| primary_telemetry_lock(true));
    let history = history_dir()?;
    let days = days_in(&history);
    let load = |number| {
        let day = days.iter().find(|day| day.number == number)?;
        Some(day_events(&history, day)?.to_vec())
    };
    Some((load(number)?, load(number + 1).unwrap_or_default()))
}

/// Save the totals of a day. `false` if they cannot be saved here.
pub(in crate::telemetry) fn write_totals(day: &Day, rows: &Rows) -> bool {
    let (Some(_lock), Some(_primary_lock)) = (telemetry_lock(false), primary_telemetry_lock(false))
    else {
        return false;
    };
    history_dir().is_some_and(|history| replace_totals(&history, day, rows))
}

/// Replaces the totals in one step, unless the records changed since `day` was read:
/// another report may have saved newer totals, and even deleted the records.
fn replace_totals(history: &Path, day: &Day, rows: &Rows) -> bool {
    let Some(len) = day.records else {
        return false;
    };
    if !days_in(history)
        .iter()
        .any(|now| now.number == day.number && now.records == Some(len))
    {
        return true; // the next report looks again
    }
    let path = totals_path(history, day.number);
    let stage = history.join(format!(".totals-{}.tmp", std::process::id()));
    let written = remove_if_present(&stage).is_ok()
        && write_private_new(&stage, serialize_totals(len, rows).as_bytes()).is_ok()
        && fs::rename(&stage, &path).is_ok()
        && sync_dir(history);
    if !written {
        let _ = fs::remove_file(&stage);
    }
    written
}

/// Delete the full records of days before `oldest`, each only if its totals, read back
/// from disk, cover all of them.
pub(in crate::telemetry) fn expire_records(oldest: u64) {
    let Some(history) = history_dir() else {
        return;
    };
    let expired = |day: &Day| day.number < oldest && day.records.is_some() && day.summarized;
    if !days().iter().any(expired) {
        return;
    }
    let (Some(_lock), Some(_primary_lock)) = (telemetry_lock(false), primary_telemetry_lock(false))
    else {
        return;
    };
    if !primary_log_path()
        .parent()
        .is_some_and(|logs| resume(logs, &history))
    {
        return;
    }
    for day in days_in(&history).iter().filter(|day| expired(day)) {
        let _ = fs::remove_file(records_path(&history, day.number));
    }
}

/// Everything `query` asks for, plus records not filed under a day yet. Those can be
/// from any time, so callers still compare each timestamp with the cutoff.
pub(in crate::telemetry) fn read_history(query: Query) -> History {
    let shared = telemetry_lock(true);
    let include_fallback = shared.is_some();
    let lock = shared.or_else(|| primary_telemetry_lock(true));
    let dir = history_dir();
    let dir = dir.as_deref();
    let mut before = layout(dir, unfiled_logs(include_fallback));
    // Without a lock, records can move while they are read: look again if they did
    for _ in 0..2 {
        let history = read_layout(dir, &before, query);
        if lock.is_some() {
            return history;
        }
        let after = layout(dir, unfiled_logs(include_fallback));
        if before == after {
            return history;
        }
        before = after;
    }
    read_layout(dir, &before, query)
}

#[derive(PartialEq, Eq)]
struct Layout {
    days: Vec<Day>,
    unfiled: Vec<PathBuf>,
}

/// The current days, and those of the `unfiled` logs that are not already in them.
fn layout(history: Option<&Path>, mut unfiled: Vec<PathBuf>) -> Layout {
    if let Some(filed) = history.and_then(|dir| read_journal(&dir.join(FILED))) {
        unfiled.retain(|path| {
            !path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| filed.sources.iter().any(|source| source == name))
        });
    }
    Layout {
        days: history.map_or_else(Vec::new, days_in),
        unfiled,
    }
}

fn read_layout(history: Option<&Path>, layout: &Layout, query: Query) -> History {
    let mut out = History {
        recorded: !layout.days.is_empty(),
        ..History::default()
    };
    let cutoff = query.cutoff.unwrap_or(0);
    let cutoff_day = cutoff / DAY_SECS;
    if let Some(history) = history {
        for day in &layout.days {
            if day.number + query.lookback < cutoff_day {
                continue;
            }
            let whole = day.number * DAY_SECS >= cutoff;
            let use_totals = whole
                && day.summarized
                && (day.records.is_none() || day.number < query.detail_from);
            if use_totals && let Some(totals) = day_totals(history, day.number) {
                out.totals.push((day.number, totals.rows.clone()));
            } else {
                out.events.extend(day_events(history, day));
            }
        }
    }
    for path in &layout.unfiled {
        if let Some(text) = read_log(path) {
            out.recorded |= !text.trim().is_empty();
            out.events
                .push(Arc::new(text.lines().filter_map(parse_event).collect()));
        }
    }
    out
}

/// Remove every filed record and total. Both telemetry locks must be held.
pub(super) fn reset_history(logs: &Path) -> Result<(), String> {
    let history = logs.join("history");
    let entries = match fs::read_dir(&history) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("could not list {}: {e}", history.display())),
    };
    for entry in entries {
        let path = entry
            .map_err(|e| format!("could not list {}: {e}", history.display()))?
            .path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with(".filing")
            || name.starts_with(FILED)
            || name.starts_with(".totals-")
            || name.get(..10).is_some_and(|day| day_number(day).is_some())
        {
            remove_if_present(&path)?;
        }
    }
    let _ = fs::remove_dir(&history); // stays if it holds something trm did not write
    Ok(())
}

/// How many records are stored and still readable in full.
pub(crate) fn recorded_events() -> usize {
    let lock = telemetry_lock(true);
    let history = history_dir();
    let layout = layout(history.as_deref(), unfiled_logs(lock.is_some()));
    let filed = layout.days.iter().filter(|day| day.records.is_some());
    filed
        .filter_map(|day| Some(records_path(history.as_deref()?, day.number)))
        .chain(layout.unfiled.iter().cloned())
        .filter_map(|path| read_log(&path))
        .map(|text| text.lines().count())
        .sum()
}

pub(super) fn today() -> u64 {
    now_secs() / DAY_SECS
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const DAY: u64 = 20_000;

    fn logs(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("trm_history_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn record(day: u64, id: usize) -> String {
        format!(
            "{{\"ts\":{},\"cmd\":\"read\",\"path\":\"file-{id}\",\"lang\":\"text\",\"req_mode\":\"auto\",\"eff_mode\":\"raw\",\"raw_bytes\":1,\"out_bytes\":1,\"raw_tokens\":1,\"out_tokens\":1}}\n",
            day * DAY_SECS + id as u64
        )
    }

    /// Every record a reader would see, by file name label.
    fn visible(logs: &Path) -> Vec<String> {
        let history = logs.join("history");
        let mut unfiled = migrated_log_paths_in(logs);
        unfiled.push(logs.join("events.jsonl"));
        let query = Query {
            cutoff: None,
            detail_from: 0,
            lookback: 0,
        };
        let layout = layout(Some(&history), unfiled);
        let events = read_layout(Some(&history), &layout, query).events;
        let mut seen: Vec<String> = events
            .iter()
            .flat_map(|events| events.iter().map(|e| e.path.clone()))
            .collect();
        seen.sort();
        seen
    }

    fn files(ids: std::ops::Range<usize>) -> Vec<String> {
        ids.map(|id| format!("file-{id}")).collect()
    }

    #[test]
    fn day_names_match_the_calendar_both_ways() {
        assert_eq!(day_name(0), "1970-01-01");
        assert_eq!(day_name(11_016), "2000-02-29");
        assert_eq!(day_name(20_809), "2026-12-22");
        for number in (0..60_000)
            .step_by(17)
            .chain([19_782, 19_783, 20_088, 20_089])
        {
            assert_eq!(day_number(&day_name(number)), Some(number));
        }
        for name in ["2026-02-30", "2026-13-01", "events.jso", "2026-1-011", ""] {
            assert_eq!(day_number(name), None, "{name}");
        }
    }

    #[test]
    fn records_move_to_their_own_day_and_stay_private() {
        let logs = logs("days");
        let main = record(DAY - 1, 0) + &record(DAY, 1) + "torn {\n";
        fs::write(logs.join("events.jsonl"), main).unwrap();
        fs::write(logs.join("events.migrated-9.jsonl"), record(DAY - 1, 2)).unwrap();
        assert!(file_records(&logs, &[], DAY));

        let history = logs.join("history");
        let of = |day| fs::read_to_string(records_path(&history, day)).unwrap();
        // The new log is renamed after the older archive, so the archive comes later by name
        let mut yesterday: Vec<String> = of(DAY - 1).lines().map(str::to_string).collect();
        yesterday.sort();
        assert_eq!(
            yesterday,
            [record(DAY - 1, 0).trim_end(), record(DAY - 1, 2).trim_end()]
        );
        assert_eq!(of(DAY), record(DAY, 1) + "torn {\n");
        for path in [records_path(&history, DAY), records_path(&history, DAY - 1)] {
            let mode = fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(migrated_log_paths_in(&logs).is_empty());
        assert!(!logs.join("events.jsonl").exists());

        // Later records are added; what is there is not rewritten
        fs::write(logs.join("events.jsonl"), record(DAY - 1, 3)).unwrap();
        let before = of(DAY - 1);
        assert!(file_records(&logs, &[], DAY));
        assert_eq!(of(DAY - 1), before + &record(DAY - 1, 3));
        assert_eq!(visible(&logs), files(0..4));
        fs::remove_dir_all(&logs).unwrap();
    }

    #[test]
    fn an_interrupted_move_neither_loses_nor_repeats_records() {
        // Stopped while day files were being written: one is complete, one is torn
        let logs = logs("interrupted");
        let history = logs.join("history");
        fs::write(logs.join("events.jsonl"), record(DAY, 0)).unwrap();
        assert!(file_records(&logs, &[], DAY));
        let len = fs::metadata(records_path(&history, DAY)).unwrap().len();
        let source = record(DAY, 1) + &record(DAY + 1, 2);
        fs::write(logs.join("events.migrated-1.jsonl"), &source).unwrap();
        let append = |day, text: &str| {
            let mut file = open_log(&records_path(&history, day)).unwrap();
            file.write_all(text.as_bytes()).unwrap();
        };
        append(DAY, &record(DAY, 1));
        append(DAY + 1, &record(DAY + 1, 2)[..40]);
        let journal = format!(
            "day {} {len}\nday {} 0\nsource events.migrated-1.jsonl\n",
            day_name(DAY),
            day_name(DAY + 1)
        );
        write_private_new(&history.join(FILING), journal.as_bytes()).unwrap();
        assert_eq!(visible(&logs), files(0..3));
        assert!(file_records(&logs, &[], DAY + 1));
        assert_eq!(visible(&logs), files(0..3));
        assert!(!exists(&history.join(FILING)) && !exists(&history.join(FILED)));
        assert!(migrated_log_paths_in(&logs).is_empty());

        // Stopped after that, with old files left to delete and a new log already started
        fs::write(logs.join("events.migrated-1.jsonl"), &source).unwrap();
        let journal = "source events.migrated-0.jsonl\nsource events.migrated-1.jsonl\n";
        write_private_new(&history.join(FILED), journal.as_bytes()).unwrap();
        fs::write(logs.join("events.jsonl"), record(DAY + 1, 3)).unwrap();
        assert_eq!(visible(&logs), files(0..4));
        assert!(file_records(&logs, &[], DAY + 1));
        assert_eq!(visible(&logs), files(0..4));
        assert!(!logs.join("events.migrated-1.jsonl").exists());
        fs::remove_dir_all(&logs).unwrap();
    }

    #[test]
    fn a_failed_move_leaves_the_records_readable() {
        let logs = logs("failed");
        let history = logs.join("history");
        fs::create_dir_all(records_path(&history, DAY + 1)).unwrap(); // cannot be written
        fs::write(
            logs.join("events.jsonl"),
            record(DAY, 0) + &record(DAY + 1, 1),
        )
        .unwrap();
        assert!(!file_records(&logs, &[], DAY + 1));
        fs::remove_dir(records_path(&history, DAY + 1)).unwrap();
        assert_eq!(visible(&logs), files(0..2));
        assert!(file_records(&logs, &[], DAY + 1));
        assert_eq!(visible(&logs), files(0..2));
        fs::remove_dir_all(&logs).unwrap();
    }

    #[test]
    fn a_flood_fills_only_its_own_day() {
        let logs = logs("flood");
        fs::write(logs.join("events.jsonl"), record(DAY - 1, 0)).unwrap();
        assert!(file_records(&logs, &[], DAY - 1));
        let flood: String = (1..200).map(|id| record(DAY, id)).collect();
        for _ in 0..2 {
            fs::write(logs.join("events.jsonl"), &flood).unwrap();
            assert!(file_records(&logs, &[], DAY));
        }
        fs::write(logs.join("events.jsonl"), record(DAY + 1, 500)).unwrap();
        assert!(file_records(&logs, &[], DAY + 1));

        let day = fs::read_to_string(records_path(&logs.join("history"), DAY)).unwrap();
        assert!(day.len() as u64 <= MAX_DAY_BYTES && day.ends_with('\n'));
        assert!(day.lines().count() > 10);
        assert!(day.lines().all(|line| parse_event(line).is_some()));
        let seen = visible(&logs);
        assert!(seen.contains(&"file-0".into()) && seen.contains(&"file-500".into()));
        fs::remove_dir_all(&logs).unwrap();
    }

    #[test]
    fn a_slow_report_does_not_replace_newer_totals() {
        let logs = logs("slow");
        let history = logs.join("history");
        fs::write(logs.join("events.jsonl"), record(DAY, 0)).unwrap();
        assert!(file_records(&logs, &[], DAY));
        let rows = |calls| {
            let group = Group {
                cmd: "read".into(),
                agent: "a".into(),
                model_key: "m".into(),
                lang: "text".into(),
                mode: "raw".into(),
                rg_all: false,
            };
            let counts = Counts {
                calls,
                ..Counts::default()
            };
            Rows::from([(group, counts)])
        };
        // One report reads the day; a late record comes in, and another report saves both
        let slow = days_in(&history).remove(0);
        fs::write(logs.join("events.jsonl"), record(DAY, 1)).unwrap();
        assert!(file_records(&logs, &[], DAY));
        let current = days_in(&history).remove(0);
        assert!(replace_totals(&history, &current, &rows(2)));
        let saved = || day_totals(&history, DAY).unwrap().rows.clone();
        assert!(replace_totals(&history, &slow, &rows(1)));
        assert_eq!(saved(), rows(2));
        // The same once the records have expired
        fs::remove_file(records_path(&history, DAY)).unwrap();
        assert!(replace_totals(&history, &slow, &rows(1)));
        assert_eq!(saved(), rows(2));
        fs::remove_dir_all(&logs).unwrap();
    }

    #[test]
    fn damaged_totals_are_not_trusted() {
        let group = |cmd: &str| Group {
            cmd: cmd.into(),
            agent: "codex \"x\"".into(),
            model_key: "openai/m".into(),
            lang: "rust".into(),
            mode: "outline".into(),
            rg_all: cmd == "rg",
        };
        let mut counts = Counts::default();
        for (n, (_, field)) in counts.fields().into_iter().enumerate() {
            *field = n + 1;
        }
        let rows = Rows::from([(group("read"), counts), (group("rg"), Counts::default())]);
        let text = serialize_totals(77, &rows);
        let totals = parse_totals(&text).unwrap();
        assert_eq!((totals.records_bytes, totals.rows), (77, rows));

        let first_lines = text.lines().take(2).collect::<Vec<_>>().join("\n");
        for bad in ["", "{}", &first_lines, &text[..text.len() - 5]] {
            assert!(parse_totals(bad).is_none(), "{bad}");
        }
    }
}
