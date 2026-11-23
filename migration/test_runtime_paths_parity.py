"""Fixture-freshness check for the runtime-path Rust parity replay.

The Rust integration test in
``rust/hermes_providers/tests/runtime_paths_parity.rs`` replays
``migration/fixtures/runtime_paths.json`` byte-for-byte. This test keeps that
file honest against the pinned Python source of truth: ``pm.environments``
(the module the frozen ``hermes_cli/runtime_paths.py`` facade re-exports) and
``hermes_constants._hermes_root_of``. Every impure seam is injected by the
generator, so ``collect()`` is deterministic.
"""

from __future__ import annotations

import json

from gen_runtime_paths_fixtures import OUT, collect


def _recorded() -> dict:
    return json.loads(OUT.read_text(encoding="utf-8"))


def test_fixture_matches_python_source_of_truth() -> None:
    assert collect() == _recorded(), (
        "runtime_paths.json is stale -- regenerate with gen_runtime_paths_fixtures.py"
    )


def test_fixture_shape_counts() -> None:
    data = _recorded()
    counts = {group: len(cases) for group, cases in data.items()}
    assert counts == {
        "platform_default_home": 5,
        "hermes_root": 4,
        "dependency_home_root": 3,
        "install_paths": 3,
        "venv_layout": 6,
    }
    assert sum(counts.values()) == 21
    # Every real path-derivation decision of the frozen facade is covered.
    assert {case["name"] for case in data["platform_default_home"]} == {
        "win-localappdata", "win-appdata-fallback", "win-data-dir-suffix",
        "posix-default", "posix-data-dir-suffix",
    }
    assert {case["name"] for case in data["hermes_root"]} == {
        "no-env-path", "env-path-under-native", "env-path-in-profiles",
        "env-path-custom-root",
    }
    assert {case["name"] for case in data["install_paths"]} == {
        "basic", "trailing-separator", "dot-segment",
    }
    assert {case["name"] for case in data["venv_layout"]} == {
        "win-default", "win-dot-venv", "win-trailing-separator",
        "posix-311", "posix-314", "posix-nested",
    }
