"""Record deterministic Anthropic message-conversion decisions from the pinned Python.

Source of truth: ``agent/anthropic_message_convert.py``. Only the genuinely pure
helpers that the already-ported wire codec (``hermes_providers::anthropic``) does
not expose are recorded:

* ``_safe_text``
* ``_text_block_with_citations``
* ``_image_source_data``
* ``_image_block_from_openai_url`` (the rasterizer / unsupported-media decision)
* ``_evict_old_screenshots`` (the carrier walk and replacement)

The two vision-tool results and the eviction retirement count that the real
helpers import are injected as literal facts by temporarily rebinding the names
they read (the vision helpers are imported at call time, the eviction helpers at
module import time). Each case is therefore a closed injected-fact record the
Rust port can evaluate with no URL parsing, image decoding, env, clock,
filesystem, network, credentials or LLM call.

Run with the pinned test python (PYTHONPATH = repo root):
    <test python> migration/gen_anthropic_message_convert_fixtures.py
"""

from __future__ import annotations

import copy
import json
from contextlib import contextmanager
from pathlib import Path
from typing import Any, Iterator

import agent.anthropic_message_convert as mc
import tools.vision_tools_image_prep as vision

OUT = Path(__file__).resolve().parent / "fixtures" / "anthropic_message_convert.json"

# Fact keys recorded for EVERY case. Keep in sync with Rust `MsgConvertFacts::from_value`
# and the freshness allowlist in test_anthropic_message_convert_parity.py.
FACT_KEYS = (
    "text",
    "citations",
    "block",
    "url",
    "unsupported_media_type",
    "rasterized_png_url",
    "messages",
    "retire_count",
)
EXPECTED_KEYS = (
    "safe_text",
    "text_block_with_citations",
    "image_source_data",
    "image_block",
    "evicted_messages",
)


def _case(name: str, **overrides: Any) -> dict[str, Any]:
    """Build one closed fact record with all keys present (no live objects)."""
    facts: dict[str, Any] = {
        "text": None,
        "citations": None,
        "block": None,
        "url": "",
        "unsupported_media_type": None,
        "rasterized_png_url": None,
        "messages": [],
        "retire_count": 0,
    }
    facts.update(overrides)
    return {"name": name, "facts": facts}


def _evict_messages() -> list[dict[str, Any]]:
    """An Anthropic wire list: one reserved image, then two tool-result carriers
    (oldest first on the wire). The newest-first carrier walk retires the tail."""
    return [
        {
            "role": "user",
            "content": [{"type": "image", "source": {"type": "base64", "data": "RESERVED"}}],
        },
        {"role": "assistant", "content": [{"type": "text", "text": "step one"}]},
        {
            "role": "user",
            "content": [
                {
                    "type": "tool_result",
                    "tool_use_id": "old",
                    "content": [
                        {"type": "text", "text": "old"},
                        {"type": "image", "source": {"type": "base64", "data": "IMG_OLD"}},
                    ],
                }
            ],
        },
        {"role": "assistant", "content": [{"type": "text", "text": "step two"}]},
        {
            "role": "user",
            "content": [
                {
                    "type": "tool_result",
                    "tool_use_id": "new",
                    "content": [
                        {"type": "image", "source": {"type": "base64", "data": "IMG_NEW_1"}},
                        {"type": "image", "source": {"type": "base64", "data": "IMG_NEW_2"}},
                    ],
                }
            ],
        },
    ]


CASES: list[dict[str, Any]] = [
    # --- _safe_text -----------------------------------------------------------
    _case("safe_plain_text", text="hello"),
    _case("safe_blank_text", text="   \n\t "),
    _case("safe_none", text=None),
    _case("safe_integer", text=42),
    _case("safe_bool_false", text=False),
    # --- _text_block_with_citations -------------------------------------------
    _case("citations_nonempty", text="answer", citations=[{"type": "citation", "title": "src"}]),
    _case("citations_empty", text="answer", citations=[]),
    _case("citations_none", text="answer", citations=None),
    # --- _image_source_data ----------------------------------------------------
    _case("src_base64", block={"type": "image", "source": {"type": "base64", "data": "AAA"}}),
    _case("src_url", block={"type": "image", "source": {"type": "url", "url": "https://x/y.png"}}),
    _case("src_nondict", block="not a dict"),
    # --- _image_block_from_openai_url -----------------------------------------
    _case("remote_url", url="https://example.com/a.png"),
    _case("remote_url_whitespace", url="  https://example.com/a.png  "),
    _case("data_png", url="data:image/png;base64,AAAA"),
    _case("data_jpg_alias", url="data:image/jpg;base64,BBBB"),
    _case("data_text_mime", url="data:text/plain;base64,CCCC"),
    _case(
        "svg_rasterized",
        url="data:image/svg+xml;base64,PHN2Zz4=",
        unsupported_media_type="image/svg+xml",
        rasterized_png_url="data:image/png;base64,R0lGOD",
    ),
    _case(
        "svg_unsupported_no_rasterizer",
        url="data:image/svg+xml;base64,PHN2Zz4=",
        unsupported_media_type="image/svg+xml",
        rasterized_png_url=None,
    ),
    _case(
        "bmp_unsupported",
        url="data:image/bmp;base64,Qk02",
        unsupported_media_type="image/bmp",
        rasterized_png_url=None,
    ),
    _case("data_no_comma", url="data:image/png"),
    # --- _evict_old_screenshots ------------------------------------------------
    _case("evict_zero", messages=_evict_messages(), retire_count=0),
    _case("evict_one_oldest", messages=_evict_messages(), retire_count=1),
    _case("evict_all", messages=_evict_messages(), retire_count=2),
    _case("evict_over_count", messages=_evict_messages(), retire_count=9),
    _case("evict_reserved_untouched", messages=_evict_messages(), retire_count=1),
]


@contextmanager
def _injected_vision_facts(facts: dict[str, Any]) -> Iterator[None]:
    """The real helper imports these two names inside its body, so rebinding
    the source module on every call keeps the real decision tree in charge."""
    unsupported = facts["unsupported_media_type"]
    rasterized = facts["rasterized_png_url"]
    orig_unsupported = vision.unsupported_inline_image_media_type
    orig_rasterized = vision.rasterize_svg_data_url
    vision.unsupported_inline_image_media_type = lambda url: unsupported
    vision.rasterize_svg_data_url = lambda url: rasterized
    try:
        yield
    finally:
        vision.unsupported_inline_image_media_type = orig_unsupported
        vision.rasterize_svg_data_url = orig_rasterized


@contextmanager
def _injected_eviction_facts(facts: dict[str, Any]) -> Iterator[None]:
    """These two names are bound at module import time, so rebind them on the
    converter module itself (the policy they come from stays Python-owned)."""
    retire = facts["retire_count"]
    orig_safe = mc.images_all_within_many_image_limit
    orig_count = mc.outbound_image_retire_count
    mc.images_all_within_many_image_limit = lambda datas: True
    mc.outbound_image_retire_count = lambda *args, **kwargs: retire
    try:
        yield
    finally:
        mc.images_all_within_many_image_limit = orig_safe
        mc.outbound_image_retire_count = orig_count


def _expected(facts: dict[str, Any]) -> dict[str, Any]:
    """Recompute every output through the REAL pinned helpers with injected facts."""
    text = facts["text"]
    with _injected_vision_facts(facts), _injected_eviction_facts(facts):
        safe = mc._safe_text(text)
        block = mc._text_block_with_citations(text, facts["citations"])
        source = mc._image_source_data(facts["block"])
        image = mc._image_block_from_openai_url(facts["url"])
        messages = copy.deepcopy(facts["messages"])
        mc._evict_old_screenshots(messages)
    return {
        "safe_text": safe,
        "text_block_with_citations": block,
        "image_source_data": source,
        "image_block": image,
        "evicted_messages": messages,
    }


def build_cases() -> list[dict[str, Any]]:
    """Rebuild the whole deterministic fixture from the pinned Python."""
    return [{**case, "expected": _expected(case["facts"])} for case in CASES]


def _verify_python_contract() -> None:
    """Pin the real helpers' semantics (a source change must fail the guard)
    and confirm the injected facts actually reach them."""
    assert mc._safe_text(None) == "(empty)"
    assert mc._safe_text("   ") == "(empty)"
    assert mc._safe_text(42) == "42"
    assert mc._safe_text(False) == "False"
    assert mc._text_block_with_citations("x", ["c"]) == {"type": "text", "text": "x", "citations": ["c"]}
    assert mc._text_block_with_citations("x", []) == {"type": "text", "text": "x"}
    assert mc._image_source_data({"type": "image", "source": {"type": "base64", "data": "AAA"}}) == "AAA"
    assert mc._image_source_data({"type": "image", "source": {"type": "url", "url": "u"}}) is None
    assert mc._image_block_from_openai_url("https://x/y.png") == {
        "type": "image", "source": {"type": "url", "url": "https://x/y.png"}
    }
    # Injection reaches the real helper (proves the closure is not precomputed).
    facts = {
        "unsupported_media_type": "image/svg+xml",
        "rasterized_png_url": None,
        "retire_count": 1,
        "messages": _evict_messages(),
    }
    with _injected_vision_facts(facts):
        assert mc._image_block_from_openai_url("data:image/svg+xml;base64,PHN2Zz4=") == {
            "type": "text",
            "text": "[image omitted: image/svg+xml is not a supported image format]",
        }
    with _injected_eviction_facts(facts):
        messages = copy.deepcopy(facts["messages"])
        mc._evict_old_screenshots(messages)
        assert messages[2]["content"][0]["content"][1]["text"] == "[screenshot removed to save context]"
        assert messages[4]["content"][0]["content"][0]["type"] == "image"
    for case in CASES:
        assert set(case["facts"]) == set(FACT_KEYS), case["name"]


def main() -> None:
    _verify_python_contract()
    cases = build_cases()
    for case in cases:
        assert set(case["expected"]) == set(EXPECTED_KEYS), case["name"]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
