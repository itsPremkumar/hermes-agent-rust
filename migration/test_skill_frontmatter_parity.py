"""Python-side freshness guard for the native SKILL.md frontmatter fixtures.

Re-runs the pinned parser on every recorded input and checks that both the
`(frontmatter, body)` projection and the pure platform gate still match the
committed fixture. The Rust replay is
`rust/hermes_core/tests/skill_frontmatter_parity.rs`.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

from agent.skill_utils import parse_frontmatter, skill_matches_platform

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "skill_frontmatter.json"


def _compact(payload: object) -> str:
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"), sort_keys=True)


def _activatable(frontmatter: dict) -> dict[str, bool]:
    original = sys.platform
    result: dict[str, bool] = {}
    try:
        for platform in ("win32", "darwin", "linux"):
            sys.platform = platform
            result[platform] = bool(skill_matches_platform(frontmatter))
    finally:
        sys.platform = original
    return result


def test_skill_frontmatter_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert len(cases) == 8

    for case in cases:
        frontmatter, body = parse_frontmatter(case["input"])
        actual = _compact({"frontmatter": frontmatter, "body": body})
        assert actual == case["expected"], case["name"]
        assert _activatable(frontmatter) == case["activatable"], case["name"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
