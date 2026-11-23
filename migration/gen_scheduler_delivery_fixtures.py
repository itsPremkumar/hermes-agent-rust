"""Record deterministic cron delivery / failure-copy decisions from pinned Python.

The Rust port (`rust/hermes_backend/src/scheduler_delivery.rs`) is a pure decision layer over
injected facts. Every expected value here is produced by a REAL pinned Python helper, with only
its I/O leaves patched to injected facts:

* ``cron.scheduler_delivery._resolve_delivery_target`` — home-channel/plugin/room/send-directory
  probes patched; origin, room, bot-chat, routing-token and lane logic is the real function.
* ``cron.scheduler_delivery._confirm_adapter_delivery`` / ``_unresolved_delivery_outcome`` /
  ``_delivery_lane_value`` / ``_normalize_deliver_value`` / ``parse_bot_chat_deliver_token`` /
  ``_target_matches_origin`` / ``_target_mirror_eligible`` / ``_inchannel_seed_allowed`` /
  ``_should_wrap_cron_response`` / ``_cron_delivery_notify_enabled`` — all called directly.
* ``cron.scheduler_failure_copy`` notice builders and ``_TRANSIENT_REASONS`` — the
  ``failure_cause_gloss`` / ``relogin_command_hint`` / ``cron_output_dir_display`` leaves are
  patched to injected facts; reason→action tables and copy are the real functions.

No clock, thread, sleep, real filesystem, network or send is touched. Room tokens
(``scheduler_delivery_room.py``) live outside the two files in scope and are patched out — the
fixtures use only the delivery vocabulary defined here.

Run with the pinned test python:
  <test python> migration/gen_scheduler_delivery_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from cron import scheduler_delivery as _delivery  # noqa: E402
from cron import scheduler_failure_copy as _failure_copy  # noqa: E402
from agent import turn_failure_copy as _turn_copy  # noqa: E402
from hermes_cli.profiles import normalize_profile_name  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "scheduler_delivery.json"

_DEFAULT_OUTPUT_DIR = "/home/.hermes/cron/output/j1/"


def _facts(
    *,
    deliver: str | None = None,
    deliver_parts: list[str] | None = None,
    for_failure: bool = False,
    failure_deliver: str | None = None,
    origin: dict[str, Any] | None = None,
    home_targets: list[dict[str, Any]] | None = None,
    known_platforms: list[str] | None = None,
    bot_profiles: list[str] | None = None,
    explicit_chat: str | None = None,
    explicit_thread: str | None = None,
    explicit_error: str | None = None,
    slack_home_chat: str | None = None,
    slack_home_thread: str | None = None,
    send_result: dict[str, Any] | None = None,
    send_attempted: bool = False,
    notify_false: bool = False,
    mirror_enabled: bool = False,
    attach_to_session: bool | None = None,
    is_dm: bool = False,
    reply_user_id: str | None = None,
    job_wrap_response: bool | None = None,
    config_wrap_response: bool = True,
    failure_kind: str = "generic",
    failure_reason: str = "unknown",
    provider_cause: str | None = None,
    backup_provider_phrase: str = "",
    relogin_hint: str = "",
    job_name: str = "nightly",
    job_id: str = "j1",
    cleaned_error: str = "boom",
    reason_text: str = "bad key",
    output_dir: str = _DEFAULT_OUTPUT_DIR,
) -> dict[str, Any]:
    return {
        "deliver": deliver,
        "deliver_parts": deliver_parts,
        "for_failure": for_failure,
        "failure_deliver": failure_deliver,
        "origin": origin,
        "home_targets": home_targets if home_targets is not None else [],
        "known_platforms": known_platforms
        if known_platforms is not None
        else ["telegram", "slack", "webhook"],
        "bot_profiles": bot_profiles if bot_profiles is not None else [],
        "explicit_chat": explicit_chat,
        "explicit_thread": explicit_thread,
        "explicit_error": explicit_error,
        "slack_home_chat": slack_home_chat,
        "slack_home_thread": slack_home_thread,
        "send_result": send_result,
        "send_attempted": send_attempted,
        "notify_false": notify_false,
        "mirror_enabled": mirror_enabled,
        "attach_to_session": attach_to_session,
        "is_dm": is_dm,
        "reply_user_id": reply_user_id,
        "job_wrap_response": job_wrap_response,
        "config_wrap_response": config_wrap_response,
        "failure_kind": failure_kind,
        "failure_reason": failure_reason,
        "provider_cause": provider_cause,
        "backup_provider_phrase": backup_provider_phrase,
        "relogin_hint": relogin_hint,
        "job_name": job_name,
        "job_id": job_id,
        "cleaned_error": cleaned_error,
        "reason_text": reason_text,
        "output_dir": output_dir,
    }


def _job(facts: dict[str, Any]) -> dict[str, Any]:
    job: dict[str, Any] = {"id": facts["job_id"], "name": facts["job_name"]}
    if facts["deliver_parts"] is not None:
        job["deliver"] = list(facts["deliver_parts"])
    elif facts["deliver"] is not None:
        job["deliver"] = facts["deliver"]
    if facts["failure_deliver"] is not None:
        job["failure_deliver"] = facts["failure_deliver"]
    if facts["origin"] is not None:
        job["origin"] = dict(facts["origin"])
    if facts["attach_to_session"] is not None:
        job["attach_to_session"] = facts["attach_to_session"]
    if facts["job_wrap_response"] is not None:
        job["wrap_response"] = facts["job_wrap_response"]
    return job


def _home_chat(facts: dict[str, Any], platform: str) -> str:
    for target in facts["home_targets"]:
        if target["platform"].lower() == platform.lower():
            return str(target["chat_id"])
    return ""


def _home_thread(facts: dict[str, Any], platform: str) -> str | None:
    for target in facts["home_targets"]:
        if target["platform"].lower() == platform.lower():
            return target["thread_id"]
    return None


def _bot_chat_target(job: dict[str, Any], profile_arg: str) -> dict[str, Any] | None:
    """Real ``normalize_profile_name`` + injected local-profile inventory."""
    if not profile_arg:
        return {"platform": "bot-chat", "chat_id": "", "thread_id": None}
    canon = normalize_profile_name(profile_arg)
    if canon not in _CURRENT_FACTS["bot_profiles"]:
        return None
    return {"platform": "bot-chat", "chat_id": canon, "thread_id": None}


_CURRENT_FACTS: dict[str, Any] = {}


def _target_of(facts: dict[str, Any], job: dict[str, Any]) -> dict[str, Any] | None:
    """Call the REAL ``_resolve_delivery_target`` with every I/O leaf injected."""
    global _CURRENT_FACTS
    _CURRENT_FACTS = facts

    def iter_homes():
        return iter([t["platform"] for t in facts["home_targets"]])

    with (
        patch.object(_delivery, "parse_room_deliver_token", lambda value: None),
        patch.object(_delivery, "_resolve_bot_chat_target", _bot_chat_target),
        patch.object(_delivery, "_iter_home_target_platforms", iter_homes),
        patch.object(_delivery, "_get_home_target_chat_id", lambda p: _home_chat(facts, p)),
        patch.object(_delivery, "_get_home_target_thread_id", lambda p: _home_thread(facts, p)),
        patch.object(
            _delivery,
            "_is_known_delivery_platform",
            lambda p: p.lower() in {name.lower() for name in facts["known_platforms"]},
        ),
        patch("gateway.outbound.send.prepare_send_message_platforms", lambda: None),
        patch(
            "gateway.outbound.send.resolve_send_target",
            lambda p, rest, pass_unresolved_references=False: (
                facts["explicit_chat"], facts["explicit_thread"], facts["explicit_error"]
            ),
        ),
    ):
        target = _delivery._resolve_delivery_target(job)
    return target


def _plain_target(target: dict[str, Any] | None) -> dict[str, Any] | None:
    if target is None:
        return None
    return {
        "platform": str(target["platform"]),
        "chat_id": str(target["chat_id"]),
        "thread_id": target.get("thread_id"),
        "resolved_from": str(target.get("_resolved_from") or ""),
    }


def _target_case(
    name: str,
    facts: dict[str, Any],
    *,
    mirror_target: dict[str, Any] | None = None,
    mirror_origin_match: bool | None = None,
) -> dict[str, Any]:
    job = _job(facts)
    target = _target_of(facts, job)
    lane = _delivery._normalize_deliver_value(
        _delivery._delivery_lane_value(job, for_failure=facts["for_failure"])
    )
    resolved_origin = _delivery._resolve_origin(job)
    origin_match = mirror_origin_match
    if origin_match is None:
        origin_match = resolved_origin is not None and _delivery._target_matches_origin(
            resolved_origin,
            str((mirror_target or target or {}).get("platform", "")),
            str((mirror_target or target or {}).get("chat_id", "")),
            (mirror_target or target or {}).get("thread_id"),
        )
    mirror = _delivery._target_mirror_eligible(
        job, mirror_target or target or {}, global_mirror=facts["mirror_enabled"],
        origin_match=origin_match,
    )
    return {
        "kind": "target",
        "name": name,
        "facts": facts,
        "expected": {
            "deliver_lane": lane,
            "target": _plain_target(target),
            "unresolved": _delivery._unresolved_delivery_outcome(
                job, for_failure=facts["for_failure"]
            ),
            "bot_token": _delivery.parse_bot_chat_deliver_token(lane.split(",")[0]),
            "mirror_enabled": _delivery._cron_mirror_delivery_enabled(
                job, {"cron": {"mirror_delivery": facts["mirror_enabled"]}}
            ),
            "mirror_eligible": mirror,
        },
    }


def _verdict_case(name: str, facts: dict[str, Any]) -> dict[str, Any]:
    job = _job(facts)
    send_result = facts["send_result"]
    unverified: list[bool] = []
    confirmed = _delivery._confirm_adapter_delivery(
        send_result, job_id=facts["job_id"], unverified=unverified
    )
    if not facts["send_attempted"]:
        # No send happened: `_unresolved_delivery_outcome` decides whether a missing target is
        # a real error (`origin`/`local` are not) — modelled from that real helper's return.
        verdict = (
            "unresolved"
            if _delivery._unresolved_delivery_outcome(job, for_failure=facts["for_failure"])
            is not None
            else "no_target"
        )
    elif not confirmed:
        verdict = "rejected"
    elif unverified:
        verdict = "unverified"
    else:
        verdict = "confirmed"
    return {
        "kind": "verdict",
        "name": name,
        "facts": facts,
        "expected": {
            "verdict": verdict,
            "confirmed": confirmed,
            "notify": _delivery._cron_delivery_notify_enabled(
                {"cron": {"delivery": {"notify": False if facts["notify_false"] else True}}}
            ),
            "has_target": _target_of(facts, job) is not None,
        },
    }


def _copy_case(name: str, facts: dict[str, Any]) -> dict[str, Any]:
    kind = facts["failure_kind"]
    reason = facts["failure_reason"]
    with (
        patch.object(_failure_copy, "_provider_failure_cause", lambda r: facts["provider_cause"]),
        patch.object(_turn_copy, "relogin_command_hint", lambda p: facts["relogin_hint"]),
        patch.object(
            _failure_copy, "cron_output_dir_display", lambda job_id: facts["output_dir"]
        ),
    ):
        if kind == "provider":
            text = _failure_copy.provider_failure_notice(
                facts["job_name"], facts["job_id"], reason,
                backup_provider_phrase=facts["backup_provider_phrase"],
                provider=reason,
            )
        elif kind == "generic":
            text = _failure_copy.generic_failure_notice(
                facts["job_name"], facts["job_id"], facts["cleaned_error"]
            )
        elif kind == "script_timeout":
            text = _failure_copy.script_timeout_notice(facts["job_name"], facts["job_id"])
        elif kind == "inactivity":
            text = _failure_copy.inactivity_notice(facts["job_name"], facts["job_id"])
        elif kind == "blocked_config":
            text = _failure_copy.blocked_config_notice(facts["job_name"], facts["reason_text"])
        else:
            raise AssertionError(f"unknown failure kind {kind}")
        cause_shape = _failure_copy._provider_failure_cause(reason) is not None
    return {
        "kind": "copy",
        "name": name,
        "facts": facts,
        "expected": {
            "text": text,
            "transient": reason in _failure_copy._TRANSIENT_REASONS,
            "provider_cause_shape": cause_shape,
        },
    }


def _gate_case(name: str, facts: dict[str, Any]) -> dict[str, Any]:
    job = _job(facts)
    cfg = {"cron": {"wrap_response": facts["config_wrap_response"]}}
    return {
        "kind": "gate",
        "name": name,
        "facts": facts,
        "expected": {
            "normalize": _delivery._normalize_deliver_value(
                facts["deliver_parts"]
                if facts["deliver_parts"] is not None
                else (facts["deliver"] if facts["deliver"] is not None else None)
            ),
            "wrap": _delivery._should_wrap_cron_response(job, cfg),
            "inchannel_seed": _delivery._inchannel_seed_allowed(
                is_dm=facts["is_dm"], user_id=facts["reply_user_id"]
            ),
            "notify": _delivery._cron_delivery_notify_enabled(
                {"cron": {"delivery": {"notify": False if facts["notify_false"] else True}}}
            ),
        },
    }


def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []
    origin = {"platform": "slack", "chat_id": "C9", "thread_id": "T3"}
    homes = [
        {"platform": "telegram", "chat_id": "123", "thread_id": "9"},
        {"platform": "slack", "chat_id": "C1", "thread_id": "T7"},
    ]

    # --- target selection (8) --------------------------------------------------------------
    cases.append(_target_case(
        "target_local_is_none", _facts(deliver="local"),
    ))
    cases.append(_target_case(
        "target_origin_keeps_thread", _facts(deliver="origin", origin=origin),
    ))
    cases.append(_target_case(
        "target_origin_falls_back_home", _facts(deliver="origin", home_targets=homes),
    ))
    cases.append(_target_case(
        "target_bare_platform_is_home",
        _facts(deliver="telegram", origin=origin, home_targets=homes, mirror_enabled=True),
    ))
    cases.append(_target_case(
        "target_explicit_adopts_origin_thread",
        _facts(
            deliver="telegram:999", origin={"platform": "telegram", "chat_id": "999", "thread_id": "11"},
            explicit_chat="999", explicit_thread=None, explicit_error="",
        ),
    ))
    cases.append(_target_case(
        "target_bot_chat_named_profile", _facts(deliver="bot-chat:Bob", bot_profiles=["bob", "default"]),
    ))
    cases.append(_target_case(
        "target_broadcast_expands_home",
        _facts(deliver="all", home_targets=homes, mirror_enabled=True),
    ))
    # `_resolve_delivery_target` always reads the normal `deliver` lane, even when the job
    # carries a failure override — the failure lane is a separate helper's input.
    cases.append(_target_case(
        "target_normal_lane_ignores_failure_override",
        _facts(
            deliver="local", failure_deliver="slack,telegram", for_failure=True,
            origin=origin, home_targets=homes,
        ),
    ))

    # --- verdicts (6) ----------------------------------------------------------------------
    cases.append(_verdict_case(
        "verdict_confirmed_with_evidence",
        _facts(deliver="telegram", home_targets=homes, send_attempted=True,
               send_result={"success": True, "message_id": "m1"}),
    ))
    cases.append(_verdict_case(
        "verdict_unverified_no_evidence",
        _facts(deliver="telegram", home_targets=homes, send_attempted=True,
               send_result={"success": True}),
    ))
    cases.append(_verdict_case(
        "verdict_rejected_no_result",
        _facts(deliver="telegram", home_targets=homes, send_attempted=True, send_result=None),
    ))
    cases.append(_verdict_case(
        "verdict_rejected_delivered_false",
        _facts(deliver="telegram", home_targets=homes, send_attempted=True,
               send_result={"success": True, "delivered": False, "message_id": "m2"}),
    ))
    cases.append(_verdict_case(
        "verdict_no_target_local",
        _facts(deliver="local", send_result={"success": True, "message_id": "m3"}, notify_false=True),
    ))
    cases.append(_verdict_case(
        "verdict_unresolved_unknown_platform",
        _facts(deliver="bogus", send_result={"success": True, "message_id": "m4"}),
    ))

    # --- failure / retry copy (7) ----------------------------------------------------------
    cases.append(_copy_case(
        "copy_provider_auth",
        _facts(failure_kind="provider", failure_reason="auth",
               provider_cause="the job's key was rejected",
               relogin_hint="hermes auth login --provider openai"),
    ))
    cases.append(_copy_case(
        "copy_provider_transient_rate_limit",
        _facts(failure_kind="provider", failure_reason="rate_limit",
               provider_cause="the job was throttled", backup_provider_phrase="A backup is configured."),
    ))
    cases.append(_copy_case(
        "copy_provider_unknown_no_notice",
        _facts(failure_kind="provider", failure_reason="unknown", provider_cause=None),
    ))
    cases.append(_copy_case(
        "copy_generic", _facts(failure_kind="generic", cleaned_error="connection reset"),
    ))
    cases.append(_copy_case(
        "copy_script_timeout", _facts(failure_kind="script_timeout"),
    ))
    cases.append(_copy_case(
        "copy_inactivity", _facts(failure_kind="inactivity"),
    ))
    cases.append(_copy_case(
        "copy_blocked_config_punctuated",
        _facts(failure_kind="blocked_config", reason_text="provider key missing!"),
    ))

    # --- small pure gates (3) --------------------------------------------------------------
    cases.append(_gate_case(
        "gate_list_normalization_and_wrap",
        _facts(deliver_parts=["telegram", " slack ", ""], job_wrap_response=False,
               config_wrap_response=True),
    ))
    cases.append(_gate_case(
        "gate_inchannel_seed_group_without_user",
        _facts(deliver="local", is_dm=False, reply_user_id=None, notify_false=True),
    ))
    cases.append(_gate_case(
        "gate_defaults_wrap_and_seed_dm",
        _facts(deliver="local", is_dm=True, reply_user_id=None),
    ))

    return cases


def main() -> None:
    cases = build_cases()
    assert len(cases) == 24, len(cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
