//! Shortens a file without reading its language: equal lines of a log become one, and very
//! long lines are cut. Everything else is shown as the file has it.

use crate::lang::Language;

const LONG_LINE_THRESHOLD: usize = 500;
const LONG_LINE_KEEP: usize = 240;

#[derive(Debug, PartialEq, Eq)]
pub struct Shortened {
    /// The first of the lines it stands for
    pub num: usize,
    pub text: String,
    /// Characters left out at its end
    pub cut: usize,
    /// How many equal lines in a row it stands for
    pub times: usize,
}

/// `lines` are those of a file from line `first` on, each with its CR if it has one. Only a
/// line that stands for itself and is whole keeps it.
pub fn shorten_lines(lines: &[&str], first: usize, lang: Language) -> Vec<Shortened> {
    let mut out = Vec::with_capacity(lines.len());
    let mut rest = lines;
    while let Some(&line) = rest.first() {
        // In code and data each line counts, in a log three equal ones say no more than one
        let equal = match lang {
            Language::Generic if !line.trim().is_empty() => {
                rest.iter().take_while(|next| **next == line).count()
            }
            _ => 1,
        };
        let times = if equal < 3 { 1 } else { equal };
        let bare = line.strip_suffix('\r').unwrap_or(line);
        let mut end = bare.len();
        if end > LONG_LINE_THRESHOLD {
            end = LONG_LINE_KEEP;
            while !bare.is_char_boundary(end) {
                end -= 1;
            }
        }
        let whole = times == 1 && end == bare.len();
        out.push(Shortened {
            num: first + lines.len() - rest.len(),
            text: if whole { line } else { &bare[..end] }.to_string(),
            cut: bare[end..].chars().count(),
            times,
        });
        rest = &rest[times..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(lines: &[&str], lang: Language) -> Vec<(usize, String, usize, usize)> {
        shorten_lines(lines, 5, lang)
            .into_iter()
            .map(|row| (row.num, row.text, row.cut, row.times))
            .collect()
    }

    #[test]
    fn only_equal_lines_of_a_log_are_merged() {
        let lines = ["a\r", "a\r", "a\r", "b", "b", "", "", "", "c\r", "c"];
        let row = |num, text: &str, times| (num, text.to_string(), 0, times);
        assert_eq!(
            shown(&lines, Language::Generic),
            [
                row(5, "a", 3),
                row(8, "b", 1),
                row(9, "b", 1),
                row(10, "", 1),
                row(11, "", 1),
                row(12, "", 1),
                row(13, "c\r", 1),
                row(14, "c", 1),
            ]
        );
        for lang in [Language::Code, Language::Rust, Language::Sql] {
            let expected: Vec<_> = (5..).zip(lines).map(|(n, l)| row(n, l, 1)).collect();
            assert_eq!(shown(&lines, lang), expected);
        }
    }

    #[test]
    fn a_very_long_line_is_cut_between_characters() {
        // `é` is two bytes and stands across the place of the cut
        let long = format!("{}é{}\r", "x".repeat(239), "y".repeat(300));
        let fits = format!("{}\r", "é".repeat(250));
        assert_eq!(
            shown(&[&long, &fits], Language::Rust),
            [(5, "x".repeat(239), 301, 1), (6, fits.clone(), 0, 1)]
        );
        // Lines that differ only at their end are not equal
        let other = format!("{long}z");
        assert_eq!(shown(&[&long, &long, &other], Language::Generic).len(), 3);
    }
}
