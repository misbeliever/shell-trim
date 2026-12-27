use std::collections::HashSet;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::cli::InstallOptions;
use crate::config::Config;
use crate::output::Progress;
use crate::style::Theme;
use crate::telemetry::estimate_tokens_for_lang;

/// Progress lines are best effort: a closed stdout disables them without
/// aborting the filesystem work.
macro_rules! progressln {
    ($progress:expr, $($arg:tt)*) => {
        $progress.line(format_args!($($arg)*))
    };
}

mod hook_settings;

pub(crate) use hook_settings::claude_hook_configured;
use hook_settings::{
    prepare_agy_hook_install, prepare_agy_hook_removal, prepare_claude_hook_settings,
};

const MARKER_START: &str = "<!-- trm:start -->";
const MARKER_END: &str = "<!-- trm:end -->";
const RULE_MARKERS: (&str, &str) = (MARKER_START, MARKER_END);
const MAP_MARKERS: (&str, &str) = ("<!-- trm-map:start -->", "<!-- trm-map:end -->");
const MAP_NOTE: &str = "<!-- trm-map:start -->
At the start of a session, run `trm map` from the repository root before reading or searching files. Skip this if `trm` is not installed.
<!-- trm-map:end -->";
pub(crate) const MAP_NEW_SESSION: &str =
    "Start a new agent session: running ones have not read the note.";
const MAP_NOTE_FILES: [&str; 2] = ["CLAUDE.md", "AGENTS.md"];
const CURSOR_FRONT_MATTER: &str = "---\ndescription: Always use trm for shell file reads, searches, git, and builds\nalwaysApply: true\n---";

const CORE_RULE_LINES: &str = "\
## Shell Trimming (`trm`) — MANDATORY
Always prefix these shell commands with `trm`: `grep`, `ls`, `find`, `git status`, `git diff`, `git log`, `swift`, `swiftc`, and `cargo`. Run `trm cargo test` and `trm swift test` directly.
- Read a range with `trm read <file> -r A-B` (exact lines, so no `--raw` or `sed -n`) or a symbol with `trm read <file> -s <symbol>`.
- Use `--all` for more results or `--raw` for exact output. Do not wrap piped commands (`| tail`, `| head`, `| grep`, `| cut`): run them natively or pass `--raw` after the subcommand (`trm git --raw log`).";

const CLAUDE_HOOK_SCRIPT: &str = r#"#!/usr/bin/env bash
# Optional Claude Code PreToolUse hook installed by `trm install --hook`.
exec trm hook claude
"#;

pub(crate) const RIPGREP_HINT: &str = "Optional: install ripgrep for smaller multi-file search results with 'trm rg', then rerun 'trm install'.";

pub(crate) fn ripgrep_available() -> bool {
    on_path("rg")
}

/// Every executable file of this name on `PATH`, in lookup order; entries reaching the
/// same file (a symlinked directory, a repeated entry) count once. Nothing is run.
pub(crate) fn path_copies(bin: &str) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    env::var_os("PATH")
        .map(|path| env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .map(|dir| dir.join(bin))
        .filter(|file| crate::sys::is_executable_file(file))
        .filter(|file| seen.insert(fs::canonicalize(file).unwrap_or_else(|_| file.clone())))
        .collect()
}

/// Whether `PATH` holds an executable file of this name, without running `which`.
pub(crate) fn on_path(bin: &str) -> bool {
    env::var_os("PATH").is_some_and(|path| {
        env::split_paths(&path).any(|dir| crate::sys::is_executable_file(&dir.join(bin)))
    })
}

fn rule_block_for(agent: &str) -> String {
    let short = match agent {
        "codex" => Some((
            "Use `trm read FILE -r A-B` (exact lines, so no `--raw` or `sed -n`) or `-s SYMBOL`. Run exact pipelines natively.",
            "Trim first. Use `--all` or `--raw` only to recover missing output.",
        )),
        // Claude piped `trm` into `head` when told only to run pipelines natively
        "claude" => Some((
            "Use `trm read FILE -r A-B` (exact lines, so no `--raw` or `sed -n`) or `-s SYMBOL`, and `trm read FILE` for code files over 260 lines. Use native `Read` for images and PDFs.",
            "Never pipe `trm` output (`| head`, `| tail`, `| grep`): run piped commands natively. Use `--all` or `--raw` only to recover missing output.",
        )),
        "agy" => Some((
            "Use `trm read FILE -r A-B` (exact lines, so no `--raw` or `sed -n`) or `-s SYMBOL`, and `trm read FILE` for code files over 260 lines. Use native `read_file` for images, PDFs, and ranges over 200 lines (shell output is cut at 10 KB).",
            "Never pipe `trm` output (`| head`, `| tail`, `| grep`): run piped commands natively. Use `--all` or `--raw` only to recover missing output.",
        )),
        _ => None,
    };
    if let Some((read, output)) = short {
        let rg = if ripgrep_available() { " rg," } else { "" };
        // Claude Code's shell has its own `grep` and `find`, which `trm` cannot run
        let (grep, find) = if agent == "claude" {
            ("", "")
        } else {
            (" grep,", " find,")
        };
        return format!(
            "{MARKER_START}
## trm — MANDATORY
Prefix{grep}{rg} ls,{find} git status/diff/log, swift, swiftc, cargo with `trm`. Run `trm cargo test` and `trm swift test` directly.
{read}
{output}
{MARKER_END}"
        );
    }
    let core = if ripgrep_available() {
        std::borrow::Cow::Owned(CORE_RULE_LINES.replacen("`grep`,", "`grep`, `rg`,", 1))
    } else {
        std::borrow::Cow::Borrowed(CORE_RULE_LINES)
    };
    let extra = match agent {
        "copilot" => {
            Some("- For code files over 260 lines, prefer `trm read <file>` over full-file `view`.")
        }
        "pi" => {
            Some("- For code files over 260 lines, prefer `trm read <file>` over full-file `read`.")
        }
        "cursor" => {
            Some("- For code files over 260 lines, prefer `trm read <file>` in the terminal.")
        }
        _ => None,
    };
    match extra {
        Some(line) => format!("{MARKER_START}\n{core}\n{line}\n{MARKER_END}"),
        None => format!("{MARKER_START}\n{core}\n{MARKER_END}"),
    }
}

/// What a rule file holds, by the same test the installer applies before it edits one.
pub(crate) enum RuleBlock {
    Missing,
    Current,
    /// Written by another version of the rules
    Stale,
    /// Markers `trm install` refuses to touch
    Damaged,
}

pub(crate) fn rule_block_state(agent: &str, content: &str) -> RuleBlock {
    match find_rule_block(content, Path::new("")) {
        Ok(None) => RuleBlock::Missing,
        Ok(Some((start, end))) if content[start..end] == rule_block_for(agent) => {
            RuleBlock::Current
        }
        Ok(Some(_)) => RuleBlock::Stale,
        Err(_) => RuleBlock::Damaged,
    }
}

/// Estimated tokens the installed block adds to the agent's context.
pub(crate) fn installed_rule_tokens(content: &str) -> Option<usize> {
    let (start, end) = find_rule_block(content, Path::new("")).ok()??;
    Some(estimate_tokens_for_lang(end - start, "markdown"))
}

fn want(only: &Option<String>, target: &str) -> bool {
    only.as_ref().is_none_or(|o| o == target)
}

pub fn run_install(opts: &InstallOptions) -> Result<(), String> {
    if !opts.dry_run && io::stdout().is_terminal() && env::var_os("NO_COLOR").is_none() {
        play_install_banner();
    }

    let home = Config::home_dir();
    let claude_hook_update = if opts.hook && want(&opts.only, "claude") {
        let claude_dir = home.join(".claude");
        Some(prepare_claude_hook_settings(
            &claude_dir.join("settings.json"),
            &claude_dir.join("hooks/trm-rewrite.sh"),
            false,
        )?)
    } else {
        None
    };
    let gemini_dir = home.join(".gemini");
    let agy_hooks_path = gemini_dir.join("config/hooks.json");
    let agy_hook_update = if opts.hook
        && want(&opts.only, "agy")
        && (gemini_dir.exists() || opts.only.as_deref() == Some("agy"))
    {
        Some(prepare_agy_hook_install(&agy_hooks_path)?)
    } else {
        None
    };
    let mut progress = Progress::new();
    let mut actions = 0usize;

    // 1. Codex: ~/.codex/AGENTS.md
    if want(&opts.only, "codex") {
        let codex_dir = home.join(".codex");
        if codex_dir.exists() || opts.only.as_deref() == Some("codex") {
            let target = codex_dir.join("AGENTS.md");
            let status = upsert_rule_block(&target, &rule_block_for("codex"), opts.dry_run)?;
            progressln!(
                progress,
                "  [codex]       {status:<9} {}",
                display_path(&target, &home)
            );
            actions += 1;
        }
    }

    // 2. Agy (Antigravity CLI): ~/.gemini/config/GEMINI.md
    if want(&opts.only, "agy") {
        let gemini_dir = home.join(".gemini");
        if gemini_dir.exists() || opts.only.as_deref() == Some("agy") {
            let target = gemini_dir.join("config").join("GEMINI.md");
            let status = upsert_rule_block(&target, &rule_block_for("agy"), opts.dry_run)?;
            progressln!(
                progress,
                "  [agy]         {status:<9} {}",
                display_path(&target, &home)
            );
            actions += 1;
        }
    }

    // 3. Claude Code: ~/.claude/CLAUDE.md
    if want(&opts.only, "claude") {
        let claude_dir = home.join(".claude");
        if claude_dir.exists() || opts.only.as_deref() == Some("claude") {
            let target = claude_dir.join("CLAUDE.md");
            let status = upsert_rule_block(&target, &rule_block_for("claude"), opts.dry_run)?;
            progressln!(
                progress,
                "  [claude]      {status:<9} {}",
                display_path(&target, &home)
            );
            actions += 1;
        }
    }

    // 4. GitHub Copilot CLI: ~/.copilot/copilot-instructions.md
    if want(&opts.only, "copilot") {
        let copilot_dir = home.join(".copilot");
        if copilot_dir.exists() || opts.only.as_deref() == Some("copilot") {
            let target = copilot_dir.join("copilot-instructions.md");
            let status = upsert_rule_block(&target, &rule_block_for("copilot"), opts.dry_run)?;
            progressln!(
                progress,
                "  [copilot]     {status:<9} {}",
                display_path(&target, &home)
            );
            actions += 1;
        }
    }

    // 5. Pi coding agent: ~/.pi/agent/AGENTS.md
    if want(&opts.only, "pi") {
        let pi_dir = home.join(".pi");
        if pi_dir.exists() || opts.only.as_deref() == Some("pi") {
            let target = pi_dir.join("agent").join("AGENTS.md");
            let status = upsert_rule_block(&target, &rule_block_for("pi"), opts.dry_run)?;
            progressln!(
                progress,
                "  [pi]          {status:<9} {}",
                display_path(&target, &home)
            );
            actions += 1;
        }
    }

    // 6. Cursor: ~/.cursor/rules/trm.mdc
    if want(&opts.only, "cursor") {
        let cursor_dir = home.join(".cursor");
        if cursor_dir.exists() || opts.only.as_deref() == Some("cursor") {
            let target = cursor_dir.join("rules").join("trm.mdc");
            let block = rule_block_for("cursor");
            let block = if target.exists() {
                block
            } else {
                format!("{CURSOR_FRONT_MATTER}\n\n{block}")
            };
            let status = upsert_rule_block(&target, &block, opts.dry_run)?;
            progressln!(
                progress,
                "  [cursor]      {status:<9} {}",
                display_path(&target, &home)
            );
            progressln!(
                progress,
                "    note: Cursor desktop IDE may also need rule pasted into Settings -> Rules -> User Rules."
            );
            actions += 1;
        }
    }

    // Optional Claude Code PreToolUse rewrite helper script
    if opts.hook && want(&opts.only, "claude") {
        let claude_dir = home.join(".claude");
        if claude_dir.exists() || opts.only.as_deref() == Some("claude") {
            let hook_path = claude_dir.join("hooks").join("trm-rewrite.sh");
            let status = if opts.dry_run {
                "would install"
            } else {
                if let Some(parent) = hook_path.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
                }
                atomic_write_mode(&hook_path, CLAUDE_HOOK_SCRIPT.as_bytes(), 0o755)
                    .map_err(|e| format!("cannot write {}: {e}", hook_path.display()))?;
                "installed"
            };
            if !opts.dry_run {
                let settings_path = claude_dir.join("settings.json");
                let update = claude_hook_update
                    .as_ref()
                    .expect("preflighted Claude hook");
                update.write(&settings_path)?;
            }
            progressln!(
                progress,
                "  [claude-hook] {status:<9} {}",
                display_path(&hook_path, &home)
            );
            progressln!(
                progress,
                "  [claude-settings] {:<9} {}",
                claude_hook_update
                    .as_ref()
                    .map(|update| if opts.dry_run && update.status != "unchanged" {
                        "would configure"
                    } else {
                        update.status
                    })
                    .unwrap_or("unchanged"),
                display_path(&claude_dir.join("settings.json"), &home)
            );
            actions += 1;
        }
    }

    // Optional Agy PreToolUse hook in ~/.gemini/config/hooks.json
    if let Some(update) = agy_hook_update {
        let status = update.apply(&agy_hooks_path, opts.dry_run)?;
        progressln!(
            progress,
            "  [agy-hook]    {status:<9} {}",
            display_path(&agy_hooks_path, &home)
        );
        actions += 1;
    }

    if actions == 0 {
        progressln!(
            progress,
            "No supported agent directories detected (~/.codex, ~/.gemini, ~/.claude, ~/.copilot, ~/.pi, ~/.cursor)."
        );
        progressln!(
            progress,
            "Use --only codex|agy|claude|copilot|pi|cursor to install explicitly."
        );
    } else if opts.dry_run {
        progressln!(progress, "\n(dry-run: no files were modified)");
    } else {
        progressln!(
            progress,
            "\ntrm rules installed. Run 'trm uninstall' anytime to cleanly remove them."
        );
        if !ripgrep_available() {
            progressln!(progress, "{RIPGREP_HINT}");
        }
    }

    Ok(())
}

/// Fast (~350ms) TTY-only ASCII trim-sweep animation for interactive `trm install`.
fn play_install_banner() {
    const LOGO: [&str; 5] = [
        "  _                  ",
        " | |_ _ __ _ __ ___  ",
        " | __| '__| '_ ` _ \\ ",
        " | |_| |  | | | | | |",
        "  \\__|_|  |_| |_| |_|",
    ];
    const TAGLINE: &str = "  cut shell noise. keep the signal.";
    let theme = Theme::detect();
    let width = LOGO[0].len();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    // Hide cursor during sweep; restore before returning
    let _ = write!(out, "\x1b[?25l");
    let steps = 11usize;
    for step in 0..=steps {
        let reveal = (step * width) / steps;
        if step > 0 {
            let _ = write!(out, "\x1b[{}A", LOGO.len());
        }
        for (row_idx, line) in LOGO.iter().enumerate() {
            let clean = &line[..reveal];
            let noise_len = width.saturating_sub(reveal);
            let noise: String = (0..noise_len)
                .map(|j| match (j + step + row_idx) % 4 {
                    0 => '░',
                    1 => '▒',
                    2 => '·',
                    _ => ' ',
                })
                .collect();
            let suffix = if step == steps && row_idx == LOGO.len() - 1 {
                theme.dim(TAGLINE)
            } else {
                String::new()
            };
            let _ = writeln!(
                out,
                "{}{}{}\x1b[K",
                theme.brand(clean),
                theme.dim(&noise),
                suffix
            );
        }
        let _ = out.flush();
        if step < steps {
            thread::sleep(Duration::from_millis(32));
        }
    }
    let _ = writeln!(out, "\x1b[?25h");
    let _ = out.flush();
}

pub fn run_uninstall(opts: &InstallOptions) -> Result<(), String> {
    let home = Config::home_dir();
    let claude_hook_update = if want(&opts.only, "claude") {
        let claude_dir = home.join(".claude");
        Some(prepare_claude_hook_settings(
            &claude_dir.join("settings.json"),
            &claude_dir.join("hooks/trm-rewrite.sh"),
            true,
        )?)
    } else {
        None
    };
    let agy_hooks_path = home.join(".gemini/config/hooks.json");
    let agy_hook_update = if want(&opts.only, "agy") && agy_hooks_path.exists() {
        Some(prepare_agy_hook_removal(&agy_hooks_path)?)
    } else {
        None
    };
    let mut progress = Progress::new();

    if want(&opts.only, "codex") {
        let target = home.join(".codex").join("AGENTS.md");
        if target.exists() {
            let status = remove_rule_block(&target, opts.dry_run, None)?;
            progressln!(
                progress,
                "  [codex]       {status:<9} {}",
                display_path(&target, &home)
            );
        }
    }

    if want(&opts.only, "agy") {
        let target = home.join(".gemini").join("config").join("GEMINI.md");
        if target.exists() {
            let status = remove_rule_block(&target, opts.dry_run, None)?;
            progressln!(
                progress,
                "  [agy]         {status:<9} {}",
                display_path(&target, &home)
            );
        }
    }

    if want(&opts.only, "claude") {
        let target = home.join(".claude").join("CLAUDE.md");
        if target.exists() {
            let status = remove_rule_block(&target, opts.dry_run, None)?;
            progressln!(
                progress,
                "  [claude]      {status:<9} {}",
                display_path(&target, &home)
            );
        }
    }

    if want(&opts.only, "copilot") {
        let target = home.join(".copilot").join("copilot-instructions.md");
        if target.exists() {
            let status = remove_rule_block(&target, opts.dry_run, None)?;
            progressln!(
                progress,
                "  [copilot]     {status:<9} {}",
                display_path(&target, &home)
            );
        }
    }

    if want(&opts.only, "pi") {
        let target = home.join(".pi").join("agent").join("AGENTS.md");
        if target.exists() {
            let status = remove_rule_block(&target, opts.dry_run, None)?;
            progressln!(
                progress,
                "  [pi]          {status:<9} {}",
                display_path(&target, &home)
            );
        }
    }

    if want(&opts.only, "cursor") {
        let target = home.join(".cursor").join("rules").join("trm.mdc");
        if target.exists() {
            let status = remove_rule_block(&target, opts.dry_run, Some(CURSOR_FRONT_MATTER))?;
            progressln!(
                progress,
                "  [cursor]      {status:<9} {}",
                display_path(&target, &home)
            );
        }
    }

    if want(&opts.only, "claude") {
        let hook_path = home.join(".claude").join("hooks").join("trm-rewrite.sh");
        let settings_path = home.join(".claude").join("settings.json");
        let update = claude_hook_update
            .as_ref()
            .expect("preflighted Claude hook");
        if !opts.dry_run {
            update.write(&settings_path)?;
        }
        if update.content.is_some() {
            progressln!(
                progress,
                "  [claude-settings] {:<9} {}",
                if opts.dry_run {
                    "would remove"
                } else {
                    update.status
                },
                display_path(&settings_path, &home)
            );
        }
        if hook_path.exists() {
            if !opts.dry_run {
                fs::remove_file(&hook_path)
                    .map_err(|e| format!("cannot remove {}: {e}", hook_path.display()))?;
            }
            progressln!(
                progress,
                "  [claude-hook] {:<9} {}",
                "removed",
                display_path(&hook_path, &home)
            );
        }
    }

    if let Some(update) = agy_hook_update {
        let status = update.apply(&agy_hooks_path, opts.dry_run)?;
        if status != "unchanged" {
            progressln!(
                progress,
                "  [agy-hook]    {status:<9} {}",
                display_path(&agy_hooks_path, &home)
            );
        }
    }

    if opts.dry_run {
        progressln!(progress, "\n(dry-run: no files were modified)");
    } else {
        progressln!(progress, "\ntrm rules removed.");
    }

    Ok(())
}

/// Where trm's block starts and ends, or `None` without any marker. Anything but
/// one start followed by one end, each alone on its line and outside code blocks, is
/// refused: guessing could delete the user's text.
fn find_rule_block(content: &str, path: &Path) -> Result<Option<(usize, usize)>, String> {
    find_block(content, path, RULE_MARKERS)
}

fn find_block(
    content: &str,
    path: &Path,
    (marker_start, marker_end): (&str, &str),
) -> Result<Option<(usize, usize)>, String> {
    let starts: Vec<usize> = content.match_indices(marker_start).map(|m| m.0).collect();
    let ends: Vec<usize> = content.match_indices(marker_end).map(|m| m.0).collect();
    // Column 0 only: an indented marker is an example in a code block or list
    let alone = |&at: &usize| {
        let line = content[at..].split('\n').next().unwrap_or("").trim_end();
        (at == 0 || content[..at].ends_with('\n')) && (line == marker_start || line == marker_end)
    };
    let inline = !starts.iter().chain(&ends).all(alone);
    match (&starts[..], &ends[..]) {
        ([], []) => Ok(None),
        _ if starts
            .iter()
            .chain(&ends)
            .any(|&at| inside_code_fence(&content[..at])) =>
        {
            Err(format!(
                "{} has a trm marker inside a ``` or ~~~ code block; file left unchanged. \
                 Close the block, or reword the example, then retry",
                path.display()
            ))
        }
        _ if inline => Err(format!(
            "{} mentions a trm marker inside other text; file left unchanged. \
             Put each marker of the real block on its own line and remove or reword other mentions, then retry",
            path.display()
        )),
        (&[s], &[e]) if s < e => Ok(Some((s, e + marker_end.len()))),
        _ => Err(format!(
            "{} has damaged trm markers ({} '{marker_start}', {} '{marker_end}'); file left unchanged. \
             Keep exactly one of each, start before end, or remove them all, then retry",
            path.display(),
            starts.len(),
            ends.len()
        )),
    }
}

/// Whether the end of `before` is inside an open Markdown code fence.
fn inside_code_fence(before: &str) -> bool {
    let mut open: Option<(char, usize)> = None;
    for line in before.lines() {
        // Four or more spaces (or a tab) make it code text, not a delimiter
        let body = line.trim_start_matches(' ');
        if line.len() - body.len() > 3 {
            continue;
        }
        let line = body.trim_end();
        let Some(mark) = line.chars().next().filter(|c| matches!(c, '`' | '~')) else {
            continue;
        };
        let rest = line.trim_start_matches(mark);
        let length = line.len() - rest.len();
        if length < 3 {
            continue;
        }
        match open {
            // Backticks after the opening run make it inline code, not a fence
            None if mark == '~' || !rest.contains('`') => open = Some((mark, length)),
            Some((m, n)) if m == mark && length >= n && rest.is_empty() => open = None,
            _ => {}
        }
    }
    open.is_some()
}

/// Save the original bytes beside `target` in a new owner-only file, so an edit based
/// on a misread block can be undone. Never overwrites an earlier backup.
fn back_up(target: &Path, original: &[u8]) -> Result<(), String> {
    let failed = |e: io::Error| {
        format!(
            "cannot back up {}: {e}; file left unchanged",
            target.display()
        )
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut attempt = 0u32;
    let (path, mut file) = loop {
        let mut name = target.as_os_str().to_owned();
        name.push(format!(".trm-backup-{stamp}-{attempt}"));
        let path = PathBuf::from(name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => break (path, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => attempt += 1,
            Err(e) => return Err(failed(e)),
        }
    };
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if let Err(e) = file
        .write_all(original)
        .and_then(|()| file.sync_all())
        .and_then(|()| File::open(parent)?.sync_all())
    {
        let _ = fs::remove_file(&path);
        return Err(failed(e));
    }
    Progress::new().line(format_args!("    backup: {}", path.display()));
    Ok(())
}

fn upsert_rule_block(path: &Path, block: &str, dry_run: bool) -> Result<&'static str, String> {
    // Resolve symlinks once: the read, backup and write must use the same file
    let target = resolve_write_path(path, 0)
        .map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
    let original = if target.exists() {
        Some(
            fs::read_to_string(&target)
                .map_err(|e| format!("cannot read {}: {e}", path.display()))?,
        )
    } else {
        None
    };
    let existing = original.as_deref().unwrap_or_default();

    let markers = (
        block
            .lines()
            .find(|line| line.starts_with("<!--"))
            .unwrap_or(MARKER_START),
        block.lines().last().unwrap_or(MARKER_END),
    );
    let (new_content, status) = match find_block(existing, path, markers)? {
        Some((s, end)) => {
            let updated = format!("{}{}{}", &existing[..s], block, &existing[end..]);
            if updated == existing {
                return Ok("unchanged");
            }
            (updated, "updated")
        }
        None if inside_code_fence(existing) => {
            return Err(format!(
                "{} ends inside an unclosed ``` or ~~~ code block; file left unchanged. \
                 Close the block, then retry",
                path.display()
            ));
        }
        None => (append_block(existing, block), "installed"),
    };

    if dry_run {
        return Ok(status);
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    if status == "updated" {
        back_up(&target, existing.as_bytes())?;
    }
    write_unless_changed(&target, original.as_deref(), new_content.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(status)
}

fn append_block(existing: &str, block: &str) -> String {
    let trimmed = existing.trim_end();
    if trimmed.is_empty() {
        format!("{block}\n")
    } else {
        format!("{trimmed}\n\n{block}\n")
    }
}

fn remove_rule_block(
    path: &Path,
    dry_run: bool,
    generated_header: Option<&str>,
) -> Result<&'static str, String> {
    remove_block(path, dry_run, generated_header, RULE_MARKERS)
}

fn remove_block(
    path: &Path,
    dry_run: bool,
    generated_header: Option<&str>,
    markers: (&str, &str),
) -> Result<&'static str, String> {
    let target = resolve_write_path(path, 0)
        .map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
    let existing =
        fs::read_to_string(&target).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let Some((s, end)) = find_block(&existing, path, markers)? else {
        return Ok("absent");
    };

    let before = existing[..s].trim_end();
    let before = generated_header
        .and_then(|header| before.strip_suffix(header))
        .map(str::trim_end)
        .unwrap_or(before);
    let after = existing[end..].trim_start();
    let cleaned = match (before.is_empty(), after.is_empty()) {
        (true, true) => String::new(),
        (true, false) => format!("{after}\n"),
        (false, true) => format!("{before}\n"),
        (false, false) => format!("{before}\n\n{after}\n"),
    };

    if dry_run {
        return Ok("removed");
    }

    // A file holding only the map note has nothing of the user's to save
    if !(cleaned.is_empty() && markers == MAP_MARKERS) {
        back_up(&target, existing.as_bytes())?;
    }

    if cleaned.is_empty() {
        let is_symlink = fs::symlink_metadata(path)
            .map_err(|e| format!("cannot inspect {}: {e}", path.display()))?
            .file_type()
            .is_symlink();
        if is_symlink {
            write_unless_changed(&target, Some(&existing), b"")
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        } else {
            // A concurrent edit can still land between this check and deletion
            check_unchanged(path, Some(&existing))
                .and_then(|()| fs::remove_file(path))
                .map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
        }
    } else {
        write_unless_changed(&target, Some(&existing), cleaned.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    Ok("removed")
}

pub(crate) fn has_map_note(root: &Path) -> bool {
    MAP_NOTE_FILES.iter().any(|name| {
        fs::read_to_string(root.join(name)).is_ok_and(|text| text.contains(MAP_MARKERS.0))
    })
}

/// Adds or removes the note that makes a checkout's agents run `trm map`.
/// Returns what happened to each file.
pub(crate) fn set_map_note(root: &Path, enable: bool) -> Result<Vec<String>, String> {
    // A link out of the checkout may lead to the user's global rules
    let usable = |path: &Path| {
        !path.is_symlink()
            || fs::canonicalize(path)
                .and_then(|target| Ok(target.starts_with(fs::canonicalize(root)?)))
                .unwrap_or(false)
    };
    let apply = |name: &str, dry_run: bool| {
        let path = root.join(name);
        if !usable(&path) {
            Ok("left unchanged, it links outside this checkout or nowhere")
        } else if enable {
            upsert_rule_block(&path, MAP_NOTE, dry_run)
        } else if fs::read(&path).is_ok_and(|bytes| {
            // A file without the note must never keep map from being turned off
            String::from_utf8_lossy(&bytes).contains(MAP_MARKERS.0)
        }) {
            remove_block(&path, dry_run, None, MAP_MARKERS)
        } else {
            Ok("absent")
        }
    };
    if enable && !MAP_NOTE_FILES.iter().any(|name| usable(&root.join(name))) {
        return Err(format!(
            "{} link outside this checkout or nowhere; map left unchanged",
            MAP_NOTE_FILES.join(" and ")
        ));
    }
    // Check every file before writing any
    for name in MAP_NOTE_FILES {
        apply(name, true)?;
    }
    MAP_NOTE_FILES
        .iter()
        .map(|name| Ok(format!("{name}: {}", apply(name, false)?)))
        .collect()
}

fn display_path(path: &Path, home: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(home) {
        format!("~/{}", rel.display())
    } else {
        path.display().to_string()
    }
}

pub(crate) fn atomic_write_mode(path: &Path, contents: &[u8], mode: u32) -> io::Result<()> {
    atomic_write_with_mode(
        path,
        contents,
        Some(mode),
        |file, bytes| file.write_all(bytes),
        |_| Ok(()),
    )
}

/// Write `contents` unless `path` no longer holds `original`, the text read before
/// (`None`: no file then), so an edit made meanwhile is kept and the command asks to retry.
fn write_unless_changed(path: &Path, original: Option<&str>, contents: &[u8]) -> io::Result<()> {
    atomic_write_with_mode(
        path,
        contents,
        None,
        |file, bytes| file.write_all(bytes),
        |destination| {
            check_unchanged(path, original)?;
            if resolve_write_path(path, 0)? != destination {
                return Err(changed_since_read());
            }
            Ok(())
        },
    )
}

fn changed_since_read() -> io::Error {
    io::Error::other("file changed since preflight; retry the command")
}

fn check_unchanged(path: &Path, original: Option<&str>) -> io::Result<()> {
    if let Some(original) = original {
        match fs::read(path) {
            Ok(current) if current == original.as_bytes() => Ok(()),
            Ok(_) => Err(changed_since_read()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(changed_since_read()),
            Err(error) => Err(error),
        }
    } else {
        match fs::symlink_metadata(path) {
            Ok(_) => Err(changed_since_read()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

pub(crate) fn atomic_write_with_mode(
    path: &Path,
    contents: &[u8],
    requested_mode: Option<u32>,
    write_contents: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
    before_rename: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let destination = resolve_write_path(path, 0)?;
    // A bare file name has an empty parent, which cannot be opened
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let existing_permissions = match fs::metadata(&destination) {
        Ok(meta) => Some(meta.permissions()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if existing_permissions.is_some() {
        OpenOptions::new().write(true).open(&destination)?;
    }
    let existing_mode =
        requested_mode.or_else(|| existing_permissions.as_ref().map(permissions_mode));

    let (temp_path, mut temp_file) = create_temp_file(parent, existing_mode)?;
    let write_result = (|| {
        write_contents(&mut temp_file, contents)?;
        if let Some(mode) = requested_mode {
            set_file_mode(&temp_file, mode)?;
        } else if let Some(permissions) = existing_permissions {
            temp_file.set_permissions(permissions)?;
        }
        temp_file.sync_all()
    })();
    drop(temp_file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    if let Err(error) =
        before_rename(&destination).and_then(|()| fs::rename(&temp_path, &destination))
    {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    File::open(parent)?.sync_all()
}

#[cfg(unix)]
fn set_file_mode(file: &File, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_file_mode(_: &File, _: u32) -> io::Result<()> {
    Ok(())
}

pub(crate) fn resolve_write_path(path: &Path, depth: usize) -> io::Result<PathBuf> {
    if depth >= 40 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "too many symbolic links",
        ));
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let target = fs::read_link(path)?;
            let target = if target.is_absolute() {
                target
            } else {
                path.parent().unwrap_or_else(|| Path::new(".")).join(target)
            };
            resolve_write_path(&target, depth + 1)
        }
        Ok(_) => Ok(path.to_path_buf()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(path.to_path_buf()),
        Err(error) => Err(error),
    }
}

fn create_temp_file(parent: &Path, mode: Option<u32>) -> io::Result<(PathBuf, File)> {
    for attempt in 0..100 {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let path = parent.join(format!(
            ".trm-write-{}-{nonce}-{attempt}.tmp",
            std::process::id()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode.unwrap_or(0o666));
        }
        #[cfg(not(unix))]
        let _ = mode;
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create unique temporary file",
    ))
}

#[cfg(unix)]
fn permissions_mode(permissions: &fs::Permissions) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    permissions.mode() & 0o7777
}

#[cfg(not(unix))]
fn permissions_mode(_: &fs::Permissions) -> u32 {
    0o666
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("trm_install_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Every byte of a rule block is paid in each agent's context. Raise a cap only for a
    /// line that saves more than it costs
    #[test]
    fn rule_blocks_do_not_grow_unnoticed() {
        for (agent, cap) in [
            // Its shell drops the middle of longer output, which cost more in repeated reads
            ("agy", 575),
            ("claude", 504),
            ("codex", 370),
            ("copilot", 692),
            ("cursor", 686),
            ("pi", 692),
        ] {
            // The size without ripgrep, so the machine running the test does not matter
            let rg = if matches!(agent, "codex" | "claude" | "agy") {
                " rg,"
            } else {
                "`rg`, "
            };
            let size = rule_block_for(agent).replacen(rg, "", 1).len();
            assert!(size <= cap, "{agent}: {size} bytes, cap {cap}");
        }
    }

    #[test]
    fn guarded_writes_keep_an_edit_made_since_the_read() {
        let dir = test_dir("guarded_write");
        let path = dir.join("CLAUDE.md");
        fs::write(&path, "mine, edited meanwhile\n").unwrap();
        let err = write_unless_changed(&path, Some("mine\n"), b"ours").unwrap_err();
        assert!(err.to_string().contains("changed since preflight"), "{err}");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "mine, edited meanwhile\n"
        );
        // A file that appeared since it was found missing is kept too
        assert!(write_unless_changed(&path, None, b"ours").is_err());
        write_unless_changed(&path, Some("mine, edited meanwhile\n"), b"ours").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "ours");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn prepared_claude_settings_preserve_a_newer_settings_file() {
        let dir = test_dir("claude_settings_snapshot");
        let path = dir.join("settings.json");
        let script = dir.join("trm-rewrite.sh");
        let newer = br#"{"model":"opus"}"#;
        for original in [None, Some(r#"{"theme":"dark"}"#)] {
            let _ = fs::remove_file(&path);
            if let Some(original) = original {
                fs::write(&path, original).unwrap();
            }
            let update = prepare_claude_hook_settings(&path, &script, false).unwrap();
            assert!(update.content.is_some());
            fs::write(&path, newer).unwrap();
            let err = update.write(&path).unwrap_err();
            assert!(err.contains("changed since preflight"), "{err}");
            assert_eq!(fs::read(&path).unwrap(), newer);
        }
        // Unchanged since preflight: written
        let update = prepare_claude_hook_settings(&path, &script, false).unwrap();
        update.write(&path).unwrap();
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("trm-rewrite.sh")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn prepared_antigravity_updates_preserve_a_newer_hook_file() {
        let dir = test_dir("agy_hook_snapshot");
        let path = dir.join("hooks.json");
        let newer = br#"{"trm-rewrite":{},"new-user-hook":{}}"#;

        let create = prepare_agy_hook_install(&path).unwrap();
        fs::write(&path, newer).unwrap();
        let err = create.apply(&path, false).unwrap_err();
        assert!(err.contains("changed since preflight"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), newer);

        for (original, prepare) in [
            ("{}", prepare_agy_hook_install as fn(&Path) -> _),
            (
                r#"{"trm-rewrite":{},"old-user-hook":{}}"#,
                prepare_agy_hook_removal,
            ),
            (r#"{"trm-rewrite":{}}"#, prepare_agy_hook_removal),
        ] {
            fs::write(&path, original).unwrap();
            let update = prepare(&path).unwrap();
            fs::write(&path, newer).unwrap();
            let err = update.apply(&path, false).unwrap_err();
            assert!(err.contains("changed since preflight"), "{err}");
            assert_eq!(fs::read(&path).unwrap(), newer);
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        }

        fs::write(&path, "{}").unwrap();
        let update = prepare_agy_hook_install(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let err = update.apply(&path, false).unwrap_err();
        assert!(err.contains("changed since preflight"), "{err}");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn every_rule_block_recommends_running_tests_directly() {
        for agent in ["codex", "agy", "claude", "copilot", "pi", "cursor"] {
            let block = rule_block_for(agent);
            assert!(
                block.contains("Run `trm cargo test` and `trm swift test` directly."),
                "{agent}: {block}"
            );
            // The rules stay short: they are read in every session
            assert!(block.len() < 1_100, "{agent}: {} bytes", block.len());
        }
    }

    #[test]
    fn no_rule_block_asks_to_prefix_a_command_that_saves_nothing() {
        for agent in ["codex", "agy", "claude", "copilot", "pi", "cursor"] {
            let block = rule_block_for(agent);
            let required = block.lines().nth(2).unwrap().replace('`', "");
            for tool in ["cat", "head", "tail", "sed -n"] {
                assert!(!required.contains(tool), "{agent}: {required}");
            }
            // Shortening a read is `trm read`'s job, and stays advised
            assert!(block.contains("`trm read "), "{agent}: {block}");
        }
    }

    /// Claude Code's shell has functions of its own for them, which skip ignored files
    #[test]
    fn only_claudes_rule_block_leaves_grep_and_find_alone() {
        for agent in ["codex", "agy", "claude", "copilot", "pi", "cursor"] {
            let block = rule_block_for(agent);
            let required = block.lines().nth(2).unwrap().replace('`', "");
            for tool in ["grep,", "find,"] {
                let asked = required.split(' ').any(|word| word == tool);
                assert_eq!(asked, agent != "claude", "{agent}: {required}");
            }
            assert!(required.contains(" ls, "), "{agent}: {required}");
        }
    }

    #[test]
    fn every_rule_block_says_a_range_needs_no_raw_or_sed() {
        for agent in ["codex", "agy", "claude", "copilot", "pi", "cursor"] {
            let block = rule_block_for(agent);
            let range = block.lines().find(|line| line.contains(" -r A-B`"));
            assert!(
                range.is_some_and(|line| line.contains("exact lines, so no `--raw` or `sed -n`")),
                "{agent}: {block}"
            );
        }
    }

    #[test]
    fn every_rule_block_excepts_piped_commands() {
        for agent in ["codex", "agy", "claude", "copilot", "pi", "cursor"] {
            let block = rule_block_for(agent);
            if agent == "codex" {
                assert!(block.contains("Run exact pipelines natively."));
                assert!(block.contains(
                    "Trim first. Use `--all` or `--raw` only to recover missing output."
                ));
                continue;
            }
            if matches!(agent, "claude" | "agy") {
                assert!(block.contains("Never pipe `trm` output (`| head`, `| tail`, `| grep`)"));
                assert!(block.contains("Use `--all` or `--raw` only to recover missing output."));
                continue;
            }
            assert!(
                block
                    .contains("Do not wrap piped commands (`| tail`, `| head`, `| grep`, `| cut`)"),
                "{agent}: {block}"
            );
            assert!(block.contains("`trm git --raw log`"), "{agent}: {block}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_follows_symlinks_and_preserves_target_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = test_dir("symlink");
        let target = dir.join("rules.md");
        let link = dir.join("AGENTS.md");
        fs::write(&target, "old rules").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&target, &link).unwrap();

        write_unless_changed(&link, Some("old rules"), b"new rules").unwrap();

        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "new rules");
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_temp_write_leaves_existing_file_intact_and_cleans_temp() {
        let dir = test_dir("failed_write");
        let path = dir.join("rules.md");
        fs::write(&path, "user rules").unwrap();

        let error = atomic_write_with_mode(
            &path,
            b"replacement",
            None,
            |_, _| Err(io::Error::other("simulated full disk")),
            |_| Ok(()),
        );

        assert!(error.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "user rules");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_hook_write_publishes_executable_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = test_dir("hook_mode");
        let hook = dir.join("trm-rewrite.sh");
        atomic_write_mode(&hook, b"#!/bin/sh\n", 0o755).unwrap();

        assert_eq!(
            fs::metadata(&hook).unwrap().permissions().mode() & 0o777,
            0o755
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn read_only_config_is_not_replaced() {
        use std::os::unix::fs::PermissionsExt;

        let dir = test_dir("read_only");
        let path = dir.join("AGENTS.md");
        fs::write(&path, "user rules").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();

        let result = write_unless_changed(&path, Some("user rules"), b"replacement");

        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "user rules");
        let _ = fs::remove_dir_all(dir);
    }
}
