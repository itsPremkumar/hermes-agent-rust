"""Freshness guard for the F8 bot-chain / relay routing fixture.

Re-derives every case from the real helpers in ``agent.bot_chain`` via
``gen_bot_chain_fixtures`` and compares it with the committed fixture. The
Rust replay is ``rust/hermes_backend/tests/bot_chain_parity.rs``.

The fact-shape allowlist below is deliberately strict: adding a fact to the
generator requires updating it here, so the Rust ``from_value`` defaults can
never silently drift from the recorded shape.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_bot_chain_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "bot_chain.json"

FACT_KEYS = {
    "settings",
    "now",
    "agent",
    "chains",
    "display_kind",
    "user_message",
    "recipients",
    "body",
    "body_digest",
    "marker",
    "machinery_kinds",
    "old_session_id",
    "new_session_id",
    "release",
    "envelope_hop",
}
SETTINGS_KEYS = {"enabled", "max_hops", "cooldown_seconds", "bot_replies_expect_reply"}
AGENT_KEYS = {"session_id", "bound_session", "turn_origin", "turn_author"}
AUTHOR_KEYS = {"is_bot", "id", "hops"}
CHAIN_KEYS = {"key", "hops", "sent", "asks", "no_reply_from", "updated"}
RELEASE_KEYS = {"recipient", "key", "asks", "prior_sent", "hop"}
OPS = {
    "hops": {"hops"},
    "envelope": {"envelope"},
    "carry_chain": {"moved", "chains"},
    "turn_start": {"decision", "chains", "state"},
    "admit_send": {
        "verdict",
        "refusal",
        "hop",
        "key",
        "prior_sent",
        "refused",
        "notify_only",
        "asks",
        "sent",
        "chains",
    },
    "release": {"ask_popped", "sent_restored", "asks", "sent", "chains"},
}
VERDICTS = {"disabled", "max_hops", "admitted"}
DECISIONS = {"fork", "disabled", "bot_turn", "machinery", "human", "idle"}


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_python_helpers() -> None:
    """Byte-for-byte fresh against the re-derived case tables."""
    assert _committed() == gen.build_fixture()


def test_twenty_five_deterministic_cases_are_recorded() -> None:
    data = _committed()
    cases = data["cases"]
    assert data["schema"] == "hermes-bot-chain-v1"
    assert "no fs" in data["partial"]
    assert data["source"].startswith("agent.bot_chain::")
    assert 15 <= len(cases) <= 25
    assert len(cases) == 25
    assert len({case["id"] for case in cases}) == 25
    assert {case["op"] for case in cases} == set(OPS)


def test_fact_shape_allowlist_is_exact() -> None:
    """Every recorded key is listed; a new fact fails until allowlisted here."""
    for case in _committed()["cases"]:
        facts = case["facts"]
        assert set(facts) == FACT_KEYS, case["id"]
        assert set(facts["settings"]) == SETTINGS_KEYS, case["id"]
        assert set(facts["agent"]) == AGENT_KEYS, case["id"]
        assert set(facts["release"]) == RELEASE_KEYS, case["id"]
        if facts["agent"]["turn_author"] is not None:
            assert set(facts["agent"]["turn_author"]) <= AUTHOR_KEYS, case["id"]
        for chain in facts["chains"]:
            assert set(chain) == CHAIN_KEYS, case["id"]
            for ask in chain["asks"]:
                assert len(ask) == 2, case["id"]
        assert set(case["expected"]) == OPS[case["op"]], case["id"]


def test_expected_vocabulary_is_stable() -> None:
    for case in _committed()["cases"]:
        expected = case["expected"]
        if case["op"] == "admit_send":
            assert expected["verdict"] in VERDICTS, case["id"]
        if case["op"] == "turn_start":
            assert expected["decision"] in DECISIONS, case["id"]
            if expected["state"] is not None:
                assert expected["state"]["key"] == case["facts"]["agent"]["session_id"]


def test_branch_contract_from_real_helpers() -> None:
    by_id = {case["id"]: case for case in _committed()["cases"]}
    # `_hops` rejects bools even though bool subclasses int in Python.
    assert by_id["hops_bool_true_is_not_int"]["expected"]["hops"] == 0
    # Hop 1 is the implicit receiver default, so it is omitted from the envelope.
    assert by_id["envelope_hop_one"]["expected"]["envelope"] == {}
    assert by_id["envelope_hop_three"]["expected"]["envelope"] == {"hops": 3}
    # `setdefault` drops the carried state when the destination key is occupied.
    assert by_id["carry_new_key_occupied_drops_state"]["expected"]["chains"] == [
        {"key": "new", "hops": 1, "sent": 1, "asks": [], "no_reply_from": None, "updated": 100.0}
    ]
    # Machinery wake increments both counters only when sent > hops.
    assert by_id["turn_machinery_wake_increments"]["expected"]["state"]["hops"] == 4
    assert by_id["turn_human_resets_chain"]["expected"]["state"] is None
    # max_hops refuses the whole call with the interpolated cap.
    assert by_id["send_max_hops_refusal"]["expected"]["hop"] == 0
    assert "limit of 2 messages" in by_id["send_max_hops_refusal"]["expected"]["refusal"]
    # A reply to a notify-only message is refused; an admitted reply is notify-only
    # by default but not when `bot_replies_expect_reply` is true.
    assert by_id["send_reply_to_no_reply_refusal"]["expected"]["refused"][0]["reason"].startswith(
        "That bot sent you a reply"
    )
    assert by_id["send_notify_only_reply"]["expected"]["notify_only"] == ["bot:a"]
    assert by_id["send_reply_expected_not_notify_only"]["expected"]["notify_only"] == []
    # `release` pops the ask even without chain state, but only restores `sent`
    # on a definite no-send with `sent == hop`.
    assert by_id["release_no_state"]["expected"]["ask_popped"] is True
    assert by_id["release_no_state"]["expected"]["sent_restored"] is False
    assert by_id["release_forgets_ask_and_restores_sent"]["expected"]["sent"] == 1


def test_no_real_paths_or_secret_values_are_recorded() -> None:
    text = FIXTURE.read_text(encoding="utf-8")
    for leaked in (
        "OPENAI_API_KEY",
        "api_key",
        "C:\\Users",
        "os.environ",
        "getcwd()",
        " HERMES_HOME",
    ):
        assert leaked not in text


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
