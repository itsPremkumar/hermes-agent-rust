"""Python-side freshness guard for the relay managed-stream codec fixtures.

Re-computes every recorded output from the pinned Python source of truth and
asserts it still matches `fixtures/relay_codec.json`. The Rust side replays the
same JSON in `rust/hermes_providers/tests/relay_codec_parity.rs`, so the two
halves cannot silently drift apart.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_relay_codec_fixtures import OUT, collect


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = json.loads(OUT.read_text(encoding="utf-8"))
    fresh = collect()
    assert fresh == recorded, "relay_codec.json is stale — regenerate with gen_relay_codec_fixtures.py"


def test_fixture_shape_counts() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    assert len(data["routing"]) == 9
    assert len(data["json_equal"]) == 12
    assert len(data["response_model_name"]) == 9
    assert len(data["managed_stream"]) == 9
    assert len(data["chat_accumulator"]) == 22
    assert len(data["anthropic_accumulator"]) == 16
    assert len(data["text_helpers"]) == 13
    assert Path(OUT).stat().st_size > 1000
