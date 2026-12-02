use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::cli::InstallOptions;
use crate::config::Config;
use crate::json::{JsonParser, JsonValue};
use crate::output::Progress;
use crate::style::Theme;

/// Progress lines are best effort: a closed stdout disables them without
/// aborting the filesystem work.
macro_rules! progressln {
    ($progress:expr, $($arg:tt)*) => {
        $progress.line(format_args!($($arg)*))
    };
}

const MARKER_START: &str = "<!-- trm:start -->";
const MARKER_END: &str = "<!-- trm:end -->";
const CURSOR_FRONT_MATTER: &str = "---\ndescription: Always use trm for shell file reads, searches, git, and builds\nalwaysApply: true\n---";

const CORE_RULE_LINES: &str = "\
## Shell Trimming (`trm`) — MANDATORY
Always prefix these shell commands with `trm`: `cat`, `head`, `tail`, `sed -n`, `grep`, `ls`, `find`, `git status`, `git diff`, `git log`, `swift`, `swiftc`, and `cargo`. Run `trm cargo test` and `trm swift test` directly.
- Read a range with `trm read <file> -r A-B` or a symbol with `trm read <file> -s <symbol>`.
- Use `--all` for more results or `--raw` for exact output. When piping into a command that needs exact data, use the native command or put `--raw` immediately after the TRM subcommand (`trm git --raw log`).";

const CLAUDE_HOOK_SCRIPT: &str = r#"#!/usr/bin/env bash
# Optional Claude Code PreToolUse hook installed by `trm install --hook`.
exec trm hook claude
"#;

struct ClaudeSettingsUpdate {
    content: Option<Vec<u8>>,
    status: &'static str,
}

fn rule_block_for(agent: &str) -> String {
    let extra = match agent {
        "agy" => Some(
            "- For code files over 260 lines, prefer `trm read <file>`. Use native `read_file` for images, PDFs, and small slices.",
        ),
        "claude" => Some(
            "- For code files over 260 lines, prefer `trm read <file>`. For broad searches, prefer `trm grep <pattern> <path>`. Use native `Read` for images, PDFs, and small slices.",
        ),
        "copilot" => {
            Some("- For code files over 260 lines, prefer `trm read <file>` over full-file `view`.")
        }
        "pi" => {
            Some("- For code files over 260 lines, prefer `trm read <file>` over full-file `read`.")
        }
        "cursor" => {
            Some("- For code files over 260 lines, prefer `trm read <file>` in the terminal.")
        }
        _ => None, // codex uses shell + apply_patch directly
    };
    match extra {
        Some(line) => format!("{MARKER_START}\n{CORE_RULE_LINES}\n{line}\n{MARKER_END}"),
        None => format!("{MARKER_START}\n{CORE_RULE_LINES}\n{MARKER_END}"),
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
                if let Some(contents) = &update.content {
                    atomic_write(&settings_path, contents)
                        .map_err(|e| format!("cannot write {}: {e}", settings_path.display()))?;
                }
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
        if !opts.dry_run
            && let Some(contents) = &update.content
        {
            atomic_write(&settings_path, contents)
                .map_err(|e| format!("cannot write {}: {e}", settings_path.display()))?;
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
    let starts: Vec<usize> = content.match_indices(MARKER_START).map(|m| m.0).collect();
    let ends: Vec<usize> = content.match_indices(MARKER_END).map(|m| m.0).collect();
    // Column 0 only: an indented marker is an example in a code block or list
    let alone = |&at: &usize| {
        let line = content[at..].split('\n').next().unwrap_or("").trim_end();
        (at == 0 || content[..at].ends_with('\n')) && (line == MARKER_START || line == MARKER_END)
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
        (&[s], &[e]) if s < e => Ok(Some((s, e + MARKER_END.len()))),
        _ => Err(format!(
            "{} has damaged trm markers ({} '{MARKER_START}', {} '{MARKER_END}'); file left unchanged. \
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
    let existing = if target.exists() {
        fs::read_to_string(&target).map_err(|e| format!("cannot read {}: {e}", path.display()))?
    } else {
        String::new()
    };

    let (new_content, status) = match find_rule_block(&existing, path)? {
        Some((s, end)) => {
            let updated = format!("{}{}{}", &existing[..s], block, &existing[end..]);
            if updated == existing {
                return Ok("unchanged");
            }
            (updated, "updated")
        }
        None if inside_code_fence(&existing) => {
            return Err(format!(
                "{} ends inside an unclosed ``` or ~~~ code block; file left unchanged. \
                 Close the block, then retry",
                path.display()
            ));
        }
        None => (append_block(&existing, block), "installed"),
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
    atomic_write(&target, new_content.as_bytes())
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
    let target = resolve_write_path(path, 0)
        .map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
    let existing =
        fs::read_to_string(&target).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let Some((s, end)) = find_rule_block(&existing, path)? else {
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

    back_up(&target, existing.as_bytes())?;

    if cleaned.is_empty() {
        let is_symlink = fs::symlink_metadata(path)
            .map_err(|e| format!("cannot inspect {}: {e}", path.display()))?
            .file_type()
            .is_symlink();
        if is_symlink {
            atomic_write(&target, b"")
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        } else {
            fs::remove_file(path).map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
        }
    } else {
        atomic_write(&target, cleaned.as_bytes())
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    Ok("removed")
}

fn display_path(path: &Path, home: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(home) {
        format!("~/{}", rel.display())
    } else {
        path.display().to_string()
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

enum AgyHookUpdate {
    Unchanged,
    Write {
        root: JsonValue,
        original: Option<String>,
    },
    Remove(String),
}

impl AgyHookUpdate {
    fn apply(self, path: &Path, dry_run: bool) -> Result<&'static str, String> {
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

fn prepare_agy_hook_install(path: &Path) -> Result<AgyHookUpdate, String> {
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

fn prepare_agy_hook_removal(path: &Path) -> Result<AgyHookUpdate, String> {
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

fn prepare_claude_hook_settings(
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
            return Ok(ClaudeSettingsUpdate {
                content: None,
                status: "unchanged",
            });
        };
        let hooks = root_entries[hooks_index]
            .1
            .as_object_mut()
            .expect("Claude hooks shape checked above");
        let Some(pre_index) = hooks.iter().position(|(name, _)| name == "PreToolUse") else {
            return Ok(ClaudeSettingsUpdate {
                content: None,
                status: "unchanged",
            });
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
        return Ok(ClaudeSettingsUpdate {
            content: None,
            status: "unchanged",
        });
    }
    Ok(ClaudeSettingsUpdate {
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

fn atomic_write(path: &Path, contents: &[u8]) -> io::Result<()> {
    atomic_write_with(path, contents, |file, bytes| file.write_all(bytes))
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

fn atomic_write_with(
    path: &Path,
    contents: &[u8],
    write_contents: impl FnOnce(&mut File, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    atomic_write_with_mode(path, contents, None, write_contents, |_| Ok(()))
}

fn atomic_write_with_mode(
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

fn resolve_write_path(path: &Path, depth: usize) -> io::Result<PathBuf> {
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
    fn every_rule_block_excepts_pipes_that_need_exact_output() {
        for agent in ["codex", "agy", "claude", "copilot", "pi", "cursor"] {
            let block = rule_block_for(agent);
            assert!(
                block.contains(
                    "When piping into a command that needs exact data, use the native command"
                ),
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

        atomic_write(&link, b"new rules").unwrap();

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

        let error = atomic_write_with(&path, b"replacement", |_, _| {
            Err(io::Error::other("simulated full disk"))
        });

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

        let result = atomic_write(&path, b"replacement");

        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "user rules");
        let _ = fs::remove_dir_all(dir);
    }
}
