"""Record the F8 runtime-self-protection contract from the real Python helpers.

This is a **read-only** generator: it imports the real helpers from
``agent.runtime_self_protection`` and calls them with injected facts only. Every
side effect the real helpers perform is replaced with an injected stand-in via
``unittest.mock.patch``:

* ``os`` (``name`` / ``sep`` / ``altsep``) -> injected path-separator facts;
* ``_normalize_path`` -> identity, so the caller supplies an already-normalized
  path (no expandvars/expanduser/realpath/sandbox lookup);
* ``_protected`` -> injected ``(path, description)`` snapshot (no ``sys`` attrs,
  no ``pyvenv.cfg`` read);
* ``_resolve_target`` -> injected per-(word, cwd) answers (no ``isabs``/``join``).

The inputs are synthetic absolute POSIX paths and command words; no secret,
real user path, environment value, clock, network or subprocess is involved.
Only verdict descriptions and deterministic boolean/word/cwd answers are
written to the fixture.

The Rust port is ``rust/hermes_backend/src/runtime_self_protection.rs``; its
replay is ``rust/hermes_backend/tests/runtime_self_protection_parity.rs``; the
freshness guard is ``migration/test_runtime_self_protection_parity.py``.

Run with the pinned test python (PYTHONPATH = repo root):
  <test python> migration/gen_runtime_self_protection_fixtures.py
"""

from __future__ import annotations

import json
import os
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.runtime_self_protection as rsp  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "runtime_self_protection.json"

Cases = list[dict[str, Any]]

DESC_INTERPRETER = "the Python interpreter this Hermes runtime is running from"
DESC_VIRTUALENV = "this Hermes runtime's own virtualenv"
DESC_BASE = "the base interpreter this Hermes venv depends on"
DESC_UV_PREFIX = "the uv-managed Python install this Hermes venv depends on ("


def _entry(
    path: str, description: str, *, version: str = "", root_name: str = ""
) -> dict[str, str]:
    return {
        "path": path,
        "description": description,
        "version": version,
        "root_name": root_name,
    }


EXE = _entry("/opt/runtime/bin/python", DESC_INTERPRETER)
VENV = _entry("/opt/runtime", DESC_VIRTUALENV)
BASE = _entry(
    "/opt/uv/python/cpython-3.14.7-x86_64-linux-gnu/bin/python", DESC_BASE
)
UV_VERSION = "3.14.7"
UV_ROOT = "/opt/uv/python/cpython-3.14.7-x86_64-linux-gnu"
UV = _entry(
    UV_ROOT,
    f"{DESC_UV_PREFIX}{UV_VERSION})",
    version=UV_VERSION,
    root_name=os.path.basename(UV_ROOT),
)
ALL_PROTECTED = [EXE, VENV, BASE, UV]


def _fake_os(facts: dict[str, Any]) -> SimpleNamespace:
    """Injected replacement for the module's `os` (path ops stay real)."""
    return SimpleNamespace(
        sep=facts.get("sep", "/"),
        altsep=facts.get("altsep") or None,
        name="nt" if facts.get("is_nt") else "posix",
        path=os.path,
    )


def _snapshot(protected: list[dict[str, str]]) -> tuple[tuple[str, str], ...]:
    return tuple((entry["path"], entry["description"]) for entry in protected)


# ---------------------------------------------------------------------------
# Real-helper adapters (one per ported function)
# ---------------------------------------------------------------------------


def python_version_spec(facts: dict[str, Any]) -> bool:
    return bool(
        rsp._version_spec_matches(
            facts["spec"], facts["version"], facts["uv_root_name"]
        )
    )


def python_overlaps(facts: dict[str, Any]) -> bool:
    with patch.object(rsp, "os", _fake_os(facts)):
        return bool(rsp._overlaps(facts["a"], facts["b"]))


def python_strip_prefixes(facts: dict[str, Any]) -> list[str]:
    return list(rsp._strip_prefixes(facts["words"]))


def python_cap(facts: dict[str, Any]) -> list[str]:
    return list(rsp._cap(tuple(facts["cwds"])))


def python_is_directory_change(facts: dict[str, Any]) -> bool:
    with patch.object(rsp, "os", SimpleNamespace(name="nt" if facts["is_nt"] else "posix")):
        return bool(rsp._is_directory_change(facts["raw"]))


def python_is_protected(facts: dict[str, Any]) -> str | None:
    with (
        patch.object(rsp, "_protected", lambda: _snapshot(facts["protected"])),
        patch.object(rsp, "_normalize_path", lambda raw: raw),
        patch.object(rsp, "os", _fake_os(facts)),
    ):
        return rsp.is_protected_path(facts["path"])


def python_uv_uninstall(facts: dict[str, Any]) -> str | None:
    with patch.object(rsp, "_protected", lambda: _snapshot(facts["protected"])):
        return rsp._uv_uninstall_target(facts["words"])


def python_segment(facts: dict[str, Any]) -> str | None:
    words = facts["words"]
    cwds = tuple(facts["cwds"])
    resolved = facts["resolved_targets"]
    non_flag_words = [word for word in words[1:] if not word.startswith("-")]
    targets = {
        (word, cwd): resolved[index][cwd_index]
        for index, word in enumerate(non_flag_words)
        for cwd_index, cwd in enumerate(cwds)
    }

    def fake_resolve(raw: str, cwd: str) -> str:
        return targets[(raw, cwd)]

    with (
        patch.object(rsp, "_protected", lambda: _snapshot(facts["protected"])),
        patch.object(rsp, "_normalize_path", lambda raw: raw),
        patch.object(rsp, "_resolve_target", fake_resolve),
        patch.object(rsp, "os", _fake_os(facts)),
    ):
        return rsp._segment_deletes_runtime(facts["segment"], words, facts["name"], cwds)


# ---------------------------------------------------------------------------
# Case builders
# ---------------------------------------------------------------------------


def _case(op: str, case_id: str, facts: dict[str, Any], expected: dict[str, Any]) -> dict[str, Any]:
    return {"id": case_id, "op": op, "facts": facts, "expected": expected}


def _vsm(case_id: str, spec: str, version: str, root: str) -> dict[str, Any]:
    facts = {"spec": spec, "version": version, "uv_root_name": root}
    return _case(
        "version_spec_matches", case_id, facts, {"matches": python_version_spec(facts)}
    )


def _overlap(case_id: str, a: str, b: str, sep: str = "/") -> dict[str, Any]:
    facts = {"a": a, "b": b, "sep": sep}
    return _case("overlaps", case_id, facts, {"overlaps": python_overlaps(facts)})


def _strip(case_id: str, words: list[str]) -> dict[str, Any]:
    facts = {"words": list(words)}
    return _case("strip_prefixes", case_id, facts, {"words": python_strip_prefixes(facts)})


def _cap(case_id: str, cwds: list[str]) -> dict[str, Any]:
    facts = {"cwds": list(cwds)}
    return _case("cap", case_id, facts, {"cwds": python_cap(facts)})


def _dir_change(case_id: str, raw: list[str], is_nt: bool) -> dict[str, Any]:
    facts = {"raw": list(raw), "is_nt": is_nt}
    return _case(
        "is_directory_change", case_id, facts, {"is_change": python_is_directory_change(facts)}
    )


def _protected_case(case_id: str, path: str, protected: list[dict[str, str]]) -> dict[str, Any]:
    facts = {"sep": "/", "altsep": "\\", "is_nt": False, "protected": protected, "path": path}
    return _case(
        "is_protected_path", case_id, facts, {"description": python_is_protected(facts)}
    )


def _uv_case(case_id: str, words: list[str], protected: list[dict[str, str]]) -> dict[str, Any]:
    facts = {"words": list(words), "protected": protected}
    return _case(
        "uv_uninstall_target", case_id, facts, {"description": python_uv_uninstall(facts)}
    )


def _segment_case(
    case_id: str,
    segment: str,
    words: list[str],
    name: str,
    protected: list[dict[str, str]],
    cwds: list[str],
    resolved_targets: list[list[str]],
) -> dict[str, Any]:
    find_delete = bool(rsp._FIND_DELETE_RE.search(segment))
    facts = {
        "segment": segment,
        "words": list(words),
        "name": name,
        "find_delete": find_delete,
        "cwds": list(cwds),
        "protected": protected,
        "sep": "/",
        "altsep": "\\",
        "is_nt": False,
        "resolved_targets": resolved_targets,
    }
    return _case(
        "segment_deletes_runtime", case_id, facts, {"description": python_segment(facts)}
    )


def build_cases() -> Cases:
    """25 deterministic cases spanning all eight ported guard decisions."""
    return [
        # _version_spec_matches (6)
        _vsm("vsm_exact_version", "3.14.7", UV_VERSION, os.path.basename(UV_ROOT)),
        _vsm("vsm_prefix_version", "3.14", UV_VERSION, os.path.basename(UV_ROOT)),
        _vsm("vsm_all_flag", "--all", UV_VERSION, os.path.basename(UV_ROOT)),
        _vsm("vsm_short_all_flag", "-a", UV_VERSION, os.path.basename(UV_ROOT)),
        _vsm("vsm_negative_flag", "--preview", UV_VERSION, os.path.basename(UV_ROOT)),
        _vsm("vsm_root_name_prefix", "cpython-3.14", UV_VERSION, os.path.basename(UV_ROOT)),
        # _overlaps (2)
        _overlap("ov_ancestor", "/opt/runtime/lib", "/opt/runtime"),
        _overlap("ov_sibling_prefix", "/opt/runtime2/lib", "/opt/runtime"),
        # _strip_prefixes (2)
        _strip("strip_env_and_shell_prefixes", ["FOO=1", "sudo", "env", "rm", "-rf", "/x"]),
        _strip("strip_stops_at_option", ["--opt", "rm", "/x"]),
        # _cap (2)
        _cap("cap_no_overflow", ["/a", "/a", "/b"]),
        _cap("cap_overflow", [f"/c{i}" for i in range(10)]),
        # _is_directory_change (2)
        _dir_change("idc_plain_cd", ["cd", "/tmp"], False),
        _dir_change("idc_windows_uppercase_cd", ["CD", "/tmp"], True),
        # is_protected_path (4)
        _protected_case("ipp_venv_descendant", "/opt/runtime/lib", ALL_PROTECTED),
        _protected_case("ipp_interpreter_descendant", "/opt/runtime/bin/python", ALL_PROTECTED),
        _protected_case(
            "ipp_base_descendant",
            "/opt/uv/python/cpython-3.14.7-x86_64-linux-gnu/bin/python",
            ALL_PROTECTED,
        ),
        _protected_case("ipp_unrelated", "/tmp/other", ALL_PROTECTED),
        # _uv_uninstall_target (3)
        _uv_case("uv_exact_version", ["uv", "python", "uninstall", "3.14.7"], ALL_PROTECTED),
        _uv_case("uv_all_flag", ["uv", "python", "uninstall", "--all"], ALL_PROTECTED),
        _uv_case("uv_wrong_version", ["uv", "python", "uninstall", "3.13"], ALL_PROTECTED),
        # _segment_deletes_runtime (4)
        _segment_case(
            "seg_rm_protected",
            "rm -rf /opt/runtime/lib",
            ["rm", "-rf", "/opt/runtime/lib"],
            "rm",
            ALL_PROTECTED,
            ["/cwd"],
            [["/opt/runtime/lib"]],
        ),
        _segment_case(
            "seg_rm_unrelated",
            "rm -rf /tmp/other",
            ["rm", "-rf", "/tmp/other"],
            "rm",
            ALL_PROTECTED,
            ["/cwd"],
            [["/tmp/other"]],
        ),
        _segment_case(
            "seg_find_delete",
            "find /opt/runtime/lib -delete",
            ["find", "/opt/runtime/lib", "-delete"],
            "find",
            ALL_PROTECTED,
            ["/cwd"],
            [["/opt/runtime/lib"]],
        ),
        _segment_case(
            "seg_non_deleting_command",
            "cat /opt/runtime/lib",
            ["cat", "/opt/runtime/lib"],
            "cat",
            ALL_PROTECTED,
            ["/cwd"],
            [["/opt/runtime/lib"]],
        ),
    ]


def _verify_python_contract() -> None:
    """Pin the helper behaviour the Rust port relies on (drift fails generation)."""
    for name in (
        "_cap",
        "_is_directory_change",
        "_overlaps",
        "_segment_deletes_runtime",
        "_strip_prefixes",
        "_uv_uninstall_target",
        "_version_spec_matches",
        "is_protected_path",
    ):
        assert callable(getattr(rsp, name)), f"missing real helper: {name}"
    assert rsp._version_spec_matches("3.14", UV_VERSION, os.path.basename(UV_ROOT))
    assert _overlap("ov_probe", "/opt/runtime/lib", "/opt/runtime")["expected"]["overlaps"]
    assert not _overlap("ov_probe", "/opt/runtime2/lib", "/opt/runtime")["expected"][
        "overlaps"
    ]
    assert _protected_case("ipp_probe", "/tmp/other", ALL_PROTECTED)["expected"][
        "description"
    ] is None


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    cases = build_cases()
    return {
        "schema": "hermes-runtime-self-protection-v1",
        "partial": (
            "pure guard decisions only: os/env/fs/sys/realpath/cd/shlex "
            "observations are injected facts; no fs, env, clock, network "
            "or secret values"
        ),
        "source": (
            "agent.runtime_self_protection::_version_spec_matches + _overlaps + "
            "_strip_prefixes + _cap + _is_directory_change + is_protected_path + "
            "_uv_uninstall_target + _segment_deletes_runtime"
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
