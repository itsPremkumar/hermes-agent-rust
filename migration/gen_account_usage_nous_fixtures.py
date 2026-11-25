"""Record deterministic Nous account-usage decisions from pinned Python.

F4 port of the CPU-bound, no-I/O slice of ``agent/account_usage_nous.py``. The REAL Python
helpers are imported and *executed* over injected literal facts. Every external read (the
portal fetch/daemon thread, the auth-state lookup, the response-header clock, the dev-credits
fixture, the portal top-up URL, ``format_renews``, the log) is replaced with a deterministic
fake. No real clock, filesystem, env, network, LLM or secret is read.

Pinned real helpers (of the 19 top-level ``def`` of ``account_usage_nous.py``):

Pure helpers executed verbatim and recorded:

* ``_fmt_usd`` (:34-35), ``_is_finite_num`` (:38-40), ``_bp_window`` (:52-62),
  ``_window_top_tier_line`` (:65-73), ``_header_gauge_percent`` (:215-218),
  ``_nous_snapshot`` (:43-49), ``_usage_window_rows`` (:81-110),
  ``build_nous_credits_snapshot`` (:113-174), ``apply_header_gauge`` (:221-255),
  ``_snapshot_from_credits_state`` (:342-379), ``nous_credits_usage_fields`` (:302-313),
  ``nous_usage_lines`` (:320-328), the off-route branch of ``nous_usage_view`` (:331-339)
  and ``build_credits_view`` (:394-423).

Side-effect-only defs — deliberately NOT ported, recorded here for the audit trail:
``_nous_logged_in`` (auth read), ``_fetch_portal_account`` (daemon thread + network),
``nous_credits_lines`` / ``nous_credits_view`` / ``_nous_account_view`` (fetch/render
orchestrators), and the on-route model read of ``nous_usage_view``. Their pure route/heading
decisions are executed above via injected lines; ``format_renews`` and
``nous_portal_topup_url`` are injected strings.

The local timezone used by ``_window_top_tier_line``'s ``astimezone()`` is pinned to UTC by a
``datetime`` subclass whose ``astimezone`` always selects UTC, so the stamp is host-independent.

The Rust replay is ``rust/hermes_core/tests/account_usage_nous_parity.rs``. Run with the pinned
test python:  <test python> migration/gen_account_usage_nous_fixtures.py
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

import agent.account_usage as au  # noqa: E402
import agent.account_usage_nous as aun  # noqa: E402
import agent.billing_usage as bu  # noqa: E402
from agent import usage_gauges as ug  # noqa: E402
from hermes_cli import nous_account  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "account_usage_nous.json"

NOW_MS = 1_700_000_000_000  # 2023-11-14T22:13:20Z, exactly representable as f64 after /1000


class _UtcDatetime(datetime):
    """Host-independent stand-in for the module's ``datetime``: ``astimezone()`` -> UTC."""

    def astimezone(self, tz=None):  # noqa: ANN001, ANN201 - mirrors datetime.astimezone
        return super().astimezone(timezone.utc)


def _utc_stamp(dt, _fmt):  # noqa: ANN001, ANN201 - mirrors safe_strftime's signature
    """Host-independent UTC stamp for `account_usage._format_reset`."""
    return dt.astimezone(timezone.utc).strftime("%Y-%m-%d %H:%M UTC")


def _obj(value):
    """Wire dict -> SimpleNamespace (recursively), so late-imported object helpers run verbatim."""
    if isinstance(value, dict):
        return SimpleNamespace(**{key: _obj(item) for key, item in value.items()})
    return value


def _epoch(dt) -> float | None:
    return None if dt is None else float(dt.timestamp())


def _project_window(window) -> dict:
    return {
        "label": window.label,
        "used_percent": window.used_percent,
        "reset_at": _epoch(window.reset_at),
        "detail": window.detail,
        "scope": window.scope,
    }


def _project_snapshot(snapshot) -> dict | None:
    if snapshot is None:
        return None
    return {
        "provider": snapshot.provider,
        "source": snapshot.source,
        "title": snapshot.title,
        "plan": snapshot.plan,
        "windows": [_project_window(window) for window in snapshot.windows],
        "details": list(snapshot.details),
        "usage_window": snapshot.usage_window,
        "available": snapshot.available,
    }


def _project_rows(windows, lines) -> dict:
    return {"windows": [_project_window(window) for window in windows], "lines": list(lines)}


def _project_credits_view(view) -> dict:
    return {
        "logged_in": view.logged_in,
        "balance_lines": list(view.balance_lines),
        "identity_line": view.identity_line,
        "topup_url": view.topup_url,
        "depleted": view.depleted,
    }


def _gauge_object(record: dict) -> ug.WindowGauge:
    return ug.WindowGauge(
        record["id"],
        record["scope"],
        record.get("label") or record["id"],
        record["used_bp"],
        record.get("resets_at_ms"),
    )


def _expected(inp: dict) -> dict:
    account_data = inp["account"]
    account = _obj(account_data)
    state_data = inp["credits_state"]

    def _fetch(timeout, *, stored_token_only=False):  # noqa: ARG001 - seam signature
        if not inp["view_fetch_ok"]:
            raise RuntimeError("portal unreachable (injected)")
        return account

    with (
        patch.object(au, "_utc_now", side_effect=lambda: _UtcDatetime.fromtimestamp(1_700_000_000.0, tz=timezone.utc)),
        patch.object(aun, "datetime", _UtcDatetime),
        patch.object(au, "safe_strftime", side_effect=_utc_stamp),
        patch.object(time, "time", side_effect=lambda: inp["now_ms"] / 1000),
        patch.object(
            nous_account,
            "nous_portal_topup_url",
            side_effect=lambda account: inp["topup_url"],
        ),
        patch.object(
            aun,
            "nous_credits_view",
            side_effect=lambda **kwargs: (list(inp["lines"]), inp["is_window"]),
        ),
        patch.object(
            aun,
            "_nous_account_view",
            side_effect=lambda **kwargs: (list(inp["lines"]), inp["is_window"], None),
        ),
        patch.object(aun, "_nous_logged_in", side_effect=lambda: inp["view_logged_in"]),
        patch.object(aun, "_fetch_portal_account", side_effect=_fetch),
        patch.object(bu, "_dev_fixture_usage_model", side_effect=lambda: None),
        patch.object(bu, "usage_model_from_account", side_effect=lambda account: {"sentinel": True}),
    ):
        # A. Scalar helpers.
        fmt_usd = [aun._fmt_usd(value) for value in inp["fmt_usd_values"]]
        finite_nums = [aun._is_finite_num(value) for value in inp["finite_values"]]
        header_percents = [aun._header_gauge_percent(bp) for bp in inp["header_gauge_bps"]]

        # B. `_bp_window` (:52-62).
        bp_windows = [
            _project_snapshot_window(aun._bp_window(label, bp, reset))
            for label, bp, reset in inp["bp_window_values"]
        ]

        # C. `_window_top_tier_line` (:65-73). The reset instant uses the pinned UTC class.
        top_tier_lines = []
        for reset_ms, keep in inp["top_tier_values"]:
            reset_at = (
                _UtcDatetime.fromtimestamp(reset_ms / 1000, tz=timezone.utc)
                if reset_ms is not None
                else None
            )
            top_tier_lines.append(aun._window_top_tier_line(reset_at, keep))

        # D. `_usage_window_rows` (:81-110) for the portal account and the dev-fixture state.
        if account is not None and account.usage_window is not None:
            account_rows = _project_rows(
                *aun._usage_window_rows(
                    account.usage_window.gauges,
                    paused_reason=account.usage_window.paused_reason,
                    keep_going_on_credits=account.usage_window.keep_going_on_credits,
                    cta=inp["cta"],
                )
            )
        else:
            account_rows = _project_rows([], [])
        if state_data is not None and state_data.get("is_usage_window"):
            state_rows = _project_rows(
                *aun._usage_window_rows(
                    state_data["gauges"],
                    paused_reason=state_data.get("paused_reason"),
                    keep_going_on_credits=state_data.get("keep_going_on_credits"),
                )
            )
        else:
            state_rows = _project_rows([], [])

        # E. Snapshot builders.
        account_snapshot = (
            aun.build_nous_credits_snapshot(account, cta=inp["cta"])
            if account is not None
            else None
        )
        state_obj = _obj(state_data)
        if state_obj is not None:
            # Python carries already-decoded WindowGauge objects; decode the wire form with the
            # real parser (same objects for valid gauges) before the header overlay runs.
            state_obj.gauges = ug.parse_gauges(state_data.get("gauges")) or ()
            if state_data.get("top_tier_gauge") is not None:
                state_obj.top_tier_gauge = _gauge_object(state_data["top_tier_gauge"])
        state_snapshot = aun._snapshot_from_credits_state(state_obj)
        overlay_snapshot = aun.apply_header_gauge(account_snapshot, state_obj)
        header_overlay = {
            "changed": overlay_snapshot is not account_snapshot,
            "snapshot": _project_snapshot(overlay_snapshot),
        }

        # F. `_nous_snapshot` empty decision probe.
        probe = aun._nous_snapshot(
            [au.AccountUsageWindow(label=f"p{index}") for index in range(inp["probe_window_count"])],
            [f"d{index}" for index in range(inp["probe_detail_count"])],
            list(inp["probe_tail"]),
            source="portal-account",
        )

        # G. Route/heading decisions (the read itself is injected via patched view helpers).
        credits_usage_fields = aun.nous_credits_usage_fields(nous_route=inp["nous_route"])
        usage_lines = aun.nous_usage_lines(
            nous_route=inp["nous_route"], markdown=inp["markdown"]
        )
        view_lines, _model = aun.nous_usage_view(nous_route=False)

        # H. `/topup` balance view.
        credits_view = _project_credits_view(aun.build_credits_view(markdown=inp["markdown"]))

    return {
        "fmt_usd": fmt_usd,
        "finite_nums": finite_nums,
        "bp_windows": bp_windows,
        "header_gauge_percents": header_percents,
        "top_tier_lines": top_tier_lines,
        "account_usage_rows": account_rows,
        "state_usage_rows": state_rows,
        "account_snapshot": _project_snapshot(account_snapshot),
        "state_snapshot": _project_snapshot(state_snapshot),
        "header_overlay": header_overlay,
        "snapshot_probe": _project_snapshot(probe),
        "credits_usage_fields": credits_usage_fields,
        "nous_usage_lines": usage_lines,
        "nous_usage_view_lines": list(view_lines),
        "credits_view": credits_view,
    }


def _project_snapshot_window(window) -> dict | None:
    return None if window is None else _project_window(window)


# ---- deterministic case builders ------------------------------------------


def _g(gid, scope, label, used_bp, resets_at_ms=None):
    return {
        "id": gid,
        "scope": scope,
        "label": label,
        "used_bp": used_bp,
        "resets_at_ms": resets_at_ms,
    }


def _sub(**overrides):
    value = {
        "plan": None,
        "monthly_credits": None,
        "credits_remaining": None,
        "rollover_credits": None,
        "current_period_end": None,
        "renew_line": None,
    }
    value.update(overrides)
    return value


def _access(**overrides):
    value = {
        "subscription_credits_remaining": None,
        "purchased_credits_remaining": None,
        "total_usable_credits": None,
    }
    value.update(overrides)
    return value


def _uw(gauges, **overrides):
    value = {"gauges": gauges, "paused_reason": None, "keep_going_on_credits": None}
    value.update(overrides)
    return value


def _account(**overrides):
    value = {
        "logged_in": True,
        "paid_service_access": None,
        "paid_service_access_info": None,
        "subscription": None,
        "usage_window": None,
        "email": None,
        "org_name": None,
    }
    value.update(overrides)
    return value


def _cs(**overrides):
    value = {
        "from_header": True,
        "is_usage_window": True,
        "gauges": [],
        "top_tier_gauge": None,
        "keep_going_on_credits": None,
        "used_fraction": None,
        "subscription_usd": None,
        "subscription_limit_usd": None,
        "purchased_usd": None,
        "remaining_usd": None,
        "paid_access": None,
        "paused_reason": None,
    }
    value.update(overrides)
    return value


_FUTURE = NOW_MS + 3_600_000
_LATER = NOW_MS + 86_400_000


def case(name, **overrides):
    inp = {
        "now_ms": NOW_MS,
        "cta": True,
        "markdown": False,
        "nous_route": True,
        "topup_url": "https://portal.example.com/topup?plan=pro",
        "fmt_usd_values": [0, 12.5, 1234.567, -3.2],
        "finite_values": [0, 1, -2.5, True, False, None, "3", [], {}],
        "bp_window_values": [
            ["Today", 5_000, _FUTURE],
            ["This week", True, NOW_MS],
            ["Monthly", 12_000, None],
            ["Unknown", "50", NOW_MS],
        ],
        "header_gauge_bps": [0, 5_000, 10_000, 12_000, -100, True, "x", None],
        "top_tier_values": [
            [_LATER, True],
            [_LATER, False],
            [None, None],
            [NOW_MS - 86_400_000, None],
        ],
        "account": None,
        "credits_state": None,
        "probe_window_count": 0,
        "probe_detail_count": 0,
        "probe_tail": [],
        "lines": [],
        "is_window": False,
        "view_logged_in": True,
        "view_fetch_ok": True,
    }
    inp.update(overrides)
    # Derived injected fact: the exact `Renews: ...` line the real builder produces for the
    # subscription's `current_period_end` (`format_renews` belongs to billing_usage.rs and is
    # injected here, not reimplemented by the Rust port).
    subscription = (inp.get("account") or {}).get("subscription")
    if subscription is not None:
        period_end = subscription.get("current_period_end")
        subscription["renew_line"] = (
            f"Renews: {bu.format_renews(period_end) or period_end}" if period_end else None
        )
    return {"name": name, "input": inp}


_FULL_GAUGES = [
    _g("day", ug.SCOPE_ALL, "Daily", 3_000, _FUTURE),
    _g("top_tier", ug.SCOPE_TOP_TIER, "Large models", 10_000, _LATER),
]

_UNKNOWN_GAUGES = [
    _g("promo", "custom", "Promo", 5_000, _FUTURE),
    _g("day", ug.SCOPE_TOP_TIER, "Daily", 9_000, _FUTURE),
]

_HEADER_AHEAD = _cs(
    gauges=[_g("day", ug.SCOPE_ALL, "Daily", 8_000, _LATER)],
    top_tier_gauge=None,
)

_HEADER_STALE = _cs(
    gauges=[_g("day", ug.SCOPE_ALL, "Daily", 9_000, NOW_MS - 1_000)],
    top_tier_gauge=None,
)

_HEADER_TOP_TIER = _cs(
    gauges=[
        _g("day", ug.SCOPE_ALL, "Daily", 8_000, _LATER),
        _g("top_tier", ug.SCOPE_TOP_TIER, "Large models", 10_000, _LATER),
    ],
    top_tier_gauge=_g("top_tier", ug.SCOPE_TOP_TIER, "Large models", 10_000, _LATER),
    keep_going_on_credits=False,
)

_WAGGED_ACCOUNT = _account(
    usage_window=_uw(_FULL_GAUGES),
    subscription=_sub(plan="Nous Pro"),
)

_TOP_TIER_PUSH_ACCOUNT = _account(
    usage_window=_uw(
        [
            _g("day", ug.SCOPE_ALL, "Daily", 3_000, _FUTURE),
            _g("top_tier", ug.SCOPE_TOP_TIER, "Large models", 9_000, _LATER),
        ]
    ),
    subscription=_sub(plan="Nous Pro"),
)

_CASES = [
    # 1-3. Pure scalar/window helpers (all empty orchestrators).
    case("empty_defaults"),
    case(
        "money_and_predicates",
        fmt_usd_values=[1_234_567.891, 999.999, 0.0, -12.0],
        finite_values=[1e308, 0.0, True, None, {}],
        header_gauge_bps=[1, 9_999, 10_001, -1, False],
    ),
    case(
        "bp_and_top_tier_variety",
        top_tier_values=[[_LATER, True], [_LATER, False], [None, True], [None, False], [NOW_MS, None]],
    ),
    # 4-7. `_usage_window_rows` (all-scope gate, top-tier full, payment pause, keep-going copy).
    case("usage_rows_full_and_top_tier", account=_account(usage_window=_uw(_FULL_GAUGES))),
    case("usage_rows_no_all_scope", account=_account(usage_window=_uw(_UNKNOWN_GAUGES))),
    case(
        "usage_rows_paused_payment",
        account=_account(usage_window=_uw(_FULL_GAUGES, paused_reason="payment_past_due")),
    ),
    case(
        "usage_rows_paused_other_keep_off_no_cta",
        cta=False,
        account=_account(usage_window=_uw(_FULL_GAUGES, paused_reason="unknown", keep_going_on_credits=False)),
    ),
    # 8-12. Portal snapshot builders.
    case(
        "account_subscription_gauge",
        account=_account(
            subscription=_sub(
                plan="Nous Pro",
                monthly_credits=50.0,
                credits_remaining=12.5,
                rollover_credits=5.0,
                current_period_end="2023-11-15",
                renew_line="Renews: Nov 15, 2023",
            ),
            paid_service_access_info=_access(
                subscription_credits_remaining=12.5,
                purchased_credits_remaining=7.25,
                total_usable_credits=19.75,
            ),
        ),
    ),
    case(
        "account_remaining_exceeds_cap",
        account=_account(
            subscription=_sub(
                monthly_credits=10.0,
                credits_remaining=25.0,
                rollover_credits=-1.0,
            ),
            paid_service_access_info=_access(purchased_credits_remaining=3.0),
        ),
    ),
    case("account_depleted", account=_account(paid_service_access=False)),
    case(
        "account_usage_window_full",
        account=_account(
            usage_window=_uw(
                _FULL_GAUGES,
                paused_reason=None,
                keep_going_on_credits=True,
            ),
            paid_service_access_info=_access(purchased_credits_remaining=9.5),
            subscription=_sub(plan="Nous Max", current_period_end="2023-12-01", renew_line="Renews: Dec 1, 2023"),
        ),
    ),
    case("account_not_logged_in", account=_account(logged_in=False)),
    # 13-15. Dev-fixture snapshot builder.
    case("state_snapshot_window", credits_state=_cs(gauges=_FULL_GAUGES, purchased_usd="9.50")),
    case(
        "state_snapshot_classic",
        credits_state=_cs(
            is_usage_window=False,
            used_fraction=0.4237,
            subscription_usd="12.50",
            subscription_limit_usd="50.00",
            purchased_usd="5.00",
            remaining_usd="17.50",
        ),
    ),
    case(
        "state_snapshot_depleted",
        credits_state=_cs(
            is_usage_window=False,
            used_fraction=1.5,
            paid_access=False,
            remaining_usd="0.00",
        ),
    ),
    # 16-19. `apply_header_gauge` (ahead / stale / not-from-header / top-tier line).
    case("header_overlay_ahead", account=_WAGGED_ACCOUNT, credits_state=_HEADER_AHEAD),
    case("header_overlay_stale", account=_WAGGED_ACCOUNT, credits_state=_HEADER_STALE),
    case(
        "header_overlay_not_from_header",
        account=_WAGGED_ACCOUNT,
        credits_state=_cs(gauges=_FULL_GAUGES, from_header=False),
    ),
    case(
        "header_overlay_top_tier_line",
        account=_TOP_TIER_PUSH_ACCOUNT,
        credits_state=_HEADER_TOP_TIER,
    ),
    # 20-22. Route/heading decisions.
    case(
        "views_on_route_window",
        lines=["Large models (monthly)  [|||||     ]  50% used", "Extra line"],
        is_window=True,
        nous_route=True,
        probe_window_count=1,
        probe_detail_count=2,
        probe_tail=["tail line"],
    ),
    case(
        "views_off_route_markdown",
        lines=["Subscription credits: $12.50"],
        is_window=False,
        nous_route=False,
        markdown=True,
    ),
    case("views_off_route_empty", lines=[], nous_route=False, is_window=False),
    # 23-25. `/topup` balance view.
    case(
        "credits_view_basic",
        account=_account(
            email="user@example.com",
            org_name="Acme",
            subscription=_sub(monthly_credits=50.0, credits_remaining=12.5),
            paid_service_access_info=_access(subscription_credits_remaining=12.5),
        ),
    ),
    case("credits_view_not_logged_in", view_logged_in=False),
    case("credits_view_fetch_failed", view_fetch_ok=False),
]


def main() -> None:
    assert 15 <= len(_CASES) <= 25, len(_CASES)
    cases = [
        {
            "name": source["name"],
            "input": source["input"],
            "expected": _expected(source["input"]),
        }
        for source in _CASES
    ]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
