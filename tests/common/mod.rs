use std::process::Command;

pub fn trm_bin() -> &'static str {
    env!("CARGO_BIN_EXE_trm")
}

pub fn trm_command() -> Command {
    test_command(trm_bin())
}

/// Also used for shells that launch trm. Tests can set their own overrides afterwards.
pub fn test_command(program: &str) -> Command {
    let home = std::env::temp_dir().join(format!("trm_test_{}_home", std::process::id()));
    // Setup looks for `trm` there, and one installed on this machine must not answer
    let bin = std::path::Path::new(trm_bin()).parent().unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(bin.to_path_buf()).chain(std::env::split_paths(&path)),
    );
    let mut command = Command::new(program);
    command
        .env("PATH", path.unwrap())
        .env("TRM_HOME", home)
        .env("TRM_NO_TELEMETRY", "1")
        .env_remove("TRM_CONFIG")
        .env_remove("TRM_LOG_PATH")
        .env_remove("TRM_TELEMETRY_DIR")
        .env_remove("TRM_AUDIT_DIR")
        .env_remove("RIPGREP_CONFIG_PATH")
        .env_remove("CARGO_TERM_QUIET")
        // Git's settings on this machine, such as hints that are off, change what it prints
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        // CI asks for color
        .env_remove("CARGO_TERM_COLOR")
        // Setup would write to the folders these name
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        // The tests may run inside Claude Code
        .env_remove("CLAUDECODE")
        .env_remove("CLAUDE_CODE_ENTRYPOINT")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("CLAUDE_SESSION_ID");
    command
}
