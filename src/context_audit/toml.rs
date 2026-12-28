//! Reads TOML into the values the JSON reader gives, so that Codex's servers are read by the
//! same code as those of other agents. A file it does not understand is an error, never a
//! part of the file: a server must not start with half of its arguments.

use std::collections::BTreeSet;

use crate::json::JsonValue;

type Path = Vec<String>;

pub(super) fn parse(src: &str) -> Result<JsonValue, String> {
    let mut parser = Parser {
        src: src.strip_prefix('\u{feff}').unwrap_or(src),
        pos: 0,
    };
    let root = parser.document();
    root.map_err(|why| {
        let read = parser.src.get(..parser.pos).unwrap_or(parser.src);
        format!("line {}: {why}", read.matches('\n').count() + 1)
    })
}

/// Arrays and inline tables are read recursively.
const MAX_DEPTH: usize = 64;

struct Parser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn take(&mut self, token: &str) -> bool {
        let found = self.rest().starts_with(token);
        if found {
            self.pos += token.len();
        }
        found
    }

    fn expect(&mut self, token: &str) -> Result<(), String> {
        let found = self.take(token);
        found.then_some(()).ok_or(format!("expected {token:?}"))
    }

    /// The next character, which the caller then has.
    fn next(&mut self) -> Result<char, String> {
        let c = self.rest().chars().next().ok_or("unexpected end")?;
        self.pos += c.len_utf8();
        Ok(c)
    }

    fn skip_blanks(&mut self) {
        self.pos += self.rest().len() - self.rest().trim_start_matches([' ', '\t']).len();
    }

    /// Past blanks, line ends and comments.
    fn skip_lines(&mut self) {
        loop {
            self.skip_blanks();
            if self.rest().starts_with('#') {
                self.pos += self.rest().find('\n').unwrap_or(self.rest().len());
            }
            if !self.take("\n") && !self.take("\r\n") {
                return;
            }
        }
    }

    /// Nothing but a comment may follow on the line.
    fn end_line(&mut self) -> Result<(), String> {
        self.skip_blanks();
        let rest = self.rest();
        if rest.is_empty() || rest.starts_with(['#', '\n']) || rest.starts_with("\r\n") {
            return Ok(());
        }
        Err("unexpected text after a value".into())
    }

    fn document(&mut self) -> Result<JsonValue, String> {
        let mut root = Vec::new();
        // The table that the current lines belong to, those that had a header, the inline ones,
        // which nothing can add to, and the lists of tables
        let mut table = Path::new();
        let (mut headers, mut inline) = (BTreeSet::new(), BTreeSet::new());
        let mut lists = BTreeSet::new();
        loop {
            self.skip_lines();
            if self.rest().is_empty() {
                return Ok(JsonValue::Object(root));
            }
            if self.take("[") {
                let list = self.take("[");
                table = self.key()?;
                self.expect(if list { "]]" } else { "]" })?;
                self.end_line()?;
                if list {
                    // The next element has its own tables
                    headers.retain(|header: &Path| !header.starts_with(&table));
                    inline.retain(|path: &Path| {
                        path.len() <= table.len() || !path.starts_with(&table)
                    });
                    refuse_inline(&inline, &table)?;
                    lists.retain(|list: &Path| !list.starts_with(&table));
                    lists.insert(table.clone());
                    let (name, above) = table.split_last().ok_or("no name")?;
                    let above = table_at(&mut root, above)?;
                    match above.iter_mut().find(|(known, _)| known == name) {
                        Some((_, JsonValue::Array(items))) => {
                            items.push(JsonValue::Object(Vec::new()));
                        }
                        Some(_) => return Err(format!("{name:?} is there twice")),
                        None => above.push((
                            name.clone(),
                            JsonValue::Array(vec![JsonValue::Object(Vec::new())]),
                        )),
                    }
                    continue;
                }
                if !headers.insert(table.clone()) {
                    return Err(format!("{:?} is there twice", table.join(".")));
                }
                refuse_inline(&inline, &table)?;
                if lists.contains(&table) {
                    return Err(format!("{:?} is a list", table.join(".")));
                }
                table_at(&mut root, &table)?;
                continue;
            }
            let key = self.key()?;
            self.expect("=")?;
            let value = self.value(0)?;
            self.end_line()?;
            let path = [table.as_slice(), key.as_slice()].concat();
            refuse_inline(&inline, &path)?;
            if matches!(value, JsonValue::Object(_) | JsonValue::Array(_)) {
                inline.insert(path.clone());
            }
            insert(&mut root, &path, value)?;
        }
    }

    /// `a`, `"a b"` or `a . 'b'`, with the blanks around it.
    fn key(&mut self) -> Result<Path, String> {
        let mut path = Path::new();
        loop {
            self.skip_blanks();
            path.push(match self.rest().chars().next() {
                Some('"') => self.basic_string()?,
                Some('\'') => self.literal_string()?,
                _ => {
                    let bare = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
                    let rest = self.rest();
                    let len = rest.find(|c| !bare(c)).unwrap_or(rest.len());
                    if len == 0 {
                        return Err("expected a key".into());
                    }
                    self.pos += len;
                    rest[..len].to_string()
                }
            });
            self.skip_blanks();
            if !self.take(".") {
                return Ok(path);
            }
        }
    }

    fn value(&mut self, depth: usize) -> Result<JsonValue, String> {
        if depth > MAX_DEPTH {
            return Err("nested too deep".into());
        }
        self.skip_blanks();
        let rest = self.rest();
        if rest.starts_with("\"\"\"") || rest.starts_with("'''") {
            return self.long_string().map(JsonValue::Str);
        }
        match rest.chars().next() {
            Some('"') => self.basic_string().map(JsonValue::Str),
            Some('\'') => self.literal_string().map(JsonValue::Str),
            Some('[') => {
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_lines();
                    if self.take("]") {
                        return Ok(JsonValue::Array(items));
                    }
                    items.push(self.value(depth + 1)?);
                    self.skip_lines();
                    if !self.take(",") {
                        self.expect("]")?;
                        return Ok(JsonValue::Array(items));
                    }
                }
            }
            Some('{') => {
                self.pos += 1;
                let mut entries = Vec::new();
                loop {
                    self.skip_lines();
                    if self.take("}") {
                        return Ok(JsonValue::Object(entries));
                    }
                    let key = self.key()?;
                    self.expect("=")?;
                    insert(&mut entries, &key, self.value(depth + 1)?)?;
                    self.skip_lines();
                    if !self.take(",") {
                        self.expect("}")?;
                        return Ok(JsonValue::Object(entries));
                    }
                }
            }
            _ => self.plain_value(),
        }
    }

    /// `true`, a number or a time. The last two are kept as written.
    fn plain_value(&mut self) -> Result<JsonValue, String> {
        let part = |c: char| c.is_ascii_alphanumeric() || "+-_.:".contains(c);
        let rest = self.rest();
        let mut len = rest.find(|c| !part(c)).unwrap_or(rest.len());
        // `1979-05-27 07:32:00`
        let day = len == 10 && rest.as_bytes()[4] == b'-';
        if day && rest[len..].starts_with(' ') && rest[len + 1..].starts_with(is_digit) {
            let time = &rest[len + 1..];
            len += 1 + time.find(|c| !part(c)).unwrap_or(time.len());
        }
        let text = &rest[..len];
        let value = match text {
            "true" => JsonValue::Bool(true),
            "false" => JsonValue::Bool(false),
            _ if text.trim_start_matches(['+', '-']).starts_with(is_digit)
                || matches!(text.trim_start_matches(['+', '-']), "inf" | "nan") =>
            {
                JsonValue::Exact(text.to_string())
            }
            _ => return Err("expected a value".into()),
        };
        self.pos += len;
        Ok(value)
    }

    fn literal_string(&mut self) -> Result<String, String> {
        self.expect("'")?;
        let rest = self.rest();
        let len = rest.find(['\'', '\n']).ok_or("a string does not end")?;
        self.pos += len;
        self.expect("'")?;
        Ok(rest[..len].to_string())
    }

    fn basic_string(&mut self) -> Result<String, String> {
        self.expect("\"")?;
        let mut text = String::new();
        loop {
            match self.next()? {
                '"' => return Ok(text),
                '\\' => text.push(self.escape()?),
                '\n' => return Err("a string does not end".into()),
                c => text.push(c),
            }
        }
    }

    /// `"""…"""` or `'''…'''`.
    fn long_string(&mut self) -> Result<String, String> {
        let quote = self.next()?;
        self.pos += 2;
        // A line end right after the quotes is not part of it
        if !self.take("\n") {
            self.take("\r\n");
        }
        let mut text = String::new();
        loop {
            let c = self.next()?;
            if c == quote {
                // The last three close it. Up to two before them are text
                let more = self.rest().chars().take_while(|&c| c == quote).count();
                let quotes = (more + 1).min(5);
                self.pos += quotes - 1;
                if quotes >= 3 {
                    text.extend(std::iter::repeat_n(quote, quotes - 3));
                    return Ok(text);
                }
                text.extend(std::iter::repeat_n(quote, quotes));
            } else if c == '\\' && quote == '"' {
                // A `\` at a line end takes the line end and all blanks after it
                let blanks = self.rest().len() - self.rest().trim_start().len();
                if self.rest()[..blanks].contains('\n') {
                    self.pos += blanks;
                } else {
                    text.push(self.escape()?);
                }
            } else {
                text.push(c);
            }
        }
    }

    /// The character an escape stands for, whose `\` is read.
    fn escape(&mut self) -> Result<char, String> {
        let digits = match self.next()? {
            'b' => return Ok('\u{8}'),
            't' => return Ok('\t'),
            'n' => return Ok('\n'),
            'f' => return Ok('\u{c}'),
            'r' => return Ok('\r'),
            'e' => return Ok('\u{1b}'),
            c @ ('"' | '\\') => return Ok(c),
            'x' => 2,
            'u' => 4,
            'U' => 8,
            other => return Err(format!("unknown escape \\{other}")),
        };
        let code = self.rest().get(..digits).unwrap_or_default();
        let is_hex = code.len() == digits && code.bytes().all(|b| b.is_ascii_hexdigit());
        let c = u32::from_str_radix(code, 16).ok().and_then(char::from_u32);
        self.pos += code.len();
        c.filter(|_| is_hex).ok_or("not a character".into())
    }
}

fn is_digit(c: char) -> bool {
    c.is_ascii_digit()
}

fn refuse_inline(inline: &BTreeSet<Path>, path: &[String]) -> Result<(), String> {
    let within = (1..=path.len()).any(|len| inline.contains(&path[..len]));
    let twice = || format!("{:?} is there twice", path.join("."));
    (!within).then_some(()).ok_or_else(twice)
}

/// The table at `path`, made if there is none. In a list of tables, that is the last one.
fn table_at<'v>(
    mut table: &'v mut Vec<(String, JsonValue)>,
    path: &[String],
) -> Result<&'v mut Vec<(String, JsonValue)>, String> {
    for name in path {
        let at = match table.iter().position(|(known, _)| known == name) {
            Some(at) => at,
            None => {
                table.push((name.clone(), JsonValue::Object(Vec::new())));
                table.len() - 1
            }
        };
        table = match &mut table[at].1 {
            JsonValue::Object(entries) => Some(entries),
            JsonValue::Array(items) => items.last_mut().and_then(JsonValue::as_object_mut),
            _ => None,
        }
        .ok_or_else(|| format!("{name:?} is not a table"))?;
    }
    Ok(table)
}

fn insert(
    table: &mut Vec<(String, JsonValue)>,
    path: &[String],
    value: JsonValue,
) -> Result<(), String> {
    let (name, above) = path.split_last().ok_or("no key")?;
    let table = table_at(table, above)?;
    if table.iter().any(|(known, _)| known == name) {
        return Err(format!("{name:?} is there twice"));
    }
    table.push((name.clone(), value));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(src: &str) -> Result<String, String> {
        parse(src).map(|value| value.to_compact_string())
    }

    #[test]
    fn reads_the_forms_of_toml() {
        for (src, json) in [
            ("", "{}"),
            ("# only\r\n\r\n", "{}"),
            ("a.\"b.c\" . 'd' = 1 # x", r#"{"a":{"b.c":{"d":1}}}"#),
            (
                "[a.b]\nx=true\n[a]\ny=false",
                r#"{"a":{"b":{"x":true},"y":false}}"#,
            ),
            ("a = [ 1, # one ]\n 2,\n]\n", r#"{"a":[1,2]}"#),
            (
                "a = {b = 1, c.d = 'x#'}",
                r##"{"a":{"b":1,"c":{"d":"x#"}}}"##,
            ),
            (
                "[[a]]\nx=1\n[a.t]\ny=1\n[[a]]\n[a.t]\ny=2",
                r#"{"a":[{"x":1,"t":{"y":1}},{"t":{"y":2}}]}"#,
            ),
            (r#"a = "\t\u0041\"\\ é""#, r#"{"a":"\tA\"\\ é"}"#),
            (
                "a = \"\"\"\nx\"\"\\\n   y\"\"\"\"\"",
                r#"{"a":"x\"\"y\"\""}"#,
            ),
            ("a = '''\n\\n'x'''", r#"{"a":"\\n'x"}"#),
            (
                "a = ''\nb = \"\"\nc = \"\"\"\"\"\"",
                r#"{"a":"","b":"","c":""}"#,
            ),
            (
                "a = 1979-05-27 07:32:00Z # t\nb = -inf",
                r#"{"a":1979-05-27 07:32:00Z,"b":-inf}"#,
            ),
        ] {
            assert_eq!(read(src).as_deref(), Ok(json), "{src}");
        }
    }

    #[test]
    fn refuses_what_is_not_toml_and_says_where() {
        for (src, line) in [
            ("a = 1\nb", 2),
            ("a = \"x", 1),
            ("a = 'x\ny'", 1),
            ("a = [1", 1),
            ("a = [1 2]", 1),
            ("a = {b = 1", 1),
            ("a = x", 1),
            ("a = 1 b = 2", 1),
            ("a = \"\\q\"", 1),
            ("a = \"\\ud800\"", 1),
            ("a = 1\n\na = 2", 3),
            ("a = 1\n[a]", 2),
            ("[a]\n[a]", 2),
            ("[a", 1),
            ("a = {b = 1}\na.c = 2", 2),
            ("a = '''x", 1),
            ("[[a]]\n[a]", 2),
            ("a = []\n[[a]]", 2),
        ] {
            let error = read(src).expect_err(src);
            assert!(
                error.starts_with(&format!("line {line}: ")),
                "{src}: {error}"
            );
        }
        let deep = format!("a = {}", "[".repeat(100_000));
        assert!(read(&deep).is_err());
    }
}
