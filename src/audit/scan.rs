use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::{JsonParser, JsonValue};

use super::codex::{self, Output, Saved, extract_codex_cmds, extract_codex_output};
use super::matching::{count_calls, has_hook};
use super::{AuditBucket, BypassSample, Call, Calls, End, OutputTotals, mark_counted};

/// A command, and an id that every copy of its call has, if the row gives one.
pub(super) type Found = (Option<String>, String);

pub(super) type ScanSessionsResult = (
    BTreeMap<String, AuditBucket>,
    BTreeMap<String, AuditBucket>,
    Vec<BypassSample>,
    BTreeMap<&'static str, usize>,
    usize,
    // Codex's compressed logs, which are not read
    usize,
    u64,
);

/// What earlier lines of a transcript say about the next ones. An unfinished last line is
/// read again later, which only sets the same values again.
struct Context {
    model: String,
    ts: Option<u64>,
    saved: Saved,
    /// When each of Claude's calls ended
    ends: HashMap<String, End>,
}

struct CachedAuditFile {
    len: u64,
    modified: Option<SystemTime>,
    exclude_undated: bool,
    complete_offset: u64,
    complete_entries: usize,
    context: Context,
    entries: Vec<(Option<String>, Call)>,
    outputs: Vec<Output>,
    complete_outputs: usize,
}

impl Default for CachedAuditFile {
    fn default() -> Self {
        Self {
            len: 0,
            modified: None,
            exclude_undated: false,
            complete_offset: 0,
            complete_entries: 0,
            context: Context {
                model: "unknown".to_string(),
                ts: None,
                saved: Saved::new(),
                ends: HashMap::new(),
            },
            entries: Vec::new(),
            outputs: Vec::new(),
            complete_outputs: 0,
        }
    }
}

#[derive(PartialEq, Eq)]
struct Transcript {
    agent: String,
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Default)]
pub struct AuditCache {
    // Only the standalone audit reports how much of each tool result Codex read.
    count_output: bool,
    files: HashMap<(String, PathBuf), CachedAuditFile>,
    buf: Vec<u8>,
    previous: Vec<Transcript>,
    oldest: Option<u64>,
    last_cutoff: Option<u64>,
}

impl AuditCache {
    /// Equality at the cutoff still counts. A clock moving back can bring records back.
    fn reusable(&self, files: &[Transcript], cutoff: Option<u64>) -> bool {
        self.previous == files
            && match (self.last_cutoff, cutoff) {
                (None, None) => true,
                (Some(last), Some(next)) => last <= next && self.oldest.is_none_or(|ts| next <= ts),
                _ => false,
            }
    }

    /// The dashboard may keep its last result until a call or file ages out, a
    /// transcript changes, or the caller reports new hook evidence.
    pub(super) fn refresh(
        &mut self,
        cutoff: Option<u64>,
        force: bool,
    ) -> Option<ScanSessionsResult> {
        self.refresh_files(transcripts(cutoff, None), cutoff, force)
    }

    fn refresh_files(
        &mut self,
        files: Vec<Transcript>,
        cutoff: Option<u64>,
        force: bool,
    ) -> Option<ScanSessionsResult> {
        if !force && self.reusable(&files, cutoff) {
            return None;
        }
        // Release cached commands when their transcript leaves the window or is deleted.
        let paths: std::collections::HashSet<_> =
            files.iter().map(|f| (&f.agent, &f.path)).collect();
        self.files
            .retain(|(agent, path), _| paths.contains(&(agent, path)));
        let result = scan_files(&files, cutoff, false, self);
        self.previous = files;
        self.last_cutoff = cutoff;
        Some(result)
    }
}

pub(super) fn scan_sessions(
    cutoff: Option<u64>,
    exclude_undated: bool,
    agent_filter: Option<&str>,
    count_output: bool,
) -> ScanSessionsResult {
    // An explicit cutoff uses transcript timestamps even for restored files.
    let files = transcripts(if exclude_undated { None } else { cutoff }, agent_filter);
    scan_files(
        &files,
        cutoff,
        exclude_undated,
        &mut AuditCache {
            count_output,
            ..Default::default()
        },
    )
}

fn transcripts(file_cutoff: Option<u64>, agent_filter: Option<&str>) -> Vec<Transcript> {
    let mut files = Vec::new();
    let home_path = crate::config::Config::home_dir();
    let want_agent = |name: &str| -> bool { agent_filter.is_none_or(|f| f == name) };

    if let Ok(custom) = env::var("TRM_AUDIT_DIR") {
        if let Some((agent, dir)) = custom.split_once(':') {
            list_dir(agent, Path::new(dir), file_cutoff, &mut files);
        }
    } else {
        let dirs: &[(&str, PathBuf)] = &[
            ("codex", crate::config::codex_home().join("sessions")),
            ("claude", crate::config::claude_home().join("projects")),
            ("copilot", home_path.join(".copilot").join("session-state")),
            ("pi", home_path.join(".pi").join("agent").join("sessions")),
            ("freepaw", home_path.join(".freepaw").join("sessions")),
        ];
        for (agent, dir) in dirs {
            if want_agent(agent) && dir.exists() {
                list_dir(agent, dir, file_cutoff, &mut files);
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
                    add_file("agy", transcript, file_cutoff, &mut files);
                }
            }
        }
    }

    files
}

fn scan_files(
    files: &[Transcript],
    cutoff: Option<u64>,
    exclude_undated: bool,
    cache: &mut AuditCache,
) -> ScanSessionsResult {
    let now = crate::telemetry::now_secs();
    let mut by_agent: BTreeMap<String, AuditBucket> = BTreeMap::new();
    let mut by_model: BTreeMap<String, AuditBucket> = BTreeMap::new();
    let mut samples = Vec::new();
    let mut runner_candidates = BTreeMap::new();
    let mut calls = Calls::default();
    let (mut files_scanned, mut compressed) = (0, 0);
    for file in files {
        if file.path.extension().is_some_and(|e| e == "zst") {
            // For a date, files of any age are listed
            compressed += usize::from(file_passes_cutoff(&file.path, cutoff));
            continue;
        }
        files_scanned += 1;
        scan_file(&file.agent, &file.path, exclude_undated, &mut calls, cache);
    }
    // Only now is it known when each call first ran
    mark_counted(&mut calls.all, cutoff, exclude_undated);
    cache.oldest = calls
        .all
        .iter()
        .filter(|c| c.counted)
        .filter_map(|c| c.ts.or(c.no_later_than))
        .min();
    calls.set_ends();
    if cache.count_output {
        let read = OutputTotals::of(&calls.outputs, cutoff, exclude_undated);
        if read.calls > 0 {
            by_agent.entry("codex".to_string()).or_default().output = read;
        }
    }
    // The calls of the day before still claim their own events, though they do not count
    let hook_events = calls
        .all
        .iter()
        .filter(|call| call.counted && has_hook(&call.agent))
        .filter_map(|call| call.ts)
        .min()
        .map(|first| crate::telemetry::load_session_cmd_timestamps(first.saturating_sub(86_400)))
        .unwrap_or_default();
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
        compressed,
        now,
    )
}

fn file_passes_cutoff(path: &Path, cutoff: Option<u64>) -> bool {
    let Some(c) = cutoff else {
        return true;
    };
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    recent_enough(meta.modified().ok(), c)
}

fn recent_enough(modified: Option<SystemTime>, cutoff: u64) -> bool {
    modified.is_none_or(|mtime| {
        mtime
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            >= cutoff
    })
}

pub(crate) fn collect_jsonl_files(dir: &Path, cutoff: Option<u64>, out: &mut Vec<PathBuf>) {
    collect_files(dir, "jsonl", cutoff, out);
}

fn collect_files(dir: &Path, extension: &str, cutoff: Option<u64>, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        // The entry's own type: a symlinked folder could loop back
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            collect_files(&p, extension, cutoff, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some(extension)
            && file_passes_cutoff(&p, cutoff)
        {
            out.push(p);
        }
    }
}

/// FreePaw's chats: one JSON file each. The folders beside them hold what the user attached.
fn collect_freepaw_chats(dir: &Path, cutoff: Option<u64>, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    out.extend(entries.map(|entry| entry.path()).filter(|path| {
        path.extension().is_some_and(|e| e == "json") && file_passes_cutoff(path, cutoff)
    }));
}

fn session_id_for_transcript(agent: &str, path: &Path) -> Option<String> {
    match agent {
        "agy" | "antigravity" => path
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().into_owned()),
        // A subagent's file is in `<session>/subagents/`, and trm logs the session
        "claude" => path
            .ancestors()
            .find(|p| p.file_name().is_some_and(|name| name == "subagents"))
            .and_then(Path::parent)
            .map_or_else(|| path.file_stem(), Path::file_name)
            .map(|s| s.to_string_lossy().into_owned()),
        _ => None,
    }
}

fn list_dir(agent: &str, dir: &Path, cutoff: Option<u64>, out: &mut Vec<Transcript>) {
    let mut files = Vec::new();
    if agent == "freepaw" {
        collect_freepaw_chats(dir, None, &mut files);
    } else {
        collect_files(dir, "jsonl", None, &mut files);
    }
    if agent == "codex" {
        // Codex compresses its sessions after a while. They are only counted
        collect_files(dir, "zst", None, &mut files);
    }
    for path in files {
        add_file(agent, path, cutoff, out);
    }
}

fn add_file(agent: &str, path: PathBuf, cutoff: Option<u64>, out: &mut Vec<Transcript>) {
    let Ok(meta) = fs::metadata(&path) else {
        return;
    };
    let modified = meta.modified().ok();
    if cutoff.is_none_or(|c| recent_enough(modified, c)) {
        out.push(Transcript {
            agent: agent.into(),
            path,
            len: meta.len(),
            modified,
        });
    }
}

fn scan_file(
    agent: &str,
    path: &Path,
    exclude_undated: bool,
    calls: &mut Calls,
    cache: &mut AuditCache,
) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    let len = meta.len();
    let modified = meta.modified().ok();
    let key = (agent.to_string(), path.to_path_buf());
    let cached = cache.files.entry(key).or_default();

    let unchanged = cached.len == len
        && cached.modified == modified
        && cached.exclude_undated == exclude_undated;
    if !unchanged {
        // Shorter than what was read (even bytes appended mid-read), or the same length
        // yet changed: rewritten, so nothing cached can be trusted
        let reset = len < cached.complete_offset
            || len <= cached.len
            || cached.exclude_undated != exclude_undated;
        if reset {
            *cached = CachedAuditFile {
                exclude_undated,
                ..CachedAuditFile::default()
            };
        } else {
            cached.entries.truncate(cached.complete_entries);
            cached.outputs.truncate(cached.complete_outputs);
        }

        let Ok(mut file) = fs::File::open(path) else {
            return;
        };
        if cached.complete_offset > 0 && file.seek(SeekFrom::Start(cached.complete_offset)).is_err()
        {
            *cached = CachedAuditFile {
                exclude_undated,
                ..CachedAuditFile::default()
            };
            if file.seek(SeekFrom::Start(0)).is_err() {
                return;
            }
        }

        let session_id = session_id_for_transcript(agent, path);
        let mut reader = BufReader::with_capacity(256 * 1024, file);
        let buf = &mut cache.buf;

        loop {
            buf.clear();
            let Ok(n) = reader.read_until(b'\n', buf) else {
                break;
            };
            if n == 0 {
                break;
            }
            let complete = buf.ends_with(b"\n");
            let line_bytes = buf.strip_suffix(b"\n").unwrap_or(buf);
            let line_bytes = line_bytes.strip_suffix(b"\r").unwrap_or(line_bytes);
            // A stray byte in a tool's output does not undo the rest of the row
            let line = String::from_utf8_lossy(line_bytes);
            scan_audit_line(
                agent,
                &line,
                exclude_undated,
                session_id.as_deref(),
                &mut cached.context,
                &mut cached.entries,
            );
            if cache.count_output && agent == "codex" {
                let output = extract_codex_output(&line, cached.context.ts);
                cached.outputs.extend(output);
            }
            if complete {
                cached.complete_offset += n as u64;
                cached.complete_entries = cached.entries.len();
                cached.complete_outputs = cached.outputs.len();
            }
        }
        cached.len = len;
        cached.modified = modified;
        cached.exclude_undated = exclude_undated;
        // One huge line should not keep its memory for the life of `trm ui`
        if buf.capacity() > 1 << 20 {
            *buf = Vec::with_capacity(64 << 10);
        }
    }

    for (id, call) in &cached.entries {
        calls.add(id.clone(), call.clone());
    }
    for (id, &end) in &cached.context.ends {
        calls.add_end(id, end);
    }
    calls.outputs.extend_from_slice(&cached.outputs);
}

fn scan_audit_line(
    agent: &str,
    line: &str,
    exclude_undated: bool,
    session_id: Option<&str>,
    context: &mut Context,
    entries: &mut Vec<(Option<String>, Call)>,
) {
    if agent == "freepaw" {
        entries.extend(freepaw_calls(line).unwrap_or_default());
        return;
    }
    // Most rows run nothing, and finding that out is much faster than parsing them
    let row = may_run_commands(agent, line)
        .then(|| JsonParser::parse(line).ok())
        .flatten();
    // What a row that ran a command says itself, before anything in the text of its calls
    let own = |key: &str| Some(row.as_ref()?.get(key)?.as_str()?.to_string());
    let model = row.as_ref().and_then(|row| {
        let model = row.get("message")?.get("model")?.as_str()?;
        Some(model.to_string())
    });
    if let Some(m) = model.or_else(|| extract_json_string_field(line, "\"model\""))
        && !m.is_empty()
    {
        context.model = m;
    }
    let mut timed = false;
    if let Some(ts_str) = own("timestamp")
        .or_else(|| own("created_at"))
        .or_else(|| extract_json_string_field(line, "\"timestamp\""))
        .or_else(|| extract_json_string_field(line, "\"created_at\""))
    {
        if let Some(secs) = parse_iso8601_utc(&ts_str) {
            context.ts = Some(secs);
            timed = true;
        } else if exclude_undated {
            context.ts = None;
        }
    }
    if agent == "claude" {
        for (id, end) in extract_claude_ends(line) {
            let known = context.ends.entry(id).or_insert(end);
            *known = end.min(*known);
        }
    }

    let Some(row) = &row else {
        return;
    };
    let cmds = match agent {
        "agy" | "antigravity" => extract_antigravity_cmds(row),
        "codex" => extract_codex_cmds(row, &mut context.saved),
        "claude" => extract_claude_cmds(row),
        "copilot" => extract_copilot_cmds(row),
        "pi" => extract_pi_cmds(row),
        _ => Vec::new(),
    };

    // Claude records its session and the working folder on each line. The path says the
    // session for others, and nothing says the folder
    let of_claude = |key| own(key).filter(|value| agent == "claude" && !value.is_empty());
    let cwd = of_claude("cwd");
    let session = of_claude("sessionId").or_else(|| session_id.map(str::to_string));
    for (id, cmd) in cmds {
        let call = Call {
            agent: agent.to_string(),
            ts: context.ts,
            timed,
            no_later_than: None,
            end: None,
            counted: false,
            model: context.model.clone(),
            cmd,
            classified: Default::default(),
            cwd: cwd.clone(),
            sessions: session.clone().into_iter().collect(),
        };
        entries.push((id, call));
    }
}

/// The commands of a chat FreePaw saved, which is one JSON object on one line. Text in it
/// could look like a time or a model, so both are read only where FreePaw writes them.
fn freepaw_calls(chat: &str) -> Option<Vec<(Option<String>, Call)>> {
    let chat = JsonParser::parse(chat).ok()?;
    let model = chat.get("model")?.as_str()?;
    // By the ID of the call. Older chats, and calls that were skipped, have none
    let started: HashMap<&str, u64> = match chat.get("command_started_ms") {
        Some(JsonValue::Object(times)) => times
            .iter()
            .filter_map(|(id, time)| match time {
                JsonValue::Num(ms) if *ms >= 1000.0 => Some((id.as_str(), *ms as u64 / 1000)),
                _ => None,
            })
            .collect(),
        _ => HashMap::new(),
    };
    // What was said before the chat was shortened is in `archive`
    let items = ["archive", "input"]
        .into_iter()
        .filter_map(|part| chat.get(part)?.as_array())
        .flatten();
    let calls = items.filter_map(|item| {
        let is = |key: &str, value: &str| item.get(key).and_then(JsonValue::as_str) == Some(value);
        if !is("type", "function_call") || !is("name", "shell") {
            return None;
        }
        let arguments = JsonParser::parse(item.get("arguments")?.as_str()?).ok()?;
        let id = item.get("call_id")?.as_str();
        let ts = id.and_then(|id| started.get(id).copied());
        let call = Call {
            agent: "freepaw".to_string(),
            ts,
            timed: ts.is_some(),
            no_later_than: None,
            end: None,
            counted: false,
            model: model.to_string(),
            cmd: arguments.get("command")?.as_str()?.to_string(),
            classified: Default::default(),
            cwd: None,
            sessions: Vec::new(),
        };
        Some((id.map(str::to_string), call))
    });
    let mut calls: Vec<_> = calls.collect();
    // A chat holds its commands in order, so one without a time ran before the next with one
    let mut next = None;
    for (_, call) in calls.iter_mut().rev() {
        next = call.ts.or(next);
        call.no_later_than = next;
    }
    Some(calls)
}

/// Whether a row can hold a shell command, by the words every such row has.
fn may_run_commands(agent: &str, line: &str) -> bool {
    match agent {
        "agy" | "antigravity" => line.contains("\"run_command\""),
        "codex" => codex::may_run_commands(line),
        "claude" => line.contains("\"Bash\"") && line.contains("\"tool_use\""),
        "copilot" => line.contains("\"tool.execution_start\""),
        "pi" => line.contains("\"toolCall\"") && line.contains("\"bash\""),
        _ => false,
    }
}

/// Every object in `value`, however deep, in the order written.
fn objects<'a>(value: &'a JsonValue, found: &mut Vec<&'a JsonValue>) {
    match value {
        JsonValue::Object(entries) => {
            found.push(value);
            for (_, value) in entries {
                objects(value, found);
            }
        }
        JsonValue::Array(items) => {
            for item in items {
                objects(item, found);
            }
        }
        _ => {}
    }
}

/// The objects of a row whose `keys` have these values.
fn matching<'a>(row: &'a JsonValue, keys: &[(&str, &[&str])]) -> Vec<&'a JsonValue> {
    let mut found = Vec::new();
    objects(row, &mut found);
    found.retain(|object| {
        keys.iter().all(|(key, values)| {
            let value = object.get(key).and_then(JsonValue::as_str);
            value.is_some_and(|value| values.contains(&value))
        })
    });
    found
}

fn extract_antigravity_cmds(row: &JsonValue) -> Vec<Found> {
    let mut found = Vec::new();
    objects(row, &mut found);
    found
        .into_iter()
        .filter_map(|object| object.get("CommandLine")?.as_str())
        .map(|cmd| (None, without_second_quotes(cmd)))
        .collect()
}

/// Antigravity sometimes writes the command as JSON inside the JSON.
fn without_second_quotes(cmd: &str) -> String {
    if let Ok(JsonValue::Str(decoded)) = JsonParser::parse(cmd) {
        return decoded;
    }
    // Or only puts quotes around it. A quote between them is the command's own
    cmd.strip_prefix('"')
        .and_then(|cmd| cmd.strip_suffix('"'))
        .filter(|cmd| !cmd.contains('"'))
        .unwrap_or(cmd)
        .to_string()
}

/// Claude stores a call again in `api-request-blob` rows and a subagent's calls also in the
/// `progress` rows of its parent, and a resumed session copies rows: the ids tell. They are
/// read wherever a row holds the call.
fn extract_claude_cmds(row: &JsonValue) -> Vec<Found> {
    matching(row, &[("type", &["tool_use"]), ("name", &["Bash"])])
        .into_iter()
        .filter_map(|call| {
            let cmd = call.get("input")?.get("command")?.as_str()?;
            let id = call.get("id").and_then(JsonValue::as_str);
            Some((id.map(str::to_string), cmd.to_string()))
        })
        .collect()
}

/// The calls that ended, if this row says so, and when. A call moved to the background gets
/// a result at once and ends with a notification. A stored request repeats both later.
fn extract_claude_ends(line: &str) -> Vec<(String, End)> {
    // These are long and name their type first; in another order the full check finds it
    if extract_json_string_field(line, "\"type\"").as_deref() == Some("api-request-blob") {
        return Vec::new();
    }
    let result = line.contains("\"tool_result\"");
    if !result && !(line.contains("<tool-use-id>") && line.contains("<status>")) {
        return Vec::new();
    }
    let ends = if result {
        claude_result_ids(line)
    } else {
        claude_notice_id(line)
    };
    let Some((time, ids)) = ends else {
        return Vec::new();
    };
    let Some(end) = parse_iso8601_utc(&time) else {
        return Vec::new();
    };
    let end = if result {
        End::Result(end)
    } else {
        End::Notice(end)
    };
    ids.into_iter().map(|id| (id, end)).collect()
}

/// When a row brought back results, and for which calls. The results are most of a
/// transcript, so their text is passed over.
fn claude_result_ids(line: &str) -> Option<(String, Vec<String>)> {
    let mut row = JsonParser::parse_only(line, |depth, key| match depth {
        1 => matches!(key, "type" | "timestamp" | "message" | "toolUseResult"),
        2 => matches!(key, "content" | "backgroundTaskId"),
        // The items of `content`
        4 => matches!(key, "type" | "tool_use_id"),
        _ => false,
    })
    .ok()?;
    let runs_on = row
        .get("toolUseResult")
        .is_some_and(|result| result.get("backgroundTaskId").is_some());
    if row.get("type")?.as_str()? != "user" || runs_on {
        return None;
    }
    // Rows of subagents have no `toolUseResult`: only the text says that a call runs on
    if row.get("toolUseResult").is_none() && line.contains("background") {
        row = JsonParser::parse(line).ok()?;
    }
    let ids = row
        .get("message")?
        .get("content")?
        .as_array()?
        .iter()
        .filter(|item| item.get("type").and_then(|v| v.as_str()) == Some("tool_result"))
        .filter(|item| !item.get("content").is_some_and(says_it_runs_on))
        .filter_map(|item| Some(item.get("tool_use_id")?.as_str()?.to_string()))
        .collect();
    Some((row.get("timestamp")?.as_str()?.to_string(), ids))
}

/// Whether a result is the message that the command runs on in the background. Older
/// versions put it in plain text after the output so far.
fn says_it_runs_on(content: &JsonValue) -> bool {
    let says = |text: &str| {
        text.lines().any(|line| {
            line.starts_with("{\"resultType\":\"task\"") && line.contains("\"status\":\"working\"")
                || line.starts_with("Command ")
                    && line.contains("background")
                    && line.contains(" Output is being written to: ")
        })
    };
    match content.as_array() {
        Some(items) => items
            .iter()
            .filter_map(|item| item.get("text")?.as_str())
            .any(says),
        None => content.as_str().is_some_and(says),
    }
}

/// When a notification about a background call came, and which call it was.
fn claude_notice_id(line: &str) -> Option<(String, Vec<String>)> {
    let row = JsonParser::parse(line).ok()?;
    if row.get("type")?.as_str()? != "queue-operation" {
        return None;
    }
    let text = row.get("content")?.as_str()?;
    let (_, rest) = text.split_once("<tool-use-id>")?;
    let id = rest.split_once("</tool-use-id>")?.0.to_string();
    Some((row.get("timestamp")?.as_str()?.to_string(), vec![id]))
}

fn extract_copilot_cmds(row: &JsonValue) -> Vec<Found> {
    let tools: &[&str] = &["bash", "shell", "powershell"];
    matching(row, &[("toolName", tools)])
        .into_iter()
        .filter_map(|call| {
            let cmd = call.get("arguments")?.get("command")?.as_str()?;
            Some((copied_id(row, call.get("toolCallId"), cmd), cmd.to_string()))
        })
        .collect()
}

fn extract_pi_cmds(row: &JsonValue) -> Vec<Found> {
    matching(row, &[("type", &["toolCall"]), ("name", &["bash"])])
        .into_iter()
        .filter_map(|call| {
            let cmd = call.get("arguments")?.get("command")?.as_str()?;
            Some((copied_id(row, call.get("id"), cmd), cmd.to_string()))
        })
        .collect()
}

/// An id for a call that a branched session copies. Some models number the calls of each
/// session from zero, so only the same command at the same time is the same call.
fn copied_id(row: &JsonValue, id: Option<&JsonValue>, cmd: &str) -> Option<String> {
    let time = row.get("timestamp")?.as_str()?;
    Some(format!("{} {time} {cmd}", id?.as_str()?))
}

pub(super) fn extract_json_string_field(line: &str, key_quoted: &str) -> Option<String> {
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

pub(super) fn parse_quoted_str(s: &str, start: usize, quote: u8) -> Option<(String, usize)> {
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
            if bytes[i] == b'u'
                && let Some(ch) = s
                    .get(i + 1..i + 5)
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                    .and_then(char::from_u32)
            {
                out.push(ch);
                i += 5;
                continue;
            }
            match bytes[i] {
                b'"' => out.push('"'),
                b'\'' => out.push('\''),
                b'`' => out.push('`'),
                b'\\' => out.push('\\'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                // Any other escaped character stands for itself, whatever its width
                _ => {
                    let ch = s[i..].chars().next()?;
                    out.push(ch);
                    i += ch.len_utf8();
                    continue;
                }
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
mod cache_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn quoted_strings_with_non_ascii_after_escapes_do_not_panic() {
        assert_eq!(
            parse_quoted_str(r#""echo \u000é""#, 0, b'"'),
            Some((r"echo u000é".to_string(), 14))
        );
        assert_eq!(
            parse_quoted_str(r#""echo \é""#, 0, b'"'),
            Some(("echo é".to_string(), 10))
        );
        assert_eq!(
            parse_quoted_str(r#""a \u00e9 b""#, 0, b'"'),
            Some(("a é b".to_string(), 12))
        );
    }

    #[cfg(unix)]
    #[test]
    fn transcript_walk_does_not_follow_directory_symlinks() {
        let dir = env::temp_dir().join(format!("trm_jsonl_loop_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a")).unwrap();
        fs::write(dir.join("a/s.jsonl"), "{}\n").unwrap();
        std::os::unix::fs::symlink(&dir, dir.join("a/loop")).unwrap();
        let mut files = Vec::new();
        collect_jsonl_files(&dir, None, &mut files);
        assert_eq!(files, [dir.join("a/s.jsonl")]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unchanged_dashboard_audits_skip_counting_until_an_input_or_the_window_changes() {
        let dir = env::temp_dir().join(format!("trm_audit_idle_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("session.jsonl");
        let line = r#"{"timestamp":"2026-12-18T00:00:00Z","type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"trm git status\"}"}"#;
        let ts = parse_iso8601_utc("2026-12-18T00:00:00Z").unwrap();
        let mut cache = AuditCache::default();
        let mut refresh = |cutoff, force| {
            let mut files = Vec::new();
            list_dir("codex", &dir, None, &mut files);
            cache
                .refresh_files(files, Some(cutoff), force)
                .map(|scan| scan.0.values().map(AuditBucket::adopted).sum::<usize>())
        };
        fs::write(&file, format!("{line}\n")).unwrap();
        assert_eq!(refresh(ts - 1, true), Some(1));
        assert_eq!(refresh(ts, false), None);
        assert_eq!(refresh(ts + 1, false), Some(0));
        assert_eq!(refresh(ts + 2, false), None);
        assert_eq!(refresh(ts, false), Some(1)); // clock went back
        assert_eq!(refresh(ts, true), Some(1)); // new hook evidence
        fs::write(&file, format!("{line}\n{line}\n")).unwrap();
        assert_eq!(refresh(ts, false), Some(2));
        assert_eq!(refresh(ts, false), None);
        fs::remove_file(&file).unwrap();
        assert_eq!(refresh(ts, false), Some(0));
        assert!(cache.files.is_empty());
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn audit_cache_handles_append_partial_line_window_change_and_truncation() {
        let dir = env::temp_dir().join(format!("trm_audit_cache_test_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rollout-audit-sid.jsonl");

        let line1 = r#"{"timestamp":"2026-12-18T00:00:00Z","model":"gpt-5","type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"trm git status\"}"}"#;
        let partial = r#"{"timestamp":"2026-12-18T00:01:00Z","type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"git "#;
        fs::write(&file, format!("{line1}\n{partial}")).unwrap();

        let mut cache = AuditCache::default();
        let mut calls = Calls::default();
        scan_file("codex", &file, false, &mut calls, &mut cache);
        assert_eq!(calls.all.len(), 1);
        assert_eq!(calls.all[0].cmd, "trm git status");

        // Replaying reuses cached entries without re-reading.
        let mut calls2 = Calls::default();
        scan_file("codex", &file, false, &mut calls2, &mut cache);
        assert_eq!(calls2.all.len(), 1);
        assert!(std::ptr::eq(
            calls.all[0].segments(),
            calls2.all[0].segments()
        ));

        // Complete the partial line: must resume cleanly without duplicating line1.
        let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
        writeln!(f, r#"diff\"}}"}}"#).unwrap();
        drop(f);

        let mut calls3 = Calls::default();
        scan_file("codex", &file, false, &mut calls3, &mut cache);
        assert_eq!(calls3.all.len(), 2);
        assert_eq!(calls3.all[0].cmd, "trm git status");
        assert_eq!(calls3.all[1].cmd, "git diff");
        assert_eq!(calls3.all[1].model, "gpt-5");

        // Truncate/replace with a shorter file.
        fs::write(&file, format!("{line1}\n")).unwrap();
        let mut calls4 = Calls::default();
        scan_file("codex", &file, false, &mut calls4, &mut cache);
        assert_eq!(calls4.all.len(), 1);

        // Rewritten in place with the same length and a newer time: read again
        let same_len = line1.replace("trm git status", "trm git stats!");
        fs::write(&file, format!("{same_len}\n")).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let mut calls5 = Calls::default();
        scan_file("codex", &file, false, &mut calls5, &mut cache);
        assert_eq!(calls5.all.len(), 1);
        assert_eq!(calls5.all[0].cmd, "trm git stats!");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_growing_codex_session_keeps_its_saved_helpers_until_it_is_rewritten() {
        let dir = env::temp_dir().join(format!("trm_audit_saved_test_{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rollout.jsonl");
        let row = |script: &str| {
            format!("{{\"type\":\"custom_tool_call\",\"name\":\"exec\",\"input\":\"{script}\"}}\n")
        };
        let save = row("store('r',`async(cmd)=>tools.exec_command({cmd})`)");
        let call = row("eval(load('r'))('trm git status')");
        let mut cache = AuditCache {
            count_output: true,
            ..Default::default()
        };
        let mut scan = |text: &str| {
            fs::write(&file, text).unwrap();
            let mut calls = Calls::default();
            scan_file("codex", &file, false, &mut calls, &mut cache);
            assert_eq!(calls.outputs.len(), text.matches("_output\"").count());
            calls.all.len()
        };
        let output = "{\"payload\":{\"type\":\"custom_tool_call_output\",\"call_id\":\"a\",\"output\":\"x\"}}";
        let call = format!("{call}{output}\n");
        assert_eq!(scan(&save), 0);
        assert_eq!(scan(&format!("{save}{call}")), 1);
        let mut dashboard = Calls::default();
        scan_file(
            "codex",
            &file,
            false,
            &mut dashboard,
            &mut AuditCache::default(),
        );
        assert_eq!(dashboard.all.len(), 1);
        assert!(dashboard.outputs.is_empty());
        // The last line is not finished yet, then it is
        let half = &call[..call.len() / 4];
        // Whole but for its line end, a row counts, and once
        assert_eq!(scan(&format!("{save}{call}{}", call.trim_end())), 2);
        assert_eq!(scan(&format!("{save}{call}{half}")), 1);
        assert_eq!(scan(&format!("{save}{call}{call}")), 2);
        // A shorter file is another session, which saved nothing
        assert_eq!(scan(&call), 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
