"""Record deterministic skill-catalog results from the pinned Python helpers.

F8.1/F8-Skill already ported ``SKILL.md`` parsing and the activation gates. This
generator records the *catalog runtime* subset over injected file lists:

* ``build_index``   -> ``tools/skills_tool.py::find_all_skills`` + ``sort_skills``
                       (name / description / category derivation from a scanned
                       SKILL.md, then ``(category or "", name)`` ordering).
* ``find_skill``    -> ``agent/skill_utils.py::parse_qualified_name`` /
                       ``is_valid_namespace`` plus the exact-then-qualified
                       ``plugin:skill`` / ``category:skill`` lookup semantics of
                       ``tools/skills_tool.py::_resolve_plugin_skill``.
* ``filter_by_category`` / ``list_categories`` -> the ``category`` filter and
                       sorted category set in ``tools/skills_tool.py::skills_list``.

The four tiny catalog helpers below are verbatim ports of those functions. They
are inlined (with source line citations) rather than imported because importing
``tools.skills_tool`` pulls in ``hermes_cli.config -> hermes_yaml -> ruamel``,
which is not installed in the fixture environment. Only the parser itself,
``agent.skill_utils.parse_frontmatter``, is imported from the pinned source.
All inputs are literal file lists — no real user home, config, network or clock.

Fixture texts deliberately stay inside the subset where ruamel's YAML parse and
the parser's malformed-YAML line-split fallback agree (plain unquoted scalars),
so they are reproducible with or without ruamel installed.

Run with the pinned test python:
  <test python> migration/gen_skill_catalog_fixtures.py
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from agent.skill_utils import parse_frontmatter  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "skill_catalog.json"

# tools/skills_tool_plugin.py::MAX_NAME_LENGTH / MAX_DESCRIPTION_LENGTH
MAX_NAME_LENGTH = 64
MAX_DESCRIPTION_LENGTH = 1024
# agent/skill_utils.py::_NAMESPACE_RE
_NAMESPACE_RE = re.compile(r"^[a-zA-Z0-9_-]+$")


# ---- verbatim pure helpers (ported from tools/skills_tool.py + skill_utils.py) ----

def _parts(path: str) -> tuple[str, ...]:
    """Pure-path components: ``PurePosixPath(path).parts`` for injected paths."""
    return tuple(p for p in path.replace("\\", "/").split("/") if p and p != ".")


def _category_from_path(path: str) -> str | None:
    """tools/skills_tool.py::_get_category_from_path (lines 172-183) for an
    already-relative path: first component when there are >= 3 components."""
    parts = _parts(path)
    return parts[0] if len(parts) >= 3 else None


def _parent_name(path: str) -> str:
    """``skill_md.parent.name`` for a relative path ending in a file name."""
    parts = _parts(path)
    return parts[-2] if len(parts) >= 2 else ""


def _truncate_description(description: str) -> str:
    """tools/skills_tool_plugin.py::_truncate_description (lines 39-42)."""
    if len(description) <= MAX_DESCRIPTION_LENGTH:
        return description
    return description[: MAX_DESCRIPTION_LENGTH - 3] + "..."


def _entry(path: str, text: str) -> dict:
    """Port of the row built in skills_tool.py::_skill_catalog (lines 253-264)."""
    frontmatter, body = parse_frontmatter(text)
    name = frontmatter.get("name", _parent_name(path))[:MAX_NAME_LENGTH]
    description = frontmatter.get("description", "")
    if not description:  # first non-heading body line (a null value stays null)
        description = next(
            (
                line
                for line in map(str.strip, body.strip().split("\n"))
                if line and not line.startswith("#")
            ),
            description,
        )
    return {
        "name": name,
        "description": _truncate_description(description),
        "category": _category_from_path(path),
        "path": path,
    }


def _sort(entries: list[dict]) -> list[dict]:
    """tools/skills_tool.py::sort_skills (lines 285-287). Python's sort is stable."""
    return sorted(entries, key=lambda s: (s.get("category") or "", s["name"]))


def _categories(entries: list[dict]) -> list[str]:
    """``skills_list`` category set (tools/skills_tool.py line 326)."""
    return sorted({s.get("category") for s in entries if s.get("category")})


def _find(entries: list[dict], query: str) -> dict | None:
    """Exact-name pass, then the pure ``plugin:skill`` / ``category:skill``
    fallback mirroring parse_qualified_name + _resolve_plugin_skill:

    1. first entry whose ``name == query``;
    2. otherwise split ``namespace:bare`` (strip a repeated ``plugin:`` heading),
       require a valid namespace, then match ``bare`` qualified by namespace
       (``plugin`` -> any bare name; ``category`` -> that entry's category).
    """
    exact = next((e for e in entries if e["name"] == query), None)
    if exact is not None:
        return exact
    if ":" not in query:
        return None
    namespace, bare = query.split(":", 1)
    if namespace == "plugin" and ":" in bare:
        namespace, bare = bare.split(":", 1)
    if not _NAMESPACE_RE.match(namespace) or not bare:
        return None
    return next(
        (
            e
            for e in entries
            if e["name"] == bare
            and (namespace == "plugin" or e.get("category") == namespace)
        ),
        None,
    )


# ---- deterministic cases -----------------------------------------------------

LONG_DESC = "x" * 1030  # exercises _truncate_description without YAML quoting

CASES: list[tuple[str, list[tuple[str, str]], list[str]]] = [
    (
        "empty",
        [],
        ["anything", "plugin:missing"],
    ),
    (
        "single_flat_no_category",
        [("pdf/SKILL.md", "---\nname: pdf\ndescription: Read PDFs.\n---\n# Guide\nBody.\n")],
        ["pdf", "plugin:pdf", "productivity:pdf", "missing"],
    ),
    (
        "category_and_name_sort",
        [
            ("zeta/zebra/SKILL.md", "---\nname: zebra\ndescription: Z skill.\n---\n"),
            ("alpha/apple/SKILL.md", "---\nname: apple\ndescription: A skill.\n---\n"),
            ("mid/mango/SKILL.md", "---\nname: mango\ndescription: M skill.\n---\n"),
            ("lonely/SKILL.md", "---\nname: aardvark\ndescription: Flat skill.\n---\n"),
        ],
        ["apple", "mid:mango", "alpha:apple", "zeta:mango", "aardvark"],
    ),
    (
        "name_from_parent_dir",
        [
            (
                "productivity/pdf/SKILL.md",
                "---\ndescription: No declared name.\n---\nBody.\n",
            ),
            (
                "productivity/gcal/SKILL.md",
                "---\nname: google-calendar\ndescription: Calendar.\n---\n",
            ),
        ],
        ["pdf", "productivity:pdf", "google-calendar", "calendar:mismatch"],
    ),
    (
        "description_body_fallback",
        [
            (
                "research/notes/SKILL.md",
                "---\nname: notes\n---\n# Heading\n  First body line.  \n# Next\nsecond.\n",
            )
        ],
        ["notes"],
    ),
    (
        "no_frontmatter",
        [("web/recovery/SKILL.md", "# Just Markdown\nNo frontmatter.\nSecond line.\n")],
        ["recovery", "web:recovery"],
    ),
    (
        "categories_are_sorted_unique",
        [
            ("a/one/SKILL.md", "---\nname: one\ndescription: One.\n---\n"),
            ("a/two/SKILL.md", "---\nname: two\ndescription: Two.\n---\n"),
            ("b/three/SKILL.md", "---\nname: three\ndescription: Three.\n---\n"),
            ("b/four/SKILL.md", "---\nname: four\ndescription: Four.\n---\n"),
        ],
        ["four", "b:four", "a:four", "two"],
    ),
    (
        "exact_first_then_qualified_disambiguates",
        [
            ("x/alpha/SKILL.md", "---\nname: dup\ndescription: First.\n---\n"),
            ("y/alpha/SKILL.md", "---\nname: dup\ndescription: Second.\n---\n"),
        ],
        ["dup", "x:dup", "y:dup", "plugin:dup", "bad.ns:dup", "missing"],
    ),
    (
        "plugin_qualified_forms",
        [
            (
                "productivity/gmail/SKILL.md",
                "---\nname: gmail\ndescription: Mail.\n---\n",
            )
        ],
        [
            "gmail",
            "plugin:gmail",
            "plugin:agent-plugin-x:gmail",
            "productivity:gmail",
            "bad.ns:gmail",
            "other:gmail",
        ],
    ),
    (
        "unicode_names_and_long_description",
        [
            ("tools/big/SKILL.md", f"---\nname: big\ndescription: {LONG_DESC}\n---\n"),
            ("intl/naive/SKILL.md", "---\nname: café\ndescription: 日本語 🚀\n---\n"),
        ],
        ["café", "intl:café", "big", "plugin:big"],
    ),
]


def main() -> None:
    cases = []
    for name, files, queries in CASES:
        index = _sort([_entry(path, text) for path, text in files])
        findings = []
        for query in queries:
            found = _find(index, query)
            findings.append(
                {
                    "query": query,
                    "path": found["path"] if found is not None else None,
                }
            )
        cases.append(
            {
                "name": name,
                "files": [[path, text] for path, text in files],
                "expected": {
                    "index": index,
                    "categories": _categories(index),
                    "filtered": {
                        category: [
                            e["path"] for e in index if e.get("category") == category
                        ]
                        for category in _categories(index)
                    },
                    "find": findings,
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
