"""Freshness gate for the F6-RPC-A golden fixtures.

Rebuilds every payload from the pinned Python contracts and diffs it against
the committed file. A Python wire change without a regenerated fixture fails
here (and the Rust byte-identity tests in `rpc_session_parity.rs` fail too).
"""

from __future__ import annotations

import sys
from pathlib import Path

import pytest

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))
sys.path.insert(0, str(_REPO / "migration"))

from gen_rpc_session_fixtures import OUT, build_fixtures  # noqa: E402

_FIXTURES = build_fixtures()


@pytest.mark.parametrize("name", sorted(_FIXTURES))
def test_session_fixture_is_fresh(name: str) -> None:
    expected = _FIXTURES[name]
    actual = (OUT / name).read_text(encoding="utf-8")
    assert actual == expected, f"{name} is stale — run gen_rpc_session_fixtures.py"


def test_every_implemented_method_name_is_in_the_pinned_catalog() -> None:
    from tui_gateway.contracts.registry import METHODS

    from gen_rpc_session_fixtures import IMPLEMENTED_METHODS

    assert len(IMPLEMENTED_METHODS) == 5
    for name in IMPLEMENTED_METHODS:
        assert name in METHODS, f"{name} is not a pinned contract method"
