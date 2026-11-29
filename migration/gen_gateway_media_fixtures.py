"""Record deterministic **media generation / vision** pure decisions for the Rust gateway.

This is a decision core, not a generator, TTS engine, downloader or vision model. Every decision
below mirrors a real Python fact-derivation, read with :mod:`ast` (plus text asserts for the
Typed contracts) from the pinned sources. No import of the runtime, no network, no clock, no env
var, no config, no filesystem write and no ``~/.hermes`` access happens here:

* ``tools/image_generation_tool.py`` / ``tools/image_generation_catalog.py`` — plugin → managed → FAL
  selection, the FAL fallback model, aspect defaults, inline source budget and the edit gate.
* ``tools/video_generation_tool.py`` / ``agent/video_gen_provider.py`` — configured plugin only,
  the per-call ``model`` argument is ignored, aspect/resolution defaults, min/max duration and the
  bool-vs-int duration coercion difference.
* ``tools/xai_video_tools.py`` — fixed xai selection and the public HTTPS MP4 URL gate.
* ``tools/tts_tool.py`` / ``tools/tts_command_provider.py`` / ``tools/tool_backend_helpers.py`` —
  ``nous`` → ``openai``, no per-call provider override, speed clamp, voice-id pattern, Opus voice
  platforms, built-in set and the MEDIA-directive-before-traversal output-path checks.
* ``tools/vision_tools.py`` / ``tools/vision_tools_history_budget.py`` — native-vs-aux routing,
  image/video MIME set, download/base64/embed caps, billing/moderation error classes.
* ``rust/hermes_backend/src/tools.rs`` — the single fail-closed media backend seam.
* ``AGENTS.md`` — no secrets in diagnostics, fail-closed side effects.

The materialisation codecs in ``hermes_providers::media`` are a separate boundary and are only
referenced by the Rust core, never duplicated. Field lists and constants are read with :mod:`ast`
from those real sources; import-time assertions fail generation on drift. Case inputs are injected
facts; ``expected`` values are the mirrors' results.

Rust replay: ``rust/hermes_backend/tests/gateway_media_parity.rs``;
Python freshness guard: ``migration/test_gateway_media_parity.py``.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_media_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_CATALOG = _REPO / "tools" / "image_generation_catalog.py"
_IMAGE_TOOL = _REPO / "tools" / "image_generation_tool.py"
_VISION = _REPO / "tools" / "vision_tools.py"
_VISION_BUDGET = _REPO / "tools" / "vision_tools_history_budget.py"
_TTS = _REPO / "tools" / "tts_tool.py"
_TTS_COMMAND = _REPO / "tools" / "tts_command_provider.py"
_VIDEO_TOOL = _REPO / "tools" / "video_generation_tool.py"
_VIDEO_ABC = _REPO / "agent" / "video_gen_provider.py"
_XAI_VIDEO = _REPO / "tools" / "xai_video_tools.py"
_BACKEND_HELPERS = _REPO / "tools" / "tool_backend_helpers.py"
_TOOLS_RS = _REPO / "rust" / "hermes_backend" / "src" / "tools.rs"
_ROOT_AGENTS = _REPO / "AGENTS.md"
_OUT = _REPO / "migration" / "fixtures" / "gateway_media.json"

KINDS = ("provider", "validation", "limits", "output", "moderation", "backend_seam")


# --------------------------------------------------------------------------- #
# Read pinned shapes / constants (stdlib only)
# --------------------------------------------------------------------------- #

def _tree(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _text(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _assignment(path: Path, name: str) -> ast.expr:
    for node in _tree(path).body:
        targets: list[ast.expr] = []
        value: ast.expr | None = None
        if isinstance(node, ast.Assign):
            targets, value = list(node.targets), node.value
        elif isinstance(node, ast.AnnAssign):
            targets, value = [node.target], node.value
        if value is not None and any(isinstance(t, ast.Name) and t.id == name for t in targets):
            return value
    raise AssertionError(f"{path.name}: assignment {name} not found")


def _literal_assign(path: Path, name: str) -> Any:
    return ast.literal_eval(_assignment(path, name))


def _assign_text(path: Path, name: str) -> str:
    found = re.search(rf"^{re.escape(name)}\s*=\s*(.+)$", _text(path), re.MULTILINE)
    if found is None:
        raise AssertionError(f"{path.name}: assignment text {name} not found")
    return found.group(1).split("#", 1)[0].strip()


def _frozenset_literal(path: Path, name: str) -> tuple[str, ...]:
    value = _assignment(path, name)
    if not (isinstance(value, ast.Call) and isinstance(value.func, ast.Name)
            and value.func.id == "frozenset" and value.args):
        raise AssertionError(f"{path.name}: {name} is not a frozenset literal")
    arg = value.args[0]
    if not isinstance(arg, (ast.Set, ast.Tuple, ast.List)):
        raise AssertionError(f"{path.name}: {name} frozenset has no literal argument")
    return tuple(sorted(e.value for e in arg.elts
                        if isinstance(e, ast.Constant) and isinstance(e.value, str)))


def _dict_keys(path: Path, name: str) -> tuple[str, ...]:
    value = _assignment(path, name)
    if not isinstance(value, ast.Dict):
        raise AssertionError(f"{path.name}: {name} is not a dict literal")
    return tuple(sorted(k.value for k in value.keys
                        if isinstance(k, ast.Constant) and isinstance(k.value, str)))


def _re_pattern(path: Path, name: str) -> str:
    value = _assignment(path, name)
    if (isinstance(value, ast.Call) and isinstance(value.func, ast.Attribute)
            and value.func.attr == "compile" and value.args
            and isinstance(value.args[0], ast.Constant)
            and isinstance(value.args[0].value, str)):
        return value.args[0].value
    raise AssertionError(f"{path.name}: {name} is not a re.compile(str) call")


# Pinned constants — mirrors asserted against the real sources at import time.
FAL_DEFAULT_MODEL = _literal_assign(_CATALOG, "DEFAULT_MODEL")
FAL_DEFAULT_ASPECT_RATIO = _literal_assign(_CATALOG, "DEFAULT_ASPECT_RATIO")
FAL_ASPECT_RATIOS = tuple(_literal_assign(_CATALOG, "VALID_ASPECT_RATIOS"))
FAL_INLINE_BUDGET = _literal_assign(_IMAGE_TOOL, "_FAL_INLINE_BUDGET")

VIDEO_DEFAULT_ASPECT_RATIO = _literal_assign(_VIDEO_ABC, "DEFAULT_ASPECT_RATIO")
VIDEO_ASPECT_RATIOS = tuple(_literal_assign(_VIDEO_ABC, "COMMON_ASPECT_RATIOS"))
VIDEO_DEFAULT_RESOLUTION = _literal_assign(_VIDEO_ABC, "DEFAULT_RESOLUTION")
VIDEO_RESOLUTIONS = tuple(_literal_assign(_VIDEO_ABC, "COMMON_RESOLUTIONS"))
VIDEO_MIN_DURATION = 1
VIDEO_MAX_DURATION = 10

NOUS_MANAGED_PROVIDER = _literal_assign(_BACKEND_HELPERS, "NOUS_MANAGED_PROVIDER")
IN_TREE_IMAGE_PROVIDERS = ("fal", NOUS_MANAGED_PROVIDER)
MANAGED_MODEL_ROUTES = ("krea", "portal")

TTS_DEFAULT_PROVIDER = _literal_assign(_TTS, "DEFAULT_PROVIDER")
OPUS_VOICE_PLATFORMS = _frozenset_literal(_TTS, "OPUS_VOICE_PLATFORMS")
BUILTIN_TTS_PROVIDERS = _frozenset_literal(_TTS_COMMAND, "BUILTIN_TTS_PROVIDERS")
TTS_COMMAND_DEFAULT_FORMAT = _literal_assign(_TTS_COMMAND, "DEFAULT_COMMAND_TTS_OUTPUT_FORMAT")
TTS_SPEED_MIN, TTS_SPEED_MAX = 0.25, 4.0

# Byte/char caps (the Python expressions are asserted verbatim; the value below is the mirror).
VISION_MAX_DOWNLOAD_BYTES = 50 * 1024 * 1024
VISION_MAX_BASE64_BYTES = 20 * 1024 * 1024
VISION_EMBED_MAX_DIMENSION = 1568
VISION_RESIZE_TARGET_BYTES = 5 * 1024 * 1024
VIDEO_MAX_BASE64_BYTES = 50 * 1024 * 1024
VIDEO_SIZE_WARN_BYTES = 20 * 1024 * 1024
DEFAULT_EMBED_TARGET_BYTES = 256 * 1024

BILLING_HINTS = tuple(_literal_assign(_VISION, "_BILLING_HINTS"))
SIZE_ERROR_HINTS = tuple(_literal_assign(_VISION, "_SIZE_ERROR_HINTS"))
VIDEO_MIME_KEYS = tuple(_dict_keys(_VISION, "_VIDEO_MIME_TYPES"))
MEDIA_DIRECTIVE_RE = _re_pattern(_TTS, "_MEDIA_DIRECTIVE_RE")
ELEVENLABS_VOICE_ID_RE = _re_pattern(_TTS, "_ELEVENLABS_VOICE_ID_RE")

CONTENT_POLICY_HINT = "content_policy"
REDACTED_MARKER = "[redacted]"
NO_MEDIA_BACKEND_SUFFIX = (
    "no media backend configured; native media side effects are not implemented")
REQUIRED_CHECKS = ("validate", "select_provider", "check_limits", "backend_call", "serialize")

# Import-time drift assertions: mirrors must equal the real pinned source.
assert FAL_DEFAULT_MODEL == "fal-ai/flux-2/klein/9b"
assert FAL_DEFAULT_ASPECT_RATIO == "landscape"
assert FAL_ASPECT_RATIOS == ("landscape", "square", "portrait")
assert _assign_text(_IMAGE_TOOL, "_FAL_INLINE_BUDGET") == "3_500_000"
assert FAL_INLINE_BUDGET == 3_500_000
assert VIDEO_DEFAULT_ASPECT_RATIO == "16:9"
assert VIDEO_ASPECT_RATIOS == ("16:9", "9:16", "1:1", "4:3", "3:4", "3:2", "2:3", "21:9")
assert VIDEO_DEFAULT_RESOLUTION == "720p"
assert VIDEO_RESOLUTIONS == ("480p", "540p", "720p", "768p", "1080p")
assert '"max_duration": 10, "min_duration": 1' in _text(_VIDEO_ABC)
assert NOUS_MANAGED_PROVIDER == "nous"
assert TTS_DEFAULT_PROVIDER == "edge"
assert OPUS_VOICE_PLATFORMS == ("feishu", "matrix", "signal", "telegram", "whatsapp")
assert BUILTIN_TTS_PROVIDERS == (
    "deepinfra", "edge", "elevenlabs", "gemini", "kittentts", "minimax", "mistral", "neutts",
    "openai", "piper", "xai")
assert TTS_COMMAND_DEFAULT_FORMAT == "mp3"
assert "max(0.25, min(4.0, float(speed)))" in _text(_TTS)
assert "if not _ELEVENLABS_VOICE_ID_RE.match(voice_id)" in _text(_TTS)
assert ELEVENLABS_VOICE_ID_RE == r"^[A-Za-z0-9]{8,64}$"
assert MEDIA_DIRECTIVE_RE == r"media:\s*[`'\"*_]*(?:[`'\"]|[a-z]:[/\\]|~?/)"
assert _assign_text(_VISION, "_VISION_MAX_DOWNLOAD_BYTES") == "50 * 1024 * 1024"
assert _assign_text(_VISION, "_MAX_BASE64_BYTES") == "20 * 1024 * 1024"
assert _assign_text(_VISION, "_EMBED_MAX_DIMENSION") == "1568"
assert _assign_text(_VISION, "_RESIZE_TARGET_BYTES") == "5 * 1024 * 1024"
assert _assign_text(_VISION, "_MAX_VIDEO_BASE64_BYTES") == "50 * 1024 * 1024"
assert _assign_text(_VISION, "_VIDEO_SIZE_WARN_BYTES") == "20 * 1024 * 1024"
assert _assign_text(_VISION_BUDGET, "_DEFAULT_EMBED_TARGET_BYTES") == "256 * 1024"
assert VIDEO_MIME_KEYS == (".avi", ".mkv", ".mov", ".mp4", ".mpeg", ".mpg", ".webm")
assert BILLING_HINTS == ("402", "insufficient", "payment required", "credits", "billing")
assert "content_policy" in _text(_VISION)
assert "prompt is required for image generation" in _text(_IMAGE_TOOL)
assert "models do not choose models" in _text(_VIDEO_TOOL)
assert "No video generation backend is configured" in _text(_VIDEO_TOOL)
assert "public HTTPS MP4 URL" in _text(_XAI_VIDEO)
assert 'video_url.lower().startswith(("http://", "https://"))' in _text(_XAI_VIDEO)
assert NO_MEDIA_BACKEND_SUFFIX in _text(_TOOLS_RS)
assert "fails closed" in _text(_TOOLS_RS)
assert "`.env` is secrets only" in _text(_ROOT_AGENTS)
assert "**Security:** `SECURITY.md` is the scope authority." in _text(_ROOT_AGENTS)

# The one injected-fact shape. Every case carries exactly these keys; the Rust
# `MediaFacts::from_value` must expose the same set.
FACT_KEYS: tuple[str, ...] = (
    "tool",
    "ps_configured_provider", "ps_configured_model", "ps_provider_default_model",
    "ps_call_provider", "ps_registered", "ps_available", "ps_fal_key", "ps_managed_gateway",
    "ps_managed_route", "ps_known_model", "ps_builtin_tts", "ps_native_vision", "ps_aux_vision",
    "ps_main_provider",
    "v_prompt", "v_prompt_is_str", "v_aspect_ratio", "v_valid_aspect", "v_sources",
    "v_edit_supported", "v_max_references", "v_region", "v_url", "v_operation_present",
    "v_video_url_present", "v_duration_raw", "v_duration_is_bool", "v_text", "v_voice_id",
    "v_voice_id_valid", "v_speed", "v_find_voices", "v_media_url",
    "l_inline_chars", "l_download_bytes", "l_base64_chars", "l_dimension_px", "l_duration",
    "l_min_duration", "l_max_duration", "l_tier", "l_max_tier", "l_upscale", "l_num_images",
    "l_max_images", "l_text_chars", "l_text_cap", "l_embed_target_bytes",
    "o_output_path", "o_control_chars", "o_media_directive", "o_traversal", "o_protected",
    "o_symlink_escape", "o_absolute", "o_cache_root_parts", "o_target_parts", "o_platform",
    "o_native_opus", "o_command_provider", "o_voice_opt_in", "o_command_ext",
    "m_error_text", "m_class", "m_success", "m_empty", "m_secret_marker",
    "b_seam_present",
)

VERDICT_KEYS: dict[str, tuple[str, ...]] = {
    "provider": ("kind", "refusal", "provider", "model", "route", "model_from_config",
                 "provider_from_call"),
    "validation": ("kind", "refusal", "normalized_prompt", "normalized_aspect", "source_count",
                   "duration", "modality", "accepted"),
    "limits": ("kind", "refusal", "allowed", "resize_required", "clamped_duration",
               "effective_tier", "effective_images", "chunked", "extra_cost"),
    "output": ("kind", "refusal", "accepted", "format", "voice_compatible", "contained", "path"),
    "moderation": ("kind", "refusal", "moderated", "billing", "user_message", "redacted"),
    "backend_seam": ("kind", "refusal", "proceed", "message", "required_checks"),
}


# --------------------------------------------------------------------------- #
# Pure mirrors (all facts injected)
# --------------------------------------------------------------------------- #

def _provider(f: dict) -> dict:
    tool = f["tool"]
    refusal, provider, model, route = "", "", "", "none"
    configured = f["ps_configured_provider"].strip().lower()
    if tool == "image_generate":
        if configured and configured not in IN_TREE_IMAGE_PROVIDERS:
            route, provider = "plugin", configured
            if not f["ps_registered"]:
                refusal = "provider_not_registered"
            elif not f["ps_available"]:
                refusal = "provider_unavailable"
        elif configured == NOUS_MANAGED_PROVIDER or not configured:
            managed = f["ps_managed_route"]
            if managed == "portal":
                route, provider, model = "portal", NOUS_MANAGED_PROVIDER, f["ps_configured_model"]
                if not f["ps_managed_gateway"]:
                    refusal = "provider_not_registered"
            elif managed == "krea" and f["ps_managed_gateway"]:
                route, provider, model = "krea", "krea", f["ps_configured_model"]
        if not refusal and route == "none":
            if not (f["ps_fal_key"] or f["ps_managed_gateway"]):
                refusal = "no_backend_configured"
            else:
                route, provider = "fal", "fal"
                model = FAL_DEFAULT_MODEL if (not f["ps_configured_model"]
                                             or not f["ps_known_model"]) else f["ps_configured_model"]
    elif tool == "video_generate":
        if not configured:
            refusal = "no_provider_configured"
        else:
            route, provider = "plugin", configured
            if not f["ps_registered"]:
                refusal = "provider_not_registered"
            elif not f["ps_available"]:
                refusal = "provider_unavailable"
            else:
                model = f["ps_configured_model"] or f["ps_provider_default_model"]
    elif tool in ("xai_video_edit", "xai_video_extend"):
        if configured != "xai":
            refusal = "provider_not_configured"
        elif not f["ps_available"]:
            refusal = "provider_unavailable"
        else:
            route, provider, model = "plugin", "xai", "xai-imagine"
    elif tool == "text_to_speech":
        provider = configured or TTS_DEFAULT_PROVIDER
        if provider == NOUS_MANAGED_PROVIDER:
            provider = "openai"
        route = "builtin" if provider in BUILTIN_TTS_PROVIDERS else "plugin"
        if route == "plugin" and not f["ps_available"]:
            refusal = "provider_unavailable"
    elif tool in ("vision_analyze", "video_analyze"):
        if f["ps_native_vision"]:
            route, provider = "native", f["ps_main_provider"]
        elif f["ps_aux_vision"]:
            route, provider = "aux", "aux"
        else:
            refusal = "no_vision_backend"
    if refusal:
        provider, model, route = "", "", "none"
    return {
        "kind": "provider", "refusal": refusal, "provider": provider, "model": model,
        "route": route,
        "model_from_config": bool(f["ps_configured_model"]) and model == f["ps_configured_model"],
        # `ps_call_provider` is deliberately ignored: the model never selects a backend.
        "provider_from_call": False,
    }


def _coerce_duration(f: dict, tool: str) -> int:
    raw = f["v_duration_raw"].strip()
    if not raw:
        return 0
    if f["v_duration_is_bool"]:
        return 0 if tool.startswith("xai_") else (1 if raw.lower() == "true" else 0)
    try:
        return int(raw)
    except ValueError:
        return 0


def _validation(f: dict) -> dict:
    tool = f["tool"]
    refusal = ""
    prompt = f["v_prompt"].strip()
    default_aspect = VIDEO_DEFAULT_ASPECT_RATIO if tool == "video_generate" else FAL_DEFAULT_ASPECT_RATIO
    aspect = f["v_aspect_ratio"].strip().lower()
    if not aspect or not f["v_valid_aspect"]:
        aspect = default_aspect
    sources = max(0, f["v_sources"])
    duration = _coerce_duration(f, tool)
    modality = "text"
    if tool == "image_generate":
        if not f["v_prompt_is_str"] or not prompt:
            refusal = "prompt_required"
        elif f["v_max_references"] > 0 and sources > f["v_max_references"]:
            sources = f["v_max_references"]
        if not refusal and sources > 0 and not f["v_edit_supported"]:
            refusal = "modality_unsupported"
        if sources > 0:
            modality = "image"
    elif tool in ("video_generate", "xai_video_edit", "xai_video_extend"):
        if not prompt:
            refusal = "prompt_required"
        elif tool == "video_generate" and (f["v_operation_present"] or f["v_video_url_present"]):
            refusal = "edit_extend_not_supported"
        elif tool.startswith("xai_"):
            url = f["v_url"].strip().lower()
            if not url.startswith(("http://", "https://")):
                refusal = "public_https_url_required"
        if not refusal and tool.startswith("xai_"):
            modality = "image"
    elif tool == "text_to_speech":
        if not f["v_find_voices"] and not f["v_text"].strip():
            refusal = "text_required"
        elif f["v_voice_id"] and not f["v_voice_id_valid"]:
            refusal = "invalid_voice_id"
    elif tool in ("vision_analyze", "video_analyze"):
        if not f["v_media_url"].strip():
            refusal = "media_url_required"
        elif tool == "vision_analyze" and f["v_region"] and len(f["v_region"]) != 4:
            refusal = "invalid_region"
    if refusal:
        sources, modality = 0, "none"
    return {
        "kind": "validation", "refusal": refusal, "normalized_prompt": prompt,
        "normalized_aspect": aspect, "source_count": sources, "duration": duration,
        "modality": modality, "accepted": not refusal,
    }


def _tier_rank(tier: str) -> int:
    return {"": 0, "low": 0, "1k": 1, "medium": 1, "2k": 2, "high": 2, "4k": 3}.get(
        tier.strip().lower(), 4)


def _base64_cap(tool: str) -> int:
    if tool == "video_analyze":
        return VIDEO_MAX_BASE64_BYTES
    if tool == "vision_analyze":
        return VISION_MAX_BASE64_BYTES
    return 0


def _limits(f: dict) -> dict:
    refusal = ""
    cap = _base64_cap(f["tool"])
    if f["l_inline_chars"] > FAL_INLINE_BUDGET:
        refusal = "inline_budget_exceeded"
    elif f["l_download_bytes"] > VISION_MAX_DOWNLOAD_BYTES:
        refusal = "download_too_large"
    elif cap > 0 and f["l_base64_chars"] > cap:
        refusal = "payload_too_large"
    elif _tier_rank(f["l_tier"]) > _tier_rank(f["l_max_tier"]):
        refusal = "cost_cap_exceeded"
    min_duration = f["l_min_duration"] if f["l_min_duration"] > 0 else VIDEO_MIN_DURATION
    max_duration = f["l_max_duration"] if f["l_max_duration"] > 0 else VIDEO_MAX_DURATION
    requested = f["l_duration"] if f["l_duration"] > 0 else min_duration
    clamped = max(min_duration, min(requested, max_duration))
    effective_tier = f["l_tier"].strip().lower() or "default"
    embed_target = f["l_embed_target_bytes"] if f["l_embed_target_bytes"] > 0 else DEFAULT_EMBED_TARGET_BYTES
    resize = not refusal and (f["l_dimension_px"] > VISION_EMBED_MAX_DIMENSION
                              or f["l_base64_chars"] > embed_target)
    chunked = not refusal and f["l_text_cap"] > 0 and f["l_text_chars"] > f["l_text_cap"]
    extra = f["l_upscale"] or _tier_rank(effective_tier) > 1
    images = min(max(f["l_num_images"], 1), max(f["l_max_images"], 1))
    return {
        "kind": "limits", "refusal": refusal, "allowed": not refusal, "resize_required": resize,
        "clamped_duration": clamped, "effective_tier": effective_tier, "effective_images": images,
        "chunked": chunked, "extra_cost": extra,
    }


def _output(f: dict) -> dict:
    refusal = ""
    if f["o_control_chars"]:
        refusal = "control_chars"
    elif f["o_media_directive"]:
        refusal = "media_directive"
    elif f["o_traversal"]:
        refusal = "traversal"
    elif f["o_protected"]:
        refusal = "protected_path"
    if refusal:
        return {
            "kind": "output", "refusal": refusal, "accepted": False, "format": "",
            "voice_compatible": False, "contained": False, "path": "",
        }
    platform = f["o_platform"].strip().lower()
    want_opus = platform in OPUS_VOICE_PLATFORMS
    if f["o_command_provider"]:
        fmt = (f["o_command_ext"].strip().lower() or TTS_COMMAND_DEFAULT_FORMAT)
    elif want_opus and f["o_native_opus"]:
        fmt = "ogg"
    else:
        fmt = "mp3"
    voice_compatible = (f["o_voice_opt_in"] if (f["o_command_provider"] or not f["o_native_opus"])
                        else want_opus and fmt == "ogg")
    root, parts = tuple(f["o_cache_root_parts"]), tuple(f["o_target_parts"])
    contained = bool(root) and f["o_absolute"] and not f["o_symlink_escape"] and parts[:len(root)] == root
    return {
        "kind": "output", "refusal": "", "accepted": True, "format": fmt,
        "voice_compatible": voice_compatible, "contained": contained, "path": f["o_output_path"],
    }


def _moderation(f: dict) -> dict:
    message = f["m_error_text"]
    redacted = False
    marker = f["m_secret_marker"]
    if marker and marker in message:
        message = message.replace(marker, REDACTED_MARKER)
        redacted = True
    cls = f["m_class"].strip().lower()
    moderated = cls in ("content_policy", "moderation")
    billing = any(hint in cls for hint in BILLING_HINTS) or cls == "billing"
    if billing:
        refusal = "insufficient_credits"
    elif cls == "capability":
        refusal = "unsupported_modality"
    elif cls == "size":
        refusal = "media_too_large"
    elif moderated:
        refusal = "moderated"
    elif f["m_empty"]:
        refusal = "empty_result"
    elif not f["m_success"]:
        refusal = "upstream_error"
    else:
        refusal = ""
    return {
        "kind": "moderation", "refusal": refusal, "moderated": moderated, "billing": billing,
        "user_message": message or refusal, "redacted": redacted,
    }


def _backend_seam(f: dict) -> dict:
    if f["b_seam_present"]:
        return {
            "kind": "backend_seam", "refusal": "", "proceed": True, "message": "",
            "required_checks": list(REQUIRED_CHECKS),
        }
    return {
        "kind": "backend_seam", "refusal": "no_media_backend", "proceed": False,
        "message": f"{f['tool']}: {NO_MEDIA_BACKEND_SUFFIX}", "required_checks": ["refuse"],
    }


_RECOMPUTE = {
    "provider": _provider, "validation": _validation, "limits": _limits, "output": _output,
    "moderation": _moderation, "backend_seam": _backend_seam,
}


# --------------------------------------------------------------------------- #
# Case construction
# --------------------------------------------------------------------------- #

def _facts(**overrides: Any) -> dict:
    base: dict[str, Any] = {
        "tool": "image_generate",
        # Provider/selection
        "ps_configured_provider": "", "ps_configured_model": "", "ps_provider_default_model": "",
        "ps_call_provider": "", "ps_registered": True, "ps_available": True,
        "ps_fal_key": True, "ps_managed_gateway": False, "ps_managed_route": "",
        "ps_known_model": True, "ps_builtin_tts": True, "ps_native_vision": False,
        "ps_aux_vision": True, "ps_main_provider": "openai",
        # Prompt/attachment validation
        "v_prompt": "a red kite", "v_prompt_is_str": True, "v_aspect_ratio": "",
        "v_valid_aspect": True, "v_sources": 0, "v_edit_supported": True, "v_max_references": 9,
        "v_region": [], "v_url": "", "v_operation_present": False, "v_video_url_present": False,
        "v_duration_raw": "", "v_duration_is_bool": False, "v_text": "Hello there.",
        "v_voice_id": "", "v_voice_id_valid": True, "v_speed": 1.0, "v_find_voices": False,
        "v_media_url": "https://example.test/a.png",
        # Size/duration/cost caps
        "l_inline_chars": 0, "l_download_bytes": 0, "l_base64_chars": 0, "l_dimension_px": 0,
        "l_duration": 0, "l_min_duration": VIDEO_MIN_DURATION, "l_max_duration": VIDEO_MAX_DURATION,
        "l_tier": "", "l_max_tier": "1k", "l_upscale": False, "l_num_images": 1, "l_max_images": 4,
        "l_text_chars": 0, "l_text_cap": 4096, "l_embed_target_bytes": DEFAULT_EMBED_TARGET_BYTES,
        # Output format + path containment
        "o_output_path": "/home/u/.hermes/cache/audio/tts_1.mp3",
        "o_control_chars": False, "o_media_directive": False, "o_traversal": False,
        "o_protected": False, "o_symlink_escape": False, "o_absolute": True,
        "o_cache_root_parts": ["home", "u", ".hermes", "cache", "audio"],
        "o_target_parts": ["home", "u", ".hermes", "cache", "audio", "tts_1.mp3"],
        "o_platform": "cli", "o_native_opus": False, "o_command_provider": False,
        "o_voice_opt_in": False, "o_command_ext": "mp3",
        # Moderation / diagnostics
        "m_error_text": "", "m_class": "", "m_success": True, "m_empty": False,
        "m_secret_marker": "",
        # Backend seam
        "b_seam_present": True,
    }
    assert set(base) == set(FACT_KEYS), (set(base) ^ set(FACT_KEYS))
    base.update(overrides)
    return base


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(kind: str, name: str, facts: dict) -> None:
        assert set(facts) == set(FACT_KEYS), (kind, name, set(facts) ^ set(FACT_KEYS))
        expected = _RECOMPUTE[kind](facts)
        assert tuple(expected) == VERDICT_KEYS[kind], (kind, name, tuple(expected) ^ VERDICT_KEYS[kind])
        marker = facts["m_secret_marker"]
        if marker:
            assert marker not in json.dumps(expected, ensure_ascii=False), (kind, name, "secret leaked")
        cases.append({"kind": kind, "name": name, "input": facts, "expected": expected})

    # ── provider/model selection (12) ───────────────────────────────────────────
    add("provider", "image_fal_default", _facts())
    add("provider", "image_explicit_fal_model", _facts(
        ps_configured_model="fal-ai/flux-2-pro", v_aspect_ratio="square"))
    add("provider", "image_unknown_model_falls_back", _facts(
        ps_configured_model="no/such/model", ps_known_model=False))
    add("provider", "image_plugin_provider_wins", _facts(
        ps_configured_provider="krea", ps_registered=True, ps_available=True))
    add("provider", "image_plugin_not_registered_fails_closed", _facts(
        ps_configured_provider="krea", ps_registered=False))
    add("provider", "image_managed_portal", _facts(
        ps_configured_provider=NOUS_MANAGED_PROVIDER, ps_managed_route="portal",
        ps_managed_gateway=True, ps_configured_model="portal/model"))
    add("provider", "image_managed_portal_unreachable", _facts(
        ps_managed_route="portal", ps_managed_gateway=False))
    add("provider", "image_managed_krea_falls_through_to_fal", _facts(
        ps_managed_route="krea", ps_managed_gateway=False))
    add("provider", "image_no_backend_refuses", _facts(ps_fal_key=False))
    add("provider", "video_configured_plugin_and_model", _facts(
        tool="video_generate", ps_configured_provider="xai", ps_provider_default_model="grok-imagine"))
    add("provider", "video_call_provider_ignored", _facts(
        tool="text_to_speech", ps_call_provider="openai", ps_configured_provider="edge"))
    add("provider", "vision_native_then_aux_then_refuse", _facts(
        tool="vision_analyze", ps_native_vision=True, ps_main_provider="anthropic",
        ps_aux_vision=False))

    # ── prompt/attachment validation (14) ───────────────────────────────────────
    add("validation", "image_prompt_and_aspect_normalized", _facts(
        v_prompt="  a red kite  ", v_aspect_ratio="SQUARE", v_valid_aspect=True))
    add("validation", "image_empty_prompt_refuses", _facts(v_prompt="   "))
    add("validation", "image_non_string_prompt_refuses", _facts(v_prompt="x", v_prompt_is_str=False))
    add("validation", "image_invalid_aspect_defaults", _facts(
        v_aspect_ratio="ultrawide", v_valid_aspect=False))
    add("validation", "image_reference_count_clamped", _facts(
        v_sources=12, v_max_references=9, v_edit_supported=True))
    add("validation", "image_edit_on_text_only_refuses", _facts(
        v_sources=1, v_edit_supported=False))
    add("validation", "image_edit_marks_image_modality", _facts(v_sources=2))
    add("validation", "video_edit_args_refuse", _facts(
        tool="video_generate", v_operation_present=True, v_video_url_present=True))
    add("validation", "video_bool_duration_coerced", _facts(
        tool="video_generate", v_duration_raw="true", v_duration_is_bool=True))
    add("validation", "xai_bool_duration_rejected", _facts(
        tool="xai_video_extend", v_duration_raw="true", v_duration_is_bool=True))
    add("validation", "xai_private_url_refuses", _facts(
        tool="xai_video_edit", v_url="file:///etc/passwd"))
    add("validation", "xai_public_https_url_accepted", _facts(
        tool="xai_video_extend", v_url="https://files-cdn.example.test/v.mp4",
        v_duration_raw="5"))
    add("validation", "tts_find_voices_needs_no_text", _facts(
        tool="text_to_speech", v_find_voices=True, v_text=""))
    add("validation", "vision_region_must_have_four_ints", _facts(
        tool="vision_analyze", v_region=[1, 2, 3]))

    # ── size/duration/cost caps (11) ────────────────────────────────────────────
    add("limits", "limits_within_budget", _facts())
    add("limits", "inline_budget_exceeded", _facts(l_inline_chars=FAL_INLINE_BUDGET + 1))
    add("limits", "inline_budget_at_cap_allowed", _facts(l_inline_chars=FAL_INLINE_BUDGET))
    add("limits", "vision_download_too_large", _facts(
        tool="vision_analyze", l_download_bytes=VISION_MAX_DOWNLOAD_BYTES + 1))
    add("limits", "vision_payload_too_large", _facts(
        tool="vision_analyze", l_base64_chars=VISION_MAX_BASE64_BYTES + 1))
    add("limits", "vision_embed_resizes", _facts(
        tool="vision_analyze", l_dimension_px=2000, l_base64_chars=300_000))
    add("limits", "video_payload_at_cap_allowed", _facts(
        tool="video_analyze", l_base64_chars=VIDEO_MAX_BASE64_BYTES))
    add("limits", "video_payload_over_cap_refuses", _facts(
        tool="video_analyze", l_base64_chars=VIDEO_MAX_BASE64_BYTES + 1))
    add("limits", "duration_clamped_to_provider_range", _facts(
        tool="video_generate", l_duration=99, l_max_duration=10))
    add("limits", "cost_tier_over_cap_refuses", _facts(
        tool="image_generate", l_tier="4k", l_max_tier="1k"))
    add("limits", "tts_long_text_is_chunked_not_truncated", _facts(
        tool="text_to_speech", l_text_chars=9000, l_text_cap=4096))

    # ── output format + containment (9) ─────────────────────────────────────────
    add("output", "tts_mp3_default_contained", _facts(tool="text_to_speech"))
    add("output", "tts_opus_platform_native_ogg", _facts(
        tool="text_to_speech", o_platform="telegram", o_native_opus=True))
    add("output", "tts_command_provider_custom_format", _facts(
        tool="text_to_speech", o_command_provider=True, o_command_ext="wav", o_voice_opt_in=True))
    add("output", "tts_control_chars_refuse", _facts(o_control_chars=True))
    add("output", "tts_media_directive_precedes_traversal", _facts(
        o_media_directive=True, o_traversal=True, o_protected=True))
    add("output", "tts_traversal_refuses", _facts(o_traversal=True))
    add("output", "tts_protected_path_refuses", _facts(o_protected=True))
    add("output", "tts_symlink_escape_not_contained", _facts(o_symlink_escape=True))
    add("output", "tts_outside_cache_not_contained", _facts(
        o_target_parts=["home", "u", "etc", "passwd"], o_output_path="/home/u/etc/passwd"))

    # ── moderation / diagnostics (8) ────────────────────────────────────────────
    add("moderation", "billing_refusal", _facts(m_class="402", m_error_text="payment required"))
    add("moderation", "capability_refusal", _facts(m_class="capability", m_error_text="no support image"))
    add("moderation", "size_refusal", _facts(m_class="size", m_error_text="content_too_large"))
    add("moderation", "content_policy_is_moderated", _facts(
        m_class="content_policy", m_error_text="blocked by policy"))
    add("moderation", "empty_result_refusal", _facts(m_empty=True))
    add("moderation", "generic_upstream_error", _facts(m_success=False, m_error_text="FAL 503"))
    add("moderation", "secret_marker_redacted", _facts(
        m_success=False, m_error_text="FAL_KEY=sk-secret-42 rejected",
        m_secret_marker="FAL_KEY=sk-secret-42"))
    add("moderation", "clean_success_has_no_refusal", _facts(m_error_text="ok"))

    # ── fail-closed backend seam (5) ────────────────────────────────────────────
    add("backend_seam", "seam_present_runs_all_checks", _facts())
    add("backend_seam", "image_seam_absent_refuses", _facts(b_seam_present=False))
    add("backend_seam", "tts_seam_absent_refuses", _facts(
        tool="text_to_speech", b_seam_present=False))
    add("backend_seam", "video_seam_absent_refuses", _facts(
        tool="video_generate", b_seam_present=False))
    add("backend_seam", "xai_edit_seam_absent_refuses", _facts(
        tool="xai_video_edit", b_seam_present=False))

    for kind in KINDS:
        union: set[str] = set()
        for case in cases:
            if case["kind"] == kind:
                union |= set(case["expected"])
        assert union == set(VERDICT_KEYS[kind]), (kind, set(VERDICT_KEYS[kind]) ^ union)
    return cases


def _schema() -> dict:
    return {
        "note": (
            "All facts injected (no network/clock/env/config/fs/profile). Constants + field lists "
            "read with ast from the pinned sources; typed contracts text-asserted. The media "
            "materialisation codecs in hermes_providers::media are a separate boundary."
        ),
        "kinds": list(KINDS),
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": {kind: list(VERDICT_KEYS[kind]) for kind in KINDS},
        "fal_default_model": FAL_DEFAULT_MODEL,
        "fal_default_aspect_ratio": FAL_DEFAULT_ASPECT_RATIO,
        "video_default_aspect_ratio": VIDEO_DEFAULT_ASPECT_RATIO,
        "video_default_resolution": VIDEO_DEFAULT_RESOLUTION,
        "tts_default_provider": TTS_DEFAULT_PROVIDER,
        "nous_managed_provider": NOUS_MANAGED_PROVIDER,
        "in_tree_image_providers": list(IN_TREE_IMAGE_PROVIDERS),
        "managed_model_routes": list(MANAGED_MODEL_ROUTES),
        "fal_inline_budget": FAL_INLINE_BUDGET,
        "vision_max_download_bytes": VISION_MAX_DOWNLOAD_BYTES,
        "vision_max_base64_bytes": VISION_MAX_BASE64_BYTES,
        "vision_embed_max_dimension": VISION_EMBED_MAX_DIMENSION,
        "vision_resize_target_bytes": VISION_RESIZE_TARGET_BYTES,
        "video_max_base64_bytes": VIDEO_MAX_BASE64_BYTES,
        "video_size_warn_bytes": VIDEO_SIZE_WARN_BYTES,
        "default_embed_target_bytes": DEFAULT_EMBED_TARGET_BYTES,
        "video_min_duration": VIDEO_MIN_DURATION,
        "video_max_duration": VIDEO_MAX_DURATION,
        "tts_speed_min": TTS_SPEED_MIN,
        "tts_speed_max": TTS_SPEED_MAX,
        "opus_voice_platforms": list(OPUS_VOICE_PLATFORMS),
        "builtin_tts_providers": list(BUILTIN_TTS_PROVIDERS),
        "tts_command_default_format": TTS_COMMAND_DEFAULT_FORMAT,
        "billing_hints": list(BILLING_HINTS),
        "content_policy_hint": CONTENT_POLICY_HINT,
        "redacted_marker": REDACTED_MARKER,
        "no_media_backend_suffix": NO_MEDIA_BACKEND_SUFFIX,
        "required_checks": list(REQUIRED_CHECKS),
    }


def _build() -> dict:
    return {"schema": _schema(), "cases": _cases()}


def main() -> None:
    with _OUT.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n")
    print(f"wrote {_OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
