"""Python-side freshness guard for the native gateway-control fixtures.

Re-runs every recorded control-socket scenario through the AST-asserted Python mirror on each
invocation — including the source-shape assertions against the real gateway/desktop files — and
checks the committed fixture still matches. The Rust replay lives in
`rust/hermes_backend/tests/gateway_control_parity.rs`.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_control_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_control.json"


def test_gateway_control_fixture_matches_pinned_sources() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    assert counts == {"routing": 6, "identify": 2, "status": 2, "resolve": 7, "ticket": 16}, counts

    # build_cases() calls assert_source_shapes(): drift in control_socket, control_resolve,
    # control_dispatch, status, runtime_bootstrap, GatewayEndpoint, the login subject or the
    # Desktop ticketScope() fails this test even before the fixture is compared.
    fresh = gen.build_cases()
    assert len(fresh) == len(cases) == 33

    by_name = {case["name"]: case for case in fresh}
    assert len(by_name) == len(cases)

    for recorded in cases:
        name = recorded["name"]
        assert name in by_name, f"{name} disappeared from the generator"
        assert by_name[name] == recorded, (
            f"{name} no longer matches the pinned Python shapes; re-run "
            f"gen_gateway_control_fixtures.py and commit the refreshed fixture"
        )


def test_pinned_protocol_and_reply_constants() -> None:
    assert gen.CONTROL_PROTOCOL_VERSION == gen.RESOLVE_PROTOCOL == 1
    assert gen.TICKET_TTL_SECONDS == 30
    assert gen.GATEWAY_WS_PROTOCOL == "hermes-gateway-v1"
    assert gen.GATEWAY_WS_TICKET_PREFIX == "hermes-gateway-ticket."


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
