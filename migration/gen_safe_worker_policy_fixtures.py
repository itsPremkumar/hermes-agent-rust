"""Record the F8 safe-worker-policy contract from the real Python helpers.

This is a **read-only** generator: it imports the private helpers from
``agent.safe_worker_policy`` (historically ``hermes_cli/env_loader.py``) and
calls them with injected facts only. The side effects those helpers normally
perform are replaced with injected stand-ins via ``unittest.mock.patch``:
``os.getpid`` (injected pid), ``sys.modules`` (injected module-name view) and the
process-global ``_policy`` (injected bound record). No subprocess is spawned, no
environment or clock is read, no file or network is touched, and no secret value
is constructed — config payloads are fixed opaque placeholders and only verdict
names / booleans are written to the fixture.

The Python module has no env-scrubbing or subprocess helper (those live in its
consumers and stay Python-owned); this fixture therefore records only the real
validation / eligibility / fork / enabled / snapshot decisions. The Rust port is
``rust/hermes_backend/src/safe_worker_policy.rs``; its replay is
``rust/hermes_backend/tests/safe_worker_policy_parity.rs``; the freshness guard
is ``migration/test_safe_worker_policy_parity.py``.

Run with the pinned test python:
  <test python> migration/gen_safe_worker_policy_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.safe_worker_policy as swp  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "safe_worker_policy.json"

# Mirrored from the real module; pinned equal in `_verify_python_contract`.
RUNTIME_IMPORTS = (
    "run_agent",
    "model_tools",
    "hermes_cli.config",
    "hermes_cli.env_loader",
    "hermes_cli.plugins",
    "providers",
    "agent.agent_init",
)

Cases = list[dict[str, Any]]


def _flag(raw: str) -> Any:
    """`"bool:true"`/`"bool:false"` -> a real bool; `"non_bool"` -> an int."""
    if raw == "bool:true":
        return True
    if raw == "bool:false":
        return False
    return 1  # an int is not a bool for `type(x) is bool`


def _config_for(facts: dict[str, Any]) -> Any:
    """Injected, non-secret config shape for the real `json.dumps` guard."""
    if facts["config_shape"] == "non_object":
        return ["not", "a", "dict"]
    if not facts["config_serializable"]:
        return {"opaque": float("nan")}
    return {"opaque": "placeholder"}


def _bound_record(facts: dict[str, Any]):
    if not facts["policy_in_effect"]:
        return None
    return swp._SafeWorkerPolicy(
        pid=facts["policy_pid"],
        safe_mode=facts["policy_safe_mode"],
        ignore_user_config=True,
        config_json='{"opaque": "placeholder"}',
    )


def _classify_bind_error(exc: Exception) -> str:
    """Map the real guard exceptions to stable verdict names (drift fails loudly)."""
    if isinstance(exc, TypeError):
        if "booleans" in str(exc):
            return "invalid_flag_type"
        if "JSON object" in str(exc):
            return "invalid_config_type"
    if isinstance(exc, ValueError):
        return "bypass_needs_flag" if "bind_worker_config" in str(exc) else "non_finite_config"
    if isinstance(exc, RuntimeError):
        if "already bound" in str(exc):
            return "already_bound"
        if "runtime imports" in str(exc):
            return "runtime_imports_present"
    raise AssertionError(f"unclassified safe-worker bind error: {exc!r}")


def python_bind(facts: dict[str, Any]) -> str:
    """Real `_bind_safe_worker_policy` / `_bind_worker_config` / `_bind`."""
    prebound = (
        swp._SafeWorkerPolicy(
            pid=facts["current_pid"],
            safe_mode=False,
            ignore_user_config=False,
            config_json="{}",
        )
        if facts["policy_already_bound"]
        else None
    )
    fake_sys = SimpleNamespace(modules=dict.fromkeys(facts["imported_runtime_modules"]))
    fake_os = SimpleNamespace(getpid=lambda: facts["current_pid"])
    with (
        patch.object(swp, "_policy", prebound),
        patch.object(swp, "sys", fake_sys),
        patch.object(swp, "os", fake_os),
    ):
        try:
            if facts["bind_kind"] == "bypass":
                swp._bind_safe_worker_policy(
                    safe_mode=_flag(facts["requested_safe_mode"]),
                    ignore_user_config=_flag(facts["requested_ignore_user_config"]),
                    config=_config_for(facts),
                )
                return "bound_bypass"
            swp._bind_worker_config(_config_for(facts))
            return "bound_ordinary"
        except (TypeError, ValueError, RuntimeError) as exc:
            return _classify_bind_error(exc)


def python_fork(facts: dict[str, Any]) -> str:
    """Real `_current_policy` fork guard."""
    fake_os = SimpleNamespace(getpid=lambda: facts["current_pid"])
    with patch.object(swp, "_policy", _bound_record(facts)), patch.object(swp, "os", fake_os):
        try:
            swp._current_policy()
            return "readable"
        except RuntimeError as exc:
            if "fork" in str(exc):
                return "cross_fork"
            raise AssertionError(f"unexpected _current_policy error: {exc!r}") from exc


def python_enabled(facts: dict[str, Any]) -> bool:
    """Real `safe_worker_enabled`; a cross-fork call raises, Rust fails closed."""
    fake_os = SimpleNamespace(getpid=lambda: facts["current_pid"])
    with patch.object(swp, "_policy", _bound_record(facts)), patch.object(swp, "os", fake_os):
        try:
            return swp.safe_worker_enabled()
        except RuntimeError:
            return False


def python_snapshot(facts: dict[str, Any]) -> bool:
    """Real `worker_config_snapshot() is not None`; fork collapses to False."""
    fake_os = SimpleNamespace(getpid=lambda: facts["current_pid"])
    with patch.object(swp, "_policy", _bound_record(facts)), patch.object(swp, "os", fake_os):
        try:
            return swp.worker_config_snapshot() is not None
        except RuntimeError:
            return False


def _facts(**overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "bind_kind": "ordinary",
        "requested_safe_mode": "bool:false",
        "requested_ignore_user_config": "bool:false",
        "config_shape": "object",
        "config_serializable": True,
        "policy_already_bound": False,
        "imported_runtime_modules": [],
        "policy_in_effect": False,
        "policy_safe_mode": False,
        "policy_pid": 100,
        "current_pid": 100,
    }
    facts.update(overrides)
    return facts


def _case(case_id: str, facts: dict[str, Any]) -> dict[str, Any]:
    return {
        "id": case_id,
        "facts": facts,
        "expected": {
            "bind": python_bind(facts),
            "fork": python_fork(facts),
            "enabled": python_enabled(facts),
            "snapshot": python_snapshot(facts),
        },
    }


def build_cases() -> Cases:
    """24 deterministic cases spanning every guard, failure and read state."""
    return [
        _case("ordinary_clean_bind", _facts()),
        _case("ordinary_true_flag_is_ignored", _facts(requested_safe_mode="bool:true")),
        _case(
            "ordinary_non_bool_flags_are_ignored",
            _facts(requested_safe_mode="non_bool", requested_ignore_user_config="non_bool"),
        ),
        _case(
            "bypass_safe_mode_only",
            _facts(
                bind_kind="bypass",
                requested_safe_mode="bool:true",
                policy_in_effect=True,
                policy_safe_mode=True,
            ),
        ),
        _case(
            "bypass_ignore_user_config_only",
            _facts(
                bind_kind="bypass",
                requested_ignore_user_config="bool:true",
                policy_in_effect=True,
                policy_safe_mode=False,
            ),
        ),
        _case(
            "bypass_both_flags",
            _facts(
                bind_kind="bypass",
                requested_safe_mode="bool:true",
                requested_ignore_user_config="bool:true",
                policy_in_effect=True,
                policy_safe_mode=True,
            ),
        ),
        _case("bypass_no_flags_refused", _facts(bind_kind="bypass")),
        _case(
            "bypass_non_bool_safe_mode",
            _facts(
                bind_kind="bypass",
                requested_safe_mode="non_bool",
                requested_ignore_user_config="bool:true",
            ),
        ),
        _case(
            "bypass_non_bool_ignore_flag",
            _facts(
                bind_kind="bypass",
                requested_safe_mode="bool:true",
                requested_ignore_user_config="non_bool",
            ),
        ),
        _case("ordinary_non_object_config", _facts(config_shape="non_object")),
        _case("ordinary_non_finite_config", _facts(config_serializable=False)),
        _case(
            "bypass_non_finite_config",
            _facts(bind_kind="bypass", requested_safe_mode="bool:true", config_serializable=False),
        ),
        _case("ordinary_already_bound", _facts(policy_already_bound=True)),
        _case(
            "bypass_already_bound",
            _facts(
                bind_kind="bypass",
                requested_safe_mode="bool:true",
                policy_already_bound=True,
            ),
        ),
        _case(
            "bypass_no_flags_beats_already_bound",
            _facts(bind_kind="bypass", policy_already_bound=True),
        ),
        _case(
            "non_object_config_beats_already_bound",
            _facts(config_shape="non_object", policy_already_bound=True),
        ),
        _case(
            "non_finite_config_beats_already_bound",
            _facts(config_serializable=False, policy_already_bound=True),
        ),
        _case(
            "ordinary_runtime_import_blocks",
            _facts(imported_runtime_modules=["run_agent"]),
        ),
        _case(
            "bypass_runtime_import_blocks",
            _facts(
                bind_kind="bypass",
                requested_safe_mode="bool:true",
                imported_runtime_modules=["model_tools"],
            ),
        ),
        _case(
            "unrelated_import_is_inert",
            _facts(imported_runtime_modules=["some_third_party_lib"]),
        ),
        _case(
            "multiple_runtime_imports_block",
            _facts(imported_runtime_modules=["providers", "agent.agent_init"]),
        ),
        _case(
            "already_bound_beats_runtime_import",
            _facts(policy_already_bound=True, imported_runtime_modules=["providers"]),
        ),
        _case(
            "cross_fork_record_unreadable",
            _facts(
                policy_in_effect=True,
                policy_safe_mode=True,
                policy_pid=100,
                current_pid=200,
            ),
        ),
        _case(
            "snapshot_without_safe_mode",
            _facts(policy_in_effect=True, policy_safe_mode=False),
        ),
    ]


def _verify_python_contract() -> None:
    """Pin the helper behaviour the Rust port relies on (drift fails generation)."""
    assert set(RUNTIME_IMPORTS) == set(swp._RUNTIME_IMPORTS)
    assert python_bind(_facts()) == "bound_ordinary"
    assert python_bind(_facts(bind_kind="bypass")) == "bypass_needs_flag"
    assert (
        python_bind(
            _facts(
                bind_kind="bypass",
                requested_safe_mode="non_bool",
                requested_ignore_user_config="bool:true",
            )
        )
        == "invalid_flag_type"
    )
    assert python_fork(_facts(policy_in_effect=True, policy_pid=1, current_pid=2)) == "cross_fork"
    assert python_enabled(_facts(policy_in_effect=True, policy_safe_mode=True)) is True
    assert python_snapshot(_facts(policy_in_effect=True)) is True


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    cases = build_cases()
    return {
        "schema": "hermes-safe-worker-policy-v1",
        "partial": (
            "pure decisions only: no subprocess, env read, clock, filesystem, "
            "network or secret values"
        ),
        "source": (
            "agent.safe_worker_policy::_bind* + _current_policy + "
            "safe_worker_enabled + worker_config_snapshot"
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
