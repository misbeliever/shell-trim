use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Swift,
    TypeScript,
    JavaScript,
    Rust,
    Python,
    Go,
    CLike, // C, C++, Obj-C, Java
    /// Read as C-like, but its strings differ: `@"…"` has escapes in Objective-C only
    CSharp,
    /// Outlined as C-like, but its strings hold code in `${…}`
    Kotlin,
    Shell,
    Yaml,
    Json,
    Markdown,
    Toml,
    Sql,
    /// Any other type of file: may be code or data, where each of some equal lines counts
    Code,
    /// Logs and plain text
    Generic,
}

/// `app.log.old`, `app.log.2026-12-28`, `app.log-20261228`
fn is_rotated_log(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    let after = name.and_then(|name| Some(name.rsplit_once(".log")?.1));
    after
        .and_then(|after| after.strip_prefix(['.', '-']))
        .is_some_and(|age| {
            age.starts_with(|c: char| c.is_ascii_digit()) || ["old", "bak"].contains(&age)
        })
}

impl Language {
    pub fn detect(path: &str, override_ext: Option<&str>) -> Self {
        if let Some(ov) = override_ext {
            return Self::from_ext(&ov.to_lowercase());
        }
        let p = Path::new(path);
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            let lower = name.to_lowercase();
            match lower.as_str() {
                "makefile" | "dockerfile" => return Language::Shell,
                "podfile" | "gemfile" | "vagrantfile" => return Language::Code,
                "package.swift" => return Language::Swift,
                "cargo.toml" => return Language::Toml,
                _ => {}
            }
        }
        match p.extension().and_then(|e| e.to_str()) {
            Some(ext) => match Self::from_ext(&ext.to_lowercase()) {
                Language::Code if is_rotated_log(p) => Language::Generic,
                lang => lang,
            },
            // Standard input, else a script or data file like any other
            None if path == "-" => Language::Generic,
            None => Language::Code,
        }
    }

    pub fn from_ext(ext: &str) -> Self {
        match ext.trim_start_matches('.') {
            "swift" => Language::Swift,
            "ts" | "tsx" | "mts" | "cts" | "typescript" => Language::TypeScript,
            "js" | "jsx" | "mjs" | "cjs" | "javascript" => Language::JavaScript,
            "rs" | "rust" => Language::Rust,
            "py" | "pyi" | "pyw" | "python" => Language::Python,
            "go" | "golang" => Language::Go,
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "m" | "mm" | "java" | "objc" => {
                Language::CLike
            }
            "cs" => Language::CSharp,
            "kt" | "kts" | "kotlin" => Language::Kotlin,
            "sh" | "bash" | "zsh" | "shell" => Language::Shell,
            "yml" | "yaml" => Language::Yaml,
            "json" | "jsonc" => Language::Json,
            "md" | "mdx" | "markdown" => Language::Markdown,
            "toml" => Language::Toml,
            "sql" => Language::Sql,
            "log" | "txt" | "text" | "out" | "err" | "stdout" | "stderr" => Language::Generic,
            // A log that was rotated: `app.log.1`
            ext if ext.bytes().all(|b| b.is_ascii_digit()) => Language::Generic,
            _ => Language::Code,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Language::Swift => "swift",
            Language::TypeScript => "ts",
            Language::JavaScript => "js",
            Language::Rust => "rust",
            Language::Python => "python",
            Language::Go => "go",
            Language::CLike | Language::CSharp => "c-like",
            Language::Kotlin => "kotlin",
            Language::Shell => "shell",
            Language::Yaml => "yaml",
            Language::Json => "json",
            Language::Markdown => "markdown",
            Language::Toml => "toml",
            Language::Sql => "sql",
            Language::Code => "code",
            Language::Generic => "text",
        }
    }

    pub fn supports_outline(&self) -> bool {
        matches!(
            self,
            Language::Swift
                | Language::TypeScript
                | Language::JavaScript
                | Language::Rust
                | Language::Python
                | Language::Go
                | Language::CLike
                | Language::CSharp
                | Language::Kotlin
                | Language::Markdown
                | Language::Json
                | Language::Yaml
        )
    }
}
