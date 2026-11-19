"""Freshness guard for the generated dashboard route catalog.

Re-extracts the dashboard HTTP/websocket route surface from the pinned Python
(``hermes_cli/web_routers`` as mounted by ``web_server``) and asserts the
committed fixture bytes are unchanged, so a Python-side route change cannot
drift the Rust catalog silently.
"""

from __future__ import annotations

import importlib
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
REPO = MIGRATION.parent


def test_dashboard_routes_freshness() -> None:
    module = importlib.import_module("gen_dashboard_routes")
    fixture = MIGRATION / "fixtures" / "dashboard_routes.json"
    before = fixture.read_bytes()
    # Never rewrite the generated .rs here: cargo fmt reformats it, so
    # regenerating unformatted text would break the next gate's fmt --check.
    module.main(write_rust=False)
    assert fixture.read_bytes() == before, (
        "dashboard_routes.json is stale — regenerate with gen_dashboard_routes.py"
    )
