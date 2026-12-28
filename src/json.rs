use std::fmt::Write as _;
use std::ops::Range;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum JsonValue {
    Null,
    Bool(bool),
    Num(f64),
    /// A number as written that `f64` would change, such as a long id
    Exact(String),
    Str(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    pub(crate) fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            JsonValue::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            JsonValue::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub(crate) fn as_f64(&self) -> Option<f64> {
        match self {
            JsonValue::Num(n) => Some(*n),
            JsonValue::Exact(number) => number.parse().ok(),
            _ => None,
        }
    }

    pub(crate) fn as_u64(&self) -> Option<u64> {
        self.as_f64()
            .map(|n| if n <= 0.0 { 0 } else { n.round() as u64 })
    }

    pub(crate) fn as_i64(&self) -> Option<i64> {
        self.as_f64().map(|n| n.round() as i64)
    }

    pub(crate) fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            JsonValue::Array(arr) => Some(arr.as_slice()),
            _ => None,
        }
    }

    pub(crate) fn as_array_mut(&mut self) -> Option<&mut Vec<JsonValue>> {
        match self {
            JsonValue::Array(arr) => Some(arr),
            _ => None,
        }
    }

    pub(crate) fn as_object(&self) -> Option<&[(String, JsonValue)]> {
        match self {
            JsonValue::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    pub(crate) fn as_object_mut(&mut self) -> Option<&mut Vec<(String, JsonValue)>> {
        match self {
            JsonValue::Object(entries) => Some(entries),
            _ => None,
        }
    }

    /// The value of this key, added as `new` if it is missing; `None` if this is no object.
    pub(crate) fn entry(&mut self, key: &str, new: JsonValue) -> Option<&mut JsonValue> {
        let entries = self.as_object_mut()?;
        let at = entries.iter().position(|(name, _)| name == key);
        let at = at.unwrap_or_else(|| {
            entries.push((key.to_string(), new));
            entries.len() - 1
        });
        Some(&mut entries[at].1)
    }

    pub(crate) fn to_compact_string(&self) -> String {
        let mut out = String::new();
        self.write_compact(&mut out);
        out
    }

    pub(crate) fn to_pretty_string(&self, indent: usize) -> String {
        let mut out = String::new();
        self.write_pretty(&mut out, indent, 0);
        out.push('\n');
        out
    }

    fn write_compact(&self, out: &mut String) {
        match self {
            JsonValue::Null => out.push_str("null"),
            JsonValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            JsonValue::Num(n) => write_json_num(*n, out),
            JsonValue::Exact(number) => out.push_str(number),
            JsonValue::Str(s) => out.push_str(&json_string(s)),
            JsonValue::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_compact(out);
                }
                out.push(']');
            }
            JsonValue::Object(entries) => {
                out.push('{');
                for (i, (k, v)) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&json_string(k));
                    out.push(':');
                    v.write_compact(out);
                }
                out.push('}');
            }
        }
    }

    fn write_pretty(&self, out: &mut String, step: usize, depth: usize) {
        match self {
            JsonValue::Null
            | JsonValue::Bool(_)
            | JsonValue::Num(_)
            | JsonValue::Exact(_)
            | JsonValue::Str(_) => {
                self.write_compact(out);
            }
            JsonValue::Array(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push_str("[\n");
                let child_pad = " ".repeat((depth + 1) * step);
                for (i, item) in items.iter().enumerate() {
                    out.push_str(&child_pad);
                    item.write_pretty(out, step, depth + 1);
                    if i + 1 < items.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&" ".repeat(depth * step));
                out.push(']');
            }
            JsonValue::Object(entries) => {
                if entries.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push_str("{\n");
                let child_pad = " ".repeat((depth + 1) * step);
                for (i, (k, v)) in entries.iter().enumerate() {
                    out.push_str(&child_pad);
                    out.push_str(&json_string(k));
                    out.push_str(": ");
                    v.write_pretty(out, step, depth + 1);
                    if i + 1 < entries.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&" ".repeat(depth * step));
                out.push('}');
            }
        }
    }
}

/// The sign, digits and exponent of a number, equal for every way to write the same one.
pub(crate) fn canonical_json_number(token: &str) -> Option<(bool, String, i64)> {
    let (negative, token) = token
        .strip_prefix('-')
        .map_or((false, token), |unsigned| (true, unsigned));
    let (mantissa, exponent) = token
        .split_once(['e', 'E'])
        .map_or((token, 0), |(mantissa, exponent)| {
            (mantissa, exponent.parse::<i64>().unwrap_or(i64::MAX))
        });
    if exponent == i64::MAX {
        return None;
    }
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if integer.len() > 1 && integer.starts_with('0') {
        return None;
    }
    let mut digits = format!("{integer}{fraction}");
    let mut exponent = exponent.checked_sub(fraction.len() as i64)?;
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        return Some((false, "0".to_string(), 0));
    }
    digits = trimmed.to_string();
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
        exponent = exponent.checked_add(1)?;
    }
    Some((negative, digits, exponent))
}

fn write_json_num(n: f64, out: &mut String) {
    if !n.is_finite() {
        out.push_str("null");
    } else if n.fract() == 0.0 && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&n)
    {
        let _ = write!(out, "{}", n as i64);
    } else {
        let _ = write!(out, "{n}");
    }
}

pub(crate) fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Arrays and objects are parsed, written and dropped recursively: deeper input
/// would overflow the stack.
const MAX_DEPTH: usize = 128;

pub(crate) struct JsonParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    /// Arrays and objects open around `pos`
    depth: usize,
    /// Which keys to read, by the depth of their object. The others are left out
    keep: fn(usize, &str) -> bool,
}

impl<'a> JsonParser<'a> {
    pub(crate) fn parse(src: &'a str) -> Result<JsonValue, String> {
        Self::parse_only(src, |_, _| true)
    }

    /// Reads only the keys that `keep` wants, given the depth of their object (1 for the
    /// outermost). The values of others are passed over without a check of their contents,
    /// which is much faster for long ones.
    pub(crate) fn parse_only(
        src: &'a str,
        keep: fn(usize, &str) -> bool,
    ) -> Result<JsonValue, String> {
        let mut p = Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            depth: 0,
            keep,
        };
        let val = p.parse_value()?;
        p.skip_ws();
        if p.pos < p.bytes.len() {
            return Err(format!("unexpected trailing content at byte {}", p.pos));
        }
        Ok(val)
    }

    pub(crate) fn parse_string_at(src: &'a str, start: usize) -> Option<(String, usize)> {
        let mut p = Self {
            src,
            bytes: src.as_bytes(),
            pos: start,
            depth: 0,
            keep: |_, _| true,
        };
        let val = p.parse_string().ok()?;
        Some((val, p.pos))
    }

    /// Where the value of `key` stands in the object that begins at `start`, so that it can
    /// be changed and every other byte kept. `None` if the key is missing or there twice.
    pub(crate) fn value_span(src: &'a str, start: usize, key: &str) -> Option<Range<usize>> {
        let mut p = Self {
            src,
            bytes: src.as_bytes(),
            pos: start,
            depth: 0,
            keep: |_, _| true,
        };
        let mut found = None;
        p.skip_ws();
        p.expect(b'{').ok()?;
        p.skip_ws();
        while p.peek() != Some(b'}') {
            let name = p.parse_string().ok()?;
            p.skip_ws();
            p.expect(b':').ok()?;
            p.skip_ws();
            let value = p.pos;
            p.skip_value().ok()?;
            if name == key && found.replace(value..p.pos).is_some() {
                return None;
            }
            p.skip_ws();
            if p.peek() == Some(b',') {
                p.pos += 1;
                p.skip_ws();
            }
        }
        found
    }

    fn skip_ws(&mut self) {
        // Not `is_ascii_whitespace`, which takes a form feed too
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        match self.peek() {
            Some(b) if b == byte => {
                self.pos += 1;
                Ok(())
            }
            Some(b) => Err(format!(
                "expected '{}' but found '{}' at byte {}",
                byte as char, b as char, self.pos
            )),
            None => Err(format!("expected '{}' at EOF", byte as char)),
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{' | b'[') => self.parse_container(),
            Some(b'"') => self.parse_string().map(JsonValue::Str),
            Some(b't') => self.parse_literal("true", JsonValue::Bool(true)),
            Some(b'f') => self.parse_literal("false", JsonValue::Bool(false)),
            Some(b'n') => self.parse_literal("null", JsonValue::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(b) => Err(format!("unexpected '{}' at byte {}", b as char, self.pos)),
            None => Err("unexpected EOF while parsing JSON".into()),
        }
    }

    /// Moves past one value, by its quotes and brackets alone.
    fn skip_value(&mut self) -> Result<(), String> {
        let mut open = 0usize;
        self.skip_ws();
        while let Some(b) = self.peek() {
            match b {
                b'"' => self.skip_string()?,
                b'{' | b'[' => open += 1,
                // The end of a number or literal
                b',' | b'}' | b']' if open == 0 => return Ok(()),
                b'}' | b']' => open -= 1,
                _ => {}
            }
            self.pos += 1;
            if open == 0 && matches!(b, b'"' | b'}' | b']') {
                return Ok(());
            }
        }
        Err("unexpected EOF while parsing JSON".into())
    }

    /// Moves from a string's first quote to its last.
    fn skip_string(&mut self) -> Result<(), String> {
        self.pos += 1;
        while let Some(at) = self
            .bytes
            .get(self.pos..)
            .and_then(|rest| rest.iter().position(|b| matches!(b, b'"' | b'\\')))
        {
            self.pos += at;
            if self.bytes[self.pos] == b'"' {
                return Ok(());
            }
            self.pos += 2;
        }
        Err("unterminated JSON string".into())
    }

    fn parse_container(&mut self) -> Result<JsonValue, String> {
        if self.depth == MAX_DEPTH {
            return Err(format!(
                "nested deeper than {MAX_DEPTH} levels at byte {}",
                self.pos
            ));
        }
        self.depth += 1;
        let value = if self.peek() == Some(b'{') {
            self.parse_object()
        } else {
            self.parse_array()
        };
        self.depth -= 1;
        value
    }

    fn parse_literal(&mut self, lit: &str, val: JsonValue) -> Result<JsonValue, String> {
        if self.src[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("invalid literal at byte {}", self.pos))
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        if self.peek() == Some(b'0') && self.bytes.get(self.pos + 1).is_some_and(u8::is_ascii_digit)
        {
            return Err(format!("leading zero in number at byte {start}"));
        }
        let mut has_digits = false;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                has_digits = true;
                self.pos += 1;
            } else {
                break;
            }
        }
        if !has_digits {
            return Err(format!("invalid number at byte {start}"));
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let mut frac_digits = false;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    frac_digits = true;
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if !frac_digits {
                return Err(format!("invalid decimal fraction at byte {start}"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let mut exp_digits = false;
            while let Some(b) = self.peek() {
                if b.is_ascii_digit() {
                    exp_digits = true;
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if !exp_digits {
                return Err(format!("invalid exponent at byte {start}"));
            }
        }
        let num: f64 = self.src[start..self.pos].parse().map_err(|_| {
            format!(
                "invalid number '{}' at byte {start}",
                &self.src[start..self.pos]
            )
        })?;
        // Shorter ones without an exponent always fit
        let token = &self.src[start..self.pos];
        if (token.len() > 15 || token.contains(['e', 'E']))
            && (!num.is_finite()
                || canonical_json_number(token) != canonical_json_number(&num.to_string()))
        {
            return Ok(JsonValue::Exact(token.to_string()));
        }
        Ok(JsonValue::Num(num))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                if self.pos >= self.bytes.len() {
                    return Err("unterminated escape sequence in string".into());
                }
                match self.bytes[self.pos] {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let unit = self.parse_hex4()?;
                        // An unpaired surrogate is one U+FFFD; the next escape stays its own
                        let ch = if (0xD800..=0xDBFF).contains(&unit) {
                            if let Some(low) = self.low_surrogate_next() {
                                self.pos += 6;
                                char::from_u32(
                                    0x10000
                                        + (((unit as u32 - 0xD800) << 10) | (low as u32 - 0xDC00)),
                                )
                            } else {
                                None
                            }
                        } else {
                            char::from_u32(unit as u32)
                        };
                        out.push(ch.unwrap_or('\u{fffd}'));
                    }
                    other => {
                        return Err(format!("invalid string escape '\\{}'", other as char));
                    }
                }
                self.pos += 1;
                continue;
            }
            if b < 0x20 {
                return Err(format!("unescaped control character at byte {}", self.pos));
            }
            let ch = self.src[self.pos..]
                .chars()
                .next()
                .ok_or_else(|| "invalid UTF-8 in string".to_string())?;
            out.push(ch);
            self.pos += ch.len_utf8();
        }
        Err("unterminated JSON string".into())
    }

    /// Reads the four hex digits after the `u` at `pos` and leaves `pos` on the last one.
    fn parse_hex4(&mut self) -> Result<u16, String> {
        // `get` because four bytes can end inside a character; digits only, as `from_str_radix` takes a `+`
        let val = self
            .src
            .get(self.pos + 1..self.pos + 5)
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|hex| u16::from_str_radix(hex, 16).ok())
            .ok_or("incomplete or invalid \\uXXXX escape")?;
        self.pos += 4;
        Ok(val)
    }

    /// The low surrogate of a `\uXXXX` escape that follows `pos`, without moving.
    fn low_surrogate_next(&self) -> Option<u16> {
        let hex = self
            .src
            .get(self.pos + 1..self.pos + 7)?
            .strip_prefix("\\u")?;
        let low = hex
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
            .then(|| u16::from_str_radix(hex, 16).ok())??;
        (0xDC00..=0xDFFF).contains(&low).then_some(low)
    }

    fn parse_array(&mut self) -> Result<JsonValue, String> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(format!("expected ',' or ']' in array at byte {}", self.pos)),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, String> {
        self.expect(b'{')?;
        let mut entries = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(format!("expected object key string at byte {}", self.pos));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect(b':')?;
            if (self.keep)(self.depth, &key) {
                let val = self.parse_value()?;
                entries.push((key, val));
            } else {
                self.skip_value()?;
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(entries));
                }
                _ => {
                    return Err(format!(
                        "expected ',' or '}}' in object at byte {}",
                        self.pos
                    ));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_leading_zeroes_and_unescaped_controls() {
        for src in [
            "01",
            "-01",
            r#"{"n":01.2}"#,
            "[01e2]",
            "\"a\nb\"",
            "\"a\tb\"",
            "\"a\0b\"",
        ] {
            assert!(JsonParser::parse(src).is_err(), "{src:?}");
        }
        // A form feed is a space elsewhere, not in JSON
        for src in [
            "\u{c}1",
            "[1,\u{c}2]",
            "{}\u{c}",
            ".5",
            "5.",
            "-",
            "[1,]",
            "{\"a\":1,}",
        ] {
            assert!(JsonParser::parse(src).is_err(), "{src:?}");
        }
        for src in ["0", "-0", "0.1", "-0e1", " \t\r\n1 ", r#""a\n\t\u0000b""#] {
            assert!(JsonParser::parse(src).is_ok(), "{src:?}");
        }
    }

    #[test]
    fn parses_json_escapes_arrays_and_roundtrips_pretty() {
        let src = r#"{
            "s": "line1\n\"quoted\"\t\\slash \u0041",
            "arr": [1, -2.5, true, null, {"nested": 3e2}]
        }"#;
        let val = JsonParser::parse(src).expect("valid json");
        assert_eq!(
            val.get("s").and_then(|v| v.as_str()),
            Some("line1\n\"quoted\"\t\\slash A")
        );
        let arr = val.get("arr").and_then(|v| v.as_array()).unwrap();
        assert_eq!(arr[0].as_u64(), Some(1));
        assert_eq!(arr[1].as_f64(), Some(-2.5));
        assert_eq!(arr[2].as_bool(), Some(true));
        assert_eq!(arr[3], JsonValue::Null);
        assert_eq!(arr[4].get("nested").and_then(|v| v.as_f64()), Some(300.0));

        let reparsed = JsonParser::parse(&val.to_pretty_string(2)).unwrap();
        assert_eq!(reparsed, val);
    }

    #[test]
    fn finds_where_a_value_stands() {
        let src =
            r#" { "a" : [ 1 , {"b":2} ] , "\u0062":"x\"}" , "c":{ } ,"d":"1","d":"2","n":7 } "#;
        let value = |key| JsonParser::value_span(src, 0, key).map(|at| &src[at]);
        assert_eq!(value("a"), Some(r#"[ 1 , {"b":2} ]"#));
        assert_eq!(value("b"), Some(r#""x\"}""#));
        assert_eq!(value("c"), Some("{ }"));
        // Two values: neither is known to be the one a reader takes
        assert_eq!(value("d"), None);
        assert_eq!(value("x"), None);
        let nested = src.find("{\"b\"").unwrap();
        assert_eq!(
            JsonParser::value_span(src, nested, "b").map(|at| &src[at]),
            Some("2")
        );
        for bad in ["", "[]", "{", "{\"a\"", "{\"a\":", "{\"a\":1", "{1:2}"] {
            assert_eq!(JsonParser::value_span(bad, 0, "a"), None, "{bad:?}");
        }
    }

    #[test]
    fn numbers_keep_their_value() {
        for src in [
            "1234567890123456789",
            "-9007199254740993",
            "1e400",
            "1e-400",
            "0.12345678901234567890",
        ] {
            let value = JsonParser::parse(src).unwrap();
            assert_eq!(value.to_compact_string(), src);
            assert!(value.as_f64().is_some(), "{src}");
        }
        for (src, same) in [
            ("1.5e3", "1500"),
            ("1798398811877134000", "1798398811877134000"),
        ] {
            let value = JsonParser::parse(src).unwrap();
            assert_eq!(value.to_compact_string(), same);
            assert!(matches!(value, JsonValue::Num(_)), "{src}");
        }
    }

    #[test]
    fn limits_how_deeply_arrays_and_objects_nest() {
        for (open, close) in [("[", "]"), (r#"{"k":"#, "}")] {
            let nested = |depth: usize| format!("{}0{}", open.repeat(depth), close.repeat(depth));
            assert!(JsonParser::parse(&nested(128)).is_ok(), "{open}");
            let err = JsonParser::parse(&nested(129)).unwrap_err();
            assert!(err.contains("nested deeper than 128"), "{err}");
            // Neighbours do not add up
            let wide = format!("[{0},{0}]", nested(127));
            assert!(JsonParser::parse(&wide).is_ok(), "{open}");
        }
    }

    fn string_of(src: &str) -> Result<String, String> {
        match JsonParser::parse(src)? {
            JsonValue::Str(s) => Ok(s),
            other => Err(format!("not a string: {other:?}")),
        }
    }

    #[test]
    fn an_unpaired_surrogate_becomes_one_replacement_and_never_eats_the_next_character() {
        for (src, want) in [
            (r#""\ud83d""#, "\u{fffd}"),
            (r#""\ude00""#, "\u{fffd}"),
            (r#""\ud83d\u0041""#, "\u{fffd}A"),
            (r#""\ud83dx""#, "\u{fffd}x"),
            (r#""\ude00\u0041""#, "\u{fffd}A"),
            (r#""\ud83d\ude00""#, "\u{1f600}"),
            (r#""a\ud83d\ud83d\ude00b""#, "a\u{fffd}\u{1f600}b"),
            (r#""\ude00\ud83d""#, "\u{fffd}\u{fffd}"),
            (r#""\uD83D\uDE00""#, "\u{1f600}"),
        ] {
            assert_eq!(string_of(src).as_deref(), Ok(want), "{src}");
        }
    }

    #[test]
    fn broken_unicode_escapes_are_errors_and_never_panic() {
        for src in [
            r#""\u""#,
            r#""\u12""#,
            r#""\u12G4""#,
            r#""\u+123""#,
            r#""\u-123""#,
            r#""\u 123""#,
            // Four bytes after \u that end inside a character
            "\"\\u1\u{e9}\u{e9}x\"",
            "\"\\u\u{1f600}\u{1f600}\"",
            "\"\\ud83d\\u12\u{e9}\u{e9}x\"",
            r#""\ud83d\u12""#,
            r#""\"#,
        ] {
            assert!(JsonParser::parse(src).is_err(), "{src}");
            assert!(JsonParser::parse_string_at(src, 0).is_none(), "{src}");
        }
    }

    #[test]
    fn every_proper_prefix_of_a_document_is_an_error() {
        let doc = JsonParser::parse(
            r#"{"a":[1,-2.5e3,true,null,"x\n\u00e9\ud83d\ude00"],"b":{"c":[]},"d":"\\"}"#,
        )
        .unwrap();
        for text in [doc.to_compact_string(), doc.to_pretty_string(2)] {
            for end in (0..text.trim_end().len()).filter(|&i| text.is_char_boundary(i)) {
                assert!(
                    JsonParser::parse(&text[..end]).is_err(),
                    "{:?}",
                    &text[..end]
                );
            }
        }
    }

    /// Small seeded generator, so a failure can be replayed from its seed.
    struct Dice(u64);

    impl Dice {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn random_string(dice: &mut Dice) -> String {
        const PIECES: [&str; 18] = [
            "a",
            "Z",
            "0",
            " ",
            "\"",
            "\\",
            "/",
            "\n",
            "\t",
            "\u{1}",
            "\u{1f}",
            "\u{7f}",
            "\u{e9}",
            "\u{2028}",
            "\u{ffff}",
            "\u{1f600}",
            "\u{10ffff}",
            "{}[]:,",
        ];
        (0..dice.below(7))
            .map(|_| PIECES[dice.below(PIECES.len())])
            .collect()
    }

    fn random_number(dice: &mut Dice) -> f64 {
        match dice.below(7) {
            0 => 0.0,
            1 => (dice.next() % 2001) as f64 - 1000.0,
            2 => (dice.next() >> 11) as f64 - (1u64 << 52) as f64,
            3 => (dice.next() % 100_000) as f64 / 1000.0 - 50.0,
            4 => [f64::MAX, f64::MIN, f64::MIN_POSITIVE, 1e-7, 1e21, -1e300][dice.below(6)],
            5 => 9_007_199_254_740_991.0 * if dice.below(2) == 0 { 1.0 } else { -1.0 },
            _ => (dice.next() % 1000) as f64 * 10f64.powi(dice.below(40) as i32 - 20),
        }
    }

    fn random_value(dice: &mut Dice, depth: usize) -> JsonValue {
        let leaf_only = depth == 0;
        match dice.below(if leaf_only { 4 } else { 6 }) {
            0 => JsonValue::Null,
            1 => JsonValue::Bool(dice.below(2) == 0),
            2 => JsonValue::Num(random_number(dice)),
            3 => JsonValue::Str(random_string(dice)),
            4 => JsonValue::Array(
                (0..dice.below(4))
                    .map(|_| random_value(dice, depth - 1))
                    .collect(),
            ),
            _ => JsonValue::Object(
                (0..dice.below(4))
                    .map(|_| (random_string(dice), random_value(dice, depth - 1)))
                    .collect(),
            ),
        }
    }

    #[test]
    fn random_values_survive_both_serializers() {
        for seed in 1..=2000u64 {
            let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let value = random_value(&mut dice, 4);
            let compact = value.to_compact_string();
            for (name, text) in [
                ("compact", compact.clone()),
                ("pretty 2", value.to_pretty_string(2)),
                ("pretty 4", value.to_pretty_string(4)),
            ] {
                let parsed = JsonParser::parse(&text)
                    .unwrap_or_else(|e| panic!("seed {seed}, {name}: {e}\n{compact}"));
                assert_eq!(parsed, value, "seed {seed}, {name}\n{compact}");
                // A second round writes the same text
                assert_eq!(parsed.to_compact_string(), compact, "seed {seed}, {name}");
            }
        }
    }

    #[test]
    fn unwanted_keys_are_passed_over_and_the_rest_read_the_same() {
        fn keep(depth: usize, key: &str) -> bool {
            !(key.len() + depth).is_multiple_of(3)
        }
        fn prune(value: &JsonValue, depth: usize) -> JsonValue {
            match value {
                JsonValue::Array(items) => {
                    JsonValue::Array(items.iter().map(|v| prune(v, depth + 1)).collect())
                }
                JsonValue::Object(entries) => JsonValue::Object(
                    entries
                        .iter()
                        .filter(|(key, _)| keep(depth + 1, key))
                        .map(|(key, v)| (key.clone(), prune(v, depth + 1)))
                        .collect(),
                ),
                other => other.clone(),
            }
        }
        let mut dropped = 0;
        for seed in 1..=2000u64 {
            let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
            let value = random_value(&mut dice, 4);
            let expected = prune(&value, 0);
            dropped += usize::from(expected != value);
            for text in [value.to_compact_string(), value.to_pretty_string(2)] {
                let parsed = JsonParser::parse_only(&text, keep);
                assert_eq!(parsed.as_ref(), Ok(&expected), "seed {seed}\n{text}");
            }
        }
        assert!(dropped > 100, "only {dropped} values lost a key");
        // An unfinished line stays an error, wherever it stops
        let text = r#"{"a":{"b":["\"}\\",-1.5,{}]},"c":[null,"x"],"d":12}"#;
        for end in 0..text.len() {
            assert!(
                JsonParser::parse_only(&text[..end], |_, _| false).is_err(),
                "{}",
                &text[..end]
            );
        }
        assert!(JsonParser::parse_only(text, |_, _| false).is_ok());
    }
}
