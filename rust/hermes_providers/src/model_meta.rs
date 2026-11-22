//! Pure model-metadata helpers, ported from `agent/model_metadata.py`.
//!
//! These are the no-network, no-config slice of the Python model-metadata
//! module: the static context-length catalog, the Anthropic fast-mode id check,
//! the rough token estimator, and model-id family/capability classifiers.
//! Deterministic parity fixtures live in `migration/fixtures/model_meta.json`
//! (generator: `migration/gen_model_meta_fixtures.py`).
//!
//! PARTIAL by design (not ported): the live provider/model catalog, endpoint
//! probing, config overrides and caching that surround Python's
//! `get_model_context_length`. [`context_length_for`] is the static table only
//! (`DEFAULT_CONTEXT_LENGTHS` + `_longest_key_match`). Likewise the family and
//! capability predicates are id-based heuristics (Python expresses them as
//! scattered prefix checks across reasoning timeouts / vision probes / provider
//! profiles), not provider-reported capabilities. Lone UTF-16 surrogates that
//! Python's `errors="replace"` tolerates cannot exist in a Rust `str`, so the
//! token estimator operates on valid Unicode only.

/// Model-id family, mirroring the inlined classifier in the fixture generator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelFamily {
    Claude,
    Gpt,
    Gemini,
    Kimi,
    Deepseek,
    Llama,
    Other,
}

impl ModelFamily {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Gpt => "gpt",
            Self::Gemini => "gemini",
            Self::Kimi => "kimi",
            Self::Deepseek => "deepseek",
            Self::Llama => "llama",
            Self::Other => "other",
        }
    }
}

/// Snapshot of `agent.model_metadata.DEFAULT_CONTEXT_LENGTHS` (129 entries).
/// Keys are matched exactly as Python's `_catalog_key_matches` does: the caller
/// lowercases the model, so mixed-case keys (Hugging Face `org/name` ids) never
/// match -- faithful to the Python call site `_longest_key_match(table,
/// model.lower())`.
const CONTEXT_LENGTHS: &[(&str, i64)] = &[
    // Anthropic (bare ids only; prefixed ids resolve via the live catalog).
    ("claude-fable-5", 1_000_000),
    ("claude-fable", 1_000_000),
    ("claude-mythos", 1_000_000),
    ("claude-opus-5", 1_000_000),
    ("claude-sonnet-5", 1_000_000),
    ("claude-opus-4-8", 1_000_000),
    ("claude-opus-4.8", 1_000_000),
    ("claude-opus-4-7", 1_000_000),
    ("claude-opus-4.7", 1_000_000),
    ("claude-opus-4-6", 1_000_000),
    ("claude-sonnet-4-6", 1_000_000),
    ("claude-opus-4.6", 1_000_000),
    ("claude-sonnet-4.6", 1_000_000),
    ("claude", 200_000),
    // OpenAI direct-API windows (Codex OAuth has its own caps).
    ("gpt-6.2-astra", 1_050_000),
    ("gpt-6.2-sol", 1_050_000),
    ("gpt-6-astra", 1_050_000),
    ("gpt-6.1-sol", 1_050_000),
    ("gpt-6.1-terra", 1_050_000),
    ("gpt-6-sol", 1_050_000),
    ("gpt-6-luna", 1_050_000),
    ("gpt-5.6-luna", 1_050_000),
    ("gpt-5.6-terra", 1_050_000),
    ("gpt-5.6-sol", 1_050_000),
    ("gpt-5.5", 1_050_000),
    ("gpt-5.4-nano", 400_000),
    ("gpt-5.4-mini", 400_000),
    ("gpt-5.4", 1_050_000),
    ("gpt-5.3-codex-spark", 128_000),
    ("gpt-5.1-chat", 128_000),
    ("gpt-5", 400_000),
    ("gpt-4.1", 1_047_576),
    ("gpt-4", 128_000),
    // Google / Gemma.
    ("gemini", 1_048_576),
    ("gemma-4", 256_000),
    ("gemma4", 256_000),
    ("gemma-4-31b", 256_000),
    ("gemma-3", 131_072),
    ("gemma", 8_192),
    // DeepSeek (V4 family is 1M; bare `deepseek` is the 128K catch-all).
    ("deepseek-v4-pro", 1_000_000),
    ("deepseek-v4.1-flash", 1_000_000),
    ("deepseek-v4-flash", 1_000_000),
    ("deepseek-chat", 1_000_000),
    ("deepseek-reasoner", 1_000_000),
    ("deepseek-flash", 1_000_000),
    ("deepseek", 128_000),
    // Meta, Muse Spark, Thinking Machines.
    ("llama", 131_072),
    ("muse-spark-1.3", 1_048_576),
    ("muse-spark", 1_048_576),
    ("inkling", 1_048_576),
    // Qwen.
    ("qwen3.8-max", 1_000_000),
    ("qwen3.8-flash", 1_000_000),
    ("qwen3.6-plus", 1_048_576),
    ("qwen3.7-plus", 1_048_576),
    ("qwen3-coder-plus", 1_000_000),
    ("qwen3-coder", 262_144),
    ("qwen3-max", 262_144),
    ("qwen", 131_072),
    // MiniMax.
    ("minimax-m3", 1_000_000),
    ("minimax", 204_800),
    // GLM.
    ("glm-5.3", 1_310_720),
    ("glm-5.3-flash", 1_310_720),
    ("glm-5.3:batch", 1_048_576),
    ("glm-5.3:us", 1_048_576),
    ("glm-5.3-flash:batch", 1_048_576),
    ("glm-5.3-flash:us", 1_048_576),
    ("glm-5.3-flashx", 1_048_576),
    ("glm-5.2", 1_048_576),
    ("glm-5.2:free", 256_000),
    ("glm-5.1", 204_800),
    ("glm-5-turbo", 202_752),
    ("glm-5v-turbo", 202_752),
    ("glm-5", 204_800),
    ("glm-4.7-flash", 202_752),
    ("glm-4.7", 204_800),
    ("glm-4.6v", 131_072),
    ("glm-4.6", 204_800),
    ("glm", 202_752),
    // xAI.
    ("grok-composer", 200_000),
    ("grok-build-latest", 500_000),
    ("grok-build", 256_000),
    ("grok-code-fast", 256_000),
    ("grok-2-vision", 8_192),
    ("grok-4-fast", 2_000_000),
    ("grok-4.20", 2_000_000),
    ("grok-4.6", 500_000),
    ("grok-4.5", 500_000),
    ("grok-4.3", 1_000_000),
    ("grok-4", 256_000),
    ("grok-3", 131_072),
    ("grok-2", 131_072),
    ("grok", 131_072),
    // Kimi.
    ("kimi-k3", 1_048_576),
    ("kimi", 262_144),
    // Upstage Solar (boundary-matched generation keys).
    ("solar-open2", 262_144),
    ("solar-pro3", 131_072),
    ("solar-pro2", 65_536),
    ("solar-mini", 32_768),
    ("solar-", 524_288),
    // Tencent Hunyuan.
    ("hy4-preview", 1_048_576),
    ("hy3-preview", 262_144),
    ("hy3", 262_144),
    // Stealth / NVIDIA / Poolside / Arcee / OpenRouter.
    ("x-preview-f", 1_048_576),
    ("ox-alpha", 1_048_576),
    ("union-alpha", 262_144),
    ("nemotron-3.5-lightning", 1_000_000),
    ("nemotron-3.5-super-vl", 1_000_000),
    ("nemotron", 131_072),
    ("laguna-s-2.1", 262_144),
    ("laguna-xs-2.1", 262_144),
    ("trinity", 262_144),
    ("elephant", 262_144),
    // Hugging Face Inference Providers (mixed-case ids, see note above).
    ("Qwen/Qwen3.5-397B-A17B", 131_072),
    ("Qwen/Qwen3.5-35B-A3B", 131_072),
    ("deepseek-ai/DeepSeek-V3.2", 65_536),
    ("moonshotai/Kimi-K2.5", 262_144),
    ("moonshotai/Kimi-K2.6", 262_144),
    ("moonshotai/Kimi-K2-Thinking", 262_144),
    ("MiniMaxAI/MiniMax-M2.5", 204_800),
    ("XiaomiMiMo/MiMo-V2-Flash", 262_144),
    ("mimo-v2.6-pro-ultraspeed", 1_048_576),
    ("mimo-v2.6-pro", 1_048_576),
    ("mimo-v2.6-flash", 1_048_576),
    ("mimo-v2-pro", 1_048_576),
    ("mimo-v2.5-pro", 1_048_576),
    ("mimo-v2.5", 1_048_576),
    ("mimo-v2-omni", 262_144),
    ("mimo-v2-flash", 262_144),
    ("zai-org/GLM-5", 202_752),
];

const BOUNDARY_MATCHED_KEY_PREFIXES: [&str; 1] = ["solar-"];
const FAST_MODE_MODELS: [&str; 5] = [
    "claude-opus-4-8",
    "claude-opus-5",
    "claude-opus-5-5",
    "claude-fable-5-2",
    "claude-mythos-5-2",
];
const NON_REASONING_PREFIXES: [&str; 3] = ["gpt-3.5", "gpt-4", "chatgpt"];
const REASONING_PREFIXES: [&str; 15] = [
    "o1",
    "o3",
    "o4",
    "gpt-5",
    "gpt-6",
    "claude",
    "gemini",
    "gemma-4",
    "deepseek-r1",
    "deepseek-reasoner",
    "deepseek-v4",
    "deepseek-flash",
    "qwen3",
    "kimi-k3",
    "kimi-k2.5-thinking",
];
const VISION_PREFIXES: [&str; 11] = [
    "claude",
    "gemini",
    "gpt-4o",
    "gpt-4.1",
    "gpt-5",
    "gpt-6",
    "grok-4",
    "gemma-4",
    "llama-4",
    "qwen3-vl",
    "kimi-k2.5",
];

/// Python `_normalize_model_version`: dots become dashes.
fn normalize_model_version(s: &str) -> String {
    s.replace('.', "-")
}

/// Python `_HYPHENATED_GENERATION_RE.sub(r"\1\2", ...)` for the `solar-` family:
/// turns `solar-pro-3` into `solar-pro3` before boundary matching.
fn hyphenated_generation_sub(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if s[i..].starts_with("solar-") {
            let letters_start = i + "solar-".len();
            let mut j = letters_start;
            while j < bytes.len() && bytes[j].is_ascii_lowercase() {
                j += 1;
            }
            if j > letters_start && j < bytes.len() && bytes[j] == b'-' {
                let digits_start = j + 1;
                let mut k = digits_start;
                while k < bytes.len() && bytes[k].is_ascii_digit() && k - digits_start < 2 {
                    k += 1;
                }
                let count = k - digits_start;
                if count >= 1 && (k == bytes.len() || matches!(bytes[k], b'-' | b':' | b'.' | b'@'))
                {
                    out.push_str("solar-");
                    out.push_str(&s[letters_start..j]);
                    out.push_str(&s[digits_start..k]);
                    i = k;
                    continue;
                }
            }
        }
        match s[i..].chars().next() {
            Some(ch) => {
                out.push(ch);
                i += ch.len_utf8();
            }
            None => break,
        }
    }
    out
}

/// Python `_catalog_key_matches`: literal substring match with version
/// separators normalized; `solar-` keys use a right-boundary regex instead.
fn catalog_key_matches(key: &str, model_lower: &str) -> bool {
    if BOUNDARY_MATCHED_KEY_PREFIXES
        .iter()
        .any(|p| key.starts_with(*p))
    {
        let transformed = hyphenated_generation_sub(model_lower);
        if key.ends_with('-') {
            let bare = match transformed.rsplit('/').next() {
                Some(v) => v,
                None => &transformed,
            };
            return match bare.strip_prefix(key) {
                Some(rest) => rest.chars().next().is_some_and(|c| c.is_ascii_lowercase()),
                None => false,
            };
        }
        return transformed.match_indices(key).any(|(at, _)| {
            let after = at + key.len();
            after == transformed.len()
                || matches!(transformed.as_bytes()[after], b'-' | b':' | b'.' | b'@')
        });
    }
    model_lower.contains(key)
        || normalize_model_version(model_lower).contains(&normalize_model_version(key))
}

/// Static context length from `DEFAULT_CONTEXT_LENGTHS`, or `None` when the
/// model is absent from the catalog. Mirrors Python's
/// `_longest_key_match(DEFAULT_CONTEXT_LENGTHS, model.lower())`.
pub fn context_length_for(model: &str) -> Option<i64> {
    let lower = model.to_lowercase();
    let mut entries: Vec<(&str, i64)> = CONTEXT_LENGTHS.to_vec();
    // Stable sort: ties keep table order, exactly like Python's sorted(...).
    entries.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    entries
        .into_iter()
        .find_map(|(key, value)| catalog_key_matches(key, &lower).then_some(value))
}

/// Lowercase, strip `:tag` and the vendor segment (mirrors `_bare` in the
/// fixture generator).
fn bare_name_lower(model: &str) -> String {
    let lower = model.trim().to_lowercase();
    let head = lower.split_once(':').map_or(lower.as_str(), |(h, _)| h);
    match head.rsplit('/').next() {
        Some(v) => v.to_string(),
        None => head.to_string(),
    }
}

/// Python `re.sub(r"(\d)\.(\d)", r"\1-\2", ...)`.
fn replace_digit_dot_digit(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for (i, &c) in chars.iter().enumerate() {
        let replace = c == '.'
            && i > 0
            && i + 1 < chars.len()
            && chars[i - 1].is_ascii_digit()
            && chars[i + 1].is_ascii_digit();
        out.push(if replace { '-' } else { c });
    }
    out
}

/// Python `re.sub(r"-\d{8}$", "", ...)`.
fn strip_trailing_date(s: &str) -> String {
    let b = s.as_bytes();
    if b.len() >= 9 && b[b.len() - 9] == b'-' && b[b.len() - 8..].iter().all(|c| c.is_ascii_digit())
    {
        s[..b.len() - 9].to_string()
    } else {
        s.to_string()
    }
}

/// Mirror of `is_anthropic_fast_mode_model`: accepts vendor-prefixed, dotted,
/// variant and dated spellings; only the exact id list is fast-mode capable.
pub fn is_fast_mode_model(model: Option<&str>) -> bool {
    let bare = bare_name_lower(model.unwrap_or(""));
    let dotted = replace_digit_dot_digit(&bare);
    let stripped = strip_trailing_date(&dotted);
    FAST_MODE_MODELS.contains(&stripped.as_str())
}

/// Model-id family classifier (inlined classifier in the fixture generator).
pub fn model_family(model: &str) -> ModelFamily {
    let name = bare_name_lower(model);
    if name.starts_with("claude") {
        ModelFamily::Claude
    } else if name.starts_with("deepseek") {
        ModelFamily::Deepseek
    } else if name.starts_with("kimi") {
        ModelFamily::Kimi
    } else if name.starts_with("gemini") || name.starts_with("gemma") {
        ModelFamily::Gemini
    } else if name.starts_with("llama") {
        ModelFamily::Llama
    } else if name.starts_with("gpt")
        || name.starts_with("chatgpt")
        || name.starts_with("o1")
        || name.starts_with("o3")
        || name.starts_with("o4")
    {
        ModelFamily::Gpt
    } else {
        ModelFamily::Other
    }
}

/// Reasoning-capability id heuristic (inlined classifier in the generator).
pub fn reasoning_capable(model: &str) -> bool {
    let name = bare_name_lower(model);
    if NON_REASONING_PREFIXES.iter().any(|p| name.starts_with(*p)) {
        return false;
    }
    REASONING_PREFIXES.iter().any(|p| name.starts_with(*p))
}

/// Vision-capability id heuristic (inlined classifier in the generator).
pub fn vision_capable(model: &str) -> bool {
    let name = bare_name_lower(model);
    VISION_PREFIXES.iter().any(|p| name.starts_with(*p))
}

/// CJK/Hangul/Kana codepoints counted as ~1 token each in
/// `agent.model_metadata.estimate_tokens_rough`.
fn is_cjk_dense(c: char) -> bool {
    let u = c as u32;
    (0x1100..=0x11ff).contains(&u)
        || (0x2e80..=0x9fff).contains(&u)
        || (0xa960..=0xa97f).contains(&u)
        || (0xac00..=0xd7af).contains(&u)
        || (0xf900..=0xfaff).contains(&u)
        || (0xff00..=0xffef).contains(&u)
}

/// Rough token estimate: dense CJK codepoints cost ~1 token each; everything
/// else costs `ceil(utf8_bytes / 4)`. Ceiling keeps short texts above zero.
pub fn estimate_tokens_rough(text: &str) -> i64 {
    if text.is_empty() {
        return 0;
    }
    if text.is_ascii() {
        return text.len().div_ceil(4) as i64;
    }
    let mut dense = 0i64;
    let mut other_bytes = 0i64;
    for c in text.chars() {
        if is_cjk_dense(c) {
            dense += 1;
        } else {
            other_bytes += c.len_utf8() as i64;
        }
    }
    dense + ((other_bytes + 3) / 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_table_and_normalization() {
        assert_eq!(context_length_for("claude-opus-5"), Some(1_000_000));
        assert_eq!(context_length_for("gpt-5.4"), Some(1_050_000));
        assert_eq!(context_length_for("z-ai-glm-5-3"), Some(1_310_720));
        assert_eq!(context_length_for("solar-pro-3"), Some(131_072));
        assert_eq!(context_length_for("totally-unknown-model-xyz"), None);
    }

    #[test]
    fn ids_and_estimator() {
        assert!(is_fast_mode_model(Some("anthropic/claude-opus-5.5")));
        assert!(!is_fast_mode_model(Some("claude-opus-4-6")));
        assert_eq!(model_family("moonshotai/kimi-k2.5"), ModelFamily::Kimi);
        assert!(reasoning_capable("o3-mini"));
        assert!(!reasoning_capable("gpt-4"));
        assert!(vision_capable("gpt-4o"));
        assert_eq!(estimate_tokens_rough("漢字"), 2);
        let ascii = "a".repeat(400);
        assert_eq!(estimate_tokens_rough(&ascii), 100);
    }
}
