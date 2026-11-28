"""Freshness guard for the secret-storage / vault / keychain decision core.

Re-derives the whole fixture from the ast-pinned Python mirror in
``gen_gateway_secret_store_fixtures.py`` and compares it with the committed
``migration/fixtures/gateway_secret_store.json``. The Rust replay is
``rust/hermes_backend/tests/gateway_secret_store_parity.rs`` (module
``rust/hermes_backend/src/gateway_secret_store.rs``).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_secret_store_fixtures as gen

FIXTURE = _HERE / "fixtures" / "gateway_secret_store.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _by_id(data: dict) -> dict[str, dict]:
    return {case["id"]: case for case in data["cases"]}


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


def test_fixture_matches_current_sources() -> None:
    """Fresh against a fresh run of the ast-pinned mirror."""
    assert _committed() == gen.build_fixture()


def test_thirtyfive_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-secret-store-v1"
    assert "no env/fs/clock" in data["partial"]
    assert any("reused, not duplicated" in src for src in data["source"])
    assert len(cases) == 35
    assert len({case["id"] for case in cases}) == 35  # unique ids

    # Every case carries the full typed fact set and the full composed verdict.
    for case in cases:
        assert set(case["facts"]) == set(gen.DEFAULT_FACTS)
        assert set(case["expected"]) == {
            "name",
            "value",
            "route",
            "key_storage",
            "binding",
            "operation",
            "persistence",
            "redaction",
        }
        assert set(case["expected"]["name"]) == {"verdict", "env_name"}
        assert set(case["expected"]["value"]) == {"verdict", "mask_shape"}
        assert set(case["expected"]["route"]) == {"destination", "reason"}
        assert set(case["expected"]["key_storage"]) == {"backend", "reason"}
        assert set(case["expected"]["persistence"]) == {"verdict", "remove_source"}
        assert set(case["expected"]["redaction"]) == {
            "verdict",
            "redacted_diagnostic",
            "replaced_count",
        }


def test_ast_asserts_pin_the_real_python_constants() -> None:
    gen._assert_sources()  # raises on any drift in the pinned source literals
    constants = _committed()["constants"]
    assert constants["env_shape"] == r"^[A-Z][A-Z0-9_]*$"
    assert constants["vault_kinds"] == ["login", "payment", "address"]
    assert constants["login_identifier_types"] == ["email", "phone", "username"]
    assert constants["key_storage_targets"] == ["file", "keychain"]
    assert constants["min_known_secret_len"] == 8
    assert "keyring.backends.fail" in constants["not_a_keychain"]
    assert "keyring.backends.null" in constants["not_a_keychain"]
    assert "keyrings.alt" in constants["not_a_keychain"]
    assert constants["secret_prefixes"] == ["sk-", "xox", "ghp_", "Bearer "]
    assert constants["default_token_env"] == "BWS_ACCESS_TOKEN"
    assert constants["vault_key_service"] == "Hermes Agent vault key"


def test_no_verdict_ever_contains_a_secret_value() -> None:
    for case in _committed()["cases"]:
        wire = json.dumps(case["expected"], ensure_ascii=False)
        secrets = case["facts"]["diagnostic"]["known_secrets"]
        for secret in secrets:
            if isinstance(secret, str) and len(secret.strip()) >= gen.MIN_SECRET_LEN:
                assert secret not in wire, f"{case['id']} leaked a known secret value"
        # Verdicts carry opaque names/shapes only, never a credential value carrier.
        forbidden = {
            "access_token",
            "refresh_token",
            "token",
            "api_key",
            "password",
            "client_secret",
            "secret_value",
            "repr",
            "known_secrets",
            "diagnostic",
        }
        assert not (forbidden & _keys(case["expected"])), case["id"]


def test_fail_closed_storage_rules() -> None:
    by_id = _by_id(_committed())

    empty = by_id["empty_fail_closed"]["expected"]
    assert empty["name"]["verdict"] == "refused_empty"
    assert empty["operation"] == "denied_unknown_name"
    assert empty["binding"] == "unscoped"
    assert empty["route"]["destination"] == "refused"

    no_keychain = by_id["vault_key_keychain_unavailable"]["expected"]
    assert no_keychain["key_storage"] == {
        "backend": "refused",
        "reason": "keychain_unavailable",
    }
    assert no_keychain["operation"] == "denied_keychain_unavailable"

    foreign = by_id["foreign_keychain_pointer_refused"]["expected"]
    assert foreign["key_storage"]["reason"] == "foreign_pointer"
    assert foreign["operation"] == "denied_foreign_pointer"

    unknown_key = by_id["secret_read_unknown_key"]["expected"]
    assert unknown_key["operation"] == "denied_unknown_key"

    cross = by_id["cross_profile_read_denied"]["expected"]
    assert cross["binding"] == "cross_profile"
    assert cross["operation"] == "denied_cross_profile"

    leak = by_id["launch_profile_leak_denied"]["expected"]
    assert leak["binding"] == "launch_profile_leak"
    assert leak["operation"] == "denied_cross_profile"

    inherited = by_id["inherited_child_read"]["expected"]
    assert inherited["binding"] == "inherited"
    assert inherited["operation"] == "allowed"

    mask = by_id["write_mask_value_refused"]["expected"]
    assert mask["value"]["verdict"] == "refused_mask"
    assert mask["operation"] == "denied_invalid_value"


def test_routing_and_value_rules() -> None:
    by_id = _by_id(_committed())

    secret = by_id["secret_with_explicit_env_name"]["expected"]
    assert secret["name"] == {
        "verdict": "valid_secret",
        "env_name": "ANTHROPIC_CLIENT_SECRET",
    }
    assert secret["route"] == {"destination": "dotenv", "reason": "secret_only"}
    refused = by_id["secret_without_env_name_refused"]["expected"]
    assert refused["route"] == {"destination": "refused", "reason": "missing_env_name"}
    shape = by_id["secret_shape_uses_key_as_env_name"]["expected"]
    assert shape["route"]["destination"] == "dotenv"
    assert shape["name"]["env_name"] == "OPENAI_API_KEY"

    setting = by_id["non_secret_setting_to_config"]["expected"]
    assert setting["route"] == {"destination": "config_yaml", "reason": "config_setting"}
    upper = by_id["non_secret_upper_snake_to_dotenv"]["expected"]
    assert upper["route"] == {"destination": "dotenv", "reason": "env_setting_shape"}
    registered = by_id["registered_lowercase_setting"]["expected"]
    assert registered["name"]["env_name"] == "DISCORD_HOME_CHANNEL"
    assert registered["route"]["destination"] == "dotenv"

    reference = by_id["write_env_reference_accepted"]["expected"]
    assert reference["value"] == {
        "verdict": "accepted_env_reference",
        "mask_shape": "env_reference",
    }
    sanitized = by_id["write_non_ascii_sanitized"]["expected"]
    assert sanitized["value"]["verdict"] == "accepted_sanitized"
    accepted = by_id["write_real_secret_accepted"]["expected"]
    assert accepted["value"]["verdict"] == "accepted"


def test_keychain_and_rotation_rules() -> None:
    by_id = _by_id(_committed())

    keychain = by_id["vault_key_to_keychain"]["expected"]["key_storage"]
    assert keychain == {"backend": "keychain", "reason": "keychain_storage"}
    keyfile = by_id["vault_key_to_keyfile"]["expected"]["key_storage"]
    assert keyfile == {"backend": "key_file", "reason": "file_storage"}
    unknown = by_id["vault_key_unknown_storage"]["expected"]["key_storage"]
    assert unknown == {"backend": "refused", "reason": "unknown_storage"}

    verified = by_id["rotate_env_token_verified"]["expected"]["persistence"]
    assert verified == {"verdict": "persisted", "remove_source": False}
    unverified = by_id["rotate_env_token_unverified"]["expected"]["persistence"]
    assert unverified["verdict"] == "refused_unverified"

    pending = by_id["rotate_vault_key_write_then_prove"]["expected"]["persistence"]
    assert pending == {"verdict": "write_then_prove", "remove_source": False}
    proven = by_id["rotate_vault_key_proven"]["expected"]["persistence"]
    assert proven == {"verdict": "persisted", "remove_source": True}
    no_key = by_id["rotate_vault_key_no_key"]["expected"]["persistence"]
    assert no_key["verdict"] == "refused_no_key"


def test_redaction_rules_and_deterministic_ordering() -> None:
    by_id = _by_id(_committed())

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
    short = by_id["short_secret_not_replaced"]["expected"]["redaction"]
    assert short["verdict"] == "clean"

    # Longest secret first, then lexicographic: deterministic regardless of set order.
    multi = by_id["multi_secret_sorted_redaction"]["expected"]["redaction"]
    assert multi == {
        "verdict": "redacted",
        "redacted_diagnostic": "key *** and ***",
        "replaced_count": 2,
    }


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
