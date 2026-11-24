"""Record deterministic F1 config-worker-save PURE-helper cases from pinned Python.

Source of truth (all side-effecting inputs are injected, no fs/env/clock/network reads):

* ``hermes_cli/config_worker_save.py::_schema_default_branch`` — strip branches whose
  value is still the schema default (bypass-worker frozen snapshot).
* ``hermes_cli/config_worker_save.py::_three_way`` — apply the caller's edits relative
  to the base it loaded onto the live file; mappings recurse, list edits add/remove
  items, concurrently deleted/retyped live branches win unless default-only.
* ``hermes_cli/config_worker_save.py::_frozen_for_deletion`` — the ordinary-vs-bypass
  snapshot decision (policy + ``DEFAULT_CONFIG`` injected by patching the local imports).
* ``hermes_cli/config_worker_save.py::rebase_for_save`` — the save-eligibility/payload
  decision: frozen worker → 3-way rebase, otherwise ``merge_existing`` partial merge,
  otherwise the caller's config verbatim. Its impure dependencies
  (``_worker_config_snapshot``, ``load_config``, ``_current_policy``, ``DEFAULT_CONFIG``)
  are patched with injected facts.
* ``hermes_cli/config.py::_merge_partial_save`` — the ordinary partial-save merge the
  non-worker branch composes (``_deep_merge`` included, pure).

No real secrets, credentials or user state appear in any case. The ``frozen`` sentinel
of Python's ``_three_way`` is recorded as its semantic default (``frozen = base``);
explicit frozen mappings are recorded in a separate case kind.
"""

from __future__ import annotations

import copy
import json
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import agent.safe_worker_policy as swp
import hermes_cli.config as hc
import hermes_cli.config_defaults as cdefaults
import hermes_cli.config_worker_save as cws

OUT = Path(__file__).resolve().parent / "fixtures" / "config_worker_save.json"

# Small injected schema — deliberately contains no real config values or secrets.
DEFAULTS: dict = {
    "model": {"default": "base-model", "provider": "auto"},
    "agent": {"max_turns": 10, "verbose": False},
    "display": {"compact": False, "skin": "default"},
}


@contextmanager
def injected_worker(snapshot, base, ignore_user_config, defaults):
    """Pin every impure read ``rebase_for_save`` / ``_frozen_for_deletion`` perform."""
    policy = None
    if snapshot is not None:
        policy = SimpleNamespace(ignore_user_config=ignore_user_config)
    with (
        patch.object(hc, "_worker_config_snapshot", lambda: copy.deepcopy(snapshot)),
        patch.object(hc, "load_config", lambda: copy.deepcopy(base)),
        patch.object(swp, "_current_policy", lambda: policy),
        patch.object(cdefaults, "DEFAULT_CONFIG", copy.deepcopy(defaults)),
    ):
        yield


def case(kind: str, **facts) -> dict:
    return {"kind": kind, **facts}


def main() -> None:
    cases: list[dict] = []

    # ── _schema_default_branch: bypass-worker frozen snapshot narrowing ─────────────────────
    snapshot = {
        "model": {"default": "base-model", "provider": "auto", "custom": 1},
        "agent": {"max_turns": 10},
        "newroot": {"x": 1},
    }
    cases.append(case(
        "schema_default_branch", snapshot=snapshot, defaults=DEFAULTS,
        expected=cws._schema_default_branch(copy.deepcopy(snapshot), copy.deepcopy(DEFAULTS)),
    ))
    cases.append(case(
        "schema_default_branch", snapshot=["a", "b"], defaults=DEFAULTS,
        expected=cws._schema_default_branch(["a", "b"], copy.deepcopy(DEFAULTS)),
    ))
    cases.append(case(
        "schema_default_branch", snapshot={"a": 1}, defaults=[],
        expected=cws._schema_default_branch({"a": 1}, []),
    ))
    cases.append(case(
        "schema_default_branch", snapshot={}, defaults=DEFAULTS,
        expected=cws._schema_default_branch({}, copy.deepcopy(DEFAULTS)),
    ))

    # ── _three_way with the Python _SAME_AS_BASE sentinel (frozen defaults to base) ──────────
    three_way_inputs = [
        # no-op (desired == base) returns live verbatim
        ({"a": 1}, {"a": 1}, {"a": 1}),
        # no-op with a diverged live file: the live value survives
        ({"a": 2}, {"a": 1}, {"a": 1}),
        # leaf edit keeps live-only siblings and overwrites the edited leaf
        ({"a": 9, "b": 2, "c": 3}, {"a": 5, "b": 2}, {"a": 1, "b": 2}),
        # nested mapping edit keeps live-only sibling keys (and leaves removed keys gone)
        ({"sec": {"x": 7, "z": 3}}, {"sec": {"x": 5}}, {"sec": {"x": 1, "y": 2}}),
        # list edits: base removal + live-only items + new desired items
        ({"tags": ["a", "b", "x", "c"]}, {"tags": ["a", "c", "d"]}, {"tags": ["a", "b", "c"]}),
        # top-level lists
        (["a", "x"], ["a", "b"], ["a"]),
        # scalar base, mapping desired: no structural branch to protect
        ({"k": 2}, {"k": {"x": 1}}, {"k": 1}),
        # new key absent from base is copied straight into live
        ({"a": 1}, {"a": 1, "new": {"v": 2}}, {"a": 1}),
    ]
    for live, desired, base in three_way_inputs:
        cases.append(case(
            "three_way", live=live, desired=desired, base=base,
            expected=cws._three_way(copy.deepcopy(live), copy.deepcopy(desired), copy.deepcopy(base)),
        ))

    # ── _three_way with an explicitly injected frozen (operator-owned) mapping ───────────────
    # concurrent deletion of an operator branch: live wins, deletion preserved
    deleted_live, deleted_desired, deleted_base = {"other": 0}, {"sec": {"x": 9}}, {"sec": {"x": 1, "y": 2}}
    cases.append(case(
        "three_way_with_frozen", live=deleted_live, desired=deleted_desired,
        base=deleted_base, frozen=copy.deepcopy(deleted_base),
        expected=cws._three_way(
            copy.deepcopy(deleted_live), copy.deepcopy(deleted_desired),
            copy.deepcopy(deleted_base), frozen=copy.deepcopy(deleted_base),
        ),
    ))
    # same deletion but default-only branch (not in frozen): resurrect from base
    cases.append(case(
        "three_way_with_frozen", live=deleted_live, desired=deleted_desired,
        base=deleted_base, frozen={},
        expected=cws._three_way(
            copy.deepcopy(deleted_live), copy.deepcopy(deleted_desired),
            copy.deepcopy(deleted_base), frozen={},
        ),
    ))
    # live branch retyped after base: live wins when the key exists in live
    retype_live, retype_desired, retype_base = {"a": {"n": 1}}, {"a": "now-string"}, {"a": {"x": 1}}
    cases.append(case(
        "three_way_with_frozen", live=retype_live, desired=retype_desired,
        base=retype_base, frozen=copy.deepcopy(retype_base),
        expected=cws._three_way(
            copy.deepcopy(retype_live), copy.deepcopy(retype_desired),
            copy.deepcopy(retype_base), frozen=copy.deepcopy(retype_base),
        ),
    ))

    # ── _frozen_for_deletion: ordinary vs bypass worker (policy/defaults injected) ───────────
    frozen_snapshot = {
        "model": {"default": "base-model", "operator": "pinned"},
        "agent": {"max_turns": 10},
    }
    for ignore in (False, True):
        with injected_worker(frozen_snapshot, DEFAULTS, ignore, DEFAULTS):
            expected = cws._frozen_for_deletion(copy.deepcopy(frozen_snapshot))
        cases.append(case(
            "frozen_for_deletion", snapshot=frozen_snapshot,
            ignore_user_config=ignore, defaults=DEFAULTS, expected=expected,
        ))

    # ── _merge_partial_save: the ordinary merge_existing payload ─────────────────────────────
    for raw, override in (
        ({"a": 1, "sec": {"x": 1, "y": 2}}, {"sec": {"x": 9}, "b": 2}),
        ({"sec": None, "other": 1}, {"sec": {"x": 1}}),
    ):
        cases.append(case(
            "merge_partial_save", raw=raw, override=override,
            expected=hc._merge_partial_save(copy.deepcopy(raw), copy.deepcopy(override)),
        ))

    # ── rebase_for_save over injected facts: the full save-eligibility verdict ───────────────
    verdict_facts = [
        # frozen worker → three-way rebase on the live file
        {
            "worker_snapshot": {"model": {"default": "frozen-model"}},
            "base": {"model": {"default": "frozen-model", "provider": "auto"}, "agent": {"max_turns": 10}},
            "ignore_user_config": False,
            "config": {"model": {"default": "new-model"}},
            "live_raw": {"model": {"default": "live-model", "provider": "auto"}, "agent": {"max_turns": 42}},
            "merge_existing": True,
            "path": "worker_three_way",
        },
        # bypass worker → operator-owned snapshot narrowed by schema defaults first
        {
            "worker_snapshot": {"model": {"default": "base-model"}, "agent": {"max_turns": 10}, "operator": "pinned"},
            "base": DEFAULTS,
            "ignore_user_config": True,
            "config": {"model": {"default": "new-model"}},
            "live_raw": {"agent": {"max_turns": 42}},
            "merge_existing": False,
            "path": "worker_three_way",
        },
        # ordinary process + merge_existing + live raw → partial merge
        {
            "worker_snapshot": None,
            "base": DEFAULTS,
            "ignore_user_config": False,
            "config": {"model": {"default": "new-model"}},
            "live_raw": {"agent": {"max_turns": 42}, "display": {"compact": True}},
            "merge_existing": True,
            "path": "merge_partial",
        },
        # ordinary process, merge_existing off → caller config verbatim
        {
            "worker_snapshot": None,
            "base": DEFAULTS,
            "ignore_user_config": False,
            "config": {"agent": {"max_turns": 5}},
            "live_raw": {"agent": {"max_turns": 42}},
            "merge_existing": False,
            "path": "as_is",
        },
        # merge_existing on but empty live raw → caller config verbatim
        {
            "worker_snapshot": None,
            "base": DEFAULTS,
            "ignore_user_config": False,
            "config": {"agent": {"max_turns": 5}},
            "live_raw": {},
            "merge_existing": True,
            "path": "as_is",
        },
        # merge_existing on but no live raw → caller config verbatim
        {
            "worker_snapshot": None,
            "base": DEFAULTS,
            "ignore_user_config": False,
            "config": {"agent": {"max_turns": 5}},
            "live_raw": None,
            "merge_existing": True,
            "path": "as_is",
        },
    ]
    for facts in verdict_facts:
        snapshot = facts["worker_snapshot"]
        with injected_worker(snapshot, facts["base"], facts["ignore_user_config"], DEFAULTS):
            payload = cws.rebase_for_save(
                copy.deepcopy(facts["config"]),
                copy.deepcopy(facts["live_raw"]),
                facts["merge_existing"],
            )
            frozen = (
                cws._frozen_for_deletion(copy.deepcopy(snapshot)) if snapshot is not None else None
            )
        expected = {"path": facts["path"], "payload": payload, "frozen": frozen}
        recorded = {key: copy.deepcopy(value) for key, value in facts.items() if key != "path"}
        recorded["defaults"] = copy.deepcopy(DEFAULTS)
        cases.append(case("save_verdict", expected=expected, **recorded))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
