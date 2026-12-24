use super::compact_signature;

pub(super) fn outline_python(lines: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut import_start: Option<usize> = None;
    let mut import_end = 0;
    let mut import_count = 0;

    let flush_imports = |out: &mut Vec<String>,
                         import_start: &mut Option<usize>,
                         import_end: usize,
                         import_count: &mut usize| {
        if let Some(start) = import_start.take() {
            let range = if start == import_end {
                format!("L{}", start + 1)
            } else {
                format!("L{}-{}", start + 1, import_end + 1)
            };
            out.push(format!("{range:>11}| # {} imports", *import_count));
            *import_count = 0;
        }
    };

    let scan = scan_python(lines);
    let in_text: Vec<bool> = scan.iter().map(|(text, _)| *text).collect();
    let parens: Vec<i32> = scan.iter().map(|(_, parens)| *parens).collect();
    while i < lines.len() {
        if in_text[i] {
            i += 1;
            continue;
        }
        let raw = lines[i];
        let trimmed = raw.trim();
        let indent = raw.len() - raw.trim_start().len();

        if indent == 0 && (trimmed.starts_with("import ") || trimmed.starts_with("from ")) {
            if import_start.is_none() {
                import_start = Some(i);
            }
            import_end = i;
            import_count += 1;
            i += 1;
            continue;
        } else if !trimmed.is_empty() {
            flush_imports(&mut out, &mut import_start, import_end, &mut import_count);
        }

        if trimmed.starts_with("class ")
            || trimmed.starts_with("def ")
            || trimmed.starts_with("async def ")
        {
            let start = find_python_decorator_start(lines, &parens, i, indent);
            // A signature split over lines ends where its brackets close
            let mut end = i;
            let mut open = -parens[i];
            while open > 0 && end + 1 < lines.len() {
                end += 1;
                open -= parens[end];
            }
            // Find end of indented block
            let mut j = end + 1;
            while j < lines.len() {
                if in_text[j] {
                    end = j;
                    j += 1;
                    continue;
                }
                let lt = lines[j].trim();
                if lt.is_empty() || lt.starts_with('#') {
                    j += 1;
                    continue;
                }
                let j_indent = lines[j].len() - lines[j].trim_start().len();
                if j_indent <= indent {
                    break;
                }
                end = j;
                j += 1;
            }
            let range = if end > start {
                format!("L{}-{}", start + 1, end + 1)
            } else {
                format!("L{}", start + 1)
            };
            let pad = " ".repeat(indent.min(8));
            out.push(format!("{range:>11}| {pad}{}", compact_signature(trimmed)));
        }

        i += 1;
    }

    flush_imports(&mut out, &mut import_start, import_end, &mut import_count);
    out
}

/// For each line: whether it starts inside a triple-quoted string, where indentation and
/// keywords are text, and its closing minus opening brackets outside strings and comments.
fn scan_python(lines: &[&str]) -> Vec<(bool, i32)> {
    let mut open: Option<&[u8]> = None;
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let starts_in_text = open.is_some();
        let mut parens = 0;
        let b = line.as_bytes();
        let mut quote = None;
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\' {
                i += 2;
            } else if let Some(mark) = open {
                if b[i..].starts_with(mark) {
                    open = None;
                    i += 3;
                } else {
                    i += 1;
                }
            } else {
                if quote.is_some() {
                    quote = quote.filter(|&q| q != b[i]);
                } else if b[i] == b'#' {
                    break;
                } else if matches!(b[i], b'"' | b'\'') {
                    let mark: &[u8] = if b[i] == b'"' { b"\"\"\"" } else { b"'''" };
                    if b[i..].starts_with(mark) {
                        open = Some(mark);
                        i += 3;
                        continue;
                    }
                    quote = Some(b[i]);
                } else {
                    match b[i] {
                        b')' | b']' | b'}' => parens += 1,
                        b'(' | b'[' | b'{' => parens -= 1,
                        _ => {}
                    }
                }
                i += 1;
            }
        }
        out.push((starts_in_text, parens));
    }
    out
}

/// Walk backward from a Python `class`/`def`/`async def` line to include any
/// immediately preceding `@decorator` lines (including stacked and multi-line decorators).
fn find_python_decorator_start(
    lines: &[&str],
    parens: &[i32],
    decl_idx: usize,
    decl_indent: usize,
) -> usize {
    let mut start = decl_idx;
    let mut k = decl_idx;
    let mut paren_depth: i32 = 0;

    while k > 0 {
        k -= 1;
        let line = lines[k];
        let trimmed = line.trim();
        let line_indent = line.len() - line.trim_start().len();

        if paren_depth > 0 {
            // Read with the whole file, so brackets in a triple-quoted string are not
            paren_depth += parens[k];
            if paren_depth <= 0 {
                paren_depth = 0;
                if trimmed.starts_with('@') && line_indent == decl_indent {
                    start = k;
                } else {
                    break;
                }
            }
            continue;
        }

        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        if trimmed.starts_with('@') && line_indent == decl_indent {
            start = k;
            continue;
        }

        let delta = parens[k];
        if delta > 0 && line_indent >= decl_indent {
            paren_depth = delta;
            continue;
        }

        break;
    }

    start
}
