"""Freshness guard for the F8-Plugin host-skeleton contract fixture.

Re-reads the ten bundled ``plugin.yaml`` files and ``plugin_api.json`` through the
generator's own pure parser, then compares the result with the committed fixture.
The Rust replay is ``rust/hermes_backend/tests/plugin_host_parity.rs``.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_HERE.parent))

import gen_plugin_manifests as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "plugin_manifests.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def test_fixture_matches_current_sources() -> None:
    """Byte-for-byte fresh: raw manifest bytes and the published API list."""
    assert _committed() == gen.build_fixture()


def test_fixture_records_real_manifest_fields() -> None:
    data = _committed()
    manifests = data["manifests"]
    assert len(manifests) == 10
    assert len({item["path"] for item in manifests}) == 10

    kinds = {}
    for item in manifests:
        fields = item["fields"]
        assert fields["name"] and fields["version"] and fields["kind"]
        kinds[fields["kind"]] = kinds.get(fields["kind"], 0) + 1
        # The recorded raw bytes must actually carry those field lines.
        assert f"name: {fields['name']}" in item["raw"]
        assert f"version: {fields['version']}" in item["raw"]
        assert f"kind: {fields['kind']}" in item["raw"]
    assert kinds == {
        "model-provider": 2,
        "platform": 2,
        "backend": 5,
        "standalone": 1,
    }


def test_ctx_api_methods_are_the_exact_published_entries() -> None:
    data = _committed()
    contract = data["ctx_api"]
    assert contract["source"] == "hermes_cli/data/plugin_api.json"
    assert contract["entry_count"] == len(contract["methods"])
    assert len(contract["methods"]) == len(set(contract["methods"])) == 173
    assert "hermes_cli.plugins:PluginContext" in contract["methods"]
    assert contract["methods"] == gen.ctx_api_methods()


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
