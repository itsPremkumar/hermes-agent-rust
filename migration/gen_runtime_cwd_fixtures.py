"""Record the F8 runtime-cwd contract from the real Python helpers.

This is a **read-only** generator: it imports the private helpers from
``agent.runtime_cwd`` and calls them with injected facts only. Every side effect
the real helpers perform is replaced with an injected stand-in via
``unittest.mock.patch``:

* ``_SESSION_CWD`` (a ``ContextVar``) -> a fake object holding the declared value;
* ``scope_terminal_cwd`` -> the already profile-scoped ``TERMINAL_CWD`` value;
* ``_existing_dir`` -> the injected ``Path.is_dir()`` answer (no filesystem stat);
* ``os.getcwd`` -> the injected launch directory (no process state);
* ``_PACKAGE_ROOT`` -> the injected checkout root (no source-tree discovery).

The inputs are synthetic absolute paths and whitespace-only strings; no secret,
real user path, environment value, clock, network or subprocess is involved.
Only verdict names, boolean decisions and synthetic path components are written
to the fixture.

The Rust port is ``rust/hermes_backend/src/runtime_cwd.rs``; its replay is
``rust/hermes_backend/tests/runtime_cwd_parity.rs``; the freshness guard is
``migration/test_runtime_cwd_parity.py``.

Run with the pinned test python (PYTHONPATH = repo root):
  <test python> migration/gen_runtime_cwd_fixtures.py
"""

from __future__ import annotations

import json
import sys
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Iterator
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.runtime_cwd as rc  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "runtime_cwd.json"

Cases = list[dict[str, Any]]


def _parts(raw: str) -> list[str]:
    """Synthetic absolute path -> `Path.parts` (no expanduser, no real HOME)."""
    return list(Path(raw.strip()).parts)


def _path_from_parts(parts: list[str]) -> Path:
    """Rebuild a synthetic Path from injected parts without touching the fs."""
    return Path(*parts)


class _FakeContextVar:
    """Read-only view of the injected `_SESSION_CWD` value."""

    def __init__(self, value: Any) -> None:
        self._value = value

    def get(self) -> Any:
        return self._value


class _FakeResolvedPath:
    """A path whose `resolve()` returns the injected answer (no stat)."""

    def __init__(self, resolved: Path) -> None:
        self._resolved = resolved

    def resolve(self) -> Path:
        return self._resolved


class _FakeExistingPath:
    """The `Path` returned by `_existing_dir`, carrying injected components.

    The real helpers only check it for `None` and hand it back to callers, so no
    filesystem path (and no user HOME via `expanduser()`) needs to be built.
    """

    def __init__(self, parts: list[str]) -> None:
        self.parts = list(parts)


def _fake_existing_dir(facts: dict[str, Any]):
    def existing_dir(raw: str, label: str):
        # The two labels are the exact strings used by `_resolve_configured_cwd`;
        # a source change makes this stub fail loudly rather than mis-attribute.
        if label == "configured working directory":
            exists = facts["session_dir_exists"]
            parts = facts["session_dir_parts"]
        elif label == "TERMINAL_CWD":
            exists = facts["terminal_dir_exists"]
            parts = facts["terminal_dir_parts"]
        else:
            raise AssertionError(f"unexpected _existing_dir label: {label}")
        del raw  # the injected parts already include trim/expanduser semantics
        return _FakeExistingPath(parts) if exists else None

    return existing_dir


@contextmanager
def _injected(facts: dict[str, Any]) -> Iterator[None]:
    value = rc._UNSET if facts["session_cwd_unset"] else facts["session_cwd_raw"]
    fake_os = SimpleNamespace(getcwd=lambda: facts["launch_cwd"])
    with (
        patch.object(rc, "_SESSION_CWD", _FakeContextVar(value)),
        patch.object(rc, "scope_terminal_cwd", lambda: facts["terminal_cwd_raw"]),
        patch.object(rc, "_existing_dir", _fake_existing_dir(facts)),
        patch.object(rc, "os", fake_os),
    ):
        yield


def python_declared(facts: dict[str, Any]) -> str:
    """Real `scoped_session_cwd()` (`_UNSET` -> "", else stripped)."""
    with _injected(facts):
        return rc.scoped_session_cwd()


def python_configured(
    facts: dict[str, Any], *, override_is_final: bool, include_session_override: bool = True
):
    """Real `_resolve_configured_cwd`, returning the chosen Path or None."""
    with _injected(facts):
        return rc._resolve_configured_cwd(
            override_is_final=override_is_final,
            include_session_override=include_session_override,
        )


def python_agent(facts: dict[str, Any]) -> Path:
    """Real `resolve_agent_cwd()` (configured cwd else injected launch dir)."""
    with _injected(facts):
        return rc.resolve_agent_cwd()


def python_context(facts: dict[str, Any], *, include_session_override: bool = True):
    """Real `resolve_context_cwd()` (configured cwd else None)."""
    with _injected(facts):
        return rc.resolve_context_cwd(include_session_override=include_session_override)


def python_install_tree(facts: dict[str, Any]) -> bool:
    """Real `_is_install_tree` guard over injected resolved paths."""
    root = _path_from_parts(facts["package_root_parts"])
    candidate = _FakeResolvedPath(_path_from_parts(facts["resolved_path_parts"]))
    with patch.object(rc, "_PACKAGE_ROOT", root):
        return rc._is_install_tree(candidate)


def _describe(result, facts: dict[str, Any], *, override_is_final: bool, include_session_override: bool) -> dict[str, Any]:
    """Label a real `_resolve_configured_cwd` result with its source."""
    declared = python_declared(facts)
    if result is None:
        if (
            include_session_override
            and declared
            and not facts["session_dir_exists"]
            and override_is_final
        ):
            return {"verdict": "session_override_missing_final", "path": None}
        return {"verdict": "unresolved", "path": None}
    parts = list(result.parts)
    if (
        include_session_override
        and declared
        and facts["session_dir_exists"]
        and parts == facts["session_dir_parts"]
    ):
        return {"verdict": "session_override", "path": parts}
    return {"verdict": "terminal_cwd", "path": parts}


def _describe_agent(result: Path, facts: dict[str, Any]) -> dict[str, Any]:
    # `resolve_agent_cwd` uses `... or Path(os.getcwd())`: the real configured
    # result decides whether this path came from the launch dir fallback.
    configured = python_configured(
        facts, override_is_final=False, include_session_override=True
    )
    if configured is None:
        return {"verdict": "launch_dir", "path": list(result.parts)}
    return _describe(
        result, facts, override_is_final=False, include_session_override=True
    )


def _facts(**overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "session_cwd_unset": True,
        "session_cwd_raw": "",
        "session_dir_exists": False,
        "session_dir_parts": None,
        "terminal_cwd_raw": "",
        "terminal_dir_exists": False,
        "terminal_dir_parts": None,
        "launch_cwd": "/launch",
        "launch_dir_parts": None,
        "resolved_path_parts": _parts("/srv/other/project"),
        "package_root_parts": _parts("/srv/hermes"),
    }
    facts.update(overrides)
    if facts["session_dir_parts"] is None:
        facts["session_dir_parts"] = _parts(facts["session_cwd_raw"])
    if facts["terminal_dir_parts"] is None:
        facts["terminal_dir_parts"] = _parts(facts["terminal_cwd_raw"])
    if facts["launch_dir_parts"] is None:
        facts["launch_dir_parts"] = _parts(facts["launch_cwd"])
    return facts


def _case(case_id: str, facts: dict[str, Any]) -> dict[str, Any]:
    configured = python_configured(
        facts, override_is_final=False, include_session_override=True
    )
    agent_result = python_agent(facts)
    context_result = python_context(facts, include_session_override=True)
    context_skip = python_context(facts, include_session_override=False)
    return {
        "id": case_id,
        "facts": facts,
        "expected": {
            "declared": python_declared(facts),
            "configured": _describe(
                configured, facts, override_is_final=False, include_session_override=True
            ),
            "agent": _describe_agent(agent_result, facts),
            "context": _describe(
                context_result, facts, override_is_final=True, include_session_override=True
            ),
            "context_skip_session": _describe(
                context_skip, facts, override_is_final=True, include_session_override=False
            ),
            "install_tree": python_install_tree(facts),
        },
    }


def build_cases() -> Cases:
    """24 deterministic cases spanning every source, guard and fallback branch."""
    return [
        _case("no_cwd_anywhere", _facts()),
        _case(
            "session_override_existing",
            _facts(
                session_cwd_unset=False,
                session_cwd_raw="/work/project",
                session_dir_exists=True,
            ),
        ),
        _case(
            "session_missing_final_no_terminal",
            _facts(
                session_cwd_unset=False,
                session_cwd_raw="/work/missing",
            ),
        ),
        _case(
            "session_missing_falls_to_terminal",
            _facts(
                session_cwd_unset=False,
                session_cwd_raw="/work/missing",
                terminal_cwd_raw="/tmp/terminal",
                terminal_dir_exists=True,
            ),
        ),
        _case(
            "terminal_only",
            _facts(terminal_cwd_raw="/tmp/terminal", terminal_dir_exists=True),
        ),
        _case(
            "terminal_dir_missing",
            _facts(terminal_cwd_raw="/tmp/nope"),
        ),
        _case(
            "session_whitespace_only_falls_to_terminal",
            _facts(
                session_cwd_unset=False,
                session_cwd_raw="   ",
                terminal_cwd_raw="/tmp/terminal",
                terminal_dir_exists=True,
            ),
        ),
        _case(
            "session_raw_surrounding_space",
            _facts(
                session_cwd_unset=False,
                session_cwd_raw="  /work/project  ",
                session_dir_exists=True,
            ),
        ),
        _case(
            "terminal_raw_surrounding_space",
            _facts(
                terminal_cwd_raw="  /tmp/terminal  ",
                terminal_dir_exists=True,
            ),
        ),
        _case(
            "session_missing_terminal_whitespace",
            _facts(session_cwd_unset=False, session_cwd_raw="/work/missing", terminal_cwd_raw="   "),
        ),
        _case(
            "skip_session_uses_terminal",
            _facts(
                session_cwd_unset=False,
                session_cwd_raw="/work/project",
                session_dir_exists=True,
                terminal_cwd_raw="/tmp/terminal",
                terminal_dir_exists=True,
            ),
        ),
        _case(
            "skip_session_no_terminal_is_unresolved",
            _facts(
                session_cwd_unset=False,
                session_cwd_raw="/work/project",
                session_dir_exists=True,
            ),
        ),
        _case(
            "session_set_empty_string",
            _facts(
                session_cwd_unset=False,
                session_cwd_raw="",
                terminal_cwd_raw="/tmp/terminal",
                terminal_dir_exists=True,
            ),
        ),
        _case(
            "both_existing_session_wins",
            _facts(
                session_cwd_unset=False,
                session_cwd_raw="/work/project",
                session_dir_exists=True,
                terminal_cwd_raw="/tmp/terminal",
                terminal_dir_exists=True,
            ),
        ),
        _case(
            "session_existing_install_tree_is_legitimate_workspace",
            _facts(
                session_cwd_unset=False,
                session_cwd_raw="/srv/hermes",
                session_dir_exists=True,
                resolved_path_parts=_parts("/srv/hermes/agent/runtime_cwd.py"),
            ),
        ),
        _case(
            "install_root_exact",
            _facts(resolved_path_parts=_parts("/srv/hermes")),
        ),
        _case(
            "install_descendant_deep",
            _facts(resolved_path_parts=_parts("/srv/hermes/agent/runtime_cwd.py")),
        ),
        _case(
            "install_sibling_shared_prefix",
            _facts(resolved_path_parts=_parts("/srv/hermes-old/sub")),
        ),
        _case(
            "install_ancestor_is_outside",
            _facts(resolved_path_parts=_parts("/srv")),
        ),
        _case(
            "install_unrelated",
            _facts(resolved_path_parts=_parts("/tmp/other")),
        ),
        _case(
            "install_nested_sibling",
            _facts(resolved_path_parts=_parts("/srv/hermes2/sub/dir")),
        ),
        _case(
            "terminal_tilde_expansion",
            _facts(
                terminal_cwd_raw="~/work",
                terminal_dir_exists=True,
                terminal_dir_parts=["/", "home", "agent", "work"],
            ),
        ),
        _case(
            "session_missing_terminal_tilde_expansion",
            _facts(
                session_cwd_unset=False,
                session_cwd_raw="/work/missing",
                terminal_cwd_raw="~/work",
                terminal_dir_exists=True,
                terminal_dir_parts=["/", "home", "agent", "work"],
            ),
        ),
        _case(
            "session_override_surrounding_space_missing_uses_terminal",
            _facts(
                session_cwd_unset=False,
                session_cwd_raw="  /work/missing  ",
                terminal_cwd_raw="/tmp/terminal",
                terminal_dir_exists=True,
            ),
        ),
    ]


def _verify_python_contract() -> None:
    """Pin the helper behaviour the Rust port relies on (drift fails generation)."""
    for name in (
        "_is_install_tree",
        "_resolve_configured_cwd",
        "resolve_agent_cwd",
        "resolve_context_cwd",
        "scoped_session_cwd",
    ):
        assert callable(getattr(rc, name)), f"missing real helper: {name}"
    assert python_declared(_facts(session_cwd_unset=False, session_cwd_raw="  /x  ")) == "/x"
    assert python_declared(_facts()) == ""
    assert python_install_tree(
        _facts(
            resolved_path_parts=_parts("/srv/hermes/a"),
            package_root_parts=_parts("/srv/hermes"),
        )
    )
    assert not python_install_tree(
        _facts(resolved_path_parts=_parts("/srv/hermes-old/a"))
    )


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    cases = build_cases()
    return {
        "schema": "hermes-runtime-cwd-v1",
        "partial": (
            "pure decisions only: contextvar, is_dir, getcwd and resolve are "
            "injected facts; no fs, env, clock, network or secret values"
        ),
        "source": (
            "agent.runtime_cwd::_is_install_tree + _resolve_configured_cwd + "
            "resolve_agent_cwd + resolve_context_cwd + scoped_session_cwd"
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
