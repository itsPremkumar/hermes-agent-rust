"""Freshness gate for the F6-RPC-K golden fixtures.

Rebuilds every payload from the pinned Python contracts and diffs it against
the committed file. A Python wire change without a regenerated fixture fails
here (and the Rust byte-identity tests in `rpc_batch_k_parity.rs` fail too).
"""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_REPO / "migration"))

from gen_rpc_batch_k_fixtures import FIXTURE, IMPLEMENTED_METHODS  # noqa: E402

_OUT = _REPO / "migration" / "fixtures" / "contracts"


def _fresh_fixtures() -> dict[str, str]:
    """Rebuild fixtures in a clean interpreter.

    Several other generators stub modules (e.g. ``gateway.status``) at import time.
    Computing fixtures in this test process would inherit that pollution when pytest
    collects the whole suite, so use a fresh subprocess. The result is written to a
    temp file because some imported module redirects ``sys.stdout``.
    """
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        target = Path(tmp) / "fresh.json"
        code = (
            "import json,sys,os;sys.path.insert(0," + repr(str(_REPO)) + ");"
            "sys.path.insert(0," + repr(str(_REPO / 'migration')) + ");"
            "import gen_rpc_batch_k_fixtures as g;"
            "open(os.environ['_RPCK_OUT'],'w',encoding='utf-8').write("
            "json.dumps(g.build_fixtures(),ensure_ascii=False))"
        )
        env = dict(os.environ, PYTHONIOENCODING="utf-8", _RPCK_OUT=str(target))
        proc = subprocess.run(
            [sys.executable, "-c", code], capture_output=True, text=True,
            encoding="utf-8", env=env, cwd=str(_REPO), check=False,
        )
        assert proc.returncode == 0, proc.stderr
        return json.loads(target.read_text(encoding="utf-8"))


_FIXTURES = _fresh_fixtures()


@pytest.mark.parametrize("name", sorted(_FIXTURES))
def test_rpc_batch_k_fixture_is_fresh(name: str) -> None:
    expected = _FIXTURES[name]
    actual = (_OUT / name).read_text(encoding="utf-8")
    assert actual == expected, f"{name} is stale — run gen_rpc_batch_k_fixtures.py"


def test_every_implemented_method_name_is_in_the_pinned_catalog() -> None:
    from tui_gateway.contracts.registry import METHODS

    assert len(IMPLEMENTED_METHODS) == 12
    assert len(set(IMPLEMENTED_METHODS)) == len(IMPLEMENTED_METHODS)
    for name in IMPLEMENTED_METHODS:
        assert name in METHODS, f"{name} is not a pinned contract method"


def test_fixture_keys_are_exactly_the_implemented_methods() -> None:
    payloads = json.loads(_FIXTURES[FIXTURE])
    assert set(payloads) == set(IMPLEMENTED_METHODS)
    assert len(payloads) == len(IMPLEMENTED_METHODS)


def test_every_payload_validates_against_its_pydantic_result_model() -> None:
    from tui_gateway.contracts.registry import METHODS

    payloads = json.loads(_FIXTURES[FIXTURE])
    for name, payload in payloads.items():
        METHODS[name].result.model_validate(payload)
