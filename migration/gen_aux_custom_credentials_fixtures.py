"""Record deterministic F3 auxiliary custom-credential PURE decisions from pinned Python.

Every case feeds injected facts into the REAL helpers of
``agent/auxiliary_custom_credentials.py``:

* ``declared_custom_key_for_base_url`` — credential selection for an explicit
  custom URL (rejecting the ``no-key-required`` placeholder).
* ``declared_custom_credential_identity`` — the NUL-joined client-cache identity
  built from an entry's pointers.
* ``fast_catalog_provider`` — which catalog supplies the fast model for a
  ``custom`` runtime.

``_normalize_api_key`` is NOT recorded here: it is already ported in
``rust/hermes_providers/src/aux_key_rotation.rs`` (see its own fixtures).

All impure seams are injected with ``unittest.mock`` patches; nothing reads
config, env, the secret scope, a credential pool, a command, the clock, the
filesystem or the network. All keys are obvious ``sk-`` / placeholder strings
and all values are deterministic literals.

Run with the pinned test python:
    <test python> migration/gen_aux_custom_credentials_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_client as ac  # noqa: E402
import agent.auxiliary_custom_credentials as acc  # noqa: E402
import agent.custom_entry_pool as cep  # noqa: E402
import hermes_cli.auth as ha  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_custom_credentials.json"

DK_PROVIDER = "custom:dk"
ID_PROVIDER = "custom:id"


def _default_facts() -> dict:
    return {
        "declared_key": {
            "imports_ok": True,
            "lookup_ok": True,
            "found": False,
            "declares_credential": False,
            "named_key": "",
        },
        "identity": {
            "found": False,
            "declares_credential": False,
            "api_key": "",
            "key_env": "",
            "api_key_env": "",
            "scoped_key_env": "",
            "key_cmd": "",
        },
        "fast_provider": {
            "runtime": {"requested_provider": "", "base_url": ""},
            "main_provider": "",
            "owns": False,
            "provider_key": "",
            "key_is_known": False,
        },
    }


def _merge(overrides: dict) -> dict:
    facts = _default_facts()
    for section, fields in overrides.items():
        facts[section].update(fields)
    return facts


def _drive(facts: dict) -> dict:
    """Patch all seams from ``facts`` and call the three real Python helpers."""
    dk = facts["declared_key"]
    idn = facts["identity"]
    fp = facts["fast_provider"]

    dk_entry: dict = {}
    id_entry = {
        "api_key": idn["api_key"],
        "key_env": idn["key_env"],
        "api_key_env": idn["api_key_env"],
        "key_cmd": idn["key_cmd"],
        "provider_key": fp["provider_key"],
    }
    name = "nm"

    def fake_find(base_url: str, provider_name: str | None = None, config=None):
        if provider_name == DK_PROVIDER:
            if not dk["imports_ok"]:
                raise ImportError("injected import failure")
            if not dk["lookup_ok"]:
                raise RuntimeError("injected lookup failure")
            return (name, dk_entry) if dk["found"] else None
        if provider_name == ID_PROVIDER:
            return (name, id_entry) if idn["found"] else None
        # fast_catalog_provider: provider_name is the requested identity.
        # `custom_entry_for_endpoint(...) == found` is controlled by `owns`.
        return (name, id_entry) if fp["owns"] else ("other", {"api_key": "z"})

    def fake_declares(entry: dict) -> bool:
        if entry is dk_entry:
            return bool(dk["declares_credential"])
        if entry is id_entry:
            return bool(idn["declares_credential"])
        return False

    def fake_named(custom_entry: dict, provider: str, custom_base: str, model=None):
        return dk["named_key"]

    def fake_scoped(key_name: str) -> str:
        return idn["scoped_key_env"]

    with patch.object(cep, "custom_entry_for_endpoint", side_effect=fake_find), \
            patch.object(cep, "entry_declares_credential", side_effect=fake_declares), \
            patch.object(cep, "named_custom_entry", return_value=(name, id_entry)), \
            patch.object(ac, "_named_custom_api_key", side_effect=fake_named), \
            patch.object(ac, "_scoped_key_env", side_effect=fake_scoped), \
            patch.object(ha, "is_known_auth_provider", return_value=fp["key_is_known"]):
        return {
            "declared_key": acc.declared_custom_key_for_base_url("http://dk.local", DK_PROVIDER),
            "identity": acc.declared_custom_credential_identity("http://id.local", ID_PROVIDER),
            "fast_provider": acc.fast_catalog_provider(fp["runtime"], fp["main_provider"]),
        }


def _case(kind: str, name: str, overrides: dict) -> dict:
    facts = _merge(overrides)
    expected = _drive(facts)
    return {"name": name, "facts": {kind: facts[kind]}, "expected": expected[kind]}


def _combined(name: str, overrides: dict) -> dict:
    facts = _merge(overrides)
    return {"name": name, "facts": facts, "expected": _drive(facts)}


def main() -> None:
    f: dict[str, list[dict]] = {}

    # ── declared_custom_key_for_base_url (7) ───────────────────────────────────
    f["declared_key"] = [
        _case("declared_key", "declared_key_selected", {"declared_key": {
            "found": True, "declares_credential": True, "named_key": "sk-fake-a"}}),
        _case("declared_key", "no_key_required_placeholder", {"declared_key": {
            "found": True, "declares_credential": True, "named_key": "no-key-required"}}),
        _case("declared_key", "entry_declares_no_credential", {"declared_key": {
            "found": True, "declares_credential": False, "named_key": "sk-fake-b"}}),
        _case("declared_key", "no_owning_entry", {"declared_key": {
            "found": False, "declares_credential": True, "named_key": "sk-fake-c"}}),
        _case("declared_key", "imports_failed", {"declared_key": {
            "imports_ok": False, "found": True, "declares_credential": True, "named_key": "sk-fake-d"}}),
        _case("declared_key", "lookup_raised", {"declared_key": {
            "lookup_ok": False, "found": True, "declares_credential": True, "named_key": "sk-fake-e"}}),
        _case("declared_key", "key_passthrough_unstripped", {"declared_key": {
            "found": True, "declares_credential": True, "named_key": "  sk-fake-f  "}}),
    ]

    # ── declared_custom_credential_identity (6) ────────────────────────────────
    f["identity"] = [
        _case("identity", "all_pointers", {"identity": {
            "found": True, "declares_credential": True,
            "api_key": " inline-key ", "key_env": "KE", "api_key_env": "KAE",
            "scoped_key_env": "env-value", "key_cmd": "cmd-x"}}),
        _case("identity", "fallback_key_env", {"identity": {
            "found": True, "declares_credential": True,
            "api_key": "", "key_env": "", "api_key_env": "KAE2",
            "scoped_key_env": "env-value-2", "key_cmd": ""}}),
        _case("identity", "empty_pointers", {"identity": {
            "found": True, "declares_credential": True,
            "api_key": "", "key_env": "", "api_key_env": "",
            "scoped_key_env": "should-not-appear", "key_cmd": ""}}),
        _case("identity", "whitespace_pointer_not_scoped", {"identity": {
            "found": True, "declares_credential": True,
            "api_key": "key", "key_env": "   ", "api_key_env": "KAE3",
            "scoped_key_env": "should-not-appear", "key_cmd": ""}}),
        _case("identity", "no_owning_entry", {"identity": {
            "found": False, "declares_credential": True,
            "api_key": "key", "scoped_key_env": "env-value"}}),
        _case("identity", "entry_declares_no_credential", {"identity": {
            "found": True, "declares_credential": False,
            "api_key": "key", "scoped_key_env": "env-value"}}),
    ]

    # ── fast_catalog_provider (8) ──────────────────────────────────────────────
    f["fast_provider"] = [
        _case("fast_provider", "main_not_custom", {"fast_provider": {
            "main_provider": "openai", "owns": True, "provider_key": "pk"}}),
        _case("fast_provider", "empty_requested", {"fast_provider": {
            "main_provider": "custom", "owns": True, "provider_key": "pk"}}),
        _case("fast_provider", "requested_is_custom", {"fast_provider": {
            "runtime": {"requested_provider": "custom", "base_url": "http://f.local"},
            "main_provider": "custom", "owns": True, "provider_key": "pk"}}),
        _case("fast_provider", "owned_entry_key", {"fast_provider": {
            "runtime": {"requested_provider": "custom:foo", "base_url": "http://f.local"},
            "main_provider": "custom", "owns": True, "provider_key": "myentry",
            "key_is_known": False}}),
        _case("fast_provider", "known_auth_provider", {"fast_provider": {
            "runtime": {"requested_provider": "custom:foo", "base_url": "http://f.local"},
            "main_provider": "custom", "owns": True, "provider_key": "myentry",
            "key_is_known": True}}),
        _case("fast_provider", "entry_does_not_own_url", {"fast_provider": {
            "runtime": {"requested_provider": "custom:foo", "base_url": "http://f.local"},
            "main_provider": "custom", "owns": False, "provider_key": "myentry"}}),
        _case("fast_provider", "empty_provider_key", {"fast_provider": {
            "runtime": {"requested_provider": "custom:foo", "base_url": "http://f.local"},
            "main_provider": "custom", "owns": True, "provider_key": ""}}),
        _case("fast_provider", "requested_whitespace_stripped", {"fast_provider": {
            "runtime": {"requested_provider": "  custom:foo  ", "base_url": "http://f.local"},
            "main_provider": "custom", "owns": True, "provider_key": "myentry",
            "key_is_known": False}}),
    ]

    # ── combined verdicts (3) ──────────────────────────────────────────────────
    f["combined"] = [
        _combined("all_three_active", {
            "declared_key": {"found": True, "declares_credential": True, "named_key": "sk-fake-g"},
            "identity": {"found": True, "declares_credential": True,
                         "api_key": "k", "key_env": "KE", "scoped_key_env": "env", "key_cmd": "c"},
            "fast_provider": {
                "runtime": {"requested_provider": "custom:foo", "base_url": "http://f.local"},
                "main_provider": "custom", "owns": True, "provider_key": "pk", "key_is_known": False},
        }),
        _combined("all_three_degenerate", {}),
        _combined("placeholder_and_known_key", {
            "declared_key": {"found": True, "declares_credential": True, "named_key": "no-key-required"},
            "identity": {"found": False, "declares_credential": True},
            "fast_provider": {
                "runtime": {"requested_provider": "custom:foo", "base_url": "http://f.local"},
                "main_provider": "custom", "owns": True, "provider_key": "pk", "key_is_known": True},
        }),
    ]

    total = sum(len(v) for v in f.values())
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({total} cases across {len(f)} categories)")


if __name__ == "__main__":
    main()
