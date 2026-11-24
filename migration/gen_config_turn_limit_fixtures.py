"""Record deterministic F1 config-turn-limit PURE-helper cases from pinned Python.

Source of truth (every call below is side-effect-free with all facts injected):

* ``hermes_cli/config.py::resolve_turn_limit`` — the real validation / clamping
  core: ``None``/bool/unsupported types → ``default``; the
  ``_UNLIMITED_SPELLINGS`` table → ``TURN_LIMIT_UNLIMITED``; ints, floats and
  numeric strings truncate toward zero; ``n <= 0`` → the unlimited sentinel.
  ``hermes_cli/config_turn_limit.py`` itself holds only the label helper, which
  is why the decision core is taken from its real home in ``config.py``.
* ``hermes_cli/config_turn_limit.py::turn_limit_label`` — the on-screen label
  of a resolved cap (used by the CLI status bar and TUI ``Max Turns`` row).
* The composed verdict applies the real hosted-room clamp from
  ``gateway/hosted_room_execution_policy.py::execution_policy_mapping``:
  ``min(resolve_turn_limit(agent.get("max_turns")), ceiling)``. The ceiling is
  injected as a fact; no gateway module is imported.

No filesystem, environment, clock, network, logger or user state is read by
the recorded decisions. No real secrets appear in the fixture.
"""

from __future__ import annotations

import json
from pathlib import Path

from hermes_cli import config as cfg
from hermes_cli import config_turn_limit as ctl

OUT = Path(__file__).resolve().parent / "fixtures" / "config_turn_limit.json"

UNLIMITED = cfg.TURN_LIMIT_UNLIMITED
POLICY_CEILING = (1 << 53) - 1  # gateway/hosted_room_execution_policy.MAX_POLICY_ITERATIONS


def case(kind: str, **facts) -> dict:
    return {"kind": kind, **facts}


def verdict_of(raw, default, ceiling) -> dict:
    """Compose the recorded helpers; each field comes from a real pinned-Python call."""
    resolved = cfg.resolve_turn_limit(raw, default=default)
    return {
        "resolved": resolved,
        "label": ctl.turn_limit_label(resolved),
        "clamped": min(resolved, ceiling) if ceiling is not None else resolved,
        "unlimited": resolved == cfg.TURN_LIMIT_UNLIMITED,
    }


def main() -> None:
    cases: list[dict] = []

    # ── hermes_cli/config.py::resolve_turn_limit ──────────────────────────────────────────────
    # (raw, default) — covers ints, float truncation, numeric strings, spaced
    # strings, the unlimited spellings, absent/invalid inputs and bool/list/dict.
    for raw, default in (
        (90, UNLIMITED),
        (3.7, UNLIMITED),
        ("120", UNLIMITED),
        ("3.7", UNLIMITED),
        (" 42 ", UNLIMITED),
        (-5, UNLIMITED),
        (0, UNLIMITED),
        ("none", UNLIMITED),
        ("UNLIMITED", UNLIMITED),
        ("∞", UNLIMITED),
        (None, UNLIMITED),
        (None, 25),
        ("", UNLIMITED),
        ("garbage", UNLIMITED),
        (True, UNLIMITED),
        ([90], UNLIMITED),
        ({"max_turns": 90}, UNLIMITED),
    ):
        cases.append(case(
            "resolve_turn_limit",
            raw=raw,
            default=default,
            expected=cfg.resolve_turn_limit(raw, default=default),
        ))

    # ── hermes_cli/config_turn_limit.py::turn_limit_label ─────────────────────────────────────
    for limit in (90, 1, UNLIMITED):
        cases.append(case(
            "turn_limit_label",
            limit=limit,
            expected=ctl.turn_limit_label(limit),
        ))

    # ── composed verdict, including the hosted-room ceiling clamp ─────────────────────────────
    for raw, default, ceiling in (
        (90, UNLIMITED, 10),                    # finite cap clamped down to policy ceiling
        ("none", UNLIMITED, 250),               # unlimited label survives a finite ceiling
        (-3, 500, None),                        # non-positive raw floors to sentinel, no ceiling
        ({"oops": True}, 25, POLICY_CEILING),   # unsupported type → injected default
    ):
        cases.append(case(
            "turn_limit_verdict",
            raw=raw,
            default=default,
            ceiling=ceiling,
            expected=verdict_of(raw, default, ceiling),
        ))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
