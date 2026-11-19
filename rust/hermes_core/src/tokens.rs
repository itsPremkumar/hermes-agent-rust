//! Token-budget helpers ported from:
//!   * `tools/tool_search.py`  (`CHARS_PER_TOKEN`, `estimate_tokens_from_schemas`,
//!     `should_activate`, `listing_token_budget`, `_tri_state`, `_clamped_int`)
//!
//! Kept dependency-free and deterministic so the dual-run harness can compare
//! byte-for-byte against the Python original.

use serde_json::Value;

/// Chars-per-token rule of thumb. 4.0 slightly underestimates (fewer false activations).
pub const CHARS_PER_TOKEN: f64 = 4.0;

/// Port of `tools.tool_search.estimate_tokens_from_schemas`.
///
/// Python: `ceil(sum(len(json.dumps(td, ensure_ascii=False,
/// separators=(",", ":"))) for td in tool_defs) / CHARS_PER_TOKEN)`.
///
/// Note: Python `len()` counts Unicode scalar values; Rust `String::len()` counts
/// bytes. `.chars().count()` is used to preserve exact parity for non-ASCII text.
/// `serde_json::to_string` matches Python's compact separators and does not
/// escape non-ASCII by default, so the character count is identical.
pub fn estimate_tokens_from_json(tool_defs_json: &str) -> usize {
    let parsed: Vec<Value> = serde_json::from_str(tool_defs_json).unwrap_or_default();
    estimate_tokens_from_schemas(&parsed)
}

/// Same rule, operating on already-parsed JSON values.
pub fn estimate_tokens_from_schemas(tool_defs: &[Value]) -> usize {
    let total: usize = tool_defs
        .iter()
        .map(|td| match serde_json::to_string(td) {
            Ok(s) => s.chars().count(),
            // Python falls back to `len(str(td))` on a TypeError/ValueError.
            // serde_json::Value is always serializable, but keep a safe fallback.
            Err(_) => format!("{td:?}").chars().count(),
        })
        .sum();
    (total as f64 / CHARS_PER_TOKEN).ceil() as usize
}

/// Port of `_tri_state`: normalize `auto`/`on`/`off` (bool-ish aliases accepted).
pub fn tri_state(value: &str) -> &'static str {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => "on",
        "false" | "0" | "no" => "off",
        "on" => "on",
        "off" => "off",
        _ => "auto",
    }
}

/// Port of `should_activate`. `context_length` is intentionally unused by the
/// Python original (kept for caller compatibility); we mirror that contract.
pub fn should_activate(enabled: &str, deferrable_tokens: usize, connections_granted: bool) -> bool {
    if enabled == "off" {
        return false;
    }
    deferrable_tokens > 0 || connections_granted
}

/// Port of `listing_token_budget`:
/// `min(listing_max_tokens, threshold_pct% of context)`; unknown context uses a
/// 10K percentage leg (5% of a typical 200K window).
pub fn listing_token_budget(
    listing_max_tokens: usize,
    threshold_pct: f64,
    context_length: Option<usize>,
) -> usize {
    let pct_leg = match context_length {
        Some(n) if n > 0 => (n as f64 * (threshold_pct / 100.0)) as usize,
        _ => 10_000,
    };
    listing_max_tokens.min(pct_leg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chars_per_token_parity_basic() {
        // `[]` -> 0 chars -> ceil(0/4) = 0
        assert_eq!(estimate_tokens_from_json("[]"), 0);
        // `"abcd"` serializes with quotes -> 6 chars -> ceil(6/4) = 2
        assert_eq!(estimate_tokens_from_json("[\"abcd\"]"), 2);
    }

    #[test]
    fn non_ascii_counts_scalar_values_not_bytes() {
        // 2 emoji = 2 chars, not 8 bytes.
        let v = vec![Value::String("🙂🙂".to_string())];
        assert_eq!(estimate_tokens_from_schemas(&v), 1);
    }

    #[test]
    fn tri_state_aliases() {
        assert_eq!(tri_state("TRUE"), "on");
        assert_eq!(tri_state("no"), "off");
        assert_eq!(tri_state("garbage"), "auto");
    }

    #[test]
    fn listing_budget_clamps() {
        assert_eq!(listing_token_budget(4000, 5.0, None), 4000);
        assert_eq!(listing_token_budget(4000, 5.0, Some(200_000)), 4000);
        assert_eq!(listing_token_budget(4000, 1.0, Some(200_000)), 2000);
    }
}
