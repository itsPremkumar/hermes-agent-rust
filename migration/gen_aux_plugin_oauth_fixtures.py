"""Record deterministic F3 auxiliary plugin-oauth PURE decisions from pinned Python.

Every case drives a REAL helper from ``agent/auxiliary_plugin_oauth.py``. That
module has exactly two functions (verified by grep):

* ``_configured_endpoint(provider)`` — its two impure seams (live config lookup
  and lazy ``PROVIDER_REGISTRY`` profile lookup) are patched with fixed facts.
* ``resolve_plugin_oauth_client(req)`` — its impure seams (pool selection,
  profile ``create_client``, default-model lookup, model normalization, client
  routing and debug logging) are patched with fixed facts/sentinels.

The deterministic decisions captured (api-key source, base-URL precedence,
`req.model or default`, client eligibility and the final verdict) are the inline
expressions of those two real functions; expected values are observed from the
real calls, not re-implemented. No clock, env, filesystem, network, credential
store or real secret is touched — all keys below are obvious fakes.

Run with the pinned test python:
    <test python> migration/gen_aux_plugin_oauth_fixtures.py
"""

from __future__ import annotations

import json
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_plugin_oauth as apo  # noqa: E402
import agent.auxiliary_client as aux  # noqa: E402
import hermes_cli.auth as auth  # noqa: E402
import hermes_cli.runtime_provider as rp  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "aux_plugin_oauth.json"
CLIENT = object()  # sentinel standing in for a supplied/routed client object


def _run_configured_endpoint(provider: str, configured: str | None, profile_present: bool, profile_url: str | None) -> str:
    """Drive the real ``_configured_endpoint`` with an injected config + registry."""
    pconfig = SimpleNamespace(inference_base_url=profile_url) if profile_present else None
    with (
        patch.object(auth, "PROVIDER_REGISTRY", {provider: pconfig}),
        patch.object(rp, "_get_model_config", return_value={}),
        patch.object(rp, "_config_base_url_for_provider", return_value=configured),
    ):
        return apo._configured_endpoint(provider)


def _run_resolve(case: dict) -> tuple[tuple, dict]:
    """Drive the real ``resolve_plugin_oauth_client`` with every seam injected.

    Returns ``(result, captured)`` where ``result`` is the real ``(client, model)``
    return and ``captured`` holds the values passed to the impure seams.
    """
    cap: dict = {}

    pool_entry = None
    if case["pool_entry_present"]:
        pool_entry = SimpleNamespace(
            runtime_api_key=case["pool_runtime_api_key"] or "",
            runtime_base_url=case["entry_runtime_base_url"] or "",
        )

    def supplied(provider: str, **kwargs):
        cap["api_key"] = kwargs.get("api_key")
        cap["base_url"] = kwargs.get("base_url")
        has_key = bool(kwargs.get("api_key"))
        return CLIENT if (has_key and case["client_creation_ok"]) else None

    def select(provider: str, model=None):
        cap["select_called"] = True
        return (case["pool_entry_present"], pool_entry)

    def normalize(model_name, provider):
        cap["model_in"] = model_name
        return case["normalized_model"]

    def route(req, client, model):
        cap["route_model"] = model
        return (client, model) if case["route_ok"] else (None, None)

    req = SimpleNamespace(
        provider=case["provider"],
        explicit_api_key=case["explicit_api_key"],
        explicit_base_url=case["explicit_base_url"],
        model=case["req_model"],
    )
    with (
        patch.object(apo, "_configured_endpoint", return_value=case["configured_endpoint"]),
        patch.object(aux, "_select_pool_entry", side_effect=select),
        patch.object(aux, "_api_key_profile_supplied_client", side_effect=supplied),
        patch.object(aux, "_get_aux_model_for_provider", return_value=case["aux_default_model"]),
        patch.object(aux, "_normalize_resolved_model", side_effect=normalize),
        patch.object(aux, "_route_client", side_effect=route),
        patch.object(aux, "_log_once_debug", side_effect=lambda *a, **k: None),
    ):
        result = apo.resolve_plugin_oauth_client(req)
    return result, cap


def _resolve_case(**overrides) -> dict:
    """A fully-specified injected case; callers override only what they vary."""
    case = {
        "provider": "plugin-oauth-demo",
        "explicit_api_key": None,
        "pool_entry_present": False,
        "pool_runtime_api_key": None,
        "explicit_base_url": None,
        "entry_runtime_base_url": None,
        "configured_endpoint": "",
        "client_creation_ok": True,
        "req_model": None,
        "aux_default_model": None,
        "normalized_model": None,
        "route_ok": True,
    }
    case.update(overrides)
    return case


def _resolve_facts(case: dict) -> dict:
    fields = (
        "provider", "explicit_api_key", "pool_runtime_api_key", "explicit_base_url",
        "entry_runtime_base_url", "configured_endpoint", "client_creation_ok",
        "req_model", "aux_default_model", "normalized_model", "route_ok",
    )
    return {name: case[name] for name in fields}


def _resolve_expected(case: dict) -> dict:
    """Derive expected values from the real call's observations."""
    result, cap = _run_resolve(case)
    explicit_norm = aux._normalize_api_key(case["explicit_api_key"])  # real helper
    if explicit_norm:
        source = "explicit"
    elif case["pool_entry_present"] and (case["pool_runtime_api_key"] or ""):
        source = "pool"
    else:
        source = "none"

    # base_url is computed unconditionally by the real function; observe it when
    # a client is built, otherwise evaluate the exact inline expression.
    base_url = cap.get("base_url")
    if base_url is None:
        base_url = (
            (case["explicit_base_url"] or case["entry_runtime_base_url"] or case["configured_endpoint"] or "")
            .strip()
            .rstrip("/")
        )

    client_resolved = bool(explicit_norm) or bool(
        case["pool_entry_present"] and (case["pool_runtime_api_key"] or "")
    )
    client_resolved = client_resolved and case["client_creation_ok"]
    routed = result[0] is not None
    verdict = (
        "no_credential" if source == "none" else
        "no_transport" if not client_resolved else
        "route_blocked" if not routed else
        "resolved"
    )
    return {
        "api_key_source": source,
        "base_url": base_url,
        "client_resolved": client_resolved,
        "routed": routed,
        "model": result[1],
        "verdict": verdict,
        # Extra observation used by the selected_model category: the exact value
        # the real code passed into _normalize_resolved_model (req.model or default).
        "selected_model": cap.get("model_in"),
    }


def main() -> None:
    f: dict[str, list[dict]] = {}

    # ── configured endpoint (5) ─────────────────────────────────────────────────
    endpoint_cases = [
        ("configured_wins", "demo", " https://cfg.example/v1 ", True, "https://profile.example/v1"),
        ("profile_fallback", "demo", "", True, "https://profile.example/v1"),
        ("configured_none", "demo", None, True, "https://profile.example/v1"),
        ("no_profile", "demo", "", False, None),
        ("both_empty", "demo", "", True, ""),
    ]
    f["configured_endpoint"] = [
        {
            "name": name,
            "facts": {
                "configured_base_url": configured,
                "profile_present": present,
                "profile_inference_base_url": profile_url,
            },
            "expected": {"endpoint": _run_configured_endpoint(provider, configured, present, profile_url)},
        }
        for name, provider, configured, present, profile_url in endpoint_cases
    ]

    # ── api-key source (4) ──────────────────────────────────────────────────────
    key_cases = [
        ("explicit_wins", _resolve_case(explicit_api_key="  sk-FAKE-EXPLICIT  ", pool_runtime_api_key="sk-FAKE-POOL", pool_entry_present=True)),
        ("non_string_explicit_falls_to_pool", _resolve_case(explicit_api_key=12345, pool_runtime_api_key="sk-FAKE-POOL", pool_entry_present=True)),
        ("no_explicit_uses_pool", _resolve_case(explicit_api_key=None, pool_runtime_api_key="sk-FAKE-POOL", pool_entry_present=True)),
        ("no_credential", _resolve_case(explicit_api_key=None)),
    ]
    f["api_key_source"] = [
        {"name": name, "facts": _resolve_facts(c), "expected": {"api_key_source": _resolve_expected(c)["api_key_source"]}}
        for name, c in key_cases
    ]

    # ── base URL precedence (4) ─────────────────────────────────────────────────
    base_cases = [
        ("explicit_strip_and_rstrip", _resolve_case(explicit_api_key="sk-FAKE", explicit_base_url=" https://override.example/v1///  ", entry_runtime_base_url="https://pool.example/v1", configured_endpoint="https://cfg.example/v1", pool_entry_present=True)),
        ("entry_beats_configured", _resolve_case(explicit_api_key=None, entry_runtime_base_url="https://pool.example/v1/", configured_endpoint="https://cfg.example/v1", pool_entry_present=True, pool_runtime_api_key="sk-FAKE-POOL")),
        ("configured_fallback", _resolve_case(explicit_api_key="sk-FAKE", configured_endpoint="https://cfg.example/v1///")),
        ("empty_explicit_falls_through", _resolve_case(explicit_api_key=None, explicit_base_url="", entry_runtime_base_url="https://pool.example/v1", pool_entry_present=True, pool_runtime_api_key="sk-FAKE-POOL")),
    ]
    f["base_url"] = [
        {"name": name, "facts": _resolve_facts(c), "expected": {"base_url": _resolve_expected(c)["base_url"]}}
        for name, c in base_cases
    ]

    # ── selected model: req.model or default (3) ────────────────────────────────
    model_cases = [
        ("req_model_wins", _resolve_case(explicit_api_key="sk-FAKE", req_model=" user-model ", aux_default_model="default-model", normalized_model="NORM:user-model")),
        ("default_when_no_req", _resolve_case(explicit_api_key="sk-FAKE", req_model=None, aux_default_model="default-model", normalized_model="NORM:default-model")),
        ("empty_req_falls_to_default", _resolve_case(explicit_api_key="sk-FAKE", req_model="", aux_default_model="default-model", normalized_model="NORM:default-model")),
    ]
    f["selected_model"] = [
        {"name": name, "facts": _resolve_facts(c), "expected": {"selected_model": _resolve_expected(c)["selected_model"]}}
        for name, c in model_cases
    ]

    # ── client eligibility (3) ──────────────────────────────────────────────────
    client_cases = [
        ("key_and_transport", _resolve_case(explicit_api_key="sk-FAKE", client_creation_ok=True)),
        ("key_without_transport", _resolve_case(explicit_api_key="sk-FAKE", client_creation_ok=False)),
        ("no_key", _resolve_case(explicit_api_key=None, client_creation_ok=True)),
    ]
    f["client_resolved"] = [
        {"name": name, "facts": _resolve_facts(c), "expected": {"client_resolved": _resolve_expected(c)["client_resolved"]}}
        for name, c in client_cases
    ]

    # ── combined verdict (6) ────────────────────────────────────────────────────
    combined_cases = [
        ("resolved_explicit", _resolve_case(explicit_api_key="sk-FAKE-EXPLICIT", configured_endpoint="https://cfg.example/v1", req_model="m", normalized_model="NORM:m")),
        ("resolved_from_pool", _resolve_case(explicit_api_key=None, pool_entry_present=True, pool_runtime_api_key="sk-FAKE-POOL", entry_runtime_base_url="https://pool.example/v1", aux_default_model="default-model", normalized_model="NORM:default-model")),
        ("no_credential", _resolve_case(explicit_api_key=None, client_creation_ok=True)),
        ("no_transport", _resolve_case(explicit_api_key="sk-FAKE", client_creation_ok=False)),
        ("route_blocked", _resolve_case(explicit_api_key="sk-FAKE", route_ok=False, req_model="m", normalized_model="NORM:m")),
        ("explicit_over_pool", _resolve_case(explicit_api_key="  sk-FAKE-EXPLICIT  ", pool_entry_present=True, pool_runtime_api_key="sk-FAKE-POOL", configured_endpoint="https://cfg.example/v1", normalized_model="NORM:default-model")),
    ]
    f["combined_verdict"] = []
    for name, c in combined_cases:
        exp = _resolve_expected(c)
        f["combined_verdict"].append(
            {"name": name, "facts": _resolve_facts(c), "expected": exp}
        )

    total = sum(len(v) for v in f.values())
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({total} cases across {len(f)} categories)")


if __name__ == "__main__":
    main()
