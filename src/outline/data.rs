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

/// The level and text of a heading the outline lists.
fn heading(line: &str) -> Option<(usize, &str)> {
    let text = line.trim();
    let level = text.bytes().take_while(|&b| b == b'#').count();
    ((1..=4).contains(&level) && line.trim_start().as_bytes().get(level) == Some(&b' '))
        .then_some((level, text))
}

pub(super) fn outline_markdown(lines: &[&str]) -> Vec<String> {
    let mut headings: Vec<(usize, usize, &str)> = Vec::new();
    let code = code_lines(lines);
    for (i, raw) in lines.iter().enumerate().filter(|&(i, _)| !code[i]) {
        if let Some((level, text)) = heading(raw) {
            headings.push((i, level, text));
        }
    }

    let mut out = Vec::with_capacity(headings.len());
    for (idx, &(line_idx, level, text)) in headings.iter().enumerate() {
        let end_idx = headings
            .iter()
            .skip(idx + 1)
            .find(|&&(_, l, _)| l <= level)
            .map(|&(next_i, _, _)| next_i.saturating_sub(1))
            .unwrap_or_else(|| lines.len().saturating_sub(1));
        let range = format!("L{}-{}", line_idx + 1, end_idx + 1);
        out.push(format!("{range:>11}| {text}"));
    }
    out
}

pub(super) fn outline_json(lines: &[&str]) -> Vec<String> {
    // Emit top-level keys (indentation 1-4 spaces) with approximate ranges
    let mut keys: Vec<(usize, usize, String)> = Vec::new();
    for (i, raw) in lines.iter().enumerate() {
        let indent = raw.len() - raw.trim_start().len();
        let trimmed = raw.trim();
        if (indent == 2 || indent == 4 || indent == 1)
            && trimmed.starts_with('"')
            && let Some(colon) = trimmed.find("\":")
        {
            let key = &trimmed[..colon + 1];
            let val_hint = trimmed[colon + 2..].trim();
            let preview = if val_hint.len() > 40 {
                preview_prefix(val_hint, 37)
            } else {
                val_hint.to_string()
            };
            keys.push((i, indent, format!("{key}: {preview}")));
        }
    }
    let mut out = Vec::with_capacity(keys.len());
    for (idx, (line_idx, indent, label)) in keys.iter().enumerate() {
        // A key's value runs until the next key at its own level or above, not its children
        let end_idx = keys[idx + 1..]
            .iter()
            .find(|(_, next_indent, _)| next_indent <= indent)
            .map(|(next_i, _, _)| next_i.saturating_sub(1))
            .unwrap_or_else(|| lines.len().saturating_sub(1));
        // Closing brackets indented less than the key close an outer object
        let mut end_idx = end_idx;
        while end_idx > *line_idx && {
            let line = lines[end_idx];
            line.trim().is_empty() || line.len() - line.trim_start().len() < *indent
        } {
            end_idx -= 1;
        }
        let range = if end_idx > *line_idx {
            format!("L{}-{}", line_idx + 1, end_idx + 1)
        } else {
            format!("L{}", line_idx + 1)
        };
        out.push(format!("{range:>11}| {label}"));
    }
    out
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
        let preview = if entry.value.len() > 50 {
            preview_prefix(&entry.value, 47)
        } else {
            entry.value.clone()
        };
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
