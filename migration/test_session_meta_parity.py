"""Fixture-freshness check for the session-metadata Rust parity replay.

The Rust integration test in
``rust/hermes_backend/tests/session_meta_parity.rs`` replays
``migration/fixtures/session_meta.json`` byte-for-byte. This test keeps that
file honest against the pinned Python: it re-records every case (with injected
clock/hex/path-root facts) and re-checks the source-of-truth constants the port
claims to preserve.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_session_meta_fixtures import OUT, collect
from session_rules import session_ids as sids

FIXTURE = OUT
_GROUPS = ("session_ids", "validate_ids", "file_names", "titles", "dirs", "profile_names")


def _fixtures() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    assert collect() == _fixtures(), (
        "session_meta.json is stale — regenerate with gen_session_meta_fixtures.py"
    )


def test_fixture_case_count_is_bounded() -> None:
    recorded = _fixtures()
    total = sum(len(recorded[group]) for group in _GROUPS)
    assert 12 <= total <= 20, f"case count = {total}"
    for group in _GROUPS:
        ids = [case["id"] for case in recorded[group]]
        assert len(ids) == len(set(ids)), f"duplicate ids in {group}"


def test_pinned_python_mint_contract_still_holds() -> None:
    assert sids.DEFAULT_HEX_LEN == 6
    assert sids.SESSION_ID_PATTERN.pattern == r"^\d{8}_\d{6}_"
    assert sids.is_known_session_id("20260102_030405_abcdef")
    # Derived-id shapes are known to salvage but are NOT canonical mint ids.
    assert sids.is_known_session_id("cron_ab12cd34ef56_20260102_030405")
