//! Pure request-header construction / merge / credential-redaction helpers.
//!
//! Ports the real, pure header helpers used on the chat-completion request
//! path. Every value is an injected string fact: no env, config, clock,
//! network or filesystem is read, and no real credential is ever materialized.
//! Byte-parity fixtures live in `migration/fixtures/request_headers.json`.
//!
//! Source of truth:
//! - `hermes_cli/config_providers.py::normalize_extra_headers` — normalize an
//!   `extra_headers` mapping (string keys/values, drop `None`).
//! - `agent/transports/codex.py::_merge_extra_headers` — str-coerced merge of
//!   per-request headers onto an existing `extra_headers` map.
//! - `agent/anthropic_adapter.py::_beta_header`, `::_attribution_headers` —
//!   conditional `anthropic-beta` header and the attribution/User-Agent set.
//!   The version is injected here (the Python source reads `get_version_info()`).
//! - `agent/turn_api_request.py::_set_extra_header` — copy-on-write header set.
//! - `agent/model_metadata.py::_auth_headers` — `Authorization: Bearer` from an
//!   already-materialized opaque token (the Python source resolves command
//!   tokens via `materialize_probe_api_key`; that resolution is the caller's
//!   job, the opaque result is injected here).
//! - `agent/redact_headers.py::redact_header_credentials` — full byte-faithful
//!   port of the header-credential masking passes (secret / Cookie headers in
//!   raw, curl and inline forms), plus `SECRET_HEADER_NAME_LIST`.
//!
//! `agent/chat_completion_headers.py` contains no pure header builder — its only
//! function (`_chat_completion_capturing_headers`) performs a real SDK call — so
//! the construction helpers above are the closest real pure request-header
//! helpers and are ported faithfully instead of inventing an API.

use serde_json::{Map, Value};

// ---------------------------------------------------------------------------
// Injected facts
// ---------------------------------------------------------------------------

/// Opaque string facts the construction helpers operate on. No credential is
/// invented: `api_token` must already be a materialized (possibly placeholder)
/// value supplied by the caller.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeaderFacts {
    /// Already-materialized API token / key (opaque; never read from env).
    pub api_token: Option<String>,
    /// Version string used to build the attribution User-Agent.
    pub user_agent_version: Option<String>,
    /// Anthropic beta identifiers for the conditional `anthropic-beta` header.
    pub betas: Vec<String>,
    /// Raw per-request extra headers (may contain `null` values to drop).
    pub extra_headers: Value,
    /// Existing `extra_headers` to merge onto.
    pub default_headers: Value,
}

impl HeaderFacts {
    pub fn new() -> Self {
        Self::default()
    }
}

// ---------------------------------------------------------------------------
// Header construction / merge (pure ports with the Python function names)
// ---------------------------------------------------------------------------

/// `hermes_cli.config_providers::normalize_extra_headers`: a non-dict or empty
/// input becomes `{}`; otherwise keys stay strings and values are Python
/// `str()`-coerced with `None` entries dropped.
fn py_str(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "True" } else { "False" }.to_string()),
        Value::Null => None,
        _ => None,
    }
}

/// `normalize_extra_headers` (hermes_cli/config_providers.py).
pub fn normalize_extra_headers(extra: &Value) -> Value {
    let mut out = Map::new();
    let Value::Object(obj) = extra else {
        return Value::Object(out);
    };
    if obj.is_empty() {
        return Value::Object(out);
    }
    for (key, value) in obj {
        if let Some(text) = py_str(value) {
            // JSON object keys are already strings (Python's `str(k)`).
            out.insert(key.clone(), Value::String(text));
        }
    }
    Value::Object(out)
}

/// `agent.transports.codex::_merge_extra_headers`: str-coerce a copy of
/// `existing` (empty keys and `None` values dropped), then update with
/// `additions` (the most specific headers win).
pub fn merge_extra_headers(existing: &Value, additions: &Value) -> Value {
    let mut merged = Map::new();
    if let Value::Object(obj) = existing {
        for (key, value) in obj {
            if !key.is_empty() {
                if let Some(text) = py_str(value) {
                    merged.insert(key.clone(), Value::String(text));
                }
            }
        }
    }
    if let Value::Object(obj) = additions {
        for (key, value) in obj {
            merged.insert(key.clone(), value.clone());
        }
    }
    Value::Object(merged)
}

/// `agent.turn_api_request::_set_extra_header`: copy-on-write set (the source
/// dict may be shared with transport defaults, so it is never mutated).
pub fn set_extra_header(headers: &Value, key: &str, value: &str) -> Value {
    let mut out = headers.as_object().cloned().unwrap_or_default();
    out.insert(key.to_string(), Value::String(value.to_string()));
    Value::Object(out)
}

/// `agent.anthropic_adapter::_beta_header`: `{"anthropic-beta": ...}` when
/// there are betas, else `{}`.
pub fn beta_header(betas: &[String]) -> Value {
    if betas.is_empty() {
        return Value::Object(Map::new());
    }
    let mut out = Map::new();
    out.insert("anthropic-beta".to_string(), Value::String(betas.join(",")));
    Value::Object(out)
}

/// `agent.anthropic_adapter::_attribution_headers` with the version injected
/// instead of reading `get_version_info()`.
pub fn attribution_headers(version: &str) -> Value {
    let mut out = Map::new();
    out.insert(
        "HTTP-Referer".to_string(),
        Value::String("https://hermes-agent.nousresearch.com".to_string()),
    );
    out.insert(
        "X-Title".to_string(),
        Value::String("Hermes Agent".to_string()),
    );
    out.insert(
        "User-Agent".to_string(),
        Value::String(format!("HermesAgent/{version}")),
    );
    Value::Object(out)
}

/// `agent.model_metadata::_auth_headers` with an already-materialized opaque
/// token injected: `{"Authorization": "Bearer <token>"}` for a truthy token,
/// else `{}`.
pub fn bearer_auth_headers(token: Option<&str>) -> Value {
    let mut out = Map::new();
    if let Some(token) = token {
        if !token.is_empty() {
            out.insert(
                "Authorization".to_string(),
                Value::String(format!("Bearer {token}")),
            );
        }
    }
    Value::Object(out)
}

// ---------------------------------------------------------------------------
// Redaction (byte-faithful port of agent/redact_headers.py)
// ---------------------------------------------------------------------------

/// `SECRET_HEADER_NAME_LIST` from agent/redact_headers.py.
pub const SECRET_HEADER_NAME_LIST: [&str; 7] = [
    "x-api-key",
    "x-goog-api-key",
    "api-key",
    "apikey",
    "x-api-token",
    "x-auth-token",
    "x-access-token",
];

/// Exact, case-insensitive membership test for a header *name* (the
/// header-name matching half of the redactor).
pub fn is_secret_header_name(name: &str) -> bool {
    SECRET_HEADER_NAME_LIST
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(name))
}

fn hspace(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

/// Python `re` `\s` over the ASCII subset (the patterns only classify ASCII
/// separators; UTF-8 continuation bytes are never whitespace).
fn py_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c)
}

fn trim_end_hspace(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && hspace(bytes[end - 1]) {
        end -= 1;
    }
    &bytes[..end]
}

fn trim_end_ws(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && py_space(bytes[end - 1]) {
        end -= 1;
    }
    &bytes[..end]
}

fn ends_with_ci(bytes: &[u8], suffix: &[u8]) -> bool {
    bytes.len() >= suffix.len() && bytes[bytes.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

/// Match one `SECRET_HEADER_NAME_LIST` name at `i`; return the index just after
/// it. Alternation order mirrors the Python pattern.
fn match_secret_name(bytes: &[u8], i: usize) -> Option<usize> {
    for name in SECRET_HEADER_NAME_LIST {
        let name = name.as_bytes();
        if i + name.len() <= bytes.len() && bytes[i..i + name.len()].eq_ignore_ascii_case(name) {
            return Some(i + name.len());
        }
    }
    None
}

fn is_cookie_name_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Match `(?:Set-)?Cookie:` at `i`; return the index just after the colon.
fn cookie_name_end(bytes: &[u8], i: usize) -> Option<usize> {
    if i + 11 <= bytes.len() && bytes[i..i + 11].eq_ignore_ascii_case(b"set-cookie:") {
        Some(i + 11)
    } else if i + 7 <= bytes.len() && bytes[i..i + 7].eq_ignore_ascii_case(b"cookie:") {
        Some(i + 7)
    } else {
        None
    }
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn line_starts(bytes: &[u8]) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'\n' && i + 1 < bytes.len() {
            starts.push(i + 1);
        }
    }
    starts
}

/// `_MASKED_VALUE_RE.match`: `***` / `«redacted:…»` / `[REDACTED]` at value
/// start, followed by whitespace or end of value.
fn is_masked_value(value: &[u8]) -> bool {
    const AB: &[u8] = b"\xc2\xab"; // «
    const BB: &[u8] = b"\xc2\xbb"; // »
    let ends_ok = |k: usize| k == value.len() || py_space(value[k]);

    if value.starts_with(b"***") && ends_ok(3) {
        return true;
    }
    if value.starts_with(b"[REDACTED]") && ends_ok(10) {
        return true;
    }
    if !value.starts_with(AB) {
        return false;
    }
    let rest = &value[2..];
    let Some(after) = rest.strip_prefix(b"redacted") else {
        return false;
    };
    if let Some(tail) = after.strip_prefix(b"-secret") {
        if let Some(idx) = find_subslice(tail, BB) {
            let after_bb = idx + BB.len();
            if after_bb == tail.len() || py_space(tail[after_bb]) {
                return true;
            }
        }
    } else if after.first() == Some(&b':') {
        let mut k = 1usize;
        while k < after.len() {
            if after[k..].starts_with(BB) || py_space(after[k]) {
                break;
            }
            k += 1;
        }
        if after[k..].starts_with(BB) {
            let after_bb = k + BB.len();
            if after_bb == after.len() || py_space(after[after_bb]) {
                return true;
            }
        }
    }
    false
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len()).find(|&i| &haystack[i..i + needle.len()] == needle)
}

/// The `_redact_header_line_value` continuation guard: skip a header that is
/// the wrapped argument of a `curl -H ... \` line.
fn is_curl_continuation(previous_line: &[u8]) -> bool {
    let trimmed = trim_end_ws(previous_line);
    if trimmed.last() != Some(&b'\\') {
        return false;
    }
    let mut i = 0usize;
    while i < trimmed.len() {
        let boundary = i == 0 || hspace(trimmed[i - 1]);
        if boundary {
            let rest = &trimmed[i..];
            let opt_len = if rest.len() >= 8 && rest[..8].eq_ignore_ascii_case(b"--header") {
                8
            } else if rest.len() >= 2 && rest[..2].eq_ignore_ascii_case(b"-H") {
                2
            } else {
                0
            };
            if opt_len > 0 {
                let after = &rest[opt_len..];
                let ok_sep = after.first() == Some(&b'=')
                    || after.first().copied().map(hspace).unwrap_or(false);
                if ok_sep && trimmed[i..].contains(&b'\\') {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// Apply a leftmost, non-overlapping substitution pass.
fn sub_all<F>(input: &str, mut find: F) -> String
where
    F: FnMut(&[u8], usize) -> Option<(usize, usize, Vec<u8>)>,
{
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut pos = 0usize;
    while pos <= bytes.len() {
        match find(bytes, pos) {
            Some((start, end, replacement)) if start >= pos && end > start => {
                out.extend_from_slice(&bytes[pos..start]);
                out.extend_from_slice(&replacement);
                pos = end;
            }
            _ => break,
        }
    }
    out.extend_from_slice(&bytes[pos..]);
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

// ---- Pass 1 & 6: header lines ---------------------------------------------

/// Shared `_redact_header_line_value` logic. Returns `(value_end, replacement)`.
fn redact_line_value(
    bytes: &[u8],
    line_start: usize,
    value_start: usize,
    value_end: usize,
) -> (usize, Vec<u8>) {
    let mut unchanged = is_masked_value(&bytes[value_start..value_end]);
    if !unchanged && line_start > 0 {
        let before = &bytes[..line_start - 1];
        let prev_start = before
            .iter()
            .rposition(|&b| b == b'\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let previous = &bytes[prev_start..line_start - 1];
        let previous = previous.strip_suffix(b"\r").unwrap_or(previous);
        unchanged = is_curl_continuation(previous);
    }
    let replacement = if unchanged {
        bytes[line_start..value_end].to_vec()
    } else {
        let mut rep = bytes[line_start..value_start].to_vec();
        rep.extend_from_slice(b"***");
        rep
    };
    (value_end, replacement)
}

/// `_SECRET_HEADER_LINE_RE`: a secret header at the start of a line masks the
/// whole rest of that line.
fn find_secret_line(bytes: &[u8], from: usize) -> Option<(usize, usize, Vec<u8>)> {
    for line_start in line_starts(bytes) {
        if line_start < from {
            continue;
        }
        let mut j = line_start;
        while j < bytes.len() && hspace(bytes[j]) {
            j += 1;
        }
        // optional (?:[<>][ \t]+)?
        let after_spaces = j;
        if j < bytes.len() && (bytes[j] == b'<' || bytes[j] == b'>') {
            let mut k = j + 1;
            while k < bytes.len() && hspace(bytes[k]) {
                k += 1;
            }
            if k > j + 1 {
                j = k;
            } else {
                j = after_spaces;
            }
        }
        let Some(name_end) = match_secret_name(bytes, j) else {
            continue;
        };
        j = name_end;
        while j < bytes.len() && hspace(bytes[j]) {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b':' {
            continue;
        }
        j += 1;
        while j < bytes.len() && hspace(bytes[j]) {
            j += 1;
        }
        let value_start = j;
        let mut value_end = j;
        while value_end < bytes.len() && bytes[value_end] != b'\r' && bytes[value_end] != b'\n' {
            value_end += 1;
        }
        if value_end == value_start {
            continue;
        }
        let (end, replacement) = redact_line_value(bytes, line_start, value_start, value_end);
        return Some((line_start, end, replacement));
    }
    None
}

/// `_COOKIE_HEADER_LINE_RE`: a raw `Cookie:` / `Set-Cookie:` header line with a
/// `name=value` payload masks the whole rest of the line.
fn find_cookie_line(bytes: &[u8], from: usize) -> Option<(usize, usize, Vec<u8>)> {
    for line_start in line_starts(bytes) {
        if line_start < from {
            continue;
        }
        let mut j = line_start;
        while j < bytes.len() && hspace(bytes[j]) {
            j += 1;
        }
        let after_spaces = j;
        if j < bytes.len() && (bytes[j] == b'<' || bytes[j] == b'>') {
            let mut k = j + 1;
            while k < bytes.len() && hspace(bytes[k]) {
                k += 1;
            }
            if k > j + 1 {
                j = k;
            } else {
                j = after_spaces;
            }
        }
        let Some(name_end) = cookie_name_end(bytes, j) else {
            continue;
        };
        j = name_end;
        while j < bytes.len() && hspace(bytes[j]) {
            j += 1;
        }
        // group 2 requires at least one cookie-name char followed by '='.
        let value_start = j;
        let mut k = j;
        while k < bytes.len() && is_cookie_name_char(bytes[k]) {
            k += 1;
        }
        if k == value_start || k >= bytes.len() || bytes[k] != b'=' {
            continue;
        }
        let mut value_end = bytes.len();
        let mut scan = k + 1;
        while scan < bytes.len() {
            if bytes[scan] == b'\r' || bytes[scan] == b'\n' {
                value_end = scan;
                break;
            }
            scan += 1;
        }
        let (end, replacement) = redact_line_value(bytes, line_start, value_start, value_end);
        return Some((line_start, end, replacement));
    }
    None
}

// ---- Pass 2/3 & 7/8: curl -H quoted forms ---------------------------------

/// Consume the `-H` / `--header` separator run. Returns `(end, is_double_dash)`.
fn curl_separator(bytes: &[u8], mut j: usize) -> Option<(usize, bool)> {
    let double_dash = if j + 8 <= bytes.len() && bytes[j..j + 8].eq_ignore_ascii_case(b"--header") {
        j += 8;
        true
    } else if j + 2 <= bytes.len() && bytes[j..j + 2].eq_ignore_ascii_case(b"-H") {
        j += 2;
        false
    } else {
        return None;
    };
    if j < bytes.len() && bytes[j] == b'=' {
        return Some((j + 1, double_dash));
    }
    let start = j;
    while j < bytes.len() {
        if hspace(bytes[j]) {
            j += 1;
        } else if bytes[j] == b'\\' {
            let mut k = j + 1;
            if k < bytes.len() && bytes[k] == b'\r' {
                k += 1;
            }
            if k < bytes.len() && bytes[k] == b'\n' {
                j = k;
            } else {
                break;
            }
        } else {
            break;
        }
    }
    if double_dash && j == start {
        None
    } else {
        Some((j, double_dash))
    }
}

/// Scan a quoted header value. Returns the index just after the value (which
/// equals the index of the closing quote).
fn scan_quoted_value(bytes: &[u8], start: usize, quote: u8, cookie: bool) -> usize {
    let mut k = start;
    if cookie {
        let name_start = k;
        while k < bytes.len() && is_cookie_name_char(bytes[k]) {
            k += 1;
        }
        if k == name_start || k >= bytes.len() || bytes[k] != b'=' {
            return start;
        }
        k += 1;
    }
    loop {
        if k >= bytes.len() || bytes[k] == quote {
            break;
        }
        if quote == b'"' {
            if bytes[k] == b'\\' {
                if k + 1 < bytes.len() && bytes[k + 1] != b'\r' && bytes[k + 1] != b'\n' {
                    k += 2;
                } else {
                    let mut after = k + 1;
                    if after < bytes.len() && bytes[after] == b'\r' {
                        after += 1;
                    }
                    if after < bytes.len() && bytes[after] == b'\n' {
                        k = after + 1;
                    } else {
                        break;
                    }
                }
            } else if bytes[k] == b'\r' || bytes[k] == b'\n' {
                break;
            } else {
                k += 1;
            }
        } else if bytes[k] == b'\r' || bytes[k] == b'\n' {
            break;
        } else {
            k += 1;
        }
    }
    k
}

/// `_SECRET_HEADER_{DOUBLE,SINGLE}_QUOTED_RE` and the Cookie equivalents.
fn find_quoted(
    bytes: &[u8],
    from: usize,
    quote: u8,
    cookie: bool,
) -> Option<(usize, usize, Vec<u8>)> {
    let mut p = from;
    while p < bytes.len() {
        if p != 0 && !hspace(bytes[p]) {
            p += 1;
            continue;
        }
        let start = p;
        let j = if p == 0 { 0 } else { p + 1 };
        let Some((after_sep, _)) = curl_separator(bytes, j) else {
            p += 1;
            continue;
        };
        if after_sep >= bytes.len() || bytes[after_sep] != quote {
            p += 1;
            continue;
        }
        let quote_open = after_sep;
        let name_start = quote_open + 1;
        let Some(name_end) = (if cookie {
            cookie_name_end(bytes, name_start)
        } else {
            match_secret_name(bytes, name_start)
        }) else {
            p += 1;
            continue;
        };
        let mut j = name_end;
        if j >= bytes.len() || bytes[j] != b':' {
            p += 1;
            continue;
        }
        j += 1;
        let mut ws_end = j;
        while ws_end < bytes.len() && hspace(bytes[ws_end]) {
            ws_end += 1;
        }
        // Backtrack `[ \t]*` so the value can start at the furthest position
        // that still lets the closing quote match.
        let mut found = None;
        for value_start in (j..=ws_end).rev() {
            let value_end = scan_quoted_value(bytes, value_start, quote, cookie);
            if value_end > value_start && value_end < bytes.len() && bytes[value_end] == quote {
                found = Some((value_start, value_end));
                break;
            }
        }
        let Some((value_start, value_end)) = found else {
            p += 1;
            continue;
        };
        let mut rep = Vec::new();
        rep.extend_from_slice(&bytes[start..quote_open + 1]); // group 1 (opening quote)
        rep.extend_from_slice(&bytes[name_start..value_start]); // group 2 (name + colon + ws)
        rep.extend_from_slice(b"***");
        rep.push(quote); // group 4 (closing quote)
        return Some((start, value_end + 1, rep));
    }
    None
}

// ---- Pass 4 & 9: curl -H unquoted forms -----------------------------------

fn is_unquoted_value_byte(b: u8) -> bool {
    !matches!(
        b,
        b' ' | b'\t'
            | b'\r'
            | b'\n'
            | b';'
            | b'&'
            | b'|'
            | b'<'
            | b'>'
            | b'('
            | b')'
            | b'$'
            | b'`'
            | b'\\'
    )
}

fn scan_unquoted_value(bytes: &[u8], start: usize, cookie: bool) -> usize {
    let mut k = start;
    if cookie {
        let name_start = k;
        while k < bytes.len() && is_cookie_name_char(bytes[k]) {
            k += 1;
        }
        if k == name_start || k >= bytes.len() || bytes[k] != b'=' {
            return start;
        }
        k += 1;
    }
    while k < bytes.len() {
        if bytes[k] == b'\\' {
            if k + 1 < bytes.len() && bytes[k + 1] != b'\r' && bytes[k + 1] != b'\n' {
                k += 2;
            } else {
                break;
            }
        } else if is_unquoted_value_byte(bytes[k]) {
            k += 1;
        } else {
            break;
        }
    }
    // A cookie value after `=` may be empty; the `name=` prefix still matched.
    k
}

fn find_unquoted_curl(bytes: &[u8], from: usize, cookie: bool) -> Option<(usize, usize, Vec<u8>)> {
    let mut p = from;
    while p < bytes.len() {
        if p != 0 && !hspace(bytes[p]) {
            p += 1;
            continue;
        }
        let start = p;
        let j = if p == 0 { 0 } else { p + 1 };
        let Some((after_sep, _)) = curl_separator(bytes, j) else {
            p += 1;
            continue;
        };
        let Some(name_end) = (if cookie {
            cookie_name_end(bytes, after_sep)
        } else {
            match_secret_name(bytes, after_sep)
        }) else {
            p += 1;
            continue;
        };
        let j = name_end;
        if j >= bytes.len() || bytes[j] != b':' {
            p += 1;
            continue;
        }
        let mut g1_end = j + 1;
        if cookie {
            while g1_end < bytes.len() && hspace(bytes[g1_end]) {
                g1_end += 1;
            }
        }
        let value_end = scan_unquoted_value(bytes, g1_end, cookie);
        if value_end <= g1_end {
            p += 1;
            continue;
        }
        let mut rep = Vec::new();
        rep.extend_from_slice(&bytes[start..g1_end]); // group 1 (through colon)
        rep.extend_from_slice(b"***");
        return Some((start, value_end, rep));
    }
    None
}

// ---- Pass 5: mid-line secret header ---------------------------------------

fn is_inline_separator(b: u8) -> bool {
    py_space(b) || matches!(b, b';' | b'&' | b'|' | b'<' | b'>' | b'(' | b')')
}

fn scan_inline_value(bytes: &[u8], start: usize) -> usize {
    let mut k = start;
    // optional leading [<(&;|]+ with a negative lookahead after the run
    if k < bytes.len() && matches!(bytes[k], b'<' | b'(' | b'&' | b';' | b'|') {
        while k < bytes.len() && matches!(bytes[k], b'<' | b'(' | b'&' | b';' | b'|') {
            k += 1;
        }
        if k >= bytes.len() || is_inline_separator(bytes[k]) {
            return start; // lookahead failed; the main class cannot start here either
        }
    }
    let mut matched = false;
    while k < bytes.len() {
        let b = bytes[k];
        if matches!(b, b';' | b'&' | b'|') {
            if k + 1 >= bytes.len() || is_inline_separator(bytes[k + 1]) {
                break;
            }
            k += 1;
            matched = true;
        } else if py_space(b)
            || matches!(b, b'"' | b'\'' | b'<' | b'>' | b'`' | b'(' | b')' | b'\\')
        {
            break;
        } else {
            k += 1;
            matched = true;
        }
    }
    if matched { k } else { start }
}

fn ends_with_curl_flag(before: &[u8]) -> bool {
    let mut b = before;
    if b.last() == Some(&b'"') || b.last() == Some(&b'\'') {
        b = &b[..b.len() - 1];
    }
    let trimmed = trim_end_hspace(b);
    if ends_with_ci(trimmed, b"-H") || ends_with_ci(trimmed, b"--header") {
        return true;
    }
    if let Some(without_eq) = b.strip_suffix(b"=") {
        let trimmed = trim_end_hspace(without_eq);
        if ends_with_ci(trimmed, b"-H") || ends_with_ci(trimmed, b"--header") {
            return true;
        }
    }
    false
}

fn find_inline(bytes: &[u8], from: usize) -> Option<(usize, usize, Vec<u8>)> {
    let mut p = from;
    while p < bytes.len() {
        let Some(name_end) = match_secret_name(bytes, p) else {
            p += 1;
            continue;
        };
        let mut j = name_end;
        while j < bytes.len() && hspace(bytes[j]) {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b':' {
            p += 1;
            continue;
        }
        j += 1;
        let mut ws_end = j;
        while ws_end < bytes.len() && hspace(bytes[ws_end]) {
            ws_end += 1;
        }
        let mut found = None;
        for value_start in (j..=ws_end).rev() {
            let value_end = scan_inline_value(bytes, value_start);
            if value_end > value_start {
                found = Some((value_start, value_end));
                break;
            }
        }
        let Some((value_start, value_end)) = found else {
            p += 1;
            continue;
        };
        let before_start = p.saturating_sub(32);
        let unchanged = ends_with_curl_flag(&bytes[before_start..p]);
        let replacement = if unchanged {
            bytes[p..value_end].to_vec()
        } else {
            let mut rep = bytes[p..value_start].to_vec();
            rep.extend_from_slice(b"***");
            rep
        };
        return Some((p, value_end, replacement));
    }
    None
}

// ---- Pass 10: mid-line Cookie header --------------------------------------

fn scan_cookie_pair(bytes: &[u8], start: usize) -> usize {
    let mut k = start;
    let name_start = k;
    while k < bytes.len() && is_cookie_name_char(bytes[k]) {
        k += 1;
    }
    if k == name_start || k >= bytes.len() || bytes[k] != b'=' {
        return start;
    }
    k += 1;
    if k < bytes.len() && bytes[k] == b'"' {
        if let Some(close) = bytes[k + 1..]
            .iter()
            .position(|&b| b == b'"' || b == b'\r' || b == b'\n')
        {
            if bytes[k + 1 + close] == b'"' {
                return k + 1 + close + 1;
            }
        }
        return start;
    }
    while k < bytes.len() {
        let b = bytes[k];
        if b == b'\'' {
            // an apostrophe is a cookie octet only if not closing a shell word
            if k + 1 >= bytes.len()
                || is_inline_separator(bytes[k + 1])
                || matches!(bytes[k + 1], b'\'' | b'"' | b'`')
            {
                break;
            }
            k += 1;
            continue;
        }
        if py_space(b) || matches!(b, b';' | b'\\' | b'"' | b'`') {
            break;
        }
        k += 1;
    }
    k
}

fn find_cookie_inline(bytes: &[u8], from: usize) -> Option<(usize, usize, Vec<u8>)> {
    let mut p = from;
    while p < bytes.len() {
        if p > 0 && is_word_byte(bytes[p - 1]) {
            p += 1;
            continue;
        }
        let Some(name_end) = cookie_name_end(bytes, p) else {
            p += 1;
            continue;
        };
        let is_set = p + 11 <= name_end;
        let mut j = name_end;
        while j < bytes.len() && hspace(bytes[j]) {
            j += 1;
        }
        let g1_end = j;
        if j < bytes.len() && bytes[j] == b'"' {
            p += 1;
            continue;
        }
        // (?:PAIR)(?:;[ \t]*PAIR)*
        let mut value_end = scan_cookie_pair(bytes, j);
        if value_end > j {
            loop {
                let mut sep = value_end;
                if sep < bytes.len() && bytes[sep] == b';' {
                    sep += 1;
                    while sep < bytes.len() && hspace(bytes[sep]) {
                        sep += 1;
                    }
                    let next = scan_cookie_pair(bytes, sep);
                    if next > sep {
                        value_end = next;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
        } else if is_set {
            // bare Set-Cookie token of 16+ chars
            let mut k = j;
            while k < bytes.len()
                && !py_space(bytes[k])
                && !matches!(
                    bytes[k],
                    b'\\'
                        | b'"'
                        | b'\''
                        | b';'
                        | b'&'
                        | b'|'
                        | b'<'
                        | b'>'
                        | b'('
                        | b')'
                        | b'$'
                        | b'`'
                        | b'*'
                        | b'='
                )
            {
                k += 1;
            }
            if k - j >= 16 && (k == bytes.len() || py_space(bytes[k]) || bytes[k] == b';') {
                value_end = k;
            }
        }
        if value_end <= g1_end {
            p += 1;
            continue;
        }
        let mut rep = bytes[p..g1_end].to_vec();
        rep.extend_from_slice(b"***");
        return Some((p, value_end, rep));
    }
    None
}

/// `agent.redact_headers::redact_header_credentials` — the full masking pass
/// sequence over raw, curl and inline header forms. JSON forms are handled by
/// `agent/redact.py`'s assignment passes and are deliberately not applied here.
pub fn redact_header_credentials(text: &str) -> String {
    let text = sub_all(text, find_secret_line);
    let text = sub_all(&text, |bytes, from| find_quoted(bytes, from, b'"', false));
    let text = sub_all(&text, |bytes, from| find_quoted(bytes, from, b'\'', false));
    let text = sub_all(&text, |bytes, from| find_unquoted_curl(bytes, from, false));
    let text = sub_all(&text, find_inline);
    let text = sub_all(&text, find_cookie_line);
    let text = sub_all(&text, |bytes, from| find_quoted(bytes, from, b'"', true));
    let text = sub_all(&text, |bytes, from| find_quoted(bytes, from, b'\'', true));
    let text = sub_all(&text, |bytes, from| find_unquoted_curl(bytes, from, true));
    sub_all(&text, find_cookie_inline)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn construction_helpers_match_python_shapes() {
        assert_eq!(
            normalize_extra_headers(&json!({"A": "b", "N": null})),
            json!({"A": "b"})
        );
        assert_eq!(normalize_extra_headers(&json!("not a dict")), json!({}));
        assert_eq!(
            merge_extra_headers(&json!({"A": "old", "keep": 1}), &json!({"A": "new"})),
            json!({"A": "new", "keep": "1"})
        );
        assert_eq!(
            set_extra_header(&json!({"A": "old"}), "A", "new"),
            json!({"A": "new"})
        );
        assert_eq!(beta_header(&[]), json!({}));
        assert_eq!(
            beta_header(&["a".into(), "b".into()]),
            json!({"anthropic-beta": "a,b"})
        );
        let attribution = attribution_headers("1.2.3");
        assert_eq!(
            attribution.get("User-Agent"),
            Some(&json!("HermesAgent/1.2.3"))
        );
        assert_eq!(
            bearer_auth_headers(Some("OPAQUE")),
            json!({"Authorization": "Bearer OPAQUE"})
        );
        assert_eq!(bearer_auth_headers(None), json!({}));
    }

    #[test]
    fn redaction_masks_raw_curl_and_inline_forms() {
        assert_eq!(
            redact_header_credentials("x-api-key: sk-SECRET"),
            "x-api-key: ***"
        );
        assert_eq!(
            redact_header_credentials("prefix x-api-key: sk-SECRET suffix"),
            "prefix x-api-key: *** suffix"
        );
        assert_eq!(
            redact_header_credentials("curl -H \"x-api-key: sk-SECRET\" https://x"),
            "curl -H \"x-api-key: ***\" https://x"
        );
        assert_eq!(
            redact_header_credentials("Cookie: sid=SESSION"),
            "Cookie: ***"
        );
        assert!(is_secret_header_name("X-API-KEY"));
        assert!(!is_secret_header_name("x-custom-key"));
    }
}
