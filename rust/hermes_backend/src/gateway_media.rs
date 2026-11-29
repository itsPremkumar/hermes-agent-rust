//! Pure decision core for **media generation / vision tool** decisions the native gateway must
//! preserve. This is a decision core, not a generator, a downloader, a TTS engine or a vision model.
//! Every verdict is a verbatim mirror of a real Python fact-derivation over *injected* facts:
//!
//! * [`provider_decision`] — `tools/image_generation_tool.py::_handle_image_generate` /
//!   `_dispatch_to_plugin_provider` / `_maybe_route_managed_model` (plugin → Krea/Portal → FAL),
//!   `tools/video_generation_tool.py::_handle_video_generate` (configured plugin only, the model
//!   never picks a provider), `tools/xai_video_tools.py::_run_xai_video_tool` (fixed xai selection),
//!   `tools/tts_tool.py::_get_provider` (`nous` → `openai`, no per-call provider override) and
//!   `tools/vision_tools.py` native-vs-aux routing. Credentials, registries and config are facts.
//! * [`validation_decision`] — prompt/source/URL/region/voice/speed validation in those same tools,
//!   including the clamp-not-refuse reference count and the bool-vs-int duration difference
//!   between `video_generate` and `xai_video_extend`.
//! * [`limits_decision`] — `tools/image_generation_tool.py::_FAL_INLINE_BUDGET`,
//!   `tools/vision_tools.py` download/base64/embed caps and `agent/video_gen_provider.py`'s
//!   min/max duration; the ordered fail-closed cap ladder and the cost-tier pin (1K/medium).
//! * [`output_decision`] — `tools/tts_tool.py::_resolve_output_base` (MEDIA directive before
//!   traversal, protected paths, voice-bubble format) and cache-root path containment.
//! * [`moderation_decision`] — `tools/vision_tools.py` `_BILLING_HINTS` / image+video error rules,
//!   plus a diagnostic redaction floor: no provider key or secret marker may reach the user text.
//! * [`backend_seam_decision`] — `rust/hermes_backend/src/tools.rs::NoMediaBackend`: when the media
//!   backend seam is absent every side-effecting media call is refused with the typed fail-closed
//!   message; no network call and no file write is attempted.
//!
//! Constants are pinned by the fixture schema and re-read from the real sources by
//! `migration/gen_gateway_media_fixtures.py`. The materialisation codecs in
//! `hermes_providers::media` (`content_type_extension`, `size_limit_check`, `classify_redirect`)
//! are a different boundary and are deliberately consumed, never duplicated, here.
//!
//! Nothing in this module reads a clock, env var, config, filesystem or profile scope, mints
//! randomness, opens a socket or writes to `~/.hermes`.
//!
//! Fixtures: `migration/fixtures/gateway_media.json` (generator
//! `migration/gen_gateway_media_fixtures.py`, freshness guard
//! `migration/test_gateway_media_parity.py`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `tools/image_generation_tool.py::DEFAULT_ASPECT_RATIO` / FAL fallback model.
pub const FAL_DEFAULT_MODEL: &str = "fal-ai/flux-2/klein/9b";
pub const FAL_DEFAULT_ASPECT_RATIO: &str = "landscape";
/// `agent/video_gen_provider.py::DEFAULT_ASPECT_RATIO` / `DEFAULT_RESOLUTION`.
pub const VIDEO_DEFAULT_ASPECT_RATIO: &str = "16:9";
pub const VIDEO_DEFAULT_RESOLUTION: &str = "720p";
/// `tools/tts_tool.py::DEFAULT_PROVIDER` and `tools/tool_backend_helpers.py::NOUS_MANAGED_PROVIDER`.
pub const TTS_DEFAULT_PROVIDER: &str = "edge";
pub const NOUS_MANAGED_PROVIDER: &str = "nous";
/// Provider names that never reach a plugin (`tools/image_generation_tool.py::_plugin_provider_name`).
pub const IN_TREE_IMAGE_PROVIDERS: [&str; 2] = ["fal", NOUS_MANAGED_PROVIDER];
/// Managed model routes (`tools/image_generation_managed.py`): Krea falls through, Portal never does.
pub const MANAGED_MODEL_ROUTES: [&str; 2] = ["krea", "portal"];
/// `tools/image_generation_tool.py::_FAL_INLINE_BUDGET`.
pub const FAL_INLINE_BUDGET: i64 = 3_500_000;
/// `tools/vision_tools.py` caps.
pub const VISION_MAX_DOWNLOAD_BYTES: i64 = 50 * 1024 * 1024;
pub const VISION_MAX_BASE64_BYTES: i64 = 20 * 1024 * 1024;
pub const VISION_EMBED_MAX_DIMENSION: i64 = 1568;
pub const VISION_RESIZE_TARGET_BYTES: i64 = 5 * 1024 * 1024;
pub const VIDEO_MAX_BASE64_BYTES: i64 = 50 * 1024 * 1024;
pub const VIDEO_SIZE_WARN_BYTES: i64 = 20 * 1024 * 1024;
/// `tools/vision_tools_history_budget.py::_DEFAULT_EMBED_TARGET_BYTES`.
pub const DEFAULT_EMBED_TARGET_BYTES: i64 = 256 * 1024;
/// `agent/video_gen_provider.py::VideoGenProvider.capabilities()` duration defaults.
pub const VIDEO_MIN_DURATION: i64 = 1;
pub const VIDEO_MAX_DURATION: i64 = 10;
/// `tools/tts_tool.py::_apply_call_overrides` speed clamp.
pub const TTS_SPEED_MIN: f64 = 0.25;
pub const TTS_SPEED_MAX: f64 = 4.0;
/// `tools/tts_command_provider.py::DEFAULT_COMMAND_TTS_OUTPUT_FORMAT`.
pub const TTS_COMMAND_DEFAULT_FORMAT: &str = "mp3";
/// `tools/tts_tool.py::OPUS_VOICE_PLATFORMS` (sorted).
pub const OPUS_VOICE_PLATFORMS: [&str; 5] = ["feishu", "matrix", "signal", "telegram", "whatsapp"];
/// `tools/tts_tool.py::_BUILTIN_DISPATCH` / `tools/tts_command_provider.py::BUILTIN_TTS_PROVIDERS` (sorted).
pub const BUILTIN_TTS_PROVIDERS: [&str; 11] = [
    "deepinfra",
    "edge",
    "elevenlabs",
    "gemini",
    "kittentts",
    "minimax",
    "mistral",
    "neutts",
    "openai",
    "piper",
    "xai",
];
/// `tools/vision_tools.py::_BILLING_HINTS` and the content-policy moderation hint.
pub const BILLING_HINTS: [&str; 5] = [
    "402",
    "insufficient",
    "payment required",
    "credits",
    "billing",
];
pub const CONTENT_POLICY_HINT: &str = "content_policy";
/// Redaction token used when an injected secret marker appears in an upstream diagnostic.
pub const REDACTED_MARKER: &str = "[redacted]";
/// Ordered checks a side-effecting media call performs before it reaches the seam.
pub const REQUIRED_CHECKS: [&str; 5] = [
    "validate",
    "select_provider",
    "check_limits",
    "backend_call",
    "serialize",
];
/// `rust/hermes_backend/src/tools.rs::NoMediaBackend` typed refusal suffix.
pub const NO_MEDIA_BACKEND_SUFFIX: &str =
    "no media backend configured; native media side effects are not implemented";

// --------------------------------------------------------------------------- #
// Python-defaulted scalar helpers (no panicking parse on a live path)
// --------------------------------------------------------------------------- #

fn s(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn b(raw: &Value, key: &str) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn i64v(raw: &Value, key: &str) -> i64 {
    raw.get(key)
        .and_then(Value::as_i64)
        .or_else(|| raw.get(key).and_then(Value::as_u64).map(|n| n as i64))
        .unwrap_or(0)
}

fn f64v(raw: &Value, key: &str) -> f64 {
    raw.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn strings(raw: &Value, key: &str) -> Vec<String> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn ints(raw: &Value, key: &str) -> Vec<i64> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default()
}

// --------------------------------------------------------------------------- #
// One injected fact bundle (no field is derived from the environment)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MediaFacts {
    #[serde(default)]
    pub tool: String,

    #[serde(default)]
    pub ps_configured_provider: String,
    #[serde(default)]
    pub ps_configured_model: String,
    #[serde(default)]
    pub ps_provider_default_model: String,
    #[serde(default)]
    pub ps_call_provider: String,
    #[serde(default)]
    pub ps_registered: bool,
    #[serde(default)]
    pub ps_available: bool,
    #[serde(default)]
    pub ps_fal_key: bool,
    #[serde(default)]
    pub ps_managed_gateway: bool,
    #[serde(default)]
    pub ps_managed_route: String,
    #[serde(default)]
    pub ps_known_model: bool,
    #[serde(default)]
    pub ps_builtin_tts: bool,
    #[serde(default)]
    pub ps_native_vision: bool,
    #[serde(default)]
    pub ps_aux_vision: bool,
    #[serde(default)]
    pub ps_main_provider: String,

    #[serde(default)]
    pub v_prompt: String,
    #[serde(default)]
    pub v_prompt_is_str: bool,
    #[serde(default)]
    pub v_aspect_ratio: String,
    #[serde(default)]
    pub v_valid_aspect: bool,
    #[serde(default)]
    pub v_sources: i64,
    #[serde(default)]
    pub v_edit_supported: bool,
    #[serde(default)]
    pub v_max_references: i64,
    #[serde(default)]
    pub v_region: Vec<i64>,
    #[serde(default)]
    pub v_url: String,
    #[serde(default)]
    pub v_operation_present: bool,
    #[serde(default)]
    pub v_video_url_present: bool,
    #[serde(default)]
    pub v_duration_raw: String,
    #[serde(default)]
    pub v_duration_is_bool: bool,
    #[serde(default)]
    pub v_text: String,
    #[serde(default)]
    pub v_voice_id: String,
    #[serde(default)]
    pub v_voice_id_valid: bool,
    #[serde(default)]
    pub v_speed: f64,
    #[serde(default)]
    pub v_find_voices: bool,
    #[serde(default)]
    pub v_media_url: String,

    #[serde(default)]
    pub l_inline_chars: i64,
    #[serde(default)]
    pub l_download_bytes: i64,
    #[serde(default)]
    pub l_base64_chars: i64,
    #[serde(default)]
    pub l_dimension_px: i64,
    #[serde(default)]
    pub l_duration: i64,
    #[serde(default)]
    pub l_min_duration: i64,
    #[serde(default)]
    pub l_max_duration: i64,
    #[serde(default)]
    pub l_tier: String,
    #[serde(default)]
    pub l_max_tier: String,
    #[serde(default)]
    pub l_upscale: bool,
    #[serde(default)]
    pub l_num_images: i64,
    #[serde(default)]
    pub l_max_images: i64,
    #[serde(default)]
    pub l_text_chars: i64,
    #[serde(default)]
    pub l_text_cap: i64,
    #[serde(default)]
    pub l_embed_target_bytes: i64,

    #[serde(default)]
    pub o_output_path: String,
    #[serde(default)]
    pub o_control_chars: bool,
    #[serde(default)]
    pub o_media_directive: bool,
    #[serde(default)]
    pub o_traversal: bool,
    #[serde(default)]
    pub o_protected: bool,
    #[serde(default)]
    pub o_symlink_escape: bool,
    #[serde(default)]
    pub o_absolute: bool,
    #[serde(default)]
    pub o_cache_root_parts: Vec<String>,
    #[serde(default)]
    pub o_target_parts: Vec<String>,
    #[serde(default)]
    pub o_platform: String,
    #[serde(default)]
    pub o_native_opus: bool,
    #[serde(default)]
    pub o_command_provider: bool,
    #[serde(default)]
    pub o_voice_opt_in: bool,
    #[serde(default)]
    pub o_command_ext: String,

    #[serde(default)]
    pub m_error_text: String,
    #[serde(default)]
    pub m_class: String,
    #[serde(default)]
    pub m_success: bool,
    #[serde(default)]
    pub m_empty: bool,
    #[serde(default)]
    pub m_secret_marker: String,

    #[serde(default)]
    pub b_seam_present: bool,
}

impl MediaFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            tool: s(raw, "tool"),
            ps_configured_provider: s(raw, "ps_configured_provider"),
            ps_configured_model: s(raw, "ps_configured_model"),
            ps_provider_default_model: s(raw, "ps_provider_default_model"),
            ps_call_provider: s(raw, "ps_call_provider"),
            ps_registered: b(raw, "ps_registered"),
            ps_available: b(raw, "ps_available"),
            ps_fal_key: b(raw, "ps_fal_key"),
            ps_managed_gateway: b(raw, "ps_managed_gateway"),
            ps_managed_route: s(raw, "ps_managed_route"),
            ps_known_model: b(raw, "ps_known_model"),
            ps_builtin_tts: b(raw, "ps_builtin_tts"),
            ps_native_vision: b(raw, "ps_native_vision"),
            ps_aux_vision: b(raw, "ps_aux_vision"),
            ps_main_provider: s(raw, "ps_main_provider"),
            v_prompt: s(raw, "v_prompt"),
            v_prompt_is_str: b(raw, "v_prompt_is_str"),
            v_aspect_ratio: s(raw, "v_aspect_ratio"),
            v_valid_aspect: b(raw, "v_valid_aspect"),
            v_sources: i64v(raw, "v_sources"),
            v_edit_supported: b(raw, "v_edit_supported"),
            v_max_references: i64v(raw, "v_max_references"),
            v_region: ints(raw, "v_region"),
            v_url: s(raw, "v_url"),
            v_operation_present: b(raw, "v_operation_present"),
            v_video_url_present: b(raw, "v_video_url_present"),
            v_duration_raw: s(raw, "v_duration_raw"),
            v_duration_is_bool: b(raw, "v_duration_is_bool"),
            v_text: s(raw, "v_text"),
            v_voice_id: s(raw, "v_voice_id"),
            v_voice_id_valid: b(raw, "v_voice_id_valid"),
            v_speed: f64v(raw, "v_speed"),
            v_find_voices: b(raw, "v_find_voices"),
            v_media_url: s(raw, "v_media_url"),
            l_inline_chars: i64v(raw, "l_inline_chars"),
            l_download_bytes: i64v(raw, "l_download_bytes"),
            l_base64_chars: i64v(raw, "l_base64_chars"),
            l_dimension_px: i64v(raw, "l_dimension_px"),
            l_duration: i64v(raw, "l_duration"),
            l_min_duration: i64v(raw, "l_min_duration"),
            l_max_duration: i64v(raw, "l_max_duration"),
            l_tier: s(raw, "l_tier"),
            l_max_tier: s(raw, "l_max_tier"),
            l_upscale: b(raw, "l_upscale"),
            l_num_images: i64v(raw, "l_num_images"),
            l_max_images: i64v(raw, "l_max_images"),
            l_text_chars: i64v(raw, "l_text_chars"),
            l_text_cap: i64v(raw, "l_text_cap"),
            l_embed_target_bytes: i64v(raw, "l_embed_target_bytes"),
            o_output_path: s(raw, "o_output_path"),
            o_control_chars: b(raw, "o_control_chars"),
            o_media_directive: b(raw, "o_media_directive"),
            o_traversal: b(raw, "o_traversal"),
            o_protected: b(raw, "o_protected"),
            o_symlink_escape: b(raw, "o_symlink_escape"),
            o_absolute: b(raw, "o_absolute"),
            o_cache_root_parts: strings(raw, "o_cache_root_parts"),
            o_target_parts: strings(raw, "o_target_parts"),
            o_platform: s(raw, "o_platform"),
            o_native_opus: b(raw, "o_native_opus"),
            o_command_provider: b(raw, "o_command_provider"),
            o_voice_opt_in: b(raw, "o_voice_opt_in"),
            o_command_ext: s(raw, "o_command_ext"),
            m_error_text: s(raw, "m_error_text"),
            m_class: s(raw, "m_class"),
            m_success: b(raw, "m_success"),
            m_empty: b(raw, "m_empty"),
            m_secret_marker: s(raw, "m_secret_marker"),
            b_seam_present: b(raw, "b_seam_present"),
        }
    }
}

// --------------------------------------------------------------------------- #
// Typed verdicts (`kind` is the serde internal tag; field order == Python dict order)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProviderVerdict {
    pub refusal: String,
    pub provider: String,
    pub model: String,
    pub route: String,
    pub model_from_config: bool,
    pub provider_from_call: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ValidationVerdict {
    pub refusal: String,
    pub normalized_prompt: String,
    pub normalized_aspect: String,
    pub source_count: i64,
    pub duration: i64,
    pub modality: String,
    pub accepted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LimitsVerdict {
    pub refusal: String,
    pub allowed: bool,
    pub resize_required: bool,
    pub clamped_duration: i64,
    pub effective_tier: String,
    pub effective_images: i64,
    pub chunked: bool,
    pub extra_cost: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OutputVerdict {
    pub refusal: String,
    pub accepted: bool,
    pub format: String,
    pub voice_compatible: bool,
    pub contained: bool,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModerationVerdict {
    pub refusal: String,
    pub moderated: bool,
    pub billing: bool,
    pub user_message: String,
    pub redacted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BackendSeamVerdict {
    pub refusal: String,
    pub proceed: bool,
    pub message: String,
    pub required_checks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MediaVerdict {
    Provider(ProviderVerdict),
    Validation(ValidationVerdict),
    Limits(LimitsVerdict),
    Output(OutputVerdict),
    Moderation(ModerationVerdict),
    BackendSeam(BackendSeamVerdict),
}

// --------------------------------------------------------------------------- #
// Pure decisions
// --------------------------------------------------------------------------- #

/// Plugin → managed model route → in-tree FAL for images; configured plugin only for video; fixed
/// xai for edit/extend; configured TTS provider (nous → openai); native-vs-aux for vision.
/// `ps_call_provider` is deliberately ignored: models do not choose backends.
pub fn provider_decision(facts: &MediaFacts) -> ProviderVerdict {
    let mut refusal = String::new();
    let mut provider = String::new();
    let mut model = String::new();
    let mut route = String::from("none");
    let configured = facts.ps_configured_provider.trim().to_ascii_lowercase();

    match facts.tool.as_str() {
        "image_generate" => {
            if !configured.is_empty() && !IN_TREE_IMAGE_PROVIDERS.contains(&configured.as_str()) {
                route = String::from("plugin");
                provider = configured.clone();
                if !facts.ps_registered {
                    refusal = String::from("provider_not_registered");
                } else if !facts.ps_available {
                    refusal = String::from("provider_unavailable");
                }
            } else if configured == NOUS_MANAGED_PROVIDER || configured.is_empty() {
                if facts.ps_managed_route == "portal" {
                    route = String::from("portal");
                    provider = String::from(NOUS_MANAGED_PROVIDER);
                    model = facts.ps_configured_model.clone();
                    if !facts.ps_managed_gateway {
                        refusal = String::from("provider_not_registered");
                    }
                } else if facts.ps_managed_route == "krea" && facts.ps_managed_gateway {
                    route = String::from("krea");
                    provider = String::from("krea");
                    model = facts.ps_configured_model.clone();
                }
            }
            if refusal.is_empty() && route == "none" {
                if !facts.ps_fal_key && !facts.ps_managed_gateway {
                    refusal = String::from("no_backend_configured");
                } else {
                    route = String::from("fal");
                    provider = String::from("fal");
                    model = if facts.ps_configured_model.is_empty() || !facts.ps_known_model {
                        String::from(FAL_DEFAULT_MODEL)
                    } else {
                        facts.ps_configured_model.clone()
                    };
                }
            }
        }
        "video_generate" => {
            if configured.is_empty() {
                refusal = String::from("no_provider_configured");
            } else {
                route = String::from("plugin");
                provider = configured.clone();
                if !facts.ps_registered {
                    refusal = String::from("provider_not_registered");
                } else if !facts.ps_available {
                    refusal = String::from("provider_unavailable");
                } else {
                    model = if facts.ps_configured_model.is_empty() {
                        facts.ps_provider_default_model.clone()
                    } else {
                        facts.ps_configured_model.clone()
                    };
                }
            }
        }
        "xai_video_edit" | "xai_video_extend" => {
            if configured != "xai" {
                refusal = String::from("provider_not_configured");
            } else if !facts.ps_available {
                refusal = String::from("provider_unavailable");
            } else {
                route = String::from("plugin");
                provider = String::from("xai");
                model = String::from("xai-imagine");
            }
        }
        "text_to_speech" => {
            provider = if configured.is_empty() {
                String::from(TTS_DEFAULT_PROVIDER)
            } else {
                configured.clone()
            };
            if provider == NOUS_MANAGED_PROVIDER {
                provider = String::from("openai");
            }
            route = if BUILTIN_TTS_PROVIDERS.contains(&provider.as_str()) {
                String::from("builtin")
            } else {
                String::from("plugin")
            };
            if route == "plugin" && !facts.ps_available {
                refusal = String::from("provider_unavailable");
            }
        }
        "vision_analyze" | "video_analyze" => {
            if facts.ps_native_vision {
                route = String::from("native");
                provider = facts.ps_main_provider.clone();
            } else if facts.ps_aux_vision {
                route = String::from("aux");
                provider = String::from("aux");
            } else {
                refusal = String::from("no_vision_backend");
            }
        }
        _ => {}
    }

    if !refusal.is_empty() {
        provider.clear();
        model.clear();
        route = String::from("none");
    }
    let model_from_config =
        !facts.ps_configured_model.is_empty() && model == facts.ps_configured_model;
    ProviderVerdict {
        refusal,
        provider,
        model,
        route,
        model_from_config,
        provider_from_call: false,
    }
}

fn coerce_duration(facts: &MediaFacts, tool: &str) -> i64 {
    let raw = facts.v_duration_raw.trim();
    if raw.is_empty() {
        return 0;
    }
    if facts.v_duration_is_bool {
        // xai_video_tools._coerce_int rejects bool; video_generation_tool._coerce_int accepts it.
        if tool.starts_with("xai_") {
            return 0;
        }
        return if raw.eq_ignore_ascii_case("true") {
            1
        } else {
            0
        };
    }
    raw.parse::<i64>().unwrap_or(0)
}

/// Prompt/source/URL/region/voice validation. Reference counts are clamped (never refused);
/// an edit requested of a text-only model is refused rather than silently dropping the source.
pub fn validation_decision(facts: &MediaFacts) -> ValidationVerdict {
    let tool = facts.tool.as_str();
    let mut refusal = String::new();
    let prompt = facts.v_prompt.trim().to_owned();
    let default_aspect = if tool == "video_generate" {
        VIDEO_DEFAULT_ASPECT_RATIO
    } else {
        FAL_DEFAULT_ASPECT_RATIO
    };
    let mut aspect = facts.v_aspect_ratio.trim().to_ascii_lowercase();
    if aspect.is_empty() || !facts.v_valid_aspect {
        aspect = String::from(default_aspect);
    }
    let mut sources = facts.v_sources.max(0);
    let duration = coerce_duration(facts, tool);
    let mut modality = String::from("text");

    match tool {
        "image_generate" => {
            if !facts.v_prompt_is_str || prompt.is_empty() {
                refusal = String::from("prompt_required");
            } else if facts.v_max_references > 0 && sources > facts.v_max_references {
                sources = facts.v_max_references;
            }
            if refusal.is_empty() && sources > 0 && !facts.v_edit_supported {
                refusal = String::from("modality_unsupported");
            }
            if sources > 0 {
                modality = String::from("image");
            }
        }
        "video_generate" | "xai_video_edit" | "xai_video_extend" => {
            if prompt.is_empty() {
                refusal = String::from("prompt_required");
            } else if tool == "video_generate"
                && (facts.v_operation_present || facts.v_video_url_present)
            {
                refusal = String::from("edit_extend_not_supported");
            } else if tool.starts_with("xai_") {
                let url = facts.v_url.trim().to_ascii_lowercase();
                if !url.starts_with("http://") && !url.starts_with("https://") {
                    refusal = String::from("public_https_url_required");
                }
            }
            if refusal.is_empty() && tool.starts_with("xai_") {
                modality = String::from("image");
            }
        }
        "text_to_speech" => {
            if !facts.v_find_voices && facts.v_text.trim().is_empty() {
                refusal = String::from("text_required");
            } else if !facts.v_voice_id.is_empty() && !facts.v_voice_id_valid {
                refusal = String::from("invalid_voice_id");
            }
        }
        "vision_analyze" | "video_analyze" => {
            if facts.v_media_url.trim().is_empty() {
                refusal = String::from("media_url_required");
            } else if tool == "vision_analyze"
                && !facts.v_region.is_empty()
                && facts.v_region.len() != 4
            {
                refusal = String::from("invalid_region");
            }
        }
        _ => {}
    }

    if !refusal.is_empty() {
        sources = 0;
        modality = String::from("none");
    }
    let accepted = refusal.is_empty();
    ValidationVerdict {
        refusal,
        normalized_prompt: prompt,
        normalized_aspect: aspect,
        source_count: sources,
        duration,
        modality,
        accepted,
    }
}

fn tier_rank(tier: &str) -> i64 {
    match tier.trim().to_ascii_lowercase().as_str() {
        "low" | "" => 0,
        "1k" | "medium" => 1,
        "2k" | "high" => 2,
        "4k" => 3,
        _ => 4,
    }
}

fn base64_cap(tool: &str) -> i64 {
    if tool == "video_analyze" {
        VIDEO_MAX_BASE64_BYTES
    } else if tool == "vision_analyze" {
        VISION_MAX_BASE64_BYTES
    } else {
        0
    }
}

/// Ordered fail-closed caps: inline body → download → base64 payload → cost tier. Sizes at the cap
/// are allowed (Python compares strictly greater); over-budget history embeds request a resize.
pub fn limits_decision(facts: &MediaFacts) -> LimitsVerdict {
    let mut refusal = String::new();
    let cap = base64_cap(&facts.tool);
    if facts.l_inline_chars > FAL_INLINE_BUDGET {
        refusal = String::from("inline_budget_exceeded");
    } else if facts.l_download_bytes > VISION_MAX_DOWNLOAD_BYTES {
        refusal = String::from("download_too_large");
    } else if cap > 0 && facts.l_base64_chars > cap {
        refusal = String::from("payload_too_large");
    } else if tier_rank(&facts.l_tier) > tier_rank(&facts.l_max_tier) {
        refusal = String::from("cost_cap_exceeded");
    }

    let min_duration = if facts.l_min_duration > 0 {
        facts.l_min_duration
    } else {
        VIDEO_MIN_DURATION
    };
    let max_duration = if facts.l_max_duration > 0 {
        facts.l_max_duration
    } else {
        VIDEO_MAX_DURATION
    };
    let requested = if facts.l_duration > 0 {
        facts.l_duration
    } else {
        min_duration
    };
    let clamped_duration = requested.clamp(min_duration, max_duration);
    let tier = facts.l_tier.trim().to_ascii_lowercase();
    let effective_tier = if tier.is_empty() {
        String::from("default")
    } else {
        tier
    };
    let embed_target = if facts.l_embed_target_bytes > 0 {
        facts.l_embed_target_bytes
    } else {
        DEFAULT_EMBED_TARGET_BYTES
    };
    let resize_required = refusal.is_empty()
        && (facts.l_dimension_px > VISION_EMBED_MAX_DIMENSION
            || facts.l_base64_chars > embed_target);
    let chunked =
        refusal.is_empty() && facts.l_text_cap > 0 && facts.l_text_chars > facts.l_text_cap;
    let extra_cost = facts.l_upscale || tier_rank(&effective_tier) > 1;
    let effective_images = facts.l_num_images.clamp(1, facts.l_max_images.max(1));

    let limits_allowed = refusal.is_empty();
    LimitsVerdict {
        refusal,
        allowed: limits_allowed,
        resize_required,
        clamped_duration,
        effective_tier,
        effective_images,
        chunked,
        extra_cost,
    }
}

/// TTS output path containment. The MEDIA: directive check precedes traversal so a forged
/// attachment in a filename can never be echoed into the tool result's error text.
pub fn output_decision(facts: &MediaFacts) -> OutputVerdict {
    let refusal = if facts.o_control_chars {
        "control_chars"
    } else if facts.o_media_directive {
        "media_directive"
    } else if facts.o_traversal {
        "traversal"
    } else if facts.o_protected {
        "protected_path"
    } else {
        ""
    };
    if !refusal.is_empty() {
        return OutputVerdict {
            refusal: refusal.to_owned(),
            accepted: false,
            format: String::new(),
            voice_compatible: false,
            contained: false,
            path: String::new(),
        };
    }
    let platform = facts.o_platform.trim().to_ascii_lowercase();
    let want_opus = OPUS_VOICE_PLATFORMS.contains(&platform.as_str());
    let format = if facts.o_command_provider {
        let ext = facts.o_command_ext.trim().to_ascii_lowercase();
        if ext.is_empty() {
            String::from(TTS_COMMAND_DEFAULT_FORMAT)
        } else {
            ext
        }
    } else if want_opus && facts.o_native_opus {
        String::from("ogg")
    } else {
        String::from("mp3")
    };
    let voice_compatible = if facts.o_command_provider || !facts.o_native_opus {
        facts.o_voice_opt_in
    } else {
        want_opus && format == "ogg"
    };
    let root = &facts.o_cache_root_parts;
    let parts = &facts.o_target_parts;
    let contained = !root.is_empty()
        && facts.o_absolute
        && !facts.o_symlink_escape
        && parts.len() >= root.len()
        && parts[..root.len()] == root[..];
    OutputVerdict {
        refusal: String::new(),
        accepted: true,
        format,
        voice_compatible,
        contained,
        path: facts.o_output_path.clone(),
    }
}

/// Upstream error classification with a no-secret-in-diagnostics floor: an injected secret
/// marker is replaced before any text can reach the model.
pub fn moderation_decision(facts: &MediaFacts) -> ModerationVerdict {
    let mut message = facts.m_error_text.clone();
    let mut redacted = false;
    let marker = facts.m_secret_marker.as_str();
    if !marker.is_empty() && message.contains(marker) {
        message = message.replace(marker, REDACTED_MARKER);
        redacted = true;
    }
    let class = facts.m_class.trim().to_ascii_lowercase();
    let moderated = class == "content_policy" || class == "moderation";
    let billing = BILLING_HINTS.iter().any(|hint| class.contains(*hint)) || class == "billing";
    let refusal = if billing {
        "insufficient_credits"
    } else if class == "capability" {
        "unsupported_modality"
    } else if class == "size" {
        "media_too_large"
    } else if moderated {
        "moderated"
    } else if facts.m_empty {
        "empty_result"
    } else if !facts.m_success {
        "upstream_error"
    } else {
        ""
    };
    let user_message = if message.is_empty() {
        refusal.to_owned()
    } else {
        message
    };
    ModerationVerdict {
        refusal: refusal.to_owned(),
        moderated,
        billing,
        user_message,
        redacted,
    }
}

/// Fail-closed side effects: without the media backend seam, no generation/search call happens.
pub fn backend_seam_decision(facts: &MediaFacts) -> BackendSeamVerdict {
    let mut required_checks = Vec::new();
    if facts.b_seam_present {
        for check in REQUIRED_CHECKS {
            required_checks.push(check.to_owned());
        }
        return BackendSeamVerdict {
            refusal: String::new(),
            proceed: true,
            message: String::new(),
            required_checks,
        };
    }
    required_checks.push(String::from("refuse"));
    BackendSeamVerdict {
        refusal: String::from("no_media_backend"),
        proceed: false,
        message: format!("{}: {}", facts.tool, NO_MEDIA_BACKEND_SUFFIX),
        required_checks,
    }
}

/// One kind → one verdict. `None` for an unknown kind (the caller rejects it).
pub fn decide(facts: &MediaFacts, kind: &str) -> Option<MediaVerdict> {
    match kind {
        "provider" => Some(MediaVerdict::Provider(provider_decision(facts))),
        "validation" => Some(MediaVerdict::Validation(validation_decision(facts))),
        "limits" => Some(MediaVerdict::Limits(limits_decision(facts))),
        "output" => Some(MediaVerdict::Output(output_decision(facts))),
        "moderation" => Some(MediaVerdict::Moderation(moderation_decision(facts))),
        "backend_seam" => Some(MediaVerdict::BackendSeam(backend_seam_decision(facts))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn facts_with(overrides: Value) -> MediaFacts {
        let mut base = json!({
            "tool": "image_generate",
            "v_prompt": "a red kite",
            "v_prompt_is_str": true,
            "v_sources": 0,
            "v_valid_aspect": true,
            "b_seam_present": true,
            "ps_fal_key": true,
            "ps_known_model": true,
            "m_success": true,
            "l_min_duration": VIDEO_MIN_DURATION,
            "l_max_duration": VIDEO_MAX_DURATION,
            "l_embed_target_bytes": DEFAULT_EMBED_TARGET_BYTES,
            "o_absolute": true,
            "o_cache_root_parts": ["home", "cache", "audio"],
            "o_target_parts": ["home", "cache", "audio", "tts_1.mp3"],
        })
        .as_object()
        .expect("object")
        .clone();
        for (key, value) in overrides.as_object().expect("object") {
            base.insert(key.clone(), value.clone());
        }
        MediaFacts::from_value(&Value::Object(base))
    }

    #[test]
    fn image_provider_falls_back_to_fal_and_ignores_call_provider() {
        let f = facts_with(json!({"ps_call_provider": "openai"}));
        let verdict = provider_decision(&f);
        assert_eq!(verdict.provider, "fal");
        assert_eq!(verdict.model, FAL_DEFAULT_MODEL);
        assert!(!verdict.provider_from_call);
        let unknown =
            facts_with(json!({"ps_configured_model": "no/such/model", "ps_known_model": false}));
        assert_eq!(provider_decision(&unknown).model, FAL_DEFAULT_MODEL);
    }

    #[test]
    fn no_backend_configured_fails_closed() {
        let f = facts_with(json!({"ps_fal_key": false, "ps_managed_gateway": false}));
        assert_eq!(provider_decision(&f).refusal, "no_backend_configured");
        assert_eq!(provider_decision(&f).provider, "");
    }

    #[test]
    fn missing_seam_refuses_every_side_effect() {
        let f = facts_with(json!({"b_seam_present": false}));
        let verdict = backend_seam_decision(&f);
        assert!(!verdict.proceed);
        assert_eq!(verdict.refusal, "no_media_backend");
        assert_eq!(
            verdict.message,
            "image_generate: no media backend configured; native media side effects are not implemented"
        );
        assert_eq!(verdict.required_checks, vec!["refuse"]);
    }

    #[test]
    fn diagnostics_never_carry_a_secret_marker() {
        let f = facts_with(json!({
            "m_error_text": "FAL_KEY=sk-abc123 rejected the job",
            "m_secret_marker": "FAL_KEY=sk-abc123",
            "m_success": false,
        }));
        let verdict = moderation_decision(&f);
        assert!(verdict.redacted);
        assert!(!verdict.user_message.contains("sk-abc123"));
        assert_eq!(verdict.refusal, "upstream_error");
    }

    #[test]
    fn media_directive_beats_traversal_and_protected_paths() {
        let f = facts_with(
            json!({"o_media_directive": true, "o_traversal": true, "o_protected": true}),
        );
        assert_eq!(output_decision(&f).refusal, "media_directive");
        let clean = facts_with(json!({}));
        let verdict = output_decision(&clean);
        assert!(verdict.accepted && verdict.contained);
        assert_eq!(verdict.format, "mp3");
    }

    #[test]
    fn cost_cap_and_bool_duration_are_deterministic() {
        let f = facts_with(json!({"l_tier": "4k", "l_max_tier": "1k"}));
        assert_eq!(limits_decision(&f).refusal, "cost_cap_exceeded");
        let bounded = facts_with(json!({"l_duration": 99, "l_max_duration": 10}));
        assert_eq!(limits_decision(&bounded).clamped_duration, 10);
        let xai = facts_with(json!({
            "tool": "xai_video_extend",
            "v_duration_raw": "true",
            "v_duration_is_bool": true,
        }));
        assert_eq!(validation_decision(&xai).duration, 0);
        let video = facts_with(json!({
            "tool": "video_generate",
            "v_duration_raw": "true",
            "v_duration_is_bool": true,
        }));
        assert_eq!(validation_decision(&video).duration, 1);
    }

    #[test]
    fn unknown_kind_is_rejected() {
        assert!(decide(&MediaFacts::default(), "not_a_kind").is_none());
    }
}
