//! The files a `CLAUDE.md` pulls in with `@path`, found the way Claude Code finds them.
//! What counts as an import was compared with `/context` in Claude Code 2.1.358.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use super::discovery::skill_parts;

/// How many files deep Claude Code follows imports.
const MAX_HOPS: usize = 4;
/// Claude Code skips larger instruction files.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// The real paths of the files that `files` import, directly or through each other.
pub(super) fn imported_files<'a>(
    home: &Path,
    files: impl Iterator<Item = &'a Path>,
) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let mut from: Vec<PathBuf> = files.filter_map(|p| fs::canonicalize(p).ok()).collect();
    for _ in 0..MAX_HOPS {
        let mut next = Vec::new();
        for file in from {
            if fs::metadata(&file).is_ok_and(|meta| meta.len() > MAX_BYTES) {
                continue;
            }
            let Ok(content) = fs::read_to_string(&file) else {
                continue;
            };
            // Relative to the file that holds the import, behind any link
            let folder = file.parent().unwrap_or(&file);
            for word in import_words(&content) {
                if let Some(path) = resolve(home, folder, &word)
                    && found.insert(path.clone())
                {
                    next.push(path);
                }
            }
        }
        from = next;
    }
    found
}

/// The file an import names, without the punctuation of the sentence around it.
fn resolve(home: &Path, folder: &Path, word: &str) -> Option<PathBuf> {
    let bare = word.trim_end_matches(['.', ',', ':', ';', '!', '?', ')', '_']);
    [word, bare].into_iter().find_map(|word| {
        let path = match word.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => folder.join(word),
        };
        path.is_file().then(|| fs::canonicalize(path).ok())?
    })
}

/// The text after each `@` that can start an import.
fn import_words(content: &str) -> Vec<String> {
    let text = prose(content);
    let mut words = Vec::new();
    let (mut in_tag, mut tag_end) = (false, None);
    for (at, mark) in text.match_indices(['@', '<', '>']) {
        if mark != "@" {
            if mark == ">" && in_tag {
                tag_end = Some(at + 1);
            }
            in_tag = mark == "<";
            continue;
        }
        let before = &text[..at];
        if !(tag_end == Some(at)
            || before.is_empty()
            || before.ends_with(|c: char| c.is_whitespace() || "*_[|".contains(c)))
        {
            continue;
        }
        let mut word = String::new();
        let mut chars = text[at + 1..].chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\\' if chars.peek() == Some(&' ') => word.extend(chars.next()),
                '#' | ']' | '<' | '*' | '|' => break,
                _ if c.is_whitespace() => break,
                _ => word.push(c),
            }
        }
        if !word.is_empty() {
            words.push(word);
        }
    }
    words
}

/// Markdown without its frontmatter, code blocks, code spans and HTML comments.
fn prose(content: &str) -> String {
    let body = skill_parts(content).map_or(content, |(_, body)| body);
    let mut text = String::with_capacity(body.len());
    let mut fence: Option<(char, usize)> = None;
    let (mut blank, mut in_list, mut in_code) = (true, false, false);
    for line in body.lines() {
        // A fence can open inside a quote or a list item
        let list_item = line.trim_start().trim_start_matches(|c: char| {
            c.is_whitespace() || c.is_ascii_digit() || "->*+.)".contains(c)
        });
        let mark = list_item.chars().next().unwrap_or(' ');
        let run = list_item.chars().take_while(|&c| c == mark).count();
        let is_mark = matches!(mark, '`' | '~') && run >= 3;
        if let Some((open, len)) = fence {
            if is_mark && mark == open && run >= len && list_item[run..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if is_mark && !(mark == '`' && list_item[run..].contains('`')) {
            fence = Some((mark, run));
            text.push('\n');
            blank = true;
            continue;
        }
        let indented = line.starts_with("    ") || line.starts_with('\t');
        if line.trim().is_empty() {
            blank = true;
        } else if indented && (in_code || (blank && !in_list)) {
            in_code = true;
            continue;
        } else {
            in_code = false;
            if !line.starts_with([' ', '\t']) && blank {
                in_list = false;
            }
            let item = line
                .trim_start()
                .trim_start_matches(|c: char| c.is_ascii_digit());
            in_list |= ["- ", "* ", "+ ", ". ", ") "]
                .iter()
                .any(|m| item.starts_with(m));
            blank = false;
        }
        text.push_str(line);
        text.push('\n');
    }
    without_spans(&text)
}

fn without_spans(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(['`', '<']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            out.push(' ');
            // One that never closes hides the rest
            rest = comment.split_once("-->").map_or("", |(_, after)| after);
            continue;
        }
        let run = rest.len() - rest.trim_start_matches('`').len();
        if run == 0 {
            out.push('<');
            rest = &rest[1..];
            continue;
        }
        // A code span ends in its paragraph, at a run of as many backticks
        let paragraph = rest.split("\n\n").next().unwrap_or(rest);
        let mut from = run;
        let mut end = None;
        while let Some(next) = paragraph[from..].find('`') {
            let start = from + next;
            let tail = &paragraph[start..];
            let len = tail.len() - tail.trim_start_matches('`').len();
            from = start + len;
            if len == run {
                end = Some(from);
                break;
            }
        }
        out.push_str(if end.is_some() { " " } else { &rest[..run] });
        rest = &rest[end.unwrap_or(run)..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every line here was given to Claude Code 2.1.358, which loaded only the files listed
    /// as imported.
    #[test]
    fn finds_the_imports_claude_code_finds() {
        for (text, expected) in [
            (
                "@a.md\ntext @b.md\n- @c.md\n1. @d.md\n",
                "a.md b.md c.md d.md",
            ),
            ("# @a.md\n> @b.md\n| @c.md | c |\n", "a.md b.md c.md"),
            ("*@a.md*\n**@b.md**\n<b>@c.md</b>\n", "a.md b.md c.md"),
            ("[@a.md](x)\n@b.md#sec\n@./c.md\n", "a.md b.md ./c.md"),
            (
                "@dir\\ sp/a.md x\n`c`@b.md <br>@c.md",
                "dir sp/a.md b.md c.md",
            ),
            ("(@a.md) \"@b.md\" x@c.md '@d.md' ~~@e.md~~ 1>@f.md", ""),
            ("[l](@a.md)\n`@b.md` ``@c.md ` x``\n`code\n@d.md`\n", ""),
            ("```\n@a.md\n```\n~~~\n@b.md\n~~~\n@c.md\n", "c.md"),
            ("- ```\n  @a.md\n  ```\n@b.md", "b.md"),
            ("text\n\n    @a.md\n\n    @b.md\n\n@c.md\n", "c.md"),
            ("- item\n\n    @a.md\n\t@b.md\n", "a.md b.md"),
            ("---\nn: @a.md\n---\nstray ` tick @b.md\n\nmore `\n", "b.md"),
            (
                "x <!-- @a.md --> y\n<!-- @b.md\n-->\n@c.md\n<!-- open\n@d.md\n",
                "c.md",
            ),
        ] {
            assert_eq!(import_words(text).join(" "), expected, "{text:?}");
        }
    }
}
