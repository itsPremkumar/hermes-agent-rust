"""Record deterministic F1 config-provider-env PURE-helper cases from pinned Python.

Source of truth (every recorded value comes from a real call to the pinned module,
with its impure inputs injected as fakes — no filesystem, process environment,
clock, network, provider discovery, real secrets or user state):

* ``hermes_cli/config_provider_env.py::_entries_for`` — the provider-profile →
  ``OPTIONAL_ENV_VARS`` entry mapping (api_key filter, first-declared-name wins,
  skip set, ``*_URL`` / ``*_BASE_URL`` base-URL override decision, label/url
  fallbacks, fixed ``category``/``advanced`` flags).
* ``...::_provider_entries`` — the bundled catalog decision; the one-shot
  ``_CATALOG`` cache and ``providers.bundled_profiles()`` import are patched with
  injected profiles so the recorded output is deterministic.
* ``...::core_declared_env_names`` — the ``_STATIC_NAMES | _PROVIDER_NAMES`` union;
  the impure ``OPTIONAL_ENV_VARS.get(\"\")`` fill trigger is patched with a plain
  dict whose ``get`` is a no-op.
* ``...::sync_registered_providers`` — the process-wide plugin sync decision;
  ``providers._REGISTRY`` / ``_SOURCES`` and the ``OPTIONAL_ENV_VARS`` write
  target are patched with in-memory fakes. Only the resulting entry table and
  provider-name set are recorded.

No real credentials appear anywhere: all names are ``TESTCFG_*`` placeholders and
all URLs are ``example.invalid``.
"""

from __future__ import annotations

import json
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import hermes_cli.config_defaults as cdefaults
import hermes_cli.config_provider_env as cpe
import providers

OUT = Path(__file__).resolve().parent / "fixtures" / "config_provider_env.json"


def profile(
    name: str,
    env_vars: tuple[str, ...] = (),
    *,
    display_name: str = "",
    signup_url: str = "",
    auth_type: str = "api_key",
) -> dict:
    """Injected ProviderProfile facts (only the five fields the helper reads)."""
    return {
        "name": name,
        "display_name": display_name,
        "signup_url": signup_url,
        "auth_type": auth_type,
        "env_vars": list(env_vars),
    }


def as_profile(fact: dict):
    """The fake object handed to the real Python helper."""
    return SimpleNamespace(
        name=fact["name"],
        display_name=fact["display_name"],
        signup_url=fact["signup_url"],
        auth_type=fact["auth_type"],
        env_vars=tuple(fact["env_vars"]),
    )


def registered(name: str, prof: dict, source: str | None) -> dict:
    return {"name": name, "source": source, "profile": prof}


def facts(
    static: tuple[str, ...] = (),
    bundled: tuple[dict, ...] = (),
    provider_names: tuple[str, ...] = (),
    registered_profiles: tuple[dict, ...] = (),
) -> dict:
    return {
        "static_names": sorted(set(static)),
        "bundled_profiles": list(bundled),
        "provider_names": sorted(set(provider_names)),
        "registered_profiles": list(registered_profiles),
    }


@contextmanager
def state(fact: dict, catalog: dict | None = None):
    """Patch every module global / registry the real helpers read at call time."""
    bundled = [as_profile(p) for p in fact["bundled_profiles"]]
    registry = {
        row["name"]: as_profile(row["profile"]) for row in fact["registered_profiles"]
    }
    sources = {
        row["name"]: row["source"]
        for row in fact["registered_profiles"]
        if row["source"] is not None
    }
    provider_names = set(fact["provider_names"])
    table: dict = {}
    with (
        patch.object(cpe, "_STATIC_NAMES", frozenset(fact["static_names"])),
        patch.object(cpe, "_PROVIDER_NAMES", provider_names),
        patch.object(cpe, "_CATALOG", catalog),
        patch.object(providers, "bundled_profiles", lambda: bundled),
        patch.object(providers, "_REGISTRY", registry),
        patch.object(providers, "_SOURCES", sources),
        patch.object(cdefaults, "OPTIONAL_ENV_VARS", table),
    ):
        yield table


def case(kind: str, tag: str, fact: dict, expected, **extra) -> dict:
    return {"kind": kind, "tag": tag, "facts": fact, **extra, "expected": expected}


def entries_case(tag: str, profiles: tuple[dict, ...], skip: tuple[str, ...] = ()) -> dict:
    expected = cpe._entries_for([as_profile(p) for p in profiles], frozenset(skip))
    return case(
        "entries_for", tag, facts(bundled=profiles), expected, skip=sorted(set(skip))
    )


def bundled_case(tag: str, fact: dict) -> dict:
    with state(fact):
        expected = cpe._provider_entries()
    return case("provider_entries", tag, fact, expected)


def declared_case(tag: str, fact: dict) -> dict:
    with state(fact):
        expected = sorted(cpe.core_declared_env_names())
    return case("core_declared_env_names", tag, fact, expected)


def sync_case(tag: str, fact: dict) -> dict:
    with state(fact) as table:
        cpe._provider_entries()
        skip = cpe._STATIC_NAMES | cpe._PROVIDER_NAMES | set(cpe._CATALOG or ())
        cpe.sync_registered_providers()
        expected = {
            "table": dict(table),
            "provider_names": sorted(cpe._PROVIDER_NAMES),
            "skip": sorted(skip),
        }
    return case("sync_registered_providers", tag, fact, expected)


def verdict_case(tag: str, fact: dict) -> dict:
    with state(fact):
        catalog = cpe._provider_entries()
    # Simulate the fill callback that registers the bundled catalog names before
    # `core_declared_env_names` / the sync hook run.
    fact = {
        **fact,
        "provider_names": sorted(set(fact["provider_names"]) | set(catalog)),
    }
    with state(fact, catalog=catalog) as table:
        core = sorted(cpe.core_declared_env_names())
        skip = cpe._STATIC_NAMES | cpe._PROVIDER_NAMES | set(cpe._CATALOG or ())
        cpe.sync_registered_providers()
        expected = {
            "provider_entries": catalog,
            "core_declared_names": core,
            "sync_skip_names": sorted(skip),
            "plugin_entries": dict(table),
            "provider_names_after_sync": sorted(cpe._PROVIDER_NAMES),
        }
    return case("provider_env_verdict", tag, fact, expected)


def main() -> None:
    cases: list[dict] = []

    # _entries_for — the whole entry-shape decision, over injected profiles.
    cases.append(entries_case(
        "key_with_metadata",
        (profile("TESTCFG Provider", ("TESTCFG_KEY",),
                 display_name="TESTCFG Display", signup_url="https://test.example.invalid/signup"),),
    ))
    cases.append(entries_case(
        "blank_display_falls_back_to_name",
        (profile("TESTCFG Nameless", ("TESTCFG_OTHER_KEY",), display_name=""),),
    ))
    cases.append(entries_case(
        "empty_signup_url_is_null",
        (profile("TESTCFG NoUrl", ("TESTCFG_URLLESS_KEY",), signup_url=""),),
    ))
    cases.append(entries_case(
        "base_url_and_url_overrides",
        (profile("TESTCFG Endpoints", ("TESTCFG_BASE_URL", "TESTCFG_ENDPOINT_URL",
                                       "TESTCFG_API_KEY")),),
    ))
    cases.append(entries_case(
        "non_api_key_profiles_skipped",
        (
            profile("TESTCFG OAuth", ("TESTCFG_OAUTH_KEY",), auth_type="oauth_device_code"),
            profile("TESTCFG External", ("TESTCFG_EXTERNAL_KEY",), auth_type="external_process"),
            profile("TESTCFG Aws", ("TESTCFG_AWS_KEY",), auth_type="aws_sdk"),
            profile("TESTCFG Api", ("TESTCFG_REAL_KEY",)),
        ),
    ))
    cases.append(entries_case(
        "skip_names_win",
        (profile("TESTCFG Skipped", ("TESTCFG_KEY", "TESTCFG_BASE_URL", "TESTCFG_KEPT")),),
        skip=("TESTCFG_KEY", "TESTCFG_BASE_URL"),
    ))
    cases.append(entries_case(
        "duplicate_var_first_profile_wins",
        (
            profile("TESTCFG First", ("TESTCFG_SHARED_KEY",), display_name="First",
                    signup_url="https://first.example.invalid"),
            profile("TESTCFG Second", ("TESTCFG_SHARED_KEY", "TESTCFG_SECOND_KEY"),
                    display_name="Second", signup_url="https://second.example.invalid"),
        ),
    ))
    cases.append(entries_case(
        "many_vars_one_profile",
        (profile("TESTCFG Many", ("TESTCFG_A_KEY", "TESTCFG_A_BASE_URL", "TESTCFG_B_KEY")),),
    ))
    cases.append(entries_case(
        "core_name_not_redeclared",
        (profile("TESTCFG Core", ("TESTCFG_CORE_KEY", "TESTCFG_NEW_KEY")),),
        skip=("TESTCFG_CORE_KEY",),
    ))
    cases.append(entries_case("empty_profiles", ()))

    # _provider_entries — bundled profiles minus core-declared names.
    bundled = (
        profile("TESTCFG Bundled", ("TESTCFG_B_KEY", "TESTCFG_B_BASE_URL"),
                display_name="Bundled", signup_url="https://bundled.example.invalid"),
        profile("TESTCFG Disabled", ("TESTCFG_DISABLED_KEY",), auth_type="oauth_external"),
    )
    cases.append(bundled_case(
        "catalog_plain", facts(static=("TESTCFG_STATIC_KEY",), bundled=bundled)
    ))
    cases.append(bundled_case(
        "catalog_no_static", facts(bundled=bundled)
    ))
    cases.append(bundled_case(
        "catalog_overlap_with_core",
        facts(static=("TESTCFG_B_KEY",),
              bundled=(profile("TESTCFG Overlap", ("TESTCFG_B_KEY", "TESTCFG_C_KEY")),)),
    ))

    # core_declared_env_names — pure union of core and provider-registered names.
    cases.append(declared_case(
        "declared_union_with_overlap",
        facts(static=("TESTCFG_S1", "TESTCFG_S2"),
              provider_names=("TESTCFG_S2", "TESTCFG_P1")),
    ))
    cases.append(declared_case("declared_empty", facts()))
    cases.append(declared_case(
        "declared_provider_only", facts(provider_names=("TESTCFG_P1", "TESTCFG_P2"))
    ))

    # sync_registered_providers — non-bundled registered providers only.
    plugin = profile("TESTCFG Plugin", ("TESTCFG_PLUGIN_KEY",),
                     display_name="Plugin", signup_url="https://plugin.example.invalid")
    cases.append(sync_case(
        "sync_plugin_added",
        facts(static=("TESTCFG_STATIC_KEY",),
              bundled=bundled,
              registered_profiles=(registered("testcfg_plugin", plugin, "plugin"),)),
    ))
    cases.append(sync_case(
        "sync_bundled_source_excluded",
        facts(bundled=bundled,
              registered_profiles=(registered("testcfg_bundled", plugin, "bundled"),)),
    ))
    cases.append(sync_case(
        "sync_missing_source_included",
        facts(bundled=bundled,
              registered_profiles=(registered("testcfg_unknown", plugin, None),)),
    ))
    cases.append(sync_case(
        "sync_collision_with_core_and_catalog",
        facts(
            static=("TESTCFG_STATIC_KEY",),
            bundled=bundled,
            provider_names=("TESTCFG_P_KEY",),
            registered_profiles=(
                registered("testcfg_clash", profile("TESTCFG Clash", (
                    "TESTCFG_STATIC_KEY", "TESTCFG_B_KEY", "TESTCFG_P_KEY", "TESTCFG_NEW_KEY",
                )), "plugin"),
            ),
        ),
    ))

    # provider_env_verdict — the composed decision over one fact bundle.
    cases.append(verdict_case(
        "verdict_typical",
        facts(
            static=("TESTCFG_STATIC_KEY",),
            bundled=bundled,
            registered_profiles=(registered("testcfg_plugin", plugin, "plugin"),),
        ),
    ))
    cases.append(verdict_case("verdict_empty", facts()))
    cases.append(verdict_case(
        "verdict_collision",
        facts(
            static=("TESTCFG_B_KEY",),
            bundled=bundled,
            provider_names=("TESTCFG_P_KEY",),
            registered_profiles=(
                registered("testcfg_clash", profile("TESTCFG Clash", (
                    "TESTCFG_B_KEY", "TESTCFG_P_KEY", "TESTCFG_C_KEY", "TESTCFG_NEW_KEY",
                )), "plugin"),
                registered("testcfg_native", plugin, "bundled"),
            ),
        ),
    ))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
