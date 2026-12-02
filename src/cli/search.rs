use super::{Command, SearchOptions};

pub(super) fn parse_search(args: &[String], grep: bool) -> Result<Command, String> {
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
