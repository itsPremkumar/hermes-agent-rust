"""Python-side freshness guard for the native auxiliary-accounting fixtures.

Re-runs every recorded scenario against the pinned Python ``agent.aux_accounting``
functions on every invocation and checks the committed fixture still matches.
The generator installs lazy-import stubs at import time, so it is driven in a
fresh subprocess to avoid poisoning this pytest process's ``sys.modules`` (and
to keep Unicode output byte-stable on Windows). The Rust replay lives in
``rust/hermes_core/tests/aux_accounting_parity.rs``.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))

FIXTURE = _HERE / "fixtures" / "aux_accounting.json"


def _fresh_bytes(target: Path) -> str:
    code = (
        "import sys,pathlib;sys.path.insert(0," + repr(str(_HERE)) + ");"
        "import gen_aux_accounting_fixtures as g;"
        "g.OUT=pathlib.Path(sys.argv[1]);g.main()"
    )
    env = dict(os.environ, PYTHONIOENCODING="utf-8")
    proc = subprocess.run(
        [sys.executable, "-c", code, str(target)],
        capture_output=True,
        text=True,
        encoding="utf-8",
        env=env,
        cwd=str(_HERE.parent),
        check=False,
    )
    assert proc.returncode == 0, proc.stderr
    return target.read_text(encoding="utf-8")


def test_aux_accounting_fixture_matches_python_source(tmp_path: Path) -> None:
    target = tmp_path / "aux_accounting.json"
    assert _fresh_bytes(target) == FIXTURE.read_text(encoding="utf-8")


def test_aux_accounting_fixture_shape() -> None:
    import json

    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert 15 <= len(cases) <= 25
    names = {case["name"] for case in cases}
    assert len(names) == len(cases)
    for case in cases:
        verdict = case["expected"]["verdict"]
        assert set(verdict) == {"set", "reset", "record"}
        assert verdict["reset"] in {"reset", "clear"}
        assert verdict["record"]["action"] in {"noop", "recorded"}
    assert any(c["expected"]["verdict"]["set"]["state"] == "cleared" for c in cases)
    assert any(c["expected"]["verdict"]["record"]["action"] == "noop" for c in cases)
    assert any(
        c["expected"]["verdict"]["record"].get("path") == "session_db" for c in cases
    )
