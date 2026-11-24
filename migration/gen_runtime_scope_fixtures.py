"""Record the F8 runtime-scope contract from the real Python helpers.

This is a **read-only** generator: it imports the real helpers from
``agent.runtime_scope`` / ``hermes_scope`` and drives them with injected facts
only. Every side effect is replaced with an injected stand-in via
``unittest.mock.patch``:

* ``current_scope`` -> an injected ``Scope`` / ``TurnScope`` built from stdlib
  value objects (no ContextVar, no state stack);
* ``hermes_constants.hermes_home_key`` -> an injected path -> normalized-key
  map (no ``expanduser`` / ``resolve`` / filesystem stat / env read);
* ``_bind_whole_profile`` -> a sentinel (no `.env` hydration, no terminal
  policy construction, no filesystem or environment reads);
* ``get_process_hermes_home`` -> the injected target path (no env read).

The expected values are verdict names, booleans, opaque party identifiers and
an epoch/generation pair — never a secret, a real user path, a clock value or
network state. The Rust port is ``rust/hermes_backend/src/runtime_scope.rs``;
its replay is ``rust/hermes_backend/tests/runtime_scope_parity.rs``; the
freshness guard is ``migration/test_runtime_scope_parity.py``.

Run with the pinned test python (PYTHONPATH = repo root):
  <test python> migration/gen_runtime_scope_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import hermes_constants as hc  # noqa: E402
import hermes_scope as hs  # noqa: E402
import agent.runtime_scope as rt  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "runtime_scope.json"

_BOUND = object()
Cases = list[dict[str, Any]]


# --- injected value objects -------------------------------------------------

def _local(
    agent: str,
    *,
    actor: str = "owner",
    actor_kind: str = "principal",
    is_turn: bool = False,
) -> dict[str, Any]:
    """A local scope spec: agent is the profile home path."""
    return {
        "tenant": hs.LOCAL_TENANT,
        "agent": agent,
        "actor": {"kind": actor_kind, "value": actor},
        "owner": {"kind": "principal", "value": actor},
        "can_administer": True,
        "is_turn": is_turn,
    }


def _hosted(
    agent: str,
    *,
    tenant: str = "cloud",
    actor: str = "alice",
    actor_kind: str = "principal",
    owner: str = "org",
    owner_kind: str = "group",
    can_administer: bool = False,
    is_turn: bool = False,
) -> dict[str, Any]:
    """A hosted scope spec: agent is an opaque signed-claim id, not a home."""
    return {
        "tenant": tenant,
        "agent": agent,
        "actor": {"kind": actor_kind, "value": actor},
        "owner": {"kind": owner_kind, "value": owner},
        "can_administer": can_administer,
        "is_turn": is_turn,
    }


def _party(spec: dict[str, str]) -> Any:
    kind = spec["kind"]
    if kind == "principal":
        return hs.Principal(spec["value"])
    if kind == "system":
        return hs.System(spec["value"])
    if kind == "group":
        return hs.Group(spec["value"])
    raise AssertionError(f"unexpected party kind: {kind}")


def _make_scope(spec: dict[str, Any] | None) -> Any:
    if spec is None:
        return None
    actor = _party(spec["actor"])
    is_local = spec["tenant"] == hs.LOCAL_TENANT
    if is_local:
        # A local scope may omit owner/can_administer; the dataclass supplies them.
        if spec["is_turn"]:
            return hs.TurnScope(
                spec["tenant"], spec["agent"], actor, "s-local", "t-local", hs.Fence(1, 1)
            )
        return hs.Scope(spec["tenant"], spec["agent"], actor)
    owner = _party(spec["owner"])
    if spec["is_turn"]:
        return hs.TurnScope(
            spec["tenant"],
            spec["agent"],
            actor,
            "s-hosted",
            "t-hosted",
            hs.Fence(1, 1),
            owner=owner,
            can_administer=spec["can_administer"],
        )
    return hs.Scope(
        spec["tenant"], spec["agent"], actor, owner=owner, can_administer=spec["can_administer"]
    )


def _party_view(party: Any) -> dict[str, str]:
    if isinstance(party, hs.Principal):
        return {"kind": "principal", "value": party.id}
    if isinstance(party, hs.System):
        return {"kind": "system", "value": party.reason}
    if isinstance(party, hs.Group):
        return {"kind": "group", "value": party.id}
    raise AssertionError(f"unexpected party: {party!r}")


def _view(scope: Any, key_map: dict[str, str]) -> dict[str, Any] | None:
    if scope is None:
        return None
    return {
        "tenant": scope.tenant,
        "agent": scope.agent,
        "agent_key": key_map.get(scope.agent, scope.agent),
        "actor": _party_view(scope.actor),
        "owner": _party_view(scope.owner),
        "can_administer": scope.can_administer,
        "is_local": scope.is_local,
        "is_turn": isinstance(scope, hs.TurnScope),
    }


# --- the injected evaluation ------------------------------------------------

def _refusal(verdict: str | None) -> str:
    return "refused_hosted" if verdict is not None else "allowed"


def _evaluate(
    case_id: str,
    *,
    current: dict[str, Any] | None,
    target_path: str,
    target_key: str,
    unless: dict[str, Any],
    owns_path: str | None,
    owner_epoch: int = 7,
    generation: int = 3,
    key_overrides: dict[str, str] | None = None,
) -> dict[str, Any]:
    key_map = dict(key_overrides or {})
    for raw in (current["agent"] if current else None, unless["agent"], target_path, owns_path):
        if raw is not None:
            key_map.setdefault(raw, raw)

    current_scope = _make_scope(current)
    unless_scope = _make_scope(unless)
    assert unless_scope is not None

    with (
        patch.object(rt, "current_scope", lambda: current_scope),
        patch.object(hc, "hermes_home_key", lambda path: key_map.get(str(path), str(path))),
        patch.object(hc, "get_process_hermes_home", lambda: Path(target_path)),
        patch.object(rt, "_bind_whole_profile", lambda *a, **k: _BOUND),
    ):
        # The real hosted-scope guard, with and without its `unless` exception.
        try:
            rt._refuse_inside_hosted("probe")
            no_unless = None
        except hs.ScopeSwitchRefused:
            no_unless = "ScopeSwitchRefused"
        try:
            rt._refuse_inside_hosted("probe", unless=unless_scope)
            with_unless = None
        except hs.ScopeSwitchRefused:
            with_unless = "ScopeSwitchRefused"

        # scope_for_profile returns the bound object itself on re-entry.
        try:
            reentered = rt.scope_for_profile(target_path) is current_scope
            scope_for_profile = "reenter_bound" if reentered else "bind_local"
        except hs.ScopeSwitchRefused:
            scope_for_profile = "refused_hosted"

        # legacy_switch returns None to pass through, else a bind token.
        try:
            token = rt.legacy_switch(target_path)
            legacy_switch = "pass_through" if token is None else "bind_local"
        except hs.ScopeSwitchRefused:
            legacy_switch = "refused_hosted"

        owns_bound = "owns_scope" if rt.owns_bound_scope(owns_path) else "not_owned"

        # bind_state's pure selection: the real guard (unless=target), then the
        # hosted-turn keep rule, then `home() is None` for a hosted target.
        try:
            rt._refuse_inside_hosted("probe", unless=unless_scope)
            bind_refused = False
        except hs.ScopeSwitchRefused:
            bind_refused = True
        if bind_refused:
            bind_selection = "refused_hosted"
        elif (
            isinstance(current_scope, hs.TurnScope)
            and not current_scope.is_local
            and not isinstance(unless_scope, hs.TurnScope)
        ):
            bind_selection = "keep_hosted_turn"
        elif unless_scope.is_local:
            bind_selection = "bind_local"
        else:
            bind_selection = "bind_hosted"

        same_home = None
        if current_scope is not None:
            same_home = rt._same_home(current_scope.agent, target_path)
        identity_equal = None
        if current_scope is not None:
            identity_equal = rt._identity(unless_scope) == rt._identity(current_scope)

    try:
        fence = rt.claim_fence({"owner_epoch": owner_epoch, "generation": generation})
        fence_out: dict[str, Any] = {"epoch": fence.epoch, "generation": fence.generation}
    except ValueError:
        fence_out = {"error": "ValueError"}

    return {
        "id": case_id,
        "facts": {
            "current": _view(current_scope, key_map),
            "unless": _view(unless_scope, key_map),
            "target_home_key": key_map.get(target_path, target_path),
            "owns_home_key": None
            if owns_path is None
            else key_map.get(owns_path, owns_path),
            "owner_epoch": owner_epoch,
            "generation": generation,
            "target_home_path": target_path,
            "owns_home_path": owns_path,
            "home_keys": key_map,
        },
        "expected": {
            "refuse_no_unless": _refusal(no_unless),
            "refuse_with_unless": _refusal(with_unless),
            "scope_for_profile": scope_for_profile,
            "legacy_switch": legacy_switch,
            "owns_bound": owns_bound,
            "bind_scope_selection": bind_selection,
            "same_home": same_home,
            "identity_equal": identity_equal,
            "claim_fence": fence_out,
        },
    }


def build_cases() -> Cases:
    """20 deterministic cases spanning every guard, bind and validation branch."""
    return [
        _evaluate(
            "unbound_no_scope",
            current=None,
            target_path="/home/default",
            target_key="/home/default",
            unless=_local("/home/default"),
            owns_path=None,
        ),
        _evaluate(
            "local_same_home_reenter",
            current=_local("/profiles/A"),
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_local("/profiles/A"),
            owns_path="/profiles/A",
            key_overrides={"/profiles/A": "/profiles/a"},
        ),
        _evaluate(
            "local_diff_home_bind_new",
            current=_local("/profiles/A"),
            target_path="/profiles/B",
            target_key="/profiles/b",
            unless=_local("/profiles/B"),
            owns_path="/profiles/B",
            key_overrides={"/profiles/A": "/profiles/a", "/profiles/B": "/profiles/b"},
        ),
        _evaluate(
            "local_normcase_keys_same_home",
            current=_local("/PROFILES/A"),
            target_path="/profiles/a",
            target_key="/profiles/a",
            unless=_local("/PROFILES/A"),
            owns_path="/profiles/a",
            key_overrides={"/PROFILES/A": "/profiles/a", "/profiles/a": "/profiles/a"},
        ),
        _evaluate(
            "local_distinct_keys_owns_current",
            current=_local("/profiles/A"),
            target_path="/profiles/B",
            target_key="/profiles/b",
            unless=_local("/profiles/B"),
            owns_path="/profiles/A",
            key_overrides={"/profiles/A": "/profiles/a", "/profiles/B": "/profiles/b"},
        ),
        _evaluate(
            "hosted_refuses_local_bind",
            current=_hosted("cloud-1"),
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_local("/profiles/A"),
            owns_path="/profiles/A",
        ),
        _evaluate(
            "hosted_allows_matching_unless",
            current=_hosted("cloud-1", actor="alice"),
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_hosted("cloud-1", actor="alice"),
            owns_path="/profiles/A",
        ),
        _evaluate(
            "hosted_refuses_different_unless",
            current=_hosted("cloud-1", actor="alice"),
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_hosted("cloud-2", actor="alice"),
            owns_path="/profiles/A",
        ),
        _evaluate(
            "hosted_turn_kept_for_non_turn_bind",
            current=_hosted("cloud-1", actor="alice", is_turn=True),
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_hosted("cloud-1", actor="alice"),
            owns_path="/profiles/A",
        ),
        _evaluate(
            "hosted_turn_replaced_by_new_turn",
            current=_hosted("cloud-1", actor="alice", is_turn=True),
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_hosted("cloud-1", actor="alice", is_turn=True),
            owns_path="/profiles/A",
        ),
        _evaluate(
            "hosted_turn_refuses_local_target",
            current=_hosted("cloud-1", actor="alice", is_turn=True),
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_local("/profiles/A"),
            owns_path="/profiles/A",
        ),
        _evaluate(
            "owns_none_home",
            current=_local("/profiles/A"),
            target_path="/profiles/B",
            target_key="/profiles/b",
            unless=_local("/profiles/B"),
            owns_path=None,
            key_overrides={"/profiles/A": "/profiles/a", "/profiles/B": "/profiles/b"},
        ),
        _evaluate(
            "owns_hosted_is_local_false",
            current=_hosted("cloud-1"),
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_hosted("cloud-1"),
            owns_path="cloud-1",
        ),
        _evaluate(
            "refuse_unbound_with_unless",
            current=None,
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_hosted("cloud-9"),
            owns_path="/profiles/A",
        ),
        _evaluate(
            "refuse_local_with_unless_different",
            current=_local("/profiles/A"),
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_hosted("cloud-9", actor="bob"),
            owns_path=None,
            key_overrides={"/profiles/A": "/profiles/a"},
        ),
        _evaluate(
            "legacy_switch_process_home",
            current=_local("/profiles/A"),
            target_path="/home/default",
            target_key="/home/default",
            unless=_local("/home/default"),
            owns_path="/home/default",
            key_overrides={"/profiles/A": "/profiles/a"},
        ),
        _evaluate(
            "claim_fence_valid",
            current=_local("/profiles/A"),
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_local("/profiles/A"),
            owns_path="/profiles/A",
            owner_epoch=7,
            generation=3,
            key_overrides={"/profiles/A": "/profiles/a"},
        ),
        _evaluate(
            "claim_fence_epoch_zero",
            current=_local("/profiles/A"),
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_local("/profiles/A"),
            owns_path=None,
            owner_epoch=0,
            generation=3,
            key_overrides={"/profiles/A": "/profiles/a"},
        ),
        _evaluate(
            "claim_fence_generation_zero",
            current=_local("/profiles/A"),
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_local("/profiles/A"),
            owns_path=None,
            owner_epoch=7,
            generation=0,
            key_overrides={"/profiles/A": "/profiles/a"},
        ),
        _evaluate(
            "identity_same_kind_diff_value",
            current=_hosted("cloud-1", actor="alice"),
            target_path="/profiles/A",
            target_key="/profiles/a",
            unless=_hosted("cloud-1", actor="bob"),
            owns_path="/profiles/A",
        ),
    ]


def _verify_python_contract() -> None:
    """Pin the helper behaviour the Rust port relies on (drift fails generation)."""
    for name in (
        "_same_home",
        "_identity",
        "_refuse_inside_hosted",
        "scope_for_profile",
        "owns_bound_scope",
        "legacy_switch",
        "claim_fence",
    ):
        assert callable(getattr(rt, name)), f"missing real helper: {name}"
    for name in ("Scope", "TurnScope", "Principal", "System", "Group", "Fence"):
        assert hasattr(hs, name), f"missing real value type: {name}"
    assert callable(getattr(hc, "hermes_home_key"))


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    cases = build_cases()
    return {
        "schema": "hermes-runtime-scope-v1",
        "partial": (
            "pure decisions only: current scope, home-key normalization, "
            "process home and whole-profile binds are injected facts; "
            "no fs, env, clock, network or secret values"
        ),
        "source": (
            "agent.runtime_scope::_same_home + _identity + _refuse_inside_hosted + "
            "scope_for_profile + owns_bound_scope + legacy_switch + bind_state(guard) + claim_fence"
        ),
        "cases": cases,
    }


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fixture['cases'])} cases")


if __name__ == "__main__":
    main()
