use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

/// User configuration loaded lazily from `~/.config/trm/config.toml` (or `$TRM_CONFIG`).
/// Zero external crates: parses flat `key = value` pairs and optional `[read]` / `[rg]` / `[stats]` headers.
#[derive(Debug, Clone)]
pub struct Config {
    pub small_lines: usize,
    pub outline_lines: usize,
    pub minified_bytes: usize,
    pub outline_bytes: usize,
    pub delta: bool,
    pub rg_max_total: usize,
    pub rg_per_file: usize,
    pub rg_max_chars: usize,
    pub reread_window_secs: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            small_lines: 80,
            outline_lines: 260,
            minified_bytes: 12_288,
            outline_bytes: 10_240,
            delta: false,
            rg_max_total: 50,
            rg_per_file: 6,
            rg_max_chars: 180,
            reread_window_secs: 180,
        }
    }
}

impl Config {
    pub fn home_dir() -> PathBuf {
        PathBuf::from(
            env::var("TRM_HOME")
                .or_else(|_| env::var("HOME"))
                .unwrap_or_else(|_| ".".into()),
        )
    }

    pub fn path() -> PathBuf {
        if let Ok(p) = env::var("TRM_CONFIG") {
            return PathBuf::from(p);
        }
        Self::home_dir()
            .join(".config")
            .join("trm")
            .join("config.toml")
    }

    pub fn load() -> Self {
        fs::read_to_string(Self::path())
            .map_or_else(|_| Self::default(), |content| Self::parse(&content))
    }

    fn parse(content: &str) -> Self {
        let mut cfg = Self::default();

        let mut section = String::new();
        for raw_line in content.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].trim().to_lowercase();
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim().to_lowercase();
            let val = v.trim().trim_matches('"').trim_matches('\'');
            let full_key = if section.is_empty() {
                key.clone()
            } else {
                format!("{section}.{key}")
            };

            match full_key.as_str() {
                "small_lines" | "read.small_lines" => {
                    if let Ok(n) = val.parse() {
                        cfg.small_lines = n;
                    }
                }
                "outline_lines" | "read.outline_lines" => {
                    if let Ok(n) = val.parse() {
                        cfg.outline_lines = n;
                    }
                }
                "outline_bytes"
                | "read.outline_bytes"
                | "markdown_outline_bytes"
                | "read.markdown_outline_bytes" => {
                    if let Ok(n) = val.parse() {
                        cfg.outline_bytes = n;
                    }
                }
                "delta" | "read.delta" => {
                    if let Ok(enabled) = val.parse() {
                        cfg.delta = enabled;
                    }
                }
                "minified_bytes" | "read.minified_bytes" => {
                    if let Ok(n) = val.parse() {
                        cfg.minified_bytes = n;
                    }
                }
                "rg_max_total" | "rg.max_total" => {
                    if let Ok(n) = val.parse() {
                        cfg.rg_max_total = n;
                    }
                }
                "rg_per_file" | "rg.per_file" => {
                    if let Ok(n) = val.parse() {
                        cfg.rg_per_file = n;
                    }
                }
                "rg_max_chars" | "rg.max_chars" => {
                    if let Ok(n) = val.parse() {
                        cfg.rg_max_chars = n;
                    }
                }
                "reread_window_secs" | "stats.reread_window_secs" => {
                    if let Ok(n) = val.parse() {
                        cfg.reread_window_secs = n;
                    }
                }
                _ => {}
            }
        }
        cfg
    }
}

pub fn run_delta(enabled: Option<bool>) -> Result<(), String> {
    let path = Config::path();
    let error = |e: io::Error| format!("{}: {e}", path.display());
    let original_path = crate::install::resolve_write_path(&path, 0).map_err(error)?;
    let original = match fs::metadata(&original_path) {
        Ok(meta) if meta.is_file() => Some(fs::read_to_string(&original_path).map_err(error)?),
        Ok(_) => return Err(format!("{} is not a regular file", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound && !path.is_symlink() => None,
        Err(e) => return Err(error(e)),
    };
    let content = original.as_deref().unwrap_or_default();
    let active = Config::parse(content).delta;
    if let Some(enabled) = enabled {
        let updated =
            edit_delta(content, enabled).map_err(|why| format!("{}: {why}", path.display()))?;
        if updated != content {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent).map_err(error)?;
            }
            crate::install::atomic_write_with_mode(
                &path,
                updated.as_bytes(),
                original.is_none().then_some(0o600),
                |file, bytes| file.write_all(bytes),
                |destination| {
                    if original_path == destination
                        && crate::install::resolve_write_path(&path, 0)? == destination
                    {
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
    }
    let state = if enabled.unwrap_or(active) {
        "on"
    } else {
        "off"
    };
    outln!("Delta: {state} ({})", path.display());
    Ok(())
}

fn edit_delta(content: &str, enabled: bool) -> Result<String, &'static str> {
    let mut section = "";
    let mut read_header_end = None;
    let mut value_range = None;
    let mut offset = 0;
    let mut dotted_read = false;
    let unsupported = "cannot safely edit this config layout";
    let bare_key = |key: &str| {
        !key.is_empty()
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    for raw in content.split_inclusive('\n') {
        let body = raw.split('#').next().unwrap_or_default();
        let line = body.trim();
        if !line.is_empty() {
            if raw.contains("\"\"\"") || raw.contains("'''") {
                return Err(unsupported);
            }
            if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                section = header.trim();
                let normalized = section.to_ascii_lowercase();
                if !bare_key(section)
                    || normalized == "read.delta"
                    || normalized.starts_with("read.delta.")
                {
                    return Err(unsupported);
                }
                if section.eq_ignore_ascii_case("read") {
                    read_header_end = Some(offset + raw.len());
                }
            } else {
                let (key, value) = body.split_once('=').ok_or(unsupported)?;
                let key = key.trim();
                let normalized = key.to_ascii_lowercase();
                let in_read = section.eq_ignore_ascii_case("read");
                if !bare_key(key)
                    || (section.is_empty()
                        && (normalized == "read" || normalized.starts_with("read.delta.")))
                    || (in_read && normalized.starts_with("delta."))
                {
                    return Err(unsupported);
                }
                let root_dotted = section.is_empty() && normalized.starts_with("read.");
                dotted_read |= root_dotted;
                if ((section.is_empty() || in_read) && normalized == "delta")
                    || (root_dotted && normalized == "read.delta")
                {
                    let trimmed = value.trim();
                    if !matches!(trimmed.trim_matches(['"', '\'']), "true" | "false") {
                        return Err("delta must be a boolean");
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
        if Config::parse(content).delta != enabled {
            updated.replace_range(range, if enabled { "true" } else { "false" });
        }
        return Ok(updated);
    }
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let at = read_header_end.unwrap_or(content.len());
    let prefix = if at > 0 && !content[..at].ends_with('\n') {
        newline
    } else {
        ""
    };
    let setting = if read_header_end.is_some() {
        format!("{prefix}delta = {enabled}{newline}")
    } else {
        if dotted_read {
            return Err(unsupported);
        }
        format!("{prefix}[read]{newline}delta = {enabled}{newline}")
    };
    updated.insert_str(at, &setting);
    Ok(updated)
}
