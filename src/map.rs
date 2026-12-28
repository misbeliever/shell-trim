use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{cli::MapOptions, fs_cmd::is_noisy_path, lang::Language, outline, telemetry};

const WALK_LIMIT: usize = 20_000;
const OUTLINE_FILE_LIMIT: usize = 256;
const FILE_BYTES_LIMIT: usize = 256 * 1024;
const DECLS_PER_FILE: usize = 5;

pub(crate) fn run_setting(setting: Option<bool>, dir: &str) -> Result<(), String> {
    let path = fs::canonicalize(dir).map_err(|error| format!("{dir}: {error}"))?;
    if !path.is_dir() {
        return Err(format!("{dir} is not a directory"));
    }
    let root = crate::repo_preferences::root(&path).ok_or("map settings require a Git checkout")?;
    if let Some(enabled) = setting {
        for line in crate::install::set_map_note(root, enabled)? {
            outln!("  {line}");
        }
        crate::repo_preferences::set(root, "map", if enabled { "on" } else { "off" })?;
    }
    let (value, _) = crate::repo_preferences::get(root, "map")
        .unwrap_or_else(|| ("available (no preference)".into(), 0));
    outln!("Map: {value} ({})", root.display());
    if setting == Some(true) {
        outln!("{}", crate::install::MAP_NEW_SESSION);
    }
    Ok(())
}

pub fn run(opts: &MapOptions) -> Result<(), String> {
    let dir = Path::new(&opts.dir);
    let root = fs::canonicalize(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !root.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    if let Some(checkout) = crate::repo_preferences::root(&root)
        && crate::repo_preferences::get(checkout, "map").is_some_and(|(value, _)| value == "off")
    {
        return Err("map is off for this checkout; run trm map on to enable it".into());
    }
    let (mut files, partial_walk) =
        tracked_files(&root).map_or_else(|| walk_files(&root), |files| (files, false));
    files.retain(|path| !is_noisy_path(path));
    // Cached: the priority detects each file's language, too slow to repeat per comparison
    files.sort_by_cached_key(|path| (file_priority(path), path.clone()));
    files.dedup();

    let mut groups = BTreeMap::new();
    let mut entries = Vec::new();
    let mut sources = Vec::new();
    for path in &files {
        let test = is_test_path(path);
        if let Some((dir, _)) = path.split_once('/') {
            *groups.entry(dir).or_insert(0usize) += 1;
        }
        if !test && is_entry(path) {
            entries.push(path.as_str());
        }
        if !test && source_language(path).is_some() {
            sources.push(path.as_str());
        }
    }

    let mut shape = String::new();
    let mut shown_shape = 0;
    let shape_budget = opts.budget / 4;
    for entry in entries.iter().take(5) {
        let line = format!("Entry: {}\n", reference(dir, entry));
        shown_shape += usize::from(append_if_fits(&mut shape, &line, shape_budget));
    }
    let mut sorted_groups: Vec<_> = groups.iter().collect();
    sorted_groups.sort_by_key(|(dir, _)| (!is_source_dir(dir), **dir));
    for (&name, &count) in sorted_groups {
        let line = format!("  {name}/ ({count} files)\n");
        shown_shape += usize::from(append_if_fits(&mut shape, &line, shape_budget));
    }

    // Reserve enough space for the omission counts even at the smallest allowed budget.
    let footer_budget = 23;
    let main_budget = opts.budget - footer_budget;
    let mut output = format!("Repo map ({} files)\n", files.len());
    if !append_if_fits(&mut output, &shape, main_budget) {
        shown_shape = 0;
    }

    let mut candidates = Vec::new();
    let mut total_declarations = 0;
    let mut scanned = 0;
    for path in sources.iter().take(OUTLINE_FILE_LIMIT) {
        if let Some(mut decls) = declarations(&root, path) {
            scanned += 1;
            total_declarations += decls.len();
            decls.sort_by_key(|(_, decl)| !is_public(decl, source_language(path).unwrap()));
            decls.truncate(DECLS_PER_FILE);
            candidates.push((*path, decls));
        }
    }

    let mut shown_declarations = 0;
    for rank in 0..DECLS_PER_FILE {
        for (path, decls) in &candidates {
            if let Some((line, decl)) = decls.get(rank) {
                let label = reference(dir, path);
                let row = format!("{label}:{line} {decl}\n");
                shown_declarations += usize::from(append_if_fits(&mut output, &row, main_budget));
            }
        }
    }

    let hidden_shape = entries.len() + groups.len() - shown_shape;
    let hidden_decls = total_declarations - shown_declarations;
    let unscanned = sources.len() - scanned;
    if hidden_shape > 0 || hidden_decls > 0 || unscanned > 0 || partial_walk {
        let footer = format!(
            "Omitted: {hidden_shape} shape, {hidden_decls} symbols, {unscanned} files{}\n",
            if partial_walk { " (walk capped)" } else { "" }
        );
        if !append_if_fits(&mut output, &footer, opts.budget) {
            append_if_fits(&mut output, "More omitted\n", opts.budget);
        }
    }
    crate::output::write(output.as_bytes())?;
    telemetry::CommandEvent {
        cmd: "map",
        path: &root.to_string_lossy(),
        fp: None,
        location: None,
        lang: "text",
        req_mode: "map",
        eff_mode: "map",
        total_lines: 0,
        raw_bytes: 0,
        out_bytes: output.len(),
    }
    .log();
    Ok(())
}

fn tracked_files(root: &Path) -> Option<Vec<String>> {
    let output = Command::new("git")
        .current_dir(root)
        .args(["ls-files", "-z", "--", "."])
        .output()
        .ok()?;
    output.status.success().then(|| {
        output
            .stdout
            .split(|&byte| byte == 0)
            .filter_map(|name| std::str::from_utf8(name).ok())
            .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
            .map(str::to_owned)
            .collect()
    })
}

fn walk_files(root: &Path) -> (Vec<String>, bool) {
    let mut pending = vec![PathBuf::new()];
    let mut files = Vec::new();
    let mut remaining = WALK_LIMIT;
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(root.join(&dir)) else {
            continue;
        };
        let mut entries: Vec<_> = entries.take(remaining + 1).collect();
        if entries.len() > remaining {
            return (files, true);
        }
        remaining -= entries.len();
        entries.sort_by_key(|entry| entry.as_ref().ok().map(|e| e.file_name()));
        for entry in entries.into_iter().flatten() {
            let path = dir.join(entry.file_name());
            let Some(name) = path.to_str() else { continue };
            if is_noisy_path(name) || name.chars().any(char::is_control) {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                files.push(name.to_string());
            }
        }
    }
    (files, false)
}

fn declarations(root: &Path, path: &str) -> Option<Vec<(usize, String)>> {
    let path_on_disk = fs::canonicalize(root.join(path)).ok()?;
    if !path_on_disk.starts_with(root) {
        return None;
    }
    let meta = fs::metadata(&path_on_disk).ok()?;
    if !meta.is_file() || meta.len() > FILE_BYTES_LIMIT as u64 {
        return None;
    }
    let file = File::open(path_on_disk).ok()?;
    let mut content = String::new();
    file.take((FILE_BYTES_LIMIT + 1) as u64)
        .read_to_string(&mut content)
        .ok()?;
    if content.len() > FILE_BYTES_LIMIT || content.contains('\0') {
        return None;
    }
    let lines: Vec<_> = content.lines().collect();
    let lang = source_language(path)?;
    Some(
        outline::extract_outline(&lines, lang)
            .into_iter()
            .filter_map(|entry| {
                let (range, declaration) = entry.split_once('|')?;
                let declaration = declaration.strip_prefix(' ')?;
                // Only the types of a `type (` group are indented in Go
                let grouped = lang == Language::Go && declaration.starts_with(' ');
                let group = lang == Language::Go
                    && (declaration.strip_prefix("type"))
                        .is_some_and(|rest| rest.trim_start().starts_with('('));
                if declaration.starts_with(char::is_whitespace) && !grouped
                    || declaration.starts_with("//")
                    || declaration.starts_with("# ")
                    || group
                    || (lang == Language::Rust && is_bare_module(declaration))
                {
                    return None;
                }
                let declaration = if grouped {
                    format!("type {}", declaration.trim_start())
                } else {
                    declaration.to_string()
                };
                let start = range
                    .trim()
                    .strip_prefix('L')?
                    .split('-')
                    .next()?
                    .parse()
                    .ok()?;
                let declaration = declaration.chars().filter(|c| !c.is_control()).collect();
                Some((start, declaration))
            })
            .collect(),
    )
}

fn is_bare_module(declaration: &str) -> bool {
    let code = declaration
        .split("//")
        .next()
        .unwrap_or_default()
        .trim_end();
    code.strip_suffix(';').is_some_and(|code| {
        let mut words = code.split_whitespace();
        matches!(
            (words.next(), words.next(), words.next()),
            (Some("mod"), Some(_), None)
        )
    })
}

fn source_language(path: &str) -> Option<Language> {
    let lang = Language::detect(path, None);
    (lang.supports_outline()
        && !matches!(lang, Language::Markdown | Language::Json | Language::Yaml))
    .then_some(lang)
}

fn is_public(declaration: &str, lang: Language) -> bool {
    if lang == Language::Go {
        let name = declaration.split_whitespace().nth(1);
        return name
            .and_then(|name| name.chars().next())
            .is_some_and(char::is_uppercase);
    }
    declaration.starts_with("pub ")
        || declaration.starts_with("pub(")
        || declaration.starts_with("public ")
        || declaration.starts_with("open ")
        || declaration.starts_with("export ")
}

fn file_priority(path: &str) -> u8 {
    if is_test_path(path) {
        3
    } else if is_entry(path) {
        0
    } else if path.split('/').any(is_source_dir) {
        1
    } else {
        2
    }
}

fn is_entry(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(
        name,
        "Cargo.toml" | "package.json" | "Package.swift" | "mod.rs" | "lib.rs"
    ) || name
        .split_once('.')
        .is_some_and(|(stem, _)| matches!(stem, "main" | "index" | "__main__"))
        && source_language(path).is_some()
}

fn is_source_dir(segment: &str) -> bool {
    matches!(segment, "src" | "lib" | "cmd" | "pkg" | "Sources")
}

fn is_test_path(path: &str) -> bool {
    path.split('/')
        .any(|s| matches!(s, "test" | "tests" | "Tests" | "fixtures" | "__tests__"))
        || path.rsplit('/').next().is_some_and(|name| {
            name.starts_with("test_")
                || name.contains(".test.")
                || name.contains(".spec.")
                || name.ends_with("_test.go")
        })
}

fn reference(dir: &Path, path: &str) -> String {
    if dir == Path::new(".") {
        path.to_string()
    } else {
        dir.join(path).display().to_string()
    }
}

fn append_if_fits(output: &mut String, line: &str, budget: usize) -> bool {
    if telemetry::estimate_tokens_for_lang(output.len() + line.len(), "text") > budget {
        return false;
    }
    output.push_str(line);
    true
}
