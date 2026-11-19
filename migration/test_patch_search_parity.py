"""Python-side freshness guard for the native patch / search_files fixtures.

Replays every recorded case against the pinned Python handlers in a fresh temp
root and asserts the normalized output is byte-identical to the committed
fixture. The generator's normalization is reused verbatim.
"""

from __future__ import annotations

import json
import tempfile
from pathlib import Path
from unittest.mock import patch

import tools.file_tools as ft
from tools.file_operations_lint import LintMixin
from tools.file_tools import patch_tool, search_tool

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "patch_search.json"


def _resolve_off(filepath, task_id, *, entry=False):
    return None


def _no_lsp(self, path, *, pre_content=None, post_content=None, started=None):
    return ""


def _normalizer(root: Path):
    raw = str(root)
    forms = [
        json.dumps(raw)[1:-1],
        json.dumps(raw.replace("\\", "/"))[1:-1],
        raw,
        raw.replace("\\", "/"),
    ]

    def normalize(value: str) -> str:
        for form in sorted(forms, key=len, reverse=True):
            value = value.replace(form, "<TMP>")
        return value

    return normalize


def _substitute(value, root: Path):
    if isinstance(value, str):
        return value.replace("<TMP>", str(root))
    return value


def test_patch_search_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert len(cases) == 12
    assert sum(c["tool"] == "patch" for c in cases) == 6
    assert sum(c["tool"] == "search_files" for c in cases) == 6

    with tempfile.TemporaryDirectory(prefix="hermes_patch_search_fresh_") as td:
        root = Path(td)
        normalize = _normalizer(root)
        with (
            patch.object(ft, "_resolve_or_none", _resolve_off),
            patch.object(LintMixin, "_maybe_lsp_diagnostics", _no_lsp),
        ):
            for case in cases:
                for relative, content in case["files"].items():
                    target = root / Path(relative)
                    target.parent.mkdir(parents=True, exist_ok=True)
                    target.write_text(content, encoding="utf-8", newline="\n")
                kwargs = {
                    key: _substitute(value, root)
                    for key, value in case["args"].items()
                }
                fresh = (
                    patch_tool(task_id=f"fresh_{case['tool']}_{case['name']}", **kwargs)
                    if case["tool"] == "patch"
                    else search_tool(task_id=f"fresh_{case['tool']}_{case['name']}", **kwargs)
                )
                assert normalize(fresh) == case["expected"], case["name"]


def test_search_cases_are_order_deterministic() -> None:
    """Guard the documented fidelity limit: a recorded search case must have at
    most one matching file, because ripgrep's cross-file traversal order is not
    reproducible byte-for-byte (observed varying over four identical runs)."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    for case in cases:
        if case["tool"] != "search_files":
            continue
        expected = json.loads(case["expected"])
        paths = {match["path"] for match in expected.get("matches", [])}
        paths.update(expected.get("files", []))
        assert len(paths) <= 1, case["name"]
