"""Python-side freshness guard for the native search-policy fixtures.

Re-runs the real pure helpers imported directly from ``agent.search_policy`` and
``tools.file_operations_search`` over every recorded literal case (cwd/home/
platform and the shell-quoting leaf are injected, as in the generator) and checks
the recorded decisions still match ``migration/fixtures/search_policy.json``.
The composed ``evaluate_search_policy`` wrapper from the generator is re-run too,
so the Rust port's single-call verdict stays pinned.

Freshness only — no crate build, no LLM, no real home, config, network, clock,
filesystem, env, registry or lock read beyond reading the fixture itself.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

import tools.file_operations_search as _fos  # noqa: E402
from agent.search_policy import SEARCH_PRUNE_DIR_NAMES  # noqa: E402
from gen_search_policy_fixtures import (  # noqa: E402
    CASES,
    PROTECTED_DIRS,
    VERDICT_VOCABULARY,
    evaluate_search_policy,
    find_exit_verdict,
    macos_exclusions,
    posix_roots,
    prune_glob_args,
)

FIXTURE = _HERE / "fixtures" / "search_policy.json"

_FACT_KEYS = {
    "path", "cwd", "home", "platform", "broad_root", "roots", "exit_code",
    "raw_files", "find_diagnostics", "fetch_limit", "order", "output",
    "diagnostics", "pattern", "prune_names", "error",
}

_EXPECTED_KEYS = {
    "pruned_dir_names", "prune_glob_args", "macos_exclusions", "posix_roots",
    "find_literal_path_expressions", "hidden_prune_expr", "split_tool_diagnostics",
    "is_permission_only_error", "extract_unreadable_paths", "omitted_diagnostic_count",
    "skipped_unreadable_warning", "split_find_output", "find_exit_verdict",
    "pattern_has_regex_newline", "is_line_oriented_newline_error", "evaluate",
}


def _recompute(facts: dict) -> dict:
    split = _fos._split_tool_diagnostics(facts["output"])
    unreadable = _fos._extract_unreadable_paths(facts["diagnostics"])
    quoted_roots = [f"'{root}'" for root in facts["roots"]]
    return {
        "pruned_dir_names": sorted(
            n for n in facts["prune_names"] if n in SEARCH_PRUNE_DIR_NAMES),
        "prune_glob_args": prune_glob_args(),
        "macos_exclusions": macos_exclusions(
            facts["path"], facts["cwd"], facts["home"], facts["platform"]),
        "posix_roots": posix_roots(facts["roots"], facts["platform"]),
        "find_literal_path_expressions": _fos._find_literal_path_expressions(facts["roots"]),
        "hidden_prune_expr": _fos.SearchMixin._hidden_prune_expr(quoted_roots),
        "split_tool_diagnostics": {"diagnostics": split[0], "payload": split[1]},
        "is_permission_only_error": _fos._is_permission_only_error(facts["diagnostics"]),
        "extract_unreadable_paths": unreadable,
        "omitted_diagnostic_count": _fos._omitted_diagnostic_count(facts["diagnostics"]),
        "skipped_unreadable_warning": _fos._skipped_unreadable_warning(unreadable),
        "split_find_output": {
            "paths": _fos._split_find_output(facts["output"], facts["order"])[0],
            "diagnostics": _fos._split_find_output(facts["output"], facts["order"])[1],
        },
        "find_exit_verdict": find_exit_verdict(
            facts["exit_code"], facts["raw_files"], facts["find_diagnostics"],
            facts["fetch_limit"], facts["order"]),
        "pattern_has_regex_newline": _fos._pattern_has_regex_newline(facts["pattern"]),
        "is_line_oriented_newline_error": _fos._is_line_oriented_newline_error(
            facts["error"]),
        "evaluate": evaluate_search_policy(facts),
    }


def test_search_policy_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    assert [case["name"] for case in cases] == [case["name"] for case in CASES]

    for case, source in zip(cases, CASES):
        name = case["name"]
        assert case["facts"] == source["facts"], name
        assert case["expected"] == source["expected"], name
        assert case["expected"] == _recompute(case["facts"]), name
        assert case["expected"]["evaluate"]["kind"] in VERDICT_VOCABULARY, name


def test_fixture_uses_literal_injected_facts_only() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        assert set(case) == {"name", "facts", "expected"}, case["name"]
        assert set(case["facts"]) == _FACT_KEYS, case["name"]
        assert isinstance(case["facts"]["broad_root"], bool), case["name"]
        assert isinstance(case["facts"]["exit_code"], int), case["name"]
        assert isinstance(case["facts"]["roots"], list), case["name"]
        assert set(case["expected"]) == _EXPECTED_KEYS, case["name"]
        assert isinstance(case["expected"]["posix_roots"], bool), case["name"]
        assert isinstance(case["expected"]["is_permission_only_error"], bool), case["name"]
        assert isinstance(case["expected"]["extract_unreadable_paths"], list), case["name"]


def test_real_helper_rules_are_pinned() -> None:
    """The live Python source keeps the real behaviour the Rust port assumes."""
    assert {"node_modules", "venv", ".git", ".archive", "__pycache__"} <= set(
        SEARCH_PRUNE_DIR_NAMES)
    assert PROTECTED_DIRS == (
        "Desktop", "Documents", "Downloads", "Library", "Movies", "Music", "Pictures")
    assert "--glob '!.git/**'" in prune_glob_args()
    assert "--glob '!**/node_modules/**'" in prune_glob_args()

    assert macos_exclusions("/Users/alice", "/work", "/Users/alice", "darwin") == list(
        PROTECTED_DIRS)
    assert macos_exclusions("/Users/alice", "/work", "/Users/alice", "win32") == []
    assert posix_roots(["/work/project"], "darwin") is True
    assert posix_roots(["C:/Users/alice"], "darwin") is False
    assert _fos._find_literal_path_expressions(["a[1]", "dir*"]) == ["a\\[1\\]", "dir\\*"]

    assert _fos._is_permission_only_error("rg: /a: Permission denied (os error 13)") is True
    assert _fos._is_permission_only_error("rg: bad glob: unclosed bracket") is False
    assert _fos._extract_unreadable_paths("find: '/d': Permission denied") == ["/d"]
    assert _fos._omitted_diagnostic_count(
        "rg: ... 5 more diagnostic line(s) omitted") == 5
    assert _fos._pattern_has_regex_newline("a\\nb") is True
    assert _fos._pattern_has_regex_newline("a\\\\nb") is False
    assert _fos._is_line_oriented_newline_error(
        "error: literal \"\\n\" is not allowed; use --multiline") is True
    assert set(VERDICT_VOCABULARY) == {"proceed", "prune", "partial", "failed"}
