"""Record deterministic search-policy decisions from the pinned Python.

F4 port of the *pure* search-policy layer. The named source module
``agent/search_policy.py`` contains only the shared ``SEARCH_PRUNE_DIR_NAMES``
frozenset — there are no functions in it. The real pure decision helpers live in
``tools/file_operations_search.py``, whose module docstring states that its
module-level helpers are I/O-free; they are imported **directly** here, with
source line citations:

* ``_macos_protected_search_exclusions`` (27-51) — search eligibility; cwd/home/
  platform are injected via a POSIX path shim so the recorded bytes are host-independent.
* ``_split_tool_diagnostics`` (140-157), ``_omitted_diagnostic_count`` (188-190),
  ``_is_permission_only_error`` (193-200), ``_extract_unreadable_paths`` (203-217),
  ``_compact_unreadable_paths`` (220-223), ``_skipped_unreadable_warning`` (226-231),
  ``_split_find_output`` (293-306), ``_find_exit_verdict`` (309-343),
  ``_parse_search_context_line`` (367-378), ``_pattern_has_regex_newline`` (384-388),
  ``_is_line_oriented_newline_error`` (391-393) — result-filter decisions.
* ``_posix_roots`` (499-502), ``_find_literal_path_expressions`` (505-513) — query policy.
* ``SearchMixin._search_prune_glob_args`` (866-875) and ``_hidden_prune_expr`` (757-762)
  — query policy; the only host-dependent leaf (``_escape_shell_arg``'s path
  translation) is injected as pure single-quote escaping, which is a no-op for
  the policy's literal dir names.

The composed ``evaluate_search_policy`` below is an inlined composition of the
real leaf helpers (there is no Python function by that name); it mirrors the Rust
``SearchPolicyFacts`` / ``SearchPolicyVerdict`` decision and is documented as such.
Every case is a closed injected-fact dict: no real home, config, network, clock,
filesystem, env, registry or LLM read. The Rust replay is
``rust/hermes_core/tests/search_policy_parity.rs``.

Run with the pinned test python:
  <test python> migration/gen_search_policy_fixtures.py
"""

from __future__ import annotations

import json
import posixpath
import sys
from contextlib import contextmanager
from pathlib import PurePosixPath
from typing import Any, Iterator

from pathlib import Path as _Path  # noqa: E402

_REPO = _Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import tools.file_operations_search as _fos  # noqa: E402
from agent.search_policy import SEARCH_PRUNE_DIR_NAMES  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "search_policy.json"

PROTECTED_DIRS = (
    "Desktop", "Documents", "Downloads", "Library", "Movies", "Music", "Pictures",
)

# Verdict vocabulary of the composed decision (documented in search_policy.rs).
PROCEED = "proceed"
PRUNE = "prune"
PARTIAL = "partial"
FAILED = "failed"
VERDICT_VOCABULARY = (PROCEED, PRUNE, PARTIAL, FAILED)


class _PosixOsShim:
    """``os`` as seen by the real macOS-exclusion helper: POSIX path ops, pinned cwd."""

    path = posixpath

    @staticmethod
    def getcwd() -> str:
        return "/work"


class _PosixPath(PurePosixPath):
    """Pure POSIX path with a no-op ``expanduser``: every case injects a literal
    absolute/relative path (never ``~``), so no real home is ever read."""

    def expanduser(self) -> "_PosixPath":
        return self


class _QuoteOnly:
    """Injected ``_escape_shell_arg``: pure single-quote escaping (no path translation)."""

    @staticmethod
    def _escape_shell_arg(arg: str, translate_path: bool = True) -> str:
        return "'" + arg.replace("'", "'\"'\"'") + "'"


@contextmanager
def _posix_paths() -> Iterator[None]:
    """Pin ``Path``/``os`` inside the real module so POSIX output never depends on the host."""
    old_path, old_os = _fos.Path, _fos.os
    _fos.Path, _fos.os = _PosixPath, _PosixOsShim
    try:
        yield
    finally:
        _fos.Path, _fos.os = old_path, old_os


def _sorted(value: Any) -> Any:
    if isinstance(value, dict):
        return {key: _sorted(value[key]) for key in sorted(value)}
    if isinstance(value, list):
        return [_sorted(item) for item in value]
    return value


def macos_exclusions(path: str, cwd: str, home: str, platform: str) -> list[str]:
    with _posix_paths():
        return _fos._macos_protected_search_exclusions(
            path, cwd=cwd, home=home, platform=platform)


def posix_roots(roots: list[str], platform: str) -> bool:
    old = _fos.sys.platform
    _fos.sys.platform = platform
    try:
        return _fos._posix_roots(roots)
    finally:
        _fos.sys.platform = old


def prune_glob_args() -> str:
    """The real ``SearchMixin._search_prune_glob_args`` with injected pure quoting."""
    return _fos.SearchMixin._search_prune_glob_args(_QuoteOnly())


def _result_of(result: Any, warning: str | None) -> dict[str, Any]:
    if result is None:
        return {
            "terminal": None,
            "extra_warning": warning,
        }
    return {
        "terminal": {
            "error": result.error,
            "warning": result.warning,
            "skipped_paths": list(result.skipped_paths),
            "skipped_omitted": result.skipped_omitted,
            "total_count": result.total_count,
        },
        "extra_warning": warning,
    }


def find_exit_verdict(exit_code: int, raw_files: list[str], diagnostics: list[str],
                      fetch_limit: int, order: str) -> dict[str, Any]:
    return _result_of(
        *_fos._find_exit_verdict(exit_code, raw_files, diagnostics, fetch_limit, order))


def evaluate_search_policy(facts: dict[str, Any]) -> dict[str, Any]:
    """Inlined composition of the real leaf helpers (no Python function of this name)."""
    decision = find_exit_verdict(
        facts["exit_code"], facts["raw_files"], facts["find_diagnostics"],
        facts["fetch_limit"], facts["order"])
    terminal, extra_warning = decision["terminal"], decision["extra_warning"]
    if terminal is not None:
        if terminal["error"] is not None:
            return {"kind": FAILED, "error": terminal["error"],
                    "warning": terminal["warning"],
                    "skipped_paths": terminal["skipped_paths"]}
        return {"kind": PARTIAL, "error": None, "warning": terminal["warning"],
                "skipped_paths": terminal["skipped_paths"]}
    exclusions = (macos_exclusions(facts["path"], facts["cwd"], facts["home"], facts["platform"])
                  if facts["broad_root"] else [])
    glob_args = prune_glob_args()
    if exclusions:
        return {"kind": PRUNE, "error": None, "warning": extra_warning,
                "skipped_paths": [], "exclusions": exclusions, "glob_args": glob_args}
    if extra_warning:
        return {"kind": PARTIAL, "error": None, "warning": extra_warning,
                "skipped_paths": [], "exclusions": [], "glob_args": glob_args}
    return {"kind": PROCEED, "error": None, "warning": None,
            "skipped_paths": [], "exclusions": [], "glob_args": glob_args}


def case(
    name: str,
    *,
    path: str = "/work/project",
    cwd: str = "/work",
    home: str = "/Users/alice",
    platform: str = "win32",
    broad_root: bool = False,
    roots: list[str] | None = None,
    exit_code: int = 0,
    raw_files: list[str] | None = None,
    find_diagnostics: list[str] | None = None,
    fetch_limit: int = 50,
    order: str = "discovery",
    output: str = "",
    diagnostics: str | None = None,
    pattern: str = "needle",
    error: str | None = None,
    prune_names: list[str] | None = None,
) -> dict[str, Any]:
    roots = roots if roots is not None else [path]
    raw_files = raw_files if raw_files is not None else []
    find_diagnostics = find_diagnostics if find_diagnostics is not None else []
    prune_names = prune_names if prune_names is not None else [
        ".git", "node_modules", "vendor", "build", "target", "__pycache__", ".archive",
        "NOT_PRUNED", ".Git", ".gitmodules",
    ]
    facts = {
        "path": path,
        "cwd": cwd,
        "home": home,
        "platform": platform,
        "broad_root": broad_root,
        "roots": roots,
        "exit_code": exit_code,
        "raw_files": raw_files,
        "find_diagnostics": find_diagnostics,
        "fetch_limit": fetch_limit,
        "order": order,
        "output": output,
        "diagnostics": diagnostics if diagnostics is not None else output,
        "pattern": pattern,
        "prune_names": prune_names,
        "error": error,
    }

    split = _fos._split_tool_diagnostics(output)
    unreadable = _fos._extract_unreadable_paths(facts["diagnostics"])
    verdict = find_exit_verdict(exit_code, raw_files, find_diagnostics, fetch_limit, order)
    expected = {
        "pruned_dir_names": sorted(n for n in prune_names if n in SEARCH_PRUNE_DIR_NAMES),
        "prune_glob_args": prune_glob_args(),
        "macos_exclusions": macos_exclusions(path, cwd, home, platform),
        "posix_roots": posix_roots(roots, platform),
        "find_literal_path_expressions": _fos._find_literal_path_expressions(roots),
        "hidden_prune_expr": _fos.SearchMixin._hidden_prune_expr(
            [f"'{r}'" for r in roots]),
        "split_tool_diagnostics": {"diagnostics": split[0], "payload": split[1]},
        "is_permission_only_error": _fos._is_permission_only_error(facts["diagnostics"]),
        "extract_unreadable_paths": unreadable,
        "omitted_diagnostic_count": _fos._omitted_diagnostic_count(facts["diagnostics"]),
        "skipped_unreadable_warning": _fos._skipped_unreadable_warning(unreadable),
        "split_find_output": {
            "paths": _fos._split_find_output(output, order)[0],
            "diagnostics": _fos._split_find_output(output, order)[1],
        },
        "find_exit_verdict": verdict,
        "pattern_has_regex_newline": _fos._pattern_has_regex_newline(pattern),
        "is_line_oriented_newline_error": _fos._is_line_oriented_newline_error(error),
        "evaluate": evaluate_search_policy(facts),
    }
    return {"name": name, "facts": facts, "expected": expected}


CASES = [
    case("plain_project"),
    case("prune_names_mixed"),
    case("darwin_posix_root", platform="darwin",
         roots=["/Users/alice/project", "/work"]),
    case("darwin_windows_shaped_root", platform="darwin",
         roots=["C:/Users/alice", "a/b\\c"]),
    case("win32_root", platform="win32", roots=["C:/Users/alice"]),
    case("broad_home_exclusions", platform="darwin", broad_root=True,
         path="/Users/alice", home="/Users/alice"),
    case("broad_users_exclusions", platform="darwin", broad_root=True,
         path="/Users", home="/Users/alice"),
    case("broad_non_ancestor_exclusions", platform="darwin", broad_root=True,
         path="/Users/alice/Desktop", home="/Users/alice"),
    case("broad_non_darwin_exclusions", platform="win32", broad_root=True,
         path="/Users/alice", home="/Users/alice"),
    case("relative_root_exclusions", platform="darwin",
         path="relative/dir", cwd="/work", home="/Users/alice"),
    case("glob_chars_in_roots", roots=["a[1]", "dir*", "q?x", "plain"]),
    case("diagnostics_and_payload", output=(
        "rg: path/x: Permission denied (os error 13)\n"
        "src/app.py:12:needle\n"
        "--\n"
        "src/app.py-11-context line\n")),
    case("permission_only_rg", output=(
        "rg: /a: Permission denied (os error 13)\n"
        "rg: /b: IO error for operation on /b: Permission denied (os error 13)\n")),
    case("permission_only_grep_find", diagnostics=(
        "grep: /c: Permission denied\n"
        "find: '/d': Permission denied\n"
        "find: \u2018/e\u2019: Permission denied\n")),
    case("omitted_diagnostics_tally", diagnostics=(
        "rg: /a: Permission denied (os error 13)\n"
        "rg: ... 5 more diagnostic line(s) omitted\n")),
    case("mixed_non_permission_error", diagnostics=(
        "rg: /a: Permission denied (os error 13)\n"
        "rg: bad glob: unclosed bracket\n")),
    case("find_exit_permission_partial", exit_code=1,
         find_diagnostics=["find: '/a': Permission denied"]),
    case("find_exit_empty_failure", exit_code=1,
         find_diagnostics=["find: invalid expression"]),
    case("find_exit_bounded_sigpipe", exit_code=141, fetch_limit=2,
         raw_files=["a", "b"]),
    case("find_exit_modified_order_error", exit_code=1, order="modified",
         find_diagnostics=["find: invalid expression"]),
    case("find_split_modified", order="modified",
         output="12.5 /work/a\n0.1 /work/b\nfind: /work/c: Permission denied\n"),
    case("regex_newline_plain", pattern="a\\nb"),
    case("regex_newline_escaped", pattern="a\\\\nb"),
    case("line_oriented_error", error="error: literal \"\\n\" is not allowed; use --multiline"),
]


def main() -> None:
    assert 15 <= len(CASES) <= 25, len(CASES)
    assert len({c["name"] for c in CASES}) == len(CASES)
    assert set(SEARCH_PRUNE_DIR_NAMES) >= {
        ".git", "node_modules", "vendor", "build", "target", "__pycache__", ".archive"}
    assert PROTECTED_DIRS == (
        "Desktop", "Documents", "Downloads", "Library", "Movies", "Music", "Pictures")
    assert {c["expected"]["evaluate"]["kind"] for c in CASES} <= set(VERDICT_VOCABULARY)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(_sorted(CASES), indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({len(CASES)} cases)")


if __name__ == "__main__":
    main()
