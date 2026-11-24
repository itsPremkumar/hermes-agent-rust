//! Pure provider API-error summary helpers (F4-Loop).
//!
//! Port of the three module-level pure functions in `agent/api_error_summary.py`:
//!
//! * [`is_provider_stream_parse_error`] — the real `is_provider_stream_parse_error`
//!   (`agent/api_error_summary.py:37-40`) over the real `PROVIDER_STREAM_PARSE_MARKERS` table
//!   (`:18-34`).
//! * [`is_xai_entitlement_text`] — the real `_is_xai_entitlement_text` (`:63-69`).
//! * [`http_prefix`] — the real `_http_prefix` (`:72-74`).
//!
//! Every read is injected as a literal fact on [`ErrorSummaryFacts`] — no exception object,
//! clock, environment, filesystem, network, LLM or real secret is touched. The real Python
//! `isinstance` checks become the injected [`ErrorSummaryKind`], and `str(error).lower()` is
//! injected as `error_text_lower` (lowercasing happens at the injection site, exactly as the
//! `api_error_recovery` module injects its `error_text_lower`).
//!
//! [`ErrorSummaryVerdict`] is a Rust-only grouping of the three helpers' outputs over one fact
//! bundle, returned by [`error_summary_verdict`]. It mirrors the sibling `RecoveryOutcome`:
//! a deterministic decision core, not a named Python type.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! Only the three module-level `def`s are ported. The `ApiErrorSummaryMixin` methods are not:
//! * `_summarize_api_error` — walks `__cause__`/`__context__`, regexes Cloudflare HTML,
//!   calls `redact_sensitive_text`, `json.loads` and the timeout-summary helper, and branches on
//!   live SDK attributes (`body`, `response`). That orchestration is side-effectful/agent-bound.
//! * `_is_entitlement_failure` — needs the real `error_context` dict haystack and the xAI
//!   `[WKE=unauthenticated:...]` credential-refresh disambiguation; only its leaf text predicate
//!   (`_is_xai_entitlement_text`) is ported here.
//! * `_decorate_xai_entitlement_error`, `_coerce_api_error_detail`, `_mask_api_key_for_logs`,
//!   `_clean_error_message` — copy/redaction helpers on the same mixin, not in the three-def scope.
//!
//! Consequently this module does not reproduce the full user-facing summary string; it decides
//! the three facts the recorded Python helpers decide. Their raw inputs stay in Python.

use serde_json::Value;

/// The real jiter/SSE `ValueError` markers (`agent/api_error_summary.py:18-34`), verbatim and in
/// source order. `is_provider_stream_parse_error` scans `str(error).lower()` for any of these.
pub const PROVIDER_STREAM_PARSE_MARKERS: [&str; 15] = [
    "expected ident at line",
    "expected value at line",
    "eof while parsing a value at line",
    "eof while parsing a string at line",
    "eof while parsing a list at line",
    "eof while parsing an object at line",
    "key must be a string at line",
    "trailing characters at line",
    "trailing comma at line",
    "expected `,` or `}` at line",
    "expected `,` or `]` at line",
    "expected `:` at line",
    "invalid escape at line",
    "invalid number at line",
    "found while parsing a string at line",
];

/// Stand-in for the `isinstance` result at `api_error_summary.py:39-40`.
///
/// `Value` is a plain `ValueError`; `UnicodeEncode` and `JsonDecode` are the `ValueError`
/// subclasses explicitly ruled out on `:40` (both are `ValueError`s but excluded); `Type` and
/// `Ssl` fail `isinstance(error, ValueError)`; `Other` is anything outside the modeled families.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorSummaryKind {
    Value,
    UnicodeEncode,
    JsonDecode,
    Type,
    Ssl,
    Other,
}

impl ErrorSummaryKind {
    fn from_fixture_str(value: &str) -> Self {
        match value {
            "value" => Self::Value,
            "unicode" => Self::UnicodeEncode,
            "json" => Self::JsonDecode,
            "type" => Self::Type,
            "ssl" => Self::Ssl,
            _ => Self::Other,
        }
    }

    /// `isinstance(error, ValueError)` (`:39`) — includes the two subclasses ruled out next.
    fn is_value_error_family(self) -> bool {
        matches!(self, Self::Value | Self::UnicodeEncode | Self::JsonDecode)
    }

    /// `isinstance(error, (UnicodeEncodeError, json.JSONDecodeError))` (`:40`).
    fn is_excluded_decode_error(self) -> bool {
        matches!(self, Self::UnicodeEncode | Self::JsonDecode)
    }
}

/// The injected reads of the three pure helpers.
#[derive(Debug, Clone, PartialEq)]
pub struct ErrorSummaryFacts {
    /// `isinstance` family of the real error (see [`ErrorSummaryKind`]).
    pub error_kind: ErrorSummaryKind,
    /// `str(error).lower()` — lowercasing happens at the injection site (`:40`, `:66`).
    pub error_text_lower: String,
    /// `getattr(error, "status_code", None)` (`:73`). Absent → `None`, matching Python's default.
    pub status_code: Option<i64>,
}

impl ErrorSummaryFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        Some(Self {
            error_kind: ErrorSummaryKind::from_fixture_str(&str_field("error_kind")),
            error_text_lower: str_field("error_text_lower"),
            status_code: value.get("status_code").and_then(Value::as_i64),
        })
    }
}

/// Rust grouping of the three real helpers' outputs over one injected fact bundle.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ErrorSummaryVerdict {
    pub is_provider_stream_parse_error: bool,
    pub is_xai_entitlement_text: bool,
    pub http_prefix: String,
}

/// `is_provider_stream_parse_error` (`agent/api_error_summary.py:37-40`), faithful to the
/// conjunct order: ValueError family → not an excluded decode subclass → any marker in the
/// injected lowercase text.
pub fn is_provider_stream_parse_error(facts: &ErrorSummaryFacts) -> bool {
    if !facts.error_kind.is_value_error_family() || facts.error_kind.is_excluded_decode_error() {
        return false;
    }
    PROVIDER_STREAM_PARSE_MARKERS
        .iter()
        .any(|marker| facts.error_text_lower.contains(*marker))
}

/// `_is_xai_entitlement_text` (`agent/api_error_summary.py:63-69`). `lower` must already be
/// lowercased, exactly as the Python callers pass `detail.lower()` / a lowercase haystack.
pub fn is_xai_entitlement_text(lower: &str) -> bool {
    lower.contains("do not have an active grok subscription")
        || (lower.contains("out of available resources") && lower.contains("grok"))
        || (lower.contains("does not have permission") && lower.contains("grok"))
}

/// `_http_prefix` (`agent/api_error_summary.py:72-74`): `f"HTTP {status_code}: "` when the
/// injected status code is truthy, else `""`. Python's `if status_code` makes `0` and `None`
/// falsy and any other integer (including negatives) truthy.
pub fn http_prefix(status_code: Option<i64>) -> String {
    match status_code {
        Some(code) if code != 0 => format!("HTTP {}: ", code),
        _ => String::new(),
    }
}

/// Decision core: all three real helper outputs over one injected fact bundle.
pub fn error_summary_verdict(facts: &ErrorSummaryFacts) -> ErrorSummaryVerdict {
    ErrorSummaryVerdict {
        is_provider_stream_parse_error: is_provider_stream_parse_error(facts),
        is_xai_entitlement_text: is_xai_entitlement_text(&facts.error_text_lower),
        http_prefix: http_prefix(facts.status_code),
    }
}
