//! Fast zero-dependency RFC 8259 JSON parser and serializer.
//! 100% safe Rust. Uses borrowed `Json<'a>` with `Cow<'a, str>` to avoid heap
//! allocations for unescaped keys and strings, and `Vec<(Cow<'a, str>, Json<'a>)>`
//! for objects to avoid HashMap hashing overhead on small RPC payloads.

use std::borrow::Cow;
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum Json<'a> {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Cow<'a, str>),
    Arr(Vec<Json<'a>>),
    Obj(Vec<(Cow<'a, str>, Json<'a>)>),
}

#[derive(Debug, Clone)]
pub struct ParseError {
    pub msg: String,
    pub pos: usize,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JSON parse error at byte {}: {}", self.pos, self.msg)
    }
}

impl std::error::Error for ParseError {}

impl<'a> Json<'a> {
    pub fn parse(input: &'a str) -> Result<Self, ParseError> {
        let mut p = Parser {
            input,
            bytes: input.as_bytes(),
            pos: 0,
        };
        p.skip_ws();
        let val = p.parse_value(0)?;
        p.skip_ws();
        if p.pos != p.bytes.len() {
            return Err(p.err("trailing characters after JSON value"));
        }
        Ok(val)
    }

    /// Last-wins lookup matching standard JSON parser semantics.
    pub fn get(&self, key: &str) -> Option<&Json<'a>> {
        match self {
            Json::Obj(entries) => entries.iter().rev().find(|(k, _)| k.as_ref() == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        match self.get(key) {
            Some(Json::Str(s)) => Some(s.as_ref()),
            _ => None,
        }
    }

    /// Strict integer accessor: rejects floats instead of truncating via `as i64`.
    pub fn get_i64(&self, key: &str) -> Option<i64> {
        match self.get(key) {
            Some(Json::Int(n)) => Some(*n),
            _ => None,
        }
    }

    pub fn get_usize(&self, key: &str) -> Option<usize> {
        self.get_i64(key).and_then(|n| usize::try_from(n).ok())
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        match self.get(key) {
            Some(Json::Bool(b)) => Some(*b),
            _ => None,
        }
    }

    pub fn get_arr(&self, key: &str) -> Option<&[Json<'a>]> {
        match self.get(key) {
            Some(Json::Arr(a)) => Some(a.as_slice()),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s.as_ref()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(256);
        self.write_to(&mut out);
        out
    }

    pub fn write_to(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(true) => out.push_str("true"),
            Json::Bool(false) => out.push_str("false"),
            Json::Int(n) => push_i64(*n, out),
            Json::Float(f) => {
                if f.is_finite() {
                    use std::fmt::Write;
                    let _ = write!(out, "{f}");
                } else {
                    out.push_str("null");
                }
            }
            Json::Str(s) => write_escaped_str(s.as_ref(), out),
            Json::Arr(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    item.write_to(out);
                }
                out.push(']');
            }
            Json::Obj(entries) => {
                out.push('{');
                for (i, (k, v)) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_escaped_str(k.as_ref(), out);
                    out.push(':');
                    v.write_to(out);
                }
                out.push('}');
            }
        }
    }
}

/// Fast stack-based unsigned integer formatter (avoids `std::fmt` machinery).
#[inline]
pub fn push_u64(mut n: u64, out: &mut String) {
    if n < 10 {
        out.push((b'0' + n as u8) as char);
        return;
    }
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    // Safe: buf[i..] contains only ASCII digits '0'..='9'.
    if let Ok(s) = std::str::from_utf8(&buf[i..]) {
        out.push_str(s);
    }
}

/// Fast stack-based signed integer formatter.
#[inline]
pub fn push_i64(n: i64, out: &mut String) {
    if n < 0 {
        out.push('-');
        push_u64(n.unsigned_abs(), out);
    } else {
        push_u64(n as u64, out);
    }
}

#[inline]
pub fn push_usize(n: usize, out: &mut String) {
    push_u64(n as u64, out);
}

// Escape class lookup table for JSON string serialization:
// 0 = emit verbatim, 1 = \", 2 = \\, 3 = \n, 4 = \r, 5 = \t, 6 = \b, 7 = \f, 8 = \u00xx
const ESC_LUT: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0usize;
    while i < 0x20 {
        t[i] = 8;
        i += 1;
    }
    t[0x08] = 6;
    t[0x0c] = 7;
    t[b'\n' as usize] = 3;
    t[b'\r' as usize] = 4;
    t[b'\t' as usize] = 5;
    t[b'"' as usize] = 1;
    t[b'\\' as usize] = 2;
    t
};

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

pub fn write_escaped_str(s: &str, out: &mut String) {
    out.push('"');
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let cls = ESC_LUT[b as usize];
        if cls == 0 {
            continue;
        }
        if start < i {
            // Safe: i and start are on ASCII byte boundaries (< 0x80).
            out.push_str(&s[start..i]);
        }
        match cls {
            1 => out.push_str("\\\""),
            2 => out.push_str("\\\\"),
            3 => out.push_str("\\n"),
            4 => out.push_str("\\r"),
            5 => out.push_str("\\t"),
            6 => out.push_str("\\b"),
            7 => out.push_str("\\f"),
            _ => {
                let esc = [
                    b'\\',
                    b'u',
                    b'0',
                    b'0',
                    HEX_LOWER[(b >> 4) as usize],
                    HEX_LOWER[(b & 0x0f) as usize],
                ];
                if let Ok(es) = std::str::from_utf8(&esc) {
                    out.push_str(es);
                }
            }
        }
        start = i + 1;
    }
    if start < s.len() {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

struct Parser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

const MAX_DEPTH: usize = 128;

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

impl<'a> Parser<'a> {
    fn err(&self, msg: &str) -> ParseError {
        ParseError {
            msg: msg.to_owned(),
            pos: self.pos,
        }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[inline]
    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            match b {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<Json<'a>, ParseError> {
        if depth >= MAX_DEPTH {
            return Err(self.err("maximum nesting depth exceeded"));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'n') => self.parse_literal(b"null", Json::Null),
            Some(b't') => self.parse_literal(b"true", Json::Bool(true)),
            Some(b'f') => self.parse_literal(b"false", Json::Bool(false)),
            Some(b'"') => self.parse_string().map(Json::Str),
            Some(b'[') => self.parse_array(depth + 1),
            Some(b'{') => self.parse_object(depth + 1),
            Some(b'-') | Some(b'0'..=b'9') => self.parse_number(),
            Some(_) => Err(self.err("unexpected byte")),
            None => Err(self.err("unexpected end of input")),
        }
    }

    fn parse_literal(&mut self, lit: &[u8], val: Json<'a>) -> Result<Json<'a>, ParseError> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(self.err("invalid literal"))
        }
    }

    fn parse_string(&mut self) -> Result<Cow<'a, str>, ParseError> {
        if self.peek() != Some(b'"') {
            return Err(self.err("expected '\"'"));
        }
        self.pos += 1;
        let start = self.pos;
        let mut out: Option<String> = None;
        let mut seg_start = start;

        while let Some(&b) = self.bytes.get(self.pos) {
            match b {
                b'"' => {
                    let s = &self.input[seg_start..self.pos];
                    self.pos += 1;
                    return if let Some(mut owned) = out {
                        owned.push_str(s);
                        Ok(Cow::Owned(owned))
                    } else {
                        Ok(Cow::Borrowed(s))
                    };
                }
                b'\\' => {
                    let s = &self.input[seg_start..self.pos];
                    let buf = out.get_or_insert_with(|| String::with_capacity(s.len() + 32));
                    buf.push_str(s);
                    self.pos += 1;
                    match self.peek() {
                        Some(b'"') => { buf.push('"'); self.pos += 1; }
                        Some(b'\\') => { buf.push('\\'); self.pos += 1; }
                        Some(b'/') => { buf.push('/'); self.pos += 1; }
                        Some(b'b') => { buf.push('\x08'); self.pos += 1; }
                        Some(b'f') => { buf.push('\x0c'); self.pos += 1; }
                        Some(b'n') => { buf.push('\n'); self.pos += 1; }
                        Some(b'r') => { buf.push('\r'); self.pos += 1; }
                        Some(b't') => { buf.push('\t'); self.pos += 1; }
                        Some(b'u') => {
                            self.pos += 1;
                            let code = self.parse_hex4()?;
                            if (0xD800..=0xDBFF).contains(&code) {
                                // High surrogate: expect \uXXXX low surrogate
                                if self.bytes[self.pos..].starts_with(b"\\u") {
                                    self.pos += 2;
                                    let low = self.parse_hex4()?;
                                    if (0xDC00..=0xDFFF).contains(&low) {
                                        let combined = 0x10000
                                            + (((code - 0xD800) as u32) << 10)
                                            + ((low - 0xDC00) as u32);
                                        let ch = char::from_u32(combined)
                                            .ok_or_else(|| self.err("invalid surrogate pair"))?;
                                        buf.push(ch);
                                    } else {
                                        return Err(self.err("invalid low surrogate"));
                                    }
                                } else {
                                    return Err(self.err("missing low surrogate"));
                                }
                            } else {
                                let ch = char::from_u32(code as u32)
                                    .ok_or_else(|| self.err("invalid unicode scalar"))?;
                                buf.push(ch);
                            }
                        }
                        _ => return Err(self.err("invalid escape sequence")),
                    }
                    seg_start = self.pos;
                }
                0x00..=0x1f => return Err(self.err("unescaped control character in string")),
                _ => self.pos += 1,
            }
        }
        Err(self.err("unterminated string"))
    }

    #[inline]
    fn parse_hex4(&mut self) -> Result<u16, ParseError> {
        let Some(slice) = self.bytes.get(self.pos..self.pos + 4) else {
            return Err(self.err("truncated \\uXXXX escape"));
        };
        let (Some(a), Some(b), Some(c), Some(d)) = (
            hex_nibble(slice[0]),
            hex_nibble(slice[1]),
            hex_nibble(slice[2]),
            hex_nibble(slice[3]),
        ) else {
            return Err(self.err("invalid hex in \\uXXXX"));
        };
        self.pos += 4;
        Ok(((a as u16) << 12) | ((b as u16) << 8) | ((c as u16) << 4) | (d as u16))
    }

    fn parse_number(&mut self) -> Result<Json<'a>, ParseError> {
        let start = self.pos;
        let mut is_float = false;

        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(self.err("invalid number")),
        }
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.err("expected digit after '.'"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.err("expected digit in exponent"));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }

        let s = &self.input[start..self.pos];
        if !is_float
            && let Ok(n) = s.parse::<i64>()
        {
            return Ok(Json::Int(n));
        }
        let f = s.parse::<f64>().map_err(|_| self.err("invalid float"))?;
        if !f.is_finite() {
            return Err(self.err("float overflow"));
        }
        Ok(Json::Float(f))
    }

    fn parse_array(&mut self, depth: usize) -> Result<Json<'a>, ParseError> {
        self.pos += 1; // skip '['
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Json::Arr(Vec::new()));
        }
        let mut items = Vec::with_capacity(8);
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err(self.err("expected ',' or ']' in array")),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<Json<'a>, ParseError> {
        self.pos += 1; // skip '{'
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Json::Obj(Vec::new()));
        }
        let mut entries = Vec::with_capacity(8);
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(self.err("expected ':' after object key"));
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            entries.push((key, val));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Json::Obj(entries));
                }
                _ => return Err(self.err("expected ',' or '}' in object")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_unicode() {
        let input = r#"{"ok":true,"n":42,"neg":-3.5,"s":"hi\n\"🌍\"","arr":[null,1,2]}"#;
        let v = Json::parse(input).unwrap();
        assert_eq!(v.get_bool("ok"), Some(true));
        assert_eq!(v.get_i64("n"), Some(42));
        assert_eq!(v.get_str("s"), Some("hi\n\"🌍\""));
        assert!(matches!(v.get("s"), Some(Json::Str(Cow::Owned(_)))));
        assert!(v.get("ok").is_some());
        let out = v.to_json_string();
        assert_eq!(Json::parse(&out).unwrap(), v);
    }

    #[test]
    fn borrowed_zero_alloc_strings() {
        let v = Json::parse(r#"{"plain":"hello world"}"#).unwrap();
        match v.get("plain") {
            Some(Json::Str(Cow::Borrowed("hello world"))) => {}
            other => panic!("expected borrowed str, got {other:?}"),
        }
    }

    #[test]
    fn surrogate_pair() {
        let v = Json::parse(r#""\uD83D\uDE80""#).unwrap();
        assert_eq!(v.as_str(), Some("🚀"));
    }

    #[test]
    fn invalid_and_lone_surrogates() {
        assert!(Json::parse(r#""\uD83D""#).is_err());
        assert!(Json::parse(r#""\uDC00""#).is_err());
        assert!(Json::parse(r#""\uD83D\u0041""#).is_err());
        assert!(Json::parse(r#""\uD83Dabc""#).is_err());
        assert!(Json::parse(r#""\u12""#).is_err());
        assert!(Json::parse(r#""\uZZZZ""#).is_err());
        assert!(Json::parse(r#""\x41""#).is_err());
        assert!(Json::parse(r#""\q""#).is_err());
    }

    #[test]
    fn control_chars_rejected_and_escaped_roundtrip() {
        for b in 0u8..0x20 {
            let s = format!("\"{}\"", b as char);
            assert!(Json::parse(&s).is_err(), "unescaped ctrl 0x{b:02x} should fail");
            let mut escaped = String::new();
            write_escaped_str(&format!("{}", b as char), &mut escaped);
            let parsed = Json::parse(&escaped).unwrap();
            assert_eq!(parsed.as_str(), Some(format!("{}", b as char).as_str()));
        }
        let v = Json::parse(r#""\b\f\n\r\t""#).unwrap();
        assert_eq!(v.as_str(), Some("\x08\x0c\n\r\t"));
    }

    #[test]
    fn number_edge_cases_and_strict_get_i64() {
        assert!(Json::parse("01").is_err());
        assert!(Json::parse("-01").is_err());
        assert!(Json::parse("1.").is_err());
        assert!(Json::parse("1e").is_err());
        assert!(Json::parse("1e+").is_err());
        assert!(Json::parse("1e9999").is_err());
        assert!(Json::parse("-1e9999").is_err());
        assert_eq!(Json::parse("0").unwrap(), Json::Int(0));
        assert_eq!(Json::parse("-0").unwrap(), Json::Int(0));
        assert_eq!(Json::parse(&i64::MAX.to_string()).unwrap(), Json::Int(i64::MAX));
        assert_eq!(Json::parse(&i64::MIN.to_string()).unwrap(), Json::Int(i64::MIN));

        let obj = Json::parse(r#"{"f":1.9,"i":7,"neg":-3}"#).unwrap();
        assert_eq!(obj.get_i64("f"), None);
        assert_eq!(obj.get_usize("f"), None);
        assert_eq!(obj.get_i64("i"), Some(7));
        assert_eq!(obj.get_usize("i"), Some(7));
        assert_eq!(obj.get_i64("neg"), Some(-3));
        assert_eq!(obj.get_usize("neg"), None);
    }

    #[test]
    fn nesting_depth_limit() {
        let ok = format!("{}1{}", "[".repeat(MAX_DEPTH - 1), "]".repeat(MAX_DEPTH - 1));
        assert!(Json::parse(&ok).is_ok());
        let too_deep = format!("{}1{}", "[".repeat(MAX_DEPTH), "]".repeat(MAX_DEPTH));
        assert!(Json::parse(&too_deep).is_err());
    }

    #[test]
    fn trailing_empty_whitespace_and_duplicate_keys() {
        assert!(Json::parse("").is_err());
        assert!(Json::parse("   \t\n").is_err());
        assert!(Json::parse("123 trailing").is_err());
        assert!(Json::parse("{} []").is_err());

        let dup = Json::parse(r#"{"a":1,"b":2,"a":3}"#).unwrap();
        assert_eq!(dup.get_i64("a"), Some(3));
        assert_eq!(dup.get_i64("b"), Some(2));
    }

    #[test]
    fn stack_int_formatter() {
        let mut s = String::new();
        push_i64(0, &mut s);
        s.push(',');
        push_i64(42, &mut s);
        s.push(',');
        push_i64(i64::MAX, &mut s);
        s.push(',');
        push_i64(i64::MIN, &mut s);
        assert_eq!(s, format!("0,42,{},{}", i64::MAX, i64::MIN));
    }
}
