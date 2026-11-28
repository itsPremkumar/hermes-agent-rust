"""Freshness guard for the F8 provider-auth / credential-rotation / secret-scope core.

Re-derives the whole fixture from the ast-pinned Python mirror in
``gen_gateway_auth_fixtures.py`` and compares it byte-for-byte with the committed
``migration/fixtures/gateway_auth.json``. The Rust replay is
``rust/hermes_backend/tests/gateway_auth_parity.rs`` (module
``rust/hermes_backend/src/gateway_auth.rs``).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_auth_fixtures as gen

FIXTURE = _HERE / "fixtures" / "gateway_auth.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _by_id(data: dict) -> dict[str, dict]:
    return {case["id"]: case for case in data["cases"]}


def test_fixture_matches_current_sources() -> None:
    """Byte-for-byte fresh against a fresh run of the ast-pinned mirror."""
    assert _committed() == gen.build_fixture()


def test_thirtytwo_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-auth-v1"
    assert "no env/fs/clock/store/socket" in data["partial"]
    assert any("credentials.rs (existing pure core; reused" in src for src in data["source"])
    assert len(cases) == 32
    assert len({case["id"] for case in cases}) == 32  # unique ids

    # Every case carries the full typed fact set and the full composed verdict.
    for case in cases:
        assert set(case["facts"]) == set(gen.DEFAULT_FACTS)
        assert set(case["expected"]) == {
            "selection",
            "rotation",
            "binding",
            "env_route",
            "redaction",
        }
        assert set(case["expected"]["selection"]) == {
            "verdict",
            "selected_id",
            "auth_type",
            "strategy",
            "considered",
            "denied",
        }
        assert set(case["expected"]["rotation"]) == {
            "verdict",
            "eligible",
            "ttl_seconds",
        }


def test_ast_asserts_pin_the_real_python_constants() -> None:
    gen._assert_sources()  # raises on any drift in the pinned source literals
    constants = _committed()["constants"]
    assert constants["auth_oauth"] == "oauth"
    assert constants["auth_api_key"] == "api_key"
    assert constants["status_dead"] == "dead"
    assert constants["status_exhausted"] == "exhausted"
    assert constants["strategies"] == ["fill_first", "least_used", "random", "round_robin"]
    assert constants["ttl_401"] == 300
    assert constants["ttl_429"] == 3600
    assert constants["ttl_default"] == 3600
    assert constants["ttl_sole"] == 60
    assert constants["min_known_secret_len"] == 8
    assert constants["env_shape"] == r"^[A-Z][A-Z0-9_]*$"
    assert "credential_persist_failed" in constants["terminal_reasons"]


def test_no_verdict_ever_contains_a_secret_value() -> None:
    for case in _committed()["cases"]:
        wire = json.dumps(case["expected"], ensure_ascii=False)
        secrets = case["facts"]["diagnostic"]["known_secrets"]
        for secret in secrets:
            if isinstance(secret, str) and len(secret.strip()) >= gen.MIN_SECRET_LEN:
                assert secret not in wire, f"{case['id']} leaked a known secret value"
        # Verdicts carry opaque ids/names only, never a credential value carrier.
        forbidden = {
            "access_token",
            "refresh_token",
            "token",
            "api_key",
            "password",
            "client_secret",
            "secret_value",
        }
        assert not (forbidden & set(_keys(case["expected"]))), case["id"]


def _keys(node: Any) -> set[str]:
    out: set[str] = set()
    if isinstance(node, dict):
        for key, value in node.items():
            out.add(key)
            out |= _keys(value)
    elif isinstance(node, list):
        for value in node:
            out |= _keys(value)
    return out


def test_fail_closed_credential_rules() -> None:
    by_id = _by_id(_committed())

    empty = by_id["empty_fail_closed"]["expected"]
    assert empty["selection"]["verdict"] == "no_usable_credential"
    assert empty["selection"]["selected_id"] is None
    assert empty["rotation"]["verdict"] == "absent"
    assert empty["binding"] == "unscoped"

    leak = by_id["launch_profile_leak_denied"]["expected"]
    assert leak["selection"]["verdict"] == "scope_denied"
    assert leak["selection"]["selected_id"] is None
    assert leak["selection"]["denied"] == ["launch"]
    assert leak["binding"] == "launch_profile_leak"

    own = by_id["routed_secondary_own_credential"]["expected"]
    assert own["selection"]["verdict"] == "selected"
    assert own["selection"]["selected_id"] == "own"
    assert own["binding"] == "own"

    inherited = by_id["inherited_child_selected"]["expected"]
    assert inherited["binding"] == "inherited"
    assert inherited["selection"]["selected_id"] == "inherited"

    expired = by_id["expired_token_not_selected"]["expected"]
    assert expired["rotation"]["verdict"] == "expired"
    assert expired["rotation"]["eligible"] is True
    assert expired["selection"]["verdict"] == "no_usable_credential"

    cooling = by_id["cooling_down_excluded"]["expected"]
    assert cooling["rotation"]["verdict"] == "cooling_down"
    assert cooling["rotation"]["eligible"] is False
    assert cooling["selection"]["verdict"] == "no_usable_credential"

    stale = by_id["stale_refresh_due_selectable"]["expected"]
    assert stale["rotation"]["verdict"] == "refresh_due"
    assert stale["selection"]["selected_id"] == "stale"

    invalid = by_id["invalid_only_fail_closed"]["expected"]
    assert invalid["selection"]["verdict"] == "invalid_credential"
    assert invalid["rotation"]["verdict"] == "invalid"


def test_env_routing_and_redaction_rules() -> None:
    by_id = _by_id(_committed())

    secret = by_id["secret_with_explicit_env_name"]["expected"]["env_route"]
    assert secret == {
        "destination": "dotenv",
        "reason": "secret_only",
        "env_name": "ANTHROPIC_CLIENT_SECRET",
    }
    refused = by_id["secret_without_env_name_refused"]["expected"]["env_route"]
    assert refused["destination"] == "refused"
    assert refused["reason"] == "missing_env_name"
    shape = by_id["secret_shape_uses_key_as_env_name"]["expected"]["env_route"]
    assert shape == {
        "destination": "dotenv",
        "reason": "secret_only",
        "env_name": "OPENAI_API_KEY",
    }
    setting = by_id["non_secret_upper_snake"]["expected"]["env_route"]
    assert setting["destination"] == "dotenv"
    assert setting["reason"] == "env_setting_shape"
    config = by_id["non_secret_dotted"]["expected"]["env_route"]
    assert config == {
        "destination": "config_yaml",
        "reason": "config_setting",
        "env_name": None,
    }

    redacted = by_id["redacts_known_secret"]["expected"]["redaction"]
    assert redacted == {
        "verdict": "redacted",
        "redacted_diagnostic": "Invalid API key ***",
        "replaced_count": 1,
    }
    pattern = by_id["pattern_prefix_without_known_secret"]["expected"]["redaction"]
    assert pattern["verdict"] == "pattern_pass_required"
    assert pattern["replaced_count"] == 0
    clean = by_id["clean_diagnostic"]["expected"]["redaction"]
    assert clean["verdict"] == "clean"


def test_deterministic_ordering_and_ttl_reuse() -> None:
    by_id = _by_id(_committed())

    least = by_id["least_used_pick"]["expected"]["selection"]
    assert least["verdict"] == "selected"
    assert least["selected_id"] == "b"  # fewer requests, not lower priority
    random = by_id["random_index_pick"]["expected"]["selection"]
    assert random["selected_id"] == "b"  # injected index, no RNG
    fallback = by_id["unknown_strategy_falls_back"]["expected"]["selection"]
    assert fallback["strategy"] == "fill_first"

    oat = by_id["anthropic_oat_is_oauth"]["expected"]["selection"]
    assert oat["auth_type"] == "oauth"
    explicit = by_id["explicit_auth_type_kept"]["expected"]["selection"]
    assert explicit["auth_type"] == "oauth-device"

    sole = by_id["billing_ttl_full_bench"]["expected"]["rotation"]
    assert sole["ttl_seconds"] == 3600  # billing keeps the full bench even when sole

    # Considered/denied lists are always sorted, never set/hash order.
    for case in _committed()["cases"]:
        selection = case["expected"]["selection"]
        assert selection["considered"] == sorted(selection["considered"])
        assert selection["denied"] == sorted(selection["denied"])


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
