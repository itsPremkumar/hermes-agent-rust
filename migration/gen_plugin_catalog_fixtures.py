"""Record the F8-Plugin catalog index / install-state contract from the pinned
Python bundled manifests plus Python's own sorting semantics.

This is a **read-only** generator: it never installs, enables, loads or executes a
plugin, and it touches no user state. It reuses the real bundled manifest parser
from ``gen_plugin_manifests.py`` so the two host-skeleton fixtures agree, derives
one catalog row per recorded manifest (`name`, `kind`, `version`, `api_version`,
`source`), adds two fixed synthetic contract probes (to exercise `api_version`
and otherwise-unseen kinds), then sorts with Python's ``sorted`` semantics.

Writes ``migration/fixtures/plugin_catalog.json``. Its Rust replay is
``rust/hermes_backend/tests/plugin_catalog_parity.rs``; the freshness guard is
``migration/test_plugin_catalog_parity.py``.

Run with the pinned test python:
  <test python> migration/gen_plugin_catalog_fixtures.py
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import gen_plugin_manifests as gm

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "plugin_catalog.json"

# Fixed, machine-independent probes. `api_version` is a string exactly as the
# literal-YAML subset records it; kinds cover what the ten real bundles lack.
PROBES: tuple[dict[str, Any], ...] = (
    {
        "name": "probe-context-engine",
        "kind": "context-engine",
        "version": "2.1.0",
        "api_version": "2",
        "source": "synthetic/context_engine/plugin.yaml",
    },
    {
        "name": "probe-memory",
        "kind": "memory",
        "version": "1.2.0",
        "api_version": "1",
        "source": "synthetic/memory/plugin.yaml",
    },
)


def input_row(fields: dict[str, Any], source: str) -> dict[str, Any]:
    """One catalog input from a manifest's parsed fields + its path-derived key."""
    return {
        "name": fields.get("name") or "",
        "kind": fields.get("kind") or "standalone",
        "version": fields.get("version") or "",
        "api_version": fields.get("api_version"),  # string or None, as recorded
        "source": source,
    }


def python_build_catalog(inputs: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Python model of Rust `build_catalog`: skip malformed rows, sort by source.

    Mirrors ``load_catalog``'s "malformed entries are skipped" rule and its
    file-name ordering (here the path-derived ``source``), with ``name`` as a
    stable tiebreak.
    """
    rows: list[dict[str, Any]] = []
    for item in inputs:
        name = str(item.get("name") or "").strip()
        version = str(item.get("version") or "")
        if not name or not version:
            continue
        api = item.get("api_version")
        try:
            api_version = int(api) if api not in (None, "") else None
        except (TypeError, ValueError):
            continue
        rows.append(
            {
                "name": name,
                "kind": str(item.get("kind") or "standalone"),
                "version": version,
                "api_version": api_version,
                "source": str(item.get("source") or ""),
            }
        )
    rows.sort(key=lambda row: (row["source"], row["name"]))
    return rows


def catalog_inputs() -> list[dict[str, Any]]:
    """Real bundled manifests (re-parsed from source) followed by fixed probes."""
    rows: list[dict[str, Any]] = []
    for rel_path in gm.SELECTED:
        raw = (gm._REPO / rel_path).read_text(encoding="utf-8")
        rows.append(input_row(gm.parse_yaml_subset(raw), rel_path))
    rows.extend(dict(probe) for probe in PROBES)
    return rows


def build_find_cases(catalog: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Exact + path/kind/version-qualified lookups, plus two negative cases."""
    entry = next(row for row in catalog if row["name"] == "telegram-platform")
    probe = next(row for row in catalog if row["name"] == "probe-context-engine")
    source = entry["source"]
    cases: list[tuple[str, str | None]] = [
        (entry["name"], entry["name"]),  # exact bare name
        (source, entry["name"]),  # exact path-derived key
        (f"{entry['kind']}/{entry['name']}", entry["name"]),  # kind/name
        (f"{entry['name']}@{entry['version']}", entry["name"]),  # name@version
        (f"{source}@{entry['version']}", entry["name"]),  # source@version
        (
            f"{entry['kind']}/{entry['name']}@{entry['version']}",
            entry["name"],
        ),  # kind/name@version
        (f"{entry['name']}@9.9.9", None),  # wrong version pin
        ("does-not-exist", None),  # no such plugin
        (
            f"{probe['kind']}/{probe['name']}@{probe['version']}",
            probe["name"],
        ),  # api_version probe via qualified form
    ]
    return [{"query": query, "expected": expected} for query, expected in cases]


def build_by_kind_cases(catalog: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Expected names per kind, in catalog (source) order."""
    kinds = (
        "model-provider",
        "platform",
        "backend",
        "standalone",
        "memory",
        "context-engine",
        "cron-provider",
    )
    return [
        {"kind": kind, "expected": [row["name"] for row in catalog if row["kind"] == kind]}
        for kind in kinds
    ]


def _state(
    installed: bool, enabled: bool, disabled: bool, version: str
) -> dict[str, Any]:
    return {
        "installed": installed,
        "enabled": enabled,
        "disabled": disabled,
        "version": version,
    }


def _record(name: str, **fields: Any) -> dict[str, Any]:
    return {"name": name, **fields}


def build_install_state_cases() -> list[dict[str, Any]]:
    """Install-state facts are injected records only — no home/filesystem."""
    cases = [
        {"name": "telegram-platform", "installed": [],
         "expected": _state(False, False, False, "")},
        {"name": "telegram-platform",
         "installed": [_record("telegram-platform", enabled=True, disabled=False, version="1.0.0")],
         "expected": _state(True, True, False, "1.0.0")},
        {"name": "telegram-platform",
         "installed": [_record("telegram-platform", enabled=True, disabled=True, version="1.0.0")],
         "expected": _state(True, False, True, "1.0.0")},  # disable wins
        {"name": "gemini-provider",
         "installed": [_record("gemini-provider", enabled=False, disabled=False, version="1.0.0")],
         "expected": _state(True, False, False, "1.0.0")},
        {"name": "gemini-provider",
         "installed": [_record("gemini-provider", enabled=False, version="1.0.0"),
                       _record("gemini-provider", enabled=True, disabled=False, version="2.1.0")],
         "expected": _state(True, True, False, "2.1.0")},  # last record wins
        {"name": "discord-platform",
         "installed": [_record("telegram-platform", enabled=True, version="1.0.0")],
         "expected": _state(False, False, False, "")},  # only a different name
        {"name": "web-tavily",
         "installed": [_record("web-tavily", enabled=True)],
         "expected": _state(True, True, False, "")},  # missing version -> empty
    ]
    return cases


def build_fixture() -> dict[str, Any]:
    inputs = catalog_inputs()
    catalog = python_build_catalog(inputs)
    return {
        "schema": "hermes-plugin-catalog-v1",
        "sort": "source",
        "catalog_inputs": inputs,
        "expected_catalog": catalog,
        "find_cases": build_find_cases(catalog),
        "by_kind_cases": build_by_kind_cases(catalog),
        "install_state_cases": build_install_state_cases(),
    }


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(
        f"wrote {OUT}: {len(fixture['catalog_inputs'])} inputs, "
        f"{len(fixture['expected_catalog'])} catalog rows, "
        f"{len(fixture['find_cases'])} find cases, "
        f"{len(fixture['by_kind_cases'])} by-kind cases, "
        f"{len(fixture['install_state_cases'])} install-state cases"
    )


if __name__ == "__main__":
    main()
