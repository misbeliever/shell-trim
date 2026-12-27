//! Attribute commands to the invoking agent, session, provider, and model.

use std::env;

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub(crate) fn detect_agent() -> String {
    if let Some(a) = non_empty_env("TRM_AGENT") {
        let lower = a.to_lowercase();
        return if lower == "antigravity" {
            "agy".into()
        } else {
            lower
        };
    }
    if non_empty_env("ANTIGRAVITY_AGENT").is_some()
        || non_empty_env("ANTIGRAVITY_CONVERSATION_ID").is_some()
    {
        return "agy".into();
    }
    if non_empty_env("CODEX_THREAD_ID").is_some()
        || non_empty_env("CODEX_SANDBOX").is_some()
        || non_empty_env("CODEX_CI").is_some()
        || non_empty_env("CODEX_CLI").is_some()
    {
        return "codex".into();
    }
    if non_empty_env("CLAUDECODE").is_some() || non_empty_env("CLAUDE_CODE_ENTRYPOINT").is_some() {
        return "claude".into();
    }
    if non_empty_env("COPILOT_CLI").is_some()
        || non_empty_env("GITHUB_COPILOT_CLI").is_some()
        || non_empty_env("COPILOT_SESSION_ID").is_some()
    {
        return "copilot".into();
    }
    if non_empty_env("PI_CODING_AGENT").is_some()
        || non_empty_env("PI_SESSION_ID").is_some()
        || non_empty_env("PI_AGENT_DIR").is_some()
    {
        return "pi".into();
    }
    if non_empty_env("CURSOR_AGENT").is_some() || non_empty_env("CURSOR_TRACE_ID").is_some() {
        return "cursor".into();
    }
    if non_empty_env("OPENCODE_SESSION_ID").is_some() {
        return "opencode".into();
    }
    if non_empty_env("AIDER_MODEL").is_some() {
        return "aider".into();
    }
    if let Some(tp) = non_empty_env("TERM_PROGRAM") {
        return tp.to_lowercase();
    }
    "shell".into()
}

pub(crate) fn detect_session() -> Option<String> {
    non_empty_env("TRM_SESSION")
        .or_else(|| non_empty_env("ANTIGRAVITY_CONVERSATION_ID"))
        .or_else(|| non_empty_env("CODEX_THREAD_ID"))
        .or_else(|| non_empty_env("CLAUDE_SESSION_ID"))
        .or_else(|| non_empty_env("CLAUDE_CODE_SESSION_ID"))
        .or_else(|| non_empty_env("COPILOT_SESSION_ID"))
        .or_else(|| non_empty_env("PI_SESSION_ID"))
        .or_else(|| non_empty_env("OPENCODE_SESSION_ID"))
}

/// Whether several agents may run under this session: Claude Code gives a subagent the
/// environment of the agent that started it, so what one was shown, another may not have
/// seen. That holds for an id Claude Code itself was started with, too.
pub(crate) fn session_is_shared() -> bool {
    [
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_SESSION_ID",
    ]
    .into_iter()
    .any(|key| non_empty_env(key).is_some())
}

pub(super) fn detect_provider_and_model() -> (String, String) {
    let explicit_provider = non_empty_env("TRM_PROVIDER").map(|s| s.to_lowercase());
    if let Some(m) = non_empty_env("TRM_MODEL") {
        if let Some((p, rest)) = m.split_once('/') {
            return (
                explicit_provider.unwrap_or_else(|| p.to_lowercase()),
                rest.to_string(),
            );
        }
        let prov = explicit_provider.unwrap_or_else(|| infer_provider(&m));
        return (prov, m);
    }

    let candidates: &[(&str, &str)] = &[
        ("CODEX_MODEL", "openai"),
        ("OPENAI_MODEL", "openai"),
        ("ANTHROPIC_MODEL", "anthropic"),
        ("CLAUDE_MODEL", "anthropic"),
        ("GEMINI_MODEL", "google"),
        ("GOOGLE_MODEL", "google"),
        ("AIDER_MODEL", "unknown"),
        ("OLLAMA_MODEL", "ollama"),
    ];
    for &(var, default_prov) in candidates {
        if let Some(m) = non_empty_env(var) {
            if let Some((p, rest)) = m.split_once('/') {
                return (
                    explicit_provider.unwrap_or_else(|| p.to_lowercase()),
                    rest.to_string(),
                );
            }
            let prov = explicit_provider.unwrap_or_else(|| {
                if default_prov == "unknown" {
                    infer_provider(&m)
                } else {
                    default_prov.to_string()
                }
            });
            return (prov, m);
        }
    }

    (
        explicit_provider.unwrap_or_else(|| "unknown".into()),
        "unknown".into(),
    )
}

pub(in crate::telemetry) fn infer_provider(model: &str) -> String {
    let low = model.to_lowercase();
    if low.contains("claude")
        || low.contains("sonnet")
        || low.contains("opus")
        || low.contains("haiku")
    {
        "anthropic".into()
    } else if low.starts_with("gpt")
        || low.starts_with("o1")
        || low.starts_with("o3")
        || low.starts_with("o4")
        || low.contains("codex")
    {
        "openai".into()
    } else if low.contains("gemini") {
        "google".into()
    } else if low.contains("kimi") {
        "moonshot".into()
    } else if low.contains("deepseek") {
        "deepseek".into()
    } else if low.contains("qwen") {
        "qwen".into()
    } else {
        "unknown".into()
    }
}
