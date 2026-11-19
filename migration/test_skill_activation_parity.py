"""Python-side freshness guard for the native skill activation-gate fixtures.

Re-runs the pinned `agent.skill_utils` offer-time gates on every recorded case
with the same injected facts the generator used, and checks that each verdict
(and their AND combination) still matches `migration/fixtures/skill_activation.json`.
The Rust replay is `rust/hermes_core/tests/skill_activation_parity.rs`.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import agent.skill_utils as skill_utils
from hermes_platform import declaration
from hermes_platform.resolver import availability as availability_mod

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "skill_activation.json"

# The three built-in detectors in agent/skill_utils; Python fails OPEN for any
# other environment tag.
_KNOWN_ENV_TAGS = frozenset({"kanban", "docker", "s6"})


def _platform_gate(frontmatter: dict, platform: str) -> bool:
    original = sys.platform
    try:
        sys.platform = platform
        return bool(skill_utils.skill_matches_platform(frontmatter))
    finally:
        sys.platform = original


def _environment_gate(frontmatter: dict, env_keys: list[str]) -> bool:
    active = {str(tag).lower().strip() for tag in env_keys}

    def detect(tag: str) -> bool:
        return tag in active if tag in _KNOWN_ENV_TAGS else True

    with patch.object(skill_utils, "_detect_environment", side_effect=detect):
        return bool(skill_utils.skill_matches_environment(frontmatter))


def _apps_gate(frontmatter: dict, app: str) -> bool:
    available = app.strip()

    def lookup(name: str):
        return SimpleNamespace(app=name) if name == available else None

    with (
        patch.object(declaration, "lookup", side_effect=lookup),
        patch.object(
            availability_mod, "availability", return_value=SimpleNamespace(offerable=True)
        ),
    ):
        return bool(skill_utils.skill_matches_apps(frontmatter))


def test_skill_activation_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 8 <= len(cases) <= 10

    for case in cases:
        frontmatter = case["frontmatter"]
        platform = _platform_gate(frontmatter, case["platform"])
        environment = _environment_gate(frontmatter, case["env_keys"])
        apps = _apps_gate(frontmatter, case["app"])
        expected = case["expected"]
        assert platform == expected["platform"], case["name"]
        assert environment == expected["environment"], case["name"]
        assert apps == expected["apps"], case["name"]
        assert (
            platform and environment and apps
        ) == expected["all"], case["name"]


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
