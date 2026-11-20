"""Record provider-registry lookup/host-match fixtures from pinned Python.

The discovery/plugin filesystem layer is patched out; these fixtures capture
the PURE registry semantics (alias resolution, precedence, custom routes,
host claims, dedup order) that the Rust `hermes_providers::registry` mirrors.
"""

from __future__ import annotations

import copy
import json
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import providers as reg

OUT = Path(__file__).resolve().parent / "fixtures" / "provider_registry.json"


def profile(name: str, aliases=(), hostnames=(), metadata_hostnames=()):
    return SimpleNamespace(
        name=name,
        aliases=tuple(aliases),
        hostnames=tuple(hostnames),
        metadata_hostnames=tuple(metadata_hostnames),
    )


# `record_bulk` replaces the process-wide provider registry with fake profiles.
# Snapshot it first so `restore_registry()` can put the real profiles back —
# otherwise later fixture generators see these incomplete fakes via
# `providers.list_providers()` and crash on fields like `message_carrier_opaque`.
_SNAPSHOT_KEYS = (
    "_REGISTRY", "_ALIASES", "_SOURCES", "_PROVIDER_LIST_CACHE", "_REGISTRY_GENERATION",
    "_discovered", "_discovering", "_HOME_LAYERS", "_HOST_PROFILE_MEMO",
    "_NAMED_CUSTOM_MEMO", "_NAMED_CUSTOM_MEMO_SIG",
)
_snapshot = None


def _snapshot_registry() -> None:
    global _snapshot
    if _snapshot is None:
        _snapshot = {key: copy.copy(getattr(reg, key)) for key in _SNAPSHOT_KEYS}


def restore_registry() -> None:
    """Restore the real provider registry after fixture recording."""
    global _snapshot
    if _snapshot is None:
        return
    for key, value in _snapshot.items():
        setattr(reg, key, value)
    _snapshot = None


def reset():
    reg._REGISTRY.clear()
    reg._ALIASES.clear()
    reg._SOURCES.clear()
    reg._PROVIDER_LIST_CACHE = None
    reg._REGISTRY_GENERATION = 0
    reg._discovered = True
    reg._discovering = False
    reg._HOME_LAYERS.clear()
    reg._HOST_PROFILE_MEMO.clear()
    reg._NAMED_CUSTOM_MEMO.clear()
    reg._NAMED_CUSTOM_MEMO_SIG.clear()


def record_bulk(profiles, user_profiles=()):
    """Register profiles into the process-wide layer, then a per-home layer."""
    _snapshot_registry()
    reset()
    for p in profiles:
        with patch.object(reg, "_current_source", "bundled"):
            reg.register_provider(p)
    layer = reg._HomeLayer()
    for p in user_profiles:
        token = reg._REGISTRATION_TARGET.set(layer)
        try:
            with patch.object(reg, "_current_source", "user"):
                reg.register_provider(p)
        finally:
            reg._REGISTRATION_TARGET.reset(token)
    return layer


def main() -> None:
    fixtures: dict = {}

    bulk = [
        profile("openai", ("oai", "openai-completions"), ("api.openai.com",)),
        profile("anthropic", ("anthropic-messages",), ("api.anthropic.com",)),
        profile("custom", (), ()),
        profile("nvidia", ("nvidia-nim",), ("api.nvidia.com", "build.nvidia.com")),
    ]
    layer = record_bulk(bulk, user_profiles=[profile("openai", ("oai",), ("my.openai.local",))])

    with (
        patch.object(reg, "safe_worker_enabled", lambda: False, create=True),
        patch("agent.safe_worker_policy.safe_worker_enabled", lambda: False),
        patch.object(reg, "_bound_home_layer", lambda: (layer, None, "")),
        patch.object(reg, "_refresh_home_layer", lambda *a, **k: False),
        patch.object(reg, "_miss_recheck_due", lambda *a, **k: False),
        patch.object(reg, "_discover_providers", lambda: None),
    ):
        names = [
            "openai", "oai", "openai-completions", "anthropic", "anthropic-messages",
            "nvidia", "nvidia-nim", "custom", "custom:https://x", "custom:my-route",
            "unknown", "", "OPENAI", " api.openai.com ",
        ]
        fixtures["lookup"] = []
        for name in names:
            got = reg.get_provider_profile(name)
            fixtures["lookup"].append(
                {"name": name, "expected": None if got is None else got.name}
            )
        # Named custom providers are a config-driven miss path; record both
        # branches explicitly by patching the helper.
        for name in ("my-custom", "custom:my-route"):
            with patch.object(reg, "_has_named_custom_provider", lambda n, h, k: True):
                got = reg.get_provider_profile(name)
            fixtures["lookup"].append(
                {"name": name, "expected": None if got is None else got.name}
            )

        fixtures["sources"] = [
            {"name": n, "expected": reg.provider_source(n)}
            for n in ("openai", "oai", "anthropic", "nvidia", "unknown", "custom")
        ]

        fixtures["list_order"] = [p.name for p in reg.list_providers()]

        hosts = [
            "https://api.openai.com/v1",
            "https://sub.api.openai.com/v1",
            "https://evilapi.openai.com/v1",
            "https://api.anthropic.com",
            "https://api.nvidia.com",
            "https://build.nvidia.com",
            "https://my.openai.local/v1",
            "https://unknown.example.com",
            "",
        ]
        fixtures["host_match"] = []
        for url in hosts:
            for meta in (False, True):
                got = reg.profile_for_host(url, metadata=meta)
                fixtures["host_match"].append(
                    {"url": url, "metadata": meta, "expected": None if got is None else got.name}
                )

        fixtures["host_claims"] = [
            {"host": host, "claimed": claimed, "expected": reg._host_claims(host, claimed)}
            for host, claimed in (
                ("api.openai.com", "api.openai.com"),
                ("sub.api.openai.com", "api.openai.com"),
                ("evilapi.openai.com", "api.openai.com"),
                ("api.openai.com", ""),
                ("", "api.openai.com"),
                ("API.OPENAI.COM", "api.openai.com"),
            )
        ]

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(fixtures, indent=2) + "\n", encoding="utf-8")
    restore_registry()
    print(f"wrote {OUT} ({sum(len(v) for v in fixtures.values())} cases)")


if __name__ == "__main__":
    main()
