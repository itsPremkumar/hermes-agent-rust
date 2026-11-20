"""Python-side freshness guard for the native skill-catalog fixtures.

Re-runs the pinned ``agent.skill_utils.parse_frontmatter`` over each recorded
literal file list and the verbatim-ported pure catalog helpers (in
``gen_skill_catalog_fixtures``) and checks that the sorted index, category set,
category filter and exact/qualified find results still match
``migration/fixtures/skill_catalog.json``. The Rust replay is
``rust/hermes_core/tests/skill_catalog_parity.rs``.

The four catalog helpers are inlined in the generator (rather than imported
from ``tools.skills_tool``) because that module's import chain requires
``ruamel``; they are copied verbatim with source line citations. This module
imports them so a change to those ports (or to the parser) fails the guard until
the fixture is regenerated.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_HERE))

from gen_skill_catalog_fixtures import (  # noqa: E402
    CASES,
    _categories,
    _entry,
    _find,
    _sort,
)

FIXTURE = _HERE / "fixtures" / "skill_catalog.json"


def test_skill_catalog_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 8 <= len(cases) <= 12
    assert [case["name"] for case in cases] == [case[0] for case in CASES]

    cases_by_name = {case[0]: case for case in CASES}
    for case in cases:
        name = case["name"]
        files = [tuple(pair) for pair in case["files"]]
        recorded_files = [list(f) for f in cases_by_name[name][1]]
        assert [list(f) for f in files] == recorded_files, name

        index = _sort([_entry(path, text) for path, text in files])
        expected = case["expected"]

        assert index == expected["index"], name
        assert _categories(index) == expected["categories"], name
        for category, paths in expected["filtered"].items():
            got_paths = [e["path"] for e in index if e.get("category") == category]
            assert got_paths == paths, (name, category)
        assert set(expected["filtered"]) == set(expected["categories"]), name

        for finding in expected["find"]:
            found = _find(index, finding["query"])
            assert (found["path"] if found is not None else None) == finding["path"], (
                name,
                finding["query"],
            )


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
