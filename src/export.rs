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

/// Redacts `$HOME` prefixes and common secrets for safe report sharing: tokens with a known
/// start, passwords in URLs, and values given to names such as `PGPASSWORD` or `--api-key`.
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
        "sk_live_",
        "ghp_",
        "gho_",
        "ghs_",
        "ghu_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "xapp-",
        "AIza",
    ] {
        s = redact_prefixed_token(&s, prefix, 12);
    }
    // Longer than names such as `npm_config_registry` and `hf_hub_download`
    for prefix in ["npm_", "hf_"] {
        s = redact_prefixed_token(&s, prefix, 30);
    }
    s = redact_url_passwords(&s);
    redact_named_secrets(&s)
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
            out.push_str(MASK);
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
            out.push_str(MASK);
            rest = &after[tail_len..];
        } else {
            out.push_str(&rest[..idx + prefix.len()]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

const MASK: &str = "[REDACTED]";

/// Masks the password in `https://user:password@host`.
fn redact_url_passwords(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    // Up to here `s` is written
    let mut done = 0;
    // The end of the text without blanks that holds the URL, and the last `@` in it
    let (mut word_end, mut last_at) = (0, None);
    while let Some(found) = s[done..].find("://") {
        let start = done + found + 3;
        if start >= word_end {
            word_end = start
                + s[start..]
                    .find(char::is_whitespace)
                    .unwrap_or(s.len() - start);
            last_at = s[start..word_end].rfind('@').map(|at| start + at);
        }
        let is_scheme = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
        let opener = s[done..start - 3]
            .trim_end_matches(is_scheme)
            .chars()
            .last();
        let quote = s[start..word_end]
            .find(['"', '\'', '`'])
            .map(|at| start + at);
        let end = quote.unwrap_or(word_end);
        // Another quote than the one before the URL belongs to it: `"db://bob:it's@host"`
        let ended = quote.is_some_and(|at| s[at..].chars().next() == opener);
        let host = |colon: usize| {
            let near = s[colon..end].rfind('@').map(|at| colon + at);
            near.or(last_at.filter(|at| !ended && *at > colon))
        };
        let colon = s[start..end].find(':').map(|at| start + at);
        let password = last_at
            .and(colon)
            .and_then(|colon| Some((colon, host(colon)?)));
        if let Some((colon, host)) = password {
            out.push_str(&s[done..=colon]);
            out.push_str(MASK);
            done = host;
        } else {
            let next = if last_at.is_none() { word_end } else { start };
            out.push_str(&s[done..next]);
            done = next;
        }
    }
    out.push_str(&s[done..]);
    out
}

/// Masks the values that secret names are given, each up to the end of its shell word: the
/// shell joins the parts of `'it'\''s'` and `ab"c d"`. Where that end is not certain, all
/// that follows is masked.
fn redact_named_secrets(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let len = bytes.len();
    // The quote that is open here
    let mut quote = None;
    // Whether `quote` can be wrong: in a comment or heredoc an apostrophe is no quote, and
    // `$(…)` in quotes has its own
    let mut unsure = false;
    let mut i = 0;

    while i < len {
        if !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
            let start = i;
            unsure |= misleads(&bytes[i..], quote, i == 0 || !is_word_part(bytes[i - 1]));
            let step = quoted_step(&bytes[i..], &mut quote);
            // An escaped quote opens or closes nothing. A name may follow another backslash
            let escaped = bytes.get(i + 1).filter(|_| step == 2);
            i += match escaped {
                Some(b'\'' | b'"' | b'\\') => 2,
                _ => s[i..].chars().next().map_or(1, char::len_utf8),
            };
            out.push_str(&s[start..i]);
            continue;
        }
        let start = i;
        while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        let secret = secret_value(s, start, i);
        while secret.as_ref().is_some_and(|secret| i < secret.start) {
            i += quoted_step(&bytes[i..], &mut quote);
        }
        out.push_str(&s[start..i]);
        let Some(secret) = secret.filter(|_| i < len) else {
            continue;
        };

        let value_start = i;
        let around = quote;
        let ends_word = |b: u8| is_blank(b) || matches!(b, b';' | b'&' | b'|');
        // One that opens the value, and not one that closes the whole assignment
        let own_quote =
            matches!(bytes[i], b'\'' | b'"') && !bytes.get(i + 1).is_none_or(|&b| ends_word(b));
        unsure |= secret.to_end || around.is_some() && own_quote;
        // An array, a type such as `&str`, or a block of YAML
        unsure |= bytes[i] == b'(' || is_blank(bytes[i - 1]) && b"&|>".contains(&bytes[i]);
        while i < len && !(quote.is_none() && ends_word(bytes[i])) {
            unsure |= matches!(bytes[i], b'$' | b'`') && !is_plain_variable(&bytes[i..]);
            i += quoted_step(&bytes[i..], &mut quote);
        }
        // `Authorization: Basic …` without quotes, and `token: str = …`
        let word = s.get(value_start..i).unwrap_or_default();
        let scheme = ["basic", "bearer", "digest", "token"];
        unsure |= scheme.iter().any(|name| word.eq_ignore_ascii_case(name));
        unsure |= bytes.get(skip_blanks(bytes, i)) == Some(&b'=');
        if unsure {
            out.push_str(MASK);
            return out;
        }
        // The step over an escaped character can end within it, or past the end
        i = i.min(len);
        while !s.is_char_boundary(i) {
            i += 1;
        }
        // The quotes around the value stay, or the one that closes the whole assignment
        let value = &s[value_start..i];
        let enclosed = |q: &char| value.len() > 1 && value.starts_with(*q) && value.ends_with(*q);
        if let Some(q) = ['"', '\''].into_iter().find(enclosed) {
            let mask = if value.len() > 2 { MASK } else { "" };
            out.push_str(&format!("{q}{mask}{q}"));
        } else if let Some(q) = around.map(char::from).filter(|q| value.ends_with(*q)) {
            let mask = if value.len() > 1 { MASK } else { "" };
            out.push_str(&format!("{mask}{q}"));
        } else if !value.is_empty() {
            out.push_str(MASK);
        }
    }
    out
}

fn is_blank(b: u8) -> bool {
    b.is_ascii_whitespace()
}

/// Goes on after blanks and joined lines.
fn skip_blanks(bytes: &[u8], mut at: usize) -> usize {
    while let Some(rest) = bytes.get(at..).filter(|rest| !rest.is_empty()) {
        at += match rest {
            [b, ..] if is_blank(*b) => 1,
            [b'\\', b'\n', ..] => 2,
            [b'\\', b'\r', b'\n', ..] => 3,
            _ => break,
        };
    }
    at
}

/// Whether a `#` after this belongs to a word and starts no comment.
fn is_word_part(b: u8) -> bool {
    !is_blank(b) && !matches!(b, b';' | b'&' | b'|' | b'(' | b')' | b'`')
}

/// Whether what begins here can hold quotes that do not count, or count on their own.
fn misleads(rest: &[u8], quote: Option<u8>, starts_word: bool) -> bool {
    match quote {
        None => {
            rest.starts_with(b"$'") || rest.starts_with(b"<<") || starts_word && rest[0] == b'#'
        }
        Some(b'"') => rest[0] == b'`' || rest.starts_with(b"$(") || rest.starts_with(b"${"),
        Some(_) => false,
    }
}

/// Whether the `$` here is that of `$NAME` or stands alone.
fn is_plain_variable(rest: &[u8]) -> bool {
    rest[0] == b'$' && !matches!(rest.get(1), Some(b'(' | b'{' | b'\'' | b'"'))
}

/// The value that a secret name is given.
struct SecretValue {
    start: usize,
    /// It is not known which of the words that follow is the value
    to_end: bool,
}

/// The value given to the name at `start..end`, if it is a secret: `NAME=…`, `name: …`,
/// `"name": …`, `["name"] = …`, `--name …`, `set NAME …`, or `user:password` after `-u`.
fn secret_value(s: &str, start: usize, end: usize) -> Option<SecretValue> {
    let bytes = s.as_bytes();
    let name = &s[start..end];
    let value = |start| {
        Some(SecretValue {
            start,
            to_end: false,
        })
    };
    // With the dashes before it and other parts, such as `--db.password`
    let option = || {
        let in_word = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
        let before = bytes[..start].iter().rposition(|b| !in_word(b));
        &s[before.map_or(0, |at| at + 1)..end]
    };
    let has_colon = |from: usize| {
        let word = s[from..].split(char::is_whitespace).next();
        word.is_some_and(|word| word.contains(':'))
    };
    // The `n` of `\n` in a string is not part of the name
    let escaped = start > 0 && bytes[start - 1] == b'\\' && name.starts_with(['n', 'r', 't']);
    let secret = is_secret_name(name) || escaped && is_secret_name(&name[1..]);

    let next = skip_blanks(bytes, end);
    if next > end && next < bytes.len() {
        if secret {
            let word = s[..start].rfind(char::is_whitespace).unwrap_or(0);
            if s[..word].trim_end().ends_with(" set") {
                return Some(SecretValue {
                    start: next,
                    to_end: true,
                });
            }
        }
        if !b"-|&;<>)".contains(&bytes[next]) {
            let word = option();
            let short = word.strip_prefix('-').is_some_and(|flags| {
                flags.ends_with('u') && flags.bytes().all(|b| b.is_ascii_alphabetic())
            });
            if secret && word.starts_with("--") || (short || word == "--user") && has_colon(next) {
                return value(next);
            }
        }
    }
    // `-ubob:password`, `-u'bob:password'` and `--user=bob:password`
    let attached = name.starts_with('u')
        && bytes[..start].ends_with(b"-")
        && (start == 1 || is_blank(bytes[start - 2]))
        && has_colon(end);
    if attached {
        return value(end);
    }
    let rest = &bytes[end..];
    if name == "user" && rest.starts_with(b"=") && option() == "--user" && has_colon(end + 1) {
        return value(end + 1);
    }
    if !secret {
        return None;
    }
    if rest.starts_with(b"=") || rest.starts_with(b"+=") {
        return value(end + if rest[0] == b'+' { 2 } else { 1 });
    }
    // The quote that ends the name, itself escaped in a string, or in one in another
    let mut at = end + rest.iter().take_while(|b| **b == b'\\').count();
    let quoted = matches!(bytes.get(at), Some(b'"' | b'\''));
    at += usize::from(quoted);
    if bytes.get(at) == Some(&b']') && (quoted || bytes.get(at + 1) == Some(&b'=')) {
        at += 1;
    }
    at = skip_blanks(bytes, at);
    let after = match bytes.get(at..)? {
        // `Token::new`
        [b':', b':', ..] => return None,
        [b'=', b'=', b'=', ..] | [b'!', b'=', b'=', ..] => 3,
        [b':' | b'=' | b'!', b'=', ..] | [b'=', b'>', ..] => 2,
        [b':' | b'=', ..] => 1,
        // `["--token", "…"]`
        [b',', ..] if quoted && option().starts_with("--") => 1,
        _ => return None,
    };
    value(skip_blanks(bytes, at + after))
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
fn is_secret_name(name: &str) -> bool {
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
        "SECRETKEY",
        "ACCESSKEY",
        "SSHPASS",
        "AUTHORIZATION",
        "COOKIE",
    ]
    .iter()
    .any(|end| upper.ends_with(end))
        || ["KEY", "PASS"].iter().any(|end| {
            // A word of its own: `KEY`, `API_KEY` and `accountKey`, but not `monkey`
            upper.strip_suffix(end).is_some_and(|before| {
                let at = before.len();
                let camel = name.as_bytes()[at].is_ascii_uppercase()
                    && name[..at].ends_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit());
                before.is_empty() || before.ends_with('_') || camel
            })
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
        assert!(
            out.contains("Authorization: [REDACTED]' ~/app"),
            "got: {out}"
        );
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
                (r#"x "$(NAME="hunter2 x" y)" z"#, r#"x "$(NAME=[REDACTED]"#),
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
    fn redacts_secrets_in_options_json_headers_and_urls() {
        for (command, shown) in [
            ("x --password hunter2 y", "x --password [REDACTED] y"),
            ("x --api-key 'hunter2 x' y", "x --api-key '[REDACTED]' y"),
            ("curl -u bob:hunter2 y", "curl -u [REDACTED] y"),
            ("curl --user bob:hunter2 y", "curl --user [REDACTED] y"),
            (
                "curl -H 'X-Api-Key: hunter2' y",
                "curl -H 'X-Api-Key: [REDACTED]' y",
            ),
            (
                "curl -H \"Authorization: Basic hunter2\" y",
                "curl -H \"Authorization: [REDACTED]\" y",
            ),
            ("psql db://bob:hunter2@h/x", "psql db://bob:[REDACTED]@h/x"),
            (
                "psql 'db://bob:a/hunter2@h'",
                "psql 'db://bob:[REDACTED]@h'",
            ),
            ("TOKEN+=hunter2 x", "TOKEN+=[REDACTED] x"),
            ("curl -su bob:hunter2 y", "curl -su [REDACTED] y"),
            ("curl -ubob:hunter2 y", "curl -ubob[REDACTED] y"),
            ("curl -u'bob:hunter2' y", "curl -u'[REDACTED]' y"),
            ("x --user=bob:hunter2 y", "x --user=[REDACTED] y"),
            ("x --db.password hunter2 y", "x --db.password [REDACTED] y"),
            ("x --token \\\n  hunter2 y", "x --token \\\n  [REDACTED] y"),
            (
                "x --token \\\r\n  hunter2 y",
                "x --token \\\r\n  [REDACTED] y",
            ),
            ("SSHPASS=hunter2 sshpass", "SSHPASS=[REDACTED] sshpass"),
            (
                "{secretAccessKey: hunter2 }",
                "{secretAccessKey: [REDACTED] }",
            ),
            (
                "'AccountName=a;AccountKey=hunter2==;b' c",
                "'AccountName=a;AccountKey=[REDACTED]' c",
            ),
            (
                "os.environ[\"API_KEY\"] = \"hunter2\" x",
                "os.environ[\"API_KEY\"] = \"[REDACTED]\" x",
            ),
            ("c[password]=hunter2 x", "c[password]=[REDACTED] x"),
            (
                r"printf 'a\npass=hunter2\n' x",
                r"printf 'a\npass=[REDACTED]' x",
            ),
            ("[[ $TOKEN == hunter2 ]]", "[[ $TOKEN == [REDACTED] ]]"),
            ("[[ $TOKEN != hunter2 ]]", "[[ $TOKEN != [REDACTED] ]]"),
            ("token := \"hunter2\" x", "token := \"[REDACTED]\" x"),
            (
                "\"password\" => \"hunter2\" x",
                "\"password\" => \"[REDACTED]\" x",
            ),
            (
                "[\"--api-key\", \"hunter2\" ]",
                "[\"--api-key\", \"[REDACTED]\" ]",
            ),
            (
                "psql \"db://bob:it'shunter2@h\" x",
                "psql \"db://bob:[REDACTED]@h\" x",
            ),
            (
                "psql db://bob:'hunter2'@h x",
                "psql db://bob:[REDACTED]@h x",
            ),
            ("echo glpat-hunter2hunter2 x", "echo [REDACTED] x"),
            (
                r#"sh -c "x \"{\\\"token\\\": \\\"a hunter2\\\"}\"" y"#,
                r#"sh -c "x \"{\\\"token\\\": [REDACTED]" y"#,
            ),
        ] {
            assert_eq!(redact_text(command, ""), shown);
        }
        for plain in [
            "rg Token::new src",
            "x --token --verbose",
            "sort -u a.txt",
            "git push --token",
            "curl https://a.b:80/x",
            "git clone ssh://git@a.b/x",
            "x --password-file p",
            "x --token | cat",
            "npm_config_registry=x hf_hub_download",
            "git push -u origin main",
            "x 'http://h:80/x' 'a@b'",
            "x \"http://h:80\",\"a@b\"",
            "monkey=1 compass=2",
        ] {
            assert_eq!(redact_text(plain, ""), plain);
        }
    }

    /// Where quotes stand in quotes, or an apostrophe in a comment or heredoc, the end of a
    /// secret is a guess: nothing after its start is shown.
    #[test]
    fn redacts_to_the_end_where_a_secret_may_go_on() {
        for command in [
            "sh -c \"PASSWORD=['a b' x\" TOKEN=c\"d hunter2\"",
            r"TOKEN=[$'it\'s hunter2' x",
            r"y $'it\'s' TOKEN=['a hunter2' x",
            "TOKEN=[\"$(echo \"a hunter2\")\" x",
            "TOKEN=[$(echo hunter2) x",
            "TOKEN=[`echo hunter2` x",
            "TOKEN=[${A:-a hunter2} x",
            "echo \"$(TOKEN=[\"a hunter2\" x)\"",
            "echo \"`TOKEN=[\"a hunter2\" x`\"",
            "echo \"${A:-\"b\"}\" TOKEN=['a hunter2'",
            "# don't\nTOKEN=['a hunter2' x",
            "aws configure set aws_secret_access_key [hunter2",
            "gh secret set API_TOKEN [--body hunter2",
            "npm config set //registry/:_authToken [hunter2",
            "TOKENS=1 TOKEN=[(a hunter2)",
            "let token: [&str = \"hunter2\"",
            "token: [str = \"hunter2\"",
            "password: [|\n  hunter2",
            "Authorization: [Basic hunter2",
            "(# don't\nTOKEN=['a hunter2' x)",
            "cat <<E\nit's\nTOKEN=[a hunter2\nE",
            "curl -d '{\"password\": [\"a hunter2\"}' x",
            "python3 -c 'password = [\"a hunter2\"' x",
        ] {
            // `[` marks where the secret begins
            let (before, secret) = command.split_once('[').unwrap();
            assert_eq!(
                redact_text(&format!("{before}{secret}"), ""),
                format!("{before}[REDACTED]"),
                "{command}"
            );
        }
        // Such text alone hides nothing
        for plain in ["# don't\nls -l", "echo \"$(ls)\" src", "cat <<E\nit's\nE"] {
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
