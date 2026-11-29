"""Python-side freshness guard for the RELAY / WS BRIDGE decision fixtures.

Re-computes every recorded case from the pinned Python source (read via ``ast``)
plus the pure mirror in ``gen_gateway_relay_fixtures`` and asserts the committed
``gateway_relay.json`` has not drifted. The Rust half replays the same JSON in
``rust/hermes_backend/tests/gateway_relay_parity.rs``, so neither side can move
without this guard failing.
"""

from __future__ import annotations

import json

from gen_gateway_relay_fixtures import OUT, build


def test_fixture_matches_python_source_of_truth() -> None:
    recorded = json.loads(OUT.read_text(encoding="utf-8"))
    assert build() == recorded, (
        "gateway_relay.json is stale — regenerate with gen_gateway_relay_fixtures.py"
    )


def test_fixture_shape_counts() -> None:
    data = json.loads(OUT.read_text(encoding="utf-8"))
    cases = data["cases"]
    assert {name: len(rows) for name, rows in cases.items()} == {
        "frame": 14,
        "token": 7,
        "auth_close": 10,
        "auth_dial": 3,
        "auth_upgrade": 4,
        "capability": 10,
        "hello": 3,
        "ingress": 8,
        "ack": 7,
        "cursor": 5,
        "backoff": 7,
        "target": 9,
        "delivery": 6,
        "shutdown": 6,
        "settle": 7,
        "gate": 8,
        "bot_relay": 5,
    }
    assert sum(len(rows) for rows in cases.values()) == 119
    assert OUT.stat().st_size > 10_000
    assert all(case["name"] for rows in cases.values() for case in rows)


def test_schema_pins_python_defaults() -> None:
    constants = json.loads(OUT.read_text(encoding="utf-8"))["schema"]["constants"]
    assert constants["unauthorized_close_code"] == 4401
    assert constants["expired_close_reason"] == "expired"
    assert constants["upgrade_ttl_seconds"] == 300
    assert constants["legacy_ops"] == ["send", "edit", "typing", "follow_up"]
    assert constants["seen_inbound_max"] == 512
    assert constants["turn_max_attempts"] == 2
    assert constants["permanent_refusals"] == [
        "permission_denied",
        "invalid_params",
        "admission_conflict",
        "profile_mismatch",
        "not_found",
    ]


def test_no_verdict_emits_a_token_or_secret() -> None:
    """The mirror never copies a bearer into an expected result, and neither may Rust."""
    data = json.loads(OUT.read_text(encoding="utf-8"))
    for section, rows in data["cases"].items():
        for case in rows:
            expected = json.dumps(case["expected"], ensure_ascii=False)
            assert "Bearer " not in expected, (section, case["name"])
            assert "gateway-7:" not in expected, (section, case["name"])
            assert '"token"' not in expected, (section, case["name"])
