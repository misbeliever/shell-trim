use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::json::JsonParser;
use crate::repo_preferences::git_dir;
use crate::telemetry;

use super::imports::{imported_files, is_blank, read_lossy};
use super::{Homes, MIN_SHARED_BLOCK_BYTES, RuleItem, RuleOverlap, SkillItem};

pub(super) fn repo_ancestors(cwd: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut cur = Some(cwd.to_path_buf());
    while let Some(dir) = cur {
        let has_git = dir.join(".git").exists();
        out.push(dir.clone());
        if has_git {
            break;
        }
        cur = dir.parent().map(Path::to_path_buf);
    }
    out
}

/// Who reads the shared `.agents/skills` folders. Claude Code's documentation names only
/// `.claude/skills`.
const AGENTS_SKILLS_READERS: &[&str] = &["agy", "codex", "cursor", "copilot", "pi"];

/// Whether a file with this label and these readers belongs in the requested view.
pub(super) fn in_view<F: Fn(&str) -> bool>(want_agent: &F, label: &str, readers: &[&str]) -> bool {
    want_agent(label) || readers.iter().any(|agent| want_agent(agent))
}

pub(super) fn add_readers(readers: &mut Vec<&'static str>, more: &[&'static str]) {
    for agent in more {
        if !readers.contains(agent) {
            readers.push(agent);
        }
    }
}

/// The project instructions Claude Code loads, which it reads in place of `AGENTS.md`. They
/// can be in any folder from the working directory up; a blank file is not one of them.
fn claude_instructions(
    homes: &Homes,
    ancestors: &[PathBuf],
    nested: Option<&NestedWorktree>,
) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in folders_up(ancestors) {
        let around = nested.is_some_and(|tree| tree.is_around(dir));
        for file in ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"] {
            let path = dir.join(file);
            if path.is_file()
                && (!around || file == "CLAUDE.local.md")
                && !is_own_file(homes, &path)
                && !is_blank_file(&path)
            {
                files.push(path);
            }
        }
    }
    files
}

/// The same for a session that starts in this checkout.
pub(crate) fn claude_instructions_at(root: &Path) -> Vec<PathBuf> {
    let ancestors = repo_ancestors(root);
    let nested = NestedWorktree::find(&ancestors);
    claude_instructions(&Homes::find(), &ancestors, nested.as_ref())
}

/// A linked worktree inside its main checkout, which holds the same instruction files.
struct NestedWorktree {
    root: PathBuf,
    main: PathBuf,
}

impl NestedWorktree {
    fn find(ancestors: &[PathBuf]) -> Option<NestedWorktree> {
        let root = ancestors.last()?;
        let git_dir = git_dir(root)?;
        // Only the git directory of a linked worktree has this file
        let common = fs::read_to_string(git_dir.join("commondir")).ok()?;
        let common = fs::canonicalize(git_dir.join(common.trim_end())).ok()?;
        let main = if common.ends_with(".git") {
            common.parent()?.to_path_buf()
        } else {
            common
        };
        let root = real_path(root);
        (root != main && root.starts_with(&main)).then_some(NestedWorktree { root, main })
    }

    /// Whether a folder above the worktree is the main checkout or in it. Claude Code reads
    /// only `CLAUDE.local.md` there.
    fn is_around(&self, dir: &Path) -> bool {
        let dir = real_path(dir);
        dir.starts_with(&self.main) && !dir.starts_with(&self.root)
    }

    /// Whether Pi leaves this file out because the worktree has its own of that name.
    fn hides_from_pi(&self, dir: &Path, file: &str) -> bool {
        self.main.join(".git").exists()
            && real_path(dir) == self.main
            && pi_file(&self.root) == Some(file)
    }
}

/// The one instruction file Pi reads in a folder.
fn pi_file(dir: &Path) -> Option<&'static str> {
    ["AGENTS.override.md", "AGENTS.md", "CLAUDE.md"]
        .into_iter()
        .find(|file| dir.join(file).is_file())
}

/// Whether this is your own `CLAUDE.md`, in Claude Code's folder, which is not a project file.
fn is_own_file(homes: &Homes, path: &Path) -> bool {
    // Compare real folders: either path can go through a link
    path.ends_with("CLAUDE.md") && path.parent().map(real_path) == Some(real_path(&homes.claude))
}

fn real_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_blank_file(path: &Path) -> bool {
    read_lossy(path).is_some_and(|text| is_blank(&text))
}

/// Every folder from the working directory up, past the repository. Claude Code skips the root
/// of the file system unless it starts there.
fn folders_up(ancestors: &[PathBuf]) -> impl Iterator<Item = &Path> {
    let cwd = ancestors.first().map(PathBuf::as_path);
    cwd.into_iter()
        .flat_map(Path::ancestors)
        .filter(move |dir| dir.parent().is_some() || Some(*dir) == cwd)
}

/// The agents that load an instruction file of this name when a session starts in or below
/// `dir`, as their documentation says.
fn instruction_readers(dir: &Path, file: &str, claude_instructions: bool) -> Vec<&'static str> {
    let has = |name: &str| dir.join(name).is_file();
    let mut readers = match file {
        "AGENTS.override.md" => vec!["codex", "pi"],
        "AGENTS.md" => vec!["agy", "cursor", "copilot"],
        "CLAUDE.md" => vec!["claude", "cursor", "copilot"],
        ".claude/CLAUDE.md" => vec!["claude", "copilot"],
        "CLAUDE.local.md" => vec!["claude"],
        "GEMINI.md" => vec!["agy", "copilot"],
        _ => Vec::new(),
    };
    // Codex and Pi read one file per folder
    if file == "AGENTS.md" && !has("AGENTS.override.md") {
        readers.extend(["codex", "pi"]);
    }
    if file == "CLAUDE.md" && !has("AGENTS.override.md") && !has("AGENTS.md") {
        readers.push("pi");
    }
    if file == "AGENTS.md" && !claude_instructions {
        readers.push("claude");
    }
    readers
}

struct RuleCandidate {
    agent: &'static str,
    readers: Vec<&'static str>,
    path: PathBuf,
}

pub(super) fn scan_rules<F>(
    homes: &Homes,
    ancestors: &[PathBuf],
    want_agent: &F,
    include_blocks: bool,
) -> Vec<RuleItem>
where
    F: Fn(&str) -> bool,
{
    let home = &homes.user;
    // Codex and Pi read one file in their home folder too. Codex passes over an empty override
    let has_text = |path: &Path| read_lossy(path).is_some_and(|text| !text.trim().is_empty());
    let codex_file = Some(homes.codex.join("AGENTS.override.md"))
        .filter(|path| has_text(path))
        .unwrap_or_else(|| homes.codex.join("AGENTS.md"));
    let pi_folder = home.join(".pi/agent");
    let pi_path = pi_folder.join(pi_file(&pi_folder).unwrap_or("AGENTS.md"));
    let mut candidates: Vec<RuleCandidate> = [
        ("codex", codex_file),
        ("agy", home.join(".gemini/config/GEMINI.md")),
        ("claude", homes.claude.join("CLAUDE.md")),
        ("copilot", home.join(".copilot/copilot-instructions.md")),
        ("pi", pi_path),
    ]
    .map(|(agent, path)| RuleCandidate {
        agent,
        readers: vec![agent],
        path,
    })
    .into();
    collect_dir_files(
        &home.join(".cursor/rules"),
        "mdc",
        "cursor",
        "cursor",
        &mut candidates,
    );
    let nested = NestedWorktree::find(ancestors);
    let claude_instructions = !claude_instructions(homes, ancestors, nested.as_ref()).is_empty();
    for dir in folders_up(ancestors) {
        let in_project = ancestors.iter().any(|a| a == dir);
        for file in [
            "AGENTS.override.md",
            "AGENTS.md",
            "CLAUDE.md",
            ".claude/CLAUDE.md",
            "CLAUDE.local.md",
            "GEMINI.md",
        ] {
            let path = dir.join(file);
            // Your own one is already listed
            if file == ".claude/CLAUDE.md" && is_own_file(homes, &path) {
                continue;
            }
            let mut readers = instruction_readers(dir, file, claude_instructions);
            // Only these two look above the repository
            readers.retain(|agent| in_project || ["claude", "pi"].contains(agent));
            if let Some(tree) = &nested {
                readers.retain(|&agent| match agent {
                    "claude" => file == "CLAUDE.local.md" || !tree.is_around(dir),
                    "pi" => !tree.hides_from_pi(dir, file),
                    _ => true,
                });
            }
            candidates.push(RuleCandidate {
                agent: "repo",
                readers,
                path,
            });
        }
    }
    for dir in ancestors {
        for (folder, ext, reader) in [
            (".cursor/rules", "mdc", "cursor"),
            (".agents/rules", "md", "agy"),
        ] {
            collect_dir_files(&dir.join(folder), ext, "repo", reader, &mut candidates);
        }
    }
    let read_by_claude = candidates.iter().filter(|c| c.readers.contains(&"claude"));
    let imported = imported_files(home, read_by_claude.map(|c| c.path.as_path()));
    for candidate in &mut candidates {
        if fs::canonicalize(&candidate.path).is_ok_and(|path| imported.contains(&path)) {
            add_readers(&mut candidate.readers, &["claude"]);
        }
        if candidate.readers.contains(&"claude") && is_blank_file(&candidate.path) {
            candidate.readers.retain(|&agent| agent != "claude");
        }
    }
    candidates.retain(|c| !c.readers.is_empty());
    // A file with two names keeps the one the requested agent knows
    candidates.sort_by_key(|c| !in_view(want_agent, c.agent, &c.readers));

    let mut seen: BTreeMap<PathBuf, usize> = BTreeMap::new();
    let mut out: Vec<RuleItem> = Vec::new();
    for candidate in candidates {
        let path = candidate.path;
        if !path.is_file() {
            continue;
        }
        let key = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if let Some(&index) = seen.get(&key) {
            add_readers(&mut out[index].readers, &candidate.readers);
            continue;
        }
        if !in_view(want_agent, candidate.agent, &candidate.readers) {
            continue;
        }
        let Ok(raw) = fs::read(&path) else {
            continue;
        };
        let bytes = raw.len();
        let content = String::from_utf8_lossy(&raw);
        let tokens = telemetry::estimate_tokens_for_lang(bytes, "markdown");
        seen.insert(key, out.len());
        out.push(RuleItem {
            agent: candidate.agent.to_string(),
            readers: candidate.readers,
            path: path.to_string_lossy().into_owned(),
            bytes,
            tokens,
            has_trm: content.contains("<!-- trm:start -->"),
            blocks: if include_blocks {
                rule_blocks(&content)
            } else {
                BTreeMap::new()
            },
        });
    }

    out.sort_by_key(|r| std::cmp::Reverse(r.tokens));
    out
}

fn rule_blocks(content: &str) -> BTreeMap<String, usize> {
    let mut blocks = BTreeMap::new();
    let mut block = String::new();
    let mut start = 0;
    for (i, line) in content.lines().chain([""]).enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            if block.len() >= MIN_SHARED_BLOCK_BYTES {
                blocks.entry(std::mem::take(&mut block)).or_insert(start);
            }
            block.clear();
            continue;
        }
        if block.is_empty() {
            start = i + 1;
        }
        for word in trimmed.split_whitespace() {
            if !block.is_empty() {
                block.push(' ');
            }
            block.push_str(word);
        }
    }
    blocks
}

pub(super) fn rule_overlaps(rules: &[RuleItem]) -> Vec<RuleOverlap<'_>> {
    let mut overlaps = Vec::new();
    for repo in rules.iter().filter(|rule| rule.agent == "repo") {
        for global in rules.iter().filter(|rule| {
            rule.agent != "repo" && rule.readers.iter().any(|a| repo.readers.contains(a))
        }) {
            for (block, &repo_line) in &repo.blocks {
                if let Some(&global_line) = global.blocks.get(block) {
                    overlaps.push(RuleOverlap {
                        global,
                        repo,
                        global_line,
                        repo_line,
                        tokens: telemetry::estimate_tokens_for_lang(block.len(), "markdown"),
                    });
                }
            }
        }
    }
    overlaps.sort_by_key(|overlap| std::cmp::Reverse(overlap.tokens));
    overlaps
}

/// Whether a file in a rules folder is loaded when a session starts. Antigravity discards one
/// without a valid `trigger`, and loads all but `always_on` later or on request.
fn is_startup_rule(content: &str, reader: &str) -> bool {
    if reader == "agy" {
        return frontmatter_value(content, "trigger").as_deref() == Some("always_on");
    }
    !frontmatter_value(content, "alwaysApply").is_some_and(|v| v.eq_ignore_ascii_case("false"))
}

fn collect_dir_files(
    dir: &Path,
    ext: &str,
    agent: &'static str,
    reader: &'static str,
    out: &mut Vec<RuleCandidate>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.extension().and_then(|e| e.to_str()) == Some(ext)
            && let Some(text) = read_lossy(&p)
        {
            // Claude can still import one that its own agent does not load
            let at_startup = is_startup_rule(&text, reader);
            out.push(RuleCandidate {
                agent,
                readers: at_startup.then_some(reader).into_iter().collect(),
                path: p,
            });
        }
    }
}

fn load_agy_plugin_overrides(home: &Path) -> BTreeMap<String, bool> {
    let mut overrides = BTreeMap::new();
    for rel in [
        ".gemini/config/config.json",
        ".gemini/antigravity-cli/config.json",
    ] {
        let path = home.join(rel);
        let Ok(raw) = fs::read_to_string(path) else {
            continue;
        };
        let Ok(root) = JsonParser::parse(&raw) else {
            continue;
        };
        let Some(plugins) = root.get("plugins").and_then(|v| v.as_object()) else {
            continue;
        };
        for (name, cfg) in plugins {
            if let Some(enabled) = cfg.get("enabled").and_then(|v| v.as_bool()) {
                overrides.insert(name.clone(), enabled);
            }
        }
    }
    overrides
}

fn is_plugin_enabled(
    plugin_dir: &Path,
    dir_name: &str,
    overrides: &BTreeMap<String, bool>,
) -> bool {
    if let Some(&enabled) = overrides.get(dir_name) {
        return enabled;
    }
    for rel in [
        "plugin.json",
        ".antigravity-plugin/plugin.json",
        ".gemini-plugin/plugin.json",
    ] {
        let p = plugin_dir.join(rel);
        if let Ok(raw) = fs::read_to_string(p)
            && let Ok(val) = JsonParser::parse(&raw)
        {
            if val.get("disabled").and_then(|v| v.as_bool()) == Some(true)
                || val.get("enabled").and_then(|v| v.as_bool()) == Some(false)
            {
                return false;
            }
            break;
        }
    }
    true
}

pub(super) struct SkillScanResult {
    pub(super) skills: Vec<SkillItem>,
    pub(super) disabled_plugins: Vec<String>,
    pub(super) skipped_manual: usize,
    pub(super) skipped_excluded: usize,
}

fn load_skills_json_excludes(home: &Path, ancestors: &[PathBuf]) -> Vec<String> {
    let mut paths = vec![home.join(".gemini/config/skills.json")];
    for a in ancestors {
        paths.push(a.join(".agents/skills.json"));
    }
    let mut patterns = Vec::new();
    for path in paths {
        let Ok(raw) = fs::read_to_string(path) else {
            continue;
        };
        let Ok(root) = JsonParser::parse(&raw) else {
            continue;
        };
        collect_exclude_strings(root.get("exclude"), &mut patterns);
        for key in ["entries", "inherits"] {
            if let Some(arr) = root.get(key).and_then(|v| v.as_array()) {
                for item in arr {
                    collect_exclude_strings(item.get("exclude"), &mut patterns);
                }
            }
        }
    }
    patterns
}

fn collect_exclude_strings(val: Option<&crate::json::JsonValue>, out: &mut Vec<String>) {
    if let Some(arr) = val.and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str()
                && !s.is_empty()
            {
                out.push(s.to_string());
            }
        }
    }
}

// ponytail: simple glob/regex-prefix matcher; swap in regex crate only if complex patterns appear
fn matches_pattern(name: &str, pat: &str) -> bool {
    if name == pat {
        return true;
    }
    if let Some(prefix) = pat.strip_suffix(".*").or_else(|| pat.strip_suffix('*')) {
        return name.starts_with(prefix);
    }
    if let Some(suffix) = pat.strip_prefix(".*").or_else(|| pat.strip_prefix('*')) {
        return name.ends_with(suffix);
    }
    false
}

/// A `SKILL.md`, before same-named ones are sorted out.
struct FoundSkill<'a> {
    agent: &'a str,
    readers: &'static [&'static str],
    source: &'a str,
    path: PathBuf,
    real_path: PathBuf,
    content: String,
    name: String,
    desc: String,
    model_invocable: bool,
    excluded: bool,
}

pub(super) fn scan_skills<F>(
    homes: &Homes,
    ancestors: &[PathBuf],
    want_agent: &F,
) -> SkillScanResult
where
    F: Fn(&str) -> bool,
{
    let home = &homes.user;
    // Cursor also loads the Claude and Codex skill folders
    let mut dirs: Vec<(&str, &'static [&'static str], String, PathBuf)> = [
        ("agents", AGENTS_SKILLS_READERS, "~/.agents"),
        ("codex", &["codex", "cursor"], "~/.codex"),
        ("agy", &["agy"], "~/.gemini/config"),
        ("agy", &["agy"], "~/.gemini"),
        ("claude", &["claude", "cursor"], "~/.claude"),
        ("cursor", &["cursor"], "~/.cursor"),
        ("copilot", &["copilot"], "~/.copilot"),
        ("pi", &["pi"], "~/.pi/agent"),
    ]
    .map(|(agent, readers, folder): (_, &[_], &str)| {
        let root = home.join(&folder[2..]).join("skills");
        let source = if folder == "~/.gemini" {
            "~/.gemini/skills"
        } else {
            folder
        };
        (agent, readers, source.to_string(), root)
    })
    .into();
    // Codex and Claude Code can be told to use another folder. Cursor still reads the usual one
    for (agent, folder) in [("codex", &homes.codex), ("claude", &homes.claude)] {
        let usual = home.join(format!(".{agent}"));
        if *folder == usual {
            continue;
        }
        if let Some(dir) = dirs.iter_mut().find(|(known, ..)| *known == agent) {
            (dir.0, dir.1) = ("cursor", &["cursor"]);
        }
        let readers: &[_] = if agent == "codex" {
            &["codex"]
        } else {
            &["claude"]
        };
        let source = folder.to_string_lossy().into_owned();
        dirs.push((agent, readers, source, folder.join("skills")));
    }
    let mut disabled_plugins = Vec::new();
    if want_agent("agy") {
        let overrides = load_agy_plugin_overrides(home);
        if let Ok(plugins) = fs::read_dir(home.join(".gemini/config/plugins")) {
            for p in plugins.flatten() {
                let path = p.path();
                if !path.is_dir() {
                    continue;
                }
                let dir_name = p.file_name().to_string_lossy().into_owned();
                if is_plugin_enabled(&path, &dir_name, &overrides) {
                    let source = format!("plugin:{dir_name}");
                    dirs.push(("agy", &["agy"], source, path.join("skills")));
                } else {
                    disabled_plugins.push(dir_name);
                }
            }
        }
    }
    for a in ancestors {
        // Copilot CLI prefers `.github/skills`
        for (folder, readers) in [
            (".github", &["copilot"][..]),
            (".agents", AGENTS_SKILLS_READERS),
        ] {
            let root = a.join(folder).join("skills");
            dirs.push(("repo", readers, format!("repo:{folder}"), root));
        }
    }
    let excludes = load_skills_json_excludes(home, ancestors);
    let mut found: Vec<FoundSkill> = Vec::new();
    // The file each agent takes a name from: the first in the order of its folders
    let mut names: BTreeMap<(&str, String), PathBuf> = BTreeMap::new();
    for (agent, readers, source, root) in &dirs {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path().join("SKILL.md");
            if !path.is_file() {
                continue;
            }
            let Some(content) = read_lossy(&path) else {
                continue;
            };
            let folder = entry.file_name().to_string_lossy().into_owned();
            let (name, desc, model_invocable) = parse_skill_frontmatter(&content, &folder);
            let excluded = excludes
                .iter()
                .any(|p| matches_pattern(&folder, p) || matches_pattern(&name, p));
            let real_path = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if model_invocable && !excluded {
                for &reader in *readers {
                    names
                        .entry((reader, name.to_lowercase()))
                        .or_insert_with(|| real_path.clone());
                }
            }
            found.push(FoundSkill {
                agent,
                readers,
                source,
                path,
                real_path,
                content,
                name,
                desc,
                model_invocable,
                excluded,
            });
        }
    }
    // As for rules: a skill in two folders keeps the one the requested agent knows
    found.sort_by_key(|skill| !in_view(want_agent, skill.agent, skill.readers));

    // Where each skill file is in `out`, or None for one that was skipped
    let mut seen_paths: BTreeMap<PathBuf, Option<usize>> = BTreeMap::new();
    let mut out: Vec<SkillItem> = Vec::new();
    let mut skipped_manual = 0usize;
    let mut skipped_excluded = 0usize;

    for skill in found {
        let name = skill.name.to_lowercase();
        let readers: Vec<&'static str> = skill
            .readers
            .iter()
            .copied()
            .filter(|&reader| names.get(&(reader, name.clone())) == Some(&skill.real_path))
            .collect();
        if let Some(&index) = seen_paths.get(&skill.real_path) {
            if let Some(index) = index {
                add_readers(&mut out[index].readers, &readers);
            }
            continue;
        }
        if !in_view(want_agent, skill.agent, skill.readers) {
            continue;
        }
        if !skill.model_invocable || skill.excluded {
            seen_paths.insert(skill.real_path, None);
            if skill.model_invocable {
                skipped_excluded += 1;
            } else {
                skipped_manual += 1;
            }
            continue;
        }
        // The agents asked for that read this folder have the name from an earlier one
        let reads = |agents: &[&str]| agents.iter().any(|agent| want_agent(agent));
        if readers.is_empty() || (reads(skill.readers) && !reads(&readers)) {
            continue;
        }
        let meta_bytes = skill.name.len() + skill.desc.len() + 3;
        seen_paths.insert(skill.real_path, Some(out.len()));
        out.push(SkillItem {
            agent: skill.agent.to_string(),
            readers,
            source: skill.source.to_string(),
            name: skill.name,
            bytes: meta_bytes,
            tokens: telemetry::estimate_tokens_for_lang(meta_bytes, "markdown"),
            path: skill.path.to_string_lossy().into_owned(),
            body_tokens: telemetry::estimate_tokens_for_lang(
                skill_parts(&skill.content)
                    .map_or(skill.content.as_str(), |(_, body)| body)
                    .trim()
                    .len(),
                "markdown",
            ),
        });
    }

    out.sort_by_key(|s| std::cmp::Reverse(s.tokens));
    disabled_plugins.sort();
    disabled_plugins.dedup();
    SkillScanResult {
        skills: out,
        disabled_plugins,
        skipped_manual,
        skipped_excluded,
    }
}

pub(super) fn skill_parts(content: &str) -> Option<(&str, &str)> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let rest = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            return Some((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

/// The value of a top-level key as YAML reads it, in the forms that skills and rules use.
fn frontmatter_value(content: &str, key: &str) -> Option<String> {
    let (frontmatter, _) = skill_parts(content)?;
    let mut lines = frontmatter.lines();
    // An indented key belongs to the one above it
    let first = lines.find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))?;
    let first = first.trim();
    // Indented lines go on with the value
    let more: Vec<&str> = lines
        .take_while(|line| line.starts_with([' ', '\t']) || line.trim().is_empty())
        .collect();
    let header = without_comment(first);
    if let Some(options) = header.strip_prefix(['>', '|'])
        && options.chars().all(|c| matches!(c, '+' | '-' | '0'..='9'))
    {
        return Some(if header.starts_with('>') {
            folded(more.into_iter())
        } else {
            let lines: Vec<&str> = more.iter().map(|line| line.trim()).collect();
            lines.join("\n").trim().to_string()
        });
    }
    let text = folded(std::iter::once(first).chain(more.iter().copied()));
    if text.starts_with('"')
        && let Some((value, _)) = JsonParser::parse_string_at(&text, 0)
    {
        return Some(value);
    }
    if let Some(quoted) = text.strip_prefix('\'') {
        // A quote inside is written twice
        let parts = quoted.replace("''", "\0");
        let value = parts.split('\'').next().unwrap_or(&parts);
        return Some(value.replace('\0', "'"));
    }
    let plain = folded(std::iter::once(first).chain(more).map(without_comment));
    // Quotes are left only around text with an escape that is not read here
    Some(plain.trim_matches('"').to_string())
}

/// A plain value up to a comment, which has a blank before it.
fn without_comment(line: &str) -> &str {
    let mut before = ' ';
    let comment = line.char_indices().find(|&(_, c)| {
        let opens = c == '#' && before.is_whitespace();
        before = c;
        opens
    });
    comment.map_or(line, |(at, _)| &line[..at]).trim()
}

/// Lines as one: a line end is a blank, and an empty line is a line end.
fn folded<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    let mut text = String::new();
    let mut empty = 0;
    for line in lines.map(str::trim) {
        if line.is_empty() {
            empty += 1;
            continue;
        }
        if !text.is_empty() {
            match empty {
                0 => text.push(' '),
                _ => text.extend(std::iter::repeat_n('\n', empty)),
            }
        }
        text.push_str(line);
        empty = 0;
    }
    text
}

/// A skill's name and description, and whether the agent can load it unasked.
pub(super) fn parse_skill_frontmatter(
    content: &str,
    fallback_name: &str,
) -> (String, String, bool) {
    let value = |key: &str| frontmatter_value(content, key);
    let is = |key: &str, flag: &str| value(key).is_some_and(|v| v.eq_ignore_ascii_case(flag));
    let name = value("name").filter(|name| !name.is_empty());
    let user_only = is("disable-model-invocation", "true")
        || is("disable_model_invocation", "true")
        || is("model_invocation", "false");
    (
        name.unwrap_or_else(|| fallback_name.to_string()),
        value("description").unwrap_or_default(),
        !user_only,
    )
}
