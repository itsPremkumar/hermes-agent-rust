"""Python-side freshness guard for the Codex endpoint-quirk fixtures.

Re-computes every recorded output from the pinned Python source of truth and
asserts it still matches `fixtures/codex_quirks.json`. The Rust side replays the
same JSON in `rust/hermes_providers/tests/codex_quirks_parity.rs`, so the two
halves cannot silently drift apart.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_codex_quirks_fixtures import OUT, collect


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = json.loads(OUT.read_text(encoding="utf-8"))
    fresh = collect()
    assert fresh == recorded, "codex_quirks.json is stale — regenerate with gen_codex_quirks_fixtures.py"


def test_fixture_shape_counts() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    assert len(data["hostnames"]) == 16
    assert len(data["official_codex_base_urls"]) == 10
    assert len(data["opencode_families"]) == 11
    assert len(data["opencode_backends"]) == 10
    assert len(data["perplexity_backends"]) == 5
    assert len(data["xai_native_web_search"]) == 7
    assert len(data["reserves_tool_search"]) == 8
    assert len(data["openai_api_origin"]) == 6
    assert len(data["official_openai_route"]) == 10
    assert len(data["astra_models"]) == 6
    assert len(data["grok_46_family"]) == 6
    assert len(data["xai_supported_efforts"]) == 5
    assert len(data["astra_sanitize"]) == 7
    assert len(data["effort_clamps"]) == 20
