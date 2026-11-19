//! `.env` file handling: the canonical Hermes tokenizer, the python-dotenv
//! loader parser (for the environment-loading path), and the writers.
//!
//! Two parsers, exactly like Python (F1.4):
//! - [`parse_env_text`] — port of `agent/secret_scope._parse_env_text`, the
//!   canonical read used by every reader boundary (profile scopes, `hermes
//!   config` loads, scrubs). Line-based; no multi-line values.
//! - [`parse_dotenv_assignments`] — port of python-dotenv's `DotEnv.parse`
//!   (parser.py), the engine `env_loader._parse_dotenv_file` feeds to the
//!   interpolation pass. Quoted values may span lines; escape handling and
//!   inline-comment rules differ subtly from the canonical reader.
//!
//! Writers port `hermes_cli.config.save_env_value`/`remove_env_value`
//! semantics: replace the line assigning the key (plain, `export`-prefixed
//! or `KEY = value` shapes) or append; atomically replace the file.

use std::fs;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum EnvError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid environment variable name: {0:?}")]
    BadName(String),
}

pub type Result<T> = std::result::Result<T, EnvError>;

// ---------------------------------------------------------------------------
// Canonical reader (agent/secret_scope._parse_env_text)
// ---------------------------------------------------------------------------

/// Split like Python `str.splitlines()` for the separators .env files use
/// (`\r\n`, `\n`, `\r`).
fn split_lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let bytes = text.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        let c = bytes[idx];
        if c == b'\n' {
            out.push(trim_cr(&text[start..idx]));
            start = idx + 1;
        } else if c == b'\r' {
            out.push(&text[start..idx]);
            if idx + 1 < bytes.len() && bytes[idx + 1] == b'\n' {
                start = idx + 2; // \r\n is one separator
                idx += 1;
            } else {
                start = idx + 1;
            }
        }
        idx += 1;
    }
    if start < bytes.len() || out.is_empty() {
        out.push(&text[start..]);
    }
    out
}

fn trim_cr(s: &str) -> &str {
    s.strip_suffix('\r').unwrap_or(s)
}

/// Strip a dotenv-style inline comment (python-dotenv semantics): quoted
/// values scan to the matching close quote (backslash-aware for double
/// quotes); unquoted values truncate only at a `#` preceded by whitespace.
fn strip_inline_comment(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        return value.to_string();
    }
    let quote = value.as_bytes()[0];
    if quote == b'\'' || quote == b'"' {
        let chars: Vec<char> = value.chars().collect();
        let mut i = 1usize;
        while i < chars.len() {
            let ch = chars[i];
            if quote == b'"' && ch == '\\' {
                i += 2;
                continue;
            }
            if ch as u32 == quote as u32 {
                let rest: String = chars[i + 1..].iter().collect();
                let trimmed = rest.trim_start();
                if trimmed.starts_with('#') {
                    return chars[..=i].iter().collect();
                }
                return value.to_string();
            }
            i += 1;
        }
        return value.to_string(); // unterminated quote: leave as-is
    }
    // Unquoted: split at the first whitespace-then-`#`.
    let bytes = value.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i] == b'#' && (bytes[i - 1] as char).is_whitespace() {
            return value[..i].trim().to_string();
        }
    }
    value.to_string()
}

/// Parse the small value subset Hermes writes itself (bare, 'single', or
/// "double" with `\"` / `\\` escapes) — port of `_parse_env_value`.
fn parse_env_value(raw_value: &str) -> String {
    let value = raw_value.trim();
    let bytes = value.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"' {
        let quoted = &value[1..value.len() - 1];
        let mut out = String::with_capacity(quoted.len());
        let mut i = 0usize;
        let qb = quoted.as_bytes();
        while i < qb.len() {
            let escaped =
                qb[i] == b'\\' && i + 1 < qb.len() && (qb[i + 1] == b'"' || qb[i + 1] == b'\\');
            if escaped {
                out.push(qb[i + 1] as char);
                i += 2;
            } else {
                let ch = quoted[i..].chars().next().expect("non-empty slice");
                out.push(ch);
                i += ch.len_utf8();
            }
        }
        return out;
    }
    if bytes.len() >= 2 && bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'' {
        return value[1..value.len() - 1].to_string();
    }
    value.to_string()
}

/// THE `.env` tokenizer: dict-only parse of already-read text (port of
/// `_parse_env_text`). Later assignments overwrite earlier ones, like a
/// Python dict comprehension in file order.
pub fn parse_env_text(text: &str) -> Vec<(String, String)> {
    let mut secrets: Vec<(String, String)> = Vec::new();
    let set = |key: String, value: String, secrets: &mut Vec<(String, String)>| {
        if let Some(entry) = secrets.iter_mut().find(|(k, _)| k == &key) {
            entry.1 = value;
        } else {
            secrets.push((key, value));
        }
    };
    for raw_line in split_lines(text) {
        let mut line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("export ") {
            line = rest.trim_start();
        }
        let Some(eq) = line.find('=') else { continue };
        let key = line[..eq].trim();
        if !key.is_empty() {
            let value = parse_env_value(&strip_inline_comment(&line[eq + 1..]));
            set(key.to_string(), value, &mut secrets);
        }
    }
    secrets
}

/// Decode file bytes like `_decode_env_bytes` / `_dotenv_assignments`:
/// UTF-16 BOMs are rewritten mentally as UTF-8, UTF-8-BOM stripped, invalid
/// UTF-8 falls back to latin-1, NULs stripped (loader path only).
pub fn decode_env_bytes(raw: &[u8], nul_strip: bool) -> String {
    let mut text = if raw.starts_with(&[0xFF, 0xFE]) || raw.starts_with(&[0xFE, 0xFF]) {
        let le = raw.starts_with(&[0xFF, 0xFE]);
        let body = &raw[2..];
        let units: Vec<u16> = body
            .chunks_exact(2)
            .map(|pair| {
                if le {
                    u16::from_le_bytes([pair[0], pair[1]])
                } else {
                    u16::from_be_bytes([pair[0], pair[1]])
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    } else if raw.starts_with(&[0xFF, 0xFE, 0x00, 0x00])
        || raw.starts_with(&[0x00, 0x00, 0xFE, 0xFF])
    {
        // UTF-32 is refused upstream; lossy-decode via latin-1 mapping would
        // corrupt — decode as UTF-32LE/BE lossy for a deterministic result.
        utf32_lossy(raw)
    } else if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        String::from_utf8_lossy(&raw[3..]).into_owned()
    } else {
        match std::str::from_utf8(raw) {
            Ok(s) => s.to_string(),
            Err(_) => raw.iter().map(|&b| b as char).collect(),
        }
    };
    if nul_strip {
        text = text.replace('\0', "");
    }
    text
}

fn utf32_lossy(raw: &[u8]) -> String {
    let (bytes, le) = if raw.starts_with(&[0xFF, 0xFE, 0x00, 0x00]) {
        (&raw[4..], true)
    } else {
        (&raw[4..], false)
    };
    let mut units = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        let mut arr = [0u8; 4];
        arr.copy_from_slice(chunk);
        let v = if le {
            u32::from_le_bytes(arr)
        } else {
            u32::from_be_bytes(arr)
        };
        units.push(v);
    }
    String::from_utf16_lossy(
        &units
            .into_iter()
            .filter_map(|v| u16::try_from(v).ok())
            .collect::<Vec<_>>(),
    )
}

/// Canonical file reader: absent/unreadable → empty (never errors), BOM
/// stripped, invalid UTF-8 → latin-1 (port of `load_env_file` minus the
/// process-local memo cache).
pub fn load_env_file(path: &Path) -> Vec<(String, String)> {
    match fs::read(path) {
        Ok(raw) => parse_env_text(&decode_env_bytes(&raw, false)),
        Err(_) => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// python-dotenv loader parser (parser.py port)
// ---------------------------------------------------------------------------

/// One assignment as the dotenv loader sees it: `None` value = bare key line.
pub type Assignment = (String, Option<String>);

#[derive(Debug, Clone, Copy, PartialEq)]
enum DotErr {
    EndOfString,
}

/// Port of `DotEnv.parse` — the exact regex behaviors of python-dotenv's
/// parser module, as a hand-rolled scanner.
pub fn parse_dotenv_assignments(text: &str) -> Vec<Assignment> {
    let s = text.strip_prefix('\u{feff}').unwrap_or(text);
    let b = s.as_bytes();
    let mut pos = 0usize;
    let mut out = Vec::new();
    while pos < b.len() {
        match parse_binding(s, b, &mut pos) {
            Some(binding) => {
                if let Some(key) = binding.0 {
                    out.push((key, binding.1));
                }
            }
            None => break,
        }
    }
    out
}

/// Read a run of chars matching `pred`, horizontal whitespace only
/// (`[^\S\r\n]`): whitespace except `\r`/`\n`.
fn take_while(b: &[u8], mut pos: usize, pred: impl Fn(u8) -> bool) -> usize {
    while pos < b.len() {
        let c = b[pos];
        let is_nl = c == b'\n' || c == b'\r';
        if !is_nl && pred(c) {
            pos += 1;
        } else {
            break;
        }
    }
    pos
}

fn take_newline(b: &[u8], pos: usize) -> Option<usize> {
    if b.get(pos) == Some(&b'\r') {
        if b.get(pos + 1) == Some(&b'\n') {
            Some(pos + 2)
        } else {
            Some(pos + 1)
        }
    } else if b.get(pos) == Some(&b'\n') {
        Some(pos + 1)
    } else {
        None
    }
}

/// `\\` escape pair inside a quoted scalar: the backslash escapes whatever
/// follows (so `\\` is not mistaken for the start of an escaped quote).
fn scan_quoted(b: &[u8], mut pos: usize, quote: u8) -> std::result::Result<usize, DotErr> {
    pos += 1; // opening quote
    while pos < b.len() {
        let c = b[pos];
        if c == b'\\' {
            pos += 2;
            continue;
        }
        if c == quote {
            return Ok(pos);
        }
        pos += 1;
    }
    Err(DotErr::EndOfString)
}

fn decode_single_quote_escapes(inner: &str) -> String {
    // decode_escapes(`\\[\\']`) — `\\` → `\`, `\'` → `'`
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek() {
                Some('\\') => {
                    out.push('\\');
                    chars.next();
                }
                Some('\'') => {
                    out.push('\'');
                    chars.next();
                }
                _ => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn decode_double_quote_escapes(inner: &str) -> String {
    // decode_escapes(`\\[\\'\"abfnrtv]`) — unicode-escape of each match
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek() {
                Some('\\') => {
                    out.push('\\');
                    chars.next();
                }
                Some('\'') => {
                    out.push('\'');
                    chars.next();
                }
                Some('"') => {
                    out.push('"');
                    chars.next();
                }
                Some('a') => {
                    out.push('\u{7}');
                    chars.next();
                }
                Some('b') => {
                    out.push('\u{8}');
                    chars.next();
                }
                Some('f') => {
                    out.push('\u{c}');
                    chars.next();
                }
                Some('n') => {
                    out.push('\n');
                    chars.next();
                }
                Some('r') => {
                    out.push('\r');
                    chars.next();
                }
                Some('t') => {
                    out.push('\t');
                    chars.next();
                }
                Some('v') => {
                    out.push('\u{b}');
                    chars.next();
                }
                _ => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Parse one binding at `pos`, advancing past the line. Returns
/// `(Option<key>, Option<value>)` (key None = comment/invalid/error line,
/// which python-dotenv's parser skips). The failure path skips `_rest_of_line`
/// from the failure point exactly like the Python parser's `except Error`
/// branch — a failed multi-line quoted scalar therefore consumes to EOF, not
/// just to the next line.
#[allow(clippy::too_many_lines)]
fn parse_binding(s: &str, b: &[u8], pos: &mut usize) -> Option<(Option<String>, Option<String>)> {
    // Horizontal whitespace only (`[^\S\r\n]` in the Python regexes).
    let hws = |c: u8| (c as char).is_whitespace() && c != b'\n' && c != b'\r';
    // `_rest_of_line`: skip to (and consume) the next newline or EOF.
    macro_rules! rest_of_line {
        () => {{
            while *pos < b.len() && take_newline(b, *pos).is_none() {
                *pos += 1;
            }
            if let Some(next) = take_newline(b, *pos) {
                *pos = next;
            }
        }};
    }
    // Failure path mirrors the parser's `except Error` branch.
    macro_rules! fail {
        () => {{
            rest_of_line!();
            return Some((None, None));
        }};
    }
    // _multiline_whitespace (includes newlines)
    while *pos < b.len() && (b[*pos] as char).is_whitespace() {
        *pos += 1;
    }
    if *pos >= b.len() {
        return None;
    }
    // _export
    if s[*pos..].starts_with("export") && b[*pos + 6..].first().map(|c| hws(*c)) == Some(true) {
        *pos += 6;
        *pos = take_while(b, *pos, hws);
    }
    // parse_key
    let key: Option<String>;
    match b.get(*pos) {
        Some(b'#') => key = None,
        Some(b'\'') => {
            // _single_quoted_key `'([^']+)'` — single line, no escapes.
            let mut q = *pos + 1;
            let end = loop {
                if q >= b.len() || b[q] == b'\n' || b[q] == b'\r' {
                    fail!();
                }
                if b[q] == b'\'' {
                    break q;
                }
                q += 1;
            };
            key = Some(s[*pos + 1..end].to_string());
            *pos = end + 1;
        }
        Some(_) => {
            // _unquoted_key `[^=#\s]+`
            let start = *pos;
            *pos = take_while(b, *pos, |c| c != b'=' && c != b'#' && !hws(c));
            if *pos == start {
                fail!(); // `[^=#\s]+` matched nothing
            }
            key = Some(s[start..*pos].to_string());
        }
        None => return None,
    }
    // _whitespace
    *pos = take_while(b, *pos, hws);
    // Value or bare key
    let mut value: Option<String> = None;
    if b.get(*pos) == Some(&b'=') {
        // _equal_sign `=[^\S\r\n]*`
        *pos += 1;
        let ws = take_while(b, *pos, hws);
        let had_ws = ws > *pos;
        *pos = ws;
        if had_ws && b.get(*pos) == Some(&b'#') {
            // `KEY= # comment` → empty value, rest of the line is a comment.
            value = Some(String::new());
        } else {
            match parse_dotenv_value(s, b, pos) {
                Ok(v) => value = Some(v),
                Err(_) => fail!(),
            }
        }
    }
    // _comment `[^\S\r\n]*#[^\r\n]*` — optional.
    let c_end = take_while(b, *pos, hws);
    if b.get(c_end) == Some(&b'#') {
        *pos = c_end;
        while *pos < b.len() && take_newline(b, *pos).is_none() {
            *pos += 1;
        }
        if let Some(next) = take_newline(b, *pos) {
            *pos = next;
        }
        return Some((key, value));
    }
    // _end_of_line `[^\S\r\n]*(\r\n|\n|\r|$)` — strict: a line that cannot
    // end here is an error binding (python-dotenv drops it entirely).
    *pos = take_while(b, *pos, hws);
    if *pos >= b.len() {
        return Some((key, value));
    }
    match take_newline(b, *pos) {
        Some(next) => *pos = next,
        None => fail!(),
    }
    Some((key, value))
}

fn parse_dotenv_value(s: &str, b: &[u8], pos: &mut usize) -> std::result::Result<String, DotErr> {
    match b.get(*pos) {
        Some(b'\'') => {
            let end = scan_quoted(b, *pos, b'\'')?;
            let inner = &s[*pos + 1..end];
            *pos = end + 1;
            Ok(decode_single_quote_escapes(inner))
        }
        Some(b'"') => {
            let end = scan_quoted(b, *pos, b'"')?;
            let inner = &s[*pos + 1..end];
            *pos = end + 1;
            Ok(decode_double_quote_escapes(inner))
        }
        None | Some(b'\n') | Some(b'\r') => Ok(String::new()),
        _ => {
            // _unquoted_value: rest of the line
            let mut end = *pos;
            while end < b.len() && b[end] != b'\n' && b[end] != b'\r' {
                end += 1;
            }
            let part = &s[*pos..end];
            *pos = end;
            // `re.sub(r"\s+#.*", "", part).rstrip()`
            let mut cut = part.len();
            let pb = part.as_bytes();
            for i in 1..pb.len() {
                if pb[i] == b'#' && (pb[i - 1] as char).is_whitespace() {
                    cut = i;
                    break;
                }
            }
            Ok(part[..cut].trim_end().to_string())
        }
    }
}

// ---------------------------------------------------------------------------
// Writer (hermes_cli.config.save_env_value / remove_env_value)
// ---------------------------------------------------------------------------

/// Quote values containing characters with special dotenv meaning — port of
/// `_quote_env_value` (any whitespace is quoted so `set -a; . file` keeps
/// paths intact).
pub fn quote_env_value(value: &str) -> String {
    if value.is_empty() {
        return value.to_string();
    }
    let special = value.contains('#')
        || value.contains('"')
        || value.contains('\'')
        || value.chars().any(|c| c.is_whitespace());
    if !special {
        return value.to_string();
    }
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// True when a .env line assigns `key` — plain, `export`-prefixed, or
/// `KEY = value` — matching exactly the shapes the canonical reader parses.
pub fn env_line_defines_key(line: &str, key: &str, windows: bool) -> bool {
    let policy = |k: &str| {
        if windows {
            k.to_ascii_uppercase()
        } else {
            k.to_string()
        }
    };
    let mut stripped = line.trim();
    if let Some(rest) = stripped.strip_prefix("export ") {
        stripped = rest.trim_start();
    }
    let Some(eq) = stripped.find('=') else {
        return false;
    };
    policy(stripped[..eq].trim()) == policy(key)
}

/// Read .env lines normalized (utf-8-sig, errors=replace, NUL-stripped).
fn read_env_lines(path: &Path) -> Vec<String> {
    let raw = fs::read(path).unwrap_or_default();
    let mut text = String::from_utf8_lossy(&raw).into_owned();
    if text.starts_with('\u{feff}') {
        text = text[3..].to_string();
    }
    text = text.replace('\0', "");
    split_lines(&text)
        .into_iter()
        .map(|l| format!("{l}\n"))
        .collect()
}

fn validate_env_name(key: &str) -> Result<()> {
    let valid = !key.is_empty()
        && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        && !key.bytes().next().expect("non-empty").is_ascii_digit();
    if !valid {
        return Err(EnvError::BadName(key.to_string()));
    }
    Ok(())
}

/// Save or update a value (port of `save_env_value` minus the process env
/// publish, managed-scope locks and sanitize hooks — those are runtime-layer
/// concerns the native backend implements at its own boundary).
pub fn save_env_value(path: &Path, key: &str, value: &str) -> Result<()> {
    validate_env_name(key)?;
    let value = value.replace(['\n', '\r'], "");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut lines = if path.exists() {
        read_env_lines(path)
    } else {
        Vec::new()
    };
    let serialized = quote_env_value(&value);
    match lines
        .iter()
        .position(|line| env_line_defines_key(line, key, cfg!(windows)))
    {
        Some(idx) => lines[idx] = format!("{key}={serialized}\n"),
        None => {
            if let Some(last) = lines.last_mut() {
                if !last.ends_with('\n') {
                    last.push('\n');
                }
            }
            lines.push(format!("{key}={serialized}\n"));
        }
    }
    crate::yaml_edit::atomic_write(path, &lines.concat()).map_err(Into::into)
}

/// Remove a key's line if present (port of `remove_env_value`).
pub fn remove_env_value(path: &Path, key: &str) -> Result<()> {
    validate_env_name(key)?;
    if !path.exists() {
        return Ok(());
    }
    let mut lines = read_env_lines(path);
    lines.retain(|line| !env_line_defines_key(line, key, cfg!(windows)));
    crate::yaml_edit::atomic_write(path, &lines.concat()).map_err(Into::into)
}
