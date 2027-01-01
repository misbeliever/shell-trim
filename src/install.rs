use std::collections::HashSet;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::cli::InstallOptions;
use crate::config::{Config, claude_home, codex_home};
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

pub(crate) use hook_settings::{HookRun, agy_hook_current, claude_hook_state};
use hook_settings::{
    SettingsUpdate, prepare_agy_hook_install, prepare_agy_hook_removal,
    prepare_claude_hook_install, prepare_claude_hook_removal,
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

const CLAUDE_HOOK_FILE: &str = "trm-rewrite.sh";
pub(crate) const CLAUDE_HOOK_SCRIPT: &str = r#"#!/usr/bin/env bash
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
        Ok(Some((start, end))) if is_block(&content[start..end], &rule_block_for(agent)) => {
            RuleBlock::Current
        }
        Ok(Some(_)) => RuleBlock::Stale,
        Err(_) => RuleBlock::Damaged,
    }
}

/// Whether this text is the block, which has the line ends of the file it is in.
fn is_block(text: &str, block: &str) -> bool {
    text.lines().eq(block.lines())
}

/// Estimated tokens the installed block adds to the agent's context.
pub(crate) fn installed_rule_tokens(content: &str) -> Option<usize> {
    let (start, end) = find_rule_block(content, Path::new("")).ok()??;
    Some(estimate_tokens_for_lang(end - start, "markdown"))
}

fn want(only: &Option<String>, target: &str) -> bool {
    only.as_ref().is_none_or(|o| o == target)
}

/// An agent `trm` sets up, and where it reads its rules.
pub(crate) struct Agent {
    pub(crate) name: &'static str,
    /// The agent's own folder, which exists where it is in use
    folder: PathBuf,
    pub(crate) rules: PathBuf,
}

/// The one list of agents that `trm install`, `trm uninstall` and `trm doctor` share.
pub(crate) fn agents() -> [Agent; 6] {
    agents_in(codex_home(), claude_home())
}

/// The folder Claude Code uses when no variable names another one.
fn usual_claude_home() -> PathBuf {
    Config::home_dir().join(".claude")
}

fn agents_in(codex: PathBuf, claude: PathBuf) -> [Agent; 6] {
    let home = Config::home_dir();
    let agent = |name, folder: PathBuf, rules| Agent {
        name,
        rules: folder.join(rules),
        folder,
    };
    [
        agent("codex", codex, "AGENTS.md"),
        agent("agy", home.join(".gemini"), "config/GEMINI.md"),
        agent("claude", claude, "CLAUDE.md"),
        agent("copilot", home.join(".copilot"), "copilot-instructions.md"),
        agent("pi", home.join(".pi"), "agent/AGENTS.md"),
        agent("cursor", home.join(".cursor"), "rules/trm.mdc"),
    ]
}

/// Claude Code's settings and the hook script they name.
pub(crate) fn claude_hook_paths() -> (PathBuf, PathBuf) {
    claude_hook_paths_in(&claude_home())
}

fn claude_hook_paths_in(folder: &Path) -> (PathBuf, PathBuf) {
    (
        folder.join("settings.json"),
        folder.join("hooks").join(CLAUDE_HOOK_FILE),
    )
}

pub(crate) fn agy_hooks_path() -> PathBuf {
    Config::home_dir().join(".gemini/config/hooks.json")
}

/// One line for a file that was handled.
fn report(progress: &mut Progress, label: &str, status: &str, path: &Path) {
    progressln!(
        progress,
        "  {:<13} {status:<9} {}",
        format!("[{label}]"),
        display_path(path, &Config::home_dir())
    );
}

pub fn run_install(opts: &InstallOptions) -> Result<(), String> {
    if !opts.dry_run && io::stdout().is_terminal() && env::var_os("NO_COLOR").is_none() {
        play_install_banner();
    }

    let mut progress = Progress::new();
    let mut found = false;
    // One agent's bad file does not keep the others from being set up
    let mut problems = Vec::new();
    for agent in agents() {
        let named = opts.only.as_deref() == Some(agent.name);
        if want(&opts.only, agent.name) && (named || agent.folder.exists()) {
            found = true;
            problems.extend(install_agent(&agent, opts, &mut progress).err());
        }
    }

    if !found {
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
    } else if problems.is_empty() {
        progressln!(
            progress,
            "\ntrm rules installed. Run 'trm uninstall' anytime to cleanly remove them."
        );
        if !ripgrep_available() {
            progressln!(progress, "{RIPGREP_HINT}");
        }
    }
    all_done(problems)
}

/// `Err` with every problem, a line each.
fn all_done(problems: Vec<String>) -> Result<(), String> {
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n"))
    }
}

fn install_agent(
    agent: &Agent,
    opts: &InstallOptions,
    progress: &mut Progress,
) -> Result<(), String> {
    let (settings, script) = claude_hook_paths();
    // Settings that cannot be edited are found before any file of this agent is changed
    let claude_hook = (opts.hook && agent.name == "claude")
        .then(|| prepare_claude_hook_install(&settings, &script))
        .transpose()?;
    if claude_hook.is_some() {
        resolve_write_path(&script, 0)
            .and_then(|script| check_writable(&script))
            .map_err(|e| format!("cannot write {}: {e}", script.display()))?;
    }
    let agy_hook = (opts.hook && agent.name == "agy")
        .then(|| prepare_agy_hook_install(&agy_hooks_path()))
        .transpose()?;

    let header = (agent.name == "cursor").then_some(CURSOR_FRONT_MATTER);
    let block = rule_block_for(agent.name);
    let status = upsert_rule_block(&agent.rules, &block, header, opts.dry_run)?;
    report(progress, agent.name, status, &agent.rules);
    if agent.name == "cursor" {
        progressln!(
            progress,
            "    note: Cursor desktop IDE may also need rule pasted into Settings -> Rules -> User Rules."
        );
    }

    if let Some(update) = claude_hook {
        if !opts.dry_run {
            if let Some(parent) = script.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
            }
            atomic_write_mode(&script, CLAUDE_HOOK_SCRIPT.as_bytes(), 0o755)
                .map_err(|e| format!("cannot write {}: {e}", script.display()))?;
        }
        let status = match update.apply(opts.dry_run)? {
            status if opts.dry_run && status != "unchanged" => "would configure",
            status => status,
        };
        let script_status = if opts.dry_run {
            "would install"
        } else {
            "installed"
        };
        report(progress, "claude-hook", script_status, &script);
        report(progress, "claude-settings", status, &settings);
    }
    if let Some(update) = agy_hook {
        let status = update.apply(opts.dry_run)?;
        report(progress, "agy-hook", status, &agy_hooks_path());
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
    let mut progress = Progress::new();
    // What cannot be taken out of one file does not keep the rest installed
    let mut problems = Vec::new();
    let usual = agents_in(Config::home_dir().join(".codex"), usual_claude_home());
    for (agent, usual) in agents().into_iter().zip(usual) {
        if !want(&opts.only, agent.name) {
            continue;
        }
        let mut places = vec![agent];
        // Up to 0.3.42 trm always wrote to the usual folder, also with `CODEX_HOME` set
        if let Ok(folder) = fs::canonicalize(&usual.folder)
            && fs::canonicalize(&places[0].folder).ok() != Some(folder)
        {
            places.push(usual);
        }
        for agent in places.iter().filter(|agent| agent.rules.exists()) {
            let header = (agent.name == "cursor").then_some(CURSOR_FRONT_MATTER);
            match remove_rule_block(&agent.rules, opts.dry_run, header) {
                Ok(status) => report(&mut progress, agent.name, status, &agent.rules),
                Err(e) => problems.push(e),
            }
        }
        let hook = match places[0].name {
            "claude" => uninstall_claude_hook(&places, opts.dry_run, &mut progress),
            "agy" => prepare_agy_hook_removal(&agy_hooks_path()).and_then(|update| {
                remove_hook(
                    &update,
                    "agy-hook",
                    &agy_hooks_path(),
                    opts.dry_run,
                    &mut progress,
                )
            }),
            _ => Ok(()),
        };
        problems.extend(hook.err());
    }

    if opts.dry_run {
        progressln!(progress, "\n(dry-run: no files were modified)");
    } else if problems.is_empty() {
        progressln!(progress, "\ntrm rules removed.");
    }
    all_done(problems)
}

/// Takes trm's hook out of a settings file and says so, if it was there.
fn remove_hook(
    update: &SettingsUpdate,
    label: &str,
    path: &Path,
    dry_run: bool,
    progress: &mut Progress,
) -> Result<(), String> {
    match update.apply(dry_run)? {
        "unchanged" => {}
        _ if dry_run => report(progress, label, "would remove", path),
        status => report(progress, label, status, path),
    }
    Ok(())
}

/// All settings first: while one of them names a script, Claude Code runs it.
fn uninstall_claude_hook(
    places: &[Agent],
    dry_run: bool,
    progress: &mut Progress,
) -> Result<(), String> {
    let paths = places
        .iter()
        .map(|agent| claude_hook_paths_in(&agent.folder));
    let (settings, scripts): (Vec<PathBuf>, Vec<PathBuf>) = paths.unzip();
    let mut problems = Vec::new();
    let mut seen = Vec::new();
    for settings in settings {
        // Two folders can share one file by a link
        let file = fs::canonicalize(&settings).unwrap_or_else(|_| settings.clone());
        if seen.contains(&file) {
            continue;
        }
        seen.push(file);
        let removed = prepare_claude_hook_removal(&settings, &scripts).and_then(|update| {
            remove_hook(&update, "claude-settings", &settings, dry_run, progress)?;
            if update.still_names_claude_hook() {
                return Err(format!(
                    "{} still names trm's hook in a place trm does not know; take that out, then retry. \
                     Until then the hook script stays",
                    settings.display()
                ));
            }
            Ok(())
        });
        problems.extend(removed.err());
    }
    if !problems.is_empty() {
        return all_done(problems);
    }
    for script in scripts.into_iter().filter(|script| script.exists()) {
        check_folder_writable(&script)
            .and_then(|()| {
                if dry_run {
                    return Ok(());
                }
                fs::remove_file(&script)
            })
            .map_err(|e| format!("cannot remove {}: {e}", script.display()))?;
        report(progress, "claude-hook", "removed", &script);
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

/// Whether text at the left margin after `before` is inside a Markdown code block between
/// fences. One opened in a list item or a quote ends with it, so it never holds that text;
/// it is followed only so that its closing fence is not taken for an opening one.
fn inside_code_fence(before: &str) -> bool {
    /// What a line must begin with to stay in the item or quote.
    enum Around {
        Quote,
        Item(usize),
    }
    // A quote mark, after at most three spaces, and the space after it
    let quoted = |line: &str| -> Option<String> {
        let body = line.trim_start_matches(' ');
        let body = body
            .strip_prefix('>')
            .filter(|_| line.len() - body.len() <= 3)?;
        Some(body.strip_prefix(' ').unwrap_or(body).to_string())
    };
    // `- `, `* `, `+ `, `1. ` or `1) `: the width up to the item's text. An item may start
    // with an empty line, and `- - -` is a line across the page. Right below a paragraph,
    // an empty item or one with another number than 1 is part of that text
    let item = |line: &str, below_text: bool| -> Option<usize> {
        let body = line.trim_start_matches(' ');
        let marks = body.replace(' ', "");
        if marks.len() >= 3 && ["-", "*"].iter().any(|m| marks.replace(m, "").is_empty()) {
            return None;
        }
        let digits = body.bytes().take_while(u8::is_ascii_digit).count();
        let mark = match digits {
            0 => body.starts_with(['-', '*', '+']),
            1..=9 => body[digits..].starts_with(['.', ')']),
            _ => false,
        };
        let text = body.get(digits + 1..).filter(|_| mark)?;
        let blanks = text.len() - text.trim_start_matches(' ').len();
        let width = line.len() - body.len() + digits + 1;
        // More than four spaces after the mark are one and an indented code block
        let empty = text.trim().is_empty();
        if below_text && (empty || !matches!(&body[..digits], "" | "1")) {
            return None;
        }
        (line.len() - body.len() <= 3 && (blanks > 0 || empty))
            .then(|| width + if blanks > 4 || empty { 1 } else { blanks })
    };
    // The character and length of a fence, and whether nothing follows it
    let fence = |line: &str| -> Option<(char, usize, bool)> {
        // Four or more spaces make it code text, not a delimiter
        let body = line.trim_start_matches(' ');
        if line.len() - body.len() > 3 {
            return None;
        }
        let body = body.trim_end();
        let mark = body.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let rest = body.trim_start_matches(mark);
        let length = body.len() - rest.len();
        // Backticks after the opening run make it inline code, not a fence
        (length >= 3 && (mark == '~' || !rest.contains('`'))).then_some((
            mark,
            length,
            rest.is_empty(),
        ))
    };

    let mut around: Vec<Around> = Vec::new();
    let mut open: Option<(char, usize)> = None;
    // The last line only started an item, which a second empty line ends
    let mut bare = false;
    let mut paragraph = false;
    for line in before.lines() {
        let mut rest = expand_tabs(line);
        // The items and quotes this line stays in
        let mut kept = 0;
        for block in &around {
            let inner = match block {
                Around::Quote => quoted(&rest),
                // An empty line stays in the item
                Around::Item(_) if rest.trim().is_empty() => {
                    (!bare || kept + 1 < around.len()).then(String::new)
                }
                Around::Item(width) => rest
                    .starts_with(&" ".repeat(*width))
                    .then(|| rest[*width..].to_string()),
            };
            let Some(inner) = inner else {
                break;
            };
            rest = inner;
            kept += 1;
        }
        if let Some((mark, length)) = open
            && kept == around.len()
        {
            if fence(&rest).is_some_and(|(m, n, alone)| m == mark && n >= length && alone) {
                open = None;
            }
            continue;
        }
        let mut below_text = paragraph && kept == around.len();
        around.truncate(kept);
        bare = false;
        loop {
            if let Some(body) = quoted(&rest) {
                rest = body;
                around.push(Around::Quote);
            } else if let Some(width) = item(&rest, below_text) {
                rest = rest.get(width..).unwrap_or_default().to_string();
                bare = rest.trim().is_empty();
                around.push(Around::Item(width));
            } else {
                break;
            }
            below_text = false;
        }
        open = fence(&rest).map(|(mark, length, _)| (mark, length));
        paragraph = open.is_none() && !rest.trim().is_empty() && !rest.trim().starts_with('#');
    }
    open.is_some() && around.is_empty()
}

/// Tabs as the spaces up to the next multiple of four columns, as Markdown reads indents.
fn expand_tabs(line: &str) -> String {
    let mut expanded = String::with_capacity(line.len());
    let mut column = 0;
    for c in line.chars() {
        let width = if c == '\t' { 4 - column % 4 } else { 1 };
        column += width;
        if c == '\t' {
            expanded.push_str(&" ".repeat(width));
        } else {
            expanded.push(c);
        }
    }
    expanded
}

/// Whether a file can be written or made, asked before anything is changed and for
/// `--dry-run`.
fn check_writable(target: &Path) -> io::Result<()> {
    match OpenOptions::new().write(true).open(target) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => check_folder_writable(target),
    }
}

/// Whether files can be made in and removed from the folder of `target`, or in the nearest
/// one above it that exists. A new text is always written beside the old one first.
fn check_folder_writable(target: &Path) -> io::Result<()> {
    for folder in target.ancestors().skip(1) {
        let folder = if folder.as_os_str().is_empty() {
            Path::new(".")
        } else {
            folder
        };
        match fs::metadata(folder) {
            Ok(meta) if !meta.is_dir() => return Err(io::ErrorKind::NotADirectory.into()),
            Ok(_) => return crate::sys::check_folder_access(folder),
            // No folder can be made where a link leads nowhere
            Err(e) if e.kind() != io::ErrorKind::NotFound || folder.is_symlink() => return Err(e),
            Err(_) => {}
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

/// Whether a file `back_up` made stands beside `target`.
fn has_backup(target: &Path) -> bool {
    let (Some(folder), Some(name)) = (target.parent(), target.file_name()) else {
        return false;
    };
    let start = format!("{}{BACKUP_MARK}", name.to_string_lossy());
    fs::read_dir(folder).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with(&start))
    })
}

const BACKUP_MARK: &str = ".trm-backup-";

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
        name.push(format!("{BACKUP_MARK}{stamp}-{attempt}"));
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

/// Puts the block into the file. `header` goes above it in a file without any text.
fn upsert_rule_block(
    path: &Path,
    block: &str,
    header: Option<&str>,
    dry_run: bool,
) -> Result<&'static str, String> {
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
        block.lines().next().unwrap_or(MARKER_START),
        block.lines().last().unwrap_or(MARKER_END),
    );
    let (new_content, status) = match find_block(existing, path, markers)? {
        Some((s, end)) if is_block(&existing[s..end], block) => return Ok("unchanged"),
        Some((s, end)) => {
            let block = block.replace('\n', line_end(existing));
            let updated = format!("{}{block}{}", &existing[..s], &existing[end..]);
            (updated, "updated")
        }
        None if inside_code_fence(existing) => {
            return Err(format!(
                "{} ends inside an unclosed ``` or ~~~ code block; file left unchanged. \
                 Close the block, then retry",
                path.display()
            ));
        }
        None => (
            append_block(original.as_deref(), block, header),
            "installed",
        ),
    };

    let failed = |e: io::Error| format!("cannot write {}: {e}", path.display());
    check_writable(&target).map_err(failed)?;
    if dry_run {
        return Ok(status);
    }

    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    if status == "updated" {
        back_up(&target, existing.as_bytes())?;
    }
    write_unless_changed(&target, original.as_deref(), new_content.as_bytes()).map_err(failed)?;
    Ok(status)
}

/// The line end a file has, by its first line.
fn line_end(text: &str) -> &'static str {
    match text.split_once('\n') {
        Some((line, _)) if line.ends_with('\r') => "\r\n",
        _ => "\n",
    }
}

fn without_line_end(text: &str) -> Option<&str> {
    let text = text.strip_suffix('\n')?;
    Some(text.strip_suffix('\r').unwrap_or(text))
}

/// The user's text, an empty line and the block, in such a way that `take_out` gives the
/// same bytes back. An empty line after the block says that the text, even if empty, had no
/// newline at its end. `existing` is `None` for a new file.
fn append_block(existing: Option<&str>, block: &str, header: Option<&str>) -> String {
    let text = existing.unwrap_or_default();
    let eol = line_end(text);
    let block = block.replace('\n', eol);
    let unfinished = existing.is_some() && !text.ends_with('\n');
    if let Some(header) = header.filter(|_| text.trim().is_empty()) {
        // Only at the very top is it one
        let after = if existing == Some("") { "\n" } else { text };
        return format!("{header}\n\n{block}{eol}{after}");
    }
    match (text, unfinished) {
        ("", false) => format!("{block}{eol}"),
        ("", true) => format!("{block}{eol}{eol}"),
        (_, false) => format!("{text}{eol}{block}{eol}"),
        (_, true) => format!("{text}{eol}{eol}{block}{eol}{eol}"),
    }
}

/// The user's text without the block between these positions and the empty lines
/// `append_block` added. `None` if trm made the file and nothing was added to it.
fn take_out(existing: &str, (start, end): (usize, usize), header: Option<&str>) -> Option<String> {
    let before = &existing[..start];
    let before = header
        .and_then(|header| before.trim_end().strip_suffix(header))
        .unwrap_or(before);
    // The line end of the marker itself goes with it
    let after = &existing[end..];
    let after = after
        .strip_prefix("\r\n")
        .or_else(|| after.strip_prefix('\n'))
        .unwrap_or(after);
    // The text above the empty line before the block, if there is one
    let above = without_line_end(before).filter(|above| above.ends_with('\n'));
    let unfinished = matches!(after, "\n" | "\r\n");
    match (before, after) {
        ("", "") => None,
        ("", _) if unfinished => Some(String::new()),
        _ => Some(match above {
            Some(above) if unfinished => without_line_end(above).unwrap_or(above).to_string(),
            // Text right below the block would join the text above it
            Some(above) if after.is_empty() || after.starts_with(['\n', '\r']) => {
                format!("{above}{after}")
            }
            _ => format!("{before}{after}"),
        }),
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
    let Some(block) = find_block(&existing, path, markers)? else {
        return Ok("absent");
    };
    let cleaned = take_out(&existing, block, generated_header);
    let delete = cleaned.is_none() && !path.is_symlink();
    let cleaned = cleaned.unwrap_or_default();

    let failed = |e: io::Error| format!("cannot write {}: {e}", path.display());
    if delete {
        check_folder_writable(&target)
    } else {
        check_writable(&target)
    }
    .map_err(failed)?;
    if dry_run {
        return Ok("removed");
    }

    // A file holding only the map note has nothing of the user's to save
    if !(cleaned.is_empty() && markers == MAP_MARKERS) {
        back_up(&target, existing.as_bytes())?;
    }

    if delete {
        // A concurrent edit can still land between this check and deletion
        check_unchanged(path, Some(&existing))
            .and_then(|()| fs::remove_file(path))
            .map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
    } else {
        write_unless_changed(&target, Some(&existing), cleaned.as_bytes()).map_err(failed)?;
    }
    Ok("removed")
}

pub(crate) fn has_map_note(root: &Path) -> bool {
    MAP_NOTE_FILES.iter().any(|name| {
        fs::read_to_string(root.join(name)).is_ok_and(|text| text.contains(MAP_MARKERS.0))
    })
}

/// Whether the note may stand in the checkout's `CLAUDE.md`. Claude Code reads `AGENTS.md`
/// only where it has no instructions of its own, so a file with nothing but the note would
/// hide the rules in `AGENTS.md` from it.
fn claude_has_instructions(root: &Path) -> bool {
    let (claude, agents) = (root.join("CLAUDE.md"), root.join("AGENTS.md"));
    // A link shares its text with another file, and one to nowhere holds no rules
    if claude.is_symlink() || agents.is_symlink() && (claude.exists() || !agents.exists()) {
        return true;
    }
    let only_note = fs::read(&claude).is_ok_and(|bytes| {
        let text = String::from_utf8_lossy(&bytes);
        let block = find_block(&text, &claude, MAP_MARKERS).ok().flatten();
        block.is_some_and(|block| {
            let rest = take_out(&text, block, None).unwrap_or_default();
            crate::context_audit::is_blank(&rest)
        })
    });
    crate::context_audit::claude_instructions_at(root)
        .iter()
        .any(|path| !only_note || *path != claude)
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
    let in_claude = claude_has_instructions(root);
    let wanted = |name: &str| enable && (name != "CLAUDE.md" || in_claude);
    let apply = |name: &str, dry_run: bool| {
        let path = root.join(name);
        if !usable(&path) {
            Ok("left unchanged, it links outside this checkout or nowhere")
        } else if wanted(name) {
            upsert_rule_block(&path, MAP_NOTE, None, dry_run)
        } else if fs::read(&path).is_ok_and(|bytes| {
            // A file without the note must never keep map from being turned off
            String::from_utf8_lossy(&bytes).contains(MAP_MARKERS.0)
        }) {
            remove_block(&path, dry_run, None, MAP_MARKERS)
        } else if enable {
            Ok("not needed, Claude Code reads AGENTS.md without it")
        } else {
            Ok("absent")
        }
    };
    let holds_note = |name: &&str| wanted(name) && usable(&root.join(name));
    if enable && !MAP_NOTE_FILES.iter().any(holds_note) {
        let both = !usable(&root.join("CLAUDE.md"));
        return Err(format!(
            "{} outside this checkout or nowhere; map left unchanged",
            if both {
                "CLAUDE.md and AGENTS.md link"
            } else {
                "AGENTS.md links"
            }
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
            let update = prepare_claude_hook_install(&path, &script).unwrap();
            fs::write(&path, newer).unwrap();
            let err = update.apply(false).unwrap_err();
            assert!(err.contains("changed since preflight"), "{err}");
            assert_eq!(fs::read(&path).unwrap(), newer);
        }
        // Unchanged since preflight: written
        let update = prepare_claude_hook_install(&path, &script).unwrap();
        update.apply(false).unwrap();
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
        let err = create.apply(false).unwrap_err();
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
            let err = update.apply(false).unwrap_err();
            assert!(err.contains("changed since preflight"), "{err}");
            assert_eq!(fs::read(&path).unwrap(), newer);
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        }

        fs::write(&path, "{}").unwrap();
        let update = prepare_agy_hook_install(&path).unwrap();
        fs::remove_file(&path).unwrap();
        let err = update.apply(false).unwrap_err();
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

    /// Every text comes back byte for byte, whatever the block was put after
    #[test]
    fn a_block_taken_out_leaves_the_text_as_it_was() {
        let block = rule_block_for("claude");
        let texts = [
            None,
            Some(""),
            Some("\n"),
            Some("\n\n"),
            Some("text"),
            Some("text\n"),
            Some("text\n\n\n"),
            Some("text  \u{a0}\n \n"),
            Some("text  "),
            Some("# P\r\ntext\r\n"),
            Some("# P\r\n\r\ntext"),
            Some("# P\r\n\r\n\r\n"),
        ];
        for header in [None, Some(CURSOR_FRONT_MATTER)] {
            for text in texts {
                let with = append_block(text, &block, header);
                let at = find_rule_block(&with, Path::new("f")).unwrap().unwrap();
                assert!(is_block(&with[at.0..at.1], &block), "{with:?}");
                // More can be added at the end, on a line of its own
                assert!(with.ends_with('\n'), "{with:?}");
                if text.is_some_and(|text| text.contains("\r\n")) {
                    assert_eq!(with.matches('\n').count(), with.matches("\r\n").count());
                }
                if header.is_some() && text.is_none_or(|text| text.trim().is_empty()) {
                    assert!(with.starts_with("---\n"), "{with:?}");
                    // One empty line stands for a file without a newline
                    if text == Some("\n") {
                        continue;
                    }
                }
                let left = take_out(&with, at, header);
                assert_eq!(left.as_deref(), text, "{with:?}");
            }
        }
    }

    #[test]
    fn text_after_a_block_stays_as_it_is() {
        let block = "<!-- trm:start -->\nrules\n<!-- trm:end -->";
        for (before, after, left) in [
            // Code by its indentation
            (
                "",
                "\n\n    code\n    more\n\nend\n",
                "\n    code\n    more\n\nend\n",
            ),
            ("a\n\n", "\n\nb\n", "a\n\nb\n"),
            ("a\n\n", "\n\n\tb", "a\n\n\tb"),
            // Still two paragraphs
            ("a\n\n", "\nb\n", "a\n\nb\n"),
            ("a\n", "\nb", "a\nb"),
            ("a\r\n\r\n", "\r\n\r\nb\r\n", "a\r\n\r\nb\r\n"),
            ("a\n\n", "", "a\n"),
            ("a\n", "\n", "a\n"),
        ] {
            let text = format!("{before}{block}{after}");
            let at = find_rule_block(&text, Path::new("f")).unwrap().unwrap();
            assert_eq!(take_out(&text, at, None).as_deref(), Some(left), "{text:?}");
        }
    }

    #[test]
    fn a_fence_in_a_list_item_or_quote_ends_with_it() {
        for closed in [
            "- ```sh\n  npm test\n  ```\n",
            "* ```\n  x\n  ```\n",
            "+ ~~~\n  x\n  ~~~\n",
            "1. ```sh\n   x\n\n   y\n   ```\n",
            "12) ```sh\n    x\n    ```\n",
            "- a\n- ```sh\n  x\n  ```\n- b\n",
            "- - ```\n    x\n    ```\n",
            "-\t```\n\tx\n\t```\n",
            "> ```\n> x\n> ```\n",
            "> - ```\n>   x\n>   ```\n",
            // Never closed, but text at the margin is outside
            "- ```sh\n  x\n",
            "- ```sh\n  x\ntext\n",
            "> ```\n> x\n",
            "- ```sh\n  x\n```\ny\n```\n",
            "-     ```\n",
            "**bold**\n-- ```\n",
            "- a\n  - b\n\n    ```\n    x\n",
            "- a\n\n  ```\n  x\n> text\n",
            "-\n  ```\n  x\n",
        ] {
            assert!(!inside_code_fence(closed), "{closed:?}");
        }
        for open in [
            "```\n- ```sh\n  x\n",
            "- ```sh\n  x\n  ```\n```\n",
            "- ```sh\n  x\n```\n",
            "~~~\n> ~~~\n",
            "-```\n```\n",
            "- a\n  ```sh\n```\n",
            // Not in an item: it ended, is no item, or belongs to the text above it
            "- \n\n  ```\n",
            "-\n  ```\n1. a\n```\n",
            "- - -\n  ```\n",
            "text\n-\n  ```\n",
            "text\n2. a\n   ```\n",
        ] {
            assert!(inside_code_fence(open), "{open:?}");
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
