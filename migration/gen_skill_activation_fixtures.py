"""Record deterministic skill activation-gate verdicts from the pinned Python.

F8.1 ported the *parse* step and the pure ``platforms:`` gate
(``agent.skill_utils.skill_matches_platform*``). This generator records the
remaining offer-time gates that were left out:

* ``environments:``  -> ``agent.skill_utils.skill_matches_environment``
* ``requires_apps:`` -> ``agent.skill_utils.skill_matches_apps``

Both Python functions consult live facts (``os.getenv`` / ``is_container()`` /
filesystem probes for environments, and the ``hermes_platform`` declaration
registry plus ``availability()`` for apps). To keep the fixture deterministic
we inject those facts by patching exactly the seams the Python functions read;
the functions themselves run unmodified against the pinned source. This makes
the recorded verdicts a faithful contract while never touching real env vars,
config or the declaration registry.

The three gates are combined with AND, matching the offer-time filter in
``agent/skill_commands.py`` (``skill_matches_platform and skill_matches_environment
and skill_matches_apps``). Within a gate, platforms and environments are OR
(any declared tag passes); apps are AND (every declared app must be available).

No credentials, network or user state is touched.

Run with the pinned test python:
  <test python> migration/gen_skill_activation_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.skill_utils as skill_utils  # noqa: E402
import hermes_platform  # noqa: E402
from hermes_platform import declaration  # noqa: E402
from hermes_platform.resolver import availability as availability_mod  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "skill_activation.json"

# The three built-in ``_ENV_DETECTORS`` in agent/skill_utils.py. Python fails
# OPEN for any other tag (an unknown environment -> True), and so do we.
_KNOWN_ENV_TAGS = frozenset({"kanban", "docker", "s6"})

# (name, frontmatter, injected platform, injected active env tags, injected app)
# The injected app is a single available/offerable app name ("" = none), which
# is the same shape the Rust ``is_activated`` fact takes.
CASES: list[tuple[str, dict, str, list[str], str]] = [
    ("no_gates", {}, "win32", [], ""),
    ("platform_or_match", {"platforms": ["macos", "windows"]}, "win32", [], ""),
    ("platform_mismatch", {"platforms": ["macos", "linux"]}, "win32", [], ""),
    ("env_present", {"environments": ["docker"]}, "win32", ["docker"], ""),
    ("env_absent", {"environments": ["docker"]}, "win32", [], ""),
    ("env_unknown_fails_open", {"environments": ["vault"]}, "win32", [], ""),
    ("app_match", {"requires_apps": ["gmail"]}, "win32", [], "gmail"),
    ("app_and_mismatch", {"requires_apps": ["gmail", "drive"]}, "win32", [], "gmail"),
    (
        "combined_all_pass",
        {"platforms": "windows", "environments": ["docker"], "requires_apps": ["gmail"]},
        "win32",
        ["docker"],
        "gmail",
    ),
    (
        "combined_app_blocks",
        {"platforms": ["windows"], "environments": ["docker"], "requires_apps": ["drive"]},
        "win32",
        ["docker"],
        "gmail",
    ),
]


def _detect_environment_with(active: set[str]):
    """Inject detector verdicts; mirror Python's unknown-tag fail-open."""

    def detect(tag: str) -> bool:
        return tag in active if tag in _KNOWN_ENV_TAGS else True

    return detect


def _platform_gate(frontmatter: dict, platform: str) -> bool:
    original = sys.platform
    try:
        sys.platform = platform
        return bool(skill_utils.skill_matches_platform(frontmatter))
    finally:
        sys.platform = original


def _environment_gate(frontmatter: dict, env_keys: list[str]) -> bool:
    active = {str(tag).lower().strip() for tag in env_keys}
    with patch.object(
        skill_utils, "_detect_environment", side_effect=_detect_environment_with(active)
    ):
        return bool(skill_utils.skill_matches_environment(frontmatter))


def _apps_gate(frontmatter: dict, app: str) -> bool:
    available = app.strip()

    def lookup(name: str):
        return SimpleNamespace(app=name) if name == available else None

    with (
        patch.object(declaration, "lookup", side_effect=lookup),
        patch.object(
            availability_mod,
            "availability",
            return_value=SimpleNamespace(offerable=True),
        ),
    ):
        return bool(skill_utils.skill_matches_apps(frontmatter))


def main() -> None:
    cases = []
    for name, frontmatter, platform, env_keys, app in CASES:
        platform_gate = _platform_gate(frontmatter, platform)
        environment_gate = _environment_gate(frontmatter, env_keys)
        apps_gate = _apps_gate(frontmatter, app)
        cases.append(
            {
                "name": name,
                "frontmatter": frontmatter,
                "platform": platform,
                "env_keys": env_keys,
                "app": app,
                "expected": {
                    "platform": platform_gate,
                    "environment": environment_gate,
                    "apps": apps_gate,
                    "all": platform_gate and environment_gate and apps_gate,
                },
            }
        )

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
