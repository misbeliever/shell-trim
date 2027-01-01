use std::ffi::OsString;
use std::io::IsTerminal;

mod file_args;
mod reports;
mod search;

use file_args::{
    expand_home_path, native_cat, parse_cat_alias, parse_head_tail_alias, parse_read,
    parse_sed_alias,
};
use search::{is_trm_limit, parse_search};

pub use reports::{AuditOptions, StatsOptions, UiOptions};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadMode {
    Auto,
    Raw,
    Minimal,
    Outline,
}

/// A mode of versions before 0.3.44, which some rule file may still name.
const NO_AGGRESSIVE: &str = "'aggressive' is gone: trm read no longer leaves out comments. \
     Use --outline for a short form, or no mode at all";

impl ReadMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ReadMode::Auto => "auto",
            ReadMode::Raw => "raw",
            ReadMode::Minimal => "minimal",
            ReadMode::Outline => "outline",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(ReadMode::Auto),
            "raw" | "none" => Ok(ReadMode::Raw),
            "minimal" | "min" => Ok(ReadMode::Minimal),
            "outline" | "symbols" | "map" => Ok(ReadMode::Outline),
            "aggressive" | "agg" => Err(NO_AGGRESSIVE.into()),
            other => Err(format!(
                "invalid mode '{other}' (expected: auto, raw, minimal, outline)"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineRange {
    pub start: usize,       // 1-based inclusive
    pub end: Option<usize>, // 1-based inclusive; None means EOF
}

impl LineRange {
    pub fn parse(s: &str) -> Result<Self, String> {
        let s = s.trim();
        if s.is_empty() {
            return Err("empty line range".into());
        }
        let sep = if s.contains('-') {
            '-'
        } else if s.contains(':') {
            ':'
        } else if s.contains(',') {
            ','
        } else {
            let single: usize = s
                .parse()
                .map_err(|_| format!("invalid line number '{s}'"))?;
            if single == 0 {
                return Err("line numbers are 1-based".into());
            }
            return Ok(LineRange {
                start: single,
                end: Some(single),
            });
        };

        let (left, right) = s.split_once(sep).unwrap();
        let start = if left.is_empty() {
            1
        } else {
            let v: usize = left
                .parse()
                .map_err(|_| format!("invalid range start '{left}'"))?;
            if v == 0 {
                return Err("line numbers are 1-based".into());
            }
            v
        };
        let end = if right.is_empty() {
            None
        } else {
            let v: usize = right
                .parse()
                .map_err(|_| format!("invalid range end '{right}'"))?;
            if v < start {
                return Err(format!("range end ({v}) < start ({start})"));
            }
            Some(v)
        };
        Ok(LineRange { start, end })
    }

    pub fn format(&self) -> String {
        match self.end {
            Some(e) => format!("{}-{e}", self.start),
            None => format!("{}-", self.start),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReadOptions {
    pub paths: Vec<String>,
    pub mode: ReadMode,
    pub range: Option<LineRange>,
    /// The ranges after the first, of one file
    pub more_ranges: Vec<LineRange>,
    pub symbol: Option<String>,
    pub max_lines: Option<usize>,
    pub max_chars: Option<usize>,
    pub line_numbers: bool,
    pub lang_override: Option<String>,
    pub log_stats: bool,
}

#[derive(Debug, Clone)]
pub struct PipeOptions {
    /// Treat text as a log: merge identical neighbouring lines and cut long input
    pub logs: bool,
    pub raw: bool,
    pub all: bool,
    pub max_lines: Option<usize>,
    pub log_stats: bool,
}

impl Default for PipeOptions {
    fn default() -> Self {
        Self {
            logs: false,
            raw: false,
            all: false,
            max_lines: None,
            log_stats: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct NativeOptions {
    pub program: &'static str,
    pub args: Vec<String>,
    /// (file, range) recorded in telemetry; no range means a full raw read
    pub slice: Option<(String, Option<String>)>,
    /// Full output was asked for explicitly (`cat --raw`)
    pub raw_requested: bool,
}

#[derive(Debug, Clone)]
pub struct SearchOptions {
    /// Invoked as `trm grep`: run the real grep, not ripgrep.
    pub grep: bool,
    pub rg_args: Vec<String>,
    pub all: bool,
    pub raw: bool,
    pub max_total: Option<usize>,
    pub per_file: Option<usize>,
    pub max_chars: Option<usize>,
    pub log_stats: bool,
}

#[derive(Debug, Clone)]
pub struct ExecTrimOptions {
    pub args: Vec<String>,
    pub raw: bool,
    pub all: bool,
    pub log_stats: bool,
}

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub dry_run: bool,
    pub only: Option<String>,
    pub hook: bool,
}

#[derive(Debug)]
pub struct MapOptions {
    pub dir: String,
    pub budget: usize,
}

#[derive(Debug)]
pub enum Command {
    Help,
    Version,
    Read(ReadOptions),
    Map(MapOptions),
    MapSetting(Option<bool>, String),
    Search(SearchOptions),
    /// `head`, `tail` and `sed`: always the real tool
    Native(NativeOptions),
    Swift(&'static str, ExecTrimOptions),
    Cargo(ExecTrimOptions),
    Git(ExecTrimOptions),
    Ls(ExecTrimOptions),
    Find(ExecTrimOptions),
    Pipe(PipeOptions),
    Hook(crate::hook::HookTarget),
    Ui(UiOptions),
    Doctor,
    Stats(StatsOptions),
    Audit(AuditOptions),
    Install(InstallOptions),
    Uninstall(InstallOptions),
}

const HELP_TEXT: &str = "\
trm — fast, language-aware shell output trimmer for AI coding agents

USAGE:
  trm read [options] [--] <file|-> [files...]
                                           shortened, language-aware reading
  trm cat|head|tail|sed <args...>          the real tool, exact output
  trm map on|off|status [dir]            manage the map setting for a Git checkout
  trm map [dir] [--budget N]              repo shape and declarations (default: 600 estimated tokens)
  trm rg [options] <rg-args...>            grouped ripgrep search
  trm grep [options] <grep-args...>        real grep, exact unless --max/--max-chars
  trm swift [options] <args...>            trim swift build/test output (also: trm swiftc)
  trm cargo [options] <args...>            trim cargo build/check/clippy/test output
  trm git [options] <args...>              shorter diff, show and bare log; status without hints
  trm ls [options] [args...]               compact directory listing (ls -l: names and sizes)
  trm find [options] [args...]             directory-grouped find (up to 80 paths)
  trm pipe [--logs] [-n N]                 piped input is returned as it is, unless you ask:
                                           --logs merges equal lines, keeps the first and last
                                           60 (-n N: N in all) and up to as many between them
                                           that look like errors or warnings
                                           (or run bare `cmd | trm`)
  trm hook <agy|claude>                    PreToolUse hook handler (rewrites raw commands via stdin JSON)
  trm ui [overview|agents|misses|live|context|recommend] [-s 1h|24h|7d|30d|all] [--once]
                                           live dashboard, default 24h (alias: trm top); without
                                           a terminal, or with --once, prints all rows of that tab
  trm doctor                               check PATH, agent rules, config & telemetry health
  trm stats [options]                      (alias: trm gain)
  trm audit [options]                      scan Codex/Antigravity/Claude/Copilot/Pi/FreePaw logs for adoption %
  trm install [options]                    install always-on agent rules
  trm uninstall [options]                  cleanly remove trm rules

READ OPTIONS:
  -m, --mode <mode>      auto (default) | raw | minimal | outline
      --raw, --all       shorthand for --mode raw
      --minimal          shorthand for --mode minimal (the whole file, but equal lines of
                         a log are merged and lines of over 500 bytes cut)
      --outline          shorthand for --mode outline
  -r, --range <A-B>      1-based line range (e.g. 40-120, 40:120, 100-, -50); repeatable
  -s, --symbol <name>    exact lines of the declarations that define this name; repeatable
  -n, --max-lines <N>    cap output lines
  -c, --max-chars <N>    truncate output lines longer than N chars
  -L, --line-numbers     prefix every output line with its 1-based line number
  -l, --lang <ext>       override language detection (useful for stdin '-')
      --no-stats         do not record telemetry for this invocation

SEARCH OPTIONS (trm rg / trm grep; grep ignores --per-file, and
reads an option right after one of its own flags as that flag's value.
The defaults below apply to rg. grep output is cut only when you set a limit
and its flags are among -rRniwxEFHIsv, -A/-B/-C, --include=, --exclude[-dir]=):
      --all              disable match caps (show all matches, grouped)
      --max <N>          cap total shown matches (rg default: 50); for grep, give it
                         before grep's own arguments
      --per-file <N>     rg only: cap matches per file (default: 6 for multiple files,
                         none with --max)
      --max-chars <N>    truncate matched lines longer than N chars (default: 180);
                         for grep, give it before grep's own arguments
      --raw              pass through raw rg output unmodified
                         (rg also runs as typed for options trm does not shorten, such
                         as -o, -r, -c, --json and --stats, or with RIPGREP_CONFIG_PATH)
      --no-stats         do not record telemetry
  (all other flags and paths are passed straight to rg or grep)

OPTIONS OF trm git / cargo / swift / ls / find / pipe (give them first):
      --all              lift trm's own limits, where the command has one
      --raw              the exact output of the tool
      --no-stats         do not record telemetry

STATS OPTIONS:
  -s, --since <window>   duration, all, YYYY-MM-DD, or UTC timestamp (default: all)
  -a, --by-agent         show breakdown by agent (gross/net, misses, drill-downs)
  -m, --by-model         show breakdown by provider/model
  -l, --by-lang          show breakdown by language
      --agent <name>     filter stats to one agent (e.g. codex, agy, claude)
      --model <substr>   filter stats by provider/model substring
      --misses           list possible trim misses (raw or full follow-ups)
      --recommend        analyze logged data and suggest threshold/config tweaks
  -j, --json             output stats as JSON
      --reset            clear recorded telemetry

AUDIT OPTIONS:
  -s, --since <window>   duration, all, YYYY-MM-DD, or UTC timestamp (default: 7d)
      --agent <name>     filter to one agent (codex, claude, agy, copilot, pi,
                         freepaw; with --context cursor, agents, repo instead of freepaw)
  -m, --by-model         show adoption breakdown by agent/model
  -b, --bypasses         list recent bypassed rg/ls/find/git/build commands
  -j, --json             output audit as JSON (-m and -b add to it)
      --context          audit turn-0 token bloat across rules, skills & MCP configs
      --probe-mcp        start your own stdio MCP servers to count tool schema tokens
      --approve-mcp <name>  start only this server from a project file (repeatable)
      --all              show all rules, skills & tools in --context output

INSTALL / UNINSTALL OPTIONS:
      --only <target>    limit to: codex | agy | claude | copilot | pi | cursor
      --hook             install/register Claude Code Bash and Antigravity hooks
      --dry-run          preview changes without modifying files

AUTO MODE HEURISTICS:
  - Explicit --range       -> raw (safe for editing)
  - Markdown, JSON, YAML (>=10240 bytes) -> outline when at least three entries are present
  - Agent instruction Markdown -> raw
  - Small files (<=80 L)   -> raw
  - Medium files (81-260)  -> minimal (merges equal log lines & cuts very long ones)
  - Large files (>260 L)   -> outline (declarations with their lines, and a row for each
                              run of other lines) if that is shorter than the file
";

pub fn parse(args: &[String]) -> Result<Command, String> {
    if args.is_empty() {
        if !std::io::stdin().is_terminal() {
            return Ok(Command::Pipe(PipeOptions::default()));
        }
        return Ok(Command::Help);
    }
    match args[0].as_str() {
        "-h" | "--help" | "help" => Ok(Command::Help),
        "-V" | "--version" | "version" => Ok(Command::Version),
        "read" => parse_read(&args[1..]),
        "map" => parse_map(&args[1..]),
        "cat" => parse_cat_alias(&args[1..]),
        "head" => parse_head_tail_alias(&args[1..], false),
        "tail" => parse_head_tail_alias(&args[1..], true),
        "sed" => parse_sed_alias(&args[1..]),
        "rg" => parse_search(&args[1..], false),
        "grep" => parse_search(&args[1..], true),
        "swift" => parse_exec_trim("swift", &args[1..], AllFlagMode::LeadingOnly, |o| {
            Command::Swift("swift", o)
        }),
        "swiftc" => parse_exec_trim("swiftc", &args[1..], AllFlagMode::LeadingOnly, |o| {
            Command::Swift("swiftc", o)
        }),
        "cargo" => parse_exec_trim(
            "cargo",
            &args[1..],
            AllFlagMode::LeadingOnly,
            Command::Cargo,
        ),
        "git" => parse_exec_trim("git", &args[1..], AllFlagMode::GitDiffStatus, Command::Git),
        "ls" => parse_exec_trim("ls", &args[1..], AllFlagMode::Anywhere, Command::Ls),
        "find" => parse_exec_trim("find", &args[1..], AllFlagMode::Anywhere, Command::Find),
        "pipe" => parse_pipe(&args[1..]),
        "hook" => parse_hook(&args[1..]),
        "ui" | "top" => reports::parse_ui(&args[1..]),
        "doctor" => match &args[1..] {
            [] => Ok(Command::Doctor),
            [flag, ..] if asks_for_help(flag) => Ok(Command::Help),
            [other, ..] => Err(format!("unknown doctor option '{other}'")),
        },
        "stats" | "gain" => reports::parse_stats(&args[1..]),
        "audit" => reports::parse_audit(&args[1..]),
        gone @ ("export" | "report" | "inspect") => Err(format!(
            "'trm {gone}' is gone. 'trm stats --json' and 'trm audit --json' have the figures"
        )),
        "read-mode" => {
            Err("'trm read-mode' is gone. Use 'trm read' with --outline or --raw".into())
        }
        "install" => parse_install(&args[1..], false),
        "uninstall" => parse_install(&args[1..], true),
        other => Err(format!("unknown subcommand '{other}'")),
    }
}

/// The help for the command that `args` name, or all of it.
pub fn help(args: &[String]) -> String {
    let named = args.iter().find(|a| !a.starts_with('-') && *a != "help");
    let command = match named.map_or("", String::as_str) {
        "top" => "ui",
        "gain" => "stats",
        "swiftc" => "swift",
        other => other,
    };
    let options: &[&str] = match command {
        "read" => &["READ ", "AUTO MODE "],
        "rg" | "grep" => &["SEARCH "],
        "git" | "cargo" | "swift" | "ls" | "find" | "pipe" => &["OPTIONS OF "],
        "stats" => &["STATS "],
        "audit" => &["AUDIT "],
        "install" | "uninstall" => &["INSTALL "],
        _ => &[],
    };
    let mut out = String::new();
    let mut wanted = false;
    let usage = HELP_TEXT
        .split("\n\n")
        .find(|part| part.starts_with("USAGE"));
    for line in usage.unwrap_or_default().lines() {
        if let Some(entry) = line.strip_prefix("  trm ") {
            let name = entry.split(' ').next().unwrap_or_default();
            wanted = name.split('|').any(|name| name == command);
        }
        if wanted {
            out.push_str(line);
            out.push('\n');
        }
    }
    if out.is_empty() {
        return HELP_TEXT.to_string();
    }
    for part in HELP_TEXT.split("\n\n") {
        if options.iter().any(|heading| part.starts_with(heading)) {
            out.push_str(&format!("\n{}\n", part.trim_end()));
        }
    }
    out + "\nAll commands: trm --help\n"
}

fn asks_for_help(arg: &str) -> bool {
    matches!(arg, "-h" | "--help")
}

/// For arguments that are not all UTF-8, as a file name on Linux can be: the real tool,
/// with every argument as it came. trm's own flags are taken only from the front.
pub fn undecoded(args: &[OsString]) -> Result<(&str, std::process::Command), String> {
    const TOOLS: &[&str] = &[
        "cat", "head", "tail", "sed", "rg", "grep", "swift", "swiftc", "cargo", "git", "ls", "find",
    ];
    let text = |arg: &OsString| arg.to_str().unwrap_or_default().to_string();
    let tool = args.first().and_then(|tool| tool.to_str());
    let Some(tool) = tool.filter(|tool| TOOLS.contains(tool)) else {
        let bad = args.iter().find(|arg| arg.to_str().is_none());
        return Err(format!(
            "{:?} is not valid UTF-8",
            bad.unwrap_or(&OsString::new())
        ));
    };
    let own = args[1..]
        .iter()
        .take_while(|arg| TRM_FLAGS.contains(&&*text(arg)));
    let args = &args[1 + own.count()..];
    // grep would read `--max` as its limit for each file
    if tool == "grep"
        && let Some(limit) = args.first().map(text).filter(|arg| is_trm_limit(arg))
    {
        return Err(format!(
            "{limit} takes only grep arguments that are valid UTF-8"
        ));
    }
    let mut command = std::process::Command::new(tool);
    command.args(args);
    Ok((tool, command))
}

fn parse_map(args: &[String]) -> Result<Command, String> {
    if let Some((action, rest)) = args.split_first() {
        let setting = match action.as_str() {
            "on" => Some(Some(true)),
            "off" => Some(Some(false)),
            "status" => Some(None),
            _ => None,
        };
        if let Some(setting) = setting {
            let dir = match rest {
                [] => ".",
                [dir] if !dir.starts_with('-') => dir,
                _ => return Err("usage: trm map on|off|status [dir]".into()),
            };
            return Ok(Command::MapSetting(setting, expand_home_path(dir)));
        }
    }
    let mut dir = None;
    let mut budget = 600;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let value = match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "--budget" => args.next().ok_or("missing value for --budget")?,
            arg if arg.starts_with("--budget=") => &arg["--budget=".len()..],
            arg if arg.starts_with('-') => return Err(format!("unknown map option '{arg}'")),
            path => {
                if dir.replace(path.to_string()).is_some() {
                    return Err("trm map accepts one directory".into());
                }
                continue;
            }
        };
        budget = value
            .parse()
            .ok()
            .filter(|&n| n >= 32)
            .ok_or("--budget must be an integer of at least 32")?;
    }
    Ok(Command::Map(MapOptions {
        dir: expand_home_path(&dir.unwrap_or_else(|| ".".into())),
        budget,
    }))
}

fn parse_pipe(args: &[String]) -> Result<Command, String> {
    let mut opts = PipeOptions::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => return Ok(Command::Help),
            "--raw" => opts.raw = true,
            "--all" => opts.all = true,
            "--logs" => opts.logs = true,
            // Once a preview of JSON and tables. The input is there only once, so go on
            "--summary" => {}
            "--no-stats" => opts.log_stats = false,
            "-n" | "--max-lines" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for -n/--max-lines")?;
                opts.max_lines = Some(
                    v.parse()
                        .map_err(|_| format!("invalid --max-lines '{v}'"))?,
                );
            }
            s if s.starts_with("--max-lines=") => {
                let v = &s["--max-lines=".len()..];
                opts.max_lines = Some(
                    v.parse()
                        .map_err(|_| format!("invalid --max-lines '{v}'"))?,
                );
            }
            other => return Err(format!("unknown pipe option '{other}'")),
        }
        i += 1;
    }
    // A line cap is itself a request to cut log text
    opts.logs |= opts.max_lines.is_some();
    Ok(Command::Pipe(opts))
}

fn parse_hook(args: &[String]) -> Result<Command, String> {
    if args.is_empty() {
        return Err("missing hook target (expected: agy or claude)".into());
    }
    match args[0].as_str() {
        "-h" | "--help" => Ok(Command::Help),
        "agy" | "antigravity" => Ok(Command::Hook(crate::hook::HookTarget::Agy)),
        "claude" => Ok(Command::Hook(crate::hook::HookTarget::Claude)),
        other => Err(format!(
            "unknown hook target '{other}' (expected: agy or claude)"
        )),
    }
}

fn parse_install(args: &[String], uninstall: bool) -> Result<Command, String> {
    let mut dry_run = false;
    let mut only: Option<String> = None;
    let mut hook = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => return Ok(Command::Help),
            "--dry-run" => dry_run = true,
            "--hook" => hook = true,
            "--only" => {
                i += 1;
                let v = normalize_agent_name(args.get(i).ok_or("missing value for --only")?);
                validate_install_target(&v)?;
                only = Some(v);
            }
            s if s.starts_with("--only=") => {
                let v = normalize_agent_name(&s["--only=".len()..]);
                validate_install_target(&v)?;
                only = Some(v);
            }
            other => return Err(format!("unknown option '{other}'")),
        }
        i += 1;
    }

    let opts = InstallOptions {
        dry_run,
        only,
        hook,
    };
    Ok(if uninstall {
        Command::Uninstall(opts)
    } else {
        Command::Install(opts)
    })
}

fn normalize_agent_name(s: &str) -> String {
    match s.to_lowercase().as_str() {
        "antigravity" => "agy".to_string(),
        other => other.to_string(),
    }
}

fn validate_install_target(s: &str) -> Result<(), String> {
    match s {
        "codex" | "agy" | "claude" | "copilot" | "pi" | "cursor" => Ok(()),
        other => Err(format!(
            "invalid --only target '{other}' (expected: codex, agy, claude, copilot, pi, cursor)"
        )),
    }
}

#[derive(Clone, Copy)]
enum AllFlagMode {
    LeadingOnly,
    GitDiffStatus,
    Anywhere,
}

fn parse_exec_trim<F>(
    program: &str,
    args: &[String],
    all_mode: AllFlagMode,
    wrap: F,
) -> Result<Command, String>
where
    F: FnOnce(ExecTrimOptions) -> Command,
{
    let mut forwarded = Vec::with_capacity(args.len());
    let mut raw = false;
    let mut all = false;
    let mut log_stats = true;
    let mut after_double_dash = false;

    for a in args {
        if after_double_dash {
            forwarded.push(a.clone());
            continue;
        }
        if a == "--" {
            after_double_dash = true;
            forwarded.push(a.clone());
            continue;
        }
        if !trm_flag_allowed(program, &forwarded) {
            forwarded.push(a.clone());
            continue;
        }
        match a.as_str() {
            "--raw" => raw = true,
            "--all" => {
                let consume = match all_mode {
                    AllFlagMode::LeadingOnly => forwarded.is_empty(),
                    AllFlagMode::GitDiffStatus => {
                        forwarded.is_empty()
                            || matches!(git_subcommand(&forwarded), Some("diff" | "status"))
                    }
                    AllFlagMode::Anywhere => true,
                };
                if consume {
                    all = true;
                } else {
                    forwarded.push(a.clone());
                }
            }
            "--no-stats" => log_stats = false,
            _ => forwarded.push(a.clone()),
        }
    }

    Ok(wrap(ExecTrimOptions {
        args: forwarded,
        raw,
        all,
        log_stats,
    }))
}

/// The options `trm` may take for itself from a wrapped command.
pub(crate) const TRM_FLAGS: &[&str] = &["--raw", "--all", "--no-stats"];

/// Whether an option before `--` is one `trm` takes for itself: it would not reach the
/// tool.
pub(crate) fn has_trm_flag(args: &[String]) -> bool {
    args.iter()
        .take_while(|a| *a != "--")
        .any(|a| TRM_FLAGS.contains(&a.as_str()))
}

/// Common switches that cannot swallow the next argument. An unknown flag might.
/// Short ones may be bundled (`-sb`) when every letter is known, and may end in an
/// option with its value attached (`-n1`), which leaves nothing to swallow.
fn takes_no_value(program: &str, flag: &str) -> bool {
    // (switches, options whose value may be attached, long switches)
    let (letters, valued, long): (&str, &str, &[&str]) = match program {
        "git" => ("bpsuvwz", "GSUn", &[]),
        "cargo" => (
            "qrv",
            "FZjp",
            &[
                "--all",
                "--all-features",
                "--all-targets",
                "--check",
                "--lib",
                "--locked",
                "--no-default-features",
                "--no-fail-fast",
                "--offline",
                "--quiet",
                "--release",
                "--tests",
                "--verbose",
                "--workspace",
            ],
        ),
        "swift" => ("v", "j", &["--verbose"]),
        // Not -D, -I, -T or -w, which take a value in BSD or GNU ls
        "ls" => ("1@ACFGHLOPRSWabcdefghiklmnopqrstux", "DITw", &[]),
        _ => return false,
    };
    if flag.starts_with("--") {
        // Git's own `--raw` and `--all` show something else. Only a text to look for can be
        // one of these words; no other value of Git's options is
        return match program {
            "git" => !["--author", "--committer", "--grep", "--grep-reflog"].contains(&flag),
            _ => long.contains(&flag),
        };
    }
    flag.strip_prefix('-').is_some_and(|bundle| {
        // `git log -5` is a complete limit
        let count =
            program == "git" && !bundle.is_empty() && bundle.bytes().all(|b| b.is_ascii_digit());
        let attached = bundle.find(|c| valued.contains(c));
        let (switches, complete) = match attached {
            // The option letters are ASCII, so the value starts one byte later
            Some(i) => (&bundle[..i], i + 1 < bundle.len()),
            None => (bundle, !bundle.is_empty()),
        };
        count || (complete && switches.chars().all(|c| letters.contains(c)))
    })
}

/// trm takes its flags from the start of a command. Later it takes them only for
/// subcommands it trims, and never where the argument may be a native option's value
/// or belong to a program being run.
fn trm_flag_allowed(program: &str, forwarded: &[String]) -> bool {
    let Some(previous) = forwarded.last() else {
        return true;
    };
    if previous.starts_with('-') && !previous.contains('=') && !takes_no_value(program, previous) {
        return false;
    }
    match program {
        "git" => matches!(
            git_subcommand(forwarded),
            Some("diff" | "status" | "log" | "show")
        ),
        "cargo" => matches!(
            crate::cargo_cmd::subcommand(forwarded),
            Some("build" | "b" | "check" | "c" | "clippy" | "test" | "t" | "fmt")
        ),
        "swift" => {
            let mut words = forwarded.iter().map(String::as_str);
            matches!(words.find(|a| !a.starts_with('-')), Some("build" | "test"))
        }
        // These take more than one value
        "find" => !forwarded.iter().any(|a| {
            matches!(
                a.as_str(),
                "-exec" | "-execdir" | "-ok" | "-okdir" | "-fprintf"
            )
        }),
        _ => true,
    }
}

/// Whether this line is a tool's own complaint that `flag` is not one of its options.
/// Only exact, known messages count: an unfamiliar one means no hint.
fn rejects_flag(line: &str, flag: &str) -> bool {
    [
        format!("fatal: unrecognized argument: {flag}"), // git log, show
        format!("error: invalid option: {flag}"),        // git diff
        format!("ls: unrecognized option `{flag}'"),     // BSD ls
        format!("ls: unrecognized option '{flag}'"),     // GNU ls
        format!("find: {flag}: unknown primary or operator"), // BSD find
        format!("find: unknown predicate `{flag}'"),     // GNU find
        format!("error: unexpected argument '{flag}' found"), // cargo
        format!("error: Unknown option '{flag}'"),       // swift
        format!("error: unknown argument: '{flag}'"),    // swiftc
    ]
    .iter()
    .any(|message| message == line.trim_end())
}

/// After a native tool's own error: if it rejected a trm flag that was passed through,
/// say where that flag belongs.
pub fn hint_after_failure(program: &str, rejected: Option<&str>, code: i32) {
    if code == 0 {
        return;
    }
    if let Some(flag) = rejected {
        eprintln!("trm: if {flag} was meant for trm, put it first: trm {program} {flag} …");
    }
}

/// Where in `forwarded` the first trm flag is that this error text says was rejected.
pub fn rejected_flag(forwarded: &[String], stderr: &str) -> Option<usize> {
    forwarded
        .iter()
        .take_while(|a| *a != "--")
        .position(|flag| {
            TRM_FLAGS.contains(&flag.as_str())
                && stderr.lines().any(|line| rejects_flag(line, flag))
        })
}

/// Git's own options that take the next argument as their value.
const GIT_GLOBAL_VALUE_OPTIONS: &[&str] = &[
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--config-env",
    "--attr-source",
    "--super-prefix",
    "--shallow-file",
];

pub(crate) fn git_subcommand(forwarded: &[String]) -> Option<&str> {
    git_subcommand_args(forwarded).first().map(String::as_str)
}

pub(crate) fn git_subcommand_args(forwarded: &[String]) -> &[String] {
    let mut i = 0;
    while i < forwarded.len() {
        let a = forwarded[i].as_str();
        if GIT_GLOBAL_VALUE_OPTIONS.contains(&a) {
            i += 2;
            continue;
        }
        if a.starts_with('-') {
            i += 1;
            continue;
        }
        return &forwarded[i..];
    }
    &[]
}

/// For output saved to a file or read by another command: the real tool in place of any
/// command that would trim it. Explicit selections (`read -r`, `--outline`, `rg --max`, …) are kept.
pub fn exact_output(command: Command, args: &[String]) -> Command {
    let native = |program: &'static str, args: Vec<String>| {
        Command::Native(NativeOptions {
            program,
            args,
            slice: None,
            raw_requested: false,
        })
    };
    if args.first().is_some_and(|a| a == "cat") {
        return native_cat(&args[1..], None, false);
    }
    match command {
        Command::Read(o)
            if matches!(o.mode, ReadMode::Auto | ReadMode::Raw)
                && o.range.is_none()
                && o.symbol.is_none()
                && o.max_lines.is_none()
                && o.max_chars.is_none()
                && !o.line_numbers =>
        {
            native("cat", std::iter::once("--".into()).chain(o.paths).collect())
        }
        Command::Search(o)
            if !o.grep
                && o.max_total.is_none()
                && o.per_file.is_none()
                && o.max_chars.is_none() =>
        {
            native("rg", o.rg_args)
        }
        Command::Git(o) => native("git", o.args),
        Command::Ls(o) => native("ls", o.args),
        Command::Find(o) => native("find", o.args),
        Command::Cargo(o) => native("cargo", o.args),
        Command::Swift(program, o) => native(program, o.args),
        Command::Pipe(o) if !o.logs => native("cat", Vec::new()),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::file_args::expand_home_path_with_home;
    use super::*;

    fn s(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_string()).collect()
    }

    #[test]
    fn line_range_parses_all_separators_and_rejects_invalid() {
        assert_eq!(
            LineRange::parse("40-120").unwrap(),
            LineRange {
                start: 40,
                end: Some(120)
            }
        );
        assert_eq!(
            LineRange::parse("40:120").unwrap(),
            LineRange {
                start: 40,
                end: Some(120)
            }
        );
        assert_eq!(
            LineRange::parse("40,120").unwrap(),
            LineRange {
                start: 40,
                end: Some(120)
            }
        );
        assert_eq!(
            LineRange::parse("42").unwrap(),
            LineRange {
                start: 42,
                end: Some(42)
            }
        );
        assert_eq!(
            LineRange::parse("100-").unwrap(),
            LineRange {
                start: 100,
                end: None
            }
        );
        assert_eq!(
            LineRange::parse("-50").unwrap(),
            LineRange {
                start: 1,
                end: Some(50)
            }
        );
        assert!(LineRange::parse("0").is_err());
        assert!(LineRange::parse("0-10").is_err());
        assert!(LineRange::parse("50-10").is_err());
        assert!(LineRange::parse("").is_err());
    }

    #[test]
    fn home_expansion_is_limited_to_exact_tilde_path_prefixes() {
        assert_eq!(
            expand_home_path_with_home("~", Some("/tmp/home")),
            "/tmp/home"
        );
        assert_eq!(
            expand_home_path_with_home("~/.zshrc", Some("/tmp/home")),
            "/tmp/home/.zshrc"
        );
        assert_eq!(
            expand_home_path_with_home("~otheruser/.zshrc", Some("/tmp/home")),
            "~otheruser/.zshrc"
        );
        assert_eq!(expand_home_path_with_home("-", Some("/tmp/home")), "-");
        assert_eq!(expand_home_path_with_home("~/x", None), "~/x");

        let Ok(Command::Search(search)) = parse(&s(&["rg", "~/.zshrc"])) else {
            panic!("expected Search");
        };
        assert_eq!(search.rg_args, vec!["~/.zshrc"]);

        let Ok(Command::Git(git)) = parse(&s(&["git", "-C", "~/repo", "status"])) else {
            panic!("expected Git");
        };
        assert_eq!(git.args, vec!["-C", "~/repo", "status"]);
    }

    #[test]
    fn drop_in_aliases_parse_sed_head_tail() {
        for (args, slice) in [
            (
                &["sed", "-n", "10,30p", "a.rs"][..],
                Some(("a.rs", Some("10-30"))),
            ),
            (&["head", "-n", "25", "a.rs"], Some(("a.rs", Some("1-25")))),
            (&["tail", "-15", "a.rs"], Some(("a.rs", Some("tail:15")))),
            (&["tail", "-n", "+8", "a.rs"], None),
            (&["head", "a.rs", "b.rs"], None),
            (&["sed", "-n", "1p;9p", "a.rs"], None),
        ] {
            let Ok(Command::Native(native)) = parse(&s(args)) else {
                panic!("expected Native for {args:?}");
            };
            let got = native
                .slice
                .as_ref()
                .map(|(p, r)| (p.as_str(), r.as_deref()));
            assert_eq!(got, slice, "{args:?}");
            assert_eq!(native.args, &args[1..], "{args:?}");
        }
    }

    #[test]
    fn every_command_of_trm_itself_explains_its_options() {
        for command in ["doctor", "map", "hook", "stats"] {
            for flag in ["-h", "--help"] {
                assert!(
                    matches!(parse(&s(&[command, flag])), Ok(Command::Help)),
                    "{command} {flag}"
                );
            }
        }
        assert!(matches!(parse(&s(&["doctor"])), Ok(Command::Doctor)));
        // Only its own part, which names nothing of the others
        for (args, own) in [
            (["ui", "--help"], "overview|agents"),
            (["top", "-h"], "overview|agents"),
            (["read", "--help"], "\nREAD OPTIONS:"),
            (["stats", "--help"], "\nSTATS OPTIONS:"),
            (["audit", "--help"], "\nAUDIT OPTIONS:"),
            (["map", "--help"], "trm map on|off"),
            (["pipe", "--help"], "\nOPTIONS OF trm git"),
            (["uninstall", "--help"], "\nINSTALL / UNINSTALL"),
            (["help", "rg"], "\nSEARCH OPTIONS"),
        ] {
            let text = help(&s(&args));
            assert!(text.starts_with("  trm ") && text.contains(own), "{text}");
            assert!(text.len() < HELP_TEXT.len() / 2, "{text}");
        }
        for args in [&["--help"][..], &[], &["help"], &["help", "bogus"]] {
            assert_eq!(help(&s(args)), HELP_TEXT);
        }
        assert!(parse(&s(&["doctor", "bogus"])).is_err());
    }

    #[test]
    fn rg_flag_values_stay_with_their_flags() {
        let search = |args: &[&str]| match parse(&s(args)).unwrap() {
            Command::Search(o) => o,
            _ => panic!("expected Search for {args:?}"),
        };
        let o = search(&["rg", "-ie", "--max", "file.txt"]);
        assert_eq!(o.rg_args, ["-ie", "--max", "file.txt"]);
        assert_eq!(o.max_total, None);
        let o = search(&["rg", "-r", "--raw", "foo", "file.txt"]);
        assert!(!o.raw);
        assert_eq!(o.rg_args, ["-r", "--raw", "foo", "file.txt"]);
        let o = search(&["rg", "--glob", "--all", "foo"]);
        assert!(!o.all);
        // An attached value leaves the next argument alone
        let o = search(&["rg", "-A3", "--max", "5", "foo"]);
        assert_eq!(o.max_total, Some(5));
        let o = search(&["rg", "-g", "*.rs", "--max", "5", "foo"]);
        assert_eq!(o.max_total, Some(5));
        assert_eq!(o.rg_args, ["-g", "*.rs", "foo"]);
        let o = search(&["rg", "-e", "--raw", "x"]);
        assert_eq!(o.rg_args, ["-e", "--raw", "x"]);
    }

    #[test]
    fn saved_pipe_output_keeps_explicit_logs() {
        let saved = |args: &[&str]| exact_output(parse(&s(args)).unwrap(), &s(args));
        assert!(matches!(saved(&["pipe"]), Command::Native(_)));
        assert!(matches!(saved(&["pipe", "--logs"]), Command::Pipe(o) if o.logs));
    }

    #[test]
    fn exec_trim_recognizes_trailing_all_and_raw_flags() {
        // trm git diff --all and --raw consume flags without forwarding to git
        let Ok(Command::Git(g_all)) = parse(&s(&["git", "diff", "--all"])) else {
            panic!("expected Git");
        };
        assert!(g_all.all);
        assert_eq!(g_all.args, vec!["diff"]);

        let Ok(Command::Git(g_raw)) = parse(&s(&["git", "diff", "--raw"])) else {
            panic!("expected Git");
        };
        assert!(g_raw.raw);
        assert_eq!(g_raw.args, vec!["diff"]);

        // Git status has no --all of its own, but a file may have that name
        let Ok(Command::Git(status)) = parse(&s(&["git", "status", "--all", "--", "--all"])) else {
            panic!("expected Git");
        };
        assert!(status.all);
        assert_eq!(status.args, vec!["status", "--", "--all"]);

        // trm git log --all preserves git's own --all flag
        let Ok(Command::Git(g_log)) = parse(&s(&["git", "log", "--all"])) else {
            panic!("expected Git");
        };
        assert!(!g_log.all);
        assert_eq!(g_log.args, vec!["log", "--all"]);

        // trm find . --all and trm cargo test --raw work in trailing position
        let Ok(Command::Find(f_all)) = parse(&s(&["find", ".", "--all"])) else {
            panic!("expected Find");
        };
        assert!(f_all.all);
        assert_eq!(f_all.args, vec!["."]);

        let Ok(Command::Cargo(c_raw)) = parse(&s(&["cargo", "test", "--raw"])) else {
            panic!("expected Cargo");
        };
        assert!(c_raw.raw);
        assert_eq!(c_raw.args, vec!["test"]);

        // Args after `--` are forwarded verbatim
        let Ok(Command::Git(g_dash)) = parse(&s(&["git", "diff", "--", "--all"])) else {
            panic!("expected Git");
        };
        assert!(!g_dash.all);
        assert_eq!(g_dash.args, vec!["diff", "--", "--all"]);
    }

    #[test]
    fn exec_trim_keeps_flags_that_may_be_native_values() {
        let native_args = |args: &[&str]| match parse(&s(args)).unwrap() {
            Command::Git(o) | Command::Cargo(o) | Command::Ls(o) | Command::Find(o) => o,
            Command::Swift(_, o) => o,
            _ => panic!("expected a wrapped command: {args:?}"),
        };
        for args in [
            &["git", "commit", "-m", "--no-stats"][..],
            &["git", "commit", "-m", "--raw"],
            &["git", "log", "--grep", "--raw"],
            &["git", "config", "alias.x", "--raw"],
            &["cargo", "run", "tool", "--raw"],
            &["cargo", "build", "--target-dir", "--no-stats"],
            &["swift", "run", "tool", "--no-stats"],
            &["ls", "-I", "--all"],
            &["find", ".", "-name", "--raw"],
            &["find", ".", "-exec", "echo", "--all", ";"],
            &["find", ".", "-fprintf", "out", "--raw"],
            &["git", "log", "-S", "--raw"],
            &["git", "log", "-n", "--no-stats"],
            &["git", "status", "-sm", "--no-stats"],
            &["ls", "-lI", "--all"],
            &["cargo", "test", "-qp", "--no-stats"],
            &["git", "log", "-xn1", "--no-stats"],
            &["git", "log", "--author", "--raw"],
        ] {
            let opts = native_args(args);
            assert_eq!(opts.args, &args[1..], "{args:?}");
            assert!(!opts.raw && !opts.all && opts.log_stats, "{args:?}");
        }
        for args in [
            &["git", "--no-stats", "commit", "-m", "x"][..],
            &["git", "-C", "repo", "status", "--no-stats"],
            &["git", "log", "-n", "5", "--raw"],
            &["cargo", "--raw", "run"],
            &["cargo", "+nightly", "test", "--raw"],
            &["cargo", "--color", "always", "test", "--raw"],
            &["cargo", "--config", "build.jobs=1", "t", "-q", "--raw"],
            &["swift", "test", "-v", "--raw"],
            &["swift", "build", "--no-stats"],
            &["swiftc", "a.swift", "--raw"],
            &["ls", "dir", "--all"],
            &["find", ".", "-type", "f", "--all"],
            &["cargo", "clippy", "--all-targets", "--raw"],
            &["ls", "-la", "--all"],
            &["git", "diff", "--cached", "--raw"],
            &["git", "status", "-sb", "--no-stats"],
            &["git", "status", "--short", "--no-stats"],
            &["git", "status", "--branch", "--no-stats"],
            &["git", "log", "--oneline", "-1", "--no-stats"],
            &["git", "log", "--oneline", "--no-stats", "-1"],
            &["git", "diff", "--name-only", "--no-stats"],
            &["git", "diff", "-w", "--no-stats"],
            &["ls", "-lat", "--no-stats"],
            &["git", "status", "-s", "-b", "--no-stats"],
            &["git", "log", "-n1", "--no-stats"],
            &["git", "log", "-pn10", "--no-stats"],
            &["git", "log", "-1", "--no-merges", "--no-stats"],
            &["git", "log", "-1", "--first-parent", "--no-stats"],
            &["git", "status", "--ignored", "--no-stats"],
            &["git", "diff", "--no-color", "--all"],
            &["git", "diff", "--no-ext-diff", "--raw"],
            &["git", "show", "--word-diff", "--raw"],
            &["git", "diff", "-U3", "--raw"],
            &["git", "log", "-Sneedle", "--no-stats"],
            &["cargo", "build", "-j4", "--no-stats"],
            &["cargo", "test", "-pfoo", "--raw"],
            &["swift", "build", "-j8", "--no-stats"],
            &["ls", "-lw80", "--all"],
        ] {
            let opts = native_args(args);
            assert!(opts.raw || opts.all || !opts.log_stats, "{args:?}");
            assert_eq!(opts.args.len(), args.len() - 2, "{args:?}");
        }
    }
}
