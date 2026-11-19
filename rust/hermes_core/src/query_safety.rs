//! Pure Rust port of the FTS5 / LIKE query-safety helpers in
//! `persistence/sqlite/conversation/_store/search.py` and
//! `persistence/sqlite/conversation/_store/sql_common.py`.
//!
//! These functions are CPU-bound string transforms with NO database access and
//! NO dependency on `StoreHolder`, so they are ideal for an incremental port.
//! Byte-for-byte parity is required: they decide how user input is sanitized
//! before it reaches SQL, so a drift would be a correctness/security bug.

use std::sync::LazyLock;

use regex::Regex;

/// Port of `MAX_FTS5_QUERY_CHARS` (caps adversarial input before regex work).
pub const MAX_FTS5_QUERY_CHARS: usize = 2_048;

/// Port of `_FTS5_SPECIAL_CHARS`.
pub const FTS5_SPECIAL_CHARS: &str = r#"+{}():"^@/#&|~[]<>,;!?$=\'"#;

static RE_QUOTED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""[^"]*""#).expect("quoted phrase regex is valid"));

static RE_SPECIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("[{}]", regex::escape(FTS5_SPECIAL_CHARS)))
        .expect("FTS5 special-char regex is valid")
});

static RE_STARS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\*+").expect("star regex"));
static RE_LEADING_STAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|\s)\*").expect("leading star regex"));
static RE_LEADING_OP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(AND|OR|NOT)\b\s*").expect("leading op regex"));
static RE_TRAILING_OP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s+(AND|OR|NOT)\s*$").expect("trailing op regex"));
static RE_DOTTED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(\w+(?:[._-]\w+)+)\b").expect("dotted term regex"));

/// `_LIKE_TOKEN_RE = re.compile(r'"[^"]+"|\S+')`
static RE_LIKE_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""[^"]+"|\S+"#).expect("LIKE token regex"));

/// `_CJK_RANGES` from `search.py`.
const CJK_RANGES: [(u32, u32); 7] = [
    (0x4E00, 0x9FFF),
    (0x3400, 0x4DBF),
    (0x20000, 0x2A6DF),
    (0x3000, 0x303F),
    (0x3040, 0x309F),
    (0x30A0, 0x30FF),
    (0xAC00, 0xD7AF),
];

/// Port of `_is_cjk`.
pub fn is_cjk(cp: u32) -> bool {
    CJK_RANGES.iter().any(|&(lo, hi)| lo <= cp && cp <= hi)
}

/// Port of `_contains_cjk`.
pub fn contains_cjk(text: &str) -> bool {
    text.chars().any(|ch| is_cjk(ch as u32))
}

/// Port of `_count_cjk`.
pub fn count_cjk(text: &str) -> usize {
    text.chars().filter(|ch| is_cjk(*ch as u32)).count()
}

fn is_operator(token: &str) -> bool {
    matches!(token.to_ascii_uppercase().as_str(), "AND" | "OR" | "NOT")
}

/// Port of `_non_operator_tokens`.
pub fn non_operator_tokens(raw_query: &str) -> Vec<String> {
    raw_query
        .split_whitespace()
        .filter(|t| !is_operator(t))
        .map(str::to_string)
        .collect()
}

/// Port of `_quote_fts_tokens`.
pub fn quote_fts_tokens(raw_query: &str) -> String {
    raw_query
        .split_whitespace()
        .map(|tok| {
            if is_operator(tok) {
                tok.to_string()
            } else {
                format!("\"{}\"", tok.replace('"', "\"\""))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Port of `escape_like` from `sql_common.py`. Order is significant.
pub fn escape_like(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// Port of `_like_params`.
pub fn like_params(term: &str) -> Vec<String> {
    vec![format!("%{}%", escape_like(term)); 3]
}

/// Port of `_strip_cjk_wildcards`.
pub fn strip_cjk_wildcards(raw_query: &str) -> String {
    if !raw_query.contains('*') {
        return raw_query.to_string();
    }
    let stripped: Vec<String> = raw_query
        .split_whitespace()
        .map(|token| {
            if is_operator(token) {
                token.to_string()
            } else {
                let r = token.trim_end_matches('*');
                if r.is_empty() {
                    token.to_string()
                } else {
                    r.to_string()
                }
            }
        })
        .collect();
    let joined = stripped.join(" ");
    if joined.is_empty() {
        raw_query.to_string()
    } else {
        joined
    }
}

/// Port of `_sanitize_fts5_query` — the most safety-critical transform.
pub fn sanitize_fts5_query(query: &str) -> String {
    let truncated: String = query.chars().take(MAX_FTS5_QUERY_CHARS).collect();

    // 1. Protect balanced quoted phrases with numbered placeholders.
    let mut quoted_parts: Vec<String> = Vec::new();
    let mut sanitized = String::new();
    let mut last = 0;
    for m in RE_QUOTED.find_iter(&truncated) {
        sanitized.push_str(&truncated[last..m.start()]);
        quoted_parts.push(m.as_str().to_string());
        sanitized.push_str(&format!("\x00Q{}\x00", quoted_parts.len() - 1));
        last = m.end();
    }
    sanitized.push_str(&truncated[last..]);
    sanitized = sanitized.replace('"', " ");

    // 2. Strip FTS5-special characters; keep % only for CJK text.
    sanitized = RE_SPECIAL.replace_all(&sanitized, " ").into_owned();
    if sanitized.contains('%') && !contains_cjk(&sanitized) {
        sanitized = sanitized.replace('%', " ");
    }

    // 3. Collapse repeated stars and drop leading stars.
    sanitized = RE_STARS.replace_all(&sanitized, "*").into_owned();
    sanitized = RE_LEADING_STAR.replace_all(&sanitized, "$1").into_owned();

    // 4. Drop dangling boolean operators at start/end.
    sanitized = sanitized.trim().to_string();
    sanitized = RE_LEADING_OP.replace_all(&sanitized, "").into_owned();
    sanitized = sanitized.trim().to_string();
    sanitized = RE_TRAILING_OP.replace_all(&sanitized, "").into_owned();

    // 5. Quote dotted/hyphenated/underscored terms in ONE pass.
    sanitized = RE_DOTTED.replace_all(&sanitized, "\"$1\"").into_owned();

    // 6. Restore preserved quoted phrases.
    for (i, quoted) in quoted_parts.iter().enumerate() {
        sanitized = sanitized.replace(&format!("\x00Q{i}\x00"), quoted);
    }

    sanitized.trim().to_string()
}

/// Port of `_or_relaxed_query`.
pub fn or_relaxed_query(query: &str) -> Option<String> {
    let mut units: Vec<String> = Vec::new();
    for m in RE_LIKE_TOKEN.find_iter(query) {
        let token = m.as_str();
        let upper = token.to_uppercase();
        if upper == "OR" || upper == "NOT" {
            return None;
        }
        if upper != "AND" {
            units.push(token.to_string());
        }
    }
    if units.len() >= 2 {
        Some(units.join(" OR "))
    } else {
        None
    }
}

/// Port of `_trigram_eligible_tokens`.
pub fn trigram_eligible_tokens(query: &str) -> bool {
    let trimmed = query.trim_matches('"').trim();
    let tokens = non_operator_tokens(trimmed);
    !tokens.is_empty() && tokens.iter().all(|t| t.chars().count() >= 3)
}

/// Port of `_has_short_cjk_token`.
pub fn has_short_cjk_token(raw_query: &str) -> bool {
    non_operator_tokens(raw_query)
        .iter()
        .filter(|t| contains_cjk(t))
        .any(|t| count_cjk(t) < 3)
}

/// The SQL fragment each LIKE predicate uses (must match Python exactly).
const LIKE_COALESCED_COLUMN_SQL: &str = r#"(COALESCE(m.content, '') LIKE ? ESCAPE '\' OR COALESCE(m.tool_name, '') LIKE ? ESCAPE '\' OR COALESCE(m.tool_calls, '') LIKE ? ESCAPE '\')"#;

/// Result of compiling an FTS boolean query into LIKE predicates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LikeQuery {
    pub where_sql: String,
    pub params: Vec<String>,
    pub snippet_term: Option<String>,
}

/// Port of `_compile_like_boolean_query`.
pub fn compile_like_boolean_query(query: &str) -> LikeQuery {
    let mut groups: Vec<Vec<(String, bool)>> = vec![Vec::new()];
    let mut negate_next = false;

    for m in RE_LIKE_TOKEN.find_iter(query) {
        let raw_token = m.as_str();
        let operator = raw_token.to_ascii_uppercase();
        match operator.as_str() {
            "OR" => {
                if !groups.last().expect("groups is never empty").is_empty() {
                    groups.push(Vec::new());
                }
                negate_next = false;
                continue;
            }
            "AND" | "NEAR" => continue,
            "NOT" => {
                negate_next = true;
                continue;
            }
            _ => {}
        }
        let term = raw_token.trim_matches('"').trim_matches('*').trim();
        if !term.is_empty() {
            groups
                .last_mut()
                .expect("groups is never empty")
                .push((term.to_string(), negate_next));
            negate_next = false;
        }
    }

    let mut compiled: Vec<String> = Vec::new();
    let mut params: Vec<String> = Vec::new();
    let mut snippet_term: Option<String> = None;

    for group in &groups {
        if group.is_empty() || !group.iter().any(|(_, negated)| !negated) {
            continue;
        }
        let mut clauses: Vec<String> = Vec::new();
        for (term, negated) in group {
            if *negated {
                clauses.push(format!("NOT {LIKE_COALESCED_COLUMN_SQL}"));
            } else {
                clauses.push(LIKE_COALESCED_COLUMN_SQL.to_string());
            }
            params.extend(like_params(term));
            if snippet_term.is_none() && !*negated {
                snippet_term = Some(term.to_string());
            }
        }
        compiled.push(format!("({})", clauses.join(" AND ")));
    }

    LikeQuery {
        where_sql: compiled.join(" OR "),
        params,
        snippet_term,
    }
}

/// Canonical result fields, matching `_SEARCH_MESSAGE_RESULT_FIELDS`.
pub const SEARCH_MESSAGE_RESULT_FIELDS: [&str; 10] = [
    "id",
    "session_id",
    "role",
    "snippet",
    "timestamp",
    "tool_name",
    "source",
    "model",
    "session_started",
    "context",
];

/// Port of `_search_message_fields`: validate and canonically order a projection.
pub fn search_message_fields(fields: &[String]) -> Result<Vec<String>, String> {
    let mut requested: std::collections::BTreeSet<&str> =
        fields.iter().map(String::as_str).collect();
    let mut unknown: Vec<&str> = requested
        .iter()
        .copied()
        .filter(|f| !SEARCH_MESSAGE_RESULT_FIELDS.contains(f))
        .collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        return Err(format!(
            "unknown search result field(s): {}",
            unknown.join(", ")
        ));
    }
    requested.retain(|f| SEARCH_MESSAGE_RESULT_FIELDS.contains(f));
    Ok(SEARCH_MESSAGE_RESULT_FIELDS
        .iter()
        .filter(|f| requested.contains(**f))
        .map(|f| (*f).to_string())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_ranges() {
        assert!(is_cjk(0x4E00));
        assert!(is_cjk(0x30A0));
        assert!(!is_cjk(b'a' as u32));
        assert!(contains_cjk("hello 世界"));
        assert_eq!(count_cjk("abc世def界"), 2);
    }

    #[test]
    fn sanitize_preserves_phrases_and_quotes_dotted_terms() {
        assert_eq!(
            sanitize_fts5_query(r#""docker networking" tls"#),
            r#""docker networking" tls"#
        );
        assert_eq!(sanitize_fts5_query("P2.2"), "\"P2.2\"");
        assert_eq!(sanitize_fts5_query("chat-send"), "\"chat-send\"");
    }

    #[test]
    fn sanitize_caps_input_length() {
        let long = "a".repeat(MAX_FTS5_QUERY_CHARS + 100);
        assert_eq!(sanitize_fts5_query(&long).len(), MAX_FTS5_QUERY_CHARS);
    }

    #[test]
    fn like_escape_order() {
        assert_eq!(escape_like(r"a\b_c%d"), r"a\\b\_c\%d");
        assert_eq!(like_params("x"), vec!["%x%", "%x%", "%x%"]);
    }

    #[test]
    fn boolean_query_structure() {
        let q = compile_like_boolean_query("foo OR bar NOT baz");
        assert!(q.where_sql.contains(" OR "));
        assert!(q.where_sql.contains("NOT "));
        assert_eq!(q.params.len(), 9);
        assert_eq!(q.snippet_term.as_deref(), Some("foo"));
    }
}
