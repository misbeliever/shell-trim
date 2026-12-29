use super::{Command, expand_home_path, normalize_agent_name};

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

pub(super) fn parse_stats(args: &[String]) -> Result<Command, String> {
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

pub(super) fn parse_audit(args: &[String]) -> Result<Command, String> {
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
    if let Some(agent) = &agent_filter {
        let both = ["codex", "claude", "agy", "copilot", "pi"].contains(&agent.as_str());
        // `trm` reads no transcripts of the last three, and no rules of FreePaw. `agents` is
        // the shared `~/.agents` folder
        let one: &[&str] = if context {
            &["cursor", "agents", "repo"]
        } else {
            &["freepaw"]
        };
        if !(both || one.contains(&agent.as_str())) {
            return Err(format!(
                "unknown agent '{agent}' (expected: codex, claude, agy, copilot, pi, freepaw; with --context cursor, agents, repo instead of freepaw)"
            ));
        }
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

pub(super) fn parse_export(args: &[String]) -> Result<Command, String> {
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

pub(super) fn parse_inspect(args: &[String]) -> Result<Command, String> {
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

pub(super) fn parse_ui(args: &[String]) -> Result<Command, String> {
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
                since_label = Some(parse_ui_window(v)?);
            }
            s if s.starts_with("--since=") => {
                since_label = Some(parse_ui_window(&s["--since=".len()..])?);
            }
            other => return Err(format!("unknown ui option '{other}'")),
        }
        i += 1;
    }
    Ok(Command::Ui(UiOptions { since_label, once }))
}

/// The dashboard switches between fixed windows, so it takes no others.
fn parse_ui_window(input: &str) -> Result<String, String> {
    let label = input.trim().to_lowercase();
    let known: Vec<&str> = crate::tui::WINDOWS.iter().map(|(name, _)| *name).collect();
    if known.contains(&label.as_str()) {
        return Ok(label);
    }
    let known = known.join(", ");
    Err(format!("invalid --since '{input}' (use one of {known})"))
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
    use super::{super::parse, *};

    fn s(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_string()).collect()
    }

    #[test]
    fn parses_relative_durations() {
        assert_eq!(parse_duration("all").unwrap(), None);
        assert_eq!(parse_duration("24h").unwrap(), Some(86_400));
        assert_eq!(parse_duration("7d").unwrap(), Some(7 * 86_400));
        assert!(parse_duration("5w").is_err());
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
        for window in ["2d", "12h", "garbage", "", "2026-12-01"] {
            let error = parse(&s(&["ui", "--once", "-s", window])).unwrap_err();
            assert!(error.contains("1h, 24h, 7d, 30d, all"), "{error}");
            assert!(parse(&s(&["ui", &format!("--since={window}")])).is_err());
        }
    }
}
