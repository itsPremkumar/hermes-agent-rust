"""Fixture-freshness check for the turn-loop phase parity replay (F4-Loop A+C).

Re-runs the generator against the pinned Python in an isolated temp
HERMES_HOME and asserts the recorded fixture is byte-equal, so the Rust
replay in ``rust/hermes_backend/tests/turn_loop_phases_parity.rs`` stays
honest when the phase modules change.
"""

from __future__ import annotations

import os
import tempfile
from pathlib import Path
from unittest.mock import patch

# Temp home before the generator (and through it the hermes modules) imports.
_tmp = tempfile.mkdtemp(prefix="hermes-turn-loop-phases-test-")
os.environ.setdefault("HERMES_HOME", _tmp)
os.environ.setdefault("HERMES_RUNTIME_DIR", os.path.join(_tmp, "runtime"))

import migration.gen_turn_loop_phases_fixtures as gen  # noqa: E402

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "turn_loop_phases.json"


def test_turn_loop_phases_fixture_is_reproducible(tmp_path: Path) -> None:
    # Sibling fixture generators also pin HERMES_HOME at import time; pytest
    # imports every test module before running any, so the last import wins.
    # Re-pin this generator's throwaway home before re-recording, otherwise
    # the fixture embeds a sibling's home and drifts in the full-suite run.
    os.environ["HERMES_HOME"] = gen._TMP
    os.environ["HERMES_RUNTIME_DIR"] = os.path.join(gen._TMP, "runtime")
    target = tmp_path / "turn_loop_phases.json"
    with patch.object(gen, "OUT", target):
        gen.main()
    assert target.read_text(encoding="utf-8") == FIXTURE.read_text(encoding="utf-8")
