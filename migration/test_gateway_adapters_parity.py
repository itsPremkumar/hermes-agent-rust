"""Freshness guard for the generated gateway-adapter contract mirror.

Regenerates the fixture and Rust catalog from the pinned Python source and
asserts the committed bytes are unchanged, so a source-side shape change cannot
drift the mirror silently.
"""

from __future__ import annotations

import importlib
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
REPO = MIGRATION.parent


def test_gateway_adapters_freshness() -> None:
    module = importlib.import_module("gen_gateway_adapters")
    paths = [
        MIGRATION / "fixtures" / "gateway_adapters.json",
        REPO / "rust" / "hermes_contracts" / "src" / "gateway_adapters.rs",
    ]
    before = [(path, path.read_bytes()) for path in paths]
    module.main()
    for path, content in before:
        assert path.read_bytes() == content, f"{path.name} is stale — regenerate with gen_gateway_adapters.py"
