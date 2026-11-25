"""Python-side freshness guard for the Anthropic thinking-replay Rust replay.

Re-runs the REAL pinned helpers in ``agent/anthropic_thinking_replay.py`` over
every recorded injected-fact case (through the generator's pure seams) and
checks all 12 outputs still match
``migration/fixtures/anthropic_thinking_replay.json``. The Rust replay is
``rust/hermes_providers/tests/anthropic_thinking_replay_parity.rs``.

No env, config, clock, filesystem, network, credential or LLM is read. Freshness
only -- no crate build.
"""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from agent import anthropic_thinking_replay as replay  # noqa: E402

from gen_anthropic_thinking_replay_fixtures import (  # noqa: E402
    CASES,
    CACHE_KEYS,
    FACT_KEYS,
    MESSAGE_KEYS,
    OUT,
    _expected,
    _verify_python_contract,
    build_cases,
)

# ---- fact-shape allowlist: keep in sync with EVERY recorded fact ---------------
_CASE_KEYS = {"name", "facts", "expected"}
_FACT_KEYS = set(FACT_KEYS)
_CACHE_KEYS = set(CACHE_KEYS)
_MESSAGE_KEYS = set(MESSAGE_KEYS)
_EXPECTED_KEYS = {
    "fingerprint",
    "tracks_rejected_thinking",
    "rejected_fingerprints",
    "session_rejected_thinking",
    "bind",
    "rejected",
    "persist",
    "mirrored_readable_thinking",
    "strip",
    "apply_suppression",
    "remember",
    "carry",
}
_BINDING_KEYS = {"session_id", "rejected", "compressor_shared"}
_REJECTED_KEYS = {"session_id", "rejected", "binding"}
_PERSIST_KEYS = {"write", "session_id", "config"}
_STRIP_KEYS = {"removed", "message"}
_REMEMBER_KEYS = {"current", "removed", "anchor_cleared", "persist"}
_CARRY_KEYS = {"carried", "rejected", "binding", "persist"}
_CONFIG_KEYS = {replay._MODEL_CONFIG_KEY}

_API_MODES = {None, "anthropic_messages", "chat_completions"}
_ROUTES = {"", "native", "minimax", "third_party", "kimi", "deepseek"}
_RAW_SHAPES = (list, str, type(None))
_BLOCK_TYPES = {"thinking", "redacted_thinking", "text"}


def _recorded() -> list[dict[str, Any]]:
    return json.loads(OUT.read_text(encoding="utf-8"))


def _check_binding(value: dict[str, Any], name: str) -> None:
    assert set(value) == _BINDING_KEYS, name
    assert value["session_id"] is None or isinstance(value["session_id"], str), name
    assert isinstance(value["rejected"], list), name
    assert all(isinstance(fp, str) and len(fp) == 64 for fp in value["rejected"]), name
    assert value["rejected"] == sorted(value["rejected"]), name
    assert isinstance(value["compressor_shared"], bool), name


def _check_persist(value: dict[str, Any], name: str) -> None:
    assert set(value) == _PERSIST_KEYS, name
    assert isinstance(value["write"], bool), name
    assert value["session_id"] is None or isinstance(value["session_id"], str), name
    config = value["config"]
    assert config is None or set(config) == _CONFIG_KEYS, name
    if config is not None:
        assert isinstance(config[replay._MODEL_CONFIG_KEY], list), name
        assert all(isinstance(fp, str) for fp in config[replay._MODEL_CONFIG_KEY]), name
        assert config[replay._MODEL_CONFIG_KEY] == sorted(config[replay._MODEL_CONFIG_KEY]), name


def test_fixture_matches_python_source_of_truth() -> None:
    _verify_python_contract()
    cases = _recorded()
    assert 15 <= len(cases) <= 25
    source = build_cases()
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]
    for case, src in zip(cases, source):
        name = case["name"]
        assert case["facts"] == src["facts"], f"{name}: facts drifted from generator"
        assert case["expected"] == src["expected"], f"{name}: expected drifted from generator"
        assert case["expected"] == _expected(case["facts"]), f"{name}: real helpers disagree"


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every case is a closed injected-fact record -- no live objects or secrets."""
    cases = _recorded()
    for case in cases:
        name = case["name"]
        assert set(case) == _CASE_KEYS, name
        assert isinstance(name, str) and name, name

        facts = case["facts"]
        assert set(facts) == _FACT_KEYS, name
        block = facts["fingerprint_block"]
        assert block is None or isinstance(block, (dict, str)), name
        if isinstance(block, dict):
            assert block.get("type") in _BLOCK_TYPES, name
        assert facts["api_mode"] in _API_MODES, name
        assert facts["route"] in _ROUTES, name
        assert facts["session_id"] is None or isinstance(facts["session_id"], str), name
        assert facts["old_session_id"] is None or isinstance(facts["old_session_id"], str), name
        for key in ("cached", "old_cached"):
            cached = facts[key]
            assert cached is None or isinstance(cached, dict), name
            if cached is not None:
                assert set(cached) == _CACHE_KEYS, name
                assert cached["session_id"] is None or isinstance(cached["session_id"], str), name
                assert isinstance(cached["rejected"], list), name
                assert all(isinstance(fp, str) for fp in cached["rejected"]), name
        for key in ("persisted_raw", "old_persisted_raw"):
            assert isinstance(facts[key], _RAW_SHAPES), name
        for key in ("persist_disabled", "patcher_available", "has_compressor"):
            assert isinstance(facts[key], bool), f"{name}: {key}"
        assert isinstance(facts["bind_rejected"], list), name
        assert all(isinstance(fp, str) for fp in facts["bind_rejected"]), name
        assert facts["strip_rejected"] is None or isinstance(facts["strip_rejected"], list), name
        if facts["strip_rejected"] is not None:
            assert all(isinstance(fp, str) for fp in facts["strip_rejected"]), name
        assert isinstance(facts["messages"], list), name
        for meta in facts["messages"]:
            assert set(meta) == _MESSAGE_KEYS, name
            assert isinstance(meta["message"], dict), name
            assert isinstance(meta["carrier"], list), name
            for block in meta["carrier"]:
                assert isinstance(block, dict), name
                assert block.get("type") in _BLOCK_TYPES, name
        for key in ("mirror_redacted", "mirror_redacted_forced"):
            assert facts[key] is None or isinstance(facts[key], str), f"{name}: {key}"

        expected = case["expected"]
        assert set(expected) == _EXPECTED_KEYS, name
        assert expected["fingerprint"] is None or (
            isinstance(expected["fingerprint"], str) and len(expected["fingerprint"]) == 64
        ), name
        assert isinstance(expected["tracks_rejected_thinking"], bool), name
        for key in ("rejected_fingerprints", "session_rejected_thinking"):
            assert isinstance(expected[key], list), name
            assert all(isinstance(fp, str) and len(fp) == 64 for fp in expected[key]), name
            assert expected[key] == sorted(expected[key]), name
        _check_binding(expected["bind"], name)
        assert set(expected["rejected"]) == _REJECTED_KEYS, name
        assert expected["rejected"]["session_id"] is None or isinstance(
            expected["rejected"]["session_id"], str
        ), name
        assert all(isinstance(fp, str) for fp in expected["rejected"]["rejected"]), name
        _check_binding(expected["rejected"]["binding"], name)
        _check_persist(expected["persist"], name)
        mirror = expected["mirrored_readable_thinking"]
        assert mirror is None or isinstance(mirror, str), name
        assert isinstance(expected["strip"], list), name
        for result in expected["strip"]:
            assert set(result) == _STRIP_KEYS, name
            assert isinstance(result["removed"], int) and not isinstance(result["removed"], bool), name
            assert isinstance(result["message"], dict), name
        assert isinstance(expected["apply_suppression"], int), name
        assert set(expected["remember"]) == _REMEMBER_KEYS, name
        assert all(isinstance(fp, str) for fp in expected["remember"]["current"]), name
        assert isinstance(expected["remember"]["removed"], int), name
        assert isinstance(expected["remember"]["anchor_cleared"], bool), name
        _check_persist(expected["remember"]["persist"], name)
        assert set(expected["carry"]) == _CARRY_KEYS, name
        assert isinstance(expected["carry"]["carried"], bool), name
        assert all(isinstance(fp, str) for fp in expected["carry"]["rejected"]), name
        binding = expected["carry"]["binding"]
        assert binding is None or set(binding) == _BINDING_KEYS, name
        if binding is not None:
            _check_binding(binding, name)
        _check_persist(expected["carry"]["persist"], name)


def test_real_helper_rules_are_pinned() -> None:
    """The 12 real helpers keep their documented semantics (no invented API)."""
    assert replay._MODEL_CONFIG_KEY == "_anthropic_rejected_thinking"
    assert replay._CARRIERS == (
        "reasoning_details",
        "anthropic_content_blocks",
        "_anthropic_content_blocks",
    )
    assert replay._fingerprint({"type": "thinking", "signature": "sig"}) == hashlib.sha256(
        b"thinking\0sig"
    ).hexdigest()
    assert replay._fingerprint({"type": "redacted_thinking", "data": "d"}) == hashlib.sha256(
        b"redacted_thinking\0d"
    ).hexdigest()
    assert replay._fingerprint({"type": "thinking", "signature": ""}) is None
    assert replay._fingerprint({"type": "thinking"}) is None
    assert replay._fingerprint({"type": "text", "text": "x"}) is None
    assert replay._fingerprint("not-a-block") is None
    assert set(replay._THINKING_TYPES) == {"thinking", "redacted_thinking"}
    from agent.anthropic_thinking_policy import SIGNED_REPLAY_ROUTES

    assert set(SIGNED_REPLAY_ROUTES) == {"native", "minimax"}
