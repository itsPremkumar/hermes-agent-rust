"""Fixture-freshness check for the auxiliary-task-config Rust parity replay."""

from __future__ import annotations

from pathlib import Path
from unittest.mock import patch

import migration.gen_aux_task_config_fixtures as gen

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "aux_task_config.json"


def test_aux_task_config_fixture_is_reproducible(tmp_path: Path) -> None:
    target = tmp_path / "aux_task_config.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
