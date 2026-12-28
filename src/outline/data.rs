/// A line that can open or close a Markdown code block.
struct Fence<'a> {
    line: usize,
    mark: char,
    length: usize,
    /// What follows the marks: nothing after a closing fence.
    info: &'a str,
}

impl Fence<'_> {
    /// Whether the text directly after the marks can be a language, as in "```sh".
    fn has_language(&self) -> bool {
        self.info
            .starts_with(|c: char| c.is_alphanumeric() || matches!(c, '{' | '['))
    }

    /// The language in lower case, also when written as in "```{.sh}". Empty without one.
    fn language(&self) -> String {
        let info = self.info.trim_start_matches([' ', '{', '.']);
        let end = info.find(|c: char| c.is_whitespace() || c == '}');
        info[..end.unwrap_or(info.len())].to_lowercase()
    }
}

fn fence(line: usize, text: &str) -> Option<Fence<'_>> {
    let text = text.trim();
    let mark = text.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let rest = text.trim_start_matches(mark);
    let length = text.len() - rest.len();
    // Backticks after the opening ones make it inline code
    (length >= 3 && (mark == '~' || !rest.contains('`'))).then_some(Fence {
        line,
        mark,
        length,
        info: rest,
    })
}

/// Whether each line is in a fenced code block. As in CommonMark, a block ends at a bare
/// fence of the same mark that is at least as long, except where the fences do not pair
/// up that way. How they were meant is then a guess, so from there on every heading that
/// plain alternation of the fences shows is shown too, as it is in a block without a
/// language, which may be the text between two others.
fn code_lines(lines: &[&str]) -> Vec<bool> {
    let fences: Vec<Fence> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| fence(i, line))
        .collect();
    // Whether plain alternation of the fences hides each line
    let mut inside = false;
    let hide = |line: &&str| {
        let line = line.trim_start();
        let fence = line.starts_with("```") || line.starts_with("~~~");
        let hidden = inside || fence;
        inside ^= fence;
        hidden
    };
    let plain: Vec<bool> = lines.iter().map(hide).collect();
    let mut code = vec![false; lines.len()];
    // Blocks that may be the text between two others, and where the fences stop pairing up
    let mut doubtful = vec![false; lines.len()];
    let mut doubt = lines.len();
    let mut at = 0;
    while let Some(open) = fences.get(at) {
        let mut closing = (at + 1..fences.len())
            .filter(|&k| fences[k].mark == open.mark && fences[k].length >= open.length);
        let close = example_end(lines, &fences, &plain, at, closing.clone()).or_else(|| {
            doubt = doubt.min(open.line);
            let inner = closing.next()?;
            let bare = |k: &usize| fences[*k].info.is_empty();
            let mut after = closing.clone().map(|k| bare(&k));
            let paired = after.next() == Some(true) && after.next() != Some(true);
            // Text that is no language is meant to close this block, unless the fence
            // forms a block with the next one and this block was never closed
            if fences[inner].has_language() || paired {
                closing.find(bare)
            } else {
                Some(inner)
            }
        });
        let Some(close) = close else {
            // Open to the end of the file, so some fences may have been paired wrong
            code[open.line..].fill(true);
            doubt = 0;
            break;
        };
        let block = open.line..=fences[close].line;
        if open.info.is_empty() && close == at + 1 {
            // After a stray fence, a closing and an opening one look like this too
            doubtful[block.clone()].fill(true);
        }
        code[block].fill(true);
        at = close + 1;
    }
    for (i, code) in code.iter_mut().enumerate() {
        *code &= plain[i] || !(doubtful[i] || i >= doubt);
    }
    code
}

/// The fence that ends a block whose inner fences pair up: the first bare one left when
/// each fence with text is paired with the next bare one. A Markdown example can hold any
/// number of blocks in other languages. Any other block may instead have lost its closing
/// fence, so it can hold only one, and none with a heading. One without a language, or
/// with plain text, can hold several if the pairing leaves no other bare fence over up to
/// the end of the file, and plain alternation hides the headings in it too.
fn example_end(
    lines: &[&str],
    fences: &[Fence],
    plain: &[bool],
    open: usize,
    closing: impl Iterator<Item = usize>,
) -> Option<usize> {
    let language = fences[open].language();
    let markdown = matches!(language.as_str(), "markdown" | "md" | "mdx");
    let text = matches!(language.as_str(), "" | "text" | "txt" | "plaintext");
    let hidden = |i: usize| plain[i] || heading(lines[i]).is_none();
    let paired = |pair: &[Fence]| match pair {
        [start, end] => !start.info.is_empty() && end.info.is_empty(),
        _ => false,
    };
    let mut inner: Option<&Fence> = None;
    let mut blocks = 0;
    for k in closing {
        let fence = &fences[k];
        match (inner.take(), fence.info.is_empty()) {
            (None, true) => {
                let body = fences[open].line..fence.line;
                let sure = blocks < 2
                    || body.into_iter().all(hidden) && fences[k + 1..].chunks(2).all(paired);
                return sure.then_some(k);
            }
            (None, false) if blocks == 0 || text && fence.has_language() => inner = Some(fence),
            (Some(start), true) => {
                let example = markdown && language != start.language();
                if !(example && start.has_language())
                    && lines[start.line..fence.line]
                        .iter()
                        .any(|line| heading(line).is_some())
                {
                    return None;
                }
                blocks += usize::from(!example);
            }
            _ => return None,
        }
    }
    None
}

/// The level and text of what looks like a heading, wherever it stands.
fn heading(line: &str) -> Option<(usize, &str)> {
    let text = line.trim();
    let level = text.bytes().take_while(|&b| b == b'#').count();
    ((1..=4).contains(&level) && line.trim_start().as_bytes().get(level) == Some(&b' '))
        .then_some((level, text))
}

/// The lines, with those that hold no Markdown left empty: front matter and closed HTML
/// blocks whose text is not read as Markdown, such as a comment. A `#` in them is no
/// heading and a fence in them opens no code block.
fn markdown_only<'a>(lines: &[&'a str]) -> Vec<&'a str> {
    let mut out = lines.to_vec();
    let start = front_matter_end(lines).map_or(0, |end| end + 1);
    out[..start].fill("");
    let mut open: Option<Fence> = None;
    // How the blocks end that were looked for and are not there any more
    let mut unclosed: Vec<&str> = Vec::new();
    let mut i = start;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if let Some(found) = fence(i, line) {
            open = match open {
                Some(open)
                    if open.mark != found.mark
                        || open.length > found.length
                        || !found.info.is_empty() =>
                {
                    Some(open)
                }
                Some(_) => None,
                None => Some(found),
            };
        } else if open.is_none()
            && let Some(close) = html_block(line.trim_start())
            && !unclosed.contains(&close)
        {
            let closes = |line: &&str| line.to_ascii_lowercase().contains(close);
            match lines[i - 1..].iter().position(closes) {
                Some(length) => {
                    out[i - 1..i + length].fill("");
                    i += length;
                }
                None => unclosed.push(close),
            }
        }
    }
    out
}

/// What ends the HTML block that starts here, for those that can hold empty lines.
fn html_block(text: &str) -> Option<&'static str> {
    if text.starts_with("<!--") {
        return Some("-->");
    }
    let tag = text.strip_prefix('<')?;
    let end = tag.find(|c: char| !c.is_ascii_alphanumeric());
    match tag[..end.unwrap_or(tag.len())]
        .to_ascii_lowercase()
        .as_str()
    {
        "pre" => Some("</pre>"),
        "script" => Some("</script>"),
        "style" => Some("</style>"),
        "textarea" => Some("</textarea>"),
        _ => None,
    }
}

/// The last line of the front matter: YAML between two `---`, or TOML between two `+++`.
/// Text between two rules looks the same, but is no list of keys.
fn front_matter_end(lines: &[&str]) -> Option<usize> {
    let mark = lines.first()?.trim_end();
    if mark != "---" && mark != "+++" {
        return None;
    }
    let closes = |line: &&str| line.trim_end() == mark || mark == "---" && line.trim_end() == "...";
    let end = lines[1..].iter().position(closes)? + 1;
    let mut keys = 0;
    for line in &lines[1..end] {
        if line.is_empty() || line.starts_with([' ', '\t', '#', '-', '[', ']', '}']) {
            continue;
        }
        let key = match mark {
            "---" => yaml_mapping_colon(line),
            _ => line.find('='),
        };
        key?;
        keys += 1;
    }
    (keys > 0).then_some(end)
}

/// How far a line is indented in columns, where a tab goes to the next multiple of 4, and
/// its text. The line starts at `column`.
fn columns(line: &str, column: usize) -> (usize, &str) {
    let text = line.trim_start_matches([' ', '\t']);
    let indent = line[..line.len() - text.len()].bytes();
    let next = |at: usize, b| if b == b'\t' { at / 4 * 4 + 4 } else { at + 1 };
    (indent.fold(column, next), text)
}

/// The length of the bullet or number that starts a list item, and whether it can stand
/// directly below text.
fn list_marker(text: &str) -> Option<(usize, bool)> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let length = match text.as_bytes().get(digits)? {
        b'-' | b'*' | b'+' if digits == 0 => 1,
        b'.' | b')' if (1..=9).contains(&digits) => digits + 1,
        _ => return None,
    };
    let rest = &text[length..];
    let item = rest.is_empty() || rest.starts_with([' ', '\t']);
    item.then_some((
        length,
        !rest.trim().is_empty() && (digits == 0 || &text[..digits] == "1"),
    ))
}

fn is_rule(text: &str) -> bool {
    let marks = || text.chars().filter(|c| !c.is_whitespace());
    marks().count() >= 3
        && ['-', '*', '_']
            .iter()
            .any(|&mark| marks().all(|c| c == mark))
}

/// Whether a line that no paragraph goes on into starts no paragraph: a quote, a link
/// definition or HTML on lines of its own.
fn starts_no_paragraph(text: &str) -> bool {
    const BLOCKS: [&str; 17] = [
        "blockquote",
        "center",
        "details",
        "div",
        "dl",
        "h1",
        "h2",
        "h3",
        "h4",
        "li",
        "ol",
        "p",
        "section",
        "summary",
        "table",
        "tr",
        "ul",
    ];
    if text.starts_with('[') && text.contains("]:") || text.starts_with('>') {
        return true;
    }
    let Some(tag) = text.strip_prefix('<') else {
        return false;
    };
    let tag = tag.trim_start_matches('/');
    let end = tag.find(|c: char| !c.is_ascii_alphanumeric());
    let name = tag[..end.unwrap_or(tag.len())].to_ascii_lowercase();
    BLOCKS.contains(&name.as_str()) || text.find('>') == Some(text.trim_end().len() - 1)
}

/// A heading: its first line, its level and its text.
type Heading = (usize, usize, String);

/// The headings, as in CommonMark: `# Title`, or a paragraph above a line of `=` or `-`.
/// Text that is indented by four columns more than what it stands in is code.
fn headings(lines: &[&str]) -> Vec<Heading> {
    let lines = markdown_only(lines);
    let code = code_lines(&lines);
    // In MDX, which has components such as `<Tab>`, indented text is no code
    let component = |line: &str| {
        let tag = line.trim_start().strip_prefix('<').map(str::as_bytes);
        matches!(tag, Some([first, next, ..]) if first.is_ascii_uppercase() && next.is_ascii_lowercase())
    };
    let mdx = (lines.iter().zip(&code)).any(|(line, code)| !code && component(line));
    let mut out: Vec<Heading> = Vec::new();
    // Where the text of each list item around the line starts
    let mut items: Vec<usize> = Vec::new();
    // The first line of the paragraph so far, and whether a `---` makes it a heading
    let mut paragraph: Option<(usize, bool)> = None;
    for (i, line) in lines.iter().enumerate() {
        if code[i] || line.trim().is_empty() {
            paragraph = None;
            continue;
        }
        let (mut column, mut text) = columns(line, 0);
        let level = text.bytes().take_while(|&b| b == b'#').count();
        let is_heading = (1..=6).contains(&level)
            && matches!(
                text.as_bytes().get(level),
                None | Some(b' ' | b'\t' | b'\r')
            );
        let starts_block = is_heading
            || is_rule(text)
            || list_marker(text).is_some_and(|(_, below)| below || paragraph.is_none());
        // Text directly below an item belongs to it wherever it starts
        if starts_block || paragraph.is_none() {
            while items.last().is_some_and(|&item| item > column) {
                items.pop();
            }
        }
        let item = items.last().copied().unwrap_or(0);
        if column >= item + 4 && !mdx {
            // Code, or more text of the paragraph above
            continue;
        }
        if is_heading {
            out.push((i, level, text.trim_end().to_string()));
            paragraph = None;
            continue;
        }
        let underline = text.trim_end();
        let mark = ['=', '-']
            .iter()
            .position(|&mark| underline.chars().all(|c| c == mark));
        if let (Some((start, true)), Some(mark)) = (paragraph, mark) {
            let title: Vec<&str> = lines[start..i].iter().map(|line| line.trim()).collect();
            out.push((start, mark + 1, preview(&title.join(" "), 110)));
            paragraph = None;
            continue;
        }
        if is_rule(text) {
            paragraph = None;
            continue;
        }
        while let Some((length, below)) = list_marker(text)
            && (below || paragraph.is_none())
        {
            let (start, rest) = columns(&text[length..], column + length);
            // An item can start with code, which is no part of the marker
            let own = if rest.is_empty() || start > column + length + 4 {
                column + length + 1
            } else {
                start
            };
            items.push(own);
            paragraph = None;
            if own < start || rest.is_empty() {
                break;
            }
            (column, text) = (start, rest);
        }
        paragraph = paragraph.or(Some((i, items.is_empty() && !starts_no_paragraph(text))));
    }
    out
}

pub(super) fn outline_markdown(lines: &[&str]) -> Vec<String> {
    let headings = headings(lines);
    let mut out = Vec::with_capacity(headings.len());
    for (idx, (line_idx, level, text)) in headings.iter().enumerate() {
        let end_idx = headings
            .iter()
            .skip(idx + 1)
            .find(|(_, l, _)| l <= level)
            .map(|(next_i, _, _)| next_i.saturating_sub(1))
            .unwrap_or_else(|| lines.len().saturating_sub(1));
        let range = format!("L{}-{}", line_idx + 1, end_idx + 1);
        out.push(format!("{range:>11}| {text}"));
    }
    out
}

/// The length of the string that starts here, with its quotes.
fn json_string(text: &str) -> Option<usize> {
    let mut escaped = true;
    text.bytes()
        .position(|b| {
            let ends = b == b'"' && !escaped;
            escaped = b == b'\\' && !escaped;
            ends
        })
        .map(|end| end + 1)
}

/// The key that starts here, without its quotes, and what follows its colon.
pub(super) fn json_key(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('"').map(|_| text)?;
    let end = json_string(text)?;
    let value = text[end..].trim_start().strip_prefix(':')?;
    Some((&text[1..end - 1], value.trim()))
}

/// The keys of the two outer levels that start a line, each with the lines of its value.
/// The brackets tell the level: files are indented by tabs or any number of blanks.
pub(super) fn outline_json(lines: &[&str]) -> Vec<String> {
    let mut keys: Vec<(usize, usize, String)> = Vec::new();
    // The keys whose value goes on, each with the brackets around it
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut depth = 0usize;
    let mut in_comment = false;
    // The last line with something other than a comment
    let mut last = 0;
    for (i, raw) in lines.iter().enumerate() {
        let mut rest = raw.trim();
        if !in_comment
            && (1..=2).contains(&depth)
            && let Some((key, value)) = json_key(rest)
        {
            open.push((keys.len(), depth));
            keys.push((i, i, format!("\"{key}\": {}", preview(value, 40))));
        }
        while let Some(c) = rest.chars().next() {
            if in_comment {
                in_comment = !rest.contains("*/");
                rest = rest.split_once("*/").map_or("", |(_, rest)| rest);
                continue;
            }
            if let Some(comment) = rest.strip_prefix("/*") {
                in_comment = true;
                rest = comment;
                continue;
            }
            if rest.starts_with("//") {
                break;
            }
            // A value ends at the comma or bracket after it
            let level = depth;
            match c {
                '{' | '[' => depth += 1,
                '}' | ']' => depth = depth.saturating_sub(1),
                _ => {}
            }
            if c == ',' || depth < level {
                while let Some(&(key, _)) = open.last().filter(|(_, around)| *around >= level) {
                    keys[key].1 = last;
                    open.pop();
                }
            }
            if !c.is_whitespace() {
                last = i;
            }
            let length = match c {
                '"' => json_string(rest).unwrap_or(rest.len()),
                _ => c.len_utf8(),
            };
            rest = &rest[length..];
        }
    }
    for (key, _) in open {
        keys[key].1 = last;
    }
    keys.into_iter()
        .map(|(start, end, label)| format!("{:>11}| {label}", yaml_range(start + 1, end + 1)))
        .collect()
}

/// The value, cut to `width` bytes with an ellipsis when it is longer.
fn preview(value: &str, width: usize) -> String {
    if value.len() > width {
        preview_prefix(value, width - 3)
    } else {
        value.to_string()
    }
}

const YAML_CHILD_SECTION_MIN_LINES: usize = 20;
const YAML_CHILD_LIMIT: usize = 8;

#[derive(Clone)]
pub(super) struct YamlEntry {
    pub(super) raw_key: String,
    pub(super) key: String,
    pub(super) path: String,
    pub(super) parent: Option<String>,
    pub(super) parent_start: Option<usize>,
    pub(super) start: usize,
    pub(super) end: usize,
    value: String,
}

struct YamlKeyLine {
    index: usize,
    document: usize,
    indent: usize,
    raw_key: String,
    key: String,
    value: String,
}

pub(super) fn yaml_entries(lines: &[&str]) -> Vec<YamlEntry> {
    let (keys, boundaries) = scan_yaml_keys(lines);
    let roots: Vec<usize> = keys
        .iter()
        .enumerate()
        .filter_map(|(idx, key)| (key.indent == 0).then_some(idx))
        .collect();
    let root_names: std::collections::BTreeSet<&str> =
        roots.iter().map(|idx| keys[*idx].key.as_str()).collect();
    let mut entries = Vec::new();
    let mut boundary_idx = 0;

    for (root_pos, &key_idx) in roots.iter().enumerate() {
        let root = &keys[key_idx];
        while boundaries
            .get(boundary_idx)
            .is_some_and(|boundary| *boundary <= root.index)
        {
            boundary_idx += 1;
        }
        let boundary = boundaries.get(boundary_idx).copied().unwrap_or(lines.len());
        let next_root = roots
            .get(root_pos + 1)
            .map(|idx| &keys[*idx])
            .filter(|next| next.document == root.document)
            .map(|next| next.index)
            .unwrap_or(boundary);
        let root_end = next_root.min(boundary);
        let start = root.index + 1;
        let end = root_end.max(start);
        entries.push(YamlEntry {
            raw_key: root.raw_key.clone(),
            key: root.key.clone(),
            path: root.key.clone(),
            parent: None,
            parent_start: None,
            start,
            end,
            value: root.value.clone(),
        });

        if root.key.contains('.')
            || yaml_value_header(&mut root.value.split_whitespace())
                .is_some_and(|header| !header.starts_with('#'))
        {
            continue;
        }
        let section_end = keys.partition_point(|key| key.index < root_end);
        let child_keys = &keys[key_idx + 1..section_end];
        let Some(child_indent) = child_keys.first().map(|key| key.indent) else {
            continue;
        };
        if child_indent == 0 {
            continue;
        }
        let siblings: Vec<usize> = child_keys
            .iter()
            .enumerate()
            .filter_map(|(idx, key)| (key.indent == child_indent).then_some(idx))
            .collect();
        for (idx, &child_idx) in siblings.iter().enumerate() {
            let child = &child_keys[child_idx];
            let child_end = siblings
                .get(idx + 1)
                .map(|next| child_keys[*next].index)
                .unwrap_or(root_end)
                .min(root_end);
            if child.key.contains('.') {
                continue;
            }
            let path = format!("{}.{}", root.key, child.key);
            if root_names.contains(path.as_str()) {
                continue;
            }
            entries.push(YamlEntry {
                raw_key: child.raw_key.clone(),
                key: child.key.clone(),
                path,
                parent: Some(root.key.clone()),
                parent_start: Some(start),
                start: child.index + 1,
                end: child_end.max(child.index + 1),
                value: child.value.clone(),
            });
        }
    }
    entries
}

pub(super) fn outline_yaml(lines: &[&str]) -> Vec<String> {
    outline_yaml_children(lines, YAML_CHILD_LIMIT)
}

/// The YAML outline, listing up to `child_limit` child paths of each large root key.
pub(super) fn outline_yaml_children(lines: &[&str], child_limit: usize) -> Vec<String> {
    let entries = yaml_entries(lines);
    let mut out = Vec::new();
    let mut idx = 0;
    while let Some(entry) = entries.get(idx) {
        if entry.parent.is_some() {
            idx += 1;
            continue;
        }
        let preview = preview(&entry.value, 50);
        let label = if preview.is_empty() {
            format!("{}:", entry.raw_key)
        } else {
            format!("{}: {preview}", entry.raw_key)
        };
        out.push(format!(
            "{:>11}| {label}",
            yaml_range(entry.start, entry.end)
        ));
        let show_children =
            entry.end.saturating_sub(entry.start).saturating_add(1) >= YAML_CHILD_SECTION_MIN_LINES;
        idx += 1;
        let mut shown = 0;
        while let Some(child) = entries
            .get(idx)
            .filter(|child| child.parent_start == Some(entry.start))
        {
            if show_children && shown < child_limit {
                out.push(format!(
                    "{:>11}|   {}",
                    yaml_range(child.start, child.end),
                    child.path
                ));
                shown += 1;
            }
            idx += 1;
        }
    }
    out
}

pub(super) fn yaml_range(start: usize, end: usize) -> String {
    if start == end {
        format!("L{start}")
    } else {
        format!("L{start}-{end}")
    }
}

fn scan_yaml_keys(lines: &[&str]) -> (Vec<YamlKeyLine>, Vec<usize>) {
    let mut keys = Vec::new();
    let mut boundaries = Vec::new();
    let mut document = 0;
    let mut scalar_indent = None;
    let mut sequence_indents: Vec<usize> = Vec::new();

    for (index, raw) in lines.iter().enumerate() {
        let indent = raw.bytes().take_while(|byte| *byte == b' ').count();
        let trimmed = raw[indent..].trim_end();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if scalar_indent.is_some_and(|parent| indent > parent) {
            continue;
        }
        scalar_indent = None;
        if indent == 0 && is_yaml_boundary(trimmed) {
            boundaries.push(index);
            document += 1;
            sequence_indents.clear();
            continue;
        }
        while sequence_indents
            .last()
            .is_some_and(|level| indent <= *level)
        {
            sequence_indents.pop();
        }
        if trimmed == "-" || trimmed.starts_with("- ") {
            sequence_indents.push(indent);
            continue;
        }
        if sequence_indents.last().is_some_and(|level| indent > *level) {
            continue;
        }
        if raw.starts_with('\t')
            || trimmed.starts_with('?') && trimmed.as_bytes().get(1) == Some(&b' ')
        {
            continue;
        }
        let Some(colon) = yaml_mapping_colon(trimmed) else {
            continue;
        };
        let raw_key = trimmed[..colon].trim();
        if raw_key.is_empty() {
            continue;
        }
        let key = unquote_yaml_key(raw_key);
        let value = trimmed[colon + 1..].trim().to_string();
        keys.push(YamlKeyLine {
            index,
            document,
            indent,
            raw_key: raw_key.to_string(),
            key,
            value: value.clone(),
        });
        if is_block_scalar(&value) {
            scalar_indent = Some(indent);
        }
    }
    (keys, boundaries)
}

fn is_yaml_boundary(line: &str) -> bool {
    ["---", "..."].iter().any(|marker| {
        line == *marker
            || line.strip_prefix(marker).is_some_and(|rest| {
                rest.starts_with([' ', '\t'])
                    && rest.trim_start_matches([' ', '\t']).starts_with('#')
            })
    })
}

fn yaml_mapping_colon(line: &str) -> Option<usize> {
    let mut chars = line.char_indices().peekable();
    if let Some(&(_, quote @ ('\'' | '"'))) = chars.peek() {
        chars.next();
        while let Some((_, ch)) = chars.next() {
            if quote == '"' && ch == '\\' {
                chars.next();
            } else if ch == quote {
                if quote == '\'' && chars.peek().is_some_and(|(_, next)| *next == quote) {
                    chars.next();
                    continue;
                }
                let (index, separator) = chars.find(|(_, ch)| !ch.is_whitespace())?;
                return (separator == ':'
                    && chars.peek().is_none_or(|(_, next)| next.is_whitespace()))
                .then_some(index);
            }
        }
        return None;
    }
    while let Some((index, ch)) = chars.next() {
        if ch == ':' && chars.peek().is_none_or(|(_, next)| next.is_whitespace()) {
            return Some(index);
        }
    }
    None
}

fn unquote_yaml_key(key: &str) -> String {
    if key.len() >= 2 && key.starts_with('\'') && key.ends_with('\'') {
        key[1..key.len() - 1].replace("''", "'")
    } else if key.len() >= 2 && key.starts_with('"') && key.ends_with('"') {
        key[1..key.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
    } else {
        key.to_string()
    }
}

fn yaml_value_header<'a>(tokens: &mut std::str::SplitWhitespace<'a>) -> Option<&'a str> {
    tokens.find(|token| !token.starts_with(['&', '!']))
}

fn is_block_scalar(value: &str) -> bool {
    let mut tokens = value.split_whitespace();
    let Some(header) = yaml_value_header(&mut tokens) else {
        return false;
    };
    let Some(marker) = header.chars().next() else {
        return false;
    };
    if marker != '|' && marker != '>' {
        return false;
    }
    if !header[marker.len_utf8()..]
        .chars()
        .all(|ch| matches!(ch, '+' | '-' | '0'..='9'))
    {
        return false;
    }
    let trailing = tokens.collect::<Vec<_>>().join(" ");
    trailing.is_empty() || trailing.starts_with('#')
}

fn preview_prefix(value: &str, mut end: usize) -> String {
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &value[..end])
}
