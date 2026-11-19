"""Python-side freshness guard for the native read_file handler fixtures."""

from __future__ import annotations

import json
import tempfile
from pathlib import Path
from unittest.mock import patch

from tools.file_tools import read_file_tool

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "read_file.json"


def test_read_file_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert len(cases) == 7

    for case in cases:
        with tempfile.TemporaryDirectory(prefix="hermes_read_fresh_") as td:
            root = Path(td)
            target = root / case["rel_path"]
            target.parent.mkdir(parents=True, exist_ok=True)
            if case["content"] is not None:
                target.write_text(case["content"], encoding="utf-8", newline="\n")
            kwargs = {
                "offset": case["offset"],
                "limit": case["limit"],
                "task_id": f"fresh_{case['name']}",
            }
            if case["max_chars"] is None:
                fresh = read_file_tool(str(target), **kwargs)
            else:
                with patch("tools.file_tools._get_max_read_chars", lambda: case["max_chars"]):
                    fresh = read_file_tool(str(target), **kwargs)
            expected = case["expected"]
            if case["content"] is None:
                # Compare all fields except the OS-specific path in `error`.
                got_obj = json.loads(fresh)
                want_obj = json.loads(expected)
                got_obj.pop("error", None)
                want_obj.pop("error", None)
                assert got_obj == want_obj, case["name"]
                assert got_obj.get("not_found") is True
            else:
                assert fresh == expected, case["name"]
