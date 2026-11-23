"""Python-side freshness guard for the Codex Responses adapter fixtures.

Re-computes every recorded output from the pinned Python source of truth and
asserts it still matches `fixtures/codex_adapter.json`. Rust replays the same
JSON in `rust/hermes_providers/tests/codex_adapter_parity.rs`, so the two halves
cannot silently drift apart.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_codex_adapter_fixtures import OUT, collect


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = json.loads(OUT.read_text(encoding="utf-8"))
    fresh = collect()
    assert fresh == recorded, "codex_adapter.json is stale — regenerate with gen_codex_adapter_fixtures.py"


def test_fixture_shape_counts() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    cases = data["cases"]
    assert 15 <= len(cases) <= 25
    ops = [case["op"] for case in cases]
    assert set(ops) == {
        "classify_responses_issuer",
        "canonical_issuer_kind",
        "openai_reasoning_family",
        "is_openai_api_issuer",
        "model_can_read_blob",
        "wire_model_identity",
        "classify_responses_route",
        "drops_replay_item_ids",
        "neutralize_harmony_tokens",
        "neutralize_harmony_structure",
        "summarize_user_message_for_log",
        "format_responses_error",
        "strip_unverified_reasoning_items",
        "preflight_tool",
        "preflight_function_call",
        "preflight_function_call_output",
    }
    assert Path(OUT).stat().st_size > 1000
