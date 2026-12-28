use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::json::{JsonParser, JsonValue, canonical_json_number};

use super::{
    CLAUDE_HOOK_FILE, back_up, check_unchanged, check_writable, claude_hook_paths_in, has_backup,
    resolve_write_path, usual_claude_home, write_unless_changed,
};

/// A JSON settings file as preflight read it.
struct Settings {
    /// The file the path leads to, so that a link stays one
    target: PathBuf,
    linked: bool,
    /// `None` when there was none
    text: Option<String>,
}

impl Settings {
    fn read(path: &Path) -> Result<Self, String> {
        let target = resolve_write_path(path, 0)
            .map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
        let text = match fs::read_to_string(&target) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        };
        Ok(Self {
            linked: target != path,
            target,
            text,
        })
    }

    /// What the file holds; an empty one holds no settings.
    fn parse(&self, path: &Path) -> Result<JsonValue, String> {
        match self.text.as_deref() {
            Some(text) if !text.trim().is_empty() => {
                JsonParser::parse(text).map_err(|e| format!("cannot parse {}: {e}", path.display()))
            }
            _ => Ok(JsonValue::Object(Vec::new())),
        }
    }

    fn unchanged(self) -> SettingsUpdate {
        SettingsUpdate {
            before: self,
            after: None,
            status: "unchanged",
        }
    }

    /// The change to `root`, unless writing it back would alter a value that is not trm's.
    fn change(
        self,
        root: &JsonValue,
        path: &Path,
        removed: bool,
    ) -> Result<SettingsUpdate, String> {
        validate_lossless_json(self.text.as_deref().unwrap_or_default(), path)?;
        check_writable(&self.target)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        // An existing file is backed up before its first change, so without a backup trm
        // made this one
        let own = removed
            && root.as_object().is_some_and(<[_]>::is_empty)
            && !self.linked
            && !has_backup(&self.target);
        Ok(SettingsUpdate {
            after: Some((!own).then(|| root.to_pretty_string(2))),
            status: match self.text {
                _ if removed => "removed",
                Some(_) => "updated",
                None => "created",
            },
            before: self,
        })
    }
}

/// A change to a settings file, worked out before any file is written.
pub(super) struct SettingsUpdate {
    before: Settings,
    /// `None` for no change, and then the new text, or none to delete the file
    after: Option<Option<String>>,
    status: &'static str,
}

impl SettingsUpdate {
    /// Make the change, unless the file changed since preflight read it.
    pub(super) fn apply(&self, dry_run: bool) -> Result<&'static str, String> {
        let Some(after) = &self.after else {
            return Ok(self.status);
        };
        let target = &self.before.target;
        let original = self.before.text.as_deref();
        let failed = |e: io::Error| format!("cannot write {}: {e}", target.display());
        let Some(contents) = after else {
            if !dry_run {
                // A concurrent edit can still land between this check and deletion
                check_unchanged(target, original)
                    .and_then(|()| fs::remove_file(target))
                    .map_err(|e| format!("cannot remove {}: {e}", target.display()))?;
            }
            return Ok(self.status);
        };
        if dry_run {
            return Ok(self.status);
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        // The whole file is laid out anew, so keep the user's own layout once
        if let Some(original) = original
            && !has_backup(target)
        {
            check_unchanged(target, Some(original)).map_err(failed)?;
            back_up(target, original.as_bytes())?;
        }
        write_unless_changed(target, original, contents.as_bytes()).map_err(failed)?;
        Ok(self.status)
    }

    /// Whether Claude Code's settings still name trm's hook once the change is made.
    pub(super) fn still_names_claude_hook(&self) -> bool {
        let text = match &self.after {
            Some(after) => after.as_deref(),
            None => self.before.text.as_deref(),
        };
        names(text, CLAUDE_HOOK_NAMES)
    }
}

const CLAUDE_HOOK_NAMES: &[&str] = &[CLAUDE_HOOK_FILE, "trm hook claude"];

/// Whether the text holds one of these, where its entries cannot be told apart.
fn names(text: Option<&str>, words: &[&str]) -> bool {
    text.is_some_and(|text| words.iter().any(|word| text.contains(word)))
}

fn agy_hook_entry() -> JsonValue {
    JsonValue::Object(vec![(
        "PreToolUse".to_string(),
        JsonValue::Array(vec![JsonValue::Object(vec![
            (
                "matcher".to_string(),
                JsonValue::Str("run_command".to_string()),
            ),
            (
                "hooks".to_string(),
                JsonValue::Array(vec![JsonValue::Object(vec![
                    ("type".to_string(), JsonValue::Str("command".to_string())),
                    (
                        "command".to_string(),
                        JsonValue::Str("trm hook agy".to_string()),
                    ),
                    ("timeout".to_string(), JsonValue::Num(5.0)),
                ])]),
            ),
        ])]),
    )])
}

const AGY_HOOK: &str = "trm-rewrite";

pub(super) fn prepare_agy_hook_install(path: &Path) -> Result<SettingsUpdate, String> {
    let settings = Settings::read(path)?;
    let mut root = settings.parse(path)?;
    let Some(entries) = root.as_object_mut() else {
        return Err(format!("{} root must be a JSON object", path.display()));
    };
    let entry = agy_hook_entry();
    match entries.iter_mut().find(|(name, _)| name == AGY_HOOK) {
        Some((_, current)) if *current == entry => return Ok(settings.unchanged()),
        Some((_, current)) => *current = entry,
        None => entries.push((AGY_HOOK.to_string(), entry)),
    }
    settings.change(&root, path, false)
}

pub(super) fn prepare_agy_hook_removal(path: &Path) -> Result<SettingsUpdate, String> {
    let settings = Settings::read(path)?;
    let mut root = match settings.parse(path) {
        Ok(root) => root,
        Err(e) if names(settings.text.as_deref(), &[AGY_HOOK]) => {
            return Err(format!("{e}{STILL_THERE}"));
        }
        Err(_) => return Ok(settings.unchanged()),
    };
    let entries = root.as_object_mut().map(|entries| {
        let before = entries.len();
        entries.retain(|(name, _)| name != AGY_HOOK);
        entries.len() < before
    });
    if entries != Some(true) {
        return Ok(settings.unchanged());
    }
    settings
        .change(&root, path, true)
        .map_err(|e| format!("{e}{STILL_THERE}"))
}

const STILL_THERE: &str = "; it still names trm's hook, so take that out by hand";

/// Whether Antigravity's hooks hold the entry `trm install --hook` writes: `None` for no
/// entry of that name.
pub(crate) fn agy_hook_current(path: &Path) -> Result<Option<bool>, String> {
    let root = Settings::read(path)?.parse(path)?;
    Ok(root.get(AGY_HOOK).map(|entry| *entry == agy_hook_entry()))
}

fn absolute(script_path: &Path) -> Result<PathBuf, String> {
    env::current_dir()
        .map(|dir| dir.join(script_path))
        .map_err(|e| format!("cannot resolve Claude hook path: {e}"))
}

fn claude_hook_command(script_path: &Path) -> Result<String, String> {
    let absolute_path = absolute(script_path)?;
    let script = absolute_path.to_str().ok_or_else(|| {
        format!(
            "Claude hook path is not valid UTF-8: {}",
            absolute_path.display()
        )
    })?;
    Ok(format!("'{}'", script.replace('\'', "'\\''")))
}

fn claude_hook_entry(command: String) -> JsonValue {
    JsonValue::Object(vec![
        ("matcher".to_string(), JsonValue::Str("Bash".to_string())),
        (
            "hooks".to_string(),
            JsonValue::Array(vec![JsonValue::Object(vec![
                ("type".to_string(), JsonValue::Str("command".to_string())),
                ("command".to_string(), JsonValue::Str(command)),
            ])]),
        ),
    ])
}

/// How a command in Claude Code's settings runs trm's hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HookRun {
    /// The script, which runs the `trm` on `PATH`
    Script,
    /// `trm hook claude`, without the script
    Direct,
    /// `/some/bin/trm hook claude`, whatever is on `PATH`
    Program,
    /// A program that is not there, as after a move to another folder, or whose path depends
    /// on where Claude Code runs. Also the script in the usual folder while
    /// `CLAUDE_CONFIG_DIR` names another one. `trm install` replaces it
    Gone,
}

/// Whether this handler is trm's: its script, however the path is written, or `trm` itself.
fn trm_hook_run(handler: &JsonValue, script: &Path) -> Option<HookRun> {
    /// Stands for the home folder, the one thing in such a command a shell would expand
    const HOME: &str = "\u{1}";
    if handler.get("type").and_then(JsonValue::as_str) != Some("command") {
        return None;
    }
    let mut text = format!(" {}", handler.get("command")?.as_str()?).replace(" ~/", " \u{1}/");
    // Inside single quotes `$HOME` is a name
    if !text.contains('\'') {
        for (written, home) in [
            ("${HOME}", HOME),
            ("$HOME/", "\u{1}/"),
            ("$HOME\"", "\u{1}\""),
        ] {
            text = text.replace(written, home);
        }
    }
    let words = crate::hook::shell_words(&text)?;
    let path = |word: &str| match word.strip_prefix(HOME) {
        Some(rest) => Config::home_dir().join(rest.trim_start_matches('/')),
        None => PathBuf::from(word),
    };
    let named = |word: &str, names: &[&str]| {
        path(word)
            .file_name()
            .is_some_and(|name| names.iter().any(|known| name == *known))
    };
    let runs = |file: &str| {
        let (_, usual) = claude_hook_paths_in(&usual_claude_home());
        match path(file) {
            file if file == script => Some(HookRun::Script),
            file if file == usual => Some(HookRun::Gone),
            _ => None,
        }
    };
    match &words[..] {
        [file] => runs(file),
        [shell, file] if named(shell, &["bash", "sh", "zsh"]) => runs(file),
        [trm, hook, target] if named(trm, &["trm"]) && hook == "hook" && target == "claude" => {
            let program = path(trm);
            Some(if trm == "trm" {
                HookRun::Direct
            } else if program.is_absolute() && crate::sys::is_executable_file(&program) {
                HookRun::Program
            } else {
                HookRun::Gone
            })
        }
        _ => None,
    }
}

/// Whether Claude Code is sure to run the hooks of this group for its Bash tool. A matcher
/// with other characters than these is a regular expression, which is not read here.
fn covers_bash(group: &JsonValue) -> bool {
    let Some(matcher) = group.get("matcher") else {
        return true;
    };
    let matcher = matcher.as_str().unwrap_or("?");
    matches!(matcher, "" | "*")
        || matcher
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-, |".contains(c))
            && matcher.split(['|', ',']).any(|tool| tool.trim() == "Bash")
}

/// Takes trm's handlers out of every `PreToolUse` group, whatever its matcher, but for one
/// that is sure to run for Bash if `keep_one`. Says whether one was kept, and whether
/// anything changed. What has another shape than Claude Code reads is passed over.
fn prune_trm_handlers(root: &mut JsonValue, script: &Path, keep_one: bool) -> (bool, bool) {
    let (mut kept, mut changed) = (false, false);
    let Some(settings) = root.as_object_mut() else {
        return (kept, changed);
    };
    settings.retain_mut(|(name, hooks)| {
        let Some(events) = hooks.as_object_mut().filter(|_| name == "hooks") else {
            return true;
        };
        let events_before = events.len();
        events.retain_mut(|(name, groups)| {
            let Some(groups) = groups.as_array_mut().filter(|_| name == "PreToolUse") else {
                return true;
            };
            let groups_before = groups.len();
            groups.retain_mut(|group| {
                let covers = covers_bash(group);
                let Some(handlers) = group
                    .as_object_mut()
                    .and_then(|fields| fields.iter_mut().find(|(name, _)| name == "hooks"))
                    .and_then(|(_, handlers)| handlers.as_array_mut())
                else {
                    return true;
                };
                let handlers_before = handlers.len();
                handlers.retain(|handler| match trm_hook_run(handler, script) {
                    None => true,
                    Some(HookRun::Gone) => false,
                    Some(_) => keep_one && covers && !std::mem::replace(&mut kept, true),
                });
                let removed = handlers.len() < handlers_before;
                changed |= removed;
                !removed || !handlers.is_empty()
            });
            // Only what trm's own entry leaves empty goes with it
            keep_one || !groups.is_empty() || groups_before == 0
        });
        keep_one || !events.is_empty() || events_before == 0
    });
    (kept, changed)
}

fn object_value_once<'a>(
    entries: &'a [(String, JsonValue)],
    key: &str,
    path: &Path,
) -> Result<Option<&'a JsonValue>, String> {
    let mut values = entries.iter().filter(|(name, _)| name == key);
    let value = values.next().map(|(_, value)| value);
    if values.next().is_some() {
        return Err(format!(
            "{} contains duplicate '{}' keys",
            path.display(),
            key
        ));
    }
    Ok(value)
}

fn validate_claude_hook_structure(root: &JsonValue, path: &Path) -> Result<(), String> {
    let Some(root_entries) = root.as_object() else {
        return Err(format!("{} root must be a JSON object", path.display()));
    };
    let Some(hooks) = object_value_once(root_entries, "hooks", path)? else {
        return Ok(());
    };
    let Some(hook_entries) = hooks.as_object() else {
        return Err(format!("{}.hooks must be a JSON object", path.display()));
    };
    let Some(pre_tool_use) = object_value_once(hook_entries, "PreToolUse", path)? else {
        return Ok(());
    };
    let Some(entries) = pre_tool_use.as_array() else {
        return Err(format!(
            "{}.hooks.PreToolUse must be a JSON array",
            path.display()
        ));
    };
    for entry in entries {
        let Some(group) = entry.as_object() else {
            return Err(format!(
                "{} PreToolUse entries must be JSON objects",
                path.display()
            ));
        };
        let matcher = object_value_once(group, "matcher", path)?;
        if matcher.is_some_and(|value| value.as_str().is_none()) {
            return Err(format!(
                "{} PreToolUse matcher must be a string",
                path.display()
            ));
        }
        let Some(command_hooks) = object_value_once(group, "hooks", path)? else {
            return Err(format!(
                "{} PreToolUse entry is missing hooks",
                path.display()
            ));
        };
        let Some(command_hooks) = command_hooks.as_array() else {
            return Err(format!(
                "{} PreToolUse hooks must be a JSON array",
                path.display()
            ));
        };
        for command_hook in command_hooks {
            let Some(fields) = command_hook.as_object() else {
                return Err(format!(
                    "{} PreToolUse hooks must contain JSON objects",
                    path.display()
                ));
            };
            let hook_type = object_value_once(fields, "type", path)?;
            let Some(hook_type) = hook_type.and_then(JsonValue::as_str) else {
                return Err(format!(
                    "{} PreToolUse hook type must be a string",
                    path.display()
                ));
            };
            if hook_type == "command" {
                let Some(command) = object_value_once(fields, "command", path)? else {
                    return Err(format!(
                        "{} command hook is missing command",
                        path.display()
                    ));
                };
                if command.as_str().is_none() {
                    return Err(format!(
                        "{} command hook command must be a string",
                        path.display()
                    ));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn prepare_claude_hook_install(
    path: &Path,
    script_path: &Path,
) -> Result<SettingsUpdate, String> {
    let settings = Settings::read(path)?;
    let mut root = settings.parse(path)?;
    validate_claude_hook_structure(&root, path)?;
    let entry = claude_hook_entry(claude_hook_command(script_path)?);
    let (kept, changed) = prune_trm_handlers(&mut root, &absolute(script_path)?, true);
    if !kept {
        let groups = root
            .entry("hooks", JsonValue::Object(Vec::new()))
            .and_then(|hooks| hooks.entry("PreToolUse", JsonValue::Array(Vec::new())))
            .and_then(JsonValue::as_array_mut)
            .ok_or_else(|| format!("cannot add a hook to {}", path.display()))?;
        groups.push(entry);
    }
    if kept && !changed {
        return Ok(settings.unchanged());
    }
    settings.change(&root, path, false)
}

/// Takes out every entry that runs `trm` or one of these scripts.
pub(super) fn prepare_claude_hook_removal(
    path: &Path,
    scripts: &[PathBuf],
) -> Result<SettingsUpdate, String> {
    let settings = Settings::read(path)?;
    let mut root = match settings.parse(path) {
        Ok(root) => root,
        Err(e) if names(settings.text.as_deref(), CLAUDE_HOOK_NAMES) => {
            return Err(format!("{e}{STILL_THERE}"));
        }
        Err(_) => return Ok(settings.unchanged()),
    };
    let mut changed = false;
    for script in scripts {
        changed |= prune_trm_handlers(&mut root, &absolute(script)?, false).1;
    }
    if !changed {
        return Ok(settings.unchanged());
    }
    settings
        .change(&root, path, true)
        .map_err(|e| format!("{e}{STILL_THERE}"))
}

/// What Claude Code's settings say about trm's hook.
pub(crate) struct ClaudeHook {
    /// How it runs for the Bash tool, if it is sure to
    pub(crate) run: Option<HookRun>,
    /// One of trm's handlers is `HookRun::Gone`
    pub(crate) gone: bool,
    /// trm's handler stands in a group with another matcher
    pub(crate) elsewhere: bool,
    /// The settings name the hook anywhere
    pub(crate) named: bool,
    /// `disableAllHooks` is on
    pub(crate) disabled: bool,
}

pub(crate) fn claude_hook_state(
    settings_path: &Path,
    script_path: &Path,
) -> Result<ClaudeHook, String> {
    let settings = Settings::read(settings_path)?;
    let root = settings.parse(settings_path)?;
    validate_lossless_json(settings.text.as_deref().unwrap_or_default(), settings_path)?;
    validate_claude_hook_structure(&root, settings_path)?;
    let script = absolute(script_path)?;
    let mut state = ClaudeHook {
        run: None,
        gone: false,
        elsewhere: false,
        named: names(settings.text.as_deref(), CLAUDE_HOOK_NAMES),
        disabled: root.get("disableAllHooks").and_then(JsonValue::as_bool) == Some(true),
    };
    let groups = root
        .get("hooks")
        .and_then(|hooks| hooks.get("PreToolUse"))
        .and_then(JsonValue::as_array);
    for group in groups.unwrap_or_default() {
        let handlers = group.get("hooks").and_then(JsonValue::as_array);
        for run in handlers
            .unwrap_or_default()
            .iter()
            .filter_map(|handler| trm_hook_run(handler, &script))
        {
            if run == HookRun::Gone {
                state.gone = true;
            } else if covers_bash(group) {
                state.run.get_or_insert(run);
            } else {
                state.elsewhere = true;
            }
        }
    }
    Ok(state)
}

fn validate_lossless_json(input: &str, path: &Path) -> Result<(), String> {
    let bytes = input.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => {
                let (_, end) = JsonParser::parse_string_at(input, index)
                    .ok_or_else(|| format!("cannot parse {} string", path.display()))?;
                validate_json_string(input, index, end, path)?;
                index = end;
            }
            b' ' | b'\t' | b'\r' | b'\n' => index += 1,
            byte if byte.is_ascii_whitespace() => {
                return Err(format!(
                    "{} contains invalid JSON whitespace",
                    path.display()
                ));
            }
            b'-' | b'0'..=b'9' => {
                let start = index;
                while index < bytes.len()
                    && matches!(bytes[index], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                {
                    index += 1;
                }
                let token = &input[start..index];
                let number = token.parse::<f64>().map_err(|_| {
                    format!("{} contains an unsupported number {token}", path.display())
                })?;
                if !number.is_finite()
                    || canonical_json_number(token) != canonical_json_number(&number.to_string())
                {
                    return Err(format!(
                        "{} contains a number that cannot be preserved exactly: {token}",
                        path.display()
                    ));
                }
            }
            _ => index += 1,
        }
    }
    Ok(())
}

fn validate_json_string(input: &str, start: usize, end: usize, path: &Path) -> Result<(), String> {
    let bytes = input.as_bytes();
    let mut index = start + 1;
    while index + 1 < end {
        match bytes[index] {
            0..=0x1f => {
                return Err(format!(
                    "{} contains a raw control in a JSON string",
                    path.display()
                ));
            }
            b'\\' if bytes[index + 1] == b'u' => {
                let unit = u16::from_str_radix(&input[index + 2..index + 6], 16).map_err(|_| {
                    format!("{} contains an invalid Unicode escape", path.display())
                })?;
                if (0xd800..=0xdbff).contains(&unit) {
                    if bytes.get(index + 6..index + 8) != Some(&b"\\u"[..]) {
                        return Err(format!("{} contains an unpaired surrogate", path.display()));
                    }
                    let low =
                        u16::from_str_radix(&input[index + 8..index + 12], 16).map_err(|_| {
                            format!("{} contains an invalid Unicode escape", path.display())
                        })?;
                    if !(0xdc00..=0xdfff).contains(&low) {
                        return Err(format!("{} contains an unpaired surrogate", path.display()));
                    }
                    index += 12;
                } else if (0xdc00..=0xdfff).contains(&unit) {
                    return Err(format!("{} contains an unpaired surrogate", path.display()));
                } else {
                    index += 6;
                }
            }
            b'\\' => index += 2,
            _ => index += 1,
        }
    }
    Ok(())
}
