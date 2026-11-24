"""Record config-route-guard fixture cases from the pinned Python source of truth.

Regenerate with the pinned test python (from the repo root):
    <test python> migration/gen_config_route_guard_fixtures.py

Writes migration/fixtures/config_route_guard.json. The Rust module
`hermes_config::config_route_guard` replays these in
`rust/hermes_config/tests/config_route_guard_parity.rs`.

REAL Python functions recorded here (nothing reimplemented in this generator):
  - `hermes_cli.config_route_guard._route_of` — provider/base_url route identity.
  - `hermes_cli.config_route_guard._url` — base_url normalization for carried checks.
  - `hermes_cli.config_route_guard.clear_aux_credentials_on_route_change` — the
    set-time eligibility decision (late-imports only the in-place dict mutator
    `clear_model_endpoint_credentials`, which performs no I/O).
  - `hermes_cli.config_route_guard.drop_carried_route_state` — the whole-document
    carried-route decision. Its only non-pure collaborator, `provider_owns_route`,
    is the injected `owns_route` fact; this generator patches that one late import
    so the REAL decision function runs unchanged with the injected answer.
  - `hermes_cli.route_identity.normalize_route_base_url` and
    `utils.urls.same_base_url_origin` — the pure identity helpers the decisions use.

Every case input is a harmless literal. Old credential fields never contain
`${...}` (where Python's `_expand_env_vars` would read the process environment,
making its expansion an identity for these fixtures). No secrets, credentials,
file paths, env values, clock reads or network calls are recorded.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

from hermes_cli import config_route_guard as guardmod  # noqa: E402
from hermes_cli.route_identity import normalize_route_base_url  # noqa: E402
from utils import same_base_url_origin  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "config_route_guard.json"

_CLEAR_FIELDS = ("api_key", "api", "key_env", "api_key_env", "api_mode")
_CARRIED_FIELDS = _CLEAR_FIELDS
_CARRIED_FIELDS_NO_ENDPOINT = _CLEAR_FIELDS[2:]


def _record(name: str, old: dict, provider: object, base_url: object,
            creds: dict, owns_route: bool | None) -> dict:
    """Run the real Python helpers and capture their decisions as verdict data."""
    new = {"provider": provider, "base_url": base_url, **creds}
    assert all("${" not in str(value) for value in old.values()), name

    old_route = guardmod._route_of(old.get("provider"), old.get("base_url"))
    new_route = guardmod._route_of(provider, base_url)
    route_changed = old_route != new_route
    bare_custom_same_origin = (
        new_route[0] == "custom"
        and bool(new_route[1])
        and bool(old_route[1])
        and same_base_url_origin(old_route[1], new_route[1])
    )

    entry = dict(old)
    clear_credentials = guardmod.clear_aux_credentials_on_route_change(entry, provider, base_url)
    cleared_fields = [field for field in _CLEAR_FIELDS if field in old and field not in entry]

    new_after = dict(new)
    with patch("hermes_cli.route_identity.provider_owns_route", return_value=owns_route):
        guardmod.drop_carried_route_state(dict(old), new_after, {})
    dropped = [field for field in _CARRIED_FIELDS if field in new and field not in new_after]
    drop_base_url = "base_url" in new and "base_url" not in new_after

    url_value = guardmod._url(base_url)
    slug = guardmod._route_of(provider, "")[0]
    carried_url = False
    same_endpoint = False
    if route_changed:
        carried_url = bool(url_value) and normalize_route_base_url(url_value) == old_route[1]
        if carried_url and slug != old_route[0] and owns_route is not True:
            carried_url = False
        if not carried_url:
            same_endpoint = slug == "custom" and same_base_url_origin(old_route[1], url_value)
    expected_dropped = dropped if not (same_endpoint or carried_url) else []

    return {
        "name": name,
        "facts": {
            "provider": provider,
            "base_url": base_url,
            "old": old,
            "new": new,
            "owns_route": owns_route,
        },
        "expected": {
            "old_route": list(old_route),
            "new_route": list(new_route),
            "route_changed": route_changed,
            "bare_custom_same_origin": bare_custom_same_origin,
            "clear_credentials": clear_credentials,
            "cleared_fields": cleared_fields,
            "url": url_value,
            "carried_url": carried_url,
            "drop_base_url": drop_base_url,
            "drop_credential_fields": expected_dropped,
            "same_endpoint": same_endpoint,
        },
    }


# (name, old block, new provider, new base_url, new credential fields, injected owns_route)
_CASES = (
    ("empty_to_openai", {}, "openai", "", {}, None),
    ("auto_to_openai", {"provider": "auto", "base_url": ""}, "openai", "",
     {"api_key": "k", "key_env": "e"}, None),
    ("carried_url_owned", {"provider": "openai", "base_url": "https://api.openai.com/v1",
                           "api_key": "k-old", "api_mode": "chat"},
     "anthropic", "https://api.openai.com/v1", {"api_key": "k-old", "api_mode": "chat"}, True),
    ("carried_url_unowned", {"provider": "openai", "base_url": "https://api.openai.com/v1",
                             "api_key": "k-old", "api_mode": "chat"},
     "anthropic", "https://api.openai.com/v1", {"api_key": "k-old", "api_mode": "chat"}, False),
    ("carried_url_unknown", {"provider": "openai", "base_url": "https://api.openai.com/v1",
                             "api_key": "k-old", "api_mode": "chat"},
     "anthropic", "https://api.openai.com/v1", {"api_key": "k-old", "api_mode": "chat"}, None),
    ("same_route_trailing_slash", {"provider": "openai", "base_url": "https://api.openai.com/v1/"},
     "openai", "https://api.openai.com/v1", {}, None),
    ("bare_custom_same_origin_path", {"provider": "custom", "base_url": "https://x.test/v1",
                                      "api_key": "k", "key_env": "e"},
     "custom", "https://x.test/v2", {"api_key": "k", "key_env": "e"}, None),
    ("bare_custom_different_origin", {"provider": "custom", "base_url": "https://x.test/v1",
                                      "api_key": "k"},
     "custom", "https://y.test/v1", {"api_key": "k"}, None),
    ("custom_http_vs_https", {"provider": "custom", "base_url": "https://x.test/v1",
                              "api_key": "k"},
     "custom", "http://x.test/v1", {"api_key": "k"}, None),
    ("auto_to_custom_inline_key", {"provider": "", "base_url": ""},
     "custom", "https://my.local/v1",
     {"api_key": "k", "key_env": "e", "api_key_env": "ee", "api_mode": "chat"}, None),
    ("auto_with_credential_nulls", {"api_key": None, "api_mode": None},
     "openai", "", {"api_key": None, "api_mode": None}, None),
    ("case_and_default_port", {"provider": " OPENAI ", "base_url": " HTTPS://API.OPENAI.COM:443/v1/ "},
     "openai", "https://api.openai.com/v1", {}, None),
    ("query_delimiter", {"provider": "openai", "base_url": "https://api.openai.com/v1?"},
     "openai", "https://api.openai.com/v1", {}, None),
    ("userinfo", {"provider": "openai", "base_url": "https://user@api.openai.com/v1"},
     "openai", "https://user@api.openai.com/v1/", {}, None),
    ("ipv6_default_port", {"provider": "openai", "base_url": "https://[::1]:443/v1"},
     "openai", "https://[::1]/v1", {}, None),
    ("http_port_80", {"provider": "openai", "base_url": "http://x.test:80/v1"},
     "openai", "http://x.test/v1", {}, None),
    ("custom_default_port_same_origin", {"provider": "custom", "base_url": "https://x.test:443/v1",
                                         "api_key": "k"},
     "custom", "https://x.test/v2", {"api_key": "k"}, None),
    ("custom_port_different_origin", {"provider": "custom", "base_url": "https://x.test:8443/v1",
                                      "api_key": "k"},
     "custom", "https://x.test/v2", {"api_key": "k"}, None),
    ("provider_slug_diff_carried_none", {"provider": "openai", "base_url": "https://api.openai.com/v1",
                                         "api_key": "k", "key_env": "e"},
     "custom", "https://api.openai.com/v1", {"api_key": "k", "key_env": "e"}, None),
    ("no_new_fields", {"provider": "openai", "base_url": "https://api.openai.com/v1",
                       "api_key": "k"},
     "anthropic", "https://anthropic.test/v1", {}, None),
    ("scalar_provider_values", {"provider": 0, "base_url": None}, 5, False, {}, None),
    ("base_url_false_and_null", {"provider": "openai", "base_url": None}, "openai", False, {}, None),
    ("bare_host_same_origin", {"provider": "custom", "base_url": "x.test/v1", "api_key": "k"},
     "custom", "x.test/v2", {"api_key": "k"}, None),
    ("partial_carried_fields", {"provider": "openai", "base_url": "https://api.openai.com/v1",
                                "api_key": "k", "api": "a", "key_env": "e",
                                "api_key_env": "ee", "api_mode": "m"},
     "anthropic", "https://anthropic.test/v1",
     {"api_key": "changed", "api": "a", "key_env": "e", "api_mode": "m"}, None),
)


def collect() -> dict:
    cases = [_record(*case) for case in _CASES]
    return {
        "scope_notes": (
            "Pure route-identity and eligibility/decision logic replayed from the real "
            "hermes_cli.config_route_guard helpers. provider_owns_route is injected as the "
            "owns_route fact (the single late-imported non-pure collaborator); all other "
            "collaborators are the real pure helpers. Old credential fields avoid env "
            "references, so _expand_env_vars is an identity. No fs/env/clock/network."
        ),
        "source_function": "hermes_cli.config_route_guard",
        "helpers": [
            "hermes_cli.config_route_guard._route_of",
            "hermes_cli.config_route_guard._url",
            "hermes_cli.config_route_guard.clear_aux_credentials_on_route_change",
            "hermes_cli.config_route_guard.drop_carried_route_state",
            "hermes_cli.route_identity.normalize_route_base_url",
            "utils.urls.same_base_url_origin",
        ],
        "cases": cases,
    }


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({len(data['cases'])} cases)")


if __name__ == "__main__":
    main()
