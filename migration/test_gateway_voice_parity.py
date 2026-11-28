"""Freshness guard for the F-voice TTS / transcription / voice-mode / wake-word core.

Re-derives the whole fixture from the ast-pinned Python mirror in
``gen_gateway_voice_fixtures.py`` and compares it byte-for-byte with the committed
``migration/fixtures/gateway_voice.json``. The Rust replay is
``rust/hermes_backend/tests/gateway_voice_parity.rs`` (module
``rust/hermes_backend/src/gateway_voice.rs``).

The two adjacent pure cores (``rust/hermes_backend/src/voice_route.rs`` and
``rust/hermes_config/src/config_defaults_voice.rs``) are read by the generator, not
duplicated by the module under test.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_voice_fixtures as gen

FIXTURE = _HERE / "fixtures" / "gateway_voice.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _by_id(data: dict) -> dict[str, dict]:
    return {case["id"]: case for case in data["cases"]}


def _keys(node: Any) -> set[str]:
    out: set[str] = set()
    if isinstance(node, dict):
        for key, value in node.items():
            out.add(key)
            out |= _keys(value)
    elif isinstance(node, list):
        for value in node:
            out |= _keys(value)
    return out


def test_fixture_matches_current_sources() -> None:
    """Byte-for-byte fresh against a fresh run of the ast-pinned mirror."""
    assert _committed() == gen.build_fixture()


def test_seventytwo_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-voice-v1"
    assert "no fs/mic/socket/clock/env/credential" in data["partial"]
    assert any("voice_route.rs" in src for src in data["source"])
    assert any("config_defaults_voice.rs" in src for src in data["source"])
    assert len(cases) == 72
    assert len({case["id"] for case in cases}) == 72  # unique ids

    expected_keys = {"tts", "stt", "turn", "wake"}
    for case in cases:
        assert set(case["facts"]) == set(gen.DEFAULT_FACTS)
        assert set(case["expected"]) == expected_keys
        assert set(case["expected"]["tts"]) == {
            "provider", "speed", "voice_selection_active", "voice_override_applied",
            "max_text_length", "chunks", "chunk_count", "voice_compatible", "verdict", "reason",
        }
        assert set(case["expected"]["stt"]) == {
            "provider", "max_bytes", "max_seconds", "exceeds_upload_limit", "verdict", "reason",
        }
        assert set(case["expected"]["turn"]) == {
            "mode", "verdict", "stop_phrase", "hallucination", "tts_echo", "reason",
        }
        assert set(case["expected"]["wake"]) == {
            "provider", "capture", "surface_eligible", "sensitivity", "confirmation_frames",
            "available", "detected", "silent_mic", "verdict", "reason",
        }


def test_ast_asserts_pin_the_real_python_constants() -> None:
    gen._assert_sources()  # raises on any drift in the pinned source literals
    constants = _committed()["constants"]
    assert constants["default_tts_provider"] == "edge"
    assert constants["fallback_max_text_length"] == 4000
    assert constants["default_command_tts_max_text_length"] == 5000
    assert constants["provider_max_text_length"]["openai"] == 4096
    assert constants["provider_max_text_length"]["gemini"] == 32000
    assert constants["elevenlabs_model_max_text_length"]["eleven_flash_v2_5"] == 40000
    assert "edge" in constants["builtin_tts_providers"]
    assert "telegram" in constants["opus_voice_platforms"]
    assert "openai" in constants["native_opus_providers"]
    assert "edge" in constants["ffmpeg_opus_providers"]
    assert constants["max_stt_file_bytes"] == 25 * 1024 * 1024
    assert ".wav" in constants["supported_stt_formats"]
    assert constants["stt_provider_max_seconds"] == {"mistral": 3600.0}
    assert constants["openai_model_max_seconds"]["whisper-1"] == 600.0
    assert constants["stt_cloud_priority"] == [
        "groq", "openai", "mistral", "xai", "elevenlabs", "deepinfra"
    ]
    assert "thank you" in constants["whisper_hallucinations"]
    assert constants["default_voice_stop_phrases"] == ["stop"]
    assert constants["tts_echo_threshold"] == 0.6
    assert constants["chained_mode"] == "chained"
    assert constants["gpt_live_mode"] == "gpt-live"
    assert constants["wake_defaults"]["sensitivity"] == 0.6
    assert constants["wake_defaults"]["confirmation_frames"] == 3
    assert constants["wake_provider_preference"] == ["openwakeword", "sherpa", "porcupine"]
    assert constants["wake_fire_cooldown_seconds"] == 2.0
    assert constants["wake_silence_peak"] == 10


def test_tts_selection_chunking_and_credential_refusal() -> None:
    by_id = _by_id(_committed())
    assert by_id["tts_default_edge_ready"]["expected"]["tts"]["provider"] == "edge"
    assert by_id["tts_nous_maps_to_openai"]["expected"]["tts"]["provider"] == "openai"
    assert by_id["tts_speed_clamped_low"]["expected"]["tts"]["speed"] == 0.25
    assert by_id["tts_speed_clamped_high"]["expected"]["tts"]["speed"] == 4.0
    assert by_id["tts_empty_text_refused"]["expected"]["tts"]["verdict"] == "refused_empty_text"
    assert by_id["tts_voice_id_invalid_refused"]["expected"]["tts"]["verdict"] == (
        "refused_invalid_voice_id"
    )
    assert by_id["tts_voice_id_valid_applied"]["expected"]["tts"]["voice_override_applied"] is True
    assert by_id["tts_voice_id_ignored_other_provider"]["expected"]["tts"]["voice_override_applied"] is False
    missing = by_id["tts_missing_credential_refused"]["expected"]["tts"]
    assert missing["verdict"] == "refused_missing_credential"
    assert missing["reason"] == "ELEVENLABS_API_KEY not set"
    assert by_id["tts_sdk_absent_lazy_install_ready"]["expected"]["tts"]["verdict"] == "ready"
    assert by_id["tts_sdk_absent_no_lazy_refused"]["expected"]["tts"]["verdict"] == (
        "refused_provider_unavailable"
    )
    assert by_id["tts_elevenlabs_model_cap"]["expected"]["tts"]["max_text_length"] == 40000
    assert by_id["tts_named_command_cap"]["expected"]["tts"]["max_text_length"] == 7000
    assert by_id["tts_fallback_cap_unknown"]["expected"]["tts"]["max_text_length"] == 4000
    chunks = by_id["tts_chunking_oversized_sentence_slice"]["expected"]["tts"]["chunks"]
    assert chunks == ["ABCDEFGHIJ", "KLMNOPQRST", "UVWXYZ"]
    assert by_id["tts_voice_compatible_native_opus"]["expected"]["tts"]["voice_compatible"] is True
    assert by_id["tts_voice_compatible_ffmpeg"]["expected"]["tts"]["voice_compatible"] is True


def test_stt_format_size_duration_gates() -> None:
    by_id = _by_id(_committed())
    assert by_id["stt_default_local_accepted"]["expected"]["stt"]["verdict"] == "accepted"
    assert by_id["stt_disabled_refused"]["expected"]["stt"]["verdict"] == "refused_disabled"
    assert by_id["stt_explicit_missing_credential_no_fallback"]["expected"]["stt"]["provider"] == "none"
    assert by_id["stt_nous_maps_openai"]["expected"]["stt"]["provider"] == "openai"
    assert by_id["stt_autodetect_cloud_order"]["expected"]["stt"]["provider"] == "openai"
    for case_id in (
        "stt_symlink_refused", "stt_secret_store_refused", "stt_missing_file_refused",
        "stt_unsupported_format_refused",
    ):
        assert by_id[case_id]["expected"]["stt"]["verdict"].startswith("refused_")
    oversized = by_id["stt_too_large_refused"]["expected"]["stt"]
    assert oversized["verdict"] == "refused_oversized"
    assert oversized["exceeds_upload_limit"] is True
    assert by_id["stt_duration_exceeded"]["expected"]["stt"]["verdict"] == "refused_duration"
    assert by_id["stt_mistral_duration_cap"]["expected"]["stt"]["max_seconds"] == 3600.0
    assert by_id["stt_unknown_duration_left_to_vendor"]["expected"]["stt"]["verdict"] == "accepted"
    assert by_id["stt_silk_size_gate"]["expected"]["stt"]["verdict"] == "refused_oversized"
    assert by_id["stt_unknown_provider_refused"]["expected"]["stt"]["verdict"] == (
        "refused_unregistered_provider"
    )


def test_turn_voice_vs_text_routing() -> None:
    by_id = _by_id(_committed())
    assert by_id["turn_chained_text_reply_stays_text"]["expected"]["turn"]["verdict"] == "text_only"
    assert by_id["turn_voice_input_auto_tts_all_speaks"]["expected"]["turn"]["verdict"] == "speak"
    assert by_id["turn_auto_tts_voice_only_text_input_stays_text"]["expected"]["turn"]["verdict"] == "text_only"
    assert by_id["turn_explicit_all_speaks"]["expected"]["turn"]["verdict"] == "speak"
    assert by_id["turn_explicit_voice_only_speaks"]["expected"]["turn"]["verdict"] == "speak"
    assert by_id["turn_explicit_off_text_only"]["expected"]["turn"]["verdict"] == "text_only"
    for case_id in ("turn_a2a_stays_text", "turn_local_platform_stays_text"):
        assert by_id[case_id]["expected"]["turn"]["verdict"] == "text_only"
    assert by_id["turn_stop_phrase_ends"]["expected"]["turn"]["verdict"] == "end_voice"
    assert by_id["turn_hallucination_ignored"]["expected"]["turn"]["verdict"] == "ignore"
    assert by_id["turn_tts_echo_ignored"]["expected"]["turn"]["verdict"] == "ignore"
    live = by_id["turn_gpt_live_delegated"]["expected"]["turn"]
    assert live["verdict"] == "gpt_live_delegated"
    assert live["mode"] == "gpt_live"
    assert by_id["turn_tts_tool_dedup_text_only"]["expected"]["turn"]["verdict"] == "text_only"
    assert by_id["turn_media_files_text_only"]["expected"]["turn"]["verdict"] == "text_only"


def test_wake_activation_and_fail_closed_refusals() -> None:
    by_id = _by_id(_committed())
    assert by_id["wake_disabled"]["expected"]["wake"]["verdict"] == "disabled"
    assert by_id["wake_surface_mismatch"]["expected"]["wake"]["verdict"] == "surface_not_eligible"
    assert by_id["wake_default_ready_listening"]["expected"]["wake"]["verdict"] == "listening"
    assert by_id["wake_sensitivity_clamped_high"]["expected"]["wake"]["sensitivity"] == 1.0
    assert by_id["wake_sensitivity_clamped_low"]["expected"]["wake"]["sensitivity"] == 0.0
    assert by_id["wake_confirmation_frames_clamped"]["expected"]["wake"]["confirmation_frames"] == 10
    fired = by_id["wake_fire_after_confirmation"]["expected"]["wake"]
    assert fired["verdict"] == "fired"
    assert fired["detected"] is True
    assert by_id["wake_single_frame_stray_ignored"]["expected"]["wake"]["verdict"] == "listening"
    assert by_id["wake_cooldown_ignored"]["expected"]["wake"]["verdict"] == "cooldown_ignored"
    assert by_id["wake_streak_reset_by_quiet_frame"]["expected"]["wake"]["verdict"] == "listening"
    assert by_id["wake_provider_auto_preference"]["expected"]["wake"]["provider"] == "sherpa"
    assert by_id["wake_porcupine_missing_key_refused"]["expected"]["wake"]["verdict"] == (
        "not_available"
    )
    assert by_id["wake_stt_not_ready_refused"]["expected"]["wake"]["verdict"] == "not_available"
    assert by_id["wake_client_capture_no_mic_ok"]["expected"]["wake"]["verdict"] == "not_available"
    assert by_id["wake_silent_mic_flagged"]["expected"]["wake"]["verdict"] == "silent_mic"
    assert by_id["wake_explicit_provider_pinned"]["expected"]["wake"]["provider"] == "sherpa"


def test_no_verdict_carries_a_secret_or_audio_carrier() -> None:
    forbidden = {
        "api_key", "token", "secret_value", "password", "audio_bytes", "raw_audio",
        "transcript", "voice_id_value",
    }
    for case in _committed()["cases"]:
        assert not (forbidden & _keys(case["expected"])), case["id"]
    # Reasons may name env vars but never echo a value; none contains a long token.
    for case in _committed()["cases"]:
        for section in case["expected"].values():
            reason = section["reason"]
            assert len(reason) < 120, case["id"]
            assert "=" not in reason, case["id"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
