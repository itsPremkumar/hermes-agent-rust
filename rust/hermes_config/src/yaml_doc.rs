//! YAML document model for `config.yaml` — the data half of the F1.3 gap.
//!
//! Mirrors the semantics hermes relies on from `hermes_yaml` (ruamel pinned to
//! YAML 1.1): yes/no/on/off/y/n booleans, duplicate-key rejection, plain/quoted
//! scalars, flow collections, block scalars. Anchors, aliases, tags and
//! multi-document streams are parsed for *load parity* of simple documents but
//! the EDITOR refuses them (fail closed — config files never contain them and
//! a wrong merge could corrupt user state).
//!
//! A second, independent cross-check lives in the tests: this scanner's data
//! output is compared against `yaml-rust2` for a corpus of documents so a
//! scanner bug cannot silently pass. The real contract gate is the
//! Python↔Rust differential suite in `migration/test_config_parity.py`.

use std::fmt;

use serde_json::Value as Json;

#[derive(Debug, Clone, PartialEq)]
pub enum YValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Seq(Vec<YValue>),
    Map(Vec<(String, YValue)>),
}

#[derive(Debug, Error)]
pub enum YamlError {
    #[error("YAML parse error at line {line}: {message}")]
    Parse { line: usize, message: String },
    #[error("unsupported YAML feature at line {line}: {message}")]
    Unsupported { line: usize, message: String },
}

pub type Result<T> = std::result::Result<T, YamlError>;

use thiserror::Error;

impl YamlError {
    fn parse(line: usize, message: impl Into<String>) -> Self {
        YamlError::Parse {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for YValue {
    /// Debug-style rendering (not YAML emission — see [`crate::yaml_edit`]).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            YValue::Null => write!(f, "null"),
            YValue::Bool(b) => write!(f, "{b}"),
            YValue::Int(i) => write!(f, "{i}"),
            YValue::Float(x) => write!(f, "{x}"),
            YValue::Str(s) => write!(f, "{s:?}"),
            YValue::Seq(items) => {
                write!(f, "[")?;
                for (i, v) in items.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{v}")?;
                }
                write!(f, "]")
            }
            YValue::Map(entries) => {
                write!(f, "{{")?;
                for (i, (k, v)) in entries.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{k}: {v}")?;
                }
                write!(f, "}}")
            }
        }
    }
}

/// Python `==` on the loaded scalar types, which the merge's unchanged check
/// relies on: `1 == 1.0` is True (keep the original node), `True == 1` is
/// True numerically but the writer distinguishes the bool-ness explicitly.
pub fn py_equal(a: &YValue, b: &YValue) -> bool {
    match (a, b) {
        (YValue::Null, YValue::Null) => true,
        (YValue::Bool(x), YValue::Bool(y)) => x == y,
        (YValue::Int(x), YValue::Int(y)) => x == y,
        // Rust f64 equality already gives Python's NaN != NaN.
        (YValue::Float(x), YValue::Float(y)) => x == y,
        (YValue::Int(x), YValue::Float(y)) | (YValue::Float(y), YValue::Int(x)) => {
            (*x as f64) == *y
        }
        (YValue::Str(x), YValue::Str(y)) => x == y,
        (YValue::Seq(x), YValue::Seq(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| py_equal(a, b))
        }
        (YValue::Map(x), YValue::Map(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y)
                    .all(|((ka, va), (kb, vb))| ka == kb && py_equal(va, vb))
        }
        // bool vs int is a real change for YAML readers (utils/files.py:625-627)
        (YValue::Bool(_), _) | (_, YValue::Bool(_)) => false,
        _ => false,
    }
}

impl YValue {
    pub fn from_json(v: &Json) -> Result<YValue> {
        Ok(match v {
            Json::Null => YValue::Null,
            Json::Bool(b) => YValue::Bool(*b),
            Json::Number(n) => {
                if let Some(i) = n.as_i64() {
                    YValue::Int(i)
                } else if let Some(u) = n.as_u64() {
                    YValue::Int(
                        i64::try_from(u).map_err(|_| {
                            YamlError::parse(0, format!("integer out of range: {u}"))
                        })?,
                    )
                } else {
                    YValue::Float(n.as_f64().unwrap_or(0.0))
                }
            }
            Json::String(s) => YValue::Str(s.clone()),
            Json::Array(items) => YValue::Seq(
                items
                    .iter()
                    .map(YValue::from_json)
                    .collect::<Result<Vec<_>>>()?,
            ),
            Json::Object(map) => {
                let mut entries = Vec::with_capacity(map.len());
                for (k, val) in map {
                    entries.push((k.clone(), YValue::from_json(val)?));
                }
                YValue::Map(entries)
            }
        })
    }

    pub fn to_json(&self) -> Json {
        match self {
            YValue::Null => Json::Null,
            YValue::Bool(b) => Json::Bool(*b),
            YValue::Int(i) => Json::Number((*i).into()),
            YValue::Float(x) => serde_json::Number::from_f64(*x)
                .map(Json::Number)
                .unwrap_or(Json::Null),
            YValue::Str(s) => Json::String(s.clone()),
            YValue::Seq(items) => Json::Array(items.iter().map(YValue::to_json).collect()),
            YValue::Map(entries) => {
                let mut map = serde_json::Map::new();
                for (k, v) in entries {
                    map.insert(k.clone(), v.to_json());
                }
                Json::Object(map)
            }
        }
    }

    pub fn as_map(&self) -> Option<&Vec<(String, YValue)>> {
        match self {
            YValue::Map(m) => Some(m),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Scalar resolution (YAML 1.1, matching ruamel with processing_version 1.1)
// ---------------------------------------------------------------------------

const YAML11_BOOLS: &[(&str, bool)] = &[
    ("y", true),
    ("Y", true),
    ("yes", true),
    ("Yes", true),
    ("YES", true),
    ("n", false),
    ("N", false),
    ("no", false),
    ("No", false),
    ("NO", false),
    ("true", true),
    ("True", true),
    ("TRUE", true),
    ("false", false),
    ("False", false),
    ("FALSE", false),
    ("on", true),
    ("On", true),
    ("ON", true),
    ("off", false),
    ("Off", false),
    ("OFF", false),
];

/// Resolve a plain (unquoted) scalar per YAML 1.1.
pub fn resolve_plain_scalar(raw: &str) -> YValue {
    let s = raw.trim();
    if s.is_empty() {
        return YValue::Null;
    }
    if s == "~" || s == "null" || s == "Null" || s == "NULL" {
        return YValue::Null;
    }
    if let Some((_, b)) = YAML11_BOOLS.iter().find(|(w, _)| *w == s) {
        return YValue::Bool(*b);
    }
    if let Some(v) = parse_yaml11_int(s) {
        return YValue::Int(v);
    }
    if let Some(v) = parse_yaml11_float(s) {
        return YValue::Float(v);
    }
    YValue::Str(raw.to_string())
}

fn parse_yaml11_int(s: &str) -> Option<i64> {
    let (neg, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let body = rest.replace('_', "");
    let value = if let Some(hex) = body.strip_prefix("0x") {
        i64::from_str_radix(hex, 16).ok()?
    } else if let Some(bin) = body.strip_prefix("0b") {
        i64::from_str_radix(bin, 2).ok()?
    } else if body.len() > 1 && body.starts_with('0') && body.bytes().all(|b| b.is_ascii_digit()) {
        i64::from_str_radix(&body, 8).ok()?
    } else {
        if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        body.parse::<i64>().ok()?
    };
    Some(if neg { -value } else { value })
}

fn parse_yaml11_float(s: &str) -> Option<f64> {
    let (neg, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let lower = rest.to_ascii_lowercase();
    let value = match lower.as_str() {
        ".inf" => f64::INFINITY,
        ".nan" => f64::NAN,
        _ => {
            let body = lower.replace('_', "");
            let mantissa_ok = {
                let mut parts = body.split(['e', 'E']);
                let mant = parts.next().unwrap_or("");
                let exp_ok = match parts.next() {
                    None => true,
                    Some(e) => {
                        let e = e.strip_prefix(['+', '-']).unwrap_or(e);
                        !e.is_empty() && e.bytes().all(|b| b.is_ascii_digit())
                    }
                };
                let dot = mant.matches('.').count();
                dot <= 1
                    && !mant.is_empty()
                    && mant.bytes().all(|b| b.is_ascii_digit() || b == b'.')
                    && mant.bytes().any(|b| b.is_ascii_digit())
                    && exp_ok
            };
            if !mantissa_ok {
                return None;
            }
            body.parse::<f64>().ok()?
        }
    };
    Some(if neg { -value } else { value })
}

/// Unescape a single-quoted scalar body (the only escape is `''`).
pub fn unescape_single_quoted(body: &str) -> String {
    body.replace("''", "'")
}

/// Unescape a double-quoted scalar body (standard YAML escapes).
pub fn unescape_double_quoted(body: &str) -> Result<String> {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('0') => out.push('\0'),
            Some('a') => out.push('\u{7}'),
            Some('b') => out.push('\u{8}'),
            Some('t') | Some('\t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('v') => out.push('\u{b}'),
            Some('f') => out.push('\u{c}'),
            Some('r') => out.push('\r'),
            Some('e') => out.push('\u{1b}'),
            Some(' ') => out.push(' '),
            Some('"') => out.push('"'),
            Some('/') => out.push('/'),
            Some('\\') => out.push('\\'),
            Some('N') => out.push('\u{85}'),
            Some('_') => out.push('\u{a0}'),
            Some('L') => out.push('\u{2028}'),
            Some('P') => out.push('\u{2029}'),
            Some('x') => out.push(hex_escape(&mut chars, 2)?),
            Some('u') => out.push(hex_escape(&mut chars, 4)?),
            Some('U') => out.push(hex_escape(&mut chars, 8)?),
            Some(other) => return Err(YamlError::parse(0, format!("invalid escape `\\{other}`"))),
            None => {
                return Err(YamlError::parse(
                    0,
                    "trailing backslash in double-quoted scalar",
                ));
            }
        }
    }
    Ok(out)
}

fn hex_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, n: usize) -> Result<char> {
    let mut value: u32 = 0;
    for _ in 0..n {
        let c = chars
            .next()
            .ok_or_else(|| YamlError::parse(0, "truncated hex escape"))?;
        let digit = c
            .to_digit(16)
            .ok_or_else(|| YamlError::parse(0, "bad hex escape"))?;
        value = value * 16 + digit;
    }
    char::from_u32(value).ok_or_else(|| YamlError::parse(0, "hex escape out of range"))
}

/// Escape a string for double-quoted emission.
pub fn escape_double_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\u{b}' => out.push_str("\\v"),
            '\u{c}' => out.push_str("\\f"),
            '\u{1b}' => out.push_str("\\e"),
            '\u{85}' => out.push_str("\\N"),
            '\u{a0}' => out.push_str("\\_"),
            _ => out.push(c),
        }
    }
    out
}
