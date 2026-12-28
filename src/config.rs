use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

/// User configuration loaded lazily from `~/.config/trm/config.toml` (or `$TRM_CONFIG`).
/// Zero external crates: parses `key = value` pairs with the flat names of `Config`, below any of
/// the optional `[read]` / `[rg]` / `[stats]` headers; `[rg]` also takes them without `rg_`.
#[derive(Debug, Clone)]
pub struct Config {
    pub small_lines: usize,
    pub outline_lines: usize,
    pub minified_bytes: usize,
    pub outline_bytes: usize,
    pub delta: bool,
    pub delta_ranges: bool,
    pub rg_max_total: usize,
    pub rg_per_file: usize,
    pub rg_max_chars: usize,
    pub rg_auto_block: bool,
    pub reread_window_secs: u64,
    /// Days of full telemetry records to keep; `None` keeps them all.
    pub history_days: Option<u64>,
}

pub(crate) struct ConfigSnapshot {
    pub settings: Config,
    source: Option<PathBuf>,
}

/// The folder Codex reads its rules and keeps its sessions in.
pub fn codex_home() -> PathBuf {
    agent_home("CODEX_HOME", ".codex")
}

/// The folder Claude Code reads its rules and settings from.
pub fn claude_home() -> PathBuf {
    agent_home("CLAUDE_CONFIG_DIR", ".claude")
}

fn agent_home(variable: &str, default: &str) -> PathBuf {
    env::var_os(variable)
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| Config::home_dir().join(default), PathBuf::from)
}

impl ConfigSnapshot {
    pub(crate) fn load(record: bool) -> Self {
        Self::read(record && env::var("TRM_NO_TELEMETRY").as_deref() != Ok("1")).0
    }

    pub(crate) fn for_report() -> (Self, std::collections::BTreeMap<String, ConfigTrial>) {
        let (snapshot, content) = Self::read(true);
        let trials = snapshot.config_trials(&content);
        (snapshot, trials)
    }

    fn read(identify: bool) -> (Self, String) {
        let path = Config::path();
        let source = if identify { trial_path(&path) } else { None };
        let content = fs::read_to_string(source.as_deref().unwrap_or(&path)).unwrap_or_default();
        let settings = Config::parse(&content);
        (Self { settings, source }, content)
    }

    #[cfg(test)]
    pub(crate) fn fixture(settings: Config) -> Self {
        Self {
            settings,
            source: Some(PathBuf::from("fixture-config.toml")),
        }
    }

    pub(crate) fn trial_profile(&self, key: &str) -> Option<String> {
        self.settings.trial_profile(key, self.source.as_deref()?)
    }

    pub(crate) fn trial_profiles(&self, keys: [&str; 2]) -> Option<[String; 2]> {
        Some([self.trial_profile(keys[0])?, self.trial_profile(keys[1])?])
    }

    pub(crate) fn action(&self, change: ConfigChange) -> Option<ConfigAction> {
        Some(ConfigAction {
            target: self.source.clone()?,
            expected_profile: self.trial_profile(change.key())?,
            change,
        })
    }

    fn config_trials(&self, content: &str) -> std::collections::BTreeMap<String, ConfigTrial> {
        content
            .lines()
            .filter_map(|line| {
                let mut fields = line.strip_prefix("# trm-trial ")?.split_ascii_whitespace();
                let key = fields.next()?;
                let since = fields.next()?.parse().ok()?;
                let before = fields.next()?;
                let after = fields.next()?;
                if fields.next().is_some() || self.trial_profile(key).as_deref() != Some(after) {
                    return None;
                }
                Some((
                    key.into(),
                    ConfigTrial {
                        since,
                        before: before.into(),
                        after: after.into(),
                    },
                ))
            })
            .collect()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            small_lines: 80,
            outline_lines: 260,
            minified_bytes: 12_288,
            outline_bytes: 10_240,
            delta: false,
            delta_ranges: false,
            rg_max_total: 50,
            rg_per_file: 6,
            rg_max_chars: 180,
            rg_auto_block: false,
            reread_window_secs: 180,
            history_days: Some(90),
        }
    }
}

impl Config {
    /// The home folder, or without one [`NO_HOME`]: never the current folder, which can be
    /// a project that would then hold trm's logs.
    pub fn home_dir() -> PathBuf {
        env_path("TRM_HOME")
            .or_else(|| env_path("HOME").filter(|home| home.is_absolute()))
            .unwrap_or_else(|| NO_HOME.into())
    }

    pub(crate) fn has_home() -> bool {
        Self::home_dir() != std::path::Path::new(NO_HOME)
    }

    pub fn path() -> PathBuf {
        if let Some(path) = env_path("TRM_CONFIG") {
            return path;
        }
        Self::home_dir()
            .join(".config")
            .join("trm")
            .join("config.toml")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    /// How many days of full records to keep. Records are deleted by this number, so a
    /// config that exists but cannot be read, as in a sandbox, keeps everything.
    pub fn history_days() -> Option<u64> {
        match Self::text() {
            Ok(Some(content)) => Self::parse(&content).history_days,
            Ok(None) => Self::default().history_days,
            Err(_) => None,
        }
    }

    /// The config file, `None` if there is none. A link that leads nowhere is an error: it
    /// stands for settings that are out of reach, as on a disk that is not mounted.
    fn text() -> io::Result<Option<String>> {
        let path = Self::path();
        match fs::read_to_string(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && trial_path(&path).is_some() => {
                Ok(None)
            }
            text => text.map(Some),
        }
    }

    /// What the config file holds that has no effect, one line each; `None` without a file.
    pub(crate) fn problems() -> io::Result<Option<Vec<String>>> {
        Ok(Self::text()?.map(|content| Self::parse_with_problems(&content).1))
    }

    fn load_from(path: &std::path::Path) -> Self {
        fs::read_to_string(path).map_or_else(|_| Self::default(), |content| Self::parse(&content))
    }

    fn trial_profile(&self, key: &str, path: &std::path::Path) -> Option<String> {
        let values = match key {
            "delta-ranges" => self.delta_ranges.to_string(),
            "delta" => format!(
                "{}:{}:{}:{}:{}",
                self.delta,
                self.small_lines,
                self.outline_lines,
                self.outline_bytes,
                self.minified_bytes
            ),
            "outline" => format!(
                "{}:{}:{}:{}",
                self.small_lines, self.outline_lines, self.outline_bytes, self.minified_bytes
            ),
            "search-limits" => format!(
                "{}:{}:{}",
                self.rg_max_total, self.rg_per_file, self.rg_max_chars
            ),
            "auto-block" => format!(
                "{}:{}:{}:{}",
                self.rg_auto_block, self.rg_max_total, self.rg_per_file, self.rg_max_chars
            ),
            _ => return None,
        };
        // Stable across builds. The telemetry stores no config path or raw settings.
        let hash = path
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .copied()
            .chain([0])
            .chain(key.bytes())
            .chain([0])
            .chain(values.bytes())
            .fold(0xcbf29ce484222325u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
            });
        Some(format!("{hash:016x}"))
    }

    fn parse(content: &str) -> Self {
        Self::parse_with_problems(content).0
    }

    fn parse_with_problems(content: &str) -> (Self, Vec<String>) {
        fn set<T: std::str::FromStr>(setting: &mut T, value: &str) -> bool {
            value.parse().map(|value| *setting = value).is_ok()
        }
        let mut cfg = Self::default();
        let mut problems = Vec::new();
        let mut history = Vec::new();
        let mut section = String::new();
        for (index, raw_line) in without_byte_order_mark(content).lines().enumerate() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].trim().to_lowercase();
                continue;
            }
            let (key, val) = line.split_once('=').unwrap_or((line, ""));
            let key = key.trim().to_lowercase();
            let val = val.trim().trim_matches('"').trim_matches('\'');
            let name = setting_name(&section, &key);
            let known = match name {
                Some("small_lines") => set(&mut cfg.small_lines, val),
                Some("outline_lines") => set(&mut cfg.outline_lines, val),
                Some("outline_bytes") => set(&mut cfg.outline_bytes, val),
                Some("minified_bytes") => set(&mut cfg.minified_bytes, val),
                Some("delta") => set(&mut cfg.delta, val),
                Some("delta_ranges") => set(&mut cfg.delta_ranges, val),
                Some("rg_max_total") => set(&mut cfg.rg_max_total, val),
                Some("rg_per_file") => set(&mut cfg.rg_per_file, val),
                Some("rg_max_chars") => set(&mut cfg.rg_max_chars, val),
                Some("rg_auto_block") => set(&mut cfg.rg_auto_block, val),
                Some("reread_window_secs") => set(&mut cfg.reread_window_secs, val),
                // 0, or a value that cannot be read, deletes nothing
                Some("history_days") => {
                    let days = val.parse::<u64>();
                    history.extend(days.as_ref().map(|days| Some(*days).filter(|n| *n > 0)));
                    days.is_ok()
                }
                _ => false,
            };
            if known {
                continue;
            }
            let table = if section.is_empty() { "" } else { "." };
            let full = format!("{section}{table}{key}");
            let mut problem = match name.filter(|name| SETTINGS.contains(name)) {
                Some(name) => format!("line {}: '{val}' is not a value for {name}", index + 1),
                None if line.contains('=') => {
                    format!("line {}: '{full}' is not a setting of trm", index + 1)
                }
                None => format!("line {}: not a 'name = value' line", index + 1),
            };
            // Whatever it was meant to say, it was about keeping records
            if format!("{section} {line}")
                .to_lowercase()
                .contains("history")
            {
                history.push(None);
                problem.push_str(", so no record is deleted for its age");
            }
            problems.push(problem);
        }
        // Given twice, the longer time counts: the other would delete what it keeps
        if let Some(longest) = history.iter().max() {
            cfg.history_days = longest.filter(|_| !history.contains(&None));
            if history.iter().any(|days| days != longest) {
                problems.push("history_days is set more than once: the longest time counts".into());
            }
        }
        (cfg, problems)
    }
}

/// The flat names of all settings.
const SETTINGS: [&str; 12] = [
    "small_lines",
    "outline_lines",
    "outline_bytes",
    "minified_bytes",
    "delta",
    "delta_ranges",
    "rg_max_total",
    "rg_per_file",
    "rg_max_chars",
    "rg_auto_block",
    "reread_window_secs",
    "history_days",
];

/// The flat name of a setting, as in `rg_max_total`. trm adds the tables `[read]` and `[rg]`
/// itself, and a flat name written below one of them means the same as above it.
fn setting_name<'a>(section: &'a str, key: &'a str) -> Option<&'a str> {
    let (section, key) = match key.split_once('.') {
        Some(dotted) if section.is_empty() => dotted,
        _ => (section, key),
    };
    match (section, key) {
        ("rg", "max_total") => Some("rg_max_total"),
        ("rg", "per_file") => Some("rg_per_file"),
        ("rg", "max_chars") => Some("rg_max_chars"),
        ("rg", "auto_block") => Some("rg_auto_block"),
        ("" | "read" | "rg" | "stats", "markdown_outline_bytes") => Some("outline_bytes"),
        ("" | "read" | "rg" | "stats", name) => Some(name),
        _ => None,
    }
}

/// Windows editors put one at the start of a file.
fn without_byte_order_mark(content: &str) -> &str {
    content.strip_prefix('\u{feff}').unwrap_or(content)
}

/// A folder or file named by an environment variable. An empty one names nothing.
pub(crate) fn env_path(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

/// Stands for the home folder when there is none: below a device, nothing can be read or made.
const NO_HOME: &str = "/dev/null/no-home";

pub fn run_delta(enabled: Option<bool>) -> Result<(), String> {
    let path = Config::path();
    let (state, ranges) = edit_config(&path, "delta", None, |content| {
        let active = Config::parse(content);
        let Some(value) = enabled else {
            return Ok(((active.delta, active.delta_ranges), None));
        };
        let updated = edit_delta(content, value)?;
        Ok(((value, active.delta_ranges && value), Some(updated)))
    })?;
    outln!(
        "Delta: {} ({})",
        if state { "on" } else { "off" },
        path.display()
    );
    if ranges {
        outln!(
            "Range delta: on (delta_ranges = true). Not recommended: an agent can cut long output, so a reminder can stand for lines it never got. Run 'trm delta off' to turn both off."
        );
    }
    Ok(())
}

/// Turn delta on or off; off means no lines left out at all, ranges included
fn edit_delta(content: &str, enabled: bool) -> Result<String, &'static str> {
    let mut updated = edit_setting(
        content,
        "read",
        "delta",
        "delta",
        if enabled { "true" } else { "false" },
    )?;
    if !enabled && Config::parse(content).delta_ranges {
        updated = edit_setting(&updated, "read", "delta_ranges", "delta_ranges", "false")?;
    }
    Ok(updated)
}

pub(crate) const RECOMMENDED_RG_TOTAL: usize = 100;
pub(crate) const RECOMMENDED_RG_PER_FILE: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigChange {
    Delta(bool),
    OutlineThreshold,
    SearchLimits { total: bool, per_file: bool },
    DisableAutoBlock,
}

impl ConfigChange {
    fn key(self) -> &'static str {
        match self {
            Self::Delta(_) => "delta",
            Self::OutlineThreshold => "outline",
            Self::SearchLimits { .. } => "search-limits",
            Self::DisableAutoBlock => "auto-block",
        }
    }

    fn edit(self, content: &str) -> Result<String, &'static str> {
        match self {
            Self::Delta(enabled) => edit_delta(content, enabled),
            Self::OutlineThreshold => {
                edit_setting(content, "read", "outline_lines", "outline_lines", "260")
            }
            Self::SearchLimits { total, per_file } => {
                let config = Config::parse(content);
                let mut updated = content.to_owned();
                if total && config.rg_max_total < RECOMMENDED_RG_TOTAL {
                    updated = edit_setting(
                        &updated,
                        "rg",
                        "max_total",
                        "rg_max_total",
                        &RECOMMENDED_RG_TOTAL.to_string(),
                    )?;
                }
                if per_file && config.rg_per_file < RECOMMENDED_RG_PER_FILE {
                    updated = edit_setting(
                        &updated,
                        "rg",
                        "per_file",
                        "rg_per_file",
                        &RECOMMENDED_RG_PER_FILE.to_string(),
                    )?;
                }
                Ok(updated)
            }
            Self::DisableAutoBlock => {
                edit_setting(content, "rg", "auto_block", "rg_auto_block", "false")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfigAction {
    target: PathBuf,
    expected_profile: String,
    change: ConfigChange,
}

const STALE_CONFIG_ACTION: &str =
    "Config changed since this recommendation was built. Review the refreshed recommendations.";

impl ConfigAction {
    pub(crate) fn target(&self) -> &std::path::Path {
        &self.target
    }

    pub(crate) fn is_delta(&self) -> bool {
        matches!(self.change, ConfigChange::Delta(_))
    }

    pub(crate) fn apply(&self) -> Result<(), String> {
        self.apply_to(&Config::path())
    }

    fn apply_to(&self, path: &std::path::Path) -> Result<(), String> {
        edit_config(path, self.change.key(), Some(self), |content| {
            Ok(((), Some(self.change.edit(content)?)))
        })
    }
}

fn edit_config<T>(
    path: &std::path::Path,
    trial: &str,
    action: Option<&ConfigAction>,
    edit: impl FnOnce(&str) -> Result<(T, Option<String>), &'static str>,
) -> Result<T, String> {
    let error = |e: io::Error| format!("{}: {e}", path.display());
    let original_path = crate::install::resolve_write_path(path, 0).map_err(error)?;
    let original = match fs::metadata(&original_path) {
        Ok(meta) if meta.is_file() => Some(fs::read_to_string(&original_path).map_err(error)?),
        Ok(_) => return Err(format!("{} is not a regular file", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => None,
        Err(e) => return Err(error(e)),
    };
    let content = original.as_deref().unwrap_or_default();
    if let Some(action) = action
        && (trial_path(&original_path).as_deref() != Some(action.target())
            || Config::parse(content)
                .trial_profile(trial, action.target())
                .as_deref()
                != Some(action.expected_profile.as_str()))
    {
        return Err(STALE_CONFIG_ACTION.into());
    }
    let (result, updated) = edit(content).map_err(|why| format!("{}: {why}", path.display()))?;
    if let Some(updated) = updated.filter(|new| new != content) {
        let marker = format!("# trm-trial {trial} ");
        let newline = if content.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        let mut updated: String = updated
            .split_inclusive('\n')
            .filter(|line| !line.starts_with(&marker))
            .collect();
        if let Some(action) = action {
            if !updated.ends_with('\n') {
                updated.push_str(newline);
            }
            let after = Config::parse(&updated)
                .trial_profile(trial, action.target())
                .ok_or("unknown config trial setting")?;
            let before = &action.expected_profile;
            updated.push_str(&format!(
                "{marker}{} {before} {after}{newline}",
                crate::telemetry::now_secs()
            ));
        }

        let write_path = action.map_or(path, ConfigAction::target);
        if let Some(parent) = write_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(error)?;
        }
        crate::install::atomic_write_with_mode(
            write_path,
            updated.as_bytes(),
            original.is_none().then_some(0o600),
            |file, bytes| file.write_all(bytes),
            |destination| {
                let current = crate::install::resolve_write_path(path, 0)?;
                let valid_target = if let Some(action) = action {
                    destination == action.target()
                        && trial_path(&current).as_deref() == Some(action.target())
                } else {
                    original_path == destination && current == destination
                };
                if valid_target {
                    match (&original, fs::read(destination)) {
                        (Some(before), Ok(now)) if before.as_bytes() == now => return Ok(()),
                        (None, Err(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                        _ => {}
                    }
                }
                Err(io::Error::other(
                    "config changed while editing; retry the command",
                ))
            },
        )
        .map_err(error)?;
    }
    Ok(result)
}

pub(crate) struct ConfigTrial {
    since: u64,
    before: String,
    after: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrialPhase {
    Before,
    After,
}

impl ConfigTrial {
    pub(crate) fn phase(&self, timestamp: u64, profile: Option<&str>) -> Option<TrialPhase> {
        let profile = profile?;
        if timestamp < self.since && profile == self.before {
            Some(TrialPhase::Before)
        } else if timestamp > self.since && profile == self.after {
            Some(TrialPhase::After)
        } else {
            None
        }
    }
}

fn trial_path(path: &std::path::Path) -> Option<PathBuf> {
    let path = std::path::absolute(path).ok()?;
    // The config and its parent directories might not exist before the first edit.
    for ancestor in path.ancestors() {
        if let Ok(resolved) = ancestor.canonicalize() {
            let suffix = path.strip_prefix(ancestor).ok()?;
            return Some(if suffix.as_os_str().is_empty() {
                resolved
            } else {
                resolved.join(suffix)
            });
        }
        // A dangling or inaccessible symlink cannot establish a trusted identity.
        if fs::symlink_metadata(ancestor).is_ok() {
            return None;
        }
    }
    None
}

fn edit_setting(
    content: &str,
    table: &str,
    field: &str,
    legacy: &str,
    replacement: &str,
) -> Result<String, &'static str> {
    let dotted = format!("{table}.{field}");
    let dotted_prefix = format!("{dotted}.");
    let nested_prefix = format!("{field}.");
    let table_prefix = format!("{table}.");
    let mut section = "";
    let mut table_header_end = None;
    let mut value_range = None;
    let settings = without_byte_order_mark(content);
    let mut offset = content.len() - settings.len();
    let mut dotted_table = false;
    let mut first_header = None;
    let unsupported = "cannot safely edit this config layout";
    let bare_key = |key: &str| {
        !key.is_empty()
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    for raw in settings.split_inclusive('\n') {
        let body = raw.split('#').next().unwrap_or_default();
        let line = body.trim();
        if !line.is_empty() {
            if raw.contains("\"\"\"") || raw.contains("'''") {
                return Err(unsupported);
            }
            if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                first_header.get_or_insert(offset);
                section = header.trim();
                let normalized = section.to_ascii_lowercase();
                if !bare_key(section)
                    || normalized == dotted
                    || normalized.starts_with(&dotted_prefix)
                {
                    return Err(unsupported);
                }
                if section.eq_ignore_ascii_case(table) {
                    table_header_end = Some(offset + raw.len());
                }
            } else {
                let (key, value) = body.split_once('=').ok_or(unsupported)?;
                let key = key.trim();
                let normalized = key.to_ascii_lowercase();
                let in_table = section.eq_ignore_ascii_case(table);
                if !bare_key(key)
                    || (section.is_empty()
                        && (normalized == table || normalized.starts_with(&dotted_prefix)))
                    || (in_table && normalized.starts_with(&nested_prefix))
                {
                    return Err(unsupported);
                }
                let root_dotted = section.is_empty() && normalized.starts_with(&table_prefix);
                dotted_table |= root_dotted;
                if setting_name(&section.to_ascii_lowercase(), &normalized) == Some(legacy) {
                    let trimmed = value.trim();
                    if matches!(field, "delta" | "delta_ranges")
                        && !matches!(trimmed.trim_matches(['"', '\'']), "true" | "false")
                    {
                        return Err("delta settings must be boolean");
                    }
                    let start = offset + body.len() - value.trim_start().len();
                    value_range = Some(start..start + trimmed.len());
                }
            }
        }
        offset += raw.len();
    }
    let mut updated = content.to_owned();
    if let Some(range) = value_range {
        if content[range.clone()].trim_matches(['"', '\'']) != replacement {
            updated.replace_range(range, replacement);
        }
        return Ok(updated);
    }
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    // A file that sets the table's keys as root `table.key = …` lines gets one more, before
    // the first table header, so it stays out of that table
    let at = match (table_header_end, dotted_table) {
        (Some(end), _) => end,
        (None, true) => first_header.unwrap_or(content.len()),
        (None, false) => content.len(),
    };
    let prefix = if at > 0 && !content[..at].ends_with('\n') {
        newline
    } else {
        ""
    };
    let setting = if table_header_end.is_some() {
        format!("{prefix}{field} = {replacement}{newline}")
    } else if dotted_table {
        format!("{prefix}{table}.{field} = {replacement}{newline}")
    } else {
        format!("{prefix}[{table}]{newline}{field} = {replacement}{newline}")
    };
    updated.insert_str(at, &setting);
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::{Config, edit_setting};

    #[test]
    fn every_way_to_turn_delta_off_turns_range_delta_off() {
        use super::{ConfigChange, edit_delta};
        for content in [
            "[read]\ndelta = true\ndelta_ranges = true\n",
            "read.delta_ranges = true\n",
            "read.delta_ranges = true\n\n[rg]\nmax_total = 50\n",
            "delta_ranges = true\n",
        ] {
            for off in [
                edit_delta(content, false).unwrap(),
                ConfigChange::Delta(false).edit(content).unwrap(),
            ] {
                let config = Config::parse(&off);
                assert!(
                    !config.delta && !config.delta_ranges,
                    "{content:?} -> {off:?}"
                );
                assert_eq!(
                    Config::parse(&off).rg_max_total,
                    Config::parse(content).rg_max_total
                );
            }
        }
        assert_eq!(
            edit_delta("read.delta_ranges = true\n\n[rg]\nmax_total = 50\n", false).unwrap(),
            "read.delta_ranges = false\n\nread.delta = false\n[rg]\nmax_total = 50\n"
        );
        // On leaves the range setting as it is
        let on = edit_delta("read.delta_ranges = true\n", true).unwrap();
        assert_eq!(on, "read.delta_ranges = true\nread.delta = true\n");
    }

    #[test]
    fn a_flat_name_counts_below_a_table_that_trm_added() {
        let content = "[read]\ndelta = true\nhistory_days = 0\nrg_max_total = 60\n";
        let (config, problems) = Config::parse_with_problems(content);
        assert_eq!((config.history_days, config.rg_max_total), (None, 60));
        assert!(problems.is_empty(), "{problems:?}");
        // An edit changes the line that counts, and adds no second one
        let edited = edit_setting(content, "rg", "max_total", "rg_max_total", "100").unwrap();
        assert_eq!(edited, content.replace("60", "100"));
        // A table trm does not know can mean anything
        let (config, problems) = Config::parse_with_problems("[old]\ndelta = true\n");
        assert!(!config.delta);
        assert_eq!(problems, ["line 2: 'old.delta' is not a setting of trm"]);
    }

    #[test]
    fn unclear_words_about_history_keep_every_record() {
        for (content, days) in [
            ("", Some(90)),
            ("history_days = 30", Some(30)),
            ("[stats]\nhistory_days = 30", Some(30)),
            ("stats.history_days = \"30\"", Some(30)),
            ("# history_days = 0", Some(90)),
            ("history_days = 0", None),
            ("history_days = 0.5", None),
            ("history_days = -1", None),
            ("history_days", None),
            ("history_days: 0", None),
            ("history-days = 5", None),
            ("\"history_days\" = 5", None),
            ("stats = { history_days = 0 }", None),
            ("[history]\ndays = 5", None),
            ("[other]\nhistory_days = 5", None),
            // The longer time counts, in whatever order
            ("history_days = 0\n[read]\nhistory_days = 5", None),
            ("history_days = 5\n[stats]\nhistory_days = 0", None),
            ("history_days = 5\n[stats]\nhistory_days = 9", Some(9)),
            ("history_days = 9\n[stats]\nhistory_days = 5", Some(9)),
        ] {
            assert_eq!(Config::parse(content).history_days, days, "{content}");
        }
    }

    #[test]
    fn a_byte_order_mark_hides_no_setting() {
        let content = "\u{feff}delta = true\nrg_max_total = 60\n";
        let (config, problems) = Config::parse_with_problems(content);
        assert!(config.delta && problems.is_empty(), "{problems:?}");
        let edited = edit_setting(content, "read", "delta", "delta", "false").unwrap();
        assert_eq!(edited, content.replace("true", "false"));
        let added = edit_setting(content, "rg", "per_file", "rg_per_file", "12").unwrap();
        assert_eq!(added, format!("{content}[rg]\nper_file = 12\n"));
    }

    #[test]
    fn everything_without_effect_is_named() {
        let content = "garbage [[[\noutline_lines = \"abc\"\n[rg]\nmax_matches = 3\nhistory_days = x\nmax_total = 60\n";
        assert_eq!(
            Config::parse_with_problems(content).1,
            [
                "line 1: not a 'name = value' line",
                "line 2: 'abc' is not a value for outline_lines",
                "line 4: 'rg.max_matches' is not a setting of trm",
                "line 5: 'x' is not a value for history_days, so no record is deleted for its age",
            ]
        );
        // The documented file has no problem
        let reference = include_str!("../REFERENCE.md");
        let start = reference.find("```toml\n").unwrap() + 8;
        let end = start + reference[start..].find("```").unwrap();
        let (config, problems) = Config::parse_with_problems(&reference[start..end]);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(format!("{config:?}"), format!("{:?}", Config::default()));
    }

    #[cfg(unix)]
    #[test]
    fn config_action_checks_the_target_and_preserves_unrelated_changes() {
        use super::{ConfigChange, ConfigSnapshot, STALE_CONFIG_ACTION};
        use std::{env, fs, os::unix::fs::symlink, time::SystemTime};

        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!("trm_config_action_{}_{nonce}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let first = dir.join("first.toml");
        let second = dir.join("second.toml");
        let active = dir.join("active.toml");
        let enabled = "[read]\ndelta = true\n";
        for path in [&first, &second] {
            fs::write(path, enabled).unwrap();
        }
        let snapshot = ConfigSnapshot {
            settings: Config::parse(enabled),
            source: Some(first.canonicalize().unwrap()),
        };
        let action = snapshot.action(ConfigChange::Delta(false)).unwrap();

        symlink(&second, &active).unwrap();
        assert_eq!(action.apply_to(&active).unwrap_err(), STALE_CONFIG_ACTION);
        assert_eq!(fs::read_to_string(&first).unwrap(), enabled);
        assert_eq!(fs::read_to_string(&second).unwrap(), enabled);

        fs::remove_file(&active).unwrap();
        symlink(&first, &active).unwrap();
        let disabled = "[read]\ndelta = false\n";
        fs::write(&first, disabled).unwrap();
        assert_eq!(action.apply_to(&active).unwrap_err(), STALE_CONFIG_ACTION);
        assert_eq!(fs::read_to_string(&first).unwrap(), disabled);

        let unrelated = "[stats]\nreread_window_secs = 900\n";
        fs::write(&first, format!("{enabled}{unrelated}")).unwrap();
        action.apply_to(&active).unwrap();
        let after = fs::read_to_string(&first).unwrap();
        assert!(
            after.starts_with(&format!("{disabled}{unrelated}")),
            "{after}"
        );
        assert!(after.contains("# trm-trial delta "), "{after}");
        assert_eq!(fs::read_to_string(&second).unwrap(), enabled);
        assert!(active.is_symlink());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tuning_edits_preserve_unrelated_values_and_comments() {
        let config = "# keep\r\nrg_max_total = 50 # cap\r\n[rg]\r\nper_file = 6\r\n[read]\r\noutline_lines = 200\r\n";
        let config = edit_setting(config, "rg", "max_total", "rg_max_total", "100").unwrap();
        let config = edit_setting(&config, "rg", "per_file", "rg_per_file", "12").unwrap();
        let config = edit_setting(&config, "rg", "auto_block", "rg_auto_block", "false").unwrap();
        let config =
            edit_setting(&config, "read", "outline_lines", "outline_lines", "260").unwrap();
        assert_eq!(
            config,
            "# keep\r\nrg_max_total = 100 # cap\r\n[rg]\r\nauto_block = false\r\nper_file = 12\r\n[read]\r\noutline_lines = 260\r\n"
        );
        let config = Config::parse(&config);
        assert_eq!(
            (
                config.rg_max_total,
                config.rg_per_file,
                config.outline_lines
            ),
            (100, 12, 260)
        );
        assert!(!config.rg_auto_block);
    }
}
