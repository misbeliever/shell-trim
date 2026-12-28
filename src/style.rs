use std::env;
use std::io::{self, IsTerminal};

/// Zero-dependency ANSI styling helper.
/// Automatically enabled only when stdout is a TTY and `NO_COLOR` is unset,
/// so piped output and AI agent tool calls stay 100% plain text (zero token waste).
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub color: bool,
}

impl Theme {
    pub fn detect() -> Self {
        let no_color = env::var_os("NO_COLOR").is_some();
        let force = env::var("TRM_COLOR").is_ok_and(|v| v == "1" || v == "always");
        let color = force || (!no_color && io::stdout().is_terminal());
        Self { color }
    }

    pub fn brand(&self, s: &str) -> String {
        self.wrap("1;38;5;208", s) // bold Rust orange (#F97316)
    }

    pub fn pill(&self, s: &str) -> String {
        if self.color {
            format!("\x1b[1;30;48;5;208m {s} \x1b[0m")
        } else {
            format!("[{s}]")
        }
    }

    pub fn bold(&self, s: &str) -> String {
        self.wrap("1", s)
    }

    pub fn dim(&self, s: &str) -> String {
        self.wrap("2", s)
    }

    pub fn green(&self, s: &str) -> String {
        self.wrap("38;5;42", s) // emerald
    }

    pub fn cyan(&self, s: &str) -> String {
        self.wrap("38;5;80", s) // soft teal/cyan
    }

    pub fn amber(&self, s: &str) -> String {
        self.wrap("38;5;214", s)
    }

    pub fn red(&self, s: &str) -> String {
        self.wrap("38;5;203", s)
    }

    pub fn pct_color(&self, pct: f64, text: &str) -> String {
        if pct >= 70.0 {
            self.green(text)
        } else if pct >= 30.0 {
            self.cyan(text)
        } else if pct > 0.0 {
            self.amber(text)
        } else if pct < 0.0 {
            self.red(text)
        } else {
            self.dim(text)
        }
    }

    pub fn bar(&self, pct: f64, width: usize) -> String {
        let clamped = pct.clamp(0.0, 100.0);
        let filled = ((clamped / 100.0) * width as f64).round() as usize;
        let empty = width.saturating_sub(filled);
        let full_str = "█".repeat(filled);
        let empty_str = "░".repeat(empty);
        if !self.color {
            return format!("{full_str}{empty_str}");
        }
        let colored_full = if clamped >= 70.0 {
            self.green(&full_str)
        } else if clamped >= 30.0 {
            self.cyan(&full_str)
        } else if clamped > 0.0 {
            self.amber(&full_str)
        } else {
            self.dim(&full_str)
        };
        format!("{colored_full}{}", self.dim(&empty_str))
    }

    pub fn header_rule(&self, title: &str, subtitle: &str) -> String {
        if !self.color {
            return format!(
                "{title} ({subtitle})\n─────────────────────────────────────────────────────────────────"
            );
        }
        let line = self.dim("─────────────────────────────────────────────────────────────────");
        format!(
            "{} {}\n{line}",
            self.brand(title),
            self.dim(&format!("({subtitle})"))
        )
    }

    fn wrap(&self, code: &str, s: &str) -> String {
        if self.color {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
}

pub(crate) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && plain_width(&line) + 1 + plain_width(word) > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// The end of a long path, which names the file, for a screen of limited width.
pub fn keep_end(text: &str, width: usize) -> String {
    if plain_width(text) <= width {
        return text.to_string();
    }
    let mut room = width.saturating_sub(1);
    let mut start = text.len();
    for (at, ch) in text.char_indices().rev() {
        let Some(left) = room.checked_sub(char_width(ch)) else {
            break;
        };
        (room, start) = (left, at);
    }
    format!("…{}", &text[start..])
}

pub fn fmt_compact(n: usize) -> String {
    if n < 1_000 {
        return n.to_string();
    }
    in_units(n, 1_000.0, &["K", "M", "B"])
}

/// One decimal in the smallest unit that needs fewer than `step` of it once rounded.
fn in_units(n: usize, step: f64, units: &[&str]) -> String {
    let mut value = n as f64 / step;
    let mut unit = 0;
    while (value * 10.0).round() >= step * 10.0 && unit + 1 < units.len() {
        value /= step;
        unit += 1;
    }
    format!("{value:.1}{}", units[unit])
}

pub fn fmt_compact_signed(n: isize) -> String {
    if n < 0 {
        format!("-{}", fmt_compact(n.unsigned_abs()))
    } else {
        fmt_compact(n as usize)
    }
}

pub fn fmt_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    in_units(bytes, 1024.0, &[" KB", " MB"])
}

/// Characters that a terminal draws two columns wide: East Asian ones and emoji. In doubt a
/// range is taken as wide, since a line that is too short does less harm than one that wraps.
const WIDE: [(char, char); 49] = [
    ('\u{1100}', '\u{115f}'),
    ('\u{231a}', '\u{231b}'),
    ('\u{2329}', '\u{232a}'),
    ('\u{23e9}', '\u{23f3}'),
    ('\u{25fd}', '\u{25fe}'),
    ('\u{2614}', '\u{2615}'),
    ('\u{2630}', '\u{2637}'),
    ('\u{2648}', '\u{2653}'),
    ('\u{267f}', '\u{267f}'),
    ('\u{268a}', '\u{268f}'),
    ('\u{2693}', '\u{2693}'),
    ('\u{26a1}', '\u{26a1}'),
    ('\u{26aa}', '\u{26ab}'),
    ('\u{26bd}', '\u{26be}'),
    ('\u{26c4}', '\u{26c5}'),
    ('\u{26ce}', '\u{26ce}'),
    ('\u{26d4}', '\u{26d4}'),
    ('\u{26ea}', '\u{26ea}'),
    ('\u{26f2}', '\u{26f5}'),
    ('\u{26fa}', '\u{26fa}'),
    ('\u{26fd}', '\u{26fd}'),
    ('\u{2705}', '\u{2705}'),
    ('\u{270a}', '\u{270b}'),
    ('\u{2728}', '\u{2728}'),
    ('\u{274c}', '\u{274c}'),
    ('\u{274e}', '\u{274e}'),
    ('\u{2753}', '\u{2757}'),
    ('\u{2795}', '\u{2797}'),
    ('\u{27b0}', '\u{27b0}'),
    ('\u{27bf}', '\u{27bf}'),
    ('\u{2b1b}', '\u{2b1c}'),
    ('\u{2b50}', '\u{2b50}'),
    ('\u{2b55}', '\u{2b55}'),
    ('\u{2e80}', '\u{a4cf}'),
    ('\u{a960}', '\u{a97f}'),
    ('\u{ac00}', '\u{d7a3}'),
    ('\u{f900}', '\u{faff}'),
    ('\u{fe10}', '\u{fe19}'),
    ('\u{fe30}', '\u{fe6f}'),
    ('\u{ff01}', '\u{ff60}'),
    ('\u{ffe0}', '\u{ffe6}'),
    ('\u{16fe0}', '\u{1b2ff}'),
    ('\u{1d300}', '\u{1d37f}'),
    ('\u{1f004}', '\u{1f004}'),
    ('\u{1f0cf}', '\u{1f0cf}'),
    ('\u{1f18e}', '\u{1f18e}'),
    ('\u{1f191}', '\u{1f19a}'),
    ('\u{1f200}', '\u{1faff}'),
    ('\u{20000}', '\u{3fffd}'),
];

/// Marks drawn over the character before them, and characters that show nothing.
const NO_WIDTH: [(char, char); 12] = [
    ('\u{300}', '\u{36f}'),
    ('\u{483}', '\u{489}'),
    ('\u{1160}', '\u{11ff}'), // the rest of a Korean syllable, as macOS stores file names
    ('\u{1ab0}', '\u{1aff}'),
    ('\u{1dc0}', '\u{1dff}'),
    ('\u{200b}', '\u{200f}'),
    ('\u{202a}', '\u{202e}'),
    ('\u{2060}', '\u{2064}'),
    ('\u{20d0}', '\u{20ff}'),
    ('\u{3099}', '\u{309a}'),
    ('\u{fe20}', '\u{fe2f}'),
    ('\u{feff}', '\u{feff}'),
];

/// The terminal columns that a character takes.
pub(crate) fn char_width(ch: char) -> usize {
    let within = |ranges: &[(char, char)]| {
        let next = ranges.partition_point(|&(_, last)| last < ch);
        ranges.get(next).is_some_and(|&(first, _)| first <= ch)
    };
    if ch < '\u{300}' {
        1
    } else if within(&NO_WIDTH) {
        0
    } else {
        1 + usize::from(within(&WIDE))
    }
}

/// The terminal columns of text without colors.
pub(crate) fn plain_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// `text` filled up with spaces to `width` columns. `{:<8}` counts characters instead.
pub(crate) fn pad_right(text: &str, width: usize) -> String {
    pad_cell(text, plain_width(text), width, false)
}

/// The terminal columns of text, ignoring ANSI CSI escape sequences (`\x1b[...m`).
pub fn visible_width(s: &str) -> usize {
    let mut width = 0usize;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.next() == Some('[') {
                for esc in chars.by_ref() {
                    if esc.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            width += char_width(c);
        }
    }
    width
}

/// Show control characters as `\u{1b}` or `\n`. A name from a file or a log must not break a
/// report or drive the terminal.
pub(crate) fn escape_controls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() {
            out.extend(ch.escape_default());
        } else {
            out.push(ch);
        }
    }
    out
}

/// `truncate_chars`, but keep the text at byte `at` in view: when the limit would hide it or
/// leave little after it, the front is cut too and counted.
pub(crate) fn truncate_around(text: &str, limit: usize, at: usize) -> Option<String> {
    let before = text.char_indices().take_while(|&(i, _)| i < at).count();
    let lead = limit / 3;
    if text.len() <= limit || before + lead <= limit {
        return truncate_chars(text, limit);
    }
    let front = text.chars().count().checked_sub(limit).filter(|&n| n > 0)?;
    let front = front.min(before - lead);
    let (start, _) = text.char_indices().nth(front)?;
    let rest = &text[start..];
    let shown = truncate_chars(rest, limit).unwrap_or_else(|| rest.to_string());
    Some(format!("[+{front} chars] …{shown}"))
}

/// Apply a plain-text character limit, returning None when the original fits.
pub(crate) fn truncate_chars(text: &str, limit: usize) -> Option<String> {
    if text.len() <= limit {
        return None;
    }
    let (end, _) = text.char_indices().nth(limit)?;
    let omitted = text[end..].chars().count();
    Some(format!("{}… [+{omitted} chars]", &text[..end]))
}

/// Splits plain text where the first `width` columns end, after one character at least.
pub(crate) fn split_at_width(text: &str, width: usize) -> (&str, &str) {
    let mut used = 0;
    let end = text.char_indices().find_map(|(at, ch)| {
        used += char_width(ch);
        (used > width && at > 0).then_some(at)
    });
    text.split_at(end.unwrap_or(text.len()))
}

/// Truncate a possibly ANSI-styled string to at most `max_w` terminal columns,
/// preventing terminal soft-wrapping while resetting any open ANSI sequence.
pub fn truncate_ansi(s: &str, max_w: usize) -> String {
    if visible_width(s) <= max_w {
        return s.to_string();
    }
    if max_w == 0 {
        return String::new();
    }
    let keep = max_w.saturating_sub(1);
    let mut out = String::with_capacity(s.len());
    let mut vis = 0usize;
    let mut saw_ansi = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            saw_ansi = true;
            out.push(c);
            if let Some(next) = chars.next() {
                out.push(next);
                if next == '[' {
                    for esc in chars.by_ref() {
                        out.push(esc);
                        if esc.is_ascii_alphabetic() {
                            break;
                        }
                    }
                }
            }
        } else if vis + char_width(c) <= keep {
            out.push(c);
            vis += char_width(c);
        } else {
            break;
        }
    }
    out.push('…');
    if saw_ansi {
        out.push_str("\x1b[0m");
    }
    out
}

#[derive(Debug, Clone)]
pub struct Cell {
    pub text: String,
    pub width: usize,
    pub right: bool,
}

impl Cell {
    /// Plain text; use [`Cell::styled`] for text with colors.
    pub fn left(s: impl Into<String>) -> Self {
        let text = escape_controls(&s.into());
        let width = plain_width(&text);
        Self {
            text,
            width,
            right: false,
        }
    }

    pub fn right(s: impl Into<String>) -> Self {
        let text = s.into();
        let width = plain_width(&text);
        Self {
            text,
            width,
            right: true,
        }
    }

    pub fn styled(text: String, visible_width: usize, right: bool) -> Self {
        Self {
            text,
            width: visible_width,
            right,
        }
    }
}

/// Renders a rounded Unicode box table in TTY mode, or cleanly aligned plain columns when piped.
pub fn render_table(theme: &Theme, headers: &[(&str, bool)], rows: &[Vec<Cell>]) -> Vec<String> {
    let ncols = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|(h, _)| plain_width(h)).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(ncols) {
            if cell.width > widths[i] {
                widths[i] = cell.width;
            }
        }
    }

    let mut out = Vec::new();
    if !theme.color {
        let hdr_cells: Vec<String> = headers
            .iter()
            .enumerate()
            .map(|(i, (h, r))| pad_cell(h, plain_width(h), widths[i], *r))
            .collect();
        out.push(format!("  {}", hdr_cells.join("  ")));
        for row in rows {
            let line_cells: Vec<String> = row
                .iter()
                .enumerate()
                .take(ncols)
                .map(|(i, c)| pad_cell(&c.text, c.width, widths[i], c.right))
                .collect();
            out.push(format!("  {}", line_cells.join("  ")));
        }
        return out;
    }

    let bar_seg = |w: usize| "─".repeat(w + 2);
    let top = format!(
        "╭{}╮",
        widths
            .iter()
            .map(|&w| bar_seg(w))
            .collect::<Vec<_>>()
            .join("┬")
    );
    let mid = format!(
        "├{}┤",
        widths
            .iter()
            .map(|&w| bar_seg(w))
            .collect::<Vec<_>>()
            .join("┼")
    );
    let bot = format!(
        "╰{}╯",
        widths
            .iter()
            .map(|&w| bar_seg(w))
            .collect::<Vec<_>>()
            .join("┴")
    );
    let v = theme.dim("│");

    out.push(theme.dim(&top));
    let hdr_parts: Vec<String> = headers
        .iter()
        .enumerate()
        .map(|(i, (h, r))| {
            let padded = pad_cell(h, plain_width(h), widths[i], *r);
            format!(" {} ", theme.dim(&padded))
        })
        .collect();
    out.push(format!("{v}{}{v}", hdr_parts.join(&v)));
    out.push(theme.dim(&mid));

    for row in rows {
        let parts: Vec<String> = row
            .iter()
            .enumerate()
            .take(ncols)
            .map(|(i, c)| {
                let padded = pad_cell(&c.text, c.width, widths[i], c.right);
                format!(" {padded} ")
            })
            .collect();
        out.push(format!("{v}{}{v}", parts.join(&v)));
    }
    out.push(theme.dim(&bot));
    out
}

fn pad_cell(text: &str, visible_width: usize, target_width: usize, right: bool) -> String {
    let pad = target_width.saturating_sub(visible_width);
    if right {
        format!("{}{text}", " ".repeat(pad))
    } else {
        format!("{text}{}", " ".repeat(pad))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rounded_figure_never_reaches_the_next_unit() {
        for (n, shown) in [
            (999, "999"),
            (1_000, "1.0K"),
            (999_949, "999.9K"),
            (999_960, "1.0M"),
            (1_000_000, "1.0M"),
            (999_949_999, "999.9M"),
            (999_960_000, "1.0B"),
            (5_000_000_000_000, "5000.0B"),
        ] {
            assert_eq!(fmt_compact(n), shown, "{n}");
        }
        for (n, shown) in [
            (1023, "1023 B"),
            (1024, "1.0 KB"),
            (1_048_500, "1023.9 KB"),
            (1_048_570, "1.0 MB"),
            (2_147_483_648, "2048.0 MB"),
        ] {
            assert_eq!(fmt_bytes(n), shown, "{n}");
        }
    }

    #[test]
    fn widths_count_terminal_columns() {
        // The last name is stored as macOS does, its accent apart
        for (text, width) in [
            ("a.rs", 4),
            ("漢字.rs", 7),
            ("한글", 4),
            ("ﾌｧ", 2),
            ("🚀 go", 5),
            ("…─█●✓→", 6),
            ("cafe\u{301}", 4),
        ] {
            assert_eq!(plain_width(text), width, "{text}");
        }
        for table in [&WIDE[..], &NO_WIDTH[..]] {
            assert!(table.iter().all(|(first, last)| first <= last));
            assert!(table.windows(2).all(|pair| pair[0].1 < pair[1].0));
        }
        let name = "~/漢字/ファイル.rs";
        for width in 1..20 {
            for cut in [keep_end(name, width), truncate_ansi(name, width)] {
                assert!(plain_width(&cut) <= width, "{width}: {cut}");
            }
        }
        assert_eq!(keep_end(name, 5), "….rs");
        assert_eq!(keep_end(name, 7), "…ル.rs");
        assert_eq!(
            truncate_ansi("\u{1b}[2m漢字漢\u{1b}[0m", 4),
            "\u{1b}[2m漢…\u{1b}[0m"
        );
        let row = render_table(
            &Theme { color: true },
            &[("name", false), ("n", true)],
            &[
                vec![Cell::left("漢字漢字"), Cell::right("1")],
                vec![Cell::left("abc"), Cell::right("2")],
            ],
        );
        assert!(row.iter().all(|line| visible_width(line) == 16), "{row:?}");
    }
}
