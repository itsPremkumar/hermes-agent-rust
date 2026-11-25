"""Fixture-freshness checks for the auxiliary error-policy Rust parity replays.

The fixture is shared by ``hermes_providers::aux_error_policy`` and the
``hermes_core``-native ``aux_error_policy`` port; both replay these exact bytes.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

import migration.gen_aux_error_policy_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "aux_error_policy.json"

# Mirrored here (not imported) so drift in the generator's allowlist is caught.
# sorted() normalizes any set-derived ordering before comparison.
FACT_KEYS = (
    "hook_declines_fallback",
    "interrupted",
    "quota_exhausted",
    "reason",
    "rejects_parameter",
    "retryable",
    "route_rejects_model",
    "rung_spent",
    "should_fallback",
    "should_rotate_credential",
    "status_code",
    "statusless_structured",
    "transport_connection",
    "welcome_refusal",
)
EXPECTED_KEYS = (
    "auth_refresh",
    "benches_provider",
    "fallback_label",
    "ladder_accepts",
    "resend_cannot_help",
    "same_key_retry",
    "same_provider_retry",
    "stream_negotiation_reraises",
)


def _cases() -> list[dict]:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_aux_error_policy_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "aux_error_policy.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")


def test_aux_error_policy_fact_shapes_match_allowlist() -> None:
    cases = _cases()
    assert 15 <= len(cases) <= 25
    assert len({case["name"] for case in cases}) == len(cases)
    assert sorted(gen.FACT_KEYS) == sorted(FACT_KEYS)
    assert sorted(gen.EXPECTED_KEYS) == sorted(EXPECTED_KEYS)
    for case in cases:
        assert sorted(case["facts"]) == sorted(FACT_KEYS), case["name"]
        assert sorted(case["expected"]) == sorted(EXPECTED_KEYS), case["name"]
