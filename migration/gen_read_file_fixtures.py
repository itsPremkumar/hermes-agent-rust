"""Record `read_file` tool outputs from the pinned Python source of truth.

All inputs are temp files under the OS temp dir; no user state is touched.
Each case uses a unique task_id so the dedup counters cannot affect output.
Writes migration/fixtures/read_file.json.

Run with the pinned test python:
  <test python> migration/gen_read_file_fixtures.py
"""

from __future__ import annotations

import json
import tempfile
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
import sys

sys.path.insert(0, str(_REPO))

from tools.file_tools import read_file_tool

OUT = _REPO / "migration" / "fixtures" / "read_file.json"


def main() -> None:
    cases = []
    with tempfile.TemporaryDirectory(prefix="hermes_read_fixture_") as td:
        root = Path(td)

        def add(name, content, offset=1, limit=2000, *, max_chars=None):
            base = root
            if content is None:
                base = root / "empty_dir"
                base.mkdir(exist_ok=True)
            path = base / f"{name}.txt"
            if content is not None:
                path.write_text(content, encoding="utf-8", newline="\n")
            kwargs = {"offset": offset, "limit": limit, "task_id": f"fixture_{name}_{offset}_{limit}"}
            if max_chars is None:
                result = read_file_tool(str(path), **kwargs)
            else:
                with patch("tools.file_tools._get_max_read_chars", lambda: max_chars):
                    result = read_file_tool(str(path), **kwargs)
            expected = result
            if content is None:
                # Make the missing-file path portable: Rust recreates the same
                # layout in its own temp directory.
                # The result is a JSON *string*, so path separators are escaped.
                escaped_root = json.dumps(str(root))[1:-1]
                expected = expected.replace(escaped_root, "<TMP>")
            cases.append({
                "name": name,
                "rel_path": f"{name}.txt" if content is not None else f"empty_dir/{name}.txt",
                "content": content,
                "offset": offset,
                "limit": limit,
                "max_chars": max_chars,
                "expected": expected,
            })

        add("plain", "alpha\nbeta\ngamma\n")
        add("paged", "one\ntwo\nthree\nfour\nfive\n", offset=2, limit=2)
        add("blank", "a\n\n   \nb\n")
        add("empty", "")
        add("unicode", "café — 日本語 🚀\nsecond\n")
        add("truncated", "".join(f"line{i:03d}: " + "x" * 60 + "\n" for i in range(1, 60)), max_chars=300)
        add("missing", None)

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(cases, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
