//! Pure Anthropic message-conversion decisions over injected facts (F3).
//!
//! Source of truth: `agent/anthropic_message_convert.py`. This module ports the
//! genuinely pure helpers that the wire codec in [`crate::anthropic`] does not
//! expose as a named, fixture-testable decision core:
//!
//! * `_safe_text` -> [`safe_text`]
//! * `_text_block_with_citations` -> [`text_block_with_citations`]
//! * `_image_source_data` -> [`image_source_data`]
//! * `_image_block_from_openai_url` -> [`image_block_from_openai_url`] (the
//!   rasterizer / unsupported-media decision, with both external results injected)
//! * `_evict_old_screenshots` -> [`evict_old_screenshots`] (the carrier walk and
//!   placeholder replacement, with the retirement count injected)
//!
//! Everything is a decision over the injected facts in [`MsgConvertFacts`]; the
//! full set of outputs is collected in [`MsgConvertVerdict`] for byte-parity
//! replay. No env, config, clock, filesystem, network, credentials or LLM call.
//! Byte-parity fixtures live in `migration/fixtures/anthropic_message_convert.json`.
//!
//! # PARTIAL — intentionally not re-ported
//!
//! * The rest of the module's helpers already have a faithful port in
//!   [`crate::anthropic`] (model/tool/message conversion, replay sanitizers,
//!   cache-marker placement, orphan stripping, role merging, thinking replay,
//!   blank-block scrubbing). Re-porting them here would duplicate that codec.
//! * `_to_plain_data` recurses over live SDK objects (`model_dump`, `vars`,
//!   cycle tracking). Over JSON it is the identity transform, so it has no
//!   injected-fact analogue; it stays Python-owned.
//! * `_extract_preserved_thinking_blocks` and `_manage_thinking_signatures`
//!   consult endpoint-derived route facts. Those decisions are already injected
//!   into [`crate::anthropic::convert_messages`] as `ThinkingRoute` /
//!   `preserve_prior`, so they are not duplicated here.
//! * The image-eviction *policy* (`images_all_within_many_image_limit` and
//!   `outbound_image_retire_count` in `agent/image_eviction_policy`) is the
//!   side-effect-free but dimension/byte-measuring half of eviction. It stays
//!   Python-owned; its result is injected as `retire_count`. Only the carrier
//!   selection and replacement (the part that mutates the wire list) is ported.
//! * Python's `str()` of arbitrary container values is not a wire shape;
//!   [`safe_text`] renders scalars exactly and falls back to a JSON rendering
//!   for arrays/objects. Fixtures exercise the shapes `_safe_text` actually
//!   receives (strings, `None`, numbers, booleans).
//! * No set-valued helper is ported (`_block_ids` already has an ordered port
//!   in [`crate::anthropic`]). Any future set-derived output must be sorted
//!   before recording so replay order is deterministic.

use serde::Serialize;
use serde_json::{Map, Value, json};

const EMPTY: &str = "(empty)";
const SCREENSHOT_PLACEHOLDER: &str = "[screenshot removed to save context]";

/// Every fact the ported decisions need, supplied by the embedding host.
/// Optional facts keep their Python defaults when absent or JSON `null`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MsgConvertFacts {
    /// `_safe_text` / `_text_block_with_citations` input (`text: Any`).
    pub text: Option<Value>,
    /// `_text_block_with_citations` input (`citations: Any`).
    pub citations: Option<Value>,
    /// `_image_source_data` input (a wire block).
    pub block: Option<Value>,
    /// `_image_block_from_openai_url` input URL.
    pub url: String,
    /// Injected `unsupported_inline_image_media_type(url)` result.
    pub unsupported_media_type: Option<String>,
    /// Injected `rasterize_svg_data_url(url)` result.
    pub rasterized_png_url: Option<String>,
    /// Wire message list passed to `_evict_old_screenshots`.
    pub messages: Vec<Value>,
    /// Injected `outbound_image_retire_count(...)` result.
    pub retire_count: usize,
}

impl MsgConvertFacts {
    /// Parse injected facts from a fixture object. Missing/null optional facts
    /// stay `None` (Python `None`), a missing URL is `""`, a missing message
    /// list is empty and a missing retirement count is `0`. No production-path
    /// `unwrap`/`expect`.
    pub fn from_value(value: &Value) -> Self {
        let optional = |key: &str| value.get(key).filter(|v| !v.is_null()).cloned();
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let count = value
            .get("retire_count")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or_default();
        Self {
            text: optional("text"),
            citations: optional("citations"),
            block: optional("block"),
            url: text("url").unwrap_or_default(),
            unsupported_media_type: text("unsupported_media_type"),
            rasterized_png_url: text("rasterized_png_url"),
            messages: value
                .get("messages")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            retire_count: count,
        }
    }
}

/// All ported outputs over one injected fact bundle, for byte-parity replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MsgConvertVerdict {
    pub safe_text: String,
    pub text_block_with_citations: Value,
    pub image_source_data: Option<String>,
    pub image_block: Value,
    pub evicted_messages: Vec<Value>,
}

// ---------------------------------------------------------------------------
// Small JSON helpers (all total; no panics on malformed input).
// ---------------------------------------------------------------------------

fn obj_get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().and_then(|m| m.get(key))
}

fn obj_get_mut<'a>(v: &'a mut Value, key: &str) -> Option<&'a mut Value> {
    v.as_object_mut().and_then(|m| m.get_mut(key))
}

fn block_type(v: &Value) -> Option<&str> {
    obj_get(v, "type").and_then(Value::as_str)
}

fn has_block_type(blocks: &[Value], types: &[&str]) -> bool {
    blocks
        .iter()
        .any(|b| block_type(b).is_some_and(|t| types.contains(&t)))
}

fn text_block(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

/// Python `str()` for the scalar values `_safe_text` sees. Containers fall
/// back to the crate's `json.dumps` renderer (documented in the module header).
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        other => crate::anthropic::py_json_dumps(other),
    }
}

// ---------------------------------------------------------------------------
// Ported pure helpers.
// ---------------------------------------------------------------------------

/// Literal port of `_safe_text`: whitespace-only (or `None`) becomes the
/// non-whitespace placeholder so a blank block from history cannot 400 on
/// every replay.
pub fn safe_text(text: Option<&Value>) -> String {
    let rendered = text.map(py_str).unwrap_or_default();
    if rendered.trim().is_empty() {
        EMPTY.to_string()
    } else {
        rendered
    }
}

/// Literal port of `_text_block_with_citations`: carry `citations` only when it
/// is a non-empty list (the only input-valid shape).
pub fn text_block_with_citations(text: &Value, citations: Option<&Value>) -> Value {
    let mut block = Map::new();
    block.insert("type".to_string(), Value::String("text".to_string()));
    block.insert("text".to_string(), text.clone());
    if let Some(Value::Array(items)) = citations {
        if !items.is_empty() {
            block.insert("citations".to_string(), Value::Array(items.clone()));
        }
    }
    Value::Object(block)
}

/// Literal port of `_image_source_data`: the base64 payload of a wire `image`
/// block, or `None` for a URL/native source (unmeasurable).
pub fn image_source_data(block: Option<&Value>) -> Option<String> {
    obj_get(block?, "source")
        .and_then(Value::as_object)
        .and_then(|m| m.get("data"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Pure decision core of `_image_block_from_openai_url`. The two vision-tool
/// results the Python helper imports at call time are injected instead: an SVG
/// is replaced by the rasterized PNG URL when one is available; an unsupported
/// inline media type becomes a text placeholder. No rasterizer runs here.
pub fn image_block_from_openai_url(
    url: &str,
    unsupported_media_type: Option<&str>,
    rasterized_png_url: Option<&str>,
) -> Value {
    let url = url.trim();
    if !url.starts_with("data:") {
        return json!({"type": "image", "source": {"type": "url", "url": url}});
    }
    let (effective_url, unsupported) = match (unsupported_media_type, rasterized_png_url) {
        (Some("image/svg+xml"), Some(png)) => (png, None),
        _ => (url, unsupported_media_type),
    };
    if let Some(unsupported) = unsupported {
        return text_block(&format!(
            "[image omitted: {unsupported} is not a supported image format]"
        ));
    }
    let (header, data) = effective_url.split_once(',').unwrap_or((effective_url, ""));
    let mime = header.strip_prefix("data:").unwrap_or(header);
    let subtype = mime.split(';').next().unwrap_or("").trim();
    let media_type = if subtype.starts_with("image/") {
        subtype
    } else {
        "image/jpeg"
    };
    let media_type = if media_type.eq_ignore_ascii_case("image/jpg") {
        "image/jpeg"
    } else {
        media_type
    };
    json!({
        "type": "image",
        "source": {"type": "base64", "media_type": media_type, "data": data},
    })
}

/// `(message index, block index)` of every tool_result carrying an image,
/// walked newest-first exactly like Python's `carriers` comprehension. The
/// top-level reserved image blocks are deliberately not included.
pub fn screenshot_carrier_indices(result: &[Value]) -> Vec<(usize, usize)> {
    let mut carriers = Vec::new();
    for (mi, msg) in result.iter().enumerate().rev() {
        let Some(content) = obj_get(msg, "content").and_then(Value::as_array) else {
            continue;
        };
        for (bi, block) in content.iter().enumerate().rev() {
            if block_type(block) == Some("tool_result")
                && obj_get(block, "content")
                    .and_then(Value::as_array)
                    .is_some_and(|inner| has_block_type(inner, &["image"]))
            {
                carriers.push((mi, bi));
            }
        }
    }
    carriers
}

/// Mutating half of `_evict_old_screenshots`: retire the OLDEST `retire_count`
/// carriers (the tail of the newest-first list) by replacing every image inside
/// them with the text placeholder. The count itself is injected — the policy
/// that computes it stays Python-owned (see module header).
pub fn evict_old_screenshots(result: &mut [Value], retire_count: usize) {
    let carriers = screenshot_carrier_indices(result);
    let start = carriers.len().saturating_sub(retire_count);
    for &(mi, bi) in &carriers[start..] {
        let Some(block) = result
            .get_mut(mi)
            .and_then(|m| obj_get_mut(m, "content"))
            .and_then(|c| c.get_mut(bi))
        else {
            continue;
        };
        let Some(inner) = obj_get_mut(block, "content").and_then(Value::as_array_mut) else {
            continue;
        };
        for b in inner.iter_mut() {
            if block_type(b) == Some("image") {
                *b = text_block(SCREENSHOT_PLACEHOLDER);
            }
        }
    }
}

/// Evaluate every ported decision over one injected fact bundle.
pub fn evaluate(facts: &MsgConvertFacts) -> MsgConvertVerdict {
    let null = Value::Null;
    let mut evicted = facts.messages.clone();
    evict_old_screenshots(&mut evicted, facts.retire_count);
    MsgConvertVerdict {
        safe_text: safe_text(facts.text.as_ref()),
        text_block_with_citations: text_block_with_citations(
            facts.text.as_ref().unwrap_or(&null),
            facts.citations.as_ref(),
        ),
        image_source_data: image_source_data(facts.block.as_ref()),
        image_block: image_block_from_openai_url(
            &facts.url,
            facts.unsupported_media_type.as_deref(),
            facts.rasterized_png_url.as_deref(),
        ),
        evicted_messages: evicted,
    }
}
