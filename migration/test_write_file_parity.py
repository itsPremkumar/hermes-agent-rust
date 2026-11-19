"""Python-side freshness guard for the native write_file handler fixtures."""

from __future__ import annotations

import json
import tempfile
from pathlib import Path
from unittest.mock import patch

import tools.file_tools as ft
from tools.file_operations_lint import LintMixin
from tools.file_tools import write_file_tool

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "write_file.json"


def _resolve_off(filepath, task_id, *, entry=False):
    return None


def _no_lsp(self, path, *, pre_content=None, post_content=None, started=None):
    return ""


def test_write_file_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    deterministic = [c for c in cases if not c.get("expect_error")]
    assert len(deterministic) == 4

    with tempfile.TemporaryDirectory(prefix="hermes_write_fresh_") as td:
        root = Path(td)
        escaped_root = json.dumps(str(root))[1:-1]
        with (
            patch.object(ft, "_resolve_or_none", _resolve_off),
            patch.object(LintMixin, "_maybe_lsp_diagnostics", _no_lsp),
        ):
            for case in deterministic:
                target = root / case["rel_path"]
                if case["pre_content"] is not None:
                    target.parent.mkdir(parents=True, exist_ok=True)
                    target.write_text(case["pre_content"], encoding="utf-8", newline="\n")
                fresh = write_file_tool(
                    str(target), case["content"], task_id="fresh_write_shared"
                )
                fresh = fresh.replace(escaped_root, "<TMP>")
                assert fresh == case["expected"], case["name"]
