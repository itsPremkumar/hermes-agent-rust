"""Record deterministic handoff **pure-policy** outcomes from the pinned Python.

F8 handoff port. The three named ``agent/*handoff*.py`` modules do not exist; the real
sources are:

* ``gateway/handoff_target.py`` — ``resolve_handoff_home`` / ``_relay_fronts`` /
  ``HandoffTargetError``: where a ``/handoff`` lands, and the reason it cannot.
* ``gateway/session_handoff.py`` — ``request`` / ``state`` / ``fail`` / ``_destination`` /
  ``HandoffRefusal`` / ``_REFUSALS`` / ``_UNSETTLED``: eligibility order, refusal copy and
  the wire payloads.
* ``hermes_cli/guest_handoff.py`` — ``_classify`` / ``_due`` / ``_REFUSALS`` /
  ``_FAILURE_COPY``: the claim-result routing verdict and due check.

The genuinely pure helpers are imported from those modules and called directly below
(``_classify``, ``_due``, ``_REFUSALS``, ``_UNSETTLED``, ``_FAILURE_COPY``). The target
precedence and the request/state/fail payload shapes are *embedded* in impure functions
that read the gateway config / authority store, so the mirrors here take every fact as an
injected argument; they follow the source lines verbatim and cite them inline.

No clock, env var, socket, filesystem user state or network call is made by this module.

Run with the pinned test python:
    <test python> migration/gen_handoff_policy_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "handoff_policy.json"

# Real pure helpers / constants from the pinned Python production modules.
from gateway.session_handoff import (  # noqa: E402
    _REFUSALS as TARGET_REFUSALS,
    _UNSETTLED,
)
from hermes_cli.guest_handoff import (  # noqa: E402
    _ACTIVE as CLAIM_ACTIVE,
    _FAILURE_COPY,
    _REFUSALS as CLAIM_REFUSALS,
    _classify as real_classify,
    _due as real_due,
)

# `gateway/handoff_target.py::HandoffTargetError.reason` values, in precedence order.
_TARGET_REASONS = ("unknown_platform", "platform_not_enabled", "no_home_channel")

# `gateway/session_handoff.py::request` — the "already in flight" refusal (distinct from
# the live-task `_UNSETTLED['session_busy']` copy).
_IN_FLIGHT_MESSAGE = "a handoff of this session is already in flight; wait for it to settle"

# `hermes_cli/guest_handoff.py` — claim result codes (local names used by the mirror).
_CLAIMED, _GONE, _RETRY, _FAIL = "claimed", "gone", "retry", "fail"


def _facts(**overrides) -> dict:
    """A complete injected-fact bundle; cases override only what they exercise."""
    base = {
        # gateway/handoff_target.py::resolve_handoff_home inputs
        "platform_raw": "telegram",
        "platform_known": True,
        "native_enabled": True,
        "relay_fronts": False,
        "has_home": True,
        "home_chat_id": "chat-1",
        "home_name": "Ops",
        # gateway/session_handoff.py inputs
        "session_id": "session-1",
        "session_busy": False,
        "handoff_in_flight": False,
        "state": "pending",
        "platform_state": "telegram",
        "error": "",
        "fail_succeeded": True,
        "current_state": "pending",
        "payload_kind": "request",
        # hermes_cli/guest_handoff.py inputs
        "claim_status": 200,
        "claim_body_status": "claimed",
        "claim_error": "",
        "claim_state_active": True,
        "next_attempt_at_s": 0,
        "now_s": 0,
    }
    base.update(overrides)
    return base


def _normalize_platform(raw: str) -> str:
    """`gateway/session_handoff.py::request` — ``platform_name.strip().lower()``."""
    return raw.strip().lower()


def _decide(f: dict) -> str:
    """Eligibility precedence, mirroring the source order exactly.

    1. ``request``: blank platform -> ``invalid_params`` / 'platform required'.
    2. ``request``: a live task -> ``session_busy`` (before the target is resolved).
    3. ``resolve_handoff_home``: unknown platform -> not enabled -> no home channel.
    4. ``request``: a queued handoff already in flight -> ``session_busy`` / field handoff.
    """
    if not _normalize_platform(f["platform_raw"]):
        return "invalid_platform"
    if f["session_busy"]:
        return "session_busy"
    if not f["platform_known"]:
        return "unknown_platform"
    if not f["native_enabled"] and not f["relay_fronts"]:
        return "platform_not_enabled"
    if not f["has_home"] or not f["home_chat_id"]:
        return "no_home_channel"
    if f["handoff_in_flight"]:
        return "in_flight"
    return "eligible"


def _target_message(verdict: str, platform: str) -> str:
    """`gateway/session_handoff.py::_destination` — ``_REFUSALS[reason].format(platform=...)``."""
    if verdict in _TARGET_REASONS:
        return TARGET_REFUSALS[verdict].format(platform=platform)
    return ""


def _select_target(f: dict) -> dict:
    verdict = _decide(f)
    platform = _normalize_platform(f["platform_raw"])
    return {
        "verdict": verdict,
        "target": None
        if verdict != "eligible"
        else {"platform": platform, "home_name": f["home_name"], "chat_id": f["home_chat_id"]},
        "message": _target_message(verdict, platform),
    }


def _eligible(f: dict) -> dict:
    """`session_handoff.py::request` / `_destination` refusal wire shape."""
    verdict = _decide(f)
    platform = _normalize_platform(f["platform_raw"])
    if verdict == "eligible":
        return {"eligible": True, "verdict": verdict, "reason_code": "", "field": "", "message": ""}
    if verdict == "invalid_platform":
        return {"eligible": False, "verdict": verdict, "reason_code": "invalid_params",
                "field": "platform", "message": "platform required"}
    if verdict == "session_busy":
        return {"eligible": False, "verdict": verdict, "reason_code": "session_busy",
                "field": "", "message": _UNSETTLED["session_busy"]}
    if verdict == "in_flight":
        return {"eligible": False, "verdict": verdict, "reason_code": "session_busy",
                "field": "handoff", "message": _IN_FLIGHT_MESSAGE}
    return {"eligible": False, "verdict": verdict, "reason_code": "invalid_params",
            "field": "platform", "message": _target_message(verdict, platform)}


def _normalize_fail_reason(reason: str) -> str:
    """`session_handoff.py::fail` — ``(reason.strip() if isinstance(reason, str) else '')[:500]
    or 'handoff failed'``. Slicing is by code point in Python."""
    return reason.strip()[:500] or "handoff failed"


def _payload(f: dict) -> dict | None:
    """Pure return shapes of ``session_handoff.py::request / state / fail`` plus the
    ``HandoffRefusal`` wire data. Only injected strings/bools are used."""
    kind = f["payload_kind"]
    if kind == "request":
        return {"queued": True, "session_key": f["session_id"],
                "platform": _normalize_platform(f["platform_raw"]), "home_name": f["home_name"]}
    if kind == "state":
        # `state()` reads record fields but writes them under the wire keys
        # ('state', 'platform', 'error').
        return {"state": f["state"], "platform": f["platform_state"], "error": f["error"]}
    if kind == "fail":
        return {"failed": bool(f["fail_succeeded"]),
                "state": "failed" if f["fail_succeeded"] else f["current_state"]}
    if kind == "refusal":
        verdict = _eligible(f)
        return {"reason": verdict["reason_code"], "field": verdict["field"], "message": verdict["message"]}
    return None


def _claim(f: dict) -> dict:
    """`guest_handoff.py::_classify` called directly on the injected response facts, plus
    the `_FAILURE_COPY` line `result_lines` would show for a final refusal."""
    outcome = real_classify(f["claim_status"], {"status": f["claim_body_status"], "error": f["claim_error"]})
    failure_copy = _FAILURE_COPY.get(str(f["claim_error"] or ""), "") if outcome == _FAIL else ""
    return {"outcome": outcome, "failure_copy": failure_copy}


def _claim_due(f: dict) -> bool:
    """`guest_handoff.py::_due` called directly with the injected due/now facts."""
    state = "pending" if f["claim_state_active"] else "idle"
    return real_due({"state": state, "next_attempt_at": f["next_attempt_at_s"]}, f["now_s"])


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(kind: str, name: str, facts: dict, expected) -> None:
        cases.append({"kind": kind, "name": name, "input": facts, "expected": expected})

    # ── target selection (5) ──────────────────────────────────────────────────
    add("target", "target_eligible_native", _facts(), _select_target(_facts()))
    relay = _facts(platform_raw=" Relay ", native_enabled=False, relay_fronts=True)
    add("target", "target_eligible_relay_fronted", relay, _select_target(relay))
    unknown = _facts(platform_known=False, platform_raw="telegram")
    add("target", "target_unknown_platform", unknown, _select_target(unknown))
    disabled = _facts(native_enabled=False, relay_fronts=False)
    add("target", "target_platform_not_enabled", disabled, _select_target(disabled))
    nohome = _facts(has_home=False)
    add("target", "target_no_home_channel", nohome, _select_target(nohome))

    # ── eligibility / refusals (4) ────────────────────────────────────────────
    blank = _facts(platform_raw="   ")
    add("eligibility", "elig_invalid_platform_empty", blank, _eligible(blank))
    # Live task precedes target resolution: an unknown platform is never reported.
    busy = _facts(session_busy=True, platform_known=False)
    add("eligibility", "elig_session_busy_precedes_target", busy, _eligible(busy))
    inflight = _facts(handoff_in_flight=True)
    add("eligibility", "elig_in_flight_after_target", inflight, _eligible(inflight))
    empty_chat = _facts(home_chat_id="")
    add("eligibility", "elig_no_home_empty_chat_id", empty_chat, _eligible(empty_chat))

    # ── payloads (5) ──────────────────────────────────────────────────────────
    req = _facts(platform_raw="  Discord ", session_id="s-42", home_name="Support")
    add("payload", "payload_request", req, _payload(req))
    state = _facts(payload_kind="state", state="running", platform_state="slack", error="boom")
    add("payload", "payload_state", state, _payload(state))
    ok = _facts(payload_kind="fail", fail_succeeded=True)
    add("payload", "payload_fail_written", ok, _payload(ok))
    miss = _facts(payload_kind="fail", fail_succeeded=False, current_state="running")
    add("payload", "payload_fail_not_written", miss, _payload(miss))
    refusal = _facts(payload_kind="refusal", platform_known=False, platform_raw="carrier_pigeon")
    add("payload", "payload_refusal_unknown_platform", refusal, _payload(refusal))

    # ── fail reason normalization (3) ─────────────────────────────────────────
    add("fail_reason", "fail_reason_trimmed", _facts(error="  need login  "),
        _normalize_fail_reason(_facts(error="  need login  ")["error"]))
    long_error = "x" * 480 + "y" * 40
    add("fail_reason", "fail_reason_long_capped", _facts(error=long_error),
        _normalize_fail_reason(long_error))
    add("fail_reason", "fail_reason_empty_default", _facts(error="   "),
        _normalize_fail_reason("   "))

    # ── claim routing verdicts (5) ────────────────────────────────────────────
    claimed = _facts(claim_status=200, claim_body_status="claimed")
    add("claim", "claim_http200_status_claimed", claimed, _claim(claimed))
    other = _facts(claim_status=200, claim_body_status="ok")
    add("claim", "claim_http200_status_other_retry", other, _claim(other))
    gone = _facts(claim_status=400, claim_error="unknown_token")
    add("claim", "claim_gone_unknown_token", gone, _claim(gone))
    locked = _facts(claim_status=403, claim_error="account_locked")
    add("claim", "claim_fail_account_locked_copy", locked, _claim(locked))
    unlisted = _facts(claim_status=503, claim_error="try_later")
    add("claim", "claim_unlisted_error_retry", unlisted, _claim(unlisted))

    # ── claim due check (2) ───────────────────────────────────────────────────
    due = _facts(claim_state_active=True, next_attempt_at_s=10, now_s=10)
    add("claim_due", "claim_due_true_at_boundary", due, _claim_due(due))
    not_due = _facts(claim_state_active=True, next_attempt_at_s=11, now_s=10)
    add("claim_due", "claim_due_false_before_boundary", not_due, _claim_due(not_due))

    return cases


def _build() -> dict:
    return {
        "schema": {
            "target_reasons": list(_TARGET_REASONS),
            "claim_refusals": dict(CLAIM_REFUSALS),
            "claim_failure_copy": dict(_FAILURE_COPY),
            "claim_active_states": sorted(CLAIM_ACTIVE),
            "note": "All facts injected; no clock/env/config/network reads. Pure mirrors of the pinned Python.",
        },
        "cases": _cases(),
    }


def main() -> None:
    OUT.write_text(json.dumps(_build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(_cases())} cases)")


if __name__ == "__main__":
    main()
