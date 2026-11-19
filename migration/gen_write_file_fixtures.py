"""Record `write_file` tool outputs from the pinned Python source of truth.

All inputs are temp files under the OS temp dir; no user state is touched.
A single task_id is shared across cases (the Python file-ops setup is expensive)
and path resolution is disabled so ``write_file_tool`` emits the pure
``WriteResult.to_dict()`` shape the native handler implements — without the
``resolved_path`` / ``files_modified`` extras the real handler adds on success.

The two refusal cases (path escape, oversized content) have no Python
equivalent: Python has no workspace-root guard and no write-size cap. They are
recorded as ``expect_error`` metadata for the native-side guard tests only.

Run with the pinned test python:
  <test python> migration/gen_write_file_fixtures.py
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
from tools.file_tools import write_file_tool

OUT = _REPO / "migration" / "fixtures" / "write_file.json"
TASK_ID = "fixture_write_shared"
# Keep in sync with MAX_READ_BYTES in rust/hermes_backend/src/tools.rs.
WRITE_CAP_BYTES = 1_000_000


def _resolve_off(filepath, task_id, *, entry=False):
    return None


def _no_lsp(self, path, *, pre_content=None, post_content=None, started=None):
    return ""


def main() -> None:
    cases = []
    with tempfile.TemporaryDirectory(prefix="hermes_write_fixture_") as td:
        root = Path(td)
        escaped_root = json.dumps(str(root))[1:-1]

        def add(name, rel_path, content, *, pre_content=None):
            target = root / rel_path
            if pre_content is not None:
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(pre_content, encoding="utf-8", newline="\n")
            expected = write_file_tool(str(target), content, task_id=TASK_ID)
            # The result is a JSON *string*, so path separators are escaped.
            expected = expected.replace(escaped_root, "<TMP>")
            cases.append({
                "name": name,
                "rel_path": rel_path,
                "pre_content": pre_content,
                "content": content,
                "expected": expected,
            })

        with (
            patch.object(ft, "_resolve_or_none", _resolve_off),
            patch.object(LintMixin, "_maybe_lsp_diagnostics", _no_lsp),
        ):
            add("create_new", "fresh.txt", "hello world\n")
            add("overwrite_existing", "existing.txt", "brand new content\n",
                pre_content="old content\n")
            add("create_nested_dirs", "nested/a/b/c/deep.txt", "deep\n")
            add("unicode", "unicode.txt", "café — 日本語 🚀\nsecond\n")

            # Native-only refusal: Python has no workspace-root guard, so no
            # Python output exists to record. The Rust test asserts an Err.
            cases.append({
                "name": "path_escape",
                "rel_path": "../escaped.txt",
                "pre_content": None,
                "content": "nope\n",
                "expected": None,
                "expect_error": True,
                "note": "Rust-only allowed_root guard; Python write_file_tool has no equivalent refusal.",
            })
            # Native-only refusal: Python has no write-size cap. The Rust test
            # expands content to WRITE_CAP_BYTES + 1 and asserts an Err.
            cases.append({
                "name": "oversized",
                "rel_path": "big.txt",
                "pre_content": None,
                "content": None,
                "content_len": WRITE_CAP_BYTES + 1,
                "expected": None,
                "expect_error": True,
                "note": "Rust-only bounded write cap (reuses MAX_READ_BYTES); Python has no write-size cap.",
            })

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
