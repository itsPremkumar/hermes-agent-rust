"""Python-side freshness guard for the Codex Responses codec fixtures.

Re-computes every recorded output from the pinned Python source of truth and
asserts it still matches `fixtures/codex_codec.json`. The Rust side replays the
same JSON in `rust/hermes_providers/tests/codex_codec_parity.rs`, so the two
halves cannot silently drift apart.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_codex_codec_fixtures import OUT, collect


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = json.loads(OUT.read_text(encoding="utf-8"))
    fresh = collect()
    assert fresh == recorded, "codex_codec.json is stale — regenerate with gen_codex_codec_fixtures.py"


def test_fixture_shape_counts() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    assert len(data["tools"]) == 6
    assert len(data["messages"]) == 10
    assert len(data["responses"]) == 10
    assert len(data["finish_reasons"]) == 8
    assert len(data["requests"]) == 5
    assert Path(OUT).stat().st_size > 1000
