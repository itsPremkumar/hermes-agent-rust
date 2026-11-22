"""Fixture-freshness check for the request-header Rust parity replay.

The Rust integration test in
``rust/hermes_providers/tests/request_headers_parity.rs`` replays
``migration/fixtures/request_headers.json`` byte-for-byte. This test keeps that
file honest against the pinned Python source of truth: every recorded output is
recomputed from the real header helpers by ``gen_request_headers_fixtures.py``.
"""

from __future__ import annotations

import json

from gen_request_headers_fixtures import OUT, collect


def _recorded() -> dict:
    return json.loads(OUT.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    assert collect() == _recorded(), (
        "request_headers.json is stale -- regenerate with gen_request_headers_fixtures.py"
    )


def test_fixture_shape_counts() -> None:
    data = _recorded()
    assert len(data["construction"]) == 9
    assert len(data["redaction"]) == 13
    assert len(data["header_names"]) == 3
    assert sum(len(v) for v in data.values()) == 25
    assert {case["func"] for case in data["construction"]} == {
        "normalize_extra_headers",
        "merge_extra_headers",
        "set_extra_header",
        "beta_header",
        "attribution_headers",
        "bearer_auth_headers",
    }
