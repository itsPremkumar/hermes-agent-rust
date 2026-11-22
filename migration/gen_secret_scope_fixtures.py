"""Record the F8-secret-scope pure state machine from pinned Python.

This generator patches the REAL ``agent.secret_scope`` module into an
injected-facts harness: ``os.environ`` is cleared and replaced with one opaque
fact, the module globals/contextvars behind ``is_multiplex_active`` /
``_bound_secrets`` / ``serves_routed_profile`` are set from recorded facts, and
``get_secret`` is called with an opaque key. No real credential, file or env
value is ever read by the model; the harness only observes which path the real
Python function takes (scope value, default with/without env, or
``UnscopedSecretError``).

The four Rust verdicts are a strictly fail-closed reduction of those paths:

* ``unscoped`` — multiplex active + no scope -> real ``UnscopedSecretError``.
* ``granted`` — scope installed for this caller; hit = scope value, miss =
  Python's ``default`` (never env when multiplexing is active).
* ``cross_profile_denied`` — a scope stamped for a different profile that the
  caller did not inherit. Python's ``serves_routed_profile`` suppresses the env
  fallback on a miss here; the pure machine hard-denies the read as well.
* ``multiplex_inactive`` — no fail-closed guard armed; Python would use its
  single-profile ``os.environ`` path, which the pure machine never models.

Writes ``migration/fixtures/secret_scope.json``. Its Rust replay is
``rust/hermes_backend/tests/secret_scope_parity.rs``; the freshness guard is
``migration/test_secret_scope_parity.py``.

Run with the pinned test python:
  <test python> migration/gen_secret_scope_fixtures.py
"""

from __future__ import annotations

import json
import os
import sys
from contextlib import contextmanager
from contextvars import ContextVar
from pathlib import Path
from typing import Any, Iterator
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
if str(_REPO) not in sys.path:
    sys.path.insert(0, str(_REPO))

import agent.secret_scope as ss  # noqa: E402  (path wired above)

OUT = _REPO / "migration" / "fixtures" / "secret_scope.json"
SCHEMA = "hermes-secret-scope-v1"
SCOPE_VALUE_PREFIX = "OPAQUE_SCOPE_VALUE_FOR_"
ENV_KEY = "OPAQUE_ENV_KEY"
ENV_VALUE = "OPAQUE_ENV_VALUE"

# The real module must import with no side effects for this generator to be
# trustworthy. Fail loudly rather than silently recording a fabricated model.
assert ss.UnscopedSecretError.__name__ == "UnscopedSecretError"


def facts(
    multiplex_active: bool,
    bound_profile: str | None,
    caller_profile: str | None,
    inherited_profiles: list[str] | None = None,
    available_keys: list[str] | None = None,
) -> dict[str, Any]:
    return {
        "multiplex_active": multiplex_active,
        "bound_profile": bound_profile,
        "caller_profile": caller_profile,
        "inherited_profiles": list(inherited_profiles or []),
        "available_keys": list(available_keys or []),
    }


class _Bound:
    """Stand-in for ``hermes_scope.BoundSecrets``: mapping + home stamp."""

    def __init__(self, profile: str | None, keys: list[str]):
        self.mapping = {key: SCOPE_VALUE_PREFIX + key for key in keys}
        self.profile_home = profile


def _routed_from(facts_in: dict[str, Any]) -> bool:
    """Reduction of ``serves_routed_profile`` over injected facts.

    Python returns True under multiplexing, or when a bound scope is stamped
    with a foreign home. Home identity comparisons become string comparisons on
    the injected profile stamps.
    """
    if facts_in["multiplex_active"]:
        return True
    bound = facts_in["bound_profile"]
    if bound is None:
        return False
    known = {facts_in["caller_profile"], *facts_in["inherited_profiles"]}
    return bound not in known


@contextmanager
def _patched_scope(facts_in: dict[str, Any]) -> Iterator[tuple[bool, list[str]]]:
    """Run real ``get_secret`` against injected facts; record env reads."""
    bound = (
        _Bound(facts_in["bound_profile"], facts_in["available_keys"])
        if facts_in["bound_profile"] is not None
        else None
    )
    routed = _routed_from(facts_in)
    env_reads: list[str] = []

    def fake_environ_or(name: str, default: str | None) -> str | None:
        env_reads.append(name)
        return ENV_VALUE if name == ENV_KEY else default

    old_multiplex = ss._MULTIPLEX_ACTIVE
    ss._MULTIPLEX_ACTIVE = bool(facts_in["multiplex_active"])
    launch: ContextVar[Any] = ContextVar("_FIXTURE_LAUNCH_BODY_SCOPE", default=None)
    try:
        with (
            patch.object(ss, "_bound_secrets", lambda: bound),
            patch.object(ss, "_is_global_env", lambda name: False),
            patch.object(ss, "serves_routed_profile", lambda: routed),
            patch.object(ss, "_environ_or", fake_environ_or),
            patch.object(ss, "_LAUNCH_BODY_SCOPE", launch),
            patch.dict(os.environ, {ENV_KEY: ENV_VALUE}, clear=True),
        ):
            yield routed, env_reads
    finally:
        ss._MULTIPLEX_ACTIVE = old_multiplex


def _observe(facts_in: dict[str, Any], key: str) -> dict[str, Any]:
    with _patched_scope(facts_in) as (routed, env_reads):
        try:
            value = ss.get_secret(key, None)
        except ss.UnscopedSecretError:
            observation = "raised_unscoped"
        else:
            if isinstance(value, str) and value.startswith(SCOPE_VALUE_PREFIX):
                observation = "scope_value"
            elif env_reads:
                observation = "default_env"
            else:
                observation = "default_no_env"
    return {
        "python_observation": observation,
        "env_reads": list(env_reads),
        "routed": routed,
    }


def python_resolve(facts_in: dict[str, Any], key: str) -> dict[str, Any]:
    """Pure reduction of the observed real-Python path to a verdict."""
    seen = _observe(facts_in, key)
    bound = facts_in["bound_profile"]
    caller = facts_in["caller_profile"]
    key_in_scope = bound is not None and key in facts_in["available_keys"]

    if (
        bound is not None
        and caller is not None
        and bound != caller
        and caller not in facts_in["inherited_profiles"]
    ):
        verdict = "cross_profile_denied"
    elif seen["python_observation"] == "raised_unscoped":
        verdict = "unscoped"
    elif seen["python_observation"] == "scope_value":
        verdict = "granted"
    elif seen["python_observation"] == "default_no_env":
        # Bound scope + multiplexing: Python returns `default`, never env.
        verdict = "granted"
    else:  # default_env — single-profile os.environ path, never modelled in Rust.
        verdict = "multiplex_inactive"

    # Ground truth checks: the fail-closed verdicts must never consult env.
    if verdict in ("unscoped", "cross_profile_denied") and seen["env_reads"]:
        raise AssertionError(f"env fallback on a fail-closed verdict: {facts_in!r}")
    if verdict == "unscoped" and seen["python_observation"] != "raised_unscoped":
        raise AssertionError("unscoped verdict without real UnscopedSecretError")

    return {
        "verdict": verdict,
        "key_available": key_in_scope if verdict == "granted" else False,
        **seen,
    }


def python_set_multiplex_active(facts_in: dict[str, Any], active: bool) -> dict[str, Any]:
    """Pure mirror of setting the deployment flag; scope facts are unchanged."""
    out = dict(facts_in)
    out["multiplex_active"] = bool(active)
    return out


def python_bind_profile(
    facts_in: dict[str, Any], profile: str, keys: list[str]
) -> dict[str, Any]:
    """Pure mirror of binding a scope: new owner, new keys, no inherited rights."""
    out = dict(facts_in)
    out["bound_profile"] = profile
    out["caller_profile"] = profile
    out["inherited_profiles"] = []
    out["available_keys"] = list(keys)
    return out


def python_child_scope(parent: dict[str, Any]) -> dict[str, Any]:
    """Pure ``copy_context``: child keeps parent scope, serves parent caller."""
    out = dict(parent)
    caller = parent["caller_profile"] or parent["bound_profile"]
    out["caller_profile"] = caller
    inherited = list(parent["inherited_profiles"])
    if caller is not None and caller not in inherited:
        inherited.append(caller)
    out["inherited_profiles"] = inherited
    return out


def build_cases() -> list[dict[str, Any]]:
    """24 deterministic cases: 16 resolution + 8 pure transitions."""
    key_a = "OPAQUE_KEY_A"
    key_b = "OPAQUE_KEY_B"
    alpha = "alpha"
    beta = "beta"

    def resolve_case(cid: str, state: dict[str, Any], key: str) -> dict[str, Any]:
        return {
            "id": cid,
            "op": "resolve",
            "facts": state,
            "key": key,
            "expected": python_resolve(state, key),
        }

    def transition_case(
        cid: str, op: str, state: dict[str, Any], expected: dict[str, Any], **extra: Any
    ) -> dict[str, Any]:
        return {"id": cid, "op": op, "facts": state, "expected_facts": expected, **extra}

    resolve_cases = [
        resolve_case(
            "unscoped_fail_closed",
            facts(True, None, alpha),
            key_a,
        ),
        resolve_case(
            "unscoped_without_caller_stamp",
            facts(True, None, None),
            key_a,
        ),
        resolve_case(
            "multiplex_inactive_unscoped",
            facts(False, None, alpha),
            key_a,
        ),
        resolve_case(
            "granted_scope_hit",
            facts(True, alpha, alpha, available_keys=[key_a]),
            key_a,
        ),
        resolve_case(
            "granted_scope_miss_never_env",
            facts(True, alpha, alpha, available_keys=[key_a]),
            key_b,
        ),
        resolve_case(
            "cross_profile_scope_hit_denied",
            facts(True, alpha, beta, available_keys=[key_a]),
            key_a,
        ),
        resolve_case(
            "cross_profile_scope_miss_denied",
            facts(True, alpha, beta),
            key_b,
        ),
        resolve_case(
            "inherited_child_granted",
            facts(True, alpha, alpha, [alpha], [key_a]),
            key_a,
        ),
        resolve_case(
            "inherited_child_miss_no_env",
            facts(True, alpha, alpha, [alpha]),
            key_b,
        ),
        resolve_case(
            "inherited_other_profile_denied",
            facts(True, alpha, beta, [alpha], [key_a]),
            key_a,
        ),
        resolve_case(
            "inherited_authorization_allows",
            facts(True, "/homes/alpha", "child-alpha", ["child-alpha"], [key_a]),
            key_a,
        ),
        resolve_case(
            "no_caller_stamp_trusts_scope",
            facts(True, alpha, None, available_keys=[key_a]),
            key_a,
        ),
        resolve_case(
            "scope_checked_before_multiplex_flag",
            facts(False, alpha, alpha, available_keys=[key_a]),
            key_a,
        ),
        resolve_case(
            "bound_miss_single_profile_env_path",
            facts(False, alpha, alpha),
            key_b,
        ),
        resolve_case(
            "foreign_home_stamp_denied",
            facts(True, "/homes/beta", "/homes/alpha", available_keys=[key_b]),
            key_b,
        ),
        resolve_case(
            "deactivated_multiplex_unscoped",
            facts(False, None, alpha),
            key_b,
        ),
    ]

    base = facts(False, None, alpha)
    inherited_parent = facts(True, alpha, alpha, available_keys=[key_a])

    transition_cases = [
        transition_case(
            "activate_multiplex",
            "set_multiplex_active",
            base,
            python_set_multiplex_active(base, True),
            active=True,
        ),
        transition_case(
            "deactivate_multiplex",
            "set_multiplex_active",
            facts(True, alpha, alpha),
            python_set_multiplex_active(facts(True, alpha, alpha), False),
            active=False,
        ),
        transition_case(
            "activate_idempotent",
            "set_multiplex_active",
            facts(True, None, alpha),
            python_set_multiplex_active(facts(True, None, alpha), True),
            active=True,
        ),
        transition_case(
            "bind_profile_fresh",
            "bind_profile",
            base,
            python_bind_profile(base, alpha, [key_a]),
            profile=alpha,
            keys=[key_a],
        ),
        transition_case(
            "bind_profile_replaces_foreign",
            "bind_profile",
            facts(True, alpha, alpha, [alpha], [key_a]),
            python_bind_profile(facts(True, alpha, alpha, [alpha], [key_a]), beta, [key_b]),
            profile=beta,
            keys=[key_b],
        ),
        transition_case(
            "child_inherits_scope",
            "child_scope",
            inherited_parent,
            python_child_scope(inherited_parent),
        ),
        transition_case(
            "child_accumulates_inherited",
            "child_scope",
            facts(True, alpha, beta, [beta], [key_a]),
            python_child_scope(facts(True, alpha, beta, [beta], [key_a])),
        ),
        transition_case(
            "child_of_unscoped_parent",
            "child_scope",
            facts(True, None, alpha),
            python_child_scope(facts(True, None, alpha)),
        ),
    ]

    return resolve_cases + transition_cases


def build_fixture() -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "partial": (
            "pure injected-facts state machine; no env reads, no file I/O, "
            "no real secret values"
        ),
        "source": "agent/secret_scope.py::get_secret / serves_routed_profile",
        "cases": build_cases(),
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
