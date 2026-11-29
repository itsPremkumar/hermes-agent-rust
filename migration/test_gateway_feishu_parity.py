"""Freshness guard for the FEISHU adapter decision fixture.

Re-reads the pinned Python sources via :mod:`ast` (importing the generator re-runs
``_verify_python_contract``), recomputes every recorded verdict from its injected facts with
the stdlib mirror, and fails if the committed fixture bytes drift.

The Rust replay is ``rust/hermes_backend/tests/gateway_feishu_parity.rs``. Freshness only —
no crate build, lark SDK, network, clock, filesystem walk, env read or secret access.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_REPO))

from gen_gateway_feishu_fixtures import (  # noqa: E402
    BOT_KEYS,
    COMMENT_TOOLS,
    DEDUP_KEYS,
    DEDUP_VERDICT_KEYS,
    DEFAULT_ALLOW_BOTS,
    DEFAULT_CARD_TTL_MS,
    DEFAULT_DEDUP_CACHE_SIZE,
    DEFAULT_GROUP_POLICY,
    DEFAULT_POLICY,
    DEFAULT_REQUIRE_MENTION,
    DEFAULT_TTL_MS,
    DOC_GATE_KEYS,
    DOC_GATE_VERDICT_KEYS,
    EVENT_KEYS,
    FACT_KEYS,
    MEDIA_KEYS,
    MEDIA_VERDICT_KEYS,
    MENTION_KEYS,
    MENTION_VERDICT_KEYS,
    MESSAGE_KEYS,
    OUTBOUND_KEYS,
    PROFILE_KEYS,
    PROFILE_VERDICT_KEYS,
    REFUSAL_REASONS,
    REPLY_KEYS,
    REPLY_VERDICT_KEYS,
    ROUTING_KEYS,
    SCHEMA,
    SHAPE_KEYS,
    VERDICT_KEYS,
    build,
    cases,
    mirror,
)

_FIXTURE = _HERE / "fixtures" / "gateway_feishu.json"

_FAIL_CLOSED = frozenset({
    "profile_unbound_secondary", "profile_unserved_route", "profile_unknown_chat",
    "profile_wrong_bot_delivery", "doc_gate_unbound_secondary",
})
_SHAPES = {
    "event": EVENT_KEYS, "message": MESSAGE_KEYS, "outbound": OUTBOUND_KEYS,
    "doc_gate": DOC_GATE_KEYS, "reply": REPLY_KEYS, "media": MEDIA_KEYS,
    "dedup": DEDUP_KEYS, "profile": PROFILE_KEYS,
}
_VERDICT_SHAPES = {
    "routing": ROUTING_KEYS, "mentions": MENTION_VERDICT_KEYS, "shape": SHAPE_KEYS,
    "doc_gate": DOC_GATE_VERDICT_KEYS, "reply": REPLY_VERDICT_KEYS,
    "media": MEDIA_VERDICT_KEYS, "dedup": DEDUP_VERDICT_KEYS,
    "profile": PROFILE_VERDICT_KEYS,
}


def _load() -> dict:
    return json.loads(_FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_the_generator_byte_for_byte() -> None:
    assert _load() == build()


def test_schema_is_pinned_to_the_python_source() -> None:
    data = _load()
    assert data["schema"] == SCHEMA == "hermes-gateway-feishu-v1"
    assert "injected facts" in data["partial"]
    assert data["source"].startswith("plugins/platforms/feishu/adapter.py")
    assert "gateway/platforms/base.py" in data["source"]
    assert data["fact_keys"] == list(FACT_KEYS)
    assert data["verdict_keys"] == list(VERDICT_KEYS)
    assert data["defaults"] == {
        "dedup_ttl_ms": 86400 * 1000,
        "card_dedup_ttl_ms": 15 * 60 * 1000,
        "dedup_cache_size": 2048,
        "group_policy": "allowlist",
        "comment_policy": "pairing",
        "allow_bots": "none",
        "require_mention": True,
        "interactive_kinds": ["approval", "update_prompt", "clarify", "picker"],
        "locale": "zh_cn",
        "comment_tools": COMMENT_TOOLS,
    }


def test_case_count_names_and_fact_shapes() -> None:
    recorded = cases()
    assert 60 <= len(recorded) <= 90
    assert len({case["name"] for case in recorded}) == len(recorded)
    for case in recorded:
        name = case["name"]
        assert tuple(case["input"]) == FACT_KEYS, name
        assert tuple(case["expected"]) == VERDICT_KEYS, name
        for key, keys in _SHAPES.items():
            assert tuple(case["input"][key]) == keys, (name, key)
        for key, keys in _VERDICT_SHAPES.items():
            assert tuple(case["expected"][key]) == keys, (name, key)
        for row in case["input"]["message"]["mentions"]:
            assert tuple(row) == MENTION_KEYS, name
        assert tuple(case["input"]["message"]["bot"]) == BOT_KEYS, name


def test_every_case_recomputes_from_injected_facts() -> None:
    for case in cases():
        assert mirror(case["input"]) == case["expected"], case["name"]


def test_python_defaults_and_decision_vocabulary() -> None:
    assert (DEFAULT_TTL_MS, DEFAULT_CARD_TTL_MS, DEFAULT_DEDUP_CACHE_SIZE) == (
        86400 * 1000, 15 * 60 * 1000, 2048,
    )
    assert (DEFAULT_GROUP_POLICY, DEFAULT_POLICY, DEFAULT_ALLOW_BOTS, DEFAULT_REQUIRE_MENTION) == (
        "allowlist", "pairing", "none", True,
    )
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert by_name["route_message"]["decision"] == "accept"
    assert by_name["route_message"]["mentions"]["text"] == "hello"
    assert by_name["route_read_recall_ignored"]["decision"] == "ignore"
    assert by_name["mentions_command_after_strip"]["mentions"]["command"] == "deploy"
    assert by_name["mentions_pure_self_dropped"]["mentions"]["dropped"] is True
    assert by_name["mentions_wrong_bot_not_self"]["mentions"]["mentions_bot"] is False
    assert by_name["shape_markdown_post"]["shape"]["msg_type"] == "post"
    assert by_name["shape_interactive_approval"]["shape"]["msg_type"] == "interactive"
    assert by_name["reply_topic_thread_anchor"]["reply"]["reply_anchor"] == "om_parent"
    assert by_name["reply_quote_root_not_topic"]["reply"]["session_thread_id"] == ""
    assert by_name["media_opus_voice"]["media"]["upload_type"] == "opus"
    assert by_name["media_opus_downgrade"]["media"]["reason"] == "audio_downgrade"
    assert by_name["dedup_seen_in_ttl"]["dedup"]["duplicate"] is True
    assert by_name["dedup_expired"]["dedup"]["reason"] == "expired"


def test_fail_closed_refusals_and_no_wrong_bot_delivery() -> None:
    by_name = {case["name"]: case["expected"] for case in cases()}
    assert _FAIL_CLOSED <= by_name.keys()
    for name in _FAIL_CLOSED:
        expected = by_name[name]
        assert expected["decision"] == "refuse", name
        assert expected["profile"]["reason"] in REFUSAL_REASONS or name.startswith("doc_gate_"), name
        assert expected["prompt_cache_stable"] is True, name
    assert by_name["profile_wrong_bot_delivery"]["no_wrong_bot_delivery"] is False
    assert by_name["profile_dm_allowed"]["no_wrong_bot_delivery"] is True
    assert by_name["profile_unbound_secondary"]["profile"]["reason"] == "unbound_secondary"
    assert by_name["profile_unserved_route"]["profile"]["reason"] == "unserved_profile"
    assert by_name["profile_unknown_chat"]["profile"]["reason"] == "unknown_chat"
    assert by_name["doc_gate_unbound_secondary"]["doc_gate"]["reason"] == "unbound_secondary"


def test_cache_and_toolset_boundary_invariants() -> None:
    for expected in (case["expected"] for case in cases()):
        # Feishu decisions never mutate the cached prompt prefix or toolsets mid-conversation.
        assert expected["prompt_cache_stable"] is True
    allowed = by_name = {case["name"]: case["expected"] for case in cases()}
    assert allowed["doc_gate_pairing_approved"]["doc_gate"]["toolsets"] == [
        "feishu_doc", "feishu_drive",
    ]
    assert allowed["doc_gate_allowlist_denied"]["doc_gate"]["toolsets"] == []
    assert allowed["doc_gate_wiki_recheck"]["doc_gate"]["match_source"] == "exact:wiki:wiki1"
    assert allowed["doc_gate_wiki_recheck"]["doc_gate"]["wiki_recheck"] is False
    assert allowed["doc_gate_wiki_recheck_pending"]["doc_gate"]["wiki_recheck"] is True
    assert allowed["doc_gate_wiki_recheck_pending"]["doc_gate"]["match_source"] == "wildcard"


def test_no_real_paths_or_secrets_are_recorded() -> None:
    text = _FIXTURE.read_text(encoding="utf-8")
    for leaked in ("FEISHU_APP_SECRET", "app_secret", "C:\\Users", "os.environ", "~/.hermes"):
        assert leaked not in text, leaked


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
