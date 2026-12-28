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
    /// Code or config trm has no lexer for: shown as written, blank lines aside
    Code,
    Generic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentStyle {
    /// `//` and `/* ... */`
    Slash,
    /// `#` line comments, each language with strings of its own
    Python,
    Shell,
    Yaml,
    Toml,
    /// `--` and `/* ... */`
    Sql,
    /// No comment stripping (JSON, Markdown, Generic)
    None,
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
                // Ruby, whose `#` can be inside `%w[]`, a regex or a heredoc, which the
                // shell lexer does not know, so its comments are left alone
                "podfile" | "gemfile" | "vagrantfile" => return Language::Code,
                "package.swift" => return Language::Swift,
                "cargo.toml" => return Language::Toml,
                _ => {}
            }
        }
        match p.extension().and_then(|e| e.to_str()) {
            Some(ext) => Self::from_ext(&ext.to_lowercase()),
            None => Language::Generic,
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
            // Ruby, Perl and config files are not shell: a `#` can be inside `qw()`,
            // `%w[]`, a regex, POD or a value. Nor is fish, where `'it\'s'` is one string.
            // With no lexer for them, nothing is cut.
            "rb" | "pl" | "pm" | "conf" | "env" | "fish" => Language::Code,
            "yml" | "yaml" => Language::Yaml,
            "json" | "jsonc" => Language::Json,
            "md" | "mdx" | "markdown" => Language::Markdown,
            "toml" => Language::Toml,
            "sql" => Language::Sql,
            _ => Language::Generic,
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

    pub fn comment_style(&self) -> CommentStyle {
        match self {
            Language::Swift
            | Language::Rust
            | Language::TypeScript
            | Language::JavaScript
            | Language::Go
            | Language::CLike
            | Language::CSharp
            | Language::Kotlin => CommentStyle::Slash,
            Language::Python => CommentStyle::Python,
            Language::Shell => CommentStyle::Shell,
            Language::Yaml => CommentStyle::Yaml,
            Language::Toml => CommentStyle::Toml,
            Language::Sql => CommentStyle::Sql,
            Language::Json | Language::Markdown | Language::Code | Language::Generic => {
                CommentStyle::None
            }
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
