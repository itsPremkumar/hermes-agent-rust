"""Python-side freshness guard for the Anthropic message-conversion Rust replay.

Re-runs the REAL pinned helpers in ``agent/anthropic_message_convert.py`` over
every recorded injected-fact case and checks the outputs still match
``migration/fixtures/anthropic_message_convert.json``. The Rust replay is
``rust/hermes_providers/tests/anthropic_message_convert_parity.rs``.

The vision-tool results and the eviction retirement count are injected as
literal facts by the generator (the helpers look them up at call/import time),
so this guard reads no env, config, clock, network, filesystem, image headers,
credentials or LLM. Freshness only -- no crate build.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_anthropic_message_convert_fixtures import (  # noqa: E402
    CASES,
    EXPECTED_KEYS,
    FACT_KEYS,
    OUT,
    _expected,
    _verify_python_contract,
    build_cases,
)

# ---- fact-shape allowlist: keep in sync with EVERY recorded fact ---------------
_CASE_KEYS = {"name", "facts", "expected"}
_FACT_KEYS = set(FACT_KEYS)
_EXPECTED_KEYS = set(EXPECTED_KEYS)


def _recorded() -> list[dict[str, Any]]:
    return json.loads(OUT.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    _verify_python_contract()
    cases = _recorded()
    assert 15 <= len(cases) <= 25
    source = build_cases()
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]
    for case, fresh in zip(cases, source):
        name = case["name"]
        assert case["facts"] == fresh["facts"], f"{name}: facts drifted from generator"
        assert case["expected"] == fresh["expected"], f"{name}: expected drifted from generator"
        # Independent recompute through the real helpers with injected facts.
        assert case["expected"] == _expected(case["facts"]), f"{name}: real helpers disagree"


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every case is a closed injected-fact record -- no live objects or secrets."""
    for case in _recorded():
        name = case["name"]
        assert set(case) == _CASE_KEYS, name
        assert isinstance(name, str) and name, name
        facts = case["facts"]
        assert set(facts) == _FACT_KEYS, name
        assert facts["text"] is None or isinstance(facts["text"], (str, int, float, bool)), name
        assert facts["citations"] is None or isinstance(facts["citations"], list), name
        assert facts["block"] is None or isinstance(facts["block"], (dict, str)), name
        assert isinstance(facts["url"], str), name
        assert facts["unsupported_media_type"] is None or isinstance(facts["unsupported_media_type"], str), name
        assert facts["rasterized_png_url"] is None or isinstance(facts["rasterized_png_url"], str), name
        assert isinstance(facts["messages"], list), name
        assert isinstance(facts["retire_count"], int) and not isinstance(facts["retire_count"], bool), name

        expected = case["expected"]
        assert set(expected) == _EXPECTED_KEYS, name
        assert isinstance(expected["safe_text"], str), name
        assert isinstance(expected["text_block_with_citations"], dict), name
        assert expected["image_source_data"] is None or isinstance(expected["image_source_data"], str), name
        assert isinstance(expected["image_block"], dict), name
        assert isinstance(expected["evicted_messages"], list), name


def _facts(**overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {key: None for key in FACT_KEYS}
    facts.update({"url": "", "messages": [], "retire_count": 0, **overrides})
    return facts


def test_real_helper_rules_are_pinned() -> None:
    """The five real helpers keep their documented semantics (no invented API)."""
    # _safe_text: blank/None -> placeholder; scalars stringify via Python str().
    assert _expected(_facts(text="hello"))["safe_text"] == "hello"
    assert _expected(_facts(text="  \t "))["safe_text"] == "(empty)"
    assert _expected(_facts(text=42))["safe_text"] == "42"
    assert _expected(_facts(text=False))["safe_text"] == "False"  # noqa: E712

    # _text_block_with_citations: citations only when a non-empty list.
    assert _expected(_facts(text="answer", citations=["c"]))["text_block_with_citations"] == {
        "type": "text", "text": "answer", "citations": ["c"]
    }
    assert _expected(_facts(text="answer", citations=[]))["text_block_with_citations"] == {
        "type": "text", "text": "answer"
    }

    # _image_block_from_openai_url: remote URL vs base64 data URL.
    assert _expected(_facts(url="https://x/y.png"))["image_block"] == {
        "type": "image", "source": {"type": "url", "url": "https://x/y.png"}
    }
    assert _expected(_facts(url="data:image/jpg;base64,BBBB"))["image_block"] == {
        "type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "BBBB"}
    }
