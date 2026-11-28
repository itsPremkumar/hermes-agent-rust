"""Python-side freshness guard for the native adapter-routing fixtures.

Re-runs every recorded routing/authz scenario through the pinned Python mirror on
each invocation and checks the committed fixture still matches, including the
``ast`` source pins that keep the mirror honest. The Rust replay lives in
``rust/hermes_backend/tests/gateway_adapters_parity.rs``.

This is distinct from ``test_gateway_adapters_parity.py``, which guards the
generated *field-name contract mirror* in ``hermes_contracts``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_adapters_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_adapters_routing.json"


def test_gateway_adapters_routing_fixture_matches_pinned_source() -> None:
    # The AST pins must still hold before any comparison is meaningful.
    gen.assert_source_pins()

    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert all(case["kind"] == "adapters" for case in cases)

    fresh = gen.build_cases()
    assert len(fresh) == len(cases) == 71

    by_name = {case["name"]: case for case in fresh}
    assert len(by_name) == len(cases)

    for recorded in cases:
        name = recorded["name"]
        assert name in by_name, f"{name} disappeared from the generator"
        assert by_name[name] == recorded, (
            f"{name} no longer matches the pinned Python source; re-run "
            f"gen_gateway_adapters_fixtures.py and commit the refreshed fixture"
        )


def test_gateway_adapters_routing_decision_vocabulary_is_stable() -> None:
    """Every case replays all eight decision bundles, never a subset."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    expected_keys = {
        "selection", "ingress", "prefix", "dedupe",
        "outbound", "token_lock", "media", "shutdown",
    }
    for case in cases:
        assert set(case["facts"]) == expected_keys, case["name"]
        assert set(case["expected"]) == expected_keys, case["name"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
