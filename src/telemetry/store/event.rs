//! Stored event fields, token estimates, and JSON compatibility.

// Independent facts needed by ripgrep tuning recommendations.
pub(crate) const RG_DEFAULT_LIMITS: u8 = 1;
// Bit 2 in older records said only that some default cap was hit, and bit 4 that a search had
// few enough matches to show whole functions, which trm no longer does.
pub(crate) const RG_TOTAL_CAP_HIT: u8 = 8;
pub(crate) const RG_PER_FILE_CAP_HIT: u8 = 16;
pub(crate) const SEARCH_SINGLE_FILE: u8 = 32;
// Older logs cannot distinguish intact rows from lines shortened by --max-chars.
pub(crate) const RG_COMPLETE_ROWS: u8 = 64;

/// The most output of one call that counts as avoided. Agents cut a result at 8 to 40 KB
/// themselves, so nobody would have read the 62 MB one search in a minified file printed.
const MAX_AVOIDABLE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct Event {
    pub ts: u64,
    pub cmd: String,
    pub agent: String,
    pub session: Option<String>,
    pub provider: String,
    pub model: String,
    pub path: String,
    pub location: Option<String>,
    pub fp: Option<String>,
    pub lang: String,
    pub req_mode: String,
    pub eff_mode: String,
    pub range: Option<String>,
    pub total_lines: usize,
    pub raw_bytes: usize,
    pub out_bytes: usize,
    pub raw_tokens: usize,
    pub out_tokens: usize,
    pub map_output_tokens: Option<usize>,
    pub search_tuning: u8,
    /// Of the settings the call used: the outline limits, or those of a search
    pub config_profile: Option<String>,
}

impl Event {
    /// The raw bytes and tokens that savings are measured against. `raw_bytes` stays what
    /// the tool printed: retries and recommendations compare that.
    pub(in crate::telemetry) fn avoidable(&self) -> (usize, usize) {
        let bytes = self.raw_bytes.min(MAX_AVOIDABLE_BYTES.max(self.out_bytes));
        if bytes == self.raw_bytes {
            return (bytes, self.raw_tokens);
        }
        let tokens = (self.raw_tokens as u128 * bytes as u128 / self.raw_bytes as u128) as usize;
        (bytes, tokens.max(self.out_tokens.min(self.raw_tokens)))
    }

    pub(in crate::telemetry) fn model_key(&self) -> String {
        if self.provider == "unknown" && self.model == "unknown" {
            match self.agent.trim() {
                "" => "unknown".to_string(),
                agent => agent.to_string(),
            }
        } else if self.provider == "unknown" {
            self.model.clone()
        } else if self.model == "unknown" {
            format!("{}/unknown", self.provider)
        } else {
            format!("{}/{}", self.provider, self.model)
        }
    }

    /// Distinguishes explicit `--raw` from ranged slices (`slice`) and auto
    /// small/never-expand passthroughs (`pass`) for display and `by_mode` rollups.
    pub fn display_mode(&self) -> &str {
        // Exact native reads (including older cat records) have no line count.
        if self.eff_mode == "raw" {
            if self.range.is_some() {
                "slice"
            } else if self.req_mode == "raw" || (self.cmd == "read" && self.total_lines == 0) {
                "raw"
            } else {
                "pass"
            }
        } else {
            &self.eff_mode
        }
    }
}

/// Empirical bytes-per-token factor scaled by 10 for integer fixed-point math.
pub fn bytes_per_token_x10(lang: &str) -> usize {
    match lang {
        "json" => 32,
        "yaml" | "toml" | "sql" => 35,
        "git" | "search" | "fs" | "cargo" | "swiftc" => 37,
        "swift" | "rust" | "ts" | "js" | "go" | "c-like" | "kotlin" | "python" | "shell"
        | "code" => 38,
        "markdown" | "text" => 42,
        _ => 40,
    }
}

pub fn estimate_tokens_for_lang(bytes: usize, lang: &str) -> usize {
    if bytes == 0 {
        return 0;
    }
    (bytes * 10).div_ceil(bytes_per_token_x10(lang))
}

pub(in crate::telemetry) fn serialize_event(e: &Event) -> String {
    let jstr = crate::json::json_string;
    let range_json = match &e.range {
        Some(r) => jstr(r),
        None => "null".to_string(),
    };
    let session_json = match &e.session {
        Some(s) => jstr(s),
        None => "null".to_string(),
    };
    let fp_json = e.fp.as_deref().map_or_else(|| "null".to_string(), jstr);
    let total_lines_json = if e.total_lines == 0 {
        "null".to_string()
    } else {
        e.total_lines.to_string()
    };
    let location_json = e
        .location
        .as_deref()
        .map_or_else(String::new, |path| format!(",\"location\":{}", jstr(path)));
    let map_cost_json = e.map_output_tokens.map_or_else(String::new, |tokens| {
        format!(",\"map_output_tokens\":{tokens}")
    });
    let search_tuning_json = if e.search_tuning == 0 {
        String::new()
    } else {
        format!(",\"search_tuning\":{}", e.search_tuning)
    };
    // A list, as in older records, which had a second one for a setting that is gone
    let config_profile_json = e
        .config_profile
        .as_deref()
        .map_or_else(String::new, |profile| {
            format!(",\"config_profiles\":[{}]", jstr(profile))
        });
    format!(
        "{{\"ts\":{},\"cmd\":{},\"agent\":{},\"session\":{},\"provider\":{},\"model\":{},\"path\":{},\"fp\":{fp_json},\"lang\":{},\"req_mode\":{},\"eff_mode\":{},\"range\":{},\"total_lines\":{},\"raw_bytes\":{},\"out_bytes\":{},\"raw_tokens\":{},\"out_tokens\":{}{map_cost_json}{location_json}{search_tuning_json}{config_profile_json}}}",
        e.ts,
        jstr(&e.cmd),
        jstr(&e.agent),
        session_json,
        jstr(&e.provider),
        jstr(&e.model),
        jstr(&e.path),
        jstr(&e.lang),
        jstr(&e.req_mode),
        jstr(&e.eff_mode),
        range_json,
        total_lines_json,
        e.raw_bytes,
        e.out_bytes,
        e.raw_tokens,
        e.out_tokens
    )
}

pub(in crate::telemetry) fn parse_event(line: &str) -> Option<Event> {
    use crate::json::{JsonParser, JsonValue};
    let obj = JsonParser::parse(line.trim()).ok()?;
    let mut event = Event {
        ts: obj.get("ts").and_then(JsonValue::as_u64)?,
        cmd: obj.get("cmd").and_then(JsonValue::as_str)?.to_string(),
        agent: match obj
            .get("agent")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
        {
            "antigravity" => "agy".to_string(),
            other => other.to_string(),
        },
        session: obj
            .get("session")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        provider: obj
            .get("provider")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
            .to_string(),
        model: obj
            .get("model")
            .and_then(JsonValue::as_str)
            .unwrap_or("unknown")
            .to_string(),
        path: obj.get("path").and_then(JsonValue::as_str)?.to_string(),
        location: obj
            .get("location")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        fp: obj
            .get("fp")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        lang: obj.get("lang").and_then(JsonValue::as_str)?.to_string(),
        req_mode: obj.get("req_mode").and_then(JsonValue::as_str)?.to_string(),
        eff_mode: obj.get("eff_mode").and_then(JsonValue::as_str)?.to_string(),
        range: obj
            .get("range")
            .and_then(JsonValue::as_str)
            .map(str::to_string),
        total_lines: obj
            .get("total_lines")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0) as usize,
        raw_bytes: obj.get("raw_bytes").and_then(JsonValue::as_u64)? as usize,
        out_bytes: obj.get("out_bytes").and_then(JsonValue::as_u64)? as usize,
        raw_tokens: obj.get("raw_tokens").and_then(JsonValue::as_u64)? as usize,
        out_tokens: obj.get("out_tokens").and_then(JsonValue::as_u64)? as usize,
        config_profile: obj
            .get("config_profiles")
            .and_then(JsonValue::as_array)
            .and_then(|profiles| profiles.first()?.as_str())
            .map(str::to_string),
        search_tuning: obj
            .get("search_tuning")
            .and_then(JsonValue::as_u64)
            .and_then(|flags| u8::try_from(flags).ok())
            .unwrap_or_default(),
        map_output_tokens: obj
            .get("map_output_tokens")
            .and_then(JsonValue::as_u64)
            .and_then(|tokens| usize::try_from(tokens).ok()),
    };
    // `status` and `log` never captured the full output: older versions guessed its
    // size, so such savings are dropped while the use still counts
    if event.cmd == "git" && matches!(event.path.as_str(), "git:status" | "git:log") {
        event.raw_bytes = event.out_bytes;
        event.raw_tokens = event.out_tokens;
    }
    // Older versions stored `rg:<pattern>` and an unkeyed fingerprint of it
    if event.cmd == "rg" && event.path.starts_with("rg:") {
        event.path = "rg".to_string();
        event.fp = None;
    }
    Some(event)
}
