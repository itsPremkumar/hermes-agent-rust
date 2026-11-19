"""Freshness guards for the generated backend catalogs.

Each test regenerates the artifact from the pinned Python and asserts the
committed bytes are unchanged, so a Python-side registry change cannot drift
the Rust catalogs silently.
"""

from __future__ import annotations

import importlib
from pathlib import Path

MIGRATION = Path(__file__).resolve().parent
REPO = MIGRATION.parent


def _regenerate_and_assert_unchanged(module_name: str, *paths: Path) -> None:
    module = importlib.import_module(module_name)
    before = [(p, p.read_bytes()) for p in paths]
    # Never rewrite the generated .rs files here: cargo fmt reformats them, so
    # regenerating unformatted text would break the next gate's fmt --check.
    module.main(write_rust=False)
    for path, content in before:
        assert path.read_bytes() == content, f"{path.name} is stale — regenerate with {module_name}.py"


def test_cli_catalog_freshness() -> None:
    _regenerate_and_assert_unchanged(
        "gen_cli_catalog",
        MIGRATION / "fixtures" / "cli_catalog.json",
    )


def test_config_keys_freshness() -> None:
    _regenerate_and_assert_unchanged(
        "gen_config_keys",
        MIGRATION / "fixtures" / "config_keys.json",
    )


def test_backend_catalogs_freshness() -> None:
    _regenerate_and_assert_unchanged(
        "gen_backend_catalogs",
        MIGRATION / "fixtures" / "backend_catalogs.json",
    )


def test_tool_schemas_freshness() -> None:
    _regenerate_and_assert_unchanged(
        "gen_tool_schemas",
        MIGRATION / "fixtures" / "tool_schemas.json",
    )
