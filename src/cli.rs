use std::io::IsTerminal;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadMode {
    Auto,
    Raw,
    Minimal,
    Outline,
    Aggressive,
}

impl ReadMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ReadMode::Auto => "auto",
            ReadMode::Raw => "raw",
            ReadMode::Minimal => "minimal",
            ReadMode::Outline => "outline",
            ReadMode::Aggressive => "aggressive",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(ReadMode::Auto),
            "raw" | "none" => Ok(ReadMode::Raw),
            "minimal" | "min" => Ok(ReadMode::Minimal),
            "outline" | "symbols" | "map" => Ok(ReadMode::Outline),
            "aggressive" | "agg" => Ok(ReadMode::Aggressive),
            other => Err(format!(
                "invalid mode '{other}' (expected: auto, raw, minimal, outline, aggressive)"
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
    pub symbol: Option<String>,
    pub head: Option<usize>,
    pub tail: Option<usize>,
    pub max_lines: Option<usize>,
    pub max_chars: Option<usize>,
    pub line_numbers: bool,
    pub lang_override: Option<String>,
    pub log_stats: bool,
    pub delta: bool,
}

#[derive(Debug, Clone)]
pub struct StatsOptions {
    pub since: ReportSince,
    pub by_lang: bool,
    pub by_agent: bool,
    pub by_model: bool,
    pub agent_filter: Option<String>,
    pub model_filter: Option<String>,
    pub misses: bool,
    pub recommend: bool,
    pub json: bool,
    pub reset: bool,
    pub reread_window_secs: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportSince {
    Relative(Option<u64>),
    Absolute(u64),
}

impl ReportSince {
    pub fn cutoff(self, now: u64) -> Option<u64> {
        match self {
            Self::Relative(duration) => duration.map(|secs| now.saturating_sub(secs)),
            Self::Absolute(ts) => Some(ts),
        }
    }

    pub fn excludes_undated(self) -> bool {
        matches!(self, Self::Absolute(_))
    }
}

#[derive(Debug, Clone)]
pub struct AuditOptions {
    pub since: ReportSince,
    pub cost: bool,
    pub agent_filter: Option<String>,
    pub by_model: bool,
    pub bypasses: bool,
    pub json: bool,
    pub context: bool,
    pub probe_mcp: bool,
    /// Project-file servers the user allows this run to start
    pub approve_mcp: Vec<String>,
    pub all: bool,
}

#[derive(Debug, Clone)]
pub struct PipeOptions {
    /// Treat text as a log: merge identical neighbouring lines and cut long input
    pub logs: bool,
    /// Replace a large JSON document with a sample of it
    pub summary: bool,
    pub raw: bool,
    pub all: bool,
    pub max_lines: Option<usize>,
    pub log_stats: bool,
}

impl Default for PipeOptions {
    fn default() -> Self {
        Self {
            logs: false,
            summary: false,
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
    pub block: Option<bool>, // Some(true)=force --block, Some(false)=--no-block, None=auto (1..=3 matches)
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

#[derive(Debug, Clone)]
pub struct UiOptions {
    pub since_label: Option<String>,
    pub once: bool,
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub since: ReportSince,
    pub out_path: Option<String>,
    pub redact: bool,
    pub anon: bool,
}

#[derive(Debug, Clone)]
pub struct InspectOptions {
    pub path: String,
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
    Export(ExportOptions),
    Inspect(InspectOptions),
    Install(InstallOptions),
    Uninstall(InstallOptions),
}

pub const HELP_TEXT: &str = "\
trm — fast, language-aware shell output trimmer for AI coding agents

USAGE:
  trm read <file|-> [files...] [options]   shortened, language-aware reading
  trm cat|head|tail|sed <args...>          the real tool, exact output
  trm map [dir] [--budget N]              repo shape and declarations (default: 600 estimated tokens)
  trm rg [options] <rg-args...>            grouped ripgrep search
  trm grep [options] <grep-args...>        real grep, exact unless --max/--max-chars
  trm swift [options] <args...>            trim swift build/test output (also: trm swiftc)
  trm cargo [options] <args...>            trim cargo build/check/clippy/test output
  trm git [options] <args...>              compact git status/diff/log/show output
  trm ls [options] [args...]               compact directory listing (strips ls -l noise)
  trm find [options] [args...]             directory-grouped find (hides .git/target/node_modules)
  trm pipe [--summary] [--logs] [-n N]     piped input is returned as it is, unless you ask:
                                           --summary samples large JSON, --logs merges log lines;
                                           --summary also previews box tables (or run bare `cmd | trm`)
  trm hook <agy|claude>                    PreToolUse hook handler (rewrites raw commands via stdin JSON)
  trm ui [-s|--since 1h|24h|7d|all] [--once]  interactive terminal dashboard (alias: trm top)
  trm doctor                               check PATH, agent rules, config & telemetry health
  trm stats [options]                      (alias: trm gain)
  trm audit [options]                      scan Codex/Antigravity/Claude/Copilot/Pi logs for adoption %
  trm export [options]                     export shareable JSON report with full misses & bypasses (alias: trm report)
  trm inspect <report.json|->              render a compact summary from a 'trm export' JSON report
  trm install [options]                    install always-on agent rules
  trm uninstall [options]                  cleanly remove trm rules

READ OPTIONS:
  -m, --mode <mode>      auto (default) | raw | minimal | outline | aggressive
      --raw              shorthand for --mode raw
      --minimal          shorthand for --mode minimal
      --outline          shorthand for --mode outline
      --aggressive       shorthand for --mode aggressive
  -r, --range <A-B>      1-based line range (e.g. 40-120, 40:120, 100-, -50)
  -s, --symbol <name>    extract exact raw declaration/body for a symbol name
  -H, --head <N>         read first N lines (raw)
  -T, --tail <N>         read last N lines (raw)
  -n, --max-lines <N>    cap output lines
  -c, --max-chars <N>    truncate output lines longer than N chars
  -L, --line-numbers     prefix every output line with its 1-based line number
  -l, --lang <ext>       override language detection (useful for stdin '-')
      --delta            skip unchanged recent full reads in the same session
      --no-stats         do not record telemetry for this invocation

SEARCH OPTIONS (trm rg / trm grep; grep ignores --block and --per-file, and
reads an option right after one of its own flags as that flag's value.
The defaults below apply to rg. grep output is cut only when you set a limit
and its flags are among -rRniwxEFHIsv, -A/-B/-C, --include=, --exclude[-dir]=):
      --all              disable match caps (show all matches, grouped)
      --block            expand matches to enclosing function/context block (auto for 1-3 hits)
      --no-block         disable auto block expansion on 1-3 hits
      --max <N>          cap total shown matches (rg default: 50); for grep, give it
                         before grep's own arguments
      --per-file <N>     rg only: cap matches per file (default: 6)
      --max-chars <N>    truncate matched lines longer than N chars (default: 180);
                         for grep, give it before grep's own arguments
      --raw              pass through raw rg output unmodified
                         (rg also runs as typed for options trm does not shorten, such
                         as -o, -r, -c, --json and --stats, or with RIPGREP_CONFIG_PATH)
      --no-stats         do not record telemetry
  (all other flags and paths are passed straight to rg or grep)

STATS OPTIONS:
  -s, --since <window>   duration, all, YYYY-MM-DD, or UTC timestamp (default: all)
  -a, --by-agent         show breakdown by agent (gross/net, misses, drill-downs)
  -m, --by-model         show breakdown by provider/model
  -l, --by-lang          show breakdown by language
      --agent <name>     filter stats to one agent (e.g. codex, agy, claude)
      --model <substr>   filter stats by provider/model substring
      --misses           list possible trim misses (raw or full follow-ups)
      --recommend        analyze logged data and suggest threshold/config tweaks
      --window <secs>    re-read detection window in seconds (default: 180)
  -j, --json             output stats as JSON
      --reset            clear recorded telemetry

AUDIT OPTIONS:
  -s, --since <window>   duration, all, YYYY-MM-DD, or UTC timestamp (default: 7d)
      --agent <name>     filter to one agent (codex, agy, claude, copilot, pi, cursor)
  -m, --by-model         show adoption breakdown by agent/model
  -b, --bypasses         list recent bypassed cat/head/tail/sed/rg/grep commands
  -j, --json             output audit as JSON
      --context          audit turn-0 token bloat across rules, skills & MCP configs
      --cost             report recorded Codex transcript token usage
      --probe-mcp        start your own stdio MCP servers to count tool schema tokens
      --approve-mcp <name>  start only this server from a project file (repeatable)
      --all              show all rules, skills & tools in --context output

EXPORT OPTIONS (trm export / trm report):
  -s, --since <window>   duration, all, YYYY-MM-DD, or UTC timestamp (default: 7d)
  -o, --out <file>       write JSON report to file instead of stdout
      --with-text        include real paths and command text (only known secret forms masked);
                         the --out file is then readable by you only
      --no-redact        like --with-text, with nothing masked
      --anon             the default: hashed paths (common extensions kept), command and subcommand names only

INSTALL / UNINSTALL OPTIONS:
      --only <target>    limit to: codex | agy | claude | copilot | pi | cursor
      --hook             install/register Claude Code Bash and Antigravity hooks
      --dry-run          preview changes without modifying files

AUTO MODE HEURISTICS:
  - Explicit --range       -> raw (safe for editing)
  - Markdown, JSON, YAML (>=10240 bytes) -> outline when at least three entries are present
  - Agent instruction Markdown -> raw
  - Small files (<=80 L)   -> raw
  - Medium files (81-260)  -> minimal (strips non-doc comments & blank runs)
  - Large files (>260 L)   -> outline (declarations + [Lstart-Lend] ranges)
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
        "git" => parse_exec_trim("git", &args[1..], AllFlagMode::GitDiff, Command::Git),
        "ls" => parse_exec_trim_allow_empty("ls", &args[1..], AllFlagMode::Anywhere, Command::Ls),
        "find" => {
            parse_exec_trim_allow_empty("find", &args[1..], AllFlagMode::Anywhere, Command::Find)
        }
        "pipe" => parse_pipe(&args[1..]),
        "hook" => parse_hook(&args[1..]),
        "ui" | "top" => parse_ui(&args[1..]),
        "doctor" => Ok(Command::Doctor),
        "stats" | "gain" => parse_stats(&args[1..]),
        "audit" => parse_audit(&args[1..]),
        "export" | "report" => parse_export(&args[1..]),
        "inspect" => parse_inspect(&args[1..]),
        "install" => parse_install(&args[1..], false),
        "uninstall" => parse_install(&args[1..], true),
        other => Err(format!("unknown subcommand '{other}'")),
    }
}

fn parse_map(args: &[String]) -> Result<Command, String> {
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

fn expand_home_path(path: &str) -> String {
    expand_home_path_with_home(path, std::env::var("HOME").ok().as_deref())
}

fn expand_home_path_with_home(path: &str, home: Option<&str>) -> String {
    let Some(home) = home.filter(|home| !home.is_empty()) else {
        return path.to_string();
    };
    if path == "~" {
        home.to_string()
    } else if path.starts_with("~/") {
        format!("{home}{}", &path[1..])
    } else {
        path.to_string()
    }
}

fn expand_home_paths(paths: Vec<String>) -> Vec<String> {
    paths.iter().map(|path| expand_home_path(path)).collect()
}

fn parse_read(args: &[String]) -> Result<Command, String> {
    let mut paths: Vec<String> = Vec::new();
    let mut mode = ReadMode::Auto;
    let mut range: Option<LineRange> = None;
    let mut symbol: Option<String> = None;
    let mut head: Option<usize> = None;
    let mut tail: Option<usize> = None;
    let mut max_lines: Option<usize> = None;
    let mut max_chars: Option<usize> = None;
    let mut line_numbers = false;
    let mut lang_override: Option<String> = None;
    let mut log_stats = true;
    let mut delta = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => return Ok(Command::Help),
            "-m" | "--mode" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --mode")?;
                mode = ReadMode::parse(v)?;
            }
            "--raw" => mode = ReadMode::Raw,
            "--delta" => delta = true,
            "--minimal" => mode = ReadMode::Minimal,
            "--outline" | "--symbols" => mode = ReadMode::Outline,
            "--aggressive" => mode = ReadMode::Aggressive,
            "-r" | "--range" | "--lines" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --range")?;
                range = Some(LineRange::parse(v)?);
            }
            "-s" | "--symbol" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --symbol")?;
                if v.trim().is_empty() {
                    return Err("--symbol cannot be empty".into());
                }
                symbol = Some(v.clone());
            }
            "-H" | "--head" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --head")?;
                let n: usize = v.parse().map_err(|_| format!("invalid --head '{v}'"))?;
                if n == 0 {
                    return Err("--head must be >= 1".into());
                }
                head = Some(n);
            }
            "-T" | "--tail" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --tail")?;
                let n: usize = v.parse().map_err(|_| format!("invalid --tail '{v}'"))?;
                if n == 0 {
                    return Err("--tail must be >= 1".into());
                }
                tail = Some(n);
            }
            "-n" | "--max-lines" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --max-lines")?;
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --max-lines '{v}'"))?;
                max_lines = Some(n);
            }
            "-c" | "--max-chars" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --max-chars")?;
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --max-chars '{v}'"))?;
                if n < 10 {
                    return Err("--max-chars must be >= 10".into());
                }
                max_chars = Some(n);
            }
            "-L" | "--line-numbers" => line_numbers = true,
            "-N" | "--no-line-numbers" => line_numbers = false,
            "-l" | "--lang" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --lang")?;
                lang_override = Some(v.clone());
            }
            "--no-stats" => log_stats = false,
            "-" => paths.push("-".into()),
            s if s.starts_with("--mode=") => {
                mode = ReadMode::parse(&s["--mode=".len()..])?;
            }
            s if s.starts_with("--range=") => {
                range = Some(LineRange::parse(&s["--range=".len()..])?);
            }
            s if s.starts_with("--symbol=") => {
                let v = &s["--symbol=".len()..];
                if v.trim().is_empty() {
                    return Err("--symbol cannot be empty".into());
                }
                symbol = Some(v.to_string());
            }
            s if s.starts_with("--head=") => {
                let v = &s["--head=".len()..];
                let n: usize = v.parse().map_err(|_| format!("invalid --head '{v}'"))?;
                if n == 0 {
                    return Err("--head must be >= 1".into());
                }
                head = Some(n);
            }
            s if s.starts_with("--tail=") => {
                let v = &s["--tail=".len()..];
                let n: usize = v.parse().map_err(|_| format!("invalid --tail '{v}'"))?;
                if n == 0 {
                    return Err("--tail must be >= 1".into());
                }
                tail = Some(n);
            }
            s if s.starts_with("--max-lines=") => {
                let v = &s["--max-lines=".len()..];
                max_lines = Some(
                    v.parse()
                        .map_err(|_| format!("invalid --max-lines '{v}'"))?,
                );
            }
            s if s.starts_with("--max-chars=") => {
                let v = &s["--max-chars=".len()..];
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --max-chars '{v}'"))?;
                if n < 10 {
                    return Err("--max-chars must be >= 10".into());
                }
                max_chars = Some(n);
            }
            s if s.starts_with("--lang=") => {
                lang_override = Some(s["--lang=".len()..].to_string());
            }
            s if s.starts_with('-') => {
                return Err(format!("unknown option '{s}'"));
            }
            s => paths.push(s.to_string()),
        }
        i += 1;
    }

    let selectors = usize::from(range.is_some())
        + usize::from(symbol.is_some())
        + usize::from(head.is_some())
        + usize::from(tail.is_some());
    if selectors > 1 {
        return Err("cannot combine --range, --symbol, --head, and --tail".into());
    }

    if paths.is_empty() {
        return Err("missing <file> argument".into());
    }
    if paths.len() > 1 && range.is_some() {
        return Err("--range can only be used with a single file".into());
    }

    Ok(Command::Read(ReadOptions {
        paths: expand_home_paths(paths),
        mode,
        range,
        symbol,
        head,
        tail,
        max_lines,
        max_chars,
        line_numbers,
        lang_override,
        log_stats,
        delta,
    }))
}

fn parse_stats(args: &[String]) -> Result<Command, String> {
    let mut since = ReportSince::Relative(None);
    let mut by_lang = false;
    let mut by_agent = false;
    let mut by_model = false;
    let mut agent_filter: Option<String> = None;
    let mut model_filter: Option<String> = None;
    let mut misses = false;
    let mut recommend = false;
    let mut json = false;
    let mut reset = false;
    let mut reread_window_secs = crate::config::Config::load().reread_window_secs;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => return Ok(Command::Help),
            "-s" | "--since" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for -s/--since")?;
                since = parse_report_since(v)?;
            }
            s if s.starts_with("--since=") => {
                since = parse_report_since(&s["--since=".len()..])?;
            }
            "-l" | "--by-lang" => by_lang = true,
            "-a" | "--by-agent" => by_agent = true,
            "-m" | "--by-model" => by_model = true,
            "--agent" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --agent")?;
                agent_filter = Some(normalize_agent_name(v));
            }
            s if s.starts_with("--agent=") => {
                agent_filter = Some(normalize_agent_name(&s["--agent=".len()..]));
            }
            "--model" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --model")?;
                model_filter = Some(v.to_lowercase());
            }
            s if s.starts_with("--model=") => {
                model_filter = Some(s["--model=".len()..].to_lowercase());
            }
            "--misses" => misses = true,
            "--recommend" | "--hints" => recommend = true,
            "-j" | "--json" => json = true,
            "--reset" => reset = true,
            "--window" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --window")?;
                reread_window_secs = v.parse().map_err(|_| format!("invalid --window '{v}'"))?;
            }
            other => return Err(format!("unknown stats option '{other}'")),
        }
        i += 1;
    }

    Ok(Command::Stats(StatsOptions {
        since,
        by_lang,
        by_agent,
        by_model,
        agent_filter,
        model_filter,
        misses,
        recommend,
        json,
        reset,
        reread_window_secs,
    }))
}

fn parse_audit(args: &[String]) -> Result<Command, String> {
    let mut since = ReportSince::Relative(Some(7 * 86_400));
    let mut cost = false;
    let mut agent_filter: Option<String> = None;
    let mut by_model = false;
    let mut bypasses = false;
    let mut json = false;
    let mut context = false;
    let mut probe_mcp = false;
    let mut approve_mcp = Vec::new();
    let mut all = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => return Ok(Command::Help),
            "-s" | "--since" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for -s/--since")?;
                since = parse_report_since(v)?;
            }
            s if s.starts_with("--since=") => {
                since = parse_report_since(&s["--since=".len()..])?;
            }
            "--agent" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --agent")?;
                agent_filter = Some(normalize_agent_name(v));
            }
            s if s.starts_with("--agent=") => {
                agent_filter = Some(normalize_agent_name(&s["--agent=".len()..]));
            }
            "-m" | "--by-model" => by_model = true,
            "-b" | "--bypasses" => bypasses = true,
            "-j" | "--json" => json = true,
            "--context" => context = true,
            "--cost" => cost = true,
            "--all" => all = true,
            "--probe-mcp" => {
                context = true;
                probe_mcp = true;
            }
            "--approve-mcp" => {
                i += 1;
                approve_mcp.push(
                    args.get(i)
                        .ok_or("missing value for --approve-mcp")?
                        .clone(),
                );
                context = true;
            }
            s if s.starts_with("--approve-mcp=") => {
                approve_mcp.push(s["--approve-mcp=".len()..].to_string());
                context = true;
            }
            other => return Err(format!("unknown audit option '{other}'")),
        }
        i += 1;
    }

    if cost && (by_model || bypasses || context || all) {
        return Err("--cost supports --since, --json, and --agent codex".into());
    }
    if cost
        && agent_filter
            .as_deref()
            .is_some_and(|agent| agent != "codex")
    {
        return Err("--cost supports only Codex transcripts".into());
    }

    Ok(Command::Audit(AuditOptions {
        since,
        cost,
        agent_filter,
        by_model,
        bypasses,
        json,
        context,
        probe_mcp,
        approve_mcp,
        all,
    }))
}

fn parse_export(args: &[String]) -> Result<Command, String> {
    let mut since = ReportSince::Relative(Some(7 * 86_400));
    let mut out_path: Option<String> = None;
    let mut redact = true;
    let mut anon = false;
    let mut with_text = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => return Ok(Command::Help),
            "-s" | "--since" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for -s/--since")?;
                since = parse_report_since(v)?;
            }
            s if s.starts_with("--since=") => {
                since = parse_report_since(&s["--since=".len()..])?;
            }
            "-o" | "--out" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for -o/--out")?;
                out_path = Some(v.clone());
            }
            s if s.starts_with("--out=") => {
                out_path = Some(s["--out=".len()..].to_string());
            }
            "--with-text" => with_text = true,
            "--no-redact" => (redact, with_text) = (false, true),
            "--anon" | "--hash-paths" => anon = true,
            other => return Err(format!("unknown export option '{other}'")),
        }
        i += 1;
    }

    Ok(Command::Export(ExportOptions {
        since,
        out_path: out_path.as_deref().map(expand_home_path),
        redact,
        // Shared by default: command text and paths only when asked; `--anon` wins
        anon: anon || !with_text,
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
            "--summary" => opts.summary = true,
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

fn parse_inspect(args: &[String]) -> Result<Command, String> {
    let mut path: Option<String> = None;
    for a in args {
        match a.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            other if other.starts_with('-') && other != "-" => {
                return Err(format!("unknown inspect option '{other}'"));
            }
            p => {
                if path.is_some() {
                    return Err(format!("unexpected extra argument '{p}'"));
                }
                path = Some(p.to_string());
            }
        }
    }
    let path = path.ok_or("missing report path (usage: trm inspect <report.json|->)")?;
    Ok(Command::Inspect(InspectOptions {
        path: expand_home_path(&path),
    }))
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

fn parse_search(args: &[String], grep: bool) -> Result<Command, String> {
    if args.is_empty() {
        return Err("missing search pattern (e.g. 'trm rg pattern [path]')".into());
    }
    let mut rg_args = Vec::with_capacity(args.len());
    let mut all = false;
    let mut raw = false;
    let mut block: Option<bool> = None;
    let mut max_total = None;
    let mut per_file = None;
    let mut max_chars = None;
    let mut log_stats = true;

    let mut i = 0;
    let mut passthrough_rest = false;
    let mut after_grep_flag = false;
    // The next argument is the value of a grep flag such as `-e`
    let mut grep_value_next = false;
    while i < args.len() {
        let a = args[i].as_str();
        if passthrough_rest {
            rg_args.push(args[i].clone());
            i += 1;
            continue;
        }
        let is_value = std::mem::take(&mut grep_value_next);
        grep_value_next = grep && !is_value && grep_takes_next(a);
        // After its own arguments grep reads `--max` as `--max-count`, per file and
        // with no notice, so a trm limit there is refused
        if grep && !rg_args.is_empty() && !is_value && is_trm_limit(a) {
            let flag = a.split('=').next().unwrap_or(a);
            return Err(format!(
                "{flag} is a trm limit and goes first: 'trm grep {flag} N <grep-args>'. \
                 For grep's own per-file limit use --max-count=N"
            ));
        }
        // A known flag's value is literal, even `--`: it does not end the options
        if is_value {
            after_grep_flag = false;
            rg_args.push(args[i].clone());
            i += 1;
            continue;
        }
        // After a grep flag the next argument may be its value, whatever it looks like
        if std::mem::take(&mut after_grep_flag) && a != "--" {
            after_grep_flag = a.starts_with('-');
            rg_args.push(args[i].clone());
            i += 1;
            continue;
        }
        match a {
            "--" => {
                passthrough_rest = true;
                rg_args.push(args[i].clone());
            }
            "-h" | "--help" if !grep && rg_args.is_empty() => return Ok(Command::Help),
            "--all" => all = true,
            "--raw" => raw = true,
            "--block" => block = Some(true),
            "--no-block" => block = Some(false),
            "--no-stats" => log_stats = false,
            "--max" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --max")?;
                max_total = Some(v.parse().map_err(|_| format!("invalid --max '{v}'"))?);
            }
            "--per-file" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --per-file")?;
                per_file = Some(v.parse().map_err(|_| format!("invalid --per-file '{v}'"))?);
            }
            "--max-chars" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for --max-chars")?;
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --max-chars '{v}'"))?;
                if n < 20 {
                    return Err("--max-chars must be >= 20".into());
                }
                max_chars = Some(n);
            }
            s if s.starts_with("--max=") => {
                let v = &s["--max=".len()..];
                max_total = Some(v.parse().map_err(|_| format!("invalid --max '{v}'"))?);
            }
            s if s.starts_with("--per-file=") => {
                let v = &s["--per-file=".len()..];
                per_file = Some(v.parse().map_err(|_| format!("invalid --per-file '{v}'"))?);
            }
            s if s.starts_with("--max-chars=") => {
                let v = &s["--max-chars=".len()..];
                let n: usize = v
                    .parse()
                    .map_err(|_| format!("invalid --max-chars '{v}'"))?;
                if n < 20 {
                    return Err("--max-chars must be >= 20".into());
                }
                max_chars = Some(n);
            }
            // The next argument is the pattern, even if it looks like a trm option
            "-e" | "--regexp" if !grep => {
                rg_args.push(args[i].clone());
                if let Some(pattern) = args.get(i + 1) {
                    rg_args.push(pattern.clone());
                    i += 1;
                }
            }
            _ => {
                rg_args.push(args[i].clone());
                after_grep_flag = grep && a.starts_with('-');
            }
        }
        i += 1;
    }

    if rg_args.is_empty() {
        return Err("missing search pattern".into());
    }

    Ok(Command::Search(SearchOptions {
        grep,
        rg_args,
        all,
        raw,
        block,
        max_total,
        per_file,
        max_chars,
        log_stats,
    }))
}

/// `--max N`, `--max-chars N` and their `=` forms.
pub(crate) fn is_trm_limit(arg: &str) -> bool {
    matches!(arg.split('=').next(), Some("--max" | "--max-chars"))
}

/// Long grep options that take the next argument as their value.
const GREP_VALUE_OPTIONS: &[&str] = &[
    "--after-context",
    "--before-context",
    "--binary-files",
    "--devices",
    "--directories",
    "--exclude",
    "--exclude-dir",
    "--exclude-from",
    "--file",
    "--group-separator",
    "--include",
    "--include-dir",
    "--label",
    "--max-count",
    "--regexp",
];

/// Whether grep takes the following argument as this flag's value.
fn grep_takes_next(flag: &str) -> bool {
    if flag.starts_with("--") {
        // grep accepts shortened long names. BSD grep (macOS) takes a value for
        // `--context` only after `=`; GNU grep also takes the next argument.
        return flag.len() > 2
            && !is_trm_limit(flag)
            && (GREP_VALUE_OPTIONS.iter().any(|name| name.starts_with(flag))
                || (cfg!(not(target_os = "macos")) && flag == "--context"));
    }
    // In a cluster the rest of the word is the value, if anything follows the letter
    flag.strip_prefix('-').is_some_and(|letters| {
        letters
            .find(|c| "efmABCdD".contains(c))
            .is_some_and(|at| at + 1 == letters.len())
    })
}

#[derive(Clone, Copy)]
enum AllFlagMode {
    LeadingOnly,
    GitDiff,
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
    if args.is_empty() {
        return Ok(Command::Help);
    }
    parse_exec_trim_allow_empty(program, args, all_mode, wrap)
}

fn parse_exec_trim_allow_empty<F>(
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
                    AllFlagMode::GitDiff => {
                        forwarded.is_empty() || git_subcommand(&forwarded) == Some("diff")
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

/// Whether an option before `--` is one `trm` takes for itself: it would not reach the
/// tool.
pub(crate) fn has_trm_flag(args: &[String]) -> bool {
    args.iter()
        .take_while(|a| *a != "--")
        .any(|a| matches!(a.as_str(), "--raw" | "--all" | "--no-stats"))
}

/// `git log`, `diff`, `status` and `show` switches that never take the next argument.
/// Each is checked against the installed git by a test.
const GIT_SWITCHES: &[&str] = &[
    "--abbrev",
    "--abbrev-commit",
    "--ahead-behind",
    "--all",
    "--all-match",
    "--ancestry-path",
    "--author-date-order",
    "--basic-regexp",
    "--binary",
    "--bisect",
    "--boundary",
    "--branch",
    "--branches",
    "--break-rewrites",
    "--cached",
    "--cc",
    "--check",
    "--cherry",
    "--cherry-mark",
    "--cherry-pick",
    "--children",
    "--clear-decorations",
    "--color",
    "--color-moved",
    "--color-words",
    "--column",
    "--compact-summary",
    "--cumulative",
    "--date-order",
    "--decorate",
    "--default-prefix",
    "--dense",
    "--dirstat",
    "--dirstat-by-file",
    "--exit-code",
    "--ext-diff",
    "--extended-regexp",
    "--find-copies",
    "--find-copies-harder",
    "--find-renames",
    "--first-parent",
    "--fixed-strings",
    "--follow",
    "--full-diff",
    "--full-history",
    "--full-index",
    "--function-context",
    "--graph",
    "--histogram",
    "--ignore-all-space",
    "--ignore-blank-lines",
    "--ignore-cr-at-eol",
    "--ignore-space-at-eol",
    "--ignore-space-change",
    "--ignore-submodules",
    "--ignored",
    "--indent-heuristic",
    "--invert-grep",
    "--irreversible-delete",
    "--ita-invisible-in-index",
    "--ita-visible-in-index",
    "--left-only",
    "--left-right",
    "--log-size",
    "--long",
    "--mailmap",
    "--merges",
    "--minimal",
    "--name-only",
    "--name-status",
    "--no-abbrev",
    "--no-abbrev-commit",
    "--no-ahead-behind",
    "--no-branch",
    "--no-color",
    "--no-color-moved",
    "--no-color-moved-ws",
    "--no-column",
    "--no-compact-summary",
    "--no-decorate",
    "--no-decorate-refs",
    "--no-decorate-refs-exclude",
    "--no-exit-code",
    "--no-ext-diff",
    "--no-find-copies-harder",
    "--no-follow",
    "--no-full-index",
    "--no-function-context",
    "--no-ignore-submodules",
    "--no-ignored",
    "--no-indent-heuristic",
    "--no-long",
    "--no-mailmap",
    "--no-merges",
    "--no-notes",
    "--no-null",
    "--no-patch",
    "--no-porcelain",
    "--no-prefix",
    "--no-quiet",
    "--no-relative",
    "--no-rename-empty",
    "--no-renames",
    "--no-short",
    "--no-show-stash",
    "--no-source",
    "--no-text",
    "--no-textconv",
    "--no-untracked-files",
    "--no-use-mailmap",
    "--no-verbose",
    "--no-walk",
    "--not",
    "--notes",
    "--null",
    "--numstat",
    "--oneline",
    "--parents",
    "--patch",
    "--patch-with-raw",
    "--patch-with-stat",
    "--patience",
    "--perl-regexp",
    "--pickaxe-all",
    "--pickaxe-regex",
    "--porcelain",
    "--pretty",
    "--quiet",
    "--raw",
    "--reflog",
    "--regexp-ignore-case",
    "--relative",
    "--relative-date",
    "--remotes",
    "--remove-empty",
    "--rename-empty",
    "--renames",
    "--reverse",
    "--right-only",
    "--short",
    "--shortstat",
    "--show-signature",
    "--show-stash",
    "--simplify-by-decoration",
    "--simplify-merges",
    "--source",
    "--sparse",
    "--staged",
    "--stat",
    "--submodule",
    "--summary",
    "--tags",
    "--text",
    "--textconv",
    "--topo-order",
    "--unified",
    "--untracked-files",
    "--use-mailmap",
    "--verbose",
    "--walk-reflogs",
    "--word-diff",
];

/// Common switches that cannot swallow the next argument. An unknown flag might.
/// Short ones may be bundled (`-sb`) when every letter is known, and may end in an
/// option with its value attached (`-n1`), which leaves nothing to swallow.
fn takes_no_value(program: &str, flag: &str) -> bool {
    // (switches, options whose value may be attached, long switches)
    let (letters, valued, long): (&str, &str, &[&str]) = match program {
        "git" => ("bpsuvwz", "GSUn", GIT_SWITCHES),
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
        return long.contains(&flag);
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
    let first_word = || {
        forwarded
            .iter()
            .map(String::as_str)
            .find(|a| !a.starts_with(['-', '+']))
    };
    match program {
        "git" => matches!(
            git_subcommand(forwarded),
            Some("diff" | "status" | "log" | "show")
        ),
        "cargo" => matches!(
            first_word(),
            Some("build" | "b" | "check" | "c" | "clippy" | "test" | "t" | "fmt")
        ),
        "swift" => matches!(first_word(), Some("build" | "test")),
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
    let name = flag.trim_start_matches('-');
    [
        format!("fatal: unrecognized argument: {flag}"), // git log, show
        format!("error: invalid option: {flag}"),        // git diff
        format!("error: unknown option `{name}'"),       // git status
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
        // `cargo fmt` errors are re-emitted on stdout: let them appear first
        let _ = std::io::Write::flush(&mut std::io::stdout());
        eprintln!("trm: if {flag} was meant for trm, put it first: trm {program} {flag} …");
    }
}

/// Where in `forwarded` the first trm flag is that this error text says was rejected.
pub fn rejected_flag(forwarded: &[String], stderr: &str) -> Option<usize> {
    forwarded
        .iter()
        .take_while(|a| *a != "--")
        .position(|flag| {
            matches!(flag.as_str(), "--no-stats" | "--raw" | "--all")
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
        return Some(a);
    }
    None
}

fn parse_ui(args: &[String]) -> Result<Command, String> {
    let mut since_label = None;
    let mut once = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "--once" => once = true,
            "-s" | "--since" => {
                i += 1;
                let v = args.get(i).ok_or("missing value for -s/--since")?;
                since_label = Some(v.to_lowercase());
            }
            s if s.starts_with("--since=") => {
                since_label = Some(s["--since=".len()..].to_lowercase());
            }
            other => return Err(format!("unknown ui option '{other}'")),
        }
        i += 1;
    }
    Ok(Command::Ui(UiOptions { since_label, once }))
}

/// Splits at the first `--`: options and trm flags come before it, files after.
fn split_at_double_dash(args: &[String]) -> (&[String], &[String]) {
    match args.iter().position(|a| a == "--") {
        Some(i) => (&args[..i], &args[i + 1..]),
        None => (args, &[]),
    }
}

/// The real `cat` with all its own flags; trm's are dropped.
fn native_cat(
    args: &[String],
    slice: Option<(String, Option<String>)>,
    raw_requested: bool,
) -> Command {
    let (flags, _) = split_at_double_dash(args);
    let own = flags
        .iter()
        .filter(|a| !HEAD_TAIL_TRM_FLAGS.contains(&a.as_str()))
        .cloned();
    let rest = args[flags.len()..].iter().cloned();
    Command::Native(NativeOptions {
        program: "cat",
        args: own.chain(rest).map(|a| expand_home_path(&a)).collect(),
        slice,
        raw_requested,
    })
}

/// `cat` is exact: the real tool with all its own flags. Shortening belongs to
/// `trm read`. A single file is also copied through trm to record its size.
fn parse_cat_alias(args: &[String]) -> Result<Command, String> {
    let (flags, files) = split_at_double_dash(args);
    let operands: Vec<&String> = flags
        .iter()
        .filter(|a| *a == "-" || !a.starts_with('-'))
        .chain(files)
        .collect();
    let slice = match operands[..] {
        [path] if !flags.iter().any(|a| a == "--no-stats") => Some((expand_home_path(path), None)),
        _ => None,
    };
    // cat has no option that takes a value, so these are always trm's
    let raw = flags.iter().any(|a| a == "--raw" || a == "--all");
    Ok(native_cat(args, slice, raw))
}

pub(crate) fn is_follow_flag(arg: &str) -> bool {
    arg.starts_with("--follow")
        || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains(['f', 'F']))
}

/// A form trm fully understands, so it knows which arguments are files.
struct SimpleSlice {
    /// Positions of the file operands in the arguments
    files: Vec<usize>,
    range: String,
}

/// The real tool. trm takes its own flags from the start of the command, and from
/// elsewhere only in a form it understands: anywhere else they may be an option's value.
fn native_command(
    program: &'static str,
    args: &[String],
    trm_flags: &[&str],
    simple: Option<SimpleSlice>,
) -> Result<Command, String> {
    let (flags, _) = split_at_double_dash(args);
    let is_trm = |a: &String| trm_flags.contains(&a.as_str());
    let leading = flags.iter().take_while(|a| is_trm(a)).count();
    let files = simple.as_ref().map_or(&[][..], |s| &s.files);
    let mut native = Vec::with_capacity(args.len());
    let mut log_stats = true;
    for (i, a) in args.iter().enumerate() {
        if i < flags.len() && is_trm(a) && (i < leading || simple.is_some()) {
            log_stats &= a != "--no-stats";
        } else if files.contains(&i) {
            native.push(expand_home_path(a));
        } else {
            native.push(a.clone());
        }
    }
    let slice = simple
        .as_ref()
        .filter(|s| log_stats && s.files.len() <= 1)
        .map(|s| {
            let path = s
                .files
                .first()
                .map_or("-".into(), |&i| expand_home_path(&args[i]));
            (path, Some(s.range.clone()))
        });
    Ok(Command::Native(NativeOptions {
        program,
        args: native,
        slice,
        raw_requested: false,
    }))
}

/// A plain positive number: `+8`, `-2` and `0` mean something else to head and tail.
fn line_number(s: &str) -> Option<usize> {
    s.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| s.parse().ok())
        .flatten()
        .filter(|&n| n > 0)
}

/// trm's flags on `head` and `tail`: these slices are always exact.
const HEAD_TAIL_TRM_FLAGS: &[&str] = &["--no-stats", "--raw", "--all"];

/// The form `-n N`, `-nN` or `-N` followed by files; `None` for anything else.
fn head_tail_slice(args: &[String], is_tail: bool) -> Option<SimpleSlice> {
    let (flags, _) = split_at_double_dash(args);
    let mut files = Vec::new();
    let mut count: usize = 10;
    let mut flags_iter = flags.iter().map(String::as_str).enumerate();
    while let Some((i, a)) = flags_iter.next() {
        let number = match a {
            _ if HEAD_TAIL_TRM_FLAGS.contains(&a) => continue,
            "-n" | "--lines" => flags_iter.next().map(|(_, n)| n),
            _ if a.starts_with("-n") => Some(&a[2..]),
            _ if a.starts_with('-') && a != "-" => Some(&a[1..]),
            _ => {
                files.push(i);
                continue;
            }
        };
        count = number.and_then(line_number)?;
    }
    files.extend(flags.len() + 1..args.len());
    let range = if is_tail {
        format!("tail:{count}")
    } else {
        format!("1-{count}")
    };
    Some(SimpleSlice { files, range })
}

fn parse_head_tail_alias(args: &[String], is_tail: bool) -> Result<Command, String> {
    native_command(
        if is_tail { "tail" } else { "head" },
        args,
        HEAD_TAIL_TRM_FLAGS,
        head_tail_slice(args, is_tail),
    )
}

/// `42p`, `880,960p` or `100,$p`.
fn sed_print_range(expr: &str) -> Option<LineRange> {
    let body = expr.strip_suffix('p')?;
    let (start, end) = match body.split_once(',') {
        Some((a, "$")) => (line_number(a)?, None),
        Some((a, b)) => (line_number(a)?, Some(line_number(b)?)),
        None => {
            let n = line_number(body)?;
            (n, Some(n))
        }
    };
    end.is_none_or(|end| end >= start)
        .then_some(LineRange { start, end })
}

/// The form `-n <range>p <file>`.
fn sed_slice(args: &[String]) -> Option<SimpleSlice> {
    let end = split_at_double_dash(args).0.len();
    let words: Vec<(usize, &str)> = args
        .iter()
        .map(String::as_str)
        .enumerate()
        .filter(|&(i, a)| i > end || (i < end && a != "--no-stats"))
        .collect();
    let [(_, "-n"), (_, expr), (file, path)] = words[..] else {
        return None;
    };
    // Before `--`, a word starting with `-` is an option, not the file
    if file < end && path.starts_with('-') && path != "-" {
        return None;
    }
    Some(SimpleSlice {
        files: vec![file],
        range: sed_print_range(expr)?.format(),
    })
}

fn parse_sed_alias(args: &[String]) -> Result<Command, String> {
    native_command("sed", args, &["--no-stats"], sed_slice(args))
}

/// For output saved to a file: the real tool in place of any command that would trim
/// it. Explicit selections (`read -r`, `--outline`, `rg --max`, …) are kept.
pub fn exact_for_saved_output(command: Command, args: &[String]) -> Command {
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
                && o.head.is_none()
                && o.tail.is_none()
                && o.max_lines.is_none()
                && o.max_chars.is_none()
                && !o.line_numbers =>
        {
            native("cat", std::iter::once("--".into()).chain(o.paths).collect())
        }
        Command::Search(o)
            if !o.grep
                && o.block != Some(true)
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

fn parse_report_since(input: &str) -> Result<ReportSince, String> {
    let input = input.trim();
    if let Ok(duration) = parse_duration(input) {
        return Ok(ReportSince::Relative(duration));
    }
    let timestamp = match input.as_bytes() {
        [_, _, _, _, b'-', _, _, b'-', _, _] => format!("{input}T00:00:00Z"),
        [
            _,
            _,
            _,
            _,
            b'-',
            _,
            _,
            b'-',
            _,
            _,
            b'T',
            _,
            _,
            b':',
            _,
            _,
            b':',
            _,
            _,
            b'Z',
        ] => input.to_string(),
        _ => String::new(),
    };
    crate::audit::parse_iso8601_utc(&timestamp)
        .map(ReportSince::Absolute)
        .ok_or_else(|| {
            format!(
                "invalid --since '{input}' (use e.g. 7d, all, YYYY-MM-DD, or YYYY-MM-DDTHH:MM:SSZ)"
            )
        })
}

fn parse_duration(s: &str) -> Result<Option<u64>, String> {
    let s = s.trim().to_lowercase();
    if s == "all" {
        return Ok(None);
    }
    if let Some(num) = s.strip_suffix('d') {
        let n: u64 = num.parse().map_err(|_| format!("invalid duration '{s}'"))?;
        return n
            .checked_mul(86_400)
            .map(Some)
            .ok_or_else(|| format!("invalid duration '{s}'"));
    }
    if let Some(num) = s.strip_suffix('h') {
        let n: u64 = num.parse().map_err(|_| format!("invalid duration '{s}'"))?;
        return n
            .checked_mul(3_600)
            .map(Some)
            .ok_or_else(|| format!("invalid duration '{s}'"));
    }
    if let Some(num) = s.strip_suffix('m') {
        let n: u64 = num.parse().map_err(|_| format!("invalid duration '{s}'"))?;
        return n
            .checked_mul(60)
            .map(Some)
            .ok_or_else(|| format!("invalid duration '{s}'"));
    }
    if let Some(num) = s.strip_suffix('s') {
        let n: u64 = num.parse().map_err(|_| format!("invalid duration '{s}'"))?;
        return Ok(Some(n));
    }
    Err(format!(
        "invalid duration '{s}' (use e.g. 24h, 7d, 30d, or all)"
    ))
}

#[cfg(test)]
mod tests {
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
    fn drop_in_aliases_parse_sed_head_tail_and_duration() {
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

        assert_eq!(parse_duration("all").unwrap(), None);
        assert_eq!(parse_duration("24h").unwrap(), Some(86_400));
        assert_eq!(parse_duration("7d").unwrap(), Some(7 * 86_400));
        assert!(parse_duration("5w").is_err());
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
            &["git", "log", "-1", "--merges", "--no-stats"],
            &["git", "log", "-1", "--first-parent", "--no-stats"],
            &["git", "log", "-1", "--abbrev-commit", "--no-stats"],
            &["git", "status", "--ignored", "--no-stats"],
            &["git", "diff", "--no-ext-diff", "--no-stats"],
            &["git", "log", "-1", "--no-decorate", "--no-stats"],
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

    #[test]
    fn listed_git_switches_leave_the_next_argument_alone() {
        use std::process::Stdio;

        let repo = std::env::temp_dir().join(format!("trm_git_switches_{}", std::process::id()));
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("LC_ALL", "C")
                .stdin(Stdio::null())
                .output()
                .unwrap()
        };
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.email=a@b",
                "-c",
                "user.name=a",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "x",
                "--allow-empty",
            ],
        ] {
            assert!(git(args).status.success(), "{args:?}");
        }
        // Whether git's complaint is that `flag` is not an option here
        let unknown = |stderr: &str, flag: &str| {
            let name = flag.trim_start_matches('-');
            stderr.lines().any(|line| {
                line == format!("fatal: unrecognized argument: {flag}")
                    || line == format!("error: invalid option: {flag}")
                    || line == format!("error: unknown option `{name}'")
            })
        };
        let mut wrong = Vec::new();
        for flag in GIT_SWITCHES {
            let mut accepted = false;
            for subcommand in ["log", "diff", "status", "show"] {
                // The path satisfies switches such as --follow that need one
                let out = git(&[subcommand, flag, "--trm-probe", "--", "path"]);
                let err = String::from_utf8_lossy(&out.stderr);
                // git diff answers some leftover arguments with its usage text only
                let left_over = unknown(&err, "--trm-probe")
                    || (subcommand == "diff" && err.starts_with("usage: git diff"));
                let not_here = unknown(&err, flag)
                    || err.contains(&format!("'{flag}' cannot be used together"));
                if !out.status.success() && left_over {
                    accepted = true;
                } else if out.status.success() || !not_here {
                    wrong.push(format!("git {subcommand} {flag}: {err}"));
                }
            }
            // An older git may not know a newer switch anywhere; that is harmless
            if !accepted {
                eprintln!("note: this git does not accept {flag}");
            }
        }
        let _ = std::fs::remove_dir_all(&repo);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn validates_rollout_dates_and_utc_timestamps() {
        assert_eq!(
            parse_report_since("2024-02-29").unwrap(),
            parse_report_since("2024-02-29T00:00:00Z").unwrap()
        );
        for invalid in [
            "2026-02-29",
            "2026-04-31",
            "2026-02-28T24:00:00Z",
            "2026-02-28T00:00:00+02:00",
            "2026-02-28T00:00:00Zulu",
            "é26-02-28",
            "18446744073709551615d",
        ] {
            assert!(parse_report_since(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn short_flags_work_for_stats_audit_export_and_ui() {
        let Ok(Command::Stats(st)) = parse(&s(&["stats", "-s", "24h", "-a", "-m", "-l", "-j"]))
        else {
            panic!("expected Stats");
        };
        assert_eq!(st.since, ReportSince::Relative(Some(86_400)));
        assert!(st.by_agent && st.by_model && st.by_lang && st.json);

        let Ok(Command::Audit(au)) = parse(&s(&["audit", "-s", "7d", "-m", "-b", "-j"])) else {
            panic!("expected Audit");
        };
        assert_eq!(au.since, ReportSince::Relative(Some(7 * 86_400)));
        assert!(au.by_model && au.bypasses && au.json);

        let Ok(Command::Export(ex)) = parse(&s(&["export", "-s", "24h", "-o", "out.json"])) else {
            panic!("expected Export");
        };
        assert_eq!(ex.since, ReportSince::Relative(Some(86_400)));
        assert_eq!(ex.out_path.as_deref(), Some("out.json"));
        assert!(ex.redact);

        let Ok(Command::Ui(ui)) = parse(&s(&["ui", "-s", "24h"])) else {
            panic!("expected Ui");
        };
        assert_eq!(ui.since_label.as_deref(), Some("24h"));
    }
}
