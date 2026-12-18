use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use crate::json::{JsonParser, JsonValue};

use super::{atomic_write_with_mode, resolve_write_path};

pub(super) struct ClaudeSettingsUpdate {
    pub(super) content: Option<Vec<u8>>,
    pub(super) status: &'static str,
    /// The file as preflight read it; `None` when there was none
    original: Option<String>,
}

impl ClaudeSettingsUpdate {
    fn unchanged() -> Self {
        Self {
            content: None,
            status: "unchanged",
            original: None,
        }
    }

    /// Write the new settings, unless the file changed since preflight read it.
    pub(super) fn write(&self, path: &Path) -> Result<(), String> {
        let Some(contents) = &self.content else {
            return Ok(());
        };
        atomic_write_with_mode(
            path,
            contents,
            None,
            |file, bytes| file.write_all(bytes),
            |destination| {
                check_agy_hook_snapshot(path, self.original.as_deref())?;
                if resolve_write_path(path, 0)? != destination {
                    return Err(agy_hook_changed());
                }
                Ok(())
            },
        )
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
    }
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

pub(super) enum AgyHookUpdate {
    Unchanged,
    Write {
        root: JsonValue,
        original: Option<String>,
    },
    Remove(String),
}

impl AgyHookUpdate {
    pub(super) fn apply(self, path: &Path, dry_run: bool) -> Result<&'static str, String> {
        match self {
            Self::Unchanged => Ok("unchanged"),
            Self::Write { root, original } => {
                if !dry_run {
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent)
                            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
                    }
                    atomic_write_with_mode(
                        path,
                        root.to_pretty_string(2).as_bytes(),
                        None,
                        |file, bytes| file.write_all(bytes),
                        |destination| {
                            check_agy_hook_snapshot(path, original.as_deref())?;
                            if resolve_write_path(path, 0)? != destination {
                                return Err(agy_hook_changed());
                            }
                            Ok(())
                        },
                    )
                    .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
                }
                Ok(if original.is_some() {
                    "updated"
                } else {
                    "created"
                })
            }
            Self::Remove(original) => {
                if !dry_run {
                    // A concurrent edit can still land between this check and deletion.
                    check_agy_hook_snapshot(path, Some(&original))
                        .and_then(|()| fs::remove_file(path))
                        .map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
                }
                Ok("removed")
            }
        }
    }
}

fn agy_hook_changed() -> io::Error {
    io::Error::other("hook settings changed since preflight; retry the command")
}

fn check_agy_hook_snapshot(path: &Path, original: Option<&str>) -> io::Result<()> {
    if let Some(original) = original {
        match fs::read(path) {
            Ok(current) if current == original.as_bytes() => Ok(()),
            Ok(_) => Err(agy_hook_changed()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(agy_hook_changed()),
            Err(error) => Err(error),
        }
    } else {
        match fs::symlink_metadata(path) {
            Ok(_) => Err(agy_hook_changed()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

pub(super) fn prepare_agy_hook_install(path: &Path) -> Result<AgyHookUpdate, String> {
    let entry = agy_hook_entry();
    if path.exists() {
        let existing =
            fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let mut parsed = if existing.trim().is_empty() {
            JsonValue::Object(Vec::new())
        } else {
            JsonParser::parse(&existing)
                .map_err(|e| format!("cannot parse {}: {e}", path.display()))?
        };
        let Some(entries) = parsed.as_object_mut() else {
            return Err(format!("{} root must be a JSON object", path.display()));
        };
        if let Some((_, val)) = entries.iter_mut().find(|(k, _)| k == "trm-rewrite") {
            if *val == entry {
                return Ok(AgyHookUpdate::Unchanged);
            }
            *val = entry;
        } else {
            entries.push(("trm-rewrite".to_string(), entry));
        }
        validate_lossless_json(&existing, path)?;
        Ok(AgyHookUpdate::Write {
            root: parsed,
            original: Some(existing),
        })
    } else {
        Ok(AgyHookUpdate::Write {
            root: JsonValue::Object(vec![("trm-rewrite".to_string(), entry)]),
            original: None,
        })
    }
}

pub(super) fn prepare_agy_hook_removal(path: &Path) -> Result<AgyHookUpdate, String> {
    let existing =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let Ok(mut parsed) = JsonParser::parse(&existing) else {
        return Ok(AgyHookUpdate::Unchanged);
    };
    let Some(entries) = parsed.as_object_mut() else {
        return Ok(AgyHookUpdate::Unchanged);
    };
    let before = entries.len();
    entries.retain(|(k, _)| k != "trm-rewrite");
    if entries.len() == before {
        return Ok(AgyHookUpdate::Unchanged);
    }
    if entries.is_empty() {
        Ok(AgyHookUpdate::Remove(existing))
    } else {
        validate_lossless_json(&existing, path)?;
        Ok(AgyHookUpdate::Write {
            root: parsed,
            original: Some(existing),
        })
    }
}

fn claude_hook_command(script_path: &Path) -> Result<String, String> {
    let absolute_path = if script_path.is_absolute() {
        script_path.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|e| format!("cannot resolve Claude hook path: {e}"))?
            .join(script_path)
    };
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

fn claude_bash_group(group: &JsonValue) -> bool {
    group.get("matcher").and_then(JsonValue::as_str) == Some("Bash")
}

fn is_trm_claude_handler(handler: &JsonValue, command: &str) -> bool {
    handler.get("type").and_then(JsonValue::as_str) == Some("command")
        && handler
            .get("command")
            .and_then(JsonValue::as_str)
            .is_some_and(|value| value == command || value == "~/.claude/hooks/trm-rewrite.sh")
}

fn prune_trm_claude_handlers(
    groups: &mut Vec<JsonValue>,
    command: &str,
    keep_one: bool,
) -> (bool, bool) {
    let mut kept = false;
    let mut changed = false;
    groups.retain_mut(|group| {
        if !claude_bash_group(group) {
            return true;
        }
        let handlers = &mut group
            .as_object_mut()
            .expect("Claude group shape checked above")
            .iter_mut()
            .find(|(key, _)| key == "hooks")
            .expect("Claude group hooks checked above")
            .1;
        let handlers = handlers
            .as_array_mut()
            .expect("Claude handlers checked above");
        let before = handlers.len();
        handlers.retain(|handler| {
            if !is_trm_claude_handler(handler, command) {
                return true;
            }
            if keep_one && !kept {
                kept = true;
                return true;
            }
            false
        });
        let removed = handlers.len() < before;
        changed |= removed;
        !removed || !handlers.is_empty()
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

pub(super) fn prepare_claude_hook_settings(
    path: &Path,
    script_path: &Path,
    remove: bool,
) -> Result<ClaudeSettingsUpdate, String> {
    let exists = match fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(format!("cannot inspect {}: {error}", path.display())),
    };
    let original = if exists {
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?
    } else {
        String::new()
    };
    let mut root = if exists {
        JsonParser::parse(&original).map_err(|e| format!("cannot parse {}: {e}", path.display()))?
    } else {
        JsonValue::Object(Vec::new())
    };
    validate_lossless_json(&original, path)?;
    validate_claude_hook_structure(&root, path)?;
    let command = claude_hook_command(script_path)?;
    let mut changed;

    let root_entries = root
        .as_object_mut()
        .expect("Claude settings shape checked above");
    let hooks_index = root_entries.iter().position(|(name, _)| name == "hooks");

    if remove {
        let Some(hooks_index) = hooks_index else {
            return Ok(ClaudeSettingsUpdate::unchanged());
        };
        let hooks = root_entries[hooks_index]
            .1
            .as_object_mut()
            .expect("Claude hooks shape checked above");
        let Some(pre_index) = hooks.iter().position(|(name, _)| name == "PreToolUse") else {
            return Ok(ClaudeSettingsUpdate::unchanged());
        };
        let entries = hooks[pre_index]
            .1
            .as_array_mut()
            .expect("Claude PreToolUse shape checked above");
        (_, changed) = prune_trm_claude_handlers(entries, &command, false);
        if changed && entries.is_empty() {
            hooks.remove(pre_index);
            if hooks.is_empty() {
                root_entries.remove(hooks_index);
            }
        }
    } else {
        if hooks_index.is_none() {
            root_entries.push(("hooks".to_string(), JsonValue::Object(Vec::new())));
        }
        let hooks_index = hooks_index.unwrap_or(root_entries.len() - 1);
        let hooks = root_entries[hooks_index]
            .1
            .as_object_mut()
            .expect("Claude hooks shape checked above");
        let pre_index = hooks.iter().position(|(name, _)| name == "PreToolUse");
        if let Some(pre_index) = pre_index {
            let entries = hooks[pre_index]
                .1
                .as_array_mut()
                .expect("Claude PreToolUse shape checked above");
            let kept_own;
            (kept_own, changed) = prune_trm_claude_handlers(entries, &command, true);
            if !kept_own {
                entries.push(claude_hook_entry(command));
                changed = true;
            }
        } else {
            hooks.push((
                "PreToolUse".to_string(),
                JsonValue::Array(vec![claude_hook_entry(command)]),
            ));
            changed = true;
        }
    }

    if !changed {
        return Ok(ClaudeSettingsUpdate::unchanged());
    }
    Ok(ClaudeSettingsUpdate {
        original: exists.then_some(original),
        content: Some(root.to_pretty_string(2).into_bytes()),
        status: if remove {
            "removed"
        } else if exists {
            "updated"
        } else {
            "created"
        },
    })
}

pub(crate) fn claude_hook_configured(
    settings_path: &Path,
    script_path: &Path,
) -> Result<bool, String> {
    if !settings_path.exists() {
        return Ok(false);
    }
    let contents = fs::read_to_string(settings_path)
        .map_err(|e| format!("cannot read {}: {e}", settings_path.display()))?;
    let root = JsonParser::parse(&contents)
        .map_err(|e| format!("cannot parse {}: {e}", settings_path.display()))?;
    validate_lossless_json(&contents, settings_path)?;
    validate_claude_hook_structure(&root, settings_path)?;
    let command = claude_hook_command(script_path)?;
    let hooks = root.get("hooks").and_then(JsonValue::as_object);
    let entries = hooks
        .and_then(|fields| fields.iter().find(|(name, _)| name == "PreToolUse"))
        .and_then(|(_, value)| value.as_array());
    Ok(entries.is_some_and(|entries| {
        entries
            .iter()
            .filter(|group| claude_bash_group(group))
            .any(|group| {
                group
                    .get("hooks")
                    .and_then(JsonValue::as_array)
                    .is_some_and(|handlers| {
                        handlers
                            .iter()
                            .any(|handler| is_trm_claude_handler(handler, &command))
                    })
            })
    }))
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

fn canonical_json_number(token: &str) -> Option<(bool, String, i64)> {
    let (negative, token) = token
        .strip_prefix('-')
        .map_or((false, token), |unsigned| (true, unsigned));
    let (mantissa, exponent) = token
        .split_once(['e', 'E'])
        .map_or((token, 0), |(mantissa, exponent)| {
            (mantissa, exponent.parse::<i64>().unwrap_or(i64::MAX))
        });
    if exponent == i64::MAX {
        return None;
    }
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if integer.len() > 1 && integer.starts_with('0') {
        return None;
    }
    let mut digits = format!("{integer}{fraction}");
    let mut exponent = exponent.checked_sub(fraction.len() as i64)?;
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        return Some((false, "0".to_string(), 0));
    }
    digits = trimmed.to_string();
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
        exponent = exponent.checked_add(1)?;
    }
    Some((negative, digits, exponent))
}
