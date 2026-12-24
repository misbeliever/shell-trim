//! The files a `CLAUDE.md` pulls in with `@path`, found the way Claude Code finds them.
//! What counts as an import was compared with `/context` in Claude Code 2.1.358.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

/// How many files deep Claude Code follows imports.
const MAX_HOPS: usize = 4;
/// Claude Code skips larger instruction files.
const MAX_BYTES: u64 = 4 * 1024 * 1024;
/// No system opens a longer path.
const MAX_PATH_BYTES: usize = 4096;

/// An instruction file as Claude Code and Codex read it: one in another encoding than UTF-8
/// counts too.
pub(super) fn read_lossy(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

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
            let Some(content) = read_lossy(&file) else {
                continue;
            };
            // Relative to the file that holds the import, behind any link
            let folder = file.parent().unwrap_or(&file);
            // Each name once: looking up a file is the slow part
            for word in import_words(&content).into_iter().collect::<BTreeSet<_>>() {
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
    let word = word.trim_end();
    let bare = word.trim_end_matches(['.', ',', ':', ';', '!', '?', ')', '}', '_']);
    // A slash can only end the import itself
    let bare = (!bare.ends_with('/')).then_some(bare);
    [Some(word), bare].into_iter().flatten().find_map(|word| {
        if word.ends_with("/.") {
            return None;
        }
        let path = match word.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => folder.join(word),
        };
        let path = if word.contains("..") || word.ends_with('/') {
            without_dots(&path)
        } else {
            path
        };
        (is_text_name(&path) && path.is_file()).then(|| fs::canonicalize(path).ok())?
    })
}

/// Goes back over a folder before `..` by name, whether or not it exists.
fn without_dots(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        if part == Component::ParentDir {
            out.pop();
        } else {
            out.push(part);
        }
    }
    out
}

/// Whether Claude Code reads an imported file of this name. `.mdc`, `.mdx` and `.markdown` are
/// not among the extensions it takes for text.
fn is_text_name(path: &Path) -> bool {
    path.extension().is_none_or(|ext| {
        let ext = ext.to_string_lossy().to_ascii_lowercase();
        TEXT_EXTENSIONS.split_whitespace().any(|text| text == ext)
    })
}

const TEXT_EXTENSIONS: &str = "
    md txt text json yaml yml toml xml csv html htm css scss sass less js ts tsx jsx mjs cjs mts
    cts py pyi pyw rb erb rake go rs java kt kts scala c cpp cc cxx h hpp hxx cs swift sh bash zsh
    fish ps1 bat cmd env ini cfg conf config properties sql graphql gql proto vue svelte astro ejs
    hbs pug jade php pl pm lua r dart ex exs erl hrl clj cljs cljc edn hs lhs elm ml mli f f90 f95
    for cmake make makefile gradle sbt rst adoc asciidoc org tex latex lock log diff patch";

/// The text after each `@` that can start an import.
fn import_words(content: &str) -> Vec<String> {
    let mut words = Vec::new();
    for block in text_blocks(content) {
        words_in(&without_spans(&block), &mut words);
    }
    words
}

fn words_in(text: &str, words: &mut Vec<String>) {
    let (mut in_tag, mut tag_end) = (false, None);
    let mut end = 0;
    for (at, mark) in text.match_indices(['@', '<', '>']) {
        if mark != "@" {
            if mark == ">" && in_tag {
                tag_end = Some(at + 1);
            }
            in_tag = mark == "<"
                && text[at + 1..].starts_with(|c: char| c == '/' || c.is_ascii_alphabetic());
            continue;
        }
        let before = &text[..at];
        if !(tag_end == Some(at)
            || before.is_empty()
            || before.ends_with(|c: char| c.is_whitespace() || "*_[|".contains(c)))
        {
            continue;
        }
        let start = at + 1;
        // Many imports can start in one run of text, which has one end
        if end < start {
            end = start + path_end(&text[start..]);
        }
        if start < end && end - start <= MAX_PATH_BYTES {
            words.push(text[start..end].replace("\\ ", " "));
        }
    }
}

/// Where the path of an import ends. A backslash ends it too, but for one before a space.
fn path_end(text: &str) -> usize {
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' if chars.next_if(|&(_, next)| next == ' ').is_some() => {}
            '\\' | '#' | ']' | '<' | '*' | '|' => return at,
            _ if c.is_whitespace() => return at,
            _ => {}
        }
    }
    text.len()
}

/// Claude Code ends frontmatter at the next `---`, wherever that is.
fn without_frontmatter(content: &str) -> &str {
    content
        .strip_prefix("---")
        .and_then(|rest| rest.split_once('\n'))
        .filter(|(first, _)| first.trim().is_empty())
        .and_then(|(_, rest)| rest.split_once("---"))
        .map_or(content, |(_, body)| body.trim_start())
}

/// Whether Claude Code passes over an instruction file because nothing is left of it without
/// its frontmatter and comments.
pub(super) fn is_blank(content: &str) -> bool {
    let text = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut rest = match without_frontmatter(text) {
        // A comment right behind a byte order mark is text
        body if body.len() == text.len() => content,
        body => body,
    };
    loop {
        let text = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        if text.is_empty() {
            return true;
        }
        // An indented comment is a code block, and one that never closes is text
        let before = &rest[..rest.len() - text.len()];
        let indent = before.rsplit('\n').next().unwrap_or(before);
        let comment = text.strip_prefix("<!--").and_then(|c| c.split_once("-->"));
        match comment {
            Some((_, after)) if indent.len() < 4 && !indent.contains(['\t', '\u{feff}']) => {
                rest = after;
            }
            _ => return false,
        }
    }
}

/// What a line of Markdown can be inside.
enum Container {
    Quote,
    /// A list item, with the width of the indent that keeps a line in it
    Item(usize),
}

/// What the last line left open.
enum Open {
    Nothing,
    Paragraph,
    Fence(char, usize),
    /// An HTML block, up to the line that holds this text, or a blank one
    Html(&'static str),
}

/// Quotes and lists nested deeper than this are not read.
const MAX_NESTING: usize = 50;

/// The paragraphs, headings and list item lines of a Markdown file, one by one: a code span or a
/// comment cannot reach from one into the next. Leaves out frontmatter, code and HTML blocks.
fn text_blocks(content: &str) -> Vec<String> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let body = without_frontmatter(content);
    let mut blocks = Vec::new();
    let mut paragraph = String::new();
    let mut containers: Vec<Container> = Vec::new();
    let mut open = Open::Nothing;
    // Whether the last line was blank or a block of its own
    let mut after_block = true;
    for line in body.lines() {
        let line = line.replace('\t', "    ");
        let mut rest = line.as_str();
        let mut kept = 0;
        for container in &containers {
            let text = rest.trim_start_matches(' ');
            let indent = rest.len() - text.len();
            let blank = text.trim().is_empty();
            match container {
                Container::Quote if indent < 4 && text.starts_with('>') => {
                    rest = text[1..].strip_prefix(' ').unwrap_or(&text[1..]);
                }
                Container::Item(_) if blank => rest = "",
                Container::Item(width) if indent >= *width => rest = &rest[*width..],
                // A line of plain text goes on with what is open, also outside the container
                Container::Item(_) if !after_block && !ends_list(rest) => {}
                Container::Quote
                    if !blank && matches!(open, Open::Paragraph) && !starts_block(rest, false) =>
                {
                    kept = containers.len();
                    break;
                }
                _ => break,
            }
            kept += 1;
        }
        if kept < containers.len() {
            containers.truncate(kept);
            blocks.push(std::mem::take(&mut paragraph));
            open = Open::Nothing;
        }
        let blank = rest.trim().is_empty();
        after_block = blank || is_block_line(rest);

        match open {
            Open::Fence(mark, len) => {
                if fence(rest).is_some_and(|(m, l, info)| m == mark && l >= len && info.is_empty())
                {
                    open = Open::Nothing;
                }
                continue;
            }
            Open::Html(end) => {
                if end.is_empty() && blank {
                    open = Open::Nothing;
                } else if !end.is_empty()
                    && let Some(at) = rest.to_ascii_lowercase().find(end)
                {
                    open = Open::Nothing;
                    // Claude Code reads on behind a comment
                    if end == "-->" {
                        blocks.push(rest[at + end.len()..].to_string());
                    }
                }
                continue;
            }
            _ => {}
        }

        loop {
            let text = rest.trim_start_matches(' ');
            let indent = rest.len() - text.len();
            let in_paragraph = matches!(open, Open::Paragraph);
            let in_item = matches!(containers.last(), Some(Container::Item(_)));
            if indent < 4
                && containers.len() < MAX_NESTING
                && !(in_paragraph && is_underline(text))
                && let Some((container, inner)) = container(text, indent, in_paragraph)
            {
                blocks.push(std::mem::take(&mut paragraph));
                open = Open::Nothing;
                containers.push(container);
                rest = inner;
                after_block = rest.trim().is_empty() || is_block_line(rest);
                continue;
            }
            let ends_paragraph = text.trim().is_empty()
                || (in_paragraph && is_underline(text))
                || (indent < 4 && starts_block(rest, true))
                || (indent >= 4 && !in_paragraph);
            if ends_paragraph {
                blocks.push(std::mem::take(&mut paragraph));
                open = Open::Nothing;
                if indent >= 4 {
                    // Indented code
                } else if let Some((mark, len, _)) = fence(text) {
                    open = Open::Fence(mark, len);
                } else if is_heading(text) {
                    blocks.push(text.to_string());
                } else if let Some(end) = html_block(text, false) {
                    open = html_from(text, end, &mut blocks);
                }
            } else if (in_item || !in_paragraph)
                && let Some(end) = html_block(text, false)
            {
                open = html_from(text, end, &mut blocks);
            } else {
                paragraph.push_str(text);
                paragraph.push('\n');
                open = Open::Paragraph;
                // Claude Code reads the lines of a list item one by one
                if in_item {
                    blocks.push(std::mem::take(&mut paragraph));
                }
            }
            break;
        }
    }
    blocks.push(paragraph);
    blocks
}

/// What is open after a line that starts an HTML block.
fn html_from(text: &str, end: &'static str, blocks: &mut Vec<String>) -> Open {
    let after = if end == "-->" { "<!--".len() } else { 1 };
    match text.to_ascii_lowercase()[after..].find(end) {
        Some(at) if !end.is_empty() => {
            // Claude Code reads on behind a comment
            if end == "-->" {
                blocks.push(text[after + at + end.len()..].to_string());
            }
            Open::Nothing
        }
        _ => Open::Html(end),
    }
}

/// Whether a line starts a new block, and so cannot go on with an open paragraph.
fn starts_block(rest: &str, in_paragraph: bool) -> bool {
    let text = rest.trim_start_matches(' ');
    let indent = rest.len() - text.len();
    // Behind spaces, HTML does not interrupt a paragraph
    indent < 4
        && (is_block_line(text)
            || container(text, indent, in_paragraph).is_some()
            || ((!in_paragraph || indent == 0) && html_block(text, in_paragraph).is_some()))
}

/// Whether a line that is not indented enough for a list item ends it, with no blank line
/// before.
fn ends_list(rest: &str) -> bool {
    let text = rest.trim_start_matches(' ');
    rest.len() - text.len() < 4
        && (is_block_line(text)
            || (!text.starts_with('>') && container(text, 0, false).is_some())
            || text.strip_prefix('<').is_some_and(|tag| {
                tag.starts_with("!--")
                    || (tag.starts_with(|c: char| c.is_ascii_alphabetic()) && tag.contains('>'))
            }))
}

/// A line that is a block by itself: a code fence, a heading, a rule or indented code.
fn is_block_line(rest: &str) -> bool {
    let text = rest.trim_start_matches(' ');
    rest.len() - text.len() >= 4 || is_rule(text) || is_heading(text) || fence(text).is_some()
}

/// The quote or list item a line opens, and the text in it.
fn container(text: &str, indent: usize, in_paragraph: bool) -> Option<(Container, &str)> {
    if let Some(inner) = text.strip_prefix('>') {
        return Some((Container::Quote, inner.strip_prefix(' ').unwrap_or(inner)));
    }
    if is_rule(text) {
        return None;
    }
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let marks: &[char] = if digits == 0 {
        &['-', '*', '+']
    } else {
        &['.', ')']
    };
    let inner = text[digits..].strip_prefix(marks)?;
    let content = inner.trim_start_matches(' ');
    let spaces = inner.len() - content.len();
    if digits > 9 || (spaces == 0 && !content.is_empty()) {
        return None;
    }
    if in_paragraph && (content.is_empty() || (digits > 0 && &text[..digits] != "1")) {
        return None;
    }
    // Wider than four spaces is an indented code block in the item
    let spaces = if content.is_empty() || spaces > 4 {
        1
    } else {
        spaces
    };
    let inner = inner.get(spaces..).unwrap_or("");
    Some((Container::Item(indent + digits + 1 + spaces), inner))
}

fn is_rule(text: &str) -> bool {
    ['-', '*', '_']
        .iter()
        .any(|&mark| text.chars().all(|c| c == mark || c == ' ') && text.matches(mark).count() >= 3)
}

fn is_underline(text: &str) -> bool {
    let text = text.trim_end();
    !text.is_empty() && ['=', '-'].iter().any(|&m| text.chars().all(|c| c == m))
}

fn is_heading(text: &str) -> bool {
    let after = text.trim_start_matches('#');
    (1..=6).contains(&(text.len() - after.len())) && (after.is_empty() || after.starts_with(' '))
}

/// The mark, length and info text of a code fence.
fn fence(rest: &str) -> Option<(char, usize, &str)> {
    let text = rest.trim_start_matches(' ');
    let mark = text.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let info = text.trim_start_matches(mark);
    let len = text.len() - info.len();
    (rest.len() - text.len() < 4 && len >= 3 && !(mark == '`' && info.contains('`')))
        .then(|| (mark, len, info.trim()))
}

/// The text that ends the HTML block a line starts; an empty one stands for a blank line.
fn html_block(text: &str, in_paragraph: bool) -> Option<&'static str> {
    let inner = text.strip_prefix('<')?;
    if inner.starts_with("!--") {
        return Some("-->");
    }
    if inner.starts_with('?') {
        return Some("?>");
    }
    if inner.starts_with("![CDATA[") {
        return Some("]]>");
    }
    if inner.starts_with('!') {
        return Some(">");
    }
    let closing = inner.starts_with('/');
    let inner = inner.strip_prefix('/').unwrap_or(inner);
    let after = inner.trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '-');
    let name = inner[..inner.len() - after.len()].to_ascii_lowercase();
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    if !(after.is_empty() || after.starts_with([' ', '>']) || after.starts_with("/>")) {
        return None;
    }
    if !closing {
        let raw = [
            ("script", "</script>"),
            ("pre", "</pre>"),
            ("style", "</style>"),
            ("textarea", "</textarea>"),
        ];
        if let Some((_, end)) = raw.iter().find(|(tag, _)| *tag == name) {
            return Some(end);
        }
    }
    // Any other tag starts a block only when it has the line to itself
    let tag = after.trim_end();
    let alone = tag.ends_with('>') && tag.matches(['<', '>']).count() == 1;
    (HTML_BLOCK_TAGS.contains(&name.as_str()) || (alone && !in_paragraph)).then_some("")
}

const HTML_BLOCK_TAGS: &[&str] = &[
    "address",
    "article",
    "aside",
    "base",
    "basefont",
    "blockquote",
    "body",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "iframe",
    "legend",
    "li",
    "link",
    "main",
    "menu",
    "menuitem",
    "meta",
    "nav",
    "noframes",
    "ol",
    "optgroup",
    "option",
    "p",
    "param",
    "search",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
];

/// A block without its code spans and comments.
fn without_spans(text: &str) -> String {
    let ticks = |text: &str| text.len() - text.trim_start_matches('`').len();
    // The last run of each length, so that one nothing closes is not searched for again
    let mut last_run: BTreeMap<usize, usize> = BTreeMap::new();
    let mut at = 0;
    while let Some(next) = text[at..].find('`') {
        at += next;
        let run = ticks(&text[at..]);
        last_run.insert(run, at);
        at += run;
    }
    let last_comment_end = text.rfind("-->").unwrap_or(0);
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(next) = text[at..].find(['`', '<', '\\']) {
        out.push_str(&text[at..at + next]);
        at += next;
        let rest = &text[at..];
        let run = ticks(rest);
        if run > 0 && last_run.get(&run).is_some_and(|&last| last > at) {
            // It ends at the next run of as many backticks
            at += run;
            while let Some(next) = text[at..].find('`') {
                at += next;
                let len = ticks(&text[at..]);
                at += len;
                if len == run {
                    break;
                }
            }
            out.push(' ');
        } else if rest.starts_with("<!--") && last_comment_end >= at + 4 {
            at += 4 + rest[4..].find("-->").unwrap_or(0) + 3;
            out.push(' ');
        } else {
            // An escaped character, a run of backticks or `<`
            let len = match rest.strip_prefix('\\') {
                Some(after) if after.starts_with(['`', '<', '\\']) => 2,
                _ => run.max(1),
            };
            out.push_str(&rest[..len]);
            at += len;
        }
    }
    out.push_str(&text[at..]);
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
            // A code span ends with its list line, heading or quote
            ("- one ` tick\n- @a.md\n- two ` tick\n", "a.md"),
            ("- one ` tick\n  @a.md\n  two ` tick\n", "a.md"),
            ("# use `x\n@a.md and `y\n", "a.md"),
            ("x ` y\n***\n@a.md ` z\n", "a.md"),
            ("x ` y\n===\n@a.md ` z\n", "a.md"),
            ("x ` y\n> @a.md ` z\n", "a.md"),
            ("> x ` y\n@a.md ` z\n", ""),
            ("x ` y\n2. @a.md ` z\n", ""),
            ("x ` y\r\n\r\n@a.md ` z\r\n", "a.md"),
            ("x \\` @a.md ` y\n", "a.md"),
            (
                "| h | i |\n|---|---|\n| ` | @a.md |\n| ` | @b.md |\n",
                "b.md",
            ),
            // A fence ends with its quote or list item
            ("> ```\n> code\n\n@a.md\n", "a.md"),
            ("> ```\n@a.md\n", "a.md"),
            ("- a\n  ```\n  code\n\ntext\n\n@a.md\n", "a.md"),
            ("1. a\n   ```\n   c\n\n   @a.md\n2. @b.md\n", "b.md"),
            ("- ```\n  c\n@a.md\n", ""),
            ("```\n    ```\n@a.md\n", ""),
            ("- a\n\n      @a.md\n", ""),
            ("- a\n\ntext\n\n    @a.md\n", ""),
            ("\u{feff}@a.md\n", "a.md"),
            ("\u{feff}---\nn: @a.md\n---\n@b.md\n", "b.md"),
            ("--- \nn: @a.md\n--- \n@b.md\n", "b.md"),
            // An HTML block goes on to a blank line, or to its own end
            ("<details>\n@a.md\n</details>\n", ""),
            ("<details>\n\n@a.md\n\n</details>\n", "a.md"),
            ("<Note>\n@a.md\n\n@b.md\n", "b.md"),
            ("text\n<div>\n@a.md\n\n@b.md", "b.md"),
            ("text\n<b>\n@a.md\n<br> @b.md\n", "a.md b.md"),
            ("<script>\n\n@a.md\n\n</script>\n@b.md\n", "b.md"),
            ("> <div>\n@a.md\n", "a.md"),
            ("- <div>\n@a.md\n", ""),
            ("<!-- x --> @a.md\n<!-- ` -->\n@b.md ` x\n", "a.md b.md"),
            ("<!-- a\n\n@a.md\n\n-->\n@b.md\n", "b.md"),
            ("x <!-- a\n\n@a.md\n\n--> @b.md\n", "a.md b.md"),
            ("`<!--` @a.md\n", "a.md"),
            // A backslash ends the path, but for one before a space
            ("@a.md\\\nx @b.md\\@c.md\n@d.md\\\\ x\n", "a.md b.md d.md"),
        ] {
            assert_eq!(import_words(text).join(" "), expected, "{text:?}");
        }
    }

    /// Reading to the end of a paragraph for every code span took over a minute here.
    #[test]
    fn a_long_paragraph_is_scanned_once() {
        let runs: String = (1..1500).map(|n| "`".repeat(n) + " x ").collect();
        for text in [
            "| `a` | x |\n".repeat(100_000),
            "x <!-- a `` b\n".repeat(80_000),
            "- a `` b ` c\n".repeat(80_000),
            runs,
            "_@".repeat(1_000_000),
            "[@a".repeat(1_000_000),
            ("_@/".repeat(1300) + "\n").repeat(500),
        ] {
            let start = std::time::Instant::now();
            let words = import_words(&(text + "\n\n@a.md"));
            assert_eq!(words.last().unwrap(), "a.md");
            assert!(start.elapsed().as_secs() < 10, "{:?}", start.elapsed());
        }
    }
}
