"""Python-side freshness guard for the native SIGNAL decision-core fixtures.

Re-runs every recorded scenario through the pinned stdlib mirror on each
invocation and checks the committed fixture still matches, including the ``ast``
source pins that keep the mirror honest. The Rust replay lives in
``rust/hermes_backend/tests/gateway_signal_parity.rs``.

No gateway module is imported: the generator reads the real sources with
``ast``/text pins and mirrors their decisions with the standard library only.
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))

import gen_gateway_signal_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_signal.json"
BUNDLES = {
    "envelope", "authz", "media", "dedupe", "reply", "command", "outbound", "scope",
}
_PHONE_RE = re.compile(r"\+[0-9]{7,15}")


def test_gateway_signal_fixture_matches_pinned_source() -> None:
    # The pins must still hold before any comparison is meaningful.
    gen.assert_source_pins()

    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert all(case["kind"] == "signal" for case in cases)

    fresh = gen.build_cases()
    assert len(fresh) == len(cases) == 98
    assert len({case["name"] for case in fresh}) == len(cases)

    by_name = {case["name"]: case for case in fresh}
    for recorded in cases:
        name = recorded["name"]
        assert name in by_name, f"{name} disappeared from the generator"
        assert by_name[name] == recorded, (
            f"{name} no longer matches the pinned Python source; re-run "
            f"gen_gateway_signal_fixtures.py and commit the refreshed fixture"
        )


def test_gateway_signal_decision_vocabulary_is_stable() -> None:
    """Every case replays all eight decision bundles, never a subset."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert set(case["facts"]) == BUNDLES, case["name"]
        assert set(case["expected"]) == BUNDLES, case["name"]
        for bundle, decision in case["expected"].items():
            assert "verdict" in decision, (case["name"], bundle)


def test_gateway_signal_verdicts_never_emit_secrets_or_phones() -> None:
    """Only opaque enum values/counts leave the core; no raw identifier does."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        expected_text = json.dumps(case["expected"], ensure_ascii=False)
        assert not _PHONE_RE.search(expected_text), case["name"]
        assert "SIGNAL_" not in expected_text, case["name"]
        assert "http://" not in expected_text and "https://" not in expected_text, case["name"]


def test_gateway_signal_mirror_helpers_fail_closed() -> None:
    assert gen.is_e164("+12025550123")
    assert not gen.is_e164("+12")
    assert gen.is_service_id("PNI:abc")
    assert gen.identity_kind("") == "none"
    assert gen.normalize_profile_name("  Default ") == "default"
    assert gen.normalize_profile_name("   ") is None
    assert gen.token_lock_verdict({
        "requesting_profile": "alice", "lock_holder_profile": "default",
        "holder_pid_alive": True, "holder_start_time_matches": True,
        "is_reconnect": False,
    }) == "lock_held_by_other_profile"
    assert gen.parse_command("/tmp/file", True) is None
    assert gen.parse_command("@image:/tmp/p.png\n/stop now", True) == ("stop", True)


if __name__ == "__main__":
    # Invoke directly so the guard runs even when pytest is unavailable.
    for _test in (
        test_gateway_signal_fixture_matches_pinned_source,
        test_gateway_signal_decision_vocabulary_is_stable,
        test_gateway_signal_verdicts_never_emit_secrets_or_phones,
        test_gateway_signal_mirror_helpers_fail_closed,
    ):
        _test()
        print(f"PASS {_test.__name__}")
