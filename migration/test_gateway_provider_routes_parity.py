"""Freshness guard for the provider-routing / failover / media Rust parity core.

Re-derives the whole fixture from the ast-pinned Python mirror in
``gen_gateway_provider_routes_fixtures.py`` and compares it byte-for-byte with
the committed ``migration/fixtures/gateway_provider_routes.json``. The Rust
replay is ``rust/hermes_backend/tests/gateway_provider_routes_parity.rs``
(module ``rust/hermes_backend/src/gateway_provider_routes.rs``).
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_gateway_provider_routes_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_provider_routes.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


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
    """Byte-for-byte fresh against a fresh run of the ast-pinned mirror."""
    assert _committed() == gen.build_fixture()


def test_fifty_seven_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-gateway-provider-routes-v1"
    assert "no env/fs/clock/catalog" in data["partial"]
    assert any("existing pure cores; reused" in src for src in data["source"])
    assert len(cases) == 57
    assert len({case["id"] for case in cases}) == 57  # unique ids

    for case in cases:
        assert set(case["facts"]) == set(gen.DEFAULT_FACTS)
        assert set(case["expected"]) == {
            "verdict", "reason", "provider", "api_mode", "model", "base_url",
            "auth_mode", "fallback_order", "failover", "media", "relay", "endpoint",
        }
        assert set(case["expected"]["failover"]) == {
            "reason", "class", "retryable", "rotate_credential", "fallback", "compress",
        }
        assert set(case["expected"]["media"]) == {
            "eligibility", "reason", "cap_bytes", "effective_count",
        }
        assert set(case["expected"]["relay"]) == {"decision", "operation"}
        assert set(case["expected"]["endpoint"]) == {
            "host", "tls", "proxy", "origin", "cross_origin_safe_headers",
        }


def test_ast_asserts_pin_the_real_python_constants() -> None:
    gen._assert_sources()  # raises on any drift in the pinned source literals
    constants = _committed()["constants"]
    assert constants["default_api_mode"] == "chat_completions"
    assert constants["default_auth_type"] == "api_key"
    assert constants["flat_resellers"] == ["opencode", "opencode-go"]
    assert constants["responses_hosts"] == ["api.meta.ai", "api.router.com"]
    assert constants["vertex_names"] == ["vertex", "google-vertex", "vertex-ai", "gcp-vertex", "vertexai"]
    assert constants["cross_origin_safe_headers"] == ["accept", "user-agent"]
    assert constants["outbound_image_limit"] == 20
    assert constants["outbound_image_hard_limit"] == 100
    assert constants["outbound_image_budget_bytes"] == 24_000_000
    assert constants["image_save_cap_bytes"] == 25 * 1024 * 1024
    assert constants["video_save_cap_bytes"] == 200 * 1024 * 1024
    assert constants["max_save_url_redirects"] == 5
    assert constants["redirect_status_codes"] == [301, 302, 303, 307, 308]
    assert constants["relay_ops"] == {
        "chat_completions": "openai.chat_completions",
        "codex_responses": "openai.responses",
        "anthropic_messages": "anthropic.messages",
    }


def test_fail_closed_and_no_secret_carriers() -> None:
    data = _committed()
    by_id = {case["id"]: case for case in data["cases"]}
    assert by_id["route_empty_model_refused"]["expected"]["reason"] == "unknown_model"
    assert by_id["route_unknown_provider_refused"]["expected"]["reason"] == "unknown_provider"
    assert by_id["auth_missing_credentials_refused"]["expected"]["reason"] == "missing_credentials"
    assert by_id["auth_missing_credentials_refused"]["expected"]["auth_mode"] == "none"
    assert by_id["media_image_over_save_cap"]["expected"]["media"]["eligibility"] == "refused"

    forbidden = {
        "access_token", "refresh_token", "token", "api_key", "password",
        "client_secret", "secret_value", "credential",
    }
    for case in data["cases"]:
        assert not (forbidden & _keys(case["expected"])), case["id"]
        assert case["expected"]["verdict"] in {"routed", "fallback", "refused"}
