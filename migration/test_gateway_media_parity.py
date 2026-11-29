"""Python-side freshness guard for the native ``gateway_media`` fixtures.

Re-computes every case from the pure mirrors in ``gen_gateway_media_fixtures`` (the cited real
Python facts), asserts the committed fixture bytes still match, and re-reads every constant/field
list from the pinned sources with :mod:`ast`. The Rust replay lives in
``rust/hermes_backend/tests/gateway_media_parity.rs``.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_gateway_media_fixtures import (
    BILLING_HINTS,
    BUILTIN_TTS_PROVIDERS,
    CONTENT_POLICY_HINT,
    DEFAULT_EMBED_TARGET_BYTES,
    FACT_KEYS,
    FAL_DEFAULT_ASPECT_RATIO,
    FAL_DEFAULT_MODEL,
    FAL_INLINE_BUDGET,
    IN_TREE_IMAGE_PROVIDERS,
    KINDS,
    MANAGED_MODEL_ROUTES,
    MEDIA_DIRECTIVE_RE,
    NO_MEDIA_BACKEND_SUFFIX,
    NOUS_MANAGED_PROVIDER,
    OPUS_VOICE_PLATFORMS,
    REDACTED_MARKER,
    REQUIRED_CHECKS,
    TTS_COMMAND_DEFAULT_FORMAT,
    TTS_DEFAULT_PROVIDER,
    TTS_SPEED_MAX,
    TTS_SPEED_MIN,
    VERDICT_KEYS,
    VIDEO_DEFAULT_ASPECT_RATIO,
    VIDEO_DEFAULT_RESOLUTION,
    VIDEO_MAX_BASE64_BYTES,
    VIDEO_MAX_DURATION,
    VIDEO_MIN_DURATION,
    VIDEO_SIZE_WARN_BYTES,
    VISION_EMBED_MAX_DIMENSION,
    VISION_MAX_BASE64_BYTES,
    VISION_MAX_DOWNLOAD_BYTES,
    VISION_RESIZE_TARGET_BYTES,
    _assign_text,
    _build,
    _cases,
    _CATALOG,
    _IMAGE_TOOL,
    _RECOMPUTE,
    _ROOT_AGENTS,
    _TTS,
    _TTS_COMMAND,
    _TOOLS_RS,
    _VIDEO_ABC,
    _VISION,
    _VISION_BUDGET,
)

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "gateway_media.json"

# Counts are pinned here so a dropped or duplicated case fails loudly in both languages.
EXPECTED_COUNTS = {
    "provider": 12,
    "validation": 14,
    "limits": 11,
    "output": 9,
    "moderation": 8,
    "backend_seam": 5,
}


def _load() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_schema_constants_still_match_real_source() -> None:
    """Every allowance is re-read from the pinned files, never from this test's constants."""
    from gen_gateway_media_fixtures import (
        _BACKEND_HELPERS,
        _literal_assign,
    )

    assert _literal_assign(_CATALOG, "DEFAULT_MODEL") == FAL_DEFAULT_MODEL
    assert _literal_assign(_CATALOG, "DEFAULT_ASPECT_RATIO") == FAL_DEFAULT_ASPECT_RATIO
    assert _assign_text(_IMAGE_TOOL, "_FAL_INLINE_BUDGET") == "3_500_000"
    assert _literal_assign(_IMAGE_TOOL, "_FAL_INLINE_BUDGET") == FAL_INLINE_BUDGET
    assert _literal_assign(_VIDEO_ABC, "DEFAULT_ASPECT_RATIO") == VIDEO_DEFAULT_ASPECT_RATIO
    assert _literal_assign(_VIDEO_ABC, "DEFAULT_RESOLUTION") == VIDEO_DEFAULT_RESOLUTION
    assert _literal_assign(_BACKEND_HELPERS, "NOUS_MANAGED_PROVIDER") == NOUS_MANAGED_PROVIDER
    assert _literal_assign(_TTS, "DEFAULT_PROVIDER") == TTS_DEFAULT_PROVIDER
    assert _literal_assign(_TTS_COMMAND, "DEFAULT_COMMAND_TTS_OUTPUT_FORMAT") == TTS_COMMAND_DEFAULT_FORMAT
    assert (TTS_SPEED_MIN, TTS_SPEED_MAX) == (0.25, 4.0)
    assert "max(0.25, min(4.0, float(speed)))" in _TTS.read_text(encoding="utf-8")

    assert _assign_text(_VISION, "_VISION_MAX_DOWNLOAD_BYTES") == "50 * 1024 * 1024"
    assert _assign_text(_VISION, "_MAX_BASE64_BYTES") == "20 * 1024 * 1024"
    assert _assign_text(_VISION, "_EMBED_MAX_DIMENSION") == "1568"
    assert _assign_text(_VISION, "_RESIZE_TARGET_BYTES") == "5 * 1024 * 1024"
    assert _assign_text(_VISION, "_MAX_VIDEO_BASE64_BYTES") == "50 * 1024 * 1024"
    assert _assign_text(_VISION, "_VIDEO_SIZE_WARN_BYTES") == "20 * 1024 * 1024"
    assert _assign_text(_VISION_BUDGET, "_DEFAULT_EMBED_TARGET_BYTES") == "256 * 1024"
    assert (VISION_MAX_DOWNLOAD_BYTES, VISION_MAX_BASE64_BYTES) == (50 * 1024 * 1024, 20 * 1024 * 1024)
    assert (VIDEO_MAX_BASE64_BYTES, VIDEO_SIZE_WARN_BYTES) == (50 * 1024 * 1024, 20 * 1024 * 1024)
    assert VISION_EMBED_MAX_DIMENSION == 1568
    assert VISION_RESIZE_TARGET_BYTES == 5 * 1024 * 1024
    assert DEFAULT_EMBED_TARGET_BYTES == 256 * 1024
    assert (VIDEO_MIN_DURATION, VIDEO_MAX_DURATION) == (1, 10)
    assert '"max_duration": 10, "min_duration": 1' in _VIDEO_ABC.read_text(encoding="utf-8")

    assert BILLING_HINTS == ("402", "insufficient", "payment required", "credits", "billing")
    assert CONTENT_POLICY_HINT in _VISION.read_text(encoding="utf-8")
    assert MEDIA_DIRECTIVE_RE.startswith("media:")
    assert IN_TREE_IMAGE_PROVIDERS == ("fal", "nous")
    assert MANAGED_MODEL_ROUTES == ("krea", "portal")
    assert OPUS_VOICE_PLATFORMS == ("feishu", "matrix", "signal", "telegram", "whatsapp")
    assert "edge" in BUILTIN_TTS_PROVIDERS
    assert REDACTED_MARKER == "[redacted]"
    assert REQUIRED_CHECKS == ("validate", "select_provider", "check_limits", "backend_call", "serialize")
    assert NO_MEDIA_BACKEND_SUFFIX in _TOOLS_RS.read_text(encoding="utf-8")
    assert "fails closed" in _TOOLS_RS.read_text(encoding="utf-8")
    assert "`.env` is secrets only" in _ROOT_AGENTS.read_text(encoding="utf-8")


def test_counts_and_allowlists() -> None:
    doc = _load()
    cases = doc["cases"]
    counts = {kind: sum(1 for case in cases if case["kind"] == kind) for kind in KINDS}
    assert counts == EXPECTED_COUNTS
    assert sum(counts.values()) == 59
    assert len({case["name"] for case in cases}) == len(cases)
    schema = doc["schema"]
    assert schema["kinds"] == list(KINDS)
    assert schema["fact_keys"] == list(FACT_KEYS)
    assert schema["verdict_keys"] == {kind: list(VERDICT_KEYS[kind]) for kind in KINDS}
    assert schema["fal_default_model"] == FAL_DEFAULT_MODEL
    assert schema["fal_inline_budget"] == FAL_INLINE_BUDGET
    assert schema["vision_max_download_bytes"] == VISION_MAX_DOWNLOAD_BYTES
    assert schema["vision_max_base64_bytes"] == VISION_MAX_BASE64_BYTES
    assert schema["video_max_base64_bytes"] == VIDEO_MAX_BASE64_BYTES
    assert schema["default_embed_target_bytes"] == DEFAULT_EMBED_TARGET_BYTES
    assert schema["no_media_backend_suffix"] == NO_MEDIA_BACKEND_SUFFIX
    assert schema["required_checks"] == list(REQUIRED_CHECKS)


def test_every_case_carries_the_exact_fact_shape() -> None:
    for case in _load()["cases"]:
        assert tuple(sorted(case["input"])) == tuple(sorted(FACT_KEYS)), case["name"]
        assert tuple(case["expected"]) == VERDICT_KEYS[case["kind"]], case["name"]


def test_no_case_leaks_a_secret_into_its_diagnostic() -> None:
    for case in _load()["cases"]:
        marker = case["input"]["m_secret_marker"]
        if marker:
            assert marker not in json.dumps(case["expected"], ensure_ascii=False), case["name"]


def test_whole_fixture_matches_pinned_helpers() -> None:
    assert _load() == _build()


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in _load()["cases"]:
        assert _RECOMPUTE[case["kind"]](case["input"]) == case["expected"], case["name"]


def test_generator_matches_recorded_cases() -> None:
    assert _cases() == _load()["cases"]
