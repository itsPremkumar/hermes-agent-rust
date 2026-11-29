"""Python-side freshness guard for the native Kanban store / dispatcher fixtures.

Re-runs every recorded create / transition / ownership / dispatch / subscription / lineage /
redaction scenario against the pinned Python helpers on every invocation and checks the committed
fixture still matches. The Rust replay lives in
`rust/hermes_backend/tests/gateway_kanban_parity.rs`.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

FIXTURE = _HERE / "fixtures" / "gateway_kanban.json"
COUNTS = {
    "create": 7,
    "transition": 16,
    "ownership": 10,
    "dispatch": 5,
    "subscription": 9,
    "lineage": 7,
    "redaction": 6,
}


def _fresh_cases() -> list[dict]:
    """Run the generator in a fresh subprocess so its light stubs cannot poison this process."""
    import os
    import subprocess

    code = (
        "import json,sys;sys.path.insert(0," + repr(str(_HERE)) + ");"
        "import gen_gateway_kanban_fixtures as g;"
        "print(json.dumps(g.build_cases(),ensure_ascii=False))"
    )
    env = dict(os.environ, PYTHONIOENCODING="utf-8")
    proc = subprocess.run(
        [sys.executable, "-c", code],
        capture_output=True,
        text=True,
        encoding="utf-8",
        env=env,
        cwd=str(_HERE.parent),
        check=False,
    )
    assert proc.returncode == 0, proc.stderr
    return json.loads(proc.stdout)


def test_gateway_kanban_fixture_matches_python_source() -> None:
    cases = json.loads(FIXTURE.read_text(encoding="utf-8"))
    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    assert counts == COUNTS, counts
    assert len(cases) == sum(COUNTS.values()) == 60

    fresh = _fresh_cases()
    assert len(fresh) == len(cases) == 60
    by_name = {case["name"]: case for case in fresh}
    assert len(by_name) == len(cases)

    for recorded in cases:
        name = recorded["name"]
        assert name in by_name, f"{name} disappeared from the generator"
        assert by_name[name] == recorded, (
            f"{name} no longer matches the pinned Python source; re-run "
            f"gen_gateway_kanban_fixtures.py and commit the refreshed fixture"
        )


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
