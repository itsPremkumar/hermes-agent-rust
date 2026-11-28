"""Record the pure VOICE / TTS / TRANSCRIPTION / WAKE-WORD decision core.

This generator is **stdlib-only** and reads the real Python sources with :mod:`ast`:
every constant the mirror uses is *extracted from the live source* (not retyped),
and an assert block pins the literals/branches the Rust core ports. A drift in
``tools/tts_tool.py``, ``tools/tts_tool_delivery.py``, ``tools/tts_command_provider.py``,
``tools/tts_tool_providers.py``, ``tools/transcription_{common,audio,chunking,tools}.py``,
``tools/voice_mode*.py``, ``tools/voice_live.py``, ``tools/wake_word*.py``,
``gateway/run_voice.py``, ``gateway/platforms/base.py`` or the quoted AGENTS/config
rules fails generation loudly instead of silently re-recording a stale model.

On top of the ast-pinned constants, ``python_mirror()`` is a deterministic,
side-effect-free Python re-implementation of the Rust decision core. No project
module is imported: no filesystem, microphone, socket, clock, env or credential
read. Every credential is an injected *boolean*, and no verdict ever carries a
key, token, raw audio, transcript content or synthesized bytes.

Reuse, not duplication: two pure cores already own adjacent slices and are only
read here — ``rust/hermes_backend/src/voice_route.rs`` (which MODEL a marked voice
turn binds; reasoning shaping/context fit) and
``rust/hermes_config/src/config_defaults_voice.rs`` (the shipped ``VOICE_DEFAULTS``
block and record-key normalization). This module decides TTS provider/voice/chunk
limits, STT format/size/duration gates, voice-vs-text reply routing and wake-word
activation; it does not re-port route binding or the defaults block.

The Rust replay is ``rust/hermes_backend/src/gateway_voice.rs`` +
``rust/hermes_backend/tests/gateway_voice_parity.rs``; the freshness guard is
``migration/test_gateway_voice_parity.py``.

Run with any Python 3.11+:
    python migration/gen_gateway_voice_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_voice.json"

SCHEMA = "hermes-gateway-voice-v1"
SOURCE = [
    "tools/tts_tool.py::_get_provider / _apply_call_overrides / _apply_voice_override / _finalize_voice_delivery / check_tts_requirements",
    "tools/tts_tool_delivery.py::PROVIDER_MAX_TEXT_LENGTH / ELEVENLABS_MODEL_MAX_TEXT_LENGTH / _resolve_max_text_length / _split_text_for_tts",
    "tools/tts_command_provider.py::BUILTIN_TTS_PROVIDERS / DEFAULT_COMMAND_TTS_MAX_TEXT_LENGTH",
    "tools/tts_tool_providers.py::DEFAULT_ELEVENLABS_MODEL_ID / credential env names",
    "tools/transcription_common.py::SUPPORTED_FORMATS / MAX_FILE_SIZE / BUILTIN_STT_PROVIDERS",
    "tools/transcription_audio.py::_validate_audio_file / _validate_audio_source_file",
    "tools/transcription_chunking.py::_PROVIDER_MAX_BYTES / _PROVIDER_MAX_SECONDS / _OPENAI_MODEL_MAX_SECONDS / upload_limit",
    "tools/transcription_tools.py::_get_provider / _transcribe_prepared_audio (format, size, duration gates)",
    "tools/voice_mode.py::SILENCE_RMS_THRESHOLD / SILENCE_DURATION_SECONDS / barge-in constants / listen_for_speech",
    "tools/voice_mode_transcript.py::is_voice_stop_phrase / is_whisper_hallucination / is_tts_echo",
    "tools/voice_live.py::voice_chat_mode (chained | gpt-live)",
    "tools/wake_word.py::_DEFAULTS / _clamped / _sensitivity / _confirmation_frames / resolve_capture_mode / wake_surface_enabled / check_wake_word_requirements",
    "tools/wake_word_engines.py::_OpenWakeWordEngine.process (score threshold + confirmation streak)",
    "gateway/run_voice.py::_should_send_voice_reply (voice-vs-text reply routing)",
    "gateway/platforms/base.py::_should_auto_tts_for_chat / _wants_auto_tts",
    "hermes_cli/config_defaults.py::DEFAULT_CONFIG['tts'/'stt'/'wake_word'] + config_defaults_voice.py::VOICE_DEFAULTS",
    "rust/hermes_backend/src/voice_route.rs + rust/hermes_config/src/config_defaults_voice.rs (existing pure cores; read, not duplicated)",
    "hermes_cli/AGENTS.md (.env secrets only; config.yaml settings; profile scope)",
]
PARTIAL = (
    "no fs/mic/socket/clock/env/credential reads; credentials are injected booleans, scores/sizes/durations are injected facts; "
    "audio capture, SDK installs, ffmpeg, network synthesis/transcription and lock ownership stay host-owned; "
    "general fuzzy TTS-echo similarity stays host-owned (the core ports the exact-equality/exact-window subset); "
    "model-route binding stays in voice_route.rs, defaults/record-key in config_defaults_voice.rs"
)


# ---------------------------------------------------------------------------
# ast extraction + freshness asserts
# ---------------------------------------------------------------------------


def _parse(rel: str) -> ast.Module:
    return ast.parse((_REPO / rel).read_text(encoding="utf-8"), filename=rel)


def _text(rel: str) -> str:
    return (_REPO / rel).read_text(encoding="utf-8")


def _assignments(tree: ast.Module) -> dict[str, ast.AST | None]:
    out: dict[str, ast.AST | None] = {}
    for node in tree.body:
        if isinstance(node, ast.Assign):
            targets = node.targets
        elif isinstance(node, ast.AnnAssign):
            targets = [node.target]
        else:
            continue
        for target in targets:
            if isinstance(target, ast.Name):
                out[target.id] = node.value
    return out


def _functions(tree: ast.Module) -> set[str]:
    return {
        node.name for node in tree.body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _lit(node: ast.AST | None, env: dict[str, Any] | None = None) -> Any:
    """Evaluate a top-level literal, incl. `frozenset({...})`, `set({...})`, small
    arithmetic, `re.compile(r"...")` and names resolved from *env*."""
    if node is None:
        return None
    if isinstance(node, ast.Name) and env is not None and node.id in env:
        return env[node.id]
    if isinstance(node, ast.Dict):
        return {
            _lit(key, env): _lit(value, env)
            for key, value in zip(node.keys, node.values)
        }
    if isinstance(node, (ast.Set, ast.List, ast.Tuple)):
        values = [_lit(element, env) for element in node.elts]
        if isinstance(node, ast.Set):
            return set(values)
        if isinstance(node, ast.Tuple):
            return tuple(values)
        return values
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in {"frozenset", "set", "tuple", "list"}
        and node.args
    ):
        return _lit(node.args[0], env)
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Attribute)
        and node.func.attr == "compile"
        and node.args
    ):
        return _lit(node.args[0], env)
    if isinstance(node, ast.BinOp):
        left, right = _lit(node.left, env), _lit(node.right, env)
        if isinstance(left, (int, float)) and isinstance(right, (int, float)):
            if isinstance(node.op, ast.Mult):
                return left * right
            if isinstance(node.op, ast.Add):
                return left + right
            if isinstance(node.op, ast.Sub):
                return left - right
            if isinstance(node.op, ast.Div):
                return left / right
        if isinstance(node.op, ast.BitOr) and isinstance(left, (set, frozenset)) and isinstance(right, (set, frozenset)):
            return left | right
    try:
        return ast.literal_eval(node)
    except (ValueError, TypeError, SyntaxError):
        return None


def _dict_keys(node: ast.AST | None) -> list[str]:
    """Ordered string keys of a literal dict (the dict may contain lambdas)."""
    if not isinstance(node, ast.Dict):
        return []
    out: list[str] = []
    for key in node.keys:
        value = _lit(key)
        if isinstance(value, str):
            out.append(value)
    return out


def _wake_defaults_value() -> dict[str, Any]:
    """`wake_word._DEFAULTS` with its one named literal resolved (no import)."""
    return dict(
        _lit(
            _WAKE["_DEFAULTS"],
            {"_DEFAULT_CONFIRMATION_FRAMES": _lit(_WAKE["_DEFAULT_CONFIRMATION_FRAMES"])},
        )
    )


_TTS = _assignments(_parse("tools/tts_tool.py"))
_DELIVERY = _assignments(_parse("tools/tts_tool_delivery.py"))
_CMD = _assignments(_parse("tools/tts_command_provider.py"))
_PROVIDERS = _assignments(_parse("tools/tts_tool_providers.py"))
_COMMON = _assignments(_parse("tools/transcription_common.py"))
_CHUNK = _assignments(_parse("tools/transcription_chunking.py"))
_VOICE_TRANSCRIPT = _assignments(_parse("tools/voice_mode_transcript.py"))
_VOICE_LIVE = _assignments(_parse("tools/voice_live.py"))
_VOICE_MODE = _assignments(_parse("tools/voice_mode.py"))
_WAKE = _assignments(_parse("tools/wake_word.py"))
_DEFAULTS_CFG = _assignments(_parse("hermes_cli/config_defaults.py"))
_VOICE_DEFAULTS_FILE = _assignments(_parse("hermes_cli/config_defaults_voice.py"))

_TTS_FUNCS = _functions(_parse("tools/tts_tool.py"))
_DELIVERY_FUNCS = _functions(_parse("tools/tts_tool_delivery.py"))
_COMMON_FUNCS = _functions(_parse("tools/transcription_common.py"))
_TRANSCRIBE_FUNCS = _functions(_parse("tools/transcription_tools.py"))
_VOICE_TRANSCRIPT_FUNCS = _functions(_parse("tools/voice_mode_transcript.py"))
_WAKE_FUNCS = _functions(_parse("tools/wake_word.py"))


def _assert_sources() -> None:
    """Fail loudly if any pinned source fact the mirror/Rust core relies on drifts."""
    # --- TTS ---
    assert _lit(_TTS["DEFAULT_PROVIDER"]) == "edge"
    assert set(_lit(_TTS["OPUS_VOICE_PLATFORMS"])) == {
        "telegram", "matrix", "feishu", "whatsapp", "signal"
    }
    assert set(_lit(_TTS["_NATIVE_OPUS_PROVIDERS"])) == {
        "openai", "elevenlabs", "mistral", "gemini"
    }
    assert set(_lit(_TTS["_FFMPEG_OPUS_PROVIDERS"])) == {
        "edge", "neutts", "minimax", "xai", "kittentts", "piper"
    }
    assert _lit(_TTS["_ELEVENLABS_VOICE_ID_RE"]) == "^[A-Za-z0-9]{8,64}$"
    assert _lit(_TTS["_SDK_ON_DEMAND"]) == {
        "edge": ("edge-tts", None),
        "elevenlabs": ("tts-premium", "ELEVENLABS_API_KEY"),
        "mistral": ("mistral", "MISTRAL_API_KEY"),
    }
    tts_text = _text("tools/tts_tool.py")
    assert 'return "openai" if provider == NOUS_MANAGED_PROVIDER else provider' in tts_text
    assert "max(0.25, min(4.0, float(speed)))" in tts_text
    assert {"_get_provider", "_apply_call_overrides", "_apply_voice_override",
            "elevenlabs_voice_selection_active", "_finalize_voice_delivery",
            "check_tts_requirements"} <= _TTS_FUNCS
    prov_text = _text("tools/tts_tool_providers.py") + "\n" + tts_text
    for env_name in (
        "ELEVENLABS_API_KEY", "DEEPINFRA_API_KEY", "MINIMAX_API_KEY",
        "MISTRAL_API_KEY", "GEMINI_API_KEY", "GOOGLE_API_KEY", "XAI_API_KEY",
    ):
        assert env_name in prov_text
    assert _lit(_PROVIDERS["DEFAULT_ELEVENLABS_MODEL_ID"]) == "eleven_multilingual_v2"
    assert _lit(_DELIVERY["FALLBACK_MAX_TEXT_LENGTH"]) == 4000
    assert _lit(_DELIVERY["PROVIDER_MAX_TEXT_LENGTH"]) == {
        "edge": 5000, "openai": 4096, "xai": 15000, "minimax": 10000,
        "mistral": 4000, "gemini": 32000, "elevenlabs": 10000,
        "neutts": 2000, "kittentts": 2000, "piper": 5000,
    }
    assert _lit(_DELIVERY["ELEVENLABS_MODEL_MAX_TEXT_LENGTH"]) == {
        "eleven_v3": 5000, "eleven_ttv_v3": 5000,
        "eleven_multilingual_v2": 10000, "eleven_multilingual_v1": 10000,
        "eleven_english_sts_v2": 10000, "eleven_english_sts_v1": 10000,
        "eleven_flash_v2": 30000, "eleven_flash_v2_5": 40000,
    }
    delivery_text = _text("tools/tts_tool_delivery.py")
    assert "prov_cfg.get(\"max_text_length\")" in delivery_text
    assert "re.split(r\"(?<=[.!?;:,])\\s+\", normalized)" in delivery_text
    assert "slice_oversized=True" in delivery_text
    assert {"_resolve_max_text_length", "_positive_int", "_split_text_for_tts",
            "_pack_under_cap", "_split_oversized_sentence"} <= _DELIVERY_FUNCS
    assert _lit(_CMD["DEFAULT_COMMAND_TTS_MAX_TEXT_LENGTH"]) == 5000
    assert set(_lit(_CMD["BUILTIN_TTS_PROVIDERS"])) == {
        "edge", "elevenlabs", "openai", "deepinfra", "minimax", "xai", "mistral",
        "gemini", "neutts", "kittentts", "piper",
    }

    # --- STT ---
    assert _lit(_COMMON["MAX_FILE_SIZE"]) == 25 * 1024 * 1024
    assert set(_lit(_COMMON["SUPPORTED_FORMATS"])) == {
        ".mp3", ".mp4", ".mpeg", ".mpga", ".m4a", ".wav", ".webm", ".ogg",
        ".oga", ".opus", ".aac", ".flac", ".caf",
    }
    assert _lit(_COMMON["DEFAULT_PROVIDER"]) == "local"
    assert set(_lit(_COMMON["BUILTIN_STT_PROVIDERS"])) == {
        "local", "local_command", "groq", "openai", "mistral", "xai", "elevenlabs", "deepinfra"
    }
    _mb = _lit(_CHUNK["_MB"])
    assert _mb == 1024 * 1024
    provider_bytes = _lit(_CHUNK["_PROVIDER_MAX_BYTES"], {"_MB": _mb})
    assert provider_bytes == {
        "openai": 25 * _mb, "groq": 25 * _mb,
        "mistral": 500 * _mb, "xai": 500 * _mb,
        "elevenlabs": 5 * 1024 * _mb - 1,
    }
    assert _lit(_CHUNK["_PROVIDER_MAX_SECONDS"]) == {"mistral": 3600.0}
    assert _lit(_CHUNK["_OPENAI_MODEL_MAX_SECONDS"]) == {
        "gpt-4o-transcribe": 450.0, "gpt-4o-mini-transcribe": 450.0, "whisper-1": 600.0
    }
    assert _dict_keys(_CHUNK["_PROVIDER_MAX_SECONDS"]) == ["mistral"]
    stt_text = _text("tools/transcription_tools.py")
    assert "return \"none\"" in stt_text and "if explicit:" in stt_text
    assert "return _resolve_explicit_provider(provider)" in stt_text
    assert {"_get_provider", "_resolve_explicit_provider", "is_stt_enabled",
            "_transcribe_prepared_audio", "_is_local_stt_provider"} <= _TRANSCRIBE_FUNCS
    audio_text = _text("tools/transcription_audio.py")
    assert "_validate_audio_source_file" in audio_text and "file_size > MAX_FILE_SIZE" in audio_text
    assert {"_validate_audio_file", "_validate_audio_file_size",
            "_validate_audio_source_file"} <= _functions(_parse("tools/transcription_audio.py"))
    chunk_text = _text("tools/transcription_chunking.py")
    assert "duration <= max_seconds" in chunk_text
    assert {"upload_limit", "_fits", "exceeds_upload_limit"} <= _functions(_parse("tools/transcription_chunking.py"))

    # --- voice-mode turn routing ---
    assert _lit(_VOICE_MODE["SAMPLE_RATE"]) == 16000
    assert _lit(_VOICE_MODE["SILENCE_RMS_THRESHOLD"]) == 200
    assert _lit(_VOICE_MODE["SILENCE_DURATION_SECONDS"]) == 3.0
    assert _lit(_VOICE_MODE["PLAYBACK_MIN_TRIGGER"]) == 1500.0
    assert _lit(_VOICE_MODE["TRIGGER_CEILING"]) == 4000.0
    assert _lit(_VOICE_MODE["DEFAULT_BARGE_MULTIPLIER"]) == 3.0
    assert "listen_for_speech" in _functions(_parse("tools/voice_mode.py"))
    assert set(_lit(_VOICE_TRANSCRIPT["WHISPER_HALLUCINATIONS"])) >= {
        "thank you", "thanks for watching", "bye", "the end", "amara.org"
    }
    assert _lit(_VOICE_TRANSCRIPT["DEFAULT_VOICE_STOP_PHRASES"]) == ("stop",)
    assert _lit(_VOICE_TRANSCRIPT["DEFAULT_TTS_ECHO_SIMILARITY_THRESHOLD"]) == 0.6
    assert _lit(_VOICE_TRANSCRIPT["MIN_FRAGMENT_LENGTH_FOR_ECHO"]) == 10
    assert {"is_voice_stop_phrase", "is_whisper_hallucination",
            "is_tts_echo"} <= _VOICE_TRANSCRIPT_FUNCS
    assert _lit(_VOICE_LIVE["CHAINED_MODE"]) == "chained"
    assert _lit(_VOICE_LIVE["GPT_LIVE_MODE"]) == "gpt-live"
    live_text = _text("tools/voice_live.py")
    assert 'mode in {GPT_LIVE_MODE, "gptlive", "live"}' in live_text
    run_voice_text = _text("gateway/run_voice.py")
    assert 'voice_mode == "voice_only" and is_voice_input' in run_voice_text
    assert '"all", "voice_only"' in _text("gateway/run_voice.py")
    base_text = _text("gateway/platforms/base.py")
    assert "chat_id not in self._auto_tts_disabled_chats" in base_text
    assert "event.message_type == MessageType.VOICE and text_content and not media_files" in base_text
    voice_defaults = _lit(_VOICE_DEFAULTS_FILE["VOICE_DEFAULTS"])
    assert voice_defaults["voice_chat_mode"] == "chained"
    assert voice_defaults["auto_tts"] is False
    assert voice_defaults["auto_tts_mode"] == "all"
    assert voice_defaults["client_direct"] is True
    assert tuple(voice_defaults["stop_phrases"]) == ("stop",)
    cfg = _DEFAULTS_CFG["DEFAULT_CONFIG"]
    assert isinstance(cfg, ast.Dict)

    # --- wake word ---
    wake_defaults = _wake_defaults_value()
    assert wake_defaults == {
        "enabled": False, "surface": "auto", "input_device": None, "capture": "auto",
        "provider": "auto", "phrase": "hey hermes", "sensitivity": 0.6,
        "confirmation_frames": 3, "start_new_session": True,
    }
    assert _lit(_WAKE["_FIRE_COOLDOWN_SECONDS"]) == 2.0
    assert _lit(_WAKE["_DEFAULT_CONFIRMATION_FRAMES"]) == 3
    assert _lit(_WAKE["_SILENCE_PEAK"]) == 10
    assert _lit(_WAKE["_SILENCE_ALERT_SECONDS"]) == 10
    assert tuple(_lit(_WAKE["_PROVIDER_PREFERENCE"])) == (
        "openwakeword", "sherpa", "porcupine"
    )
    assert set(_lit(_WAKE["_BUNDLED_MODEL_ALIASES"])) == {
        "", "hey_hermes", "hey hermes", "hermes"
    }
    wake_provider_keys = _dict_keys(_WAKE["_PROVIDERS"])
    assert "porcupine" in wake_provider_keys
    for alias in ("sherpa", "sherpa-onnx", "kws", "open", "openwakeword", "oww", "local"):
        assert f'"{alias}"' in _text("tools/wake_word.py")
    assert {"_clamped", "_sensitivity", "_confirmation_frames", "wake_phrase",
            "resolve_capture_mode", "wake_surface_enabled",
            "check_wake_word_requirements"} <= _WAKE_FUNCS
    wake_text = _text("tools/wake_word.py")
    assert "return min(max(n, lo), hi)" in wake_text
    assert 'if raw in ("client", "remote", "external")' in wake_text
    engines_text = _text("tools/wake_word_engines.py")
    assert "if score >= self._threshold:" in engines_text
    assert "self._confirm_streak >= self._confirm_needed" in engines_text
    assert "0.05 + 0.4 * ww._sensitivity(cfg)" in engines_text

    # --- config / AGENTS boundaries + the two existing pure cores ---
    assert ".env = SECRETS ONLY" in _text("hermes_cli/AGENTS.md")
    assert "config.yaml" in _text("hermes_cli/AGENTS.md")
    assert "profile" in _text("hermes_cli/AGENTS.md")
    voice_route = _text("rust/hermes_backend/src/voice_route.rs")
    assert "pub fn decide_voice_route" in voice_route
    voice_defaults_core = _text("rust/hermes_config/src/config_defaults_voice.rs")
    assert "pub fn voice_defaults_block" in voice_defaults_core


_assert_sources()

# Constants are read from the live source, not retyped here.
DEFAULT_TTS_PROVIDER: str = _lit(_TTS["DEFAULT_PROVIDER"])
FALLBACK_MAX_TEXT_LENGTH: int = _lit(_DELIVERY["FALLBACK_MAX_TEXT_LENGTH"])
PROVIDER_MAX_TEXT_LENGTH: dict[str, int] = dict(_lit(_DELIVERY["PROVIDER_MAX_TEXT_LENGTH"]))
ELEVENLABS_MODEL_MAX_TEXT_LENGTH: dict[str, int] = dict(_lit(_DELIVERY["ELEVENLABS_MODEL_MAX_TEXT_LENGTH"]))
DEFAULT_COMMAND_TTS_MAX_TEXT_LENGTH: int = _lit(_CMD["DEFAULT_COMMAND_TTS_MAX_TEXT_LENGTH"])
DEFAULT_ELEVENLABS_MODEL_ID: str = _lit(_PROVIDERS["DEFAULT_ELEVENLABS_MODEL_ID"])
VOICE_ID_PATTERN: str = _lit(_TTS["_ELEVENLABS_VOICE_ID_RE"])
OPUS_VOICE_PLATFORMS: tuple[str, ...] = tuple(sorted(_lit(_TTS["OPUS_VOICE_PLATFORMS"])))
NATIVE_OPUS_PROVIDERS: tuple[str, ...] = tuple(sorted(_lit(_TTS["_NATIVE_OPUS_PROVIDERS"])))
FFMPEG_OPUS_PROVIDERS: tuple[str, ...] = tuple(sorted(_lit(_TTS["_FFMPEG_OPUS_PROVIDERS"])))
BUILTIN_TTS_PROVIDERS: tuple[str, ...] = tuple(sorted(_lit(_CMD["BUILTIN_TTS_PROVIDERS"])))
SDK_ON_DEMAND: dict[str, tuple[str, str | None]] = dict(_lit(_TTS["_SDK_ON_DEMAND"]))

SUPPORTED_STT_FORMATS: tuple[str, ...] = tuple(sorted(_lit(_COMMON["SUPPORTED_FORMATS"])))
MAX_STT_FILE_BYTES: int = _lit(_COMMON["MAX_FILE_SIZE"])
STT_PROVIDER_MAX_BYTES: dict[str, int] = dict(_lit(_CHUNK["_PROVIDER_MAX_BYTES"], {"_MB": _lit(_CHUNK["_MB"])}))
STT_PROVIDER_MAX_SECONDS: dict[str, float] = dict(_lit(_CHUNK["_PROVIDER_MAX_SECONDS"]))
OPENAI_MODEL_MAX_SECONDS: dict[str, float] = dict(_lit(_CHUNK["_OPENAI_MODEL_MAX_SECONDS"]))
BUILTIN_STT_PROVIDERS: tuple[str, ...] = tuple(sorted(_lit(_COMMON["BUILTIN_STT_PROVIDERS"])))
STT_CLOUD_PRIORITY: tuple[str, ...] = tuple(_dict_keys(_assignments(_parse("tools/transcription_tools.py"))["_CLOUD_PROVIDER_SPECS"]))
assert STT_CLOUD_PRIORITY == ("groq", "openai", "mistral", "xai", "elevenlabs", "deepinfra")

WHISPER_HALLUCINATIONS: tuple[str, ...] = tuple(sorted(_lit(_VOICE_TRANSCRIPT["WHISPER_HALLUCINATIONS"])))
DEFAULT_VOICE_STOP_PHRASES: tuple[str, ...] = tuple(_lit(_VOICE_TRANSCRIPT["DEFAULT_VOICE_STOP_PHRASES"]))
TTS_ECHO_THRESHOLD: float = _lit(_VOICE_TRANSCRIPT["DEFAULT_TTS_ECHO_SIMILARITY_THRESHOLD"])
MIN_FRAGMENT_FOR_ECHO: int = _lit(_VOICE_TRANSCRIPT["MIN_FRAGMENT_LENGTH_FOR_ECHO"])
CHAINED_MODE: str = _lit(_VOICE_LIVE["CHAINED_MODE"])
GPT_LIVE_MODE: str = _lit(_VOICE_LIVE["GPT_LIVE_MODE"])

WAKE_DEFAULTS: dict[str, Any] = _wake_defaults_value()
WAKE_PREFERENCE: tuple[str, ...] = tuple(_lit(_WAKE["_PROVIDER_PREFERENCE"]))
WAKE_FIRE_COOLDOWN: float = _lit(_WAKE["_FIRE_COOLDOWN_SECONDS"])
WAKE_SILENCE_PEAK: int = _lit(_WAKE["_SILENCE_PEAK"])
WAKE_SILENCE_ALERT_SECONDS: float = _lit(_WAKE["_SILENCE_ALERT_SECONDS"])

# Credential ENV NAMES only (never values), pinned by the assert block above.
TTS_CREDENTIAL_ENV_NAMES: dict[str, str | None] = {
    "edge": None, "elevenlabs": "ELEVENLABS_API_KEY", "openai": "OPENAI_API_KEY",
    "deepinfra": "DEEPINFRA_API_KEY", "minimax": "MINIMAX_API_KEY",
    "xai": "XAI_API_KEY", "gemini": "GEMINI_API_KEY", "mistral": "MISTRAL_API_KEY",
    "neutts": None, "kittentts": None, "piper": None,
}
TTS_REASON_EMPTY = "Text is required"
TTS_REASON_VOICE_ID = "invalid ElevenLabs voice_id"
TTS_REASON_CREDENTIAL_SUFFIX = " not set"
TTS_REASON_UNAVAILABLE = "No TTS provider available"
STT_REASON_DISABLED = "STT is disabled"
STT_REASON_NO_PROVIDER = "No STT provider available"
STT_REASON_UNREGISTERED = "STT provider not registered"
STT_REASON_SECRET_STORE = "Credential store cannot be transcribed"
STT_REASON_SYMLINK = "Path is a symbolic link"
STT_REASON_MISSING = "Audio file not found"
STT_REASON_NOT_FILE = "Path is not a file"
STT_REASON_FORMAT = "Unsupported format"
STT_REASON_SIZE = "File too large"
STT_REASON_DURATION = "Audio exceeds provider duration cap"
TURN_REASON_STOP = "voice stop phrase"
TURN_REASON_HALLUCINATION = "transcript is a whisper hallucination"
TURN_REASON_ECHO = "transcript is TTS self-capture"
TURN_REASON_EMPTY = "empty reply"
TURN_REASON_PLATFORM = "platform has no voice delivery"
TURN_REASON_MODE = "voice mode is off"
TURN_REASON_DEDUP = "TTS already used this turn"
TURN_REASON_GPT_LIVE = "gpt-live owns this turn"
WAKE_REASON_DISABLED = "wake word disabled"
WAKE_REASON_SURFACE = "wake word not enabled for this surface"
WAKE_REASON_UNAVAILABLE = "wake word requirements not met"
WAKE_REASON_SILENT = "microphone delivers only silence"


# ---------------------------------------------------------------------------
# deterministic Python mirror of the Rust decision core
# ---------------------------------------------------------------------------


def _positive_int(value: Any) -> int | None:
    return value if type(value) is int and value > 0 else None


def _clamp(value: float, lo: float, hi: float) -> float:
    return min(max(value, lo), hi)


def _valid_voice_id(value: str) -> bool:
    """Mirror of the pinned `^[A-Za-z0-9]{8,64}$` (no regex needed in Rust)."""
    return 8 <= len(value) <= 64 and all(c.isascii() and c.isalnum() for c in value)


def _tts_provider(raw: str) -> str:
    provider = (raw or DEFAULT_TTS_PROVIDER).lower().strip()
    return "openai" if provider == "nous" else provider or DEFAULT_TTS_PROVIDER


def _tts_max_text_length(f: dict) -> int:
    provider = _tts_provider(f["configured_provider"])
    override = _positive_int(f["max_text_length_override"])
    if override:
        return override
    if provider == "elevenlabs":
        model = str(f["elevenlabs_model_id"] or DEFAULT_ELEVENLABS_MODEL_ID).strip()
        mapped = ELEVENLABS_MODEL_MAX_TEXT_LENGTH.get(model)
        if mapped:
            return mapped
    if provider in PROVIDER_MAX_TEXT_LENGTH:
        return PROVIDER_MAX_TEXT_LENGTH[provider]
    if provider not in BUILTIN_TTS_PROVIDERS and f["command_provider"]:
        return _positive_int(f["named_command_max_text_length"]) or DEFAULT_COMMAND_TTS_MAX_TEXT_LENGTH
    return FALLBACK_MAX_TEXT_LENGTH


def _pack_under_cap(pieces: list[str], max_chars: int, *, slice_oversized: bool = False) -> list[str]:
    chunks: list[str] = []
    current = ""
    for piece in pieces:
        if slice_oversized and len(piece) > max_chars:
            if current:
                chunks.append(current)
                current = ""
            chunks.extend(piece[i:i + max_chars] for i in range(0, len(piece), max_chars))
            continue
        candidate = f"{current} {piece}".strip()
        if current and len(candidate) > max_chars:
            chunks.append(current)
            current = piece
        else:
            current = candidate
    if current:
        chunks.append(current)
    return chunks


def _split_text_for_tts(text: str, max_chars: int) -> list[str]:
    if max_chars <= 0:
        max_chars = FALLBACK_MAX_TEXT_LENGTH
    normalized = " ".join((text or "").split())
    if not normalized:
        return []
    if len(normalized) <= max_chars:
        return [normalized]
    expanded: list[str] = []
    for sentence in filter(None, (s.strip() for s in re.split(r"(?<=[.!?;:,])\s+", normalized))):
        if len(sentence) <= max_chars:
            expanded.append(sentence)
        else:
            expanded.extend(_pack_under_cap(sentence.split(), max_chars, slice_oversized=True))
    return _pack_under_cap(expanded, max_chars)


def _tts_voice_compatible(f: dict, provider: str) -> bool:
    if f["command_provider"]:
        return bool(f["voice_compatible_opt_in"])
    if provider not in BUILTIN_TTS_PROVIDERS:
        return bool(f["voice_compatible_opt_in"])
    if f["want_opus"] and provider in FFMPEG_OPUS_PROVIDERS and not f["output_is_ogg"]:
        return True
    return provider in NATIVE_OPUS_PROVIDERS and f["want_opus"] and f["output_is_ogg"]


def tts_decision(f: dict) -> dict:
    provider = _tts_provider(f["configured_provider"])
    speed = _clamp(float(f["speed"]), 0.25, 4.0) if f["speed"] is not None else None
    max_len = _tts_max_text_length(f)
    selection_active = provider == "elevenlabs" and not f["command_provider"]
    override_applied = False
    verdict, reason = "ready", ""

    if not (f["text"] or "").strip():
        verdict, reason = "refused_empty_text", TTS_REASON_EMPTY
    else:
        voice_id = (f["voice_id"] or "").strip()
        if voice_id and selection_active and not _valid_voice_id(voice_id):
            verdict, reason = "refused_invalid_voice_id", TTS_REASON_VOICE_ID
        else:
            override_applied = bool(voice_id) and selection_active
            cred_name = TTS_CREDENTIAL_ENV_NAMES.get(provider)
            if cred_name and not f["credential_present"]:
                verdict, reason = "refused_missing_credential", cred_name + TTS_REASON_CREDENTIAL_SUFFIX
            elif not f["command_provider"] and provider in BUILTIN_TTS_PROVIDERS and not f["base_ready"]:
                # `_ready_after_first_use_install`: only on-demand SDKs can install, and only
                # when the platform allows it AND this provider's credential is already present.
                can_install = (
                    provider in SDK_ON_DEMAND
                    and f["platform_supported"]
                    and f["lazy_installs_allowed"]
                    and (not cred_name or f["credential_present"])
                )
                if not can_install:
                    verdict, reason = "refused_provider_unavailable", TTS_REASON_UNAVAILABLE
            elif not f["command_provider"] and provider not in BUILTIN_TTS_PROVIDERS and not f["plugin_available"]:
                verdict, reason = "refused_provider_unavailable", TTS_REASON_UNAVAILABLE

    chunks = _split_text_for_tts(f["text"], max_len) if verdict == "ready" else []
    return {
        "provider": provider,
        "speed": speed,
        "voice_selection_active": selection_active,
        "voice_override_applied": override_applied,
        "max_text_length": max_len,
        "chunks": chunks,
        "chunk_count": len(chunks),
        "voice_compatible": _tts_voice_compatible(f, provider) if verdict == "ready" else False,
        "verdict": verdict,
        "reason": reason,
    }


def _stt_provider(f: dict) -> str:
    if not f["enabled"]:
        return "none"
    avail = f["availability"]
    if f["provider_is_explicit"]:
        provider = str(f["explicit_provider"] or "").strip().lower()
        if provider == "nous":
            provider = "openai"
        if provider == "local" and not f["local_selection_in_config"]:
            pass  # legacy seeded default: raw selection only counts as explicit
        elif provider in ("local", "local_command"):
            return provider if avail[provider] else "none"
        elif provider:
            if provider in BUILTIN_STT_PROVIDERS:
                return provider if avail[provider] else "none"
            return provider  # unknown explicit names pass through to the dispatcher
    if avail["local"]:
        return "local"
    for name in STT_CLOUD_PRIORITY:
        if avail[name]:
            return name
    return "none"


def stt_decision(f: dict) -> dict:
    provider = _stt_provider(f)
    max_bytes, max_seconds = upload_limit(provider, f["provider_model"])
    verdict, reason = "accepted", ""

    if not f["enabled"]:
        verdict, reason = "refused_disabled", STT_REASON_DISABLED
    elif f["secret_store_path"]:
        verdict, reason = "refused_secret_store", STT_REASON_SECRET_STORE
    elif f["is_symlink"]:
        verdict, reason = "refused_symlink", STT_REASON_SYMLINK
    elif not f["file_exists"]:
        verdict, reason = "refused_missing_file", STT_REASON_MISSING
    elif not f["is_regular_file"]:
        verdict, reason = "refused_not_regular_file", STT_REASON_NOT_FILE
    elif str(f["suffix"]).lower() not in SUPPORTED_STT_FORMATS:
        verdict, reason = "refused_unsupported_format", STT_REASON_FORMAT
    elif f["is_silk"] and f["size_bytes"] > MAX_STT_FILE_BYTES:
        verdict, reason = "refused_oversized", STT_REASON_SIZE
    elif provider == "none":
        verdict, reason = "refused_no_provider", STT_REASON_NO_PROVIDER
    elif provider not in BUILTIN_STT_PROVIDERS and not f["custom_provider_available"]:
        verdict, reason = "refused_unregistered_provider", STT_REASON_UNREGISTERED
    else:
        remote = provider not in ("local", "local_command")
        duration = f["duration_seconds"]
        exceeds = remote and (
            f["size_bytes"] > max_bytes
            or (max_seconds is not None and duration is not None and duration > max_seconds)
        )
        if exceeds:
            if f["size_bytes"] > max_bytes:
                verdict, reason = "refused_oversized", STT_REASON_SIZE
            else:
                verdict, reason = "refused_duration", STT_REASON_DURATION

    return {
        "provider": provider,
        "max_bytes": max_bytes,
        "max_seconds": max_seconds,
        "exceeds_upload_limit": verdict in ("refused_oversized", "refused_duration"),
        "verdict": verdict,
        "reason": reason,
    }


def upload_limit(provider: str, model: str) -> tuple[int, float | None]:
    max_seconds = STT_PROVIDER_MAX_SECONDS.get(provider)
    if provider == "openai":
        max_seconds = OPENAI_MODEL_MAX_SECONDS.get(model or "")
    return STT_PROVIDER_MAX_BYTES.get(provider, MAX_STT_FILE_BYTES), max_seconds


def _voice_chat_mode(raw: str) -> str:
    mode = str(raw or CHAINED_MODE).strip().lower().replace("_", "-")
    return GPT_LIVE_MODE if mode in {GPT_LIVE_MODE, "gptlive", "live"} else CHAINED_MODE


def _is_stop_phrase(transcript: str, stop_phrases: list[str]) -> bool:
    cleaned = (transcript or "").strip().lower().strip(".,!?;: \t\n\"'")
    return bool(cleaned) and cleaned in stop_phrases


def _is_hallucination(transcript: str) -> bool:
    cleaned = (transcript or "").strip().lower()
    if not cleaned:
        return True
    if cleaned.rstrip(".!") in WHISPER_HALLUCINATIONS:
        return True
    # Conservative subset of `_HALLUCINATION_REPEAT_RE`.
    if all(c.isspace() or c in ".,!" for c in cleaned):
        return True
    words = cleaned.split()
    i, allowed = 0, {"thanks", "bye", "you", "ok", "okay"}
    while i < len(words):
        word = words[i].strip(".,!")
        if word == "thank" and i + 1 < len(words) and words[i + 1].strip(".,!") == "you":
            i += 2
        elif word == "the" and i + 1 < len(words) and words[i + 1].strip(".,!") == "end":
            i += 2
        elif word in allowed:
            i += 1
        else:
            return False
    return True


def _is_tts_echo(transcript: str, spoken: str, threshold: float) -> bool:
    a = re.sub(r"\s+", " ", transcript or "").strip().lower()
    b = re.sub(r"\s+", " ", spoken or "").strip().lower()
    if not a or not b:
        return False
    # Exact-equality / exact-window subset of difflib.SequenceMatcher's ratio >= threshold.
    if a == b or (len(a) >= MIN_FRAGMENT_FOR_ECHO and len(a) < len(b) and a in b):
        return threshold <= 1.0
    return False


def turn_decision(f: dict) -> dict:
    mode = _voice_chat_mode(f["voice_chat_mode"])
    auto_mode = str(f["auto_tts_mode"] or "all").strip().lower()
    if auto_mode not in {"all", "voice_only"}:
        auto_mode = "all"
    stop = _is_stop_phrase(f["transcript"], f["stop_phrases"])
    hallucination = _is_hallucination(f["transcript"])
    echo = _is_tts_echo(f["transcript"], f["spoken_text"], f["tts_echo_threshold"])
    verdict, reason = "text_only", ""

    if mode == GPT_LIVE_MODE:
        verdict, reason = "gpt_live_delegated", TURN_REASON_GPT_LIVE
    elif stop:
        verdict, reason = "end_voice", TURN_REASON_STOP
    elif hallucination:
        verdict, reason = "ignore", TURN_REASON_HALLUCINATION
    elif echo:
        verdict, reason = "ignore", TURN_REASON_ECHO
    elif not f["response_nonempty"]:
        reason = TURN_REASON_EMPTY
    elif f["platform"] in ("a2a", "local"):
        reason = TURN_REASON_PLATFORM
    elif f["explicit_voice_mode"] == "off":
        reason = TURN_REASON_MODE
    else:
        explicit = f["explicit_voice_mode"]
        if explicit == "all":
            speak = True
        elif explicit == "voice_only":
            speak = bool(f["is_voice_input"])
        else:
            speak = bool(f["auto_tts_default"]) and (auto_mode == "all" or bool(f["is_voice_input"]))
        if speak and f["is_voice_input"] and f["has_media_files"]:
            speak = False
        if speak and (f["tts_tool_called_this_turn"] or f["streaming_tts_completed"]):
            speak, reason = False, TURN_REASON_DEDUP
        if speak:
            verdict = "speak"

    return {
        "mode": "gpt_live" if mode == GPT_LIVE_MODE else "chained",
        "verdict": verdict,
        "stop_phrase": stop,
        "hallucination": hallucination,
        "tts_echo": echo,
        "reason": reason,
    }


def _wake_provider(f: dict) -> str:
    raw = str(f["provider"] or "auto").strip().lower() or "auto"
    if raw != "auto":
        return raw
    supported = f["supported"]
    for name in WAKE_PREFERENCE:
        if supported[name]:
            return name
    return "porcupine"


def _wake_capture(f: dict) -> str:
    if f["force_local"]:
        return "local"
    raw = str(f["capture"] or "auto").strip().lower()
    if raw in ("client", "remote", "external"):
        return "client"
    return "client" if raw != "local" and f["prefer_client"] and not f["local_input_ready"] else "local"


def wake_decision(f: dict) -> dict:
    enabled = bool(f["enabled"])
    provider = _wake_provider(f)
    capture = _wake_capture(f)
    want = str(f["surface"] or "auto").strip().lower() or "auto"
    surface_eligible = enabled and want in ("auto", str(f["this_surface"]).strip().lower())
    sensitivity = _clamp(float(f["sensitivity"]), 0.0, 1.0)
    confirmations = int(_clamp(int(f["confirmation_frames"]), 1, 10))

    deps, lazy = bool(f["deps_available"]), bool(f["lazy_installs_allowed"])
    platform_ok = deps or bool(f["supported"].get(provider, False))
    key_ok = provider != "porcupine" or bool(f["porcupine_key_present"])
    mic_ok = (deps or lazy) if capture == "client" else ((deps and f["audio_available"]) or (not deps and lazy))
    available = platform_ok and key_ok and bool(f["stt_ready"]) and bool(f["tts_ready"]) and mic_ok

    streak, candidate = 0, False
    for frame in f["frame_scores"]:
        if any(score >= sensitivity for score in frame):
            streak += 1
            if streak >= confirmations:
                candidate, streak = True, 0
        else:
            streak = 0
    fired = candidate and f["seconds_since_last_fire"] >= WAKE_FIRE_COOLDOWN
    silent = f["peak"] <= WAKE_SILENCE_PEAK and f["silent_seconds"] >= WAKE_SILENCE_ALERT_SECONDS

    verdict, reason = "listening", ""
    if not enabled:
        verdict, reason = "disabled", WAKE_REASON_DISABLED
    elif not surface_eligible:
        verdict, reason = "surface_not_eligible", WAKE_REASON_SURFACE
    elif not available:
        verdict, reason = "not_available", WAKE_REASON_UNAVAILABLE
    elif silent:
        verdict, reason = "silent_mic", WAKE_REASON_SILENT
    elif fired:
        verdict, reason = "fired", ""
    elif candidate:
        verdict, reason = "cooldown_ignored", ""

    return {
        "provider": provider,
        "capture": capture,
        "surface_eligible": surface_eligible,
        "sensitivity": sensitivity,
        "confirmation_frames": confirmations,
        "available": available,
        "detected": fired,
        "silent_mic": silent,
        "verdict": verdict,
        "reason": reason,
    }


def python_mirror(facts: dict) -> dict:
    """The composed, byte-replayable verdict (field order is part of the wire shape)."""
    return {
        "tts": tts_decision(facts["tts"]),
        "stt": stt_decision(facts["stt"]),
        "turn": turn_decision(facts["turn"]),
        "wake": wake_decision(facts["wake"]),
    }


# ---------------------------------------------------------------------------
# fixture cases
# ---------------------------------------------------------------------------

DEFAULT_FACTS: dict[str, dict] = {
    "tts": {
        "configured_provider": DEFAULT_TTS_PROVIDER, "speed": None, "voice_id": None,
        "command_provider": False, "plugin_available": False, "base_ready": True,
        "credential_present": True, "platform_supported": True, "lazy_installs_allowed": True,
        "elevenlabs_model_id": DEFAULT_ELEVENLABS_MODEL_ID,
        "max_text_length_override": None, "named_command_max_text_length": None,
        "text": "Hello world.", "want_opus": False, "output_is_ogg": False,
        "voice_compatible_opt_in": False,
    },
    "stt": {
        "enabled": True, "provider_is_explicit": False, "explicit_provider": "",
        "local_selection_in_config": False,
        "availability": {
            "local": True, "groq": False, "openai": False, "mistral": False,
            "xai": False, "elevenlabs": False, "deepinfra": False,
        },
        "custom_provider_available": False, "provider_model": "whisper-1",
        "suffix": ".wav", "size_bytes": 1024, "duration_seconds": None,
        "is_symlink": False, "file_exists": True, "is_regular_file": True,
        "secret_store_path": False, "is_silk": False,
    },
    "turn": {
        "voice_chat_mode": CHAINED_MODE, "explicit_voice_mode": "", "auto_tts_default": False,
        "auto_tts_mode": "all", "is_voice_input": False, "response_nonempty": True,
        "tts_tool_called_this_turn": False, "streaming_tts_completed": False,
        "has_media_files": False, "platform": "telegram", "transcript": "hello there",
        "stop_phrases": list(DEFAULT_VOICE_STOP_PHRASES), "spoken_text": "",
        "tts_echo_threshold": TTS_ECHO_THRESHOLD,
    },
    "wake": {
        "enabled": True, "surface": "auto", "this_surface": "cli", "capture": "auto",
        "prefer_client": False, "force_local": False, "local_input_ready": True,
        "provider": "auto",
        "supported": {"openwakeword": True, "sherpa": False, "porcupine": False},
        "porcupine_key_present": False, "deps_available": True, "lazy_installs_allowed": True,
        "audio_available": True, "stt_ready": True, "tts_ready": True,
        "sensitivity": WAKE_DEFAULTS["sensitivity"],
        "confirmation_frames": WAKE_DEFAULTS["confirmation_frames"],
        "phrase": WAKE_DEFAULTS["phrase"], "frame_scores": [],
        "seconds_since_last_fire": 100.0, "peak": 3000, "silent_seconds": 0.0,
    },
}


def _case(case_id: str, **overrides: dict) -> dict:
    facts = {name: dict(values) for name, values in DEFAULT_FACTS.items()}
    for name, changes in overrides.items():
        facts[name].update(changes)
    return {"id": case_id, "facts": facts, "expected": python_mirror(facts)}


def build_cases() -> list[dict]:
    return [
        # TTS provider / voice / chunk limits / fail-closed credentials
        _case("tts_default_edge_ready"),
        _case("tts_nous_maps_to_openai", tts={"configured_provider": "NOUS"}),
        _case("tts_speed_clamped_low", tts={"speed": 0.1}),
        _case("tts_speed_clamped_high", tts={"speed": 9.0}),
        _case("tts_empty_text_refused", tts={"text": "   "}),
        _case("tts_elevenlabs_voice_selection_active", tts={"configured_provider": "elevenlabs"}),
        _case("tts_voice_id_valid_applied", tts={
            "configured_provider": "elevenlabs", "voice_id": "pNInz6obpgDQGcFmaJgB",
        }),
        _case("tts_voice_id_invalid_refused", tts={
            "configured_provider": "elevenlabs", "voice_id": "abc",
        }),
        _case("tts_voice_id_ignored_other_provider", tts={
            "configured_provider": "openai", "voice_id": "pNInz6obpgDQGcFmaJgB",
        }),
        _case("tts_missing_credential_refused", tts={
            "configured_provider": "elevenlabs", "credential_present": False,
        }),
        _case("tts_sdk_absent_lazy_install_ready", tts={
            "configured_provider": "elevenlabs", "base_ready": False,
        }),
        _case("tts_sdk_absent_no_lazy_refused", tts={
            "configured_provider": "elevenlabs", "base_ready": False,
            "lazy_installs_allowed": False,
        }),
        _case("tts_command_provider_ready_without_sdk", tts={
            "configured_provider": "myvoice", "command_provider": True, "base_ready": False,
        }),
        _case("tts_plugin_unavailable_refused", tts={"configured_provider": "a-plugin"}),
        _case("tts_max_text_length_override", tts={"max_text_length_override": 100}),
        _case("tts_elevenlabs_model_cap", tts={
            "configured_provider": "elevenlabs", "elevenlabs_model_id": "eleven_flash_v2_5",
        }),
        _case("tts_named_command_cap", tts={
            "configured_provider": "myvoice", "command_provider": True,
            "named_command_max_text_length": 7000,
        }),
        _case("tts_fallback_cap_unknown", tts={"configured_provider": "myvoice"}),
        _case("tts_chunking_sentences", tts={
            "text": "First sentence here. Second sentence here. Third sentence here.",
            "max_text_length_override": 25,
        }),
        _case("tts_chunking_oversized_sentence_slice", tts={
            "text": "ABCDEFGHIJKLMNOPQRSTUVWXYZ", "max_text_length_override": 10,
        }),
        _case("tts_voice_compatible_native_opus", tts={
            "configured_provider": "openai", "want_opus": True, "output_is_ogg": True,
        }),
        _case("tts_voice_compatible_ffmpeg", tts={
            "configured_provider": "edge", "want_opus": True,
        }),
        _case("tts_voice_compatible_command_opt_in", tts={
            "configured_provider": "myvoice", "command_provider": True,
            "voice_compatible_opt_in": True,
        }),
        # STT format / size / duration gates
        _case("stt_default_local_accepted"),
        _case("stt_disabled_refused", stt={"enabled": False}),
        _case("stt_explicit_provider_honoured", stt={
            "provider_is_explicit": True, "explicit_provider": "groq",
            "availability": {**DEFAULT_FACTS["stt"]["availability"], "groq": True},
        }),
        _case("stt_explicit_missing_credential_no_fallback", stt={
            "provider_is_explicit": True, "explicit_provider": "groq",
        }),
        _case("stt_nous_maps_openai", stt={
            "provider_is_explicit": True, "explicit_provider": "nous",
            "availability": {**DEFAULT_FACTS["stt"]["availability"], "openai": True},
        }),
        _case("stt_autodetect_cloud_order", stt={
            "availability": {**DEFAULT_FACTS["stt"]["availability"], "local": False, "openai": True},
        }),
        _case("stt_symlink_refused", stt={"is_symlink": True}),
        _case("stt_secret_store_refused", stt={"secret_store_path": True}),
        _case("stt_missing_file_refused", stt={"file_exists": False}),
        _case("stt_unsupported_format_refused", stt={"suffix": ".exe"}),
        _case("stt_too_large_refused", stt={
            "size_bytes": 30 * 1024 * 1024,
            "availability": {**DEFAULT_FACTS["stt"]["availability"], "local": False, "openai": True},
        }),
        _case("stt_duration_exceeded", stt={
            "duration_seconds": 700.0,
            "availability": {**DEFAULT_FACTS["stt"]["availability"], "local": False, "openai": True},
        }),
        _case("stt_mistral_duration_cap", stt={
            "provider_is_explicit": True, "explicit_provider": "mistral",
            "availability": {**DEFAULT_FACTS["stt"]["availability"], "mistral": True},
            "duration_seconds": 3700.0,
        }),
        _case("stt_unknown_duration_left_to_vendor", stt={
            "duration_seconds": None,
            "availability": {**DEFAULT_FACTS["stt"]["availability"], "local": False, "openai": True},
        }),
        _case("stt_silk_size_gate", stt={"is_silk": True, "size_bytes": 30 * 1024 * 1024}),
        _case("stt_custom_provider_available", stt={
            "provider_is_explicit": True, "explicit_provider": "my-stt",
            "custom_provider_available": True,
        }),
        _case("stt_unknown_provider_refused", stt={
            "provider_is_explicit": True, "explicit_provider": "my-stt",
        }),
        # Voice-mode turn routing (voice vs text) — does NOT touch model route binding
        _case("turn_chained_text_reply_stays_text"),
        _case("turn_voice_input_auto_tts_all_speaks", turn={
            "is_voice_input": True, "auto_tts_default": True,
        }),
        _case("turn_auto_tts_voice_only_text_input_stays_text", turn={
            "auto_tts_default": True, "auto_tts_mode": "voice_only",
        }),
        _case("turn_explicit_all_speaks", turn={"explicit_voice_mode": "all"}),
        _case("turn_explicit_voice_only_speaks", turn={
            "explicit_voice_mode": "voice_only", "is_voice_input": True,
        }),
        _case("turn_explicit_off_text_only", turn={
            "explicit_voice_mode": "off", "is_voice_input": True, "auto_tts_default": True,
        }),
        _case("turn_a2a_stays_text", turn={"platform": "a2a", "explicit_voice_mode": "all"}),
        _case("turn_local_platform_stays_text", turn={"platform": "local", "explicit_voice_mode": "all"}),
        _case("turn_stop_phrase_ends", turn={"transcript": "Stop."}),
        _case("turn_hallucination_ignored", turn={"transcript": "Thank you. Thank you."}),
        _case("turn_tts_echo_ignored", turn={
            "transcript": "this is the complete spoken reply",
            "spoken_text": "This is the complete spoken reply.",
        }),
        _case("turn_gpt_live_delegated", turn={
            "voice_chat_mode": "gpt_live", "is_voice_input": True, "auto_tts_default": True,
        }),
        _case("turn_tts_tool_dedup_text_only", turn={
            "explicit_voice_mode": "all", "tts_tool_called_this_turn": True,
        }),
        _case("turn_invalid_auto_mode_falls_back_all", turn={
            "auto_tts_mode": "auto", "auto_tts_default": True,
        }),
        _case("turn_media_files_text_only", turn={
            "explicit_voice_mode": "all", "is_voice_input": True, "has_media_files": True,
        }),
        _case("turn_empty_reply_text_only", turn={
            "explicit_voice_mode": "all", "response_nonempty": False,
        }),
        # Wake-word activation / sensitivity / confirmation / cooldown
        _case("wake_disabled", wake={"enabled": False}),
        _case("wake_surface_mismatch", wake={"surface": "gui"}),
        _case("wake_default_ready_listening"),
        _case("wake_sensitivity_clamped_high", wake={"sensitivity": 1.5}),
        _case("wake_sensitivity_clamped_low", wake={"sensitivity": -0.2}),
        _case("wake_confirmation_frames_clamped", wake={"confirmation_frames": 99}),
        _case("wake_fire_after_confirmation", wake={
            "frame_scores": [[0.7], [0.8], [0.9]],
        }),
        _case("wake_single_frame_stray_ignored", wake={"frame_scores": [[0.9]]}),
        _case("wake_cooldown_ignored", wake={
            "frame_scores": [[0.9], [0.9], [0.9]], "seconds_since_last_fire": 0.5,
        }),
        _case("wake_streak_reset_by_quiet_frame", wake={
            "frame_scores": [[0.9], [0.1], [0.9], [0.9]],
        }),
        _case("wake_provider_auto_preference", wake={
            "supported": {"openwakeword": False, "sherpa": True, "porcupine": False},
        }),
        _case("wake_porcupine_missing_key_refused", wake={
            "provider": "porcupine", "supported": {
                "openwakeword": True, "sherpa": False, "porcupine": True,
            },
        }),
        _case("wake_stt_not_ready_refused", wake={"stt_ready": False}),
        _case("wake_client_capture_no_mic_ok", wake={
            "capture": "client", "deps_available": False, "lazy_installs_allowed": False,
        }),
        _case("wake_silent_mic_flagged", wake={"peak": 5, "silent_seconds": 12.0}),
        _case("wake_explicit_provider_pinned", wake={
            "provider": "sherpa", "supported": {"openwakeword": True, "sherpa": False, "porcupine": False},
        }),
    ]


def build_fixture() -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "constants": {
            "default_tts_provider": DEFAULT_TTS_PROVIDER,
            "fallback_max_text_length": FALLBACK_MAX_TEXT_LENGTH,
            "provider_max_text_length": dict(PROVIDER_MAX_TEXT_LENGTH),
            "elevenlabs_model_max_text_length": dict(ELEVENLABS_MODEL_MAX_TEXT_LENGTH),
            "default_command_tts_max_text_length": DEFAULT_COMMAND_TTS_MAX_TEXT_LENGTH,
            "default_elevenlabs_model_id": DEFAULT_ELEVENLABS_MODEL_ID,
            "opus_voice_platforms": list(OPUS_VOICE_PLATFORMS),
            "native_opus_providers": list(NATIVE_OPUS_PROVIDERS),
            "ffmpeg_opus_providers": list(FFMPEG_OPUS_PROVIDERS),
            "builtin_tts_providers": list(BUILTIN_TTS_PROVIDERS),
            "supported_stt_formats": list(SUPPORTED_STT_FORMATS),
            "max_stt_file_bytes": MAX_STT_FILE_BYTES,
            "stt_provider_max_bytes": dict(STT_PROVIDER_MAX_BYTES),
            "stt_provider_max_seconds": dict(STT_PROVIDER_MAX_SECONDS),
            "openai_model_max_seconds": dict(OPENAI_MODEL_MAX_SECONDS),
            "builtin_stt_providers": list(BUILTIN_STT_PROVIDERS),
            "stt_cloud_priority": list(STT_CLOUD_PRIORITY),
            "whisper_hallucinations": list(WHISPER_HALLUCINATIONS),
            "default_voice_stop_phrases": list(DEFAULT_VOICE_STOP_PHRASES),
            "tts_echo_threshold": TTS_ECHO_THRESHOLD,
            "min_fragment_for_echo": MIN_FRAGMENT_FOR_ECHO,
            "chained_mode": CHAINED_MODE,
            "gpt_live_mode": GPT_LIVE_MODE,
            "wake_defaults": dict(WAKE_DEFAULTS),
            "wake_provider_preference": list(WAKE_PREFERENCE),
            "wake_fire_cooldown_seconds": WAKE_FIRE_COOLDOWN,
            "wake_silence_peak": WAKE_SILENCE_PEAK,
            "wake_silence_alert_seconds": WAKE_SILENCE_ALERT_SECONDS,
        },
        "cases": build_cases(),
    }


def main() -> None:
    _assert_sources()
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fixture['cases'])} cases")


if __name__ == "__main__":
    main()
