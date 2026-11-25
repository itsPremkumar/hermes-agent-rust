"""Record deterministic Entra-identity decision fixtures from the pinned Python.

Source of truth: ``agent/azure_identity_adapter.py``. Every impure seam in that
module (SDK import / lazy install, secret-scope and process-env reads, home
override, thread-based token probe, httpx client) is replaced by an injected
fact or a recording fake here, so the recorded verdicts are pure functions of
the fixture and the Rust port in
``rust/hermes_providers/src/azure_identity_adapter.rs`` can replay them with no
network, clock, env, fs or real credentials.

Helpers recorded (all verified present by grep in the source module):
  ``EntraIdentityConfig.from_dict`` / ``__post_init__`` / ``to_dict``,
  ``_resolve_config``, ``_scoped_credential``, ``build_credential`` (route only),
  ``_ENV_SOURCE_CHECKS`` via ``describe_active_credential``, ``_install_failure``,
  ``has_azure_identity_credentials``, ``describe_active_credential``,
  ``is_token_provider``, ``materialize_bearer_for_http``, ``_strip_auth_headers``
  and the ``_inject_auth`` closure inside ``build_bearer_http_client``.

Side-effect-only defs (``has_azure_identity_installed``,
``_require_azure_identity``, ``reset_credential_cache``,
``_default_chain_credential``, ``build_token_provider``, ``_probe_token``,
``_env`` / ``_scoped_env``, ``build_bearer_http_client``) are modeled as the
injected facts below and are not invoked directly.

No recorded output is set-derived: ``env_sources`` is a list comprehension
over a fixed chain-order tuple and is preserved verbatim; dict key iteration is
never recorded directly. The fixture is byte-stable for a pinned Python.

Run with the pinned test python (PYTHONPATH = repo root):
    <test python> migration/gen_azure_identity_adapter_fixtures.py
"""

from __future__ import annotations

import copy
import json
import logging
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import agent.azure_identity_adapter as aia
import hermes_constants as hc
from agent import secret_scope

OUT = Path(__file__).resolve().parent / "fixtures" / "azure_identity_adapter.json"

HINT = "Run: hermes pm install azure-identity"
NOOP_LOGGER = logging.getLogger("azure_identity_adapter_fixtures_noop")
NOOP_LOGGER.addHandler(logging.NullHandler())
NOOP_LOGGER.propagate = False

# Obvious non-secrets: the fixture must never contain a usable credential.
PLACEHOLDER_TENANT = "TENANT-PLACEHOLDER"
PLACEHOLDER_CLIENT = "CLIENT-PLACEHOLDER"
PLACEHOLDER_SECRET = "FAKE-SECRET-NOT-REAL"
PLACEHOLDER_FILE = "/fake/token-file"
PLACEHOLDER_JWT = "fake-jwt-not-real"
PLACEHOLDER_KEY = "static-key-placeholder"

# Freshness fact-shape allowlist. Every recorded fact must conform exactly to
# this shape; open maps (data / scoped / process / headers) are checked by the
# freshness test for JSON-object type, not for a fixed key set.
FACT_SHAPE: dict[str, set[str] | None] = {
    "config": {
        "data",
        "default_scope",
        "present",
        "config_scope",
        "config_exclude",
        "scope_kwarg",
        "exclude_override",
    },
    "credential": {"tenant", "client", "secret", "federated", "multiplex"},
    "home_override": None,
    "install": {"installed", "allow_install", "install_succeeds", "error", "hint"},
    "probe": {"timed_out", "error", "token", "expires_on"},
    "env": {"scoped", "process", "timeout_seconds"},
    "token": {"value_kind", "string_value", "provider_kind", "provider_token"},
    "headers": {"headers", "sends_as_api_key"},
}

VERDICT_KEYS = {
    "config_from_dict",
    "resolved_config",
    "credential",
    "credential_route",
    "env_sources",
    "install_failure",
    "has_credentials",
    "describe",
    "is_token_provider",
    "bearer",
    "stripped_headers",
    "injected_headers",
}


DEFAULT_FACTS: dict = {
    "config": {
        "data": None,
        "default_scope": None,
        "present": False,
        "config_scope": None,
        "config_exclude": True,
        "scope_kwarg": None,
        "exclude_override": True,
    },
    "credential": {
        "tenant": "",
        "client": "",
        "secret": "",
        "federated": "",
        "multiplex": False,
    },
    "home_override": False,
    "install": {
        "installed": True,
        "allow_install": True,
        "install_succeeds": True,
        "error": "",
        "hint": HINT,
    },
    "probe": {
        "timed_out": False,
        "error": None,
        "token": PLACEHOLDER_JWT,
        "expires_on": 1_767_225_600,
    },
    "env": {
        "scoped": {},
        "process": {},
        "timeout_seconds": 10.0,
    },
    "token": {
        "value_kind": "callable",
        "string_value": PLACEHOLDER_KEY,
        "provider_kind": "ok",
        "provider_token": PLACEHOLDER_JWT,
    },
    "headers": {
        "headers": {
            "Authorization": "Bearer stale",
            "authorization": "Bearer stale",
            "Api-Key": "stale",
            "api-key": "stale",
            "X-Api-Key": "stale",
            "x-api-key": "stale",
            "Accept": "application/json",
        },
        "sends_as_api_key": False,
    },
}


def _merge(base: dict, override: dict) -> dict:
    out = copy.deepcopy(base)
    for key, value in override.items():
        if isinstance(value, dict) and isinstance(out.get(key), dict):
            out[key] = _merge(out[key], value)
        else:
            out[key] = copy.deepcopy(value)
    return out


class _FakeCredential(dict):
    """A credential stand-in whose fields are the decision the Python makes."""


class _RecordingAI:
    """Fake ``azure.identity`` module: records which credential would be built."""

    def DefaultAzureCredential(self, **kwargs):
        return _FakeCredential(
            kind="default_chain",
            tenant="",
            client="",
            arg="",
            exclude_browser_false=kwargs.get("exclude_interactive_browser_credential") is False,
        )

    def ClientSecretCredential(self, tenant, client, secret):
        return _FakeCredential(
            kind="client_secret", tenant=tenant, client=client, arg=secret, exclude_browser_false=False
        )

    def WorkloadIdentityCredential(self, tenant_id, client_id, token_file_path):
        return _FakeCredential(
            kind="workload_identity",
            tenant=tenant_id,
            client=client_id,
            arg=token_file_path,
            exclude_browser_false=False,
        )

    def ManagedIdentityCredential(self, client_id):
        return _FakeCredential(
            kind="managed_identity", tenant="", client=client_id, arg=client_id, exclude_browser_false=False
        )


def _provider_callable(token: dict):
    """Build the injected zero-arg provider (used by both bearer and httpx hook)."""

    def provider():
        kind = token["provider_kind"]
        if kind == "ok":
            return token["provider_token"]
        if kind == "empty":
            return ""
        return 12_345  # non-string provider result

    return provider


def _token_value(token: dict):
    if token["value_kind"] == "callable":
        return _provider_callable(token)
    if token["value_kind"] == "string":
        return token["string_value"]
    return 12_345  # callable-less, non-string value


def _probe_result(probe: dict):
    if probe["timed_out"]:
        return None
    if probe["error"] is not None:
        return {"error": probe["error"]}
    if probe["token"] is None:
        return {}
    return {"token": SimpleNamespace(token=probe["token"], expires_on=probe["expires_on"])}


def _failure_dict(failure):
    if failure is None:
        return None
    return {
        "error": failure["error"],
        "hint": failure["hint"],
        "has_exc": "exc" in failure,
    }


def _install_require(inst: dict):
    def require():
        if inst["install_succeeds"]:
            return _RecordingAI()
        raise ImportError(inst["error"])

    return require


def _compute(facts: dict) -> dict:
    """Call the real Python helpers with all impure seams injected; return a verdict."""
    cfg = facts["config"]
    cred = facts["credential"]
    inst = facts["install"]
    probe = facts["probe"]
    envf = facts["env"]
    tok = facts["token"]
    hdrs = facts["headers"]

    # EntraIdentityConfig.from_dict -> __post_init__ -> to_dict.
    from_dict_cfg = aia.EntraIdentityConfig.from_dict(cfg["data"], default_scope=cfg["default_scope"])
    config_from_dict = from_dict_cfg.to_dict()

    # _resolve_config (config object > scope kwarg > default).
    config_obj = None
    if cfg["present"]:
        config_obj = aia.EntraIdentityConfig(
            scope=cfg["config_scope"], exclude_interactive_browser=cfg["config_exclude"]
        )
    resolved = aia._resolve_config(
        config_obj, cfg["scope_kwarg"], exclude_interactive_browser=cfg["exclude_override"]
    )
    resolved_config = resolved.to_dict()

    scope_map = {
        "AZURE_TENANT_ID": cred["tenant"],
        "AZURE_CLIENT_ID": cred["client"],
        "AZURE_CLIENT_SECRET": cred["secret"],
        "AZURE_FEDERATED_TOKEN_FILE": cred["federated"],
    }
    fake_ai = _RecordingAI()

    # _scoped_credential: profile secret scope + multiplex flag injected.
    with (
        patch.object(secret_scope, "current_secret_scope", lambda: scope_map),
        patch.object(secret_scope, "is_multiplex_active", lambda: cred["multiplex"]),
    ):
        try:
            credential = dict(aia._scoped_credential(fake_ai, resolved))
        except RuntimeError as exc:
            credential = {"kind": "refused", "error": str(exc)}

    # build_credential: only the unscoped-vs-scoped route is recorded.
    with (
        patch.object(hc, "get_hermes_home_override", lambda: "profile" if facts["home_override"] else None),
        patch.object(hc, "hermes_home_key", lambda: "home-key"),
        patch.object(aia, "_require_azure_identity", lambda: fake_ai),
        patch.object(aia, "_default_chain_credential", lambda config: "DEFAULT_CHAIN"),
        patch.object(aia, "_credentials_by_home", {}),
        patch.object(secret_scope, "current_secret_scope", lambda: scope_map),
        patch.object(secret_scope, "is_multiplex_active", lambda: cred["multiplex"]),
    ):
        route_result = aia.build_credential(resolved)
    credential_route = "default_chain" if route_result == "DEFAULT_CHAIN" else "scoped"

    # _install_failure: importability / lazy install injected.
    with (
        patch.object(aia, "_LAZY_INSTALL_HINT", inst["hint"]),
        patch.object(aia, "has_azure_identity_installed", lambda: inst["installed"]),
        patch.object(aia, "_require_azure_identity", _install_require(inst)),
        patch.object(aia, "logger", NOOP_LOGGER),
    ):
        failure = aia._install_failure(inst["allow_install"])
    install_failure = _failure_dict(failure)

    # Env-source labels come from the real _ENV_SOURCE_CHECKS inside describe_active_credential.
    scoped_get = lambda name: (envf["scoped"].get(name) or "").strip()  # noqa: E731
    process_get = lambda name: (envf["process"].get(name) or "").strip()  # noqa: E731
    probe_value = _probe_result(probe)

    with (
        patch.object(aia, "_install_failure", lambda allow_install: failure),
        patch.object(aia, "_resolve_config", lambda config, scope, **overrides: resolved),
        patch.object(aia, "_probe_token", lambda config, timeout_seconds: probe_value),
        patch.object(aia, "_scoped_env", scoped_get),
        patch.object(aia, "_env", process_get),
        patch.object(aia, "_LAZY_INSTALL_HINT", inst["hint"]),
        patch.object(aia, "logger", NOOP_LOGGER),
    ):
        has_credentials = aia.has_azure_identity_credentials(
            timeout_seconds=envf["timeout_seconds"], allow_install=inst["allow_install"]
        )
        describe = aia.describe_active_credential(
            timeout_seconds=envf["timeout_seconds"], allow_install=inst["allow_install"]
        )

    # Consumer-side helpers.
    value = _token_value(tok)
    is_provider = aia.is_token_provider(value)
    try:
        bearer = {"ok": aia.materialize_bearer_for_http(value)}
    except ValueError as exc:
        bearer = {"error": str(exc)}

    request = SimpleNamespace(headers=dict(hdrs["headers"]))
    aia._strip_auth_headers(request)
    stripped_headers = dict(request.headers)

    class _FakeRequest:
        def __init__(self, headers):
            self.headers = dict(headers)

    class _FakeClient:
        def __init__(self, event_hooks, **kwargs):
            self.event_hooks = event_hooks

    fake_httpx = SimpleNamespace(Request=_FakeRequest, Client=_FakeClient)
    with (
        patch.dict(sys.modules, {"httpx": fake_httpx}),
        patch.object(aia, "logger", NOOP_LOGGER),
    ):
        client = aia.build_bearer_http_client(
            _provider_callable(tok), sends_as_api_key=lambda token: hdrs["sends_as_api_key"]
        )
        injected = _FakeRequest(hdrs["headers"])
        client.event_hooks["request"][0](injected)
    injected_headers = dict(injected.headers)

    return {
        "config_from_dict": config_from_dict,
        "resolved_config": resolved_config,
        "credential": credential,
        "credential_route": credential_route,
        # Chain-ordered list comprehension in the Python source (not set-derived),
        # so it is recorded verbatim; see the Rust env_sources() ordering note.
        "env_sources": describe.get("env_sources", []),
        "install_failure": install_failure,
        "has_credentials": has_credentials,
        "describe": describe,
        "is_token_provider": is_provider,
        "bearer": bearer,
        "stripped_headers": stripped_headers,
        "injected_headers": injected_headers,
    }


# (name, fact overrides). One case exercises the full verdict; the override
# marks the decision under test. Placeholder values only -- no real secrets.
CASES = [
    (
        "config_from_dict_custom_scope",
        {"config": {"data": {"scope": "  https://custom/.default  ", "exclude_interactive_browser": False}}},
    ),
    (
        "config_from_dict_default_scope",
        {"config": {"data": {"scope": "   "}, "default_scope": "  https://fallback/.default  "}},
    ),
    ("config_from_dict_no_scope", {"config": {"data": {}}}),
    (
        "resolve_config_object_wins",
        {
            "config": {
                "present": True,
                "config_scope": "  https://configured/.default  ",
                "config_exclude": False,
                "scope_kwarg": "https://argument/.default",
                "exclude_override": True,
            }
        },
    ),
    (
        "resolve_config_kwarg",
        {"config": {"scope_kwarg": "  https://argument/.default  ", "exclude_override": False}},
    ),
    (
        "credential_client_secret",
        {
            "credential": {
                "tenant": " TENANT-PLACEHOLDER ",
                "client": " CLIENT-PLACEHOLDER ",
                "secret": PLACEHOLDER_SECRET,
            }
        },
    ),
    (
        "credential_workload_identity",
        {
            "credential": {
                "tenant": PLACEHOLDER_TENANT,
                "client": PLACEHOLDER_CLIENT,
                "federated": f"  {PLACEHOLDER_FILE}  ",
            }
        },
    ),
    ("credential_managed_identity", {"credential": {"client": PLACEHOLDER_CLIENT}}),
    (
        "credential_refused_under_multiplex",
        {
            "credential": {
                "tenant": PLACEHOLDER_TENANT,
                "client": PLACEHOLDER_CLIENT,
                "multiplex": True,
            }
        },
    ),
    (
        "credential_default_chain_with_browser_kept",
        {"config": {"exclude_override": False}},
    ),
    (
        "credential_tenant_without_secret_falls_through",
        {"credential": {"tenant": PLACEHOLDER_TENANT, "client": PLACEHOLDER_CLIENT}},
    ),
    ("route_unscoped", {}),
    ("route_scoped", {"home_override": True}),
    (
        "install_missing_strict",
        {"install": {"installed": False, "allow_install": False}},
    ),
    (
        "install_lazy_fails",
        {
            "install": {
                "installed": False,
                "install_succeeds": False,
                "error": "lazy install unavailable",
            }
        },
    ),
    ("probe_timeout", {"probe": {"timed_out": True, "token": None}}),
    ("probe_error", {"probe": {"error": "credential chain exhausted", "token": None}}),
    (
        "describe_env_sources",
        {
            "env": {
                "scoped": {
                    "AZURE_FEDERATED_TOKEN_FILE": PLACEHOLDER_FILE,
                    "AZURE_TENANT_ID": " " + PLACEHOLDER_TENANT + " ",
                    "AZURE_CLIENT_ID": PLACEHOLDER_CLIENT,
                    "AZURE_CLIENT_SECRET": PLACEHOLDER_SECRET,
                },
                "process": {"IDENTITY_ENDPOINT": "http://169.254.169.254/metadata/identity/oauth2/token"},
                "timeout_seconds": 3.0,
            },
            "credential": {"tenant": PLACEHOLDER_TENANT, "client": PLACEHOLDER_CLIENT},
        },
    ),
    (
        "describe_install_failure",
        {"install": {"installed": False, "allow_install": False}},
    ),
    (
        "token_provider_callable",
        {"token": {"value_kind": "callable", "provider_kind": "ok"}},
    ),
    ("token_provider_string_key", {"token": {"value_kind": "string"}}),
    ("bearer_empty_provider", {"token": {"provider_kind": "empty"}}),
    ("headers_strip_all", {}),
    (
        "headers_inject_bearer",
        {"headers": {"headers": {"Authorization": "Bearer stale", "Accept": "application/json"}}},
    ),
    (
        "headers_inject_api_key",
        {
            "headers": {
                "headers": {"X-Api-Key": "stale", "Accept": "application/json"},
                "sends_as_api_key": True,
            }
        },
    ),
]


def collect() -> list[dict]:
    """Recompute the whole fixture from the pinned Python (deterministically)."""
    cases = []
    for name, override in CASES:
        facts = _merge(DEFAULT_FACTS, override)
        cases.append({"name": name, "facts": facts, "expected": _compute(facts)})
    return cases


def main() -> None:
    cases = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(cases, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
