"""Record bundled ``plugin.yaml`` manifests and the published ``ctx`` API surface.

Frozen contract for the F8-Plugin Rust **host skeleton**: no plugin loading, no Python
execution, no registration into a running backend. This generator only reads files.

Writes ``migration/fixtures/plugin_manifests.json`` with:

* ten real bundled manifests (exact file bytes plus a parsed literal-YAML subset),
* the exact published API entry strings from ``hermes_cli/data/plugin_api.json``.

The byte strings and field values are replayed by
``rust/hermes_backend/tests/plugin_host_parity.rs``; this file's freshness guard is
``migration/test_plugin_manifests_parity.py``.

Run with the pinned test python:
  <test python> migration/gen_plugin_manifests.py
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "plugin_manifests.json"
API_JSON = _REPO / "hermes_cli" / "data" / "plugin_api.json"

# Ten real bundles spanning every kind present in the tree (39 model-provider,
# 32 backend, 26 platform, 2 standalone). Kept small and explicit on purpose:
# this is a contract snapshot, not an index of all plugins.
SELECTED: tuple[str, ...] = (
    "plugins/model-providers/anthropic/plugin.yaml",
    "plugins/model-providers/gemini/plugin.yaml",
    "plugins/platforms/telegram/plugin.yaml",
    "plugins/platforms/discord/plugin.yaml",
    "plugins/web/brave_free/plugin.yaml",
    "plugins/web/tavily/plugin.yaml",
    "plugins/delegation/default/plugin.yaml",
    "plugins/image_gen/openai/plugin.yaml",
    "plugins/video_gen/fal/plugin.yaml",
    "plugins/google_meet/plugin.yaml",
)

# Only these top-level scalar keys are materialised. Everything else (requires_env,
# config_keys, provides_web_providers, ...) is deliberately ignored: the Rust parser
# implements the same tiny subset, so the two agree byte-for-byte.
_SCALARS: tuple[str, ...] = (
    "name",
    "version",
    "kind",
    "description",
    "author",
    "label",
    "api_version",
    "manifest_version",
    "entry",
)
_LISTS: tuple[str, ...] = ("capabilities",)


def scalar(raw: str) -> str:
    """The one scalar rule shared by the Python generator and the Rust replay."""
    value = raw.strip()
    if not value:
        return ""
    if value[0] in ("'", '"'):
        quote = value[0]
        end = value.find(quote, 1)
        return value[1:end] if end != -1 else value[1:]
    comment = value.find(" #")
    return value[:comment].strip() if comment != -1 else value


def parse_yaml_subset(text: str) -> dict[str, Any]:
    """Pure parser for the literal YAML subset used by these manifests.

    No filesystem, environment or import work happens here — only string handling.
    Unrecognised keys and indented continuation lines are skipped, except for
    ``- item`` lines under a list key.
    """
    fields: dict[str, Any] = {key: None for key in _SCALARS}
    fields.update({key: [] for key in _LISTS})
    current_list: str | None = None

    for line in text.splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if line[:1].isspace():
            item = line.strip()
            if current_list in _LISTS and item.startswith("- "):
                fields[current_list].append(scalar(item[2:]))
            continue

        current_list = None
        if ":" not in line:
            continue
        key, _, rest = line.partition(":")
        key = key.strip()
        rest = rest.strip()
        if key in _SCALARS:
            fields[key] = scalar(rest)
        elif key in _LISTS:
            fields[key] = []
            if not rest:
                current_list = key

    return fields


def ctx_api_methods() -> list[str]:
    """Exact published API entry strings, in file order — never re-worded."""
    data = json.loads(API_JSON.read_text(encoding="utf-8"))
    return [entry for group in data["groups"] for entry in group["entries"]]


def build_fixture() -> dict[str, Any]:
    methods = ctx_api_methods()
    manifests = []
    for rel_path in SELECTED:
        raw = (_REPO / rel_path).read_text(encoding="utf-8")
        manifests.append({"path": rel_path, "raw": raw, "fields": parse_yaml_subset(raw)})
    return {
        "schema": "hermes-plugin-manifests-v1",
        "manifest_version_supported": 2,
        "ctx_api": {
            "source": "hermes_cli/data/plugin_api.json",
            "entry_count": len(methods),
            "methods": methods,
        },
        "manifests": manifests,
    }


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fixture['manifests'])} manifests, "
          f"{fixture['ctx_api']['entry_count']} ctx API entries")


if __name__ == "__main__":
    main()
