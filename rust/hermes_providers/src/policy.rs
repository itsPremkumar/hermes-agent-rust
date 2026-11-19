//! Provider stale/timeout policy — pure port of the Python policy functions in
//! `agent/reasoning_timeouts.py` and `agent/chat_completion_helpers.py`.
//!
//! These functions decide when a hung provider call is killed, when a stale
//! streak aborts immediately, and how much patience a reasoning model gets.
//! They are deterministic, have no I/O, and are verified byte-for-byte against
//! recorded Python fixtures (`migration/fixtures/provider_policy.json`).

/// Reasoning-model stale-timeout floors. (floor_seconds, slugs) — order of
/// slugs mirrors the Python table; matching is longest-slug-first.
const REASONING_FLOORS: [(u32, &[&str]); 4] = [
    (
        600,
        &[
            "nemotron-3-ultra",
            "nemotron-3-super",
            "nemotron-3.5-super-vl",
            "deepseek-r1",
            "deepseek-reasoner",
            "deepseek-flash",
            "deepseek-v4-flash",
            "deepseek-v4.1-flash",
            "deepseek-v4-pro",
            "o1",
            "o1-mini",
            "o1-pro",
            "o1-preview",
            "o3",
            "o3-pro",
            "gpt-5.6",
            "gpt-6",
            "claude-fable",
            "claude-mythos",
            "gemini-4",
        ],
    ),
    (
        300,
        &[
            "nemotron-3-nano",
            "nemotron-3.5-lightning",
            "qwq-32b",
            "o3-mini",
            "o4-mini",
            "grok-4-fast-reasoning",
            "grok-4.20-reasoning",
            "grok-4.5",
            "grok-4.6",
            "ox-alpha",
            "x-preview-f-free",
            "inkling",
            "minimax-m2",
        ],
    ),
    (240, &["claude-opus-4", "claude-opus-5"]),
    (
        180,
        &[
            "qwen3",
            "claude-sonnet-5",
            "claude-sonnet-4.5",
            "claude-sonnet-4.6",
            "grok-4-fast-non-reasoning",
        ],
    ),
];

const BEDROCK_REGION_PREFIXES: [&str; 12] = [
    "global.", "us.", "eu.", "apac.", "ap.", "au.", "jp.", "ca.", "sa.", "me.", "af.", "",
];

/// Python `get_reasoning_stale_timeout_floor`: aggregator prefix stripped,
/// start-anchored with end-or-separator right anchor. Longest slug wins.
pub fn reasoning_floor(model: Option<&str>) -> Option<f64> {
    let raw = model?;
    let name = raw.trim().to_lowercase();
    if name.is_empty() {
        return None;
    }
    let slug_name = name.rsplit('/').next().unwrap_or(&name);

    let mut best: Option<(usize, f64)> = None;
    for (floor, slugs) in &REASONING_FLOORS {
        for &slug in slugs.iter() {
            if !slug_name.starts_with(slug) {
                continue;
            }
            let rest = &slug_name[slug.len()..];
            if !rest.is_empty() && !matches!(rest.as_bytes()[0], b'-' | b'_' | b'.' | b':') {
                continue;
            }
            if best.is_none_or(|(len, _)| slug.len() > len) {
                best = Some((slug.len(), *floor as f64));
            }
        }
    }
    best.map(|(_, floor)| floor)
}

/// Swap digit-dash-digit <-> digit-dot-digit, matching Python's two regexes.
fn swap_version_separator(input: &str, from: u8, to: u8) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    for (i, &b) in bytes.iter().enumerate() {
        let replaced = b == from
            && i > 0
            && i + 1 < bytes.len()
            && bytes[i - 1].is_ascii_digit()
            && bytes[i + 1].is_ascii_digit();
        if replaced {
            out.push(to as char);
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Python `_bedrock_reasoning_stale_floor`: strip region prefix, try the
/// namespace segment and the first-dot-dashed form, then version separators.
pub fn bedrock_floor(model_id: Option<&str>) -> Option<f64> {
    let raw = model_id?;
    let mut name = raw.trim().to_lowercase();
    if name.is_empty() {
        return None;
    }
    for prefix in BEDROCK_REGION_PREFIXES {
        if !prefix.is_empty() && name.starts_with(prefix) {
            name = name[prefix.len()..].to_string();
            break;
        }
    }

    let mut base: Vec<String> = vec![name.clone()];
    if name.contains('.') {
        if let Some((_, tail)) = name.rsplit_once('.') {
            base.push(tail.to_string());
        }
        if let Some(index) = name.find('.') {
            let mut dashed = name.clone();
            dashed.replace_range(index..index + 1, "-");
            base.push(dashed);
        }
    }

    let mut seen: Vec<String> = Vec::new();
    for candidate in base {
        for form in [
            candidate.clone(),
            swap_version_separator(&candidate, b'-', b'.'),
            swap_version_separator(&candidate, b'.', b'-'),
        ] {
            if !seen.contains(&form) {
                seen.push(form);
            }
        }
    }
    seen.iter()
        .find_map(|candidate| reasoning_floor(Some(candidate)))
}

/// Python `_scale_stale_timeout_for_context`.
pub fn scale_stale_timeout_for_context(base: f64, est_tokens: i64) -> f64 {
    if est_tokens > 100_000 {
        base.max(300.0)
    } else if est_tokens > 50_000 {
        base.max(240.0)
    } else {
        base
    }
}

/// Python `openai_codex_stale_timeout_floor`.
pub fn codex_stale_timeout_floor(est_tokens: i64) -> f64 {
    if est_tokens > 100_000 {
        1200.0
    } else if est_tokens > 50_000 {
        900.0
    } else if est_tokens > 10_000 {
        600.0
    } else {
        0.0
    }
}

/// Python `_bound_openai_codex_stale_timeout` (the env hard timeout is passed
/// in by the caller, keeping this function pure).
pub fn bound_codex_stale_timeout(stale_timeout: f64, est_tokens: i64, hard_timeout: f64) -> f64 {
    let floor = codex_stale_timeout_floor(est_tokens);
    let bounded = if floor > 0.0 {
        stale_timeout.max(floor)
    } else {
        stale_timeout
    };
    if hard_timeout > 0.0 {
        bounded.min(hard_timeout)
    } else {
        bounded
    }
}

/// Python `cap_to_run_budget` (time is passed in by the caller).
pub fn cap_to_run_budget(timeout: f64, run_budget: f64, started: f64, now: f64) -> f64 {
    if run_budget == 0.0 || started == 0.0 {
        return timeout;
    }
    let remaining = run_budget - (now - started);
    timeout.min(60.0_f64.max(remaining * 0.5))
}

/// Python `_check_stale_giveup`. Returns the error message when the streak has
/// reached the give-up threshold; `None` otherwise.
pub fn stale_giveup_message(streak: i64, giveup: i64) -> Option<String> {
    if giveup > 0 && streak >= giveup {
        Some(format!(
            "Provider has been unresponsive (no response received) for \
             {streak} consecutive stale attempts — aborting this call to \
             avoid an indefinite stall. Switch models or start a new session, then retry."
        ))
    } else {
        None
    }
}

/// Python `_record_interrupted_provider_wait` (pure state transition):
/// `(flagged, new_streak)`. `INTERRUPTED_WAIT_STALE_SECONDS = 30.0`.
pub fn record_interrupted_provider_wait(
    elapsed: f64,
    response_started: bool,
    streak: i64,
) -> (bool, i64) {
    if response_started || elapsed < 30.0 {
        (false, streak)
    } else {
        (true, streak + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasoning_floor_strips_aggregator_prefix() {
        assert_eq!(
            reasoning_floor(Some("openrouter/qwen3-235b:free")),
            Some(180.0)
        );
        assert_eq!(reasoning_floor(Some("some-other-qwen3")), None);
        assert_eq!(reasoning_floor(Some("o3-mini")), Some(300.0)); // longest wins
    }

    #[test]
    fn bedrock_candidates_cover_version_separators() {
        assert_eq!(
            bedrock_floor(Some("us.anthropic.claude-opus-4-6-v1:0")),
            Some(240.0)
        );
        assert_eq!(bedrock_floor(Some("eu.deepseek-r1-v1:0")), Some(600.0));
    }

    #[test]
    fn giveup_message_exact() {
        let msg = stale_giveup_message(5, 5).expect("at threshold");
        assert!(msg.contains("5 consecutive stale attempts"));
        assert!(stale_giveup_message(4, 5).is_none());
    }
}
