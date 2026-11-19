"""Record `SKILL.md` frontmatter parse results from the pinned Python source.

Calls the canonical `agent.skill_utils.parse_frontmatter` on literal texts and
writes `migration/fixtures/skill_frontmatter.json`. `expected` is a compact JSON
string (sorted keys, non-ASCII unescaped) so the Rust parity test can compare
byte-for-byte. `activatable` records the pure platform gate against the three
canonical `sys.platform` values via `skill_matches_platform`.

No credentials, network or user state is touched.

Run with the pinned test python:
  <test python> migration/gen_skill_frontmatter_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.skill_utils import parse_frontmatter, skill_matches_platform  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "skill_frontmatter.json"

# 8 literal SKILL.md texts covering the recorded contract cases.
CASES: list[tuple[str, str]] = [
    (
        "valid_minimal",
        "---\nname: pdf\ndescription: Read and edit PDF files.\n---\n# PDF Skill\nBody line.\n",
    ),
    (
        "full_fields",
        "---\n"
        "name: google-workspace\n"
        "description: Manage mail and calendar via the Google Workspace API.\n"
        'version: "1.2.0"\n'
        'author: "Jane Doe (@jane)"\n'
        "license: MIT\n"
        "platforms:\n"
        "  - linux\n"
        "  - macos\n"
        "environments: [docker]\n"
        "requires_apps: [gmail]\n"
        "tags: [productivity, google]\n"
        "category: productivity\n"
        "metadata:\n"
        "  hermes:\n"
        "    tags: [google, workspace]\n"
        "    category: productivity\n"
        "    related_skills: [gmail, gcal]\n"
        "    config:\n"
        '      api_key: "set via .env"\n'
        "---\n"
        "# Workspace\n",
    ),
    (
        "missing_name",
        '---\ndescription: A skill with no declared name.\nversion: "0.1"\n---\nBody.\n',
    ),
    (
        "invalid_yaml",
        '---\nname: broken\ndescription: "unclosed quote\nplatforms: [linux\n---\nBody.\n',
    ),
    (
        "description_colons_quotes",
        '---\nname: quoting\ndescription: "Use when: handling \\"quoted\\" input — café"\n---\nBody.\n',
    ),
    (
        "unicode",
        "---\nname: café-skill\ndescription: \"日本語のスキル — naïve 🚀\"\ntags: [α, β]\n---\n日本語の本文.\n",
    ),
    (
        "no_frontmatter",
        "# Just Markdown\nNo frontmatter here.\n",
    ),
    (
        "bom_padded_fence",
        "\ufeff---\nname: bom\ndescription: BOM tolerance.\n---   \n  Body after padded fence.\n",
    ),
]

_PLATFORMS = ("win32", "darwin", "linux")


def _compact(payload: object) -> str:
    return json.dumps(payload, ensure_ascii=False, separators=(",", ":"), sort_keys=True)


def _activatable(frontmatter: dict) -> dict[str, bool]:
    """The pure gate reads `sys.platform`; pin it per probe, then restore."""
    original = sys.platform
    result: dict[str, bool] = {}
    try:
        for platform in _PLATFORMS:
            sys.platform = platform
            result[platform] = bool(skill_matches_platform(frontmatter))
    finally:
        sys.platform = original
    return result


def main() -> None:
    cases = []
    for name, text in CASES:
        frontmatter, body = parse_frontmatter(text)
        cases.append(
            {
                "name": name,
                "input": text,
                "expected": _compact({"frontmatter": frontmatter, "body": body}),
                "activatable": _activatable(frontmatter),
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
