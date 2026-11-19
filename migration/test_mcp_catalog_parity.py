"""Python-side freshness guard for the MCP client catalog fixture.

Re-computes every recorded fact from the pinned Python source of truth and
asserts it still matches `fixtures/mcp_catalog.json`. The Rust side replays the
same JSON in `rust/hermes_contracts/tests/mcp_catalog_parity.rs`, so the two
halves cannot silently drift apart.
"""

from __future__ import annotations

import json
from pathlib import Path

from gen_mcp_catalog import FIXTURE, main


def test_fixture_matches_python_source_of_truth(tmp_path, monkeypatch) -> None:
    recorded = json.loads(FIXTURE.read_text(encoding="utf-8"))
    # _collect() writes its subprocess payload through a temp dir already; the
    # regeneration below re-runs it and the source scans in-process.
    monkeypatch.setattr("gen_mcp_catalog.FIXTURE", tmp_path / "mcp_catalog.json")
    main()
    fresh = json.loads((tmp_path / "mcp_catalog.json").read_text(encoding="utf-8"))
    assert fresh == recorded, "mcp_catalog.json is stale — regenerate with gen_mcp_catalog.py"


def test_fixture_shape_counts() -> None:
    data = json.loads(FIXTURE.read_text(encoding="utf-8"))
    assert len(data["protocol"]["methods"]) == 12
    assert len(data["protocol"]["server_notification_methods"]) == 9
    assert len(data["protocol"]["session_methods"]) == 12
    assert len(data["protocol"]["events_rpc_methods"]) == 3
    assert len(data["transports"]["kinds"]) == 3
    assert len(data["transports"]["content_types"]) == 2
    assert len(data["transports"]["is_http_cases"]) == 4
    assert len(data["config"]["server_keys"]) >= 30
    assert len(data["config"]["enabled_cases"]) == 11
    assert len(data["config"]["trust_cases"]) == 6
    assert len(data["tools"]["name_cases"]) == 7
    assert len(data["tools"]["name_clamping_python_only"]) == 1
    assert len(data["tools"]["utility_handler_keys"]) == 7
    assert len(data["tools"]["utility_schemas"]) == 7
    assert len(data["tools"]["filter_cases"]) == 11
    assert data["toolset_surface"]["static_mcp_toolsets"] == []
    assert data["toolset_surface"]["alias_registration_in_source"] is True
