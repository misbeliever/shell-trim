//! Identify command locations without recording search patterns.

use std::env;
use std::path::Path;

/// Only record paths from search forms whose operands we can identify.
pub(super) fn rg_location(cwd: &Path, args: &[String]) -> Option<(String, bool)> {
    let mut args = args.iter().map(String::as_str);
    let mut explicit_pattern = false;
    let mut positional = Vec::new();
    while let Some(arg) = args.next() {
        match arg {
            "--" => {
                positional.extend(args);
                break;
            }
            "-e" | "--regexp" => {
                args.next()?;
                explicit_pattern = true;
            }
            arg if arg.starts_with("--regexp=") => explicit_pattern = true,
            "-g" | "--glob" | "-t" | "--type" | "-T" | "--type-not" | "-A" | "-B" | "-C"
            | "--after-context" | "--before-context" | "--context" => {
                args.next()?;
            }
            "-n"
            | "--line-number"
            | "-i"
            | "--ignore-case"
            | "-F"
            | "--fixed-strings"
            | "-S"
            | "--smart-case"
            | "-w"
            | "--word-regexp"
            | "-U"
            | "--multiline"
            | "--hidden"
            | "--no-ignore"
            | "-l"
            | "--files-with-matches"
            | "-c"
            | "--count" => {}
            arg if arg.starts_with('-') && arg != "-" => return None,
            _ => positional.push(arg),
        }
    }
    let paths = positional.get(usize::from(!explicit_pattern)..)?;
    search_path_label(cwd, paths)
}

pub(super) fn grep_location(cwd: &Path, args: &[String]) -> Option<(String, bool)> {
    let mut args = args.iter().map(String::as_str);
    let mut explicit_pattern = false;
    let mut recursive = false;
    let mut positional = Vec::new();
    while let Some(arg) = args.next() {
        // Native grep can stop interpreting flags at the first operand.
        if !positional.is_empty() && arg.starts_with('-') && arg != "-" {
            return None;
        }
        match arg {
            "--" => {
                positional.extend(args);
                break;
            }
            "--regexp" | "--file" => {
                args.next()?;
                explicit_pattern = true;
            }
            arg if arg.starts_with("--regexp=") || arg.starts_with("--file=") => {
                explicit_pattern = true;
            }
            "--include" | "--exclude" | "--exclude-dir" => {
                args.next()?;
            }
            arg if ["--include=", "--exclude=", "--exclude-dir="]
                .iter()
                .any(|prefix| arg.starts_with(prefix)) => {}
            "--recursive" => recursive = true,
            "--line-number" | "--ignore-case" | "--fixed-strings" | "--extended-regexp"
            | "--invert-match" | "--color=never" => {}
            arg if arg.starts_with('-') && arg != "-" => {
                for (offset, flag) in arg[1..].char_indices() {
                    recursive |= matches!(flag, 'r' | 'R');
                    if "efABCm".contains(flag) {
                        if offset + 2 == arg.len() {
                            args.next()?;
                        }
                        explicit_pattern |= matches!(flag, 'e' | 'f');
                        break;
                    }
                    if !"rRniwxEFHhIsvclLoqsa".contains(flag) {
                        return None;
                    }
                }
            }
            _ => positional.push(arg),
        }
    }
    let paths = positional.get(usize::from(!explicit_pattern)..)?;
    if (paths.is_empty() && !recursive) || paths.contains(&"-") {
        return Some(("stdin".into(), false));
    }
    search_path_label(cwd, paths)
}

fn search_path_label(cwd: &Path, paths: &[&str]) -> Option<(String, bool)> {
    let first = *paths.first()?;
    let (path, single_file) = if first == "-" {
        ("stdin".to_string(), false)
    } else {
        let path = cwd.join(first).canonicalize().ok()?;
        let single_file = paths.len() == 1 && path.is_file();
        (path.to_str()?.to_owned(), single_file)
    };
    let label = if paths.len() > 1 {
        format!("{path} +{} paths", paths.len() - 1)
    } else {
        path
    };
    Some((label, single_file))
}

pub(crate) fn command_location(cmd: &str, args: &[String]) -> Option<String> {
    if env::var("TRM_NO_TELEMETRY").as_deref() == Ok("1") {
        return None;
    }
    let cwd = match cmd {
        "git" | "cargo" => env::current_dir().ok()?,
        _ => return None,
    };
    let path = if cmd == "git" {
        if env::var_os("GIT_DIR").is_some() || env::var_os("GIT_WORK_TREE").is_some() {
            return None;
        }
        let mut dir = cwd;
        let (prefix, _) = args.split_at(crate::git_cmd::chdir_prefix_len(args));
        for pair in prefix.as_chunks::<2>().0 {
            if !pair[1].is_empty() {
                dir = dir.join(&pair[1]).canonicalize().ok()?;
            }
        }
        dir.ancestors()
            .find(|dir| dir.join(".git").exists())
            .unwrap_or(&dir)
            .to_path_buf()
    } else {
        let mut args = args
            .iter()
            .map(String::as_str)
            .take_while(|arg| *arg != "--");
        let manifest = args.find_map(|arg| {
            if arg == "--manifest-path" {
                Some(None)
            } else {
                arg.strip_prefix("--manifest-path=").map(Some)
            }
        });
        if let Some(manifest) = manifest {
            let path = cwd.join(manifest.or_else(|| args.next())?);
            if !path.is_file() {
                return None;
            }
            path.parent()?.canonicalize().ok()?
        } else {
            cwd.ancestors()
                .find(|dir| dir.join("Cargo.toml").is_file())
                .unwrap_or(&cwd)
                .to_path_buf()
        }
    };
    Some(path.to_str()?.to_string())
}
