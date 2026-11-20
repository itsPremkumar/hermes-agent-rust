"""Freshness guard for the F8-Plugin catalog / install-state contract fixture.

Re-derives every catalog row from the real bundled manifests through the
generator's own parser and Python sorting, then compares it with the committed
fixture. The Rust replay is ``rust/hermes_backend/tests/plugin_catalog_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_plugin_catalog_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "plugin_catalog.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_sources() -> None:
    """Byte-for-byte fresh against the re-derived catalog and case tables."""
    assert _committed() == gen.build_fixture()


def test_catalog_is_sorted_like_python_catalog() -> None:
    data = _committed()
    catalog = data["expected_catalog"]
    assert data["sort"] == "source"
    assert len(catalog) == len(data["catalog_inputs"]) == 12

    keys = [(row["source"], row["name"]) for row in catalog]
    assert keys == sorted(keys), "catalog rows must be sorted by source, then name"

    # The ten real bundles plus two fixed contract probes.
    assert sum(row["source"].startswith("plugins/") for row in catalog) == 10
    assert sum(row["source"].startswith("synthetic/") for row in catalog) == 2
    by_name = {row["name"]: row for row in catalog}
    assert by_name["probe-context-engine"]["api_version"] == 2
    assert by_name["probe-memory"]["api_version"] == 1


def test_find_by_kind_and_install_cases_are_recorded() -> None:
    data = _committed()
    assert len(data["find_cases"]) == 9
    assert {case["expected"] for case in data["find_cases"]} == {
        "telegram-platform", "probe-context-engine", None
    }
    assert len(data["by_kind_cases"]) == 7
    assert next(c["expected"] for c in data["by_kind_cases"] if c["kind"] == "backend") == [
        "default", "openai", "fal", "web-brave-free", "web-tavily"
    ]
    assert len(data["install_state_cases"]) == 7
    disable_wins = data["install_state_cases"][2]
    assert disable_wins["expected"] == {
        "installed": True, "enabled": False, "disabled": True, "version": "1.0.0"
    }


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
