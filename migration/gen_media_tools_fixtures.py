"""Record deterministic media/search tool outputs from the pinned Python for
the native-backend parity tests.

Nothing touches a real generation API, the network, or a real ``~/.hermes``: a
throwaway HERMES_HOME is installed before any Hermes import, every credential
env var is scrubbed, and the side-effecting seams (FAL, xAI, the aux vision
LLM, the video-gen provider, the TTS synthesizer, the desktop card callback)
are replaced by deterministic fakes. The real Python handlers still run, so
the recorded strings are genuine Python tool results (key order, omission
rules, json.dumps separators/indentation).

Schemas come from
``model_tools.get_tool_definitions(enabled_toolsets=[...], skip_tool_search_assembly=True)``.
All ``check_fn`` probes are forced True for the recording only (these tools are
gated on credentials that are deliberately absent). Temp-home paths in schemas
are normalized to ``<TMP>`` so the fixture is machine-independent.

Run with the pinned test python:
  <test python> migration/gen_media_tools_fixtures.py
"""

from __future__ import annotations

import asyncio
import json
import os
import sys
import tempfile
from contextlib import ExitStack
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_HERMES_HOME = tempfile.mkdtemp(prefix="hermes_media_fixture_")
os.environ["HERMES_HOME"] = _HERMES_HOME
for _key in (
    "OPENROUTER_API_KEY", "NOUS_API_KEY", "ANTHROPIC_API_KEY", "OPENAI_API_KEY",
    "GEMINI_API_KEY", "GOOGLE_API_KEY", "XAI_API_KEY", "GROQ_API_KEY",
    "DEEPSEEK_API_KEY", "MISTRAL_API_KEY", "ELEVENLABS_API_KEY", "FAL_KEY",
    "AUXILIARY_VISION_MODEL", "AUXILIARY_VIDEO_MODEL", "HERMES_SESSION_PLATFORM",
):
    os.environ.pop(_key, None)

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import model_tools  # noqa: E402
from hermes_constants import display_hermes_home  # noqa: E402
import tools.registry as registry_mod  # noqa: E402
import tools.tts_tool as tts  # noqa: E402
import tools.image_generation_tool as image_gen  # noqa: E402
import tools.vision_tools as vision  # noqa: E402
import tools.video_generation_tool as video_gen  # noqa: E402
import tools.xai_video_tools as xai_video  # noqa: E402
import tools.x_search_tool as x_search  # noqa: E402
import tools.setup_beat_tool as setup_beat  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "media_tools.json"

TOOLS = (
    "text_to_speech", "image_generate", "video_analyze", "video_generate",
    "x_search", "xai_video_edit", "xai_video_extend", "setup_beat",
)
TOOLSETS = ["tts", "image_gen", "video", "video_gen", "x_search", "onboarding"]

# Serialization form each handler uses on its result dict, mirrored in tools.rs.
FLAT_UTF8 = "flat_utf8"        # json.dumps(x, ensure_ascii=False)
INDENT2_UTF8 = "indent2_utf8"  # json.dumps(x, indent=2, ensure_ascii=False)
FLAT_ASCII = "flat_ascii"      # json.dumps(x)  (default ensure_ascii=True)
SERIALIZATION = {
    "text_to_speech": FLAT_UTF8,
    "image_generate": INDENT2_UTF8,
    "video_analyze": INDENT2_UTF8,
    "video_generate": FLAT_ASCII,
    "x_search": FLAT_UTF8,
    "xai_video_edit": FLAT_ASCII,
    "xai_video_extend": FLAT_ASCII,
    "setup_beat": FLAT_ASCII,
}

# Fake backend payloads. Real files are written only under the throwaway home
# and normalised to ``<TMP>`` in the fixture; URLs are inert example.test hosts.
_AUDIO = str(Path(_HERMES_HOME) / "tts_out.mp3")
_IMAGE_URL = "https://cdn.example.test/gen/img-1.png"
_VIDEO_URL = "https://files-cdn.example.test/vid/out.mp4"
_FAL_MODEL = "fal-ai/flux-2/klein/9b"


# ── per-handler invokers (real handler, patched backend seams) ───────────────


def _tts(text: str, *, no_output: bool = False) -> str:
    Path(_AUDIO).write_bytes(b"ID3fake-audio-bytes")
    chunk = {"success": True, "file_path": _AUDIO, "provider": "edge",
             "voice_compatible": False}

    def _synthesize(*a, **kw):
        if no_output:
            raise RuntimeError("no audio produced")
        return ([_AUDIO], [chunk])

    with ExitStack() as stack:
        stack.enter_context(patch.object(tts, "_load_tts_config", lambda: {"provider": "edge"}))
        stack.enter_context(patch.object(tts, "_session_platform", lambda: ("cli", False)))
        stack.enter_context(patch.object(tts, "_resolve_output_base",
                                         lambda *a, **kw: (Path(_AUDIO), None)))
        stack.enter_context(patch.object(tts, "_resolve_command_provider_config",
                                         lambda *a, **kw: None))
        stack.enter_context(patch.object(tts, "_resolve_max_text_length", lambda *a, **kw: 4096))
        stack.enter_context(patch.object(tts, "_split_text_for_tts", lambda text, cap: [text]))
        stack.enter_context(patch.object(tts, "_remove_quietly", lambda *a, **kw: None))
        stack.enter_context(patch.object(tts, "_synthesize_chunks", _synthesize))
        stack.enter_context(patch.object(tts, "_build_audio_delivery_files",
                                         lambda *a, **kw: ([_AUDIO], False)))
        try:
            from tools import tts_text_normalize as norm
            stack.enter_context(patch.object(norm, "prepare_spoken_text", lambda text, **kw: text.strip()))
        except Exception:
            pass
        return tts.text_to_speech_tool(text)


def _image(prompt: str, *, mode: str = "success") -> str:
    if mode == "success":
        raw = {"images": [{"url": _IMAGE_URL, "width": 1024, "height": 1024}]}
    elif mode == "empty":
        raw = {"images": []}
    else:
        def _boom(*a, **kw):
            raise RuntimeError("upstream FAL 503")
        raw = _boom

    with ExitStack() as stack:
        stack.enter_context(patch.object(image_gen, "_dispatch_to_plugin_provider", lambda *a, **kw: None))
        stack.enter_context(patch.object(image_gen, "_maybe_route_managed_model", lambda *a, **kw: None))
        stack.enter_context(patch.object(image_gen, "_confine_source_images",
                                         lambda image_url, refs, task_id: (image_url, refs, None)))
        stack.enter_context(patch.object(image_gen, "fal_key_is_configured", lambda: True))
        stack.enter_context(patch.object(image_gen, "_resolve_fal_model",
                                         lambda: (_FAL_MODEL,
                                                  image_gen.FAL_MODELS[_FAL_MODEL])))
        stack.enter_context(patch.object(image_gen, "_submit_fal_request", lambda *a, **kw: "req-1"))
        if callable(raw):
            stack.enter_context(patch.object(image_gen, "_wait_fal_result", raw))
        else:
            stack.enter_context(patch.object(image_gen, "_wait_fal_result", lambda *a, **kw: raw))
        stack.enter_context(patch.object(image_gen, "_debug", SimpleNamespace(log_call=lambda *a, **kw: None,
                                                                              save=lambda *a, **kw: None)))
        return image_gen._handle_image_generate({"prompt": prompt})


def _video_analyze(question: str, *, mode: str = "success") -> str:
    fake_path = Path(_HERMES_HOME) / "cache/video/temp_video_fixture.mp4"
    fake_path.parent.mkdir(parents=True, exist_ok=True)
    fake_path.write_bytes(b"\x00\x00\x00\x18ftypmp42fake-video-bytes")

    async def _analysis(*a, **kw):
        if mode == "empty":
            return ""
        if mode == "error":
            raise RuntimeError("vision model unavailable")
        return "A person rides a bicycle across a bridge."

    async def _materialize(url, task_id, temp_paths):
        return fake_path

    with ExitStack() as stack:
        stack.enter_context(patch.object(vision, "_materialize_video", _materialize))
        stack.enter_context(patch.object(vision, "_detect_video_mime_type", lambda p: "video/mp4"))
        stack.enter_context(patch.object(vision, "_video_to_base64_data_url",
                                         lambda p, mime_type=None: "data:video/mp4;base64,AAAA"))
        stack.enter_context(patch.object(vision, "_call_vision_llm", _analysis))
        try:
            from tools import interrupt as interrupt_mod
            stack.enter_context(patch.object(interrupt_mod, "is_interrupted", lambda: False))
        except Exception:
            pass
        stack.enter_context(patch.object(vision, "_debug", SimpleNamespace(log_call=lambda *a, **kw: None,
                                                                            save=lambda *a, **kw: None)))
        handler = vision._handle_video_analyze({"video_url": _VIDEO_URL, "question": question})
        return asyncio.run(handler)


def _video_generate(prompt: str, *, mode: str = "success") -> str:
    if mode == "success":
        result = {"success": True, "video": _VIDEO_URL, "provider": "fake",
                  "model": "fake-model", "prompt": prompt}
    else:
        result = None  # no provider configured -> _missing_provider_error

    class _Provider:
        name = "fake"

        def default_model(self):
            return "fake-model"

        def capabilities(self):
            return {}

        def generate(self, **kw):
            return result

    with ExitStack() as stack:
        stack.enter_context(patch.object(image_gen, "_confine_source_images",
                                         lambda image_url, refs, task_id: (image_url, refs, None)))
        stack.enter_context(patch.object(video_gen, "_resolve_active_provider",
                                         lambda: None if result is None else _Provider()))
        stack.enter_context(patch.object(video_gen, "_read_configured_video_provider",
                                         lambda: None if result is not None else "missing"))
        stack.enter_context(patch.object(video_gen, "_read_configured_video_model", lambda: None))
        return video_gen._handle_video_generate({"prompt": prompt})


def _x_search(query: str, *, with_filters: bool = False, empty_citations: bool = False) -> str:
    def _fake_post(url, headers, payload):
        data = {
            "output_text": "Posts say hello.",
            "citations": [] if empty_citations else ["https://x.com/user/status/1"],
        }
        return SimpleNamespace(json=lambda: data)

    with ExitStack() as stack:
        stack.enter_context(patch.object(x_search, "_resolve_xai_bearer",
                                         lambda: ("xai-key", "https://api.x.ai/v1", "api_key")))
        stack.enter_context(patch.object(x_search, "_post_with_retries", _fake_post))
        args = {"query": query}
        if with_filters:
            args["from_date"] = "2026-01-01"
        return x_search._handle_x_search(args)


def _xai_video(tool: str, prompt: str, video_url: str, *, duration: int | None = None) -> str:
    def _run(**kw):
        return {"success": True, "video": _VIDEO_URL, "provider": "xai",
                "operation": "edit" if tool == "xai_video_edit" else "extend",
                "duration": kw.get("duration")}

    with ExitStack() as stack:
        stack.enter_context(patch.object(xai_video, "_configured_for_xai_video", lambda: True))
        stack.enter_context(patch.object(xai_video, "run_xai_video_edit", _run))
        stack.enter_context(patch.object(xai_video, "run_xai_video_extend", _run))
        args = {"prompt": prompt, "video_url": video_url}
        if duration is not None:
            args["duration"] = duration
        handler = getattr(xai_video, f"_handle_{tool}")
        return handler(args)


def _setup_beat(*, missing: bool) -> str:
    from agent import onboarding_record as records

    with ExitStack() as stack:
        # Missing record -> "Onboarding is not running in this chat."; a record
        # with no desktop callback -> the native/CLI refusal.
        stack.enter_context(patch.object(
            records, "load", lambda *a, **kw: None if missing else {"facts": {}}))
        return setup_beat.setup_beat_tool({"beat": "name"})


# ── cases ────────────────────────────────────────────────────────────────────


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(name: str, tool: str, args: dict, raw: str, *, local: bool = False) -> None:
        cases.append({
            "name": name,
            "tool": tool,
            "args": args,
            "expected": raw,
            # None means the Python handler never reached a backend seam (a
            # handler-local refusal); the native handler reproduces it locally.
            "backend_result": None if local else json.loads(raw),
            "serialization": SERIALIZATION[tool],
        })

    # text_to_speech
    add("tts_success", "text_to_speech", {"text": "Hello there."},
        _tts("Hello there."))
    add("tts_empty_text", "text_to_speech", {"text": "   "},
        tts.text_to_speech_tool("   "), local=True)
    add("tts_no_output", "text_to_speech", {"text": "Hello there."},
        _tts("Hello there.", no_output=True))

    # image_generate
    add("image_success", "image_generate", {"prompt": "a red kite"},
        _image("a red kite"))
    add("image_empty_result", "image_generate", {"prompt": "a red kite"},
        _image("a red kite", mode="empty"))
    add("image_error", "image_generate", {"prompt": "a red kite"},
        _image("a red kite", mode="error"))

    # video_analyze
    add("video_analyze_success", "video_analyze",
        {"video_url": _VIDEO_URL, "question": "What happens?"},
        _video_analyze("What happens?"))
    add("video_analyze_empty_result", "video_analyze",
        {"video_url": _VIDEO_URL, "question": "What happens?"},
        _video_analyze("What happens?", mode="empty"))
    add("video_analyze_error", "video_analyze",
        {"video_url": _VIDEO_URL, "question": "What happens?"},
        _video_analyze("What happens?", mode="error"))

    # video_generate
    add("video_gen_success", "video_generate", {"prompt": "a drifting boat"},
        _video_generate("a drifting boat"))
    add("video_gen_no_provider", "video_generate", {"prompt": "a drifting boat"},
        _video_generate("a drifting boat", mode="none"))
    add("video_gen_empty_prompt", "video_generate", {"prompt": ""},
        video_gen._handle_video_generate({"prompt": ""}), local=True)

    # x_search
    add("x_search_success", "x_search", {"query": "hello world"},
        _x_search("hello world"))
    add("x_search_degraded", "x_search",
        {"query": "hello world", "from_date": "2026-01-01"},
        _x_search("hello world", with_filters=True, empty_citations=True))
    add("x_search_empty_query", "x_search", {"query": ""},
        x_search._handle_x_search({"query": ""}), local=True)

    # xai_video_edit
    add("xai_edit_success", "xai_video_edit",
        {"prompt": "make it snowy", "video_url": _VIDEO_URL},
        _xai_video("xai_video_edit", "make it snowy", _VIDEO_URL))
    add("xai_edit_no_prompt", "xai_video_edit", {"video_url": _VIDEO_URL},
        xai_video._handle_xai_video_edit({"video_url": _VIDEO_URL}), local=True)
    add("xai_edit_bad_url", "xai_video_edit",
        {"prompt": "make it snowy", "video_url": "not-a-url"},
        xai_video._handle_xai_video_edit({"prompt": "make it snowy", "video_url": "not-a-url"}),
        local=True)

    # xai_video_extend
    add("xai_extend_success", "xai_video_extend",
        {"prompt": "continue", "video_url": _VIDEO_URL, "duration": 5},
        _xai_video("xai_video_extend", "continue", _VIDEO_URL, duration=5))
    add("xai_extend_no_prompt", "xai_video_extend", {"video_url": _VIDEO_URL},
        xai_video._handle_xai_video_extend({"video_url": _VIDEO_URL}), local=True)

    # setup_beat (onboarding card flow needs the desktop surface -> PARTIAL)
    add("setup_beat_bad_beat", "setup_beat", {"beat": "nonsense"},
        setup_beat.setup_beat_tool({"beat": "nonsense"}), local=True)
    add("setup_beat_missing", "setup_beat", {"beat": "name"},
        _setup_beat(missing=True), local=True)
    add("setup_beat_no_callback", "setup_beat", {"beat": "name"},
        _setup_beat(missing=False), local=True)

    return cases


def _normalize(value):
    if isinstance(value, str):
        # Results are already json.dumps'd strings, so Windows backslashes are
        # doubled there. Replace both the raw and the escaped home spelling.
        display_home = display_hermes_home()
        for spelling in (
            _HERMES_HOME, _HERMES_HOME.replace("\\", "\\\\"),
            _HERMES_HOME.replace("\\", "/"), display_home,
            display_home.replace("\\", "\\\\"),
        ):
            value = value.replace(spelling, "<TMP>")
        return value
    if isinstance(value, list):
        return [_normalize(item) for item in value]
    if isinstance(value, dict):
        return {key: _normalize(item) for key, item in value.items()}
    return value


def _schemas() -> dict:
    defs = model_tools.get_tool_definitions(
        enabled_toolsets=TOOLSETS, skip_tool_search_assembly=True)
    functions = [item["function"] if "function" in item else item for item in defs]
    schemas = {item["name"]: item for item in functions if item["name"] in TOOLS}
    miss = set(TOOLS) - set(schemas)
    if miss:
        raise AssertionError(f"missing schemas for {sorted(miss)}")
    return _normalize(schemas)


def main() -> None:
    with patch.object(registry_mod, "_call_check_fn", lambda fn, **kw: True):
        schemas = _schemas()
        cases = _cases()
    cases = _normalize(cases)
    doc = {
        "schemas": schemas,
        "cases": cases,
        "meta": {
            "toolsets": TOOLSETS,
            "check_fn_forced_true": True,
            "temp_home_normalized_to": "<TMP>",
            "ported": {
                "text_to_speech": "success/local refusals (provider synthesis is a PARTIAL seam)",
                "image_generate": "success/empty/error via injected FAL result (network is a PARTIAL seam)",
                "video_analyze": "success/empty/error via injected aux-LLM result (network is a PARTIAL seam)",
                "video_generate": "success/no-provider/local refusals (provider.generate is a PARTIAL seam)",
                "x_search": "success/degraded/local refusals (xAI HTTP is a PARTIAL seam)",
                "xai_video_edit": "success/local refusals (xAI Imagine is a PARTIAL seam)",
                "xai_video_extend": "success/local refusals (xAI Imagine is a PARTIAL seam)",
                "setup_beat": "PARTIAL: only local refusals; the desktop card callback and onboarding DB flow are not ported",
            },
        },
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({len(cases)} cases, {len(schemas)} schemas)")


if __name__ == "__main__":
    main()
