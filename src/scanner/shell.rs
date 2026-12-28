//! Tells the comments of a shell script from its strings and heredocs.

use std::collections::VecDeque;

/// What goes on until its own end, whatever quotes are around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Open {
    /// `"…"`
    Double,
    /// `'…'`
    Single,
    /// `$'…'`, the one single quote with escapes
    Ansi,
    /// `$(…)` inside one of the others, with how many brackets are open in it. Elsewhere it
    /// is code in code, which needs no end
    Command(usize),
    /// `${…}`, where `#` never starts a comment
    Parameter,
    Backtick,
}

/// A body that begins below its line.
struct Heredoc {
    end: String,
    /// `<<-`: tabs before the closing word do not count
    tabs: bool,
    /// Unquoted, so a trailing `\` joins its lines
    joins: bool,
}

/// How deep strings may nest before this reader gives up
const MAX_DEPTH: usize = 64;

#[derive(Default)]
pub(crate) struct ShellScanner {
    /// Innermost last
    open: Vec<Open>,
    heredocs: VecDeque<Heredoc>,
    /// Something whose end cannot be told, or that shells read differently: the rest is text
    lost: bool,
    /// The line before ended in an unpaired `\`
    continuing: bool,
    /// … directly after a word, which this line then extends
    glued: bool,
}

impl ShellScanner {
    /// The code of the next line, up to its comment. `None` for a line that is in a string or
    /// heredoc, or that a `\` joins to another: it is only right as it is written.
    pub(crate) fn line<'a>(&mut self, line: &'a str) -> Option<&'a str> {
        if self.lost || self.heredoc_line(line) {
            return None;
        }
        let b = line.as_bytes();
        let starts_open = !self.open.is_empty();
        let mut comment = None;
        // Where the last `\x` ended: that character cannot end a word
        let mut escaped_end = None;
        // Between `((` and `))`, as far as this line tells
        let mut arithmetic = false;
        // What was open at a `#` that starts a comment in one shell and a pattern in another
        let mut doubt = None;
        let mut continues = false;
        let mut i = 0;
        while i < b.len() && !self.lost {
            let rest = &b[i..];
            let top = self.open.last().copied();
            if rest[0] == b'\\' && top != Some(Open::Single) {
                continues = rest.len() == 1;
                i += 2;
                escaped_end = Some(i);
                continue;
            }
            i += 1;
            // In backticks the next one ends them all, whatever is open in them
            if rest[0] == b'`' && top != Some(Open::Backtick) && self.open.contains(&Open::Backtick)
            {
                self.lost = true;
                break;
            }
            let in_code = matches!(top, None | Some(Open::Command(_) | Open::Backtick));
            match (rest[0], top) {
                (b'\'', Some(Open::Single | Open::Ansi)) | (b'"', Some(Open::Double)) => {
                    self.open.pop();
                }
                (_, Some(Open::Single | Open::Ansi)) => {}
                (b'}', Some(Open::Parameter)) | (b'`', Some(Open::Backtick)) => {
                    self.open.pop();
                }
                (b'`', _) => self.open.push(Open::Backtick),
                (b'$', _) if rest.starts_with(b"${") => {
                    self.open.push(Open::Parameter);
                    i += 1;
                }
                (b'$', Some(_)) if rest.starts_with(b"$(") => {
                    self.open.push(Open::Command(0));
                    i += 1;
                }
                (_, Some(Open::Double)) => {}
                (b'"', _) => self.open.push(Open::Double),
                (b'\'', Some(Open::Parameter)) if self.in_quoted_parameter() => {
                    // `"${a:-'}'}"`: a quote for some shells and operators, and text for
                    // others. Both read it the same if nothing in it has a meaning
                    match plain_quote(&b[i..], b[..i - 1].ends_with(b"$")) {
                        Some(len) => i += len,
                        None => self.lost = true,
                    }
                }
                (b'\'', _) => {
                    let ansi = b[..i - 1].ends_with(b"$");
                    self.open.push(if ansi { Open::Ansi } else { Open::Single });
                }
                (b'<', _) if in_code && rest.starts_with(b"<<<") => i += 2,
                (b'<', _) if in_code && rest.starts_with(b"<<") => {
                    // A body inside a string is beyond this reader
                    match heredoc_opener(&line[i - 1..]).filter(|_| self.open.is_empty()) {
                        Some((heredoc, used)) => {
                            self.heredocs.push_back(heredoc);
                            i += used - 1;
                        }
                        None => self.lost = true,
                    }
                }
                (b'(', _) if in_code => {
                    arithmetic |= rest.starts_with(b"((");
                    if let Some(Open::Command(nested)) = self.open.last_mut() {
                        *nested += 1;
                    }
                }
                (b')', _) if in_code => {
                    arithmetic &= !rest.starts_with(b"))");
                    match self.open.last_mut() {
                        Some(Open::Command(0)) => {
                            self.open.pop();
                        }
                        Some(Open::Command(nested)) => *nested -= 1,
                        _ => {}
                    }
                }
                // The `a)` of a `case` closes no bracket
                (b'c', Some(Open::Command(_)))
                    if b[..i - 1].last().is_none_or(|c| b" \t;&|({".contains(c))
                        && (rest.starts_with(b"case ") || rest.starts_with(b"case\t")) =>
                {
                    self.lost = true;
                }
                (b'#', _) if in_code && escaped_end != Some(i - 1) => {
                    let before = b[..i - 1].last();
                    let starts_word = match before {
                        None => !self.glued,
                        Some(c) => matches!(c, b' ' | b'\t'),
                    };
                    // `(#q…)` and `(…)#` are patterns in zsh, and `#c` a number in arithmetic
                    let doubtful = before.is_some_and(|c| b";&|()<>".contains(c))
                        || starts_word
                            && (arithmetic
                                || doubt.is_some()
                                || matches!(top, Some(Open::Command(1..))));
                    if (starts_word || doubtful) && self.open.contains(&Open::Backtick) {
                        // It ends with the backticks or with the line
                        self.lost = true;
                    } else if doubtful {
                        doubt.get_or_insert_with(|| (self.open.clone(), self.heredocs.len()));
                    } else if starts_word {
                        comment = Some(i - 1);
                        break;
                    }
                }
                _ => {}
            }
            self.lost |= self.open.len() > MAX_DEPTH;
        }

        self.glued = continues
            && match b[..b.len() - 1].last() {
                Some(c) => !matches!(c, b' ' | b'\t'),
                // A line holding only `\` passes the previous state on
                None => self.glued,
            };
        let in_chain = std::mem::replace(&mut self.continuing, continues) || continues;
        let is_open = !self.open.is_empty();
        // A heredoc body starts after its command ends. A continuation or an open quote
        // postpones that
        self.lost |= !self.heredocs.is_empty() && (continues || is_open);
        // If it was a comment, what follows it opened nothing
        self.lost |= doubt.is_some_and(|(open, heredocs)| {
            continues || open != self.open || heredocs != self.heredocs.len()
        });
        let whole = starts_open || is_open || in_chain || self.lost;
        (!whole).then(|| &line[..comment.unwrap_or(line.len())])
    }

    /// Whether the line belongs to a heredoc.
    fn heredoc_line(&mut self, line: &str) -> bool {
        let Some(heredoc) = self.heredocs.front() else {
            return false;
        };
        let backslashes = line.len() - line.trim_end_matches('\\').len();
        let text = if heredoc.tabs {
            line.trim_start_matches('\t')
        } else {
            line
        };
        if heredoc.joins && backslashes % 2 == 1 {
            // A joined line cannot be told from the closing word
            self.lost = true;
        } else if text == heredoc.end {
            self.heredocs.pop_front();
        }
        true
    }

    /// Whether the innermost `${…}` is part of a `"…"` and not of a command in it.
    fn in_quoted_parameter(&self) -> bool {
        let around = self.open.iter().rev();
        let mut around = around.skip_while(|open| **open == Open::Parameter);
        around.next() == Some(&Open::Double)
    }
}

/// The length of the rest of a `'…'`, or with `ansi` a `$'…'`, that holds nothing with a
/// meaning outside of it.
fn plain_quote(b: &[u8], ansi: bool) -> Option<usize> {
    let mut i = 0;
    loop {
        match *b.get(i)? {
            b'\'' => return Some(i + 1),
            // Hides the next character in either reading
            b'\\' if ansi => i += 2,
            b'"' | b'`' | b'$' | b'\\' | b'}' => return None,
            _ => i += 1,
        }
    }
}

/// Parses `<<WORD`, `<<-'WORD'` or `<<\\WORD` at the start of `text`, with the bytes it uses.
/// `None` if unsure.
fn heredoc_opener(text: &str) -> Option<(Heredoc, usize)> {
    let mut rest = &text[2..];
    let tabs = rest.starts_with('-');
    if tabs {
        rest = &rest[1..];
    }
    rest = rest.trim_start_matches([' ', '\t']);
    let is_word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    let joins = !rest.starts_with(['\'', '"', '\\']);
    let (word, after) = match rest.chars().next()? {
        quote @ ('\'' | '"') => rest[1..].split_once(quote)?,
        first => {
            if first == '\\' {
                rest = &rest[1..];
            }
            rest.split_at(rest.find(|c| !is_word(c)).unwrap_or(rest.len()))
        }
    };
    let ends_cleanly = after
        .chars()
        .next()
        .is_none_or(|c| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '<' | '>' | '(' | ')'));
    (!word.is_empty() && ends_cleanly).then(|| {
        let heredoc = Heredoc {
            end: word.to_string(),
            tabs,
            joins,
        };
        (heredoc, text.len() - after.len())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The code of each line up to its comment, or `None` where it is only text.
    fn code<'a>(lines: &[&'a str]) -> Vec<Option<&'a str>> {
        let mut scanner = ShellScanner::default();
        lines.iter().map(|line| scanner.line(line)).collect()
    }

    #[test]
    fn a_comment_starts_only_where_every_shell_says_so() {
        for (line, expected) in [
            ("a # b", Some("a ")),
            (
                "a#b $# ${#c} ${d# #} $'\\'' # e",
                Some("a#b $# ${#c} ${d# #} $'\\'' "),
            ),
            (
                "\"$(a \"b # c\" 'd\"')\" # e",
                Some("\"$(a \"b # c\" 'd\"')\" "),
            ),
            (
                "\"${a:-${b:+\"c # d\"}}\" # e",
                Some("\"${a:-${b:+\"c # d\"}}\" "),
            ),
            ("\"$( (a) | b)\" # c", Some("\"$( (a) | b)\" ")),
            // Kept whole: patterns in zsh, and arithmetic
            ("a(#q) b", Some("a(#q) b")),
            ("a;# b", Some("a;# b")),
            ("((#b)(a) ##(c)) d", Some("((#b)(a) ##(c)) d")),
            ("(( #a == 1 ))", Some("(( #a == 1 ))")),
            ("(( a )) # b", Some("(( a )) ")),
        ] {
            assert_eq!(code(&[line, "f # g"]), [expected, Some("f ")], "{line}");
        }
    }

    #[test]
    fn what_shells_read_differently_makes_the_rest_text() {
        for line in [
            "a;# it's",
            "f() (# it's",
            "\"${a:-'}'}\"",
            "`a # b`",
            "`a '`' b`",
            "\"$(case a in b) c;; esac)\"",
            "\"$(case\ta in b) c;; esac)\"",
            "\"${a:-'$b'}\"",
            "\"${a:-'\\'}\"",
            "a;# b \\",
            "a;# <<b",
            "\"$(cat <<E\"",
        ] {
            assert_eq!(code(&["a # b", line, "c # d"]), [Some("a "), None, None]);
        }
        // Deeper than any script nests
        let deep = "\"$(".repeat(MAX_DEPTH);
        assert_eq!(code(&[&deep, &")\"".repeat(MAX_DEPTH), "c # d"]), [None; 3]);
        // A line holding only `\` goes on with the word before it, so this `#` is part of one
        // and the quote opens a string
        for (first, last) in [("a\\", None), ("a \\", Some("c "))] {
            let read = code(&[first, "\\", "# it's", "c # d"]);
            assert_eq!(read, [None, None, None, last], "{first}");
        }
        // Read as a comment, the first line would leave the string open up to the second
        assert_eq!(code(&["\"$(a (b # c))\"", "))\"", "c # d"]), [None; 3]);
        // Strings over several lines end where they end
        for lines in [
            &["\"$(a \"", "# b", "\")\""][..],
            &["\"${a:-", "# b", "}\""],
            &["`a", "b`"],
        ] {
            let mut lines = lines.to_vec();
            let text = lines.len();
            lines.push("c # d");
            let read = code(&lines);
            assert!(read[..text].iter().all(Option::is_none), "{lines:?}");
            assert_eq!(read[text], Some("c "), "{lines:?}");
        }
    }

    #[test]
    fn any_line_is_read_in_linear_time() {
        let bits = [
            "\"",
            "'",
            "`",
            "$(",
            "${",
            ")",
            "}",
            "(",
            "((",
            "))",
            "#",
            " #",
            "(#",
            "\\",
            "<<",
            "<<a",
            "<<'",
            "$'",
            "é",
            " ",
            "case ",
            "\"$(",
            "\"${a:-'b'",
            "a",
        ];
        let mut seed = 7u64;
        for _ in 0..20_000 {
            let mut line = String::new();
            for _ in 0..10 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                line.push_str(bits[(seed % bits.len() as u64) as usize]);
            }
            code(&[&line, &line]);
        }
        for bit in bits {
            let start = std::time::Instant::now();
            code(&[&bit.repeat(100_000), bit]);
            assert!(start.elapsed().as_secs() < 20, "{bit}");
        }
    }
}
