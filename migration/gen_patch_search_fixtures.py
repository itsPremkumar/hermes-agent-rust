"""Record `patch` / `search_files` outputs from the pinned Python source of truth.

All inputs are temp files under the OS temp dir; no user state is touched.
Resolution is disabled so ``patch_tool``/``search_tool`` emit the pure
``PatchResult.to_dict()`` / ``SearchResult.to_dict(densify=True)`` shapes (plus
the handler-level ``resolved_path`` / ``_hint`` extras). A shared task_id is
avoided: every case gets a unique one so the patch-failure and repeated-search
counters cannot change the output.

ripgrep's parallel traversal order across *multiple* files is nondeterministic
(observed four different orders in four runs), so every recorded search case
yields at most one matching file; ordering within a file is stable. That is an
honest fidelity limit, not a fabricated fixture.

Run with the pinned test python:
  <test python> migration/gen_patch_search_fixtures.py
"""

from __future__ import annotations

import json
import tempfile
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
import sys

sys.path.insert(0, str(_REPO))

import tools.file_tools as ft
from tools.file_operations_lint import LintMixin
from tools.file_tools import patch_tool, search_tool

OUT = _REPO / "migration" / "fixtures" / "patch_search.json"


def _resolve_off(filepath, task_id, *, entry=False):
    return None


def _no_lsp(self, path, *, pre_content=None, post_content=None, started=None):
    return ""


def _normalizer(root: Path):
    raw = str(root)
    forms = [
        json.dumps(raw)[1:-1],                       # JSON-escaped backslashes
        json.dumps(raw.replace("\\", "/"))[1:-1],    # JSON-escaped forward slashes
        raw,                                         # raw backslashes
        raw.replace("\\", "/"),                      # raw forward slashes
    ]

    def normalize(value: str) -> str:
        for form in sorted(forms, key=len, reverse=True):
            value = value.replace(form, "<TMP>")
        return value

    return normalize


def main() -> None:
    cases = []
    with tempfile.TemporaryDirectory(prefix="hermes_patch_search_fixture_") as td:
        root = Path(td)
        normalize = _normalizer(root)

        with (
            patch.object(ft, "_resolve_or_none", _resolve_off),
            patch.object(LintMixin, "_maybe_lsp_diagnostics", _no_lsp),
        ):
            # ── patch: replace ────────────────────────────────────────────────
            target = root / "replace.txt"
            target.write_text("hello world\nfoo bar\nbaz qux\n", encoding="utf-8", newline="\n")
            expected = patch_tool(
                path=str(target), old_string="world", new_string="there",
                task_id="fixture_patch_replace",
            )
            cases.append({
                "name": "replace", "tool": "patch",
                "args": {"path": str(target), "old_string": "world", "new_string": "there"},
                "files": {"replace.txt": "hello world\nfoo bar\nbaz qux\n"},
                "expected": normalize(expected),
            })

            # ── patch: delete via empty replacement ───────────────────────────
            target = root / "delete.txt"
            target.write_text("keep\nremove me\nkeep2\n", encoding="utf-8", newline="\n")
            expected = patch_tool(
                path=str(target), old_string="remove me\n", new_string="",
                task_id="fixture_patch_delete",
            )
            cases.append({
                "name": "delete", "tool": "patch",
                "args": {"path": str(target), "old_string": "remove me\n", "new_string": ""},
                "files": {"delete.txt": "keep\nremove me\nkeep2\n"},
                "expected": normalize(expected),
            })

            # ── patch: no match ───────────────────────────────────────────────
            target = root / "nomatch.txt"
            target.write_text("alpha beta\ngamma delta\n", encoding="utf-8", newline="\n")
            expected = patch_tool(
                path=str(target), old_string="ZZZnotpresent", new_string="qqq",
                task_id="fixture_patch_nomatch",
            )
            cases.append({
                "name": "no_match", "tool": "patch",
                "args": {"path": str(target), "old_string": "ZZZnotpresent", "new_string": "qqq"},
                "files": {"nomatch.txt": "alpha beta\ngamma delta\n"},
                "expected": normalize(expected),
            })

            # ── patch: ambiguous (two matches, no replace_all) ────────────────
            target = root / "ambiguous.txt"
            target.write_text("foo one foo two\n", encoding="utf-8", newline="\n")
            expected = patch_tool(
                path=str(target), old_string="foo", new_string="bar",
                task_id="fixture_patch_ambiguous",
            )
            cases.append({
                "name": "ambiguous", "tool": "patch",
                "args": {"path": str(target), "old_string": "foo", "new_string": "bar"},
                "files": {"ambiguous.txt": "foo one foo two\n"},
                "expected": normalize(expected),
            })

            # ── patch: replace_all ────────────────────────────────────────────
            target = root / "all.txt"
            target.write_text("foo one foo two\n", encoding="utf-8", newline="\n")
            expected = patch_tool(
                path=str(target), old_string="foo", new_string="bar", replace_all=True,
                task_id="fixture_patch_all",
            )
            cases.append({
                "name": "replace_all", "tool": "patch",
                "args": {"path": str(target), "old_string": "foo", "new_string": "bar", "replace_all": True},
                "files": {"all.txt": "foo one foo two\n"},
                "expected": normalize(expected),
            })

            # ── patch: V4A add file ───────────────────────────────────────────
            created = root / "created.txt"
            v4a = (
                "*** Begin Patch\n"
                f"*** Add File: {created}\n"
                "+line one\n"
                "+line two\n"
                "*** End Patch"
            )
            expected = patch_tool(mode="patch", patch=v4a, task_id="fixture_patch_v4a")
            cases.append({
                "name": "add_file", "tool": "patch",
                "args": {"mode": "patch", "patch": v4a},
                "files": {},
                "expected": normalize(expected),
            })

            # ── search_files: literal (single file) ───────────────────────────
            literal = root / "literal.txt"
            literal.write_text("alpha gamma\nsecond line\n", encoding="utf-8", newline="\n")
            expected = search_tool(
                pattern="gamma", path=str(literal), task_id="fixture_search_literal",
            )
            cases.append({
                "name": "literal", "tool": "search_files",
                "args": {"pattern": "gamma", "path": str(literal)},
                "files": {"literal.txt": "alpha gamma\nsecond line\n"},
                "expected": normalize(expected),
            })

            # ── search_files: regex (single file, ordered lines) ──────────────
            regex = root / "regex.txt"
            regex.write_text("alpha gamma\nbanana\nnothing\n", encoding="utf-8", newline="\n")
            expected = search_tool(
                pattern="a.*a", path=str(regex), task_id="fixture_search_regex",
            )
            cases.append({
                "name": "regex", "tool": "search_files",
                "args": {"pattern": "a.*a", "path": str(regex)},
                "files": {"regex.txt": "alpha gamma\nbanana\nnothing\n"},
                "expected": normalize(expected),
            })

            # ── search_files: case-insensitive (single file) ──────────────────
            ci = root / "ci.txt"
            ci.write_text("ALPHA beta\nalpha again\nomega\n", encoding="utf-8", newline="\n")
            expected = search_tool(
                pattern="(?i)alpha", path=str(ci), task_id="fixture_search_ci",
            )
            cases.append({
                "name": "case_insensitive", "tool": "search_files",
                "args": {"pattern": "(?i)alpha", "path": str(ci)},
                "files": {"ci.txt": "ALPHA beta\nalpha again\nomega\n"},
                "expected": normalize(expected),
            })

            # ── search_files: no matches ──────────────────────────────────────
            nm = root / "nomatchsearch.txt"
            nm.write_text("alpha beta\ngamma delta\n", encoding="utf-8", newline="\n")
            expected = search_tool(
                pattern="ZZZZnotfound", path=str(nm), task_id="fixture_search_nomatch",
            )
            cases.append({
                "name": "no_matches", "tool": "search_files",
                "args": {"pattern": "ZZZZnotfound", "path": str(nm)},
                "files": {"nomatchsearch.txt": "alpha beta\ngamma delta\n"},
                "expected": normalize(expected),
            })

            # ── search_files: multiple files, one hit (deterministic) ─────────
            multi_root = root / "multi_root"
            multi_root.mkdir()
            (multi_root / "needle1.txt").write_text("other text\n", encoding="utf-8", newline="\n")
            (multi_root / "needle2.txt").write_text("other text\n", encoding="utf-8", newline="\n")
            (multi_root / "needle3.txt").write_text(
                "nothing\nunique-needle here\n", encoding="utf-8", newline="\n"
            )
            expected = search_tool(
                pattern="unique-needle", path=str(multi_root),
                task_id="fixture_search_multi",
            )
            cases.append({
                "name": "multiple_files_single_hit", "tool": "search_files",
                "args": {"pattern": "unique-needle", "path": str(multi_root)},
                "files": {
                    "multi_root/needle1.txt": "other text\n",
                    "multi_root/needle2.txt": "other text\n",
                    "multi_root/needle3.txt": "nothing\nunique-needle here\n",
                },
                "expected": normalize(expected),
            })

            # ── search_files: files-only glob (one matching file) ─────────────
            files_root = root / "files_root"
            files_root.mkdir()
            (files_root / "only.log").write_text("ignored\n", encoding="utf-8", newline="\n")
            (files_root / "only.txt").write_text("content\n", encoding="utf-8", newline="\n")
            expected = search_tool(
                pattern="*.txt", target="files", path=str(files_root),
                task_id="fixture_search_files_only",
            )
            cases.append({
                "name": "files_only", "tool": "search_files",
                "args": {"pattern": "*.txt", "target": "files", "path": str(files_root)},
                "files": {
                    "files_root/only.log": "ignored\n",
                    "files_root/only.txt": "content\n",
                },
                "expected": normalize(expected),
            })

    # Store arguments with the same `<TMP>` placeholder as the expected output so
    # both the Rust replay and the Python freshness guard can reseed a fresh root.
    for case in cases:
        case["args"] = {
            key: normalize(value) if isinstance(value, str) else value
            for key, value in case["args"].items()
        }

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
