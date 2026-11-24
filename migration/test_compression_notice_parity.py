"""Python-side freshness guard for the native compression-notice fixtures.

Re-executes the pinned real helpers in ``agent/agent_init_compression_notice.py``
via the generator's injected-fact harness (temp marker path, fake agent/cs,
captured stdout) over every recorded case and checks that the notice state, the
seen flag, the banner text, the stashed notice, the summary line, the record and
display decisions still match ``migration/fixtures/compression_notice.json``.
The Rust replay is ``rust/hermes_core/tests/compression_notice_parity.rs``.

This is a freshness check only — it does not build the native crate, read a real
user home, touch config, use a clock/network/credential or call an LLM.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_compression_notice_fixtures import (  # noqa: E402
    CASES,
    expected_for,
)

FIXTURE = _HERE / "fixtures" / "compression_notice.json"

_FACT_KEYS = {
    "autoraise_present",
    "autoraise_model",
    "autoraise_from",
    "autoraise_to",
    "context_length",
    "marker_contents",
    "cs_enabled",
    "autoraise_notice_enabled",
    "quiet_mode",
    "threshold_percent",
    "cs_threshold",
    "threshold_tokens",
    "threshold_tokens_cap",
    "effective_threshold_cap",
}


def test_compression_notice_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == expected_for(source), name


def test_fixture_uses_literal_injected_facts_only() -> None:
    """Every case is a closed injected-fact dict — no paths, clock or secrets."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        facts = case["facts"]
        assert set(facts) == _FACT_KEYS, case["name"]
        assert isinstance(facts["context_length"], int), case["name"]
        assert isinstance(facts["threshold_tokens"], int), case["name"]
        for key in ("autoraise_from", "autoraise_to", "cs_threshold"):
            assert facts[key] is None or isinstance(facts[key], (int, float)), case["name"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
