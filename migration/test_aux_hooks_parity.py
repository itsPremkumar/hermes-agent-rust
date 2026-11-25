"""Fixture-freshness checks for the auxiliary-hook Rust parity replays.

Covers both the F3 `hermes_providers::aux_hooks` categories and the additive F4
`hermes_core::aux_hooks` fact/verdict cases in the same pinned fixture.
"""

from __future__ import annotations

import json
from pathlib import Path

import migration.gen_aux_hooks_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "aux_hooks.json"


def test_aux_hooks_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "aux_hooks.json"
    with gen.patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")


def test_core_aux_hooks_fact_shape_is_in_sync() -> None:
    """Every recorded fact key must be allowlisted, and every allowlisted key recorded."""
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))["core_aux_hooks"]
    assert 15 <= len(cases) <= 25
    seen: set[str] = set()
    for case in cases:
        keys = set(case["facts"])
        assert keys <= gen.CORE_FACT_ALLOWLIST, (case["name"], sorted(keys - gen.CORE_FACT_ALLOWLIST))
        seen.update(keys)
    assert seen == gen.CORE_FACT_ALLOWLIST, sorted(gen.CORE_FACT_ALLOWLIST - seen)
