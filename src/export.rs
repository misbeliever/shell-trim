use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io;
use std::path::Path;

use crate::audit;
use crate::cli::{ExportOptions, ReportSince};
use crate::config::Config;
use crate::doctor;
use crate::json::json_string as jstr;
use crate::telemetry::{self, Bucket};

pub fn run(opts: &ExportOptions) -> Result<(), String> {
    let cfg = Config::load();
    let cutoff = opts.since.cutoff(telemetry::now_secs());
    let (stats, events) = telemetry::load_report_stats(cutoff);
    let turns = crate::turn_savings::TurnSavings::collect(&events, &stats.misses);
    let audit_sum = audit::load_summary_full(cutoff, opts.since.excludes_undated());
    let agents = doctor::installed_agents();
    let home = Config::home_dir().to_string_lossy().into_owned();

    let clean_path = |s: &str| -> String {
        let base = if opts.redact {
            redact_text(s, &home)
        } else {
            s.to_string()
        };
        if opts.anon {
            anonymize_path(&base)
        } else {
            base
        }
    };
    let clean_cmd = |s: &str| -> String {
        let base = if opts.redact {
            redact_text(s, &home)
        } else {
            s.to_string()
        };
        if opts.anon {
            anonymize_cmd(&base)
        } else {
            base
        }
    };

    let mut out = String::with_capacity(8192);
    out.push_str("{\n");
    out.push_str(&format!(
        "  \"trm_version\": {},\n",
        jstr(env!("CARGO_PKG_VERSION"))
    ));
    out.push_str(&format!("  \"os\": {},\n", jstr(env::consts::OS)));
    out.push_str(&format!("  \"arch\": {},\n", jstr(env::consts::ARCH)));
    out.push_str(&format!("  \"redacted\": {},\n", opts.redact));
    out.push_str(&format!("  \"anonymized\": {},\n", opts.anon));
    match opts.since {
        ReportSince::Relative(Some(s)) => out.push_str(&format!("  \"since_secs\": {s},\n")),
        _ => out.push_str("  \"since_secs\": null,\n"),
    }

    match cutoff {
        Some(ts) => out.push_str(&format!("  \"since_cutoff_unix_secs\": {ts},\n")),
        None => out.push_str("  \"since_cutoff_unix_secs\": null,\n"),
    }

    out.push_str(&format!("  \"turn_savings\": {},\n", turns.json()));

    // Config
    out.push_str("  \"config\": {\n");
    out.push_str(&format!("    \"small_lines\": {},\n", cfg.small_lines));
    out.push_str(&format!("    \"outline_lines\": {},\n", cfg.outline_lines));
    out.push_str(&format!(
        "    \"reread_window_secs\": {},\n",
        cfg.reread_window_secs
    ));
    out.push_str(&format!("    \"outline_bytes\": {},\n", cfg.outline_bytes));
    out.push_str(&format!("    \"delta\": {},\n", cfg.delta));
    out.push_str(&format!("    \"rg_max_total\": {},\n", cfg.rg_max_total));
    out.push_str(&format!("    \"rg_per_file\": {},\n", cfg.rg_per_file));
    out.push_str(&format!("    \"rg_max_chars\": {}\n", cfg.rg_max_chars));
    out.push_str("  },\n");

    // Installed agents
    out.push_str("  \"installed_agents\": {\n");
    for (idx, (agent, status)) in agents.iter().enumerate() {
        let comma = if idx + 1 < agents.len() { "," } else { "" };
        out.push_str(&format!("    {}: {}{comma}\n", jstr(agent), jstr(status)));
    }
    out.push_str("  },\n");

    // Stats summary
    out.push_str("  \"stats\": {\n");
    out.push_str(&format!("    \"events\": {},\n", stats.events_count));
    out.push_str(&format!("    \"raw_tokens_est\": {},\n", stats.raw_tokens));
    out.push_str(&format!("    \"out_tokens_est\": {},\n", stats.out_tokens));
    out.push_str(&format!(
        "    \"gross_saved_tokens_est\": {},\n",
        stats.gross_saved
    ));
    out.push_str(&format!(
        "    \"gross_saved_pct\": {:.1},\n",
        stats.gross_pct
    ));
    out.push_str(&format!(
        "    \"net_saved_tokens_est\": {},\n",
        stats.net_saved
    ));
    out.push_str(&format!("    \"net_saved_pct\": {:.1},\n", stats.net_pct));
    out.push_str(&format!("    \"trim_misses\": {},\n", stats.misses_count));
    out.push_str(&format!(
        "    \"wasted_tokens_est\": {},\n",
        stats.wasted_tokens
    ));
    out.push_str(&format!(
        "    \"outline_drilldowns\": {},\n",
        stats.drilldowns
    ));
    out.push_str(&format!(
        "    \"large_passthroughs_count\": {},\n",
        stats.large_passthroughs.len()
    ));
    out.push_str(&format!("    \"delta_stubs\": {},\n", stats.delta_stubs));
    out.push_str(&format!(
        "    \"stub_tokens_avoided\": {},\n",
        stats.stub_tokens_avoided
    ));
    out.push_str(&format!(
        "    \"delta_raw_followups\": {},\n",
        stats.delta_raw_followups
    ));
    out.push_str("    \"by_mode\": ");
    push_buckets_json(&mut out, &stats.by_mode, 4);
    out.push_str(",\n");
    out.push_str("    \"by_agent\": ");
    push_buckets_json(&mut out, &stats.by_agent, 4);
    out.push_str(",\n");
    out.push_str("    \"by_model\": ");
    push_buckets_json(&mut out, &stats.by_model, 4);
    out.push_str(",\n");
    out.push_str("    \"by_lang\": ");
    push_buckets_json(&mut out, &stats.by_lang, 4);
    out.push('\n');
    out.push_str("  },\n");

    // Audit summary
    out.push_str("  \"audit\": {\n");
    out.push_str(&format!(
        "    \"files_scanned\": {},\n",
        audit_sum.files_scanned
    ));
    out.push_str(&format!("    \"adopted\": {},\n", audit_sum.adopted));
    out.push_str(&format!("    \"bypasses\": {},\n", audit_sum.bypasses));
    out.push_str(&format!(
        "    \"adoption_pct\": {:.1},\n",
        audit_sum.adoption_pct
    ));
    out.push_str(&format!("    \"piped\": {},\n", audit_sum.piped.json()));
    out.push_str(&format!("    \"git_checks\": {},\n", audit_sum.git_checks));
    out.push_str(&format!("    \"exact\": {},\n", audit_sum.exact));
    out.push_str("    \"by_agent\": ");
    push_audit_rows_json(&mut out, &audit_sum.by_agent, 4);
    out.push_str(",\n");
    out.push_str("    \"by_model\": ");
    push_audit_rows_json(&mut out, &audit_sum.by_model, 4);
    out.push('\n');
    out.push_str("  },\n");

    out.push_str("  \"runner_candidates\": {");
    for (idx, (name, count)) in audit_sum.runner_candidates.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        out.push_str(&format!("{}: {count}", jstr(name)));
    }
    out.push_str("},\n");

    // Full untruncated trim misses
    out.push_str("  \"misses\": [\n");
    for (idx, m) in stats.misses.iter().enumerate() {
        let comma = if idx + 1 < stats.misses.len() {
            ","
        } else {
            ""
        };
        let path = clean_path(&m.path);
        out.push_str(&format!("    {}{comma}\n", m.json(&path)));
    }
    out.push_str("  ],\n");

    // Full untruncated bypassed legacy commands
    out.push_str("  \"bypasses\": [\n");
    for (idx, b) in audit_sum.bypass_samples.iter().enumerate() {
        let comma = if idx + 1 < audit_sum.bypass_samples.len() {
            ","
        } else {
            ""
        };
        let ts_val = match b.ts {
            Some(t) => t.to_string(),
            None => "null".to_string(),
        };
        out.push_str(&format!(
            "    {{\"ts\": {}, \"agent\": {}, \"model\": {}, \"kind\": {}, \"cmd\": {}}}{comma}\n",
            ts_val,
            jstr(&b.agent),
            jstr(&b.model),
            jstr(b.kind),
            jstr(&clean_cmd(&b.cmd)),
        ));
    }
    out.push_str("  ],\n");

    out.push_str("  \"repeated_operations\": [");
    for (idx, op) in telemetry::repeated_operations(&events).iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        let label = clean_path(op.path);
        let suggestion = op.suggestion.map_or_else(|| "null".to_string(), jstr);
        out.push_str(&format!(
            "{{\"cmd\": {}, \"path\": {}, \"match_kind\": {}, \"calls\": {}, \"out_tokens_est\": {}, \"explicit_raw\": {}, \"explicit_all\": {}, \"automatic_passthroughs\": {}, \"suggestion\": {suggestion}}}",
            jstr(op.cmd), jstr(&label), jstr(op.match_kind), op.calls, op.out_tokens,
            op.explicit_raw, op.explicit_all, op.automatic_passthroughs
        ));
    }
    out.push_str("],\n");

    // Large auto passthroughs (>= 300 tok, non-slice) — potential missed trimming opportunities
    out.push_str("  \"large_passthroughs\": [\n");
    for (idx, lp) in stats.large_passthroughs.iter().enumerate() {
        let comma = if idx + 1 < stats.large_passthroughs.len() {
            ","
        } else {
            ""
        };
        out.push_str(&format!(
            "    {{\"ts\": {}, \"agent\": {}, \"model\": {}, \"cmd\": {}, \"lang\": {}, \"path\": {}, \"total_lines\": {}, \"raw_tokens_est\": {}}}{comma}\n",
            lp.ts,
            jstr(&lp.agent),
            jstr(&lp.model_key),
            jstr(&lp.cmd),
            jstr(&lp.lang),
            jstr(&clean_path(&lp.path)),
            lp.total_lines,
            lp.raw_tokens,
        ));
    }
    out.push_str("  ]\n");
    out.push_str("}\n");

    if let Some(ref path) = opts.out_path {
        let written = if opts.anon {
            fs::write(path, out.as_bytes())
        } else {
            write_owner_only(path, out.as_bytes())
        };
        written.map_err(|e| format!("cannot write '{path}': {e}"))?;
        eprintln!(
            "Exported {} misses, {} bypasses, and {} large passthroughs to {path}",
            stats.misses.len(),
            audit_sum.bypass_samples.len(),
            stats.large_passthroughs.len()
        );
    } else {
        crate::output::write(out.as_bytes())?;
    }
    if !opts.anon {
        eprintln!(
            "trm export: this report contains command text and paths; review it before sharing"
        );
    }

    Ok(())
}

/// A report with command text may hold secrets, so it goes into a new owner-only
/// file that replaces the old one: anyone who had that open keeps the old contents.
fn write_owner_only(path: &str, contents: &[u8]) -> io::Result<()> {
    // Devices, pipes and the caller's own descriptors cannot be replaced
    let descriptor = matches!(path, "/dev/stdout" | "/dev/stderr")
        || path.starts_with("/dev/fd/")
        || path.starts_with("/proc/");
    if descriptor || fs::metadata(path).is_ok_and(|meta| !meta.is_file()) {
        return fs::write(path, contents);
    }
    crate::install::atomic_write_mode(Path::new(path), contents, 0o600)
}

fn push_buckets_json(out: &mut String, map: &BTreeMap<String, Bucket>, indent: usize) {
    if map.is_empty() {
        out.push_str("{}");
        return;
    }
    let pad = " ".repeat(indent);
    let inner = " ".repeat(indent + 2);
    out.push_str("{\n");
    let len = map.len();
    for (idx, (k, b)) in map.iter().enumerate() {
        let comma = if idx + 1 < len { "," } else { "" };
        out.push_str(&format!("{inner}{}: {}{comma}\n", jstr(k), b.json()));
    }
    out.push_str(&format!("{pad}}}"));
}

fn push_audit_rows_json(out: &mut String, rows: &[(String, usize, usize, f64)], indent: usize) {
    if rows.is_empty() {
        out.push_str("[]");
        return;
    }
    let pad = " ".repeat(indent);
    let inner = " ".repeat(indent + 2);
    out.push_str("[\n");
    for (idx, (name, adopted, total, pct)) in rows.iter().enumerate() {
        let comma = if idx + 1 < rows.len() { "," } else { "" };
        out.push_str(&format!(
            "{inner}{{\"name\": {}, \"adopted\": {}, \"total\": {}, \"adoption_pct\": {:.1}}}{comma}\n",
            jstr(name),
            adopted,
            total,
            pct
        ));
    }
    out.push_str(&format!("{pad}]"));
}

/// Redacts `$HOME` prefixes and common inline secret patterns (Bearer tokens, API keys,
/// and assignments such as `*_KEY=...` / `TOKEN=...` / `PGPASSWORD=...`) for safe report sharing.
pub(crate) fn redact_text(input: &str, home: &str) -> String {
    let mut s = if !home.is_empty() && home != "/" && home != "." {
        input.replace(home, "~")
    } else {
        input.to_string()
    };

    // Mask `Bearer <token>`
    s = redact_after_marker(&s, "Bearer ");
    // Mask known token prefixes
    for prefix in [
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "AIza",
    ] {
        s = redact_prefixed_token(&s, prefix, 12);
    }
    // Mask `KEY=...` / `TOKEN=...` / `SECRET=...` / `PASSWORD=...`
    s = redact_env_assignments(&s);
    s
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=')
}

fn redact_after_marker(s: &str, marker: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(idx) = rest.find(marker) {
        out.push_str(&rest[..idx + marker.len()]);
        let after = &rest[idx + marker.len()..];
        let tok_len = after.bytes().take_while(|&b| is_token_char(b)).count();
        if tok_len >= 8 {
            out.push_str("[REDACTED]");
            rest = &after[tok_len..];
        } else {
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn redact_prefixed_token(s: &str, prefix: &str, min_tail: usize) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(idx) = rest.find(prefix) {
        let prev_ok = idx == 0 || !rest.as_bytes()[idx - 1].is_ascii_alphanumeric();
        let after = &rest[idx + prefix.len()..];
        let tail_len = after.bytes().take_while(|&b| is_token_char(b)).count();
        if prev_ok && tail_len >= min_tail {
            out.push_str(&rest[..idx]);
            out.push_str("[REDACTED]");
            rest = &after[tail_len..];
        } else {
            out.push_str(&rest[..idx + prefix.len()]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Masks the values of assignments to secret names, each up to the end of its shell word:
/// the shell joins the parts of `'it'\''s'` and `ab"c d"`.
fn redact_env_assignments(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let len = bytes.len();
    // The quote that is open here
    let mut quote = None;
    let mut i = 0;

    while i < len {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &s[start..i];
            out.push_str(ident);
            if bytes.get(i) != Some(&b'=') || !is_secret_env_name(ident) {
                continue;
            }
            out.push('=');
            i += 1;
            let around = quote;
            let ends_word = |b: u8| b.is_ascii_whitespace() || matches!(b, b';' | b'&' | b'|');
            // A quote at the start of a value belongs to it, unless the word ends there
            if matches!(bytes.get(i), Some(b'\'' | b'"'))
                && !bytes.get(i + 1).is_none_or(|&b| ends_word(b))
            {
                quote = None;
            }
            let value_start = i;
            while i < len && !(quote.is_none() && ends_word(bytes[i])) {
                i += quoted_step(&bytes[i..], &mut quote);
            }
            // The step over an escaped character can end within it, or past the end
            i = i.min(len);
            while !s.is_char_boundary(i) {
                i += 1;
            }
            // The quotes around the value stay, or the one that closes the whole assignment
            let value = &s[value_start..i];
            let enclosed =
                |q: &char| value.len() > 1 && value.starts_with(*q) && value.ends_with(*q);
            if let Some(q) = ['"', '\''].into_iter().find(enclosed) {
                let mask = if value.len() > 2 { "[REDACTED]" } else { "" };
                out.push_str(&format!("{q}{mask}{q}"));
            } else if let Some(q) = around.map(char::from).filter(|q| value.ends_with(*q)) {
                let mask = if value.len() > 1 { "[REDACTED]" } else { "" };
                out.push_str(&format!("{mask}{q}"));
            } else if !value.is_empty() {
                out.push_str("[REDACTED]");
            }
        } else {
            let step = quoted_step(&bytes[i..], &mut quote);
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            // An escaped quote opens or closes nothing. A name may follow another backslash
            if step == 2
                && let Some(&next @ (b'\'' | b'"' | b'\\')) = bytes.get(i)
            {
                out.push(next as char);
                i += 1;
            }
        }
    }
    out
}

/// Follows the quotes of the shell over the next byte, or two if the first one escapes the
/// second. Says how many.
fn quoted_step(rest: &[u8], quote: &mut Option<u8>) -> usize {
    match (*quote, rest[0]) {
        (open, b'\\') if open != Some(b'\'') => return 2,
        (None, b @ (b'\'' | b'"')) => *quote = Some(b),
        (Some(open), b) if open == b => *quote = None,
        _ => {}
    }
    1
}

/// Names such as `PGPASSWORD`, `MYSQL_PWD`, `apiKey` or plain `TOKEN`. One too many does less
/// harm in a report than one too few.
fn is_secret_env_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    // The current and the previous folder of the shell
    if matches!(upper.as_str(), "PWD" | "OLDPWD") {
        return false;
    }
    [
        "PASSWORD",
        "PASSWD",
        "PASSPHRASE",
        "PWD",
        "TOKEN",
        "SECRET",
        "APIKEY",
    ]
    .iter()
    .any(|end| upper.ends_with(end))
        || ["KEY", "PASS"].iter().any(|end| {
            upper
                .strip_suffix(end)
                .is_some_and(|before| before.is_empty() || before.ends_with('_'))
        })
}

fn fnv1a_hex8(s: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:08x}", (hash >> 32) ^ (hash & 0xffff_ffff))
}

pub(crate) fn anonymize_path(path: &str) -> String {
    // Labels of trm's own, not names of files
    if matches!(path, "<stdin>" | "rg" | "grep" | "ls" | "find")
        || path.starts_with("git:")
        || path.starts_with("pipe:")
    {
        return path.to_string();
    }
    if let Some((kind, _)) = path.split_once(':')
        && matches!(kind, "rg" | "ls" | "find" | "cargo" | "swift" | "swiftc")
    {
        return format!("{kind}:{}", fnv1a_hex8(path));
    }
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        // Any other suffix is part of the private file name
        .filter(|e| is_known_extension(e))
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    let dir_part = std::path::Path::new(path)
        .parent()
        .and_then(|p| p.to_str())
        .unwrap_or("");
    let file_hash = fnv1a_hex8(path);
    if dir_part.is_empty() || dir_part == "." {
        format!("file_{file_hash}{ext}")
    } else {
        let dir_hash = fnv1a_hex8(dir_part);
        format!("repo_{dir_hash}/file_{file_hash}{ext}")
    }
}

fn is_known_extension(ext: &str) -> bool {
    "bash c cc cjs conf cpp cs css csv cts cxx env fish go h hh hpp html java js json jsonc jsonl \
     jsx kt kts lock log m markdown md mdx mjs mm mts pl py pyi pyw rb rs sh sql swift toml ts tsx \
     txt xml yaml yml zsh"
        .split_whitespace()
        .any(|known| known == ext)
}

fn is_known_command(name: &str) -> bool {
    "awk bash cargo cat cd cp curl cut diff docker echo egrep fd fgrep find git go grep head \
     jq kubectl less ls make mkdir mv node npm npx pnpm pytest python python3 rg rm sed sh sort \
     swift swiftc tail tee touch tr tree trm uniq wc xargs xcodebuild yarn zsh"
        .split_whitespace()
        .any(|known| known == name)
}

fn is_safe_subcommand(cmd: &str, tok: &str) -> bool {
    match cmd {
        "git" => matches!(
            tok,
            "status"
                | "diff"
                | "log"
                | "show"
                | "branch"
                | "tag"
                | "stash"
                | "fetch"
                | "pull"
                | "push"
                | "commit"
                | "add"
                | "checkout"
                | "switch"
                | "restore"
                | "merge"
                | "rebase"
                | "reset"
                | "rev-parse"
                | "ls-files"
                | "grep"
                | "blame"
        ),
        "cargo" => matches!(
            tok,
            "build"
                | "check"
                | "test"
                | "clippy"
                | "fmt"
                | "run"
                | "bench"
                | "doc"
                | "clean"
                | "update"
                | "tree"
                | "metadata"
        ),
        "swift" => matches!(tok, "build" | "test" | "run" | "package" | "format"),
        "trm" => matches!(
            tok,
            "read"
                | "cat"
                | "head"
                | "tail"
                | "sed"
                | "rg"
                | "grep"
                | "git"
                | "ls"
                | "find"
                | "cargo"
                | "swift"
                | "swiftc"
                | "pipe"
                | "stats"
                | "audit"
                | "export"
                | "inspect"
                | "ui"
                | "doctor"
                | "install"
                | "uninstall"
                | "hook"
        ),
        _ => false,
    }
}

pub(crate) fn anonymize_cmd(cmd: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut current_cmd: Option<String> = None;
    let mut has_subcmd = false;

    for raw_tok in cmd.split_whitespace() {
        // Past a quote, escape, substitution or heredoc, words cannot be told apart
        // from their contents, so nothing after it is kept
        if raw_tok.contains(['"', '\'', '\\', '`'])
            || raw_tok.contains("$(")
            || raw_tok.contains("<<")
        {
            if current_cmd.is_none() {
                out.push("cmd".to_string());
            }
            break;
        }

        if matches!(raw_tok, "&&" | "||" | ";" | "|") {
            if !out.is_empty()
                && !matches!(
                    out.last().map(|s| s.as_str()),
                    Some("&&" | "||" | ";" | "|")
                )
            {
                out.push(raw_tok.to_string());
            }
            current_cmd = None;
            has_subcmd = false;
            continue;
        }

        let tok = raw_tok;

        // Skip leading env assignments (KEY=val) before the command token
        if current_cmd.is_none() {
            if let Some(eq) = tok.find('=')
                && eq > 0
                && tok[..eq]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                continue;
            }
            let base = if tok.contains('/') {
                std::path::Path::new(tok)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("cmd")
            } else {
                tok
            };
            // A script or unknown program name can itself be private
            let clean = if is_known_command(base) {
                base.to_string()
            } else {
                "cmd".to_string()
            };
            out.push(clean.clone());
            current_cmd = Some(clean);
            has_subcmd = false;
            continue;
        }

        if !has_subcmd
            && let Some(ref c) = current_cmd
            && is_safe_subcommand(c, tok)
        {
            out.push(tok.to_string());
            has_subcmd = true;
        }
        // Everything else is omitted, flags included: `-Afoo`, or any word after `--`,
        // can be a search pattern or file name
    }

    while matches!(
        out.last().map(|s| s.as_str()),
        Some("&&" | "||" | ";" | "|")
    ) {
        out.pop();
    }

    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_home_and_inline_secrets() {
        let input = "OPENAI_API_KEY=sk-1234567890abcdef curl -H 'Authorization: Bearer tok_abcdefgh1234' /Users/alice/app";
        let out = redact_text(input, "/Users/alice");
        assert!(out.contains("OPENAI_API_KEY=[REDACTED]"), "got: {out}");
        assert!(out.contains("Bearer [REDACTED]"), "got: {out}");
        assert!(out.contains("~/app"), "got: {out}");
        assert!(!out.contains("1234567890"), "leaked key: {out}");
        assert!(!out.contains("/Users/alice"), "leaked home: {out}");
    }

    #[test]
    fn redacts_every_common_name_of_a_secret() {
        for name in [
            "PGPASSWORD",
            "PASSWORD",
            "MYSQL_PWD",
            "TOKEN",
            "GITHUB_TOKEN",
            "SECRET",
            "KEY",
            "api_key",
            "apiKey",
            "DB_PASS",
            "GPG_PASSPHRASE",
            "--password",
            "--client-secret",
        ] {
            for (value, shown) in [
                ("hunter2", "[REDACTED]"),
                ("\"hunter2 x\"", "\"[REDACTED]\""),
                ("'hunter2 x'", "'[REDACTED]'"),
                (r#""a\"hunter2""#, "\"[REDACTED]\""),
                (r"a\ hunter2", "[REDACTED]"),
                (r"hunter2\", "[REDACTED]"),
                (r"\éhunter2", "[REDACTED]"),
                // The shell joins these parts to one word
                (r"'it'\''s-hunter2 x'", "'[REDACTED]'"),
                (r#"ab"hunter2 x""#, "[REDACTED]"),
                (r#""a"'hunter2 x'b"#, "[REDACTED]"),
                ("''", "''"),
            ] {
                assert_eq!(
                    redact_text(&format!("{name}={value}"), ""),
                    format!("{name}={shown}")
                );
            }
            let rest = redact_text(&format!("{name}=hunter2 rg foo src; ls"), "");
            assert_eq!(rest, format!("{name}=[REDACTED] rg foo src; ls"));
            // The assignment itself is in quotes
            for (command, shown) in [
                ("rg \"NAME=hunter2\" src", "rg \"NAME=[REDACTED]\" src"),
                ("rg \"NAME=\" src", "rg \"NAME=\" src"),
                ("rg 'NAME=hunter2 x' src", "rg 'NAME=[REDACTED]' src"),
                ("x \"NAME=hunter2\"3 y", "x \"NAME=[REDACTED] y"),
                (r"x 'NAME=it'\''s hunter2' y", "x 'NAME=[REDACTED]' y"),
                (
                    r#"x "$(NAME="hunter2 x" y)" z"#,
                    r#"x "$(NAME="[REDACTED]" y)" z"#,
                ),
                (
                    r#"x "it's \"" NAME=hunter2 y"#,
                    r#"x "it's \"" NAME=[REDACTED] y"#,
                ),
            ] {
                let (command, shown) = (command.replace("NAME", name), shown.replace("NAME", name));
                assert_eq!(redact_text(&command, ""), shown);
            }
        }
        for plain in [
            "PWD=/tmp",
            "OLDPWD=/tmp",
            "monkey=1",
            "max_tokens=5",
            "bypass=1",
        ] {
            assert_eq!(redact_text(plain, ""), plain);
        }
    }

    #[test]
    fn anonymizes_paths_deterministically_keeping_extensions() {
        let p = "/Users/alice/secret-project/src/auth.rs";
        let a1 = anonymize_path(p);
        let a2 = anonymize_path(p);
        assert_eq!(a1, a2);
        assert!(a1.starts_with("repo_"));
        assert!(a1.ends_with(".rs"));
        assert!(!a1.contains("secret-project"));
        assert!(!a1.contains("auth"));
        for label in ["git:diff", "rg", "grep", "ls", "find", "<stdin>"] {
            assert_eq!(anonymize_path(label), label);
        }
    }

    #[test]
    fn anonymizes_commands_omitting_filenames_and_search_terms() {
        for (command, kept) in [
            ("cat roadmap-private.md", "cat"),
            ("cat /Users/alice/secret/src/auth.rs", "cat"),
            ("rg -n -i internal-client-name src/secret.rs", "rg"),
            ("rg --glob=secret* -l \"internal client\" .", "rg"),
            // A flag-shaped word can be a search pattern or file name
            ("grep -- --private-project-id sample.txt", "grep"),
            ("grep -Afoo sample.txt", "grep"),
            ("git status -s", "git status"),
            ("git diff --stat src/private.rs", "git diff"),
            (
                "SECRET=tok123 cd /Users/alice/repo && cat roadmap-private.md",
                "cd && cat",
            ),
            // Unknown command names and anything from a quote or heredoc on are dropped
            ("./deploy-acme.sh -x --acme", "cmd"),
            (r#"PASSWORD="a b" cat x"#, "cmd"),
            (r#"rg -n "a && secret" x"#, "rg"),
            ("cat <<EOF && secret\nbody", "cat"),
            ("trm read -r 1-50 roadmap-private.md", "trm read"),
        ] {
            assert_eq!(anonymize_cmd(command), kept, "{command}");
        }
        assert!(!anonymize_path("cargo:--config=a.private").contains("private"));
        for path in ["roadmap.private-suffix", "/a/b/notes.acme", "x.rs.acme"] {
            let anon = anonymize_path(path);
            assert!(!anon.contains('.'), "{path} -> {anon}");
        }
        assert!(anonymize_path("/a/Notes.MD").ends_with(".md"));
    }
}
