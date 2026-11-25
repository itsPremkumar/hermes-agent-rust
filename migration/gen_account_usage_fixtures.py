"""Record deterministic account-usage aggregation / window decisions from pinned Python.

F4 port of the CPU-bound, no-I/O slice of ``agent/account_usage.py``. The REAL Python
helpers are imported and *executed* over injected literal facts. Every external read
(the wall clock, the local timezone, the httpx client, the Codex/Antropic credential
resolvers, the JWT decoders, the pool cooldown clear, the plugin hook) is replaced with
a deterministic fake. No real clock, filesystem, env, network, LLM or secret is read.

Pinned real helpers (of the 30 top-level ``def`` of ``account_usage.py``):

Pure helpers executed verbatim and recorded:

* ``_title_case_slug`` (:68-70), ``_is_num`` (:182-183), ``_plural`` (:311-312),
  ``_codex_backend_urls`` (:186-192), ``_codex_banked_resets`` (:248-250),
  ``_codex_window_labels`` (:294-308), ``_usage_windows`` (:267-286),
  ``_parse_dt`` (:73-85), ``_codex_reset_guard`` (:399-416),
  ``_codex_reset_outcome`` (:419-444), ``_unavailable`` (:395-396),
  ``_codex_headers`` (:253-257), ``_format_reset`` (:88-100), ``_reset_phrase`` (:103-112),
  ``render_account_usage_lines`` (:115-137), ``_render_usage_window_lines`` (:150-179).
  The two frozen dataclass predicates ``AccountUsageSnapshot.available`` (:59-61) and
  ``CodexResetRedeemResult.redeemed`` (:385-387) are recorded too.

Partial ports — decision cores over injected payload facts (the network wrapper is NOT
called; its pure body is executed verbatim with the HTTP result injected):

* ``_fetch_codex_account_usage_impl`` detail block (:353-361) with ``_codex_banked_resets``
  / ``_plural`` / ``_is_num``.
* ``_fetch_anthropic_account_usage`` window + detail block (:518-528) with injected
  ``_is_oauth_token`` result and token presence.
* ``_fetch_openrouter_account_usage`` balance / window / detail block (:548-565).
* ``_codex_snapshot_identity`` (:366-373) with the JWT principal decoder injected.

Side-effect-only defs — deliberately NOT ported, recorded here for the audit trail:
``_utc_now`` and ``_snapshot`` (clock), ``account_limit_lines`` (network dispatch),
``_resolve_codex_usage_credentials`` (tokens/pool/refresh/network),
``_get_json`` (httpx), ``_fetch_codex_account_usage`` /
``_fetch_codex_account_usage_read_only`` (network wrappers),
``redeem_codex_reset_credit`` (network + uuid + credential rotation),
``_call_plugin_usage_hook`` (thread/deadline), ``fetch_account_usage`` (orchestrator).

The Rust replay is ``rust/hermes_core/tests/account_usage_parity.rs``. Run with the pinned
test python:  <test python> migration/gen_account_usage_fixtures.py
"""

from __future__ import annotations

import json
import sys
import time
from datetime import datetime, timezone
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent import account_usage as au  # noqa: E402
from hermes_cli import model_picker_usage as mpu  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "account_usage.json"

NOW = 1_700_000_000.0  # injected wall clock (2023-11-14 22:13:20 UTC)

_CODEX_MAPPING = (("primary_window", "Session"), ("secondary_window", "Weekly"))
_ANTHROPIC_MAPPING = (
    ("five_hour", "Current session"),
    ("seven_day", "Current week"),
    ("seven_day_opus", "Opus week"),
    ("seven_day_sonnet", "Sonnet week"),
)
_ANTHROPIC_MODEL_SCOPED = {"seven_day_opus", "seven_day_sonnet"}


# ---- deterministic fakes ---------------------------------------------------


def _utc_stamp(dt: datetime, _fmt: str) -> str:
    """A timezone-independent replacement for ``safe_strftime(dt, "%Y-%m-%d %H:%M %Z")``.

    The real helper renders the instant in the machine's local zone; that would make the
    fixture host-dependent. The recorded stamp is always UTC, which the Rust port replays
    from the injected literal.
    """
    return dt.astimezone(timezone.utc).strftime("%Y-%m-%d %H:%M UTC")


def _epoch(dt) -> float | None:
    return None if dt is None else float(dt.timestamp())


def _win(label, used_percent, reset_at_epoch, scope, detail=None, stamp=""):
    return {
        "label": label,
        "used_percent": used_percent,
        "reset_at": reset_at_epoch,
        "scope": scope,
        "detail": detail,
        "stamp": stamp,
    }


def _codex_reset_result(result) -> dict | None:
    if result is None:
        return None
    return {
        "status": result.status,
        "message": result.message,
        "available_count": result.available_count,
        "windows_reset": result.windows_reset,
    }


# ---- real-helper executions ------------------------------------------------


def _expected(inp: dict) -> dict:
    fixed_now = datetime.fromtimestamp(float(inp["now"]), tz=timezone.utc)
    principal = tuple(inp["codex_principal"]) if inp["codex_principal"] else None

    with (
        patch.object(au, "_utc_now", side_effect=lambda: fixed_now),
        patch.object(au, "safe_strftime", side_effect=_utc_stamp),
        patch.object(time, "time", side_effect=lambda: float(inp["now"])),
        patch.object(
            __import__("agent.credential_pool", fromlist=["_codex_principal_identity"]),
            "_codex_principal_identity",
            side_effect=lambda token: principal,
        ),
        patch.object(
            __import__("agent.codex_headers", fromlist=["codex_account_headers"]),
            "codex_account_headers",
            side_effect=lambda token: dict(inp["account_headers"]),
        ),
        patch.object(
            __import__("hermes_cli.auth", fromlist=["clear_codex_pool_quota_cooldowns"]),
            "clear_codex_pool_quota_cooldowns",
            side_effect=lambda: None,
        ),
    ):
        # 1. `_title_case_slug` (:68-70).
        title_slug = au._title_case_slug(inp["title_slug"])

        # 2. `_parse_dt` (:73-85) — raw -> epoch seconds (None = unparseable).
        parsed = [_epoch(au._parse_dt(v)) for v in inp["parse_values"]]

        # 3. `_is_num` (:182-183) — note Python bool is an int subclass.
        is_nums = [au._is_num(v) for v in inp["is_num_values"]]

        # 4. `_plural` (:311-312).
        plurals = [au._plural(1), au._plural(inp["plural_n"])]

        # 5. `_codex_backend_urls` (:186-192).
        codex_urls = list(au._codex_backend_urls(inp["codex_base_url"]))

        # 6. `_codex_banked_resets` (:248-250).
        banked = au._codex_banked_resets(inp["codex_payload"])

        # 7. `_codex_window_labels` (:294-308).
        labels = [list(pair) for pair in au._codex_window_labels(inp["rate_limit"])]

        # 8. `_usage_windows` (:267-286).
        mapping = tuple((k, label) for k, label in inp["window_mapping"])
        raw_windows = au._usage_windows(
            inp["window_source"],
            mapping,
            inp["window_used_key"],
            inp["window_reset_key"],
            fraction=inp["window_fraction"],
            model_scoped=frozenset(inp["window_model_scoped"]),
        )
        usage_windows = [
            _win(w.label, w.used_percent, _epoch(w.reset_at), w.scope)
            for w in raw_windows
        ]

        # 9. `_format_reset` (:88-100) and `_reset_phrase` (:103-112).
        format_resets, reset_phrases = [], []
        for raw in inp["reset_values"]:
            dt = au._parse_dt(raw)
            format_resets.append(au._format_reset(dt))
            reset_phrases.append(au._reset_phrase(dt))

        # 10. `_codex_headers` (:253-257) — JWT decoder injected.
        header_map = [
            [k, v] for k, v in au._codex_headers(inp["token"], inp["account_id"]).items()
        ]

        # 11. `_codex_snapshot_identity` (:366-373) — principal decoder injected.
        snapshot_identity = au._codex_snapshot_identity(inp["token"])

        # 12. Codex details (the pure body of `_fetch_codex_account_usage_impl`, :353-361).
        codex_details: list[str] = []
        if banked > 0:
            codex_details.append(
                f"You have {banked} reset{au._plural(banked)} banked - use /usage reset to activate"
            )
        credits = inp["codex_payload"].get("credits") or {}
        balance = credits.get("balance")
        if credits.get("has_credits") and au._is_num(balance):
            codex_details.append(f"Credits balance: ${float(balance):.2f}")
        elif credits.get("has_credits") and credits.get("unlimited"):
            codex_details.append("Credits balance: unlimited")

        # 13. Anthropic windows + details (pure body of `_fetch_anthropic_account_usage`,
        #     :518-528). The token/OAuth decision is injected; no credential resolver runs.
        if not inp["anthropic_has_token"]:
            anthropic_windows, anthropic_details = [], []
            anthropic_unavailable = None
            anthropic_no_token = True
        elif not inp["anthropic_is_oauth"]:
            anthropic_windows, anthropic_details = [], []
            anthropic_unavailable = (
                "Anthropic account limits are only available for OAuth-backed Claude accounts."
            )
            anthropic_no_token = False
        else:
            anthropic_no_token = False
            anthropic_unavailable = None
            anthropic_windows = [
                _win(w.label, w.used_percent, _epoch(w.reset_at), w.scope)
                for w in au._usage_windows(
                    inp["anthropic_payload"],
                    _ANTHROPIC_MAPPING,
                    "utilization",
                    "resets_at",
                    fraction=True,
                    model_scoped=_ANTHROPIC_MODEL_SCOPED,
                )
            ]
            anthropic_details = []
            extra = inp["anthropic_payload"].get("extra_usage") or {}
            used_credits, monthly_limit = extra.get("used_credits"), extra.get("monthly_limit")
            if extra.get("is_enabled") and au._is_num(used_credits) and au._is_num(monthly_limit):
                anthropic_details.append(
                    f"Extra usage: {used_credits:.2f} / {monthly_limit:.2f} "
                    f"{extra.get('currency') or 'USD'}"
                )

        # 14. OpenRouter balance / windows / details (pure body of
        #     `_fetch_openrouter_account_usage`, :548-565).
        credits_data = inp["openrouter_credits"] or {}
        cd = credits_data.get("total_credits") or 0.0
        cu = credits_data.get("total_usage") or 0.0
        balance_or = float(cd) - float(cu)
        openrouter_details = [f"Credits balance: ${max(0.0, balance_or):.2f}"]
        openrouter_windows: list[dict] = []
        key_data = inp["openrouter_key_data"] or {}
        limit, limit_remaining, usage = (
            key_data.get("limit"),
            key_data.get("limit_remaining"),
            key_data.get("usage"),
        )
        limit_reset = str(key_data.get("limit_reset") or "").strip()
        if (
            au._is_num(limit)
            and float(limit) > 0
            and au._is_num(limit_remaining)
            and 0 <= float(limit_remaining) <= float(limit)
        ):
            lv, rv = float(limit), float(limit_remaining)
            detail_parts = [f"${rv:.2f} of ${lv:.2f} remaining"]
            if limit_reset:
                detail_parts.append(f"resets {limit_reset}")
            openrouter_windows.append(
                _win(
                    "API key quota",
                    ((lv - rv) / lv) * 100,
                    None,
                    "account",
                    detail=" • ".join(detail_parts),
                )
            )
        if au._is_num(usage):
            usage_parts = [f"API key usage: ${float(usage):.2f} total"]
            for key, label in (
                ("usage_daily", "today"),
                ("usage_weekly", "this week"),
                ("usage_monthly", "this month"),
            ):
                value = key_data.get(key)
                if au._is_num(value) and float(value) > 0:
                    usage_parts.append(f"${float(value):.2f} {label}")
            openrouter_details.append(" • ".join(usage_parts))

        # 15. `_codex_reset_guard` (:399-416).
        reset_guard = _codex_reset_result(
            au._codex_reset_guard(
                inp["reset_payload"], inp["reset_available"], inp["reset_force"]
            )
        )

        # 16. `_codex_reset_outcome` (:419-444).
        reset_outcome = _codex_reset_result(
            au._codex_reset_outcome(inp["outcome_body"], inp["outcome_available"])
        )

        # 17. `_unavailable` (:395-396).
        unavailable = _codex_reset_result(au._unavailable(inp["unavailable_message"]))

        # 18. `CodexResetRedeemResult.redeemed` (:385-387) from the reset outcome status.
        outcome_redeemed = reset_outcome["status"] == "reset"

        # 19. Rendering over an injected snapshot (clock/tz/time patched above).
        snap_in = inp["snapshot"]
        render_windows = []
        for w in snap_in["windows"]:
            dt = au._parse_dt(w.get("reset"))
            render_windows.append(
                au.AccountUsageWindow(
                    label=w["label"],
                    used_percent=w.get("used_percent"),
                    reset_at=dt,
                    detail=w.get("detail"),
                    scope=w.get("scope", "account"),
                )
            )
        snapshot = au.AccountUsageSnapshot(
            provider=snap_in["provider"],
            source=snap_in["source"],
            fetched_at=fixed_now,
            title=snap_in["title"],
            plan=snap_in.get("plan"),
            windows=tuple(render_windows),
            details=tuple(snap_in["details"]),
            unavailable_reason=snap_in.get("unavailable_reason"),
            identity=snap_in.get("identity"),
            usage_window=snap_in["usage_window"],
        )
        account_lines = au.render_account_usage_lines(snapshot, markdown=inp["markdown"])
        usage_window_lines = au._render_usage_window_lines(snapshot)
        snapshot_available = snapshot.available

    return {
        "title_slug": title_slug,
        "parsed_dts": parsed,
        "is_nums": is_nums,
        "plurals": plurals,
        "codex_urls": codex_urls,
        "banked_resets": banked,
        "window_labels": labels,
        "usage_windows": usage_windows,
        "format_resets": format_resets,
        "reset_phrases": reset_phrases,
        "header_map": header_map,
        "snapshot_identity": snapshot_identity,
        "codex_details": codex_details,
        "anthropic_windows": anthropic_windows,
        "anthropic_details": anthropic_details,
        "anthropic_unavailable": anthropic_unavailable,
        "anthropic_no_token": anthropic_no_token,
        "openrouter_windows": openrouter_windows,
        "openrouter_details": openrouter_details,
        "reset_guard": reset_guard,
        "reset_outcome": reset_outcome,
        "unavailable": unavailable,
        "outcome_redeemed": outcome_redeemed,
        "account_lines": account_lines,
        "usage_window_lines": usage_window_lines,
        "snapshot_available": snapshot_available,
    }


# ---- deterministic cases ---------------------------------------------------


def _snap(**overrides):
    snap = {
        "provider": "openai-codex",
        "source": "usage_api",
        "title": "Account limits",
        "plan": None,
        "windows": [],
        "details": [],
        "unavailable_reason": None,
        "identity": None,
        "usage_window": False,
    }
    snap.update(overrides)
    return snap


def _win_in(label, used=None, reset=None, detail=None, scope="account"):
    return {"label": label, "used_percent": used, "reset": reset, "detail": detail, "scope": scope}


def case(name, **overrides):
    inp = {
        "now": NOW,
        "title_slug": "per_unit_two",
        "parse_values": [
            None,
            "",
            "2023-11-14T22:00:00Z",
            "2023-11-14T22:00:00+00:00",
            "2023-11-14 22:00:00",
            1700000000,
            True,
            "garbage",
        ],
        "is_num_values": [True, False, 1, 1.5, "1", None],
        "plural_n": 2,
        "codex_base_url": "",
        "codex_payload": {},
        "rate_limit": {},
        "window_source": {},
        "window_mapping": [["primary_window", "Session"], ["secondary_window", "Weekly"]],
        "window_used_key": "used_percent",
        "window_reset_key": "reset_at",
        "window_fraction": False,
        "window_model_scoped": [],
        "reset_values": [None, 1700000000.0, 1699999000.0, 1699900000.0, 1699000000.0, 1700000900.0],
        "token": "",
        "account_id": None,
        "account_headers": {},
        "codex_principal": None,
        "anthropic_has_token": True,
        "anthropic_is_oauth": True,
        "anthropic_payload": {},
        "openrouter_credits": {},
        "openrouter_key_data": {},
        "reset_payload": {},
        "reset_available": 0,
        "reset_force": False,
        "outcome_body": {},
        "outcome_available": 3,
        "unavailable_message": "No Codex credentials available.",
        "markdown": False,
        "snapshot": _snap(),
    }
    inp.update(overrides)
    # Derived injected fact: Python's repr of the consume body, used verbatim by
    # `_codex_reset_outcome` on the unexpected-code branch.
    inp["body_repr"] = repr(inp["outcome_body"])
    return {"name": name, "input": inp}


CASES = [
    # 1-3. Pure string / predicate helpers.
    case("slug_plain"),
    case("slug_separators", title_slug="  opus-weekly_plan  "),
    case("is_num_and_plural", is_num_values=[0, -1, 3.25, False, [], {}], plural_n=7),
    # 4-6. `_codex_backend_urls`.
    case("urls_default"),
    case("urls_backend", codex_base_url="https://chatgpt.com/backend-api/codex/"),
    case("urls_custom", codex_base_url=" https://api.example.com/v1/// "),
    # 7-8. `_codex_banked_resets` + codex detail block.
    case("banked_none"),
    case(
        "banked_with_details",
        codex_payload={
            "rate_limit_reset_credits": {"available_count": 3},
            "credits": {"has_credits": True, "balance": 12.5},
        },
        reset_available=3,
    ),
    # 9. `_codex_window_labels` (duration windows).
    case("labels_duration", rate_limit={"primary_window": {"limit_window_seconds": 18000}, "secondary_window": {"limit_window_seconds": 604800}}),
    # 10-11. `_usage_windows` (the window aggregation core).
    case(
        "usage_windows_fraction_and_scope",
        window_source={
            "five_hour": {"utilization": 0.42, "resets_at": "2023-11-14T23:00:00Z"},
            "seven_day_opus": {"utilization": 0.8, "resets_at": 1700000000},
        },
        window_mapping=[["five_hour", "Current session"], ["seven_day_opus", "Opus week"]],
        window_used_key="utilization",
        window_reset_key="resets_at",
        window_fraction=True,
        window_model_scoped=["seven_day_opus"],
    ),
    case(
        "usage_windows_account_scope",
        window_source={
            "primary_window": {"used_percent": 42.0, "reset_at": "2023-11-15T00:00:00Z"},
            "secondary_window": {"used_percent": 0.0},
            "ignored": {"used_percent": 99.0},
        },
        window_mapping=[["primary_window", "Session"], ["secondary_window", "Weekly"], ["ignored", "Ignored"]],
    ),
    # 12. `_format_reset` / `_reset_phrase` boundaries (unknown / now / minutes / hours / days / future).
    case("reset_format_boundaries"),
    # 13-14. `_codex_headers` (JWT decoder injected) + `_codex_snapshot_identity`.
    case("headers_plain"),
    case(
        "headers_with_account",
        token="jwt-literal",
        account_id=" acct-override ",
        account_headers=[["ChatGPT-Account-ID", "jwt-acct"], ["x-openai-internal-codex-residency", "eu"]],
        codex_principal=["acct-1", "user-2"],
    ),
    # 15-17. Anthropic decision core (OAuth gating + window + extra usage).
    case("anthropic_no_token", anthropic_has_token=False),
    case("anthropic_not_oauth", anthropic_is_oauth=False),
    case(
        "anthropic_windows_and_extra",
        anthropic_payload={
            "five_hour": {"utilization": 0.5, "resets_at": "2023-11-15T03:00:00Z"},
            "seven_day_opus": {"utilization": 0.99, "resets_at": 1700100000},
            "extra_usage": {"is_enabled": True, "used_credits": 4.25, "monthly_limit": 10.0, "currency": "EUR"},
        },
    ),
    # 18. OpenRouter decision core.
    case(
        "openrouter_balance_and_quota",
        openrouter_credits={"total_credits": 100.0, "total_usage": 23.5},
        openrouter_key_data={
            "limit": 50.0,
            "limit_remaining": 12.5,
            "limit_reset": "2023-12-01",
            "usage": 37.5,
            "usage_daily": 1.25,
            "usage_monthly": 9.0,
        },
    ),
    # 19-20. `_codex_reset_guard` / `_codex_reset_outcome`.
    case("reset_guard_no_credits", reset_available=0),
    case(
        "reset_guard_not_exhausted",
        reset_available=2,
        reset_payload={
            "rate_limit": {"primary_window": {"used_percent": 40.0}, "secondary_window": {"used_percent": 55.0}}
        },
    ),
    case("reset_outcome_reset", outcome_body={"code": "reset", "windows_reset": 2}, outcome_available=3),
    case("reset_outcome_unexpected", outcome_body={"code": "weird", "extra": 1}, outcome_available=1),
    # 23-25. Rendering: standard lines, unavailable snapshot, stacked usage-window lines.
    case(
        "render_standard",
        markdown=True,
        snapshot=_snap(
            plan="pro",
            windows=[
                _win_in("Session", used=72.4, reset="2023-11-14T23:00:00Z"),
                _win_in("Weekly", used=None, detail="resets weekly"),
            ],
            details=["Extra line"],
        ),
    ),
    case(
        "render_unavailable",
        snapshot=_snap(unavailable_reason="quota unavailable", windows=[_win_in("Session", used=None)]),
    ),
    case(
        "render_usage_window",
        snapshot=_snap(
            plan="Codex Plus",
            usage_window=True,
            windows=[
                _win_in("Session", used=25.0, reset="2023-11-14T23:00:00Z"),
                _win_in("Weekly", used=99.0, detail="resets soon"),
            ],
        ),
    ),
]


def main() -> None:
    assert 15 <= len(CASES) <= 25, len(CASES)
    # The brief asks for 15-25 cases; keep the recorded set inside that band.
    cases = []
    for source in CASES:
        cases.append(
            {
                "name": source["name"],
                "input": source["input"],
                "expected": _expected(source["input"]),
            }
        )
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
