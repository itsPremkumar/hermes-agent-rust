//! Pure "is this endpoint the llama-server Hermes manages?" decisions (F4).
//!
//! Side-effect-free port of the decision layer in
//! `agent/auxiliary_managed_local.py`. The source has exactly two defs:
//!
//! * `_managed_local_netloc` (`:14-31`) — a TTL-cached read of the supervisor
//!   state file's `base_url` netloc.
//! * `_is_managed_local_endpoint` (`:34-44`) — comparing an endpoint's netloc
//!   to that managed netloc.
//!
//! Every impure seam is injected through [`ManagedLocalFacts`]: the state
//! file's raw text, the monotonic clock, and the `(timestamp, netloc)` cache.
//! There is no filesystem read, clock, environment, network, subprocess, LLM
//! or credential lookup here. This is therefore an honest **PARTIAL** port:
//! the *decisions* are faithful, while the supervisor state-file provider,
//! the cache lifecycle and the 15-second TTL read schedule remain Python-side.
//!
//! URL handling mirrors CPython 3.12 `urllib.parse.urlsplit` for the single
//! field these helpers read (`netloc`): leading WHATWG C0-control/space strip,
//! removal of `\t`/`\r`/`\n`, ASCII scheme detection, `//`-authority extraction
//! up to `/`, `?` or `#`, unbalanced-bracket `ValueError`, then `.lower()`.
//! The NFKC `_checknetloc` and full `ipaddress` bracket validation are NOT
//! reproduced (they only reject exotic non-ASCII/IP-literal inputs); such
//! inputs are kept out of the recorded fixtures and the gap is documented.
//!
//! Fixture parity lives in `tests/aux_managed_local_parity.rs`.

use serde::Serialize;
use serde_json::Value;

/// `_MANAGED_LOCAL_STATE_TTL_S` (`:10`): a cached netloc is reused while
/// `now - cache_ts < 15.0`.
pub const MANAGED_LOCAL_STATE_TTL_S: f64 = 15.0;

/// Every external fact the two helpers read. Nothing is derived from process
/// state; the state-file text is injected as `state_text` (`None` models the
/// `OSError` branch when no state file exists / cannot be read).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ManagedLocalFacts {
    /// Endpoint under test — Python's `base_url` argument to
    /// `_is_managed_local_endpoint` (`Optional[str]`; `None` is the falsy case).
    pub base_url: Option<String>,
    /// Raw supervisor state-file text (`state_path().read_text(utf-8-sig)`).
    /// `None` models the caught `OSError` (no state file / read failure).
    pub state_text: Option<String>,
    /// Injected `time.monotonic()` reading (`now`).
    pub now: f64,
    /// Cached timestamp from `_managed_local_cache` (initial `0.0`, `:11`).
    pub cache_ts: f64,
    /// Cached netloc from `_managed_local_cache` (initial `""`, `:11`).
    pub cache_netloc: String,
}

impl ManagedLocalFacts {
    /// Build facts from a compact JSON fixture object. Missing or wrong-typed
    /// fields fall back to Python's initial/falsy values; there is no
    /// `unwrap`/`expect` on a production path.
    pub fn from_value(value: &Value) -> Self {
        Self {
            base_url: value
                .get("base_url")
                .and_then(Value::as_str)
                .map(str::to_string),
            state_text: value
                .get("state_text")
                .and_then(Value::as_str)
                .map(str::to_string),
            now: value.get("now").and_then(Value::as_f64).unwrap_or(0.0),
            cache_ts: value.get("cache_ts").and_then(Value::as_f64).unwrap_or(0.0),
            cache_netloc: value
                .get("cache_netloc")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        }
    }
}

/// Full verdict of one managed-local decision over [`ManagedLocalFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ManagedLocalVerdict {
    /// `_managed_local_netloc()` output (the managed authority, lowercased).
    pub netloc: String,
    /// `_is_managed_local_endpoint(base_url)` output.
    pub is_managed_local: bool,
    /// Whether the injected cache was fresh (so the state text was not read).
    pub cache_hit: bool,
    /// Netloc derived from the injected state text alone (the read core).
    pub state_netloc: String,
    /// Netloc of the endpoint under test (`""` when falsy or a `ValueError`).
    pub endpoint_netloc: String,
}

/// CPython `urlparse(url).netloc.lower()` for the single field these helpers
/// read. Returns `""` wherever Python's `urlparse` raises `ValueError`
/// (unbalanced IPv6 brackets) — exactly the sentinel the callers use.
pub fn netloc_of(url: &str) -> String {
    // urlsplit: lstrip WHATWG C0 controls + space, then drop any remaining
    // tab / carriage-return / newline anywhere in the string.
    let stripped = url.trim_start_matches(|c: char| u32::from(c) <= 0x20);
    let cleaned: String = stripped
        .chars()
        .filter(|c| *c != '\t' && *c != '\r' && *c != '\n')
        .collect();

    // Scheme: first `:` after an ASCII-alpha first char, with only scheme
    // characters before it. An invalid token leaves the whole input in place.
    let mut rest = cleaned.as_str();
    if let Some(colon) = rest.find(':') {
        if colon > 0 {
            let scheme = &rest[..colon];
            let valid = scheme.as_bytes()[0].is_ascii_alphabetic()
                && scheme
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'-' || c == b'.');
            if valid {
                rest = &rest[colon + 1..];
            }
        }
    }

    // No leading `//` means no authority (urlsplit treats the rest as a path).
    let Some(authority) = rest.strip_prefix("//") else {
        return String::new();
    };
    let end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
    let netloc = &authority[..end];

    // Python raises ValueError("Invalid IPv6 URL") on an unbalanced bracket;
    // `_is_managed_local_endpoint` catches it and returns False, and the state
    // reader maps it to "". The `""` sentinel reproduces both.
    if netloc.contains('[') != netloc.contains(']') {
        return String::new();
    }
    netloc.to_lowercase()
}

/// Pure read core of `_managed_local_netloc` (`:22-31`): parse the injected
/// state text the same way (`json.loads(raw) or {}`, `.get("base_url","")`,
/// `str(...)`, `urlparse(...).netloc.lower()`), mapping every failure branch to
/// `""`. `None` stands in for the caught `OSError`.
pub fn parse_state_netloc(state_text: Option<&str>) -> String {
    let Some(text) = state_text else {
        return String::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return String::new();
    };
    // A falsy JSON value becomes `{}`; a truthy non-object raises
    // AttributeError on `.get` — both end as "" here.
    let Value::Object(fields) = value else {
        return String::new();
    };
    // A non-string base_url yields a str with no `//` authority, i.e. "".
    let Some(base) = fields.get("base_url").and_then(Value::as_str) else {
        return String::new();
    };
    netloc_of(base)
}

/// `_managed_local_cache` freshness test (`:19-21`): reuse the cached netloc
/// while `now - ts < _MANAGED_LOCAL_STATE_TTL_S` (a backwards clock is fresh).
pub fn cache_fresh(now: f64, cache_ts: f64) -> bool {
    now - cache_ts < MANAGED_LOCAL_STATE_TTL_S
}

/// Decision core of `_managed_local_netloc` (`:14-31`): a fresh cache wins;
/// otherwise the supervisor state text is parsed.
pub fn managed_local_netloc(facts: &ManagedLocalFacts) -> String {
    if cache_fresh(facts.now, facts.cache_ts) {
        facts.cache_netloc.clone()
    } else {
        parse_state_netloc(facts.state_text.as_deref())
    }
}

/// Faithful port of `_is_managed_local_endpoint` (`:34-44`). It recomputes the
/// managed netloc through the cache (as Python does on every call); because the
/// first call in the verdict just refreshed that cache, both use the same
/// netloc. A falsy endpoint, an empty managed netloc, or a `ValueError` from
/// parsing the endpoint all yield `false`.
pub fn is_managed_local_endpoint(facts: &ManagedLocalFacts) -> bool {
    let managed = managed_local_netloc(facts);
    is_managed_local_with(facts.base_url.as_deref(), &managed)
}

fn is_managed_local_with(base_url: Option<&str>, managed: &str) -> bool {
    let Some(base_url) = base_url else {
        return false;
    };
    if base_url.is_empty() || managed.is_empty() {
        return false;
    }
    // `netloc_of` returns "" on the `ValueError` branch, which cannot equal a
    // non-empty `managed`, so that case is covered without a separate error.
    netloc_of(base_url) == managed
}

/// Compose the full verdict: first resolve the managed netloc (refreshing the
/// cache), then run the endpoint comparison against it.
pub fn managed_local_verdict(facts: &ManagedLocalFacts) -> ManagedLocalVerdict {
    let cache_hit = cache_fresh(facts.now, facts.cache_ts);
    let netloc = managed_local_netloc(facts);
    let endpoint_netloc = facts.base_url.as_deref().map(netloc_of).unwrap_or_default();
    ManagedLocalVerdict {
        is_managed_local: is_managed_local_with(facts.base_url.as_deref(), &netloc),
        netloc,
        cache_hit,
        state_netloc: parse_state_netloc(facts.state_text.as_deref()),
        endpoint_netloc,
    }
}
