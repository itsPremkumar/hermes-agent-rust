"""Record deterministic F4 auxiliary-client-registry PURE decisions from pinned Python.

Source of truth: ``agent/auxiliary_client_registry.py``. Every case *executes*
the real module-level defs below against injected facts; nothing in this
generator touches an SDK/client constructor, an OAuth credential store, the
logger, config, the environment, the clock, the filesystem, the network or a
real secret. The impure seams are patched with obvious fakes only:

  * ``REGISTRY_AUTHTYPE_ARMS`` (`:127-134`) — the real dispatch table.
  * ``_resolve_vertex_arm`` (`:25-28`) / ``_resolve_bedrock_arm`` (`:31-34`) —
    their builders and ``_route_client`` are fake functions injected into
    ``agent.auxiliary_client``; the observed decision is whether routing happened.
  * ``_log_once_debug`` (`:37-40`) — called directly with an injected ``seen``
    set and key; the real function's set mutation and debug call are captured.
  * ``_resolve_minimax_oauth_arm`` (`:43-116`) — probe state, credential
    resolution, model default/normalization, OAuth predicate, Anthropic SDK
    builder and client wrapper are all injected; the ``AuthError`` /
    unexpected-exception / ``ImportError`` fall-throughs are triggered with fake
    exceptions. The two debug-once sets are seeded and restored per case.
  * ``_resolve_plugin_oauth_arm`` (`:119-121`) — its only decision is delegation;
    the arm is recorded as ``delegate`` and the delegate itself stays Python.

Set-derived ordering (the two debug-once sets and the standalone ``seen`` set)
is normalized with ``sorted()`` in every recorded fact, so regeneration is
byte-stable. The inline expressions ``str(value or "").strip().rstrip("/")`` and
``req.model or default or "MiniMax-M3"`` are copied verbatim from the real
definitions and cross-checked against what the real function passed to its
fake seams; Rust ports them as named helpers with source citations.

Rust replay: ``rust/hermes_core/tests/aux_client_registry_parity.rs``.

Run with the pinned test python:
    <test python> migration/gen_aux_client_registry_fixtures.py
"""

from __future__ import annotations

import json
import sys
import types
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.auxiliary_client as aux  # noqa: E402
import agent.auxiliary_client_registry as reg  # noqa: E402
import hermes_cli.auth as auth  # noqa: E402
from hermes_cli.auth_constants import AuthError  # noqa: E402
from agent.auxiliary_client_registry import (  # noqa: E402
    REGISTRY_AUTHTYPE_ARMS,
    _log_once_debug,
    _resolve_bedrock_arm,
    _resolve_minimax_oauth_arm,
    _resolve_plugin_oauth_arm,
    _resolve_vertex_arm,
)

OUT = _REPO / "migration" / "fixtures" / "aux_client_registry.json"

SCHEMA = "hermes-aux-client-registry-v1"
PARTIAL = (
    "pure dispatch/gate/model/once decisions only: no SDK or client construction, "
    "no credential store, no logger write, no config, env, clock, filesystem, "
    "network or LLM call; plugin-OAuth arms are recorded as delegate"
)
SOURCE = (
    "agent.auxiliary_client_registry.py::REGISTRY_AUTHTYPE_ARMS + "
    "_resolve_vertex_arm + _resolve_bedrock_arm + _log_once_debug + "
    "_resolve_minimax_oauth_arm + _resolve_plugin_oauth_arm"
)

# Freshness fact-shape allowlists. Every recorded case carries exactly these
# keys; sorted() normalizes any set-derived iteration order.
FACT_KEYS = (
    "auth_type",
    "built_final_model",
    "client_built",
    "credentials_base_url",
    "credentials_outcome",
    "is_oauth",
    "log_key",
    "probe_access_token",
    "probe_active",
    "probe_base_url",
    "provider",
    "provider_default_model",
    "raw_codex",
    "request_model",
    "seen_absent",
    "seen_unexpected",
    "sdk_import_ok",
    "token_provider_callable",
)
EXPECTED_KEYS = (
    "arm",
    "base_url",
    "credentials_complete",
    "is_oauth",
    "log_once",
    "log_once_seen_after",
    "model_candidate",
    "outcome",
    "probe_ready",
    "raw_codex_forwarded",
    "route_kind",
    "route_model",
    "sdk_client_built",
    "unexpected_warn",
)

CLIENT = object()  # sentinel standing in for a supplied / routed client object
MINIMAX_KEY = "minimax-oauth"


def _check_shape(name: str, record: dict) -> None:
    for label, allowlist in (("facts", FACT_KEYS), ("expected", EXPECTED_KEYS)):
        actual = sorted(record[label])
        assert actual == sorted(allowlist), f"{name}: {label} keys {actual} != {sorted(allowlist)}"


def _facts(**overrides: object) -> dict:
    """One complete injected-fact bundle; cases override only what they exercise."""
    facts: dict = {
        "auth_type": "vertex",
        "provider": "aux-demo",
        "request_model": None,
        "raw_codex": False,
        "client_built": True,
        "built_final_model": "vertex-final",
        "probe_active": False,
        "probe_access_token": None,
        "probe_base_url": None,
        "provider_default_model": None,
        "credentials_outcome": "resolved",
        "credentials_base_url": None,
        "token_provider_callable": True,
        "sdk_import_ok": True,
        "is_oauth": False,
        "seen_absent": [],
        "seen_unexpected": [],
        "log_key": MINIMAX_KEY,
    }
    facts.update(overrides)
    assert sorted(facts) == sorted(FACT_KEYS)
    return facts


def _py_str_or_empty(value: object) -> str:
    """The truthy half of Python's ``str(value or "")``."""
    if not value:
        return ""
    return value if isinstance(value, str) else str(value)


def _normalized_base_url(value: object) -> str:
    """Inline expression at auxiliary_client_registry.py:69 and :100."""
    return _py_str_or_empty(value).strip().rstrip("/")


def _probe_log_once(key: str, seen_values: list[str]) -> tuple[bool, list[str]]:
    """Drive the real ``_log_once_debug`` over an injected, isolated ``seen`` set."""
    seen = set(seen_values)
    calls: list[str] = []
    with patch.object(reg.logger, "debug", side_effect=lambda msg, *a, **k: calls.append(msg)):
        _log_once_debug(seen, key, "FAKE-ONCE-DEBUG-MSG")
    return bool(calls), sorted(seen)


def _run_arm(case: dict) -> tuple[object, dict]:
    """Execute the real selected arm with all late-imported seams faked."""
    facts = case["facts"]
    cap: dict = {
        "route_calls": [],
        "build_vertex": [],
        "build_bedrock": [],
        "build_anthropic": [],
        "probe_calls": 0,
        "state_calls": [],
        "credentials_calls": [],
        "normalize_calls": [],
        "model_default_calls": [],
        "oauth_calls": [],
        "probe_stub_kwargs": [],
        "anthropic_client_kwargs": [],
        "debug_calls": [],
        "warning_calls": [],
    }

    req = SimpleNamespace(
        provider=facts["provider"],
        model=facts["request_model"],
        raw_codex=facts["raw_codex"],
    )

    state: object = None
    if facts["probe_access_token"] is not None or facts["probe_base_url"] is not None:
        state = {}
        if facts["probe_access_token"] is not None:
            state["access_token"] = facts["probe_access_token"]
        if facts["probe_base_url"] is not None:
            state["inference_base_url"] = facts["probe_base_url"]

    def route(inner_req, client, final_model):
        cap["route_calls"].append((client, final_model))
        return ("ROUTED", final_model)

    def build_vertex(provider, model):
        cap["build_vertex"].append((provider, model))
        return (CLIENT if facts["client_built"] else None, facts["built_final_model"])

    def build_bedrock(provider, model, *, raw_codex=False):
        cap["build_bedrock"].append((provider, model, raw_codex))
        return (CLIENT if facts["client_built"] else None, facts["built_final_model"])

    def probe_active():
        cap["probe_calls"] += 1
        return facts["probe_active"]

    def get_state(name):
        cap["state_calls"].append(name)
        return state

    def normalize(candidate, provider):
        cap["normalize_calls"].append((candidate, provider))
        return candidate  # identity: real normalization lives in auxiliary_client

    def get_default(provider):
        cap["model_default_calls"].append(provider)
        return facts["provider_default_model"]

    def route_is_oauth(base_url, token_provider):
        cap["oauth_calls"].append((base_url, token_provider))
        return facts["is_oauth"]

    def resolve_credentials(*, as_token_provider):
        cap["credentials_calls"].append(as_token_provider)
        outcome = facts["credentials_outcome"]
        if outcome == "auth_error":
            raise AuthError("FAKE-ABSENT-CREDENTIALS")
        if outcome == "unexpected":
            raise RuntimeError("FAKE-UNEXPECTED-FAILURE")
        token_provider = (lambda: "FAKE-TOKEN") if facts["token_provider_callable"] else "not-callable"
        return {"api_key": token_provider, "base_url": facts["credentials_base_url"]}

    def probe_stub(*, api_key, base_url):
        cap["probe_stub_kwargs"].append((api_key, base_url))
        return SimpleNamespace(api_key=api_key, base_url=base_url)

    def build_anthropic(token_provider, base_url):
        cap["build_anthropic"].append((token_provider, base_url))
        if not facts["sdk_import_ok"]:
            raise ImportError("FAKE-SDK-ABSENT")
        return CLIENT

    def anthropic_client(*args, **kwargs):
        cap["anthropic_client_kwargs"].append((args, kwargs))
        return SimpleNamespace(args=args, kwargs=kwargs)

    fake_credentials = types.ModuleType("agent.anthropic_credentials")
    fake_credentials.anthropic_route_is_oauth = route_is_oauth
    fake_adapter = types.ModuleType("agent.anthropic_adapter")
    fake_adapter.build_anthropic_client = build_anthropic

    with (
        patch.object(aux, "_route_client", side_effect=route),
        patch.object(aux, "_build_vertex_client", side_effect=build_vertex),
        patch.object(aux, "_build_bedrock_client", side_effect=build_bedrock),
        patch.object(aux, "_aux_probe_active", side_effect=probe_active),
        patch.object(aux, "_normalize_resolved_model", side_effect=normalize),
        patch.object(aux, "_get_aux_model_for_provider", side_effect=get_default),
        patch.object(aux, "_AuxProbeClientStub", side_effect=probe_stub),
        patch.object(aux, "AnthropicAuxiliaryClient", side_effect=anthropic_client),
        patch.object(auth, "get_provider_auth_state", side_effect=get_state),
        patch.object(auth, "resolve_minimax_oauth_runtime_credentials", side_effect=resolve_credentials),
        patch.object(reg, "_LOGGED_MINIMAX_ABSENT_KEYS", set(facts["seen_absent"])),
        patch.object(reg, "_LOGGED_MINIMAX_UNEXPECTED_KEYS", set(facts["seen_unexpected"])),
        patch.object(reg.logger, "debug", side_effect=lambda msg, *a, **k: cap["debug_calls"].append(msg)),
        patch.object(reg.logger, "warning", side_effect=lambda msg, *a, **k: cap["warning_calls"].append(msg)),
        patch.dict(
            sys.modules,
            {
                "agent.anthropic_credentials": fake_credentials,
                "agent.anthropic_adapter": fake_adapter,
            },
        ),
    ):
        auth_type = facts["auth_type"]
        if auth_type == "vertex":
            result = _resolve_vertex_arm(req)
        elif auth_type == "aws_sdk":
            result = _resolve_bedrock_arm(req)
        elif auth_type == "oauth_minimax":
            result = _resolve_minimax_oauth_arm(req)
        elif auth_type in ("oauth_device_code", "oauth_external"):
            # Recording the delegation only: the delegate lives in
            # auxiliary_plugin_oauth.py and is a separate (F3) port.
            assert REGISTRY_AUTHTYPE_ARMS[auth_type] is _resolve_plugin_oauth_arm
            result = None
        else:
            assert auth_type not in REGISTRY_AUTHTYPE_ARMS
            result = None
    return result, cap


def python_expected(case: dict) -> dict:
    """Derive every expected field from the real arm's observed decisions."""
    facts = case["facts"]
    _result, cap = case["_run"]
    auth_type = facts["auth_type"]
    is_registered = auth_type in REGISTRY_AUTHTYPE_ARMS
    arm = auth_type if is_registered else None
    outcome = "route" if cap["route_calls"] else "absent"
    if auth_type in ("oauth_device_code", "oauth_external"):
        outcome = "delegate"

    base_url = ""
    candidate = ""
    probe_ready = False
    credentials_complete = False
    sdk_client_built = False
    unexpected_warn = False
    raw_codex_forwarded = False

    if auth_type == "aws_sdk":
        assert cap["build_bedrock"] and cap["build_bedrock"][0][2] == facts["raw_codex"]
        raw_codex_forwarded = bool(facts["raw_codex"])
        route_kind = "bedrock"
    elif auth_type == "vertex":
        assert cap["build_vertex"]
        route_kind = "vertex"
    elif auth_type in ("oauth_device_code", "oauth_external"):
        route_kind = "plugin_oauth"
    elif not is_registered:
        route_kind = "none"
    else:
        assert cap["probe_calls"] >= 1
        # Persisted state is read only in probe mode; the normal arm reads the
        # runtime credential resolver instead.
        assert cap["state_calls"] == ([MINIMAX_KEY] if facts["probe_active"] else [])
        base_url = _normalized_base_url(
            facts["probe_base_url"] if facts["probe_active"] else facts["credentials_base_url"]
        )
        probe_ready = bool(facts["probe_active"]) and bool(facts["probe_access_token"]) and bool(base_url)
        if facts["probe_active"]:
            route_kind = "minimax_probe_stub" if outcome == "route" else "minimax_probe_absent"
            if outcome == "route":
                assert cap["probe_stub_kwargs"][-1][1] == base_url
        elif facts["credentials_outcome"] == "auth_error":
            route_kind = "minimax_auth_error"
        elif facts["credentials_outcome"] == "unexpected":
            route_kind = "minimax_unexpected"
            unexpected_warn = MINIMAX_KEY not in facts["seen_unexpected"]
            assert unexpected_warn == bool(cap["warning_calls"])
        else:
            credentials_complete = bool(facts["token_provider_callable"]) and bool(base_url)
            assert bool(cap["build_anthropic"]) == credentials_complete
            if not credentials_complete:
                route_kind = "minimax_incomplete"
            elif not facts["sdk_import_ok"]:
                route_kind = "minimax_import_error"
            else:
                sdk_client_built = True
                route_kind = "minimax_anthropic"
                assert cap["anthropic_client_kwargs"][-1][0][3] == base_url
                assert cap["oauth_calls"][-1][1] is not None
                assert cap["anthropic_client_kwargs"][-1][1]["is_oauth"] == facts["is_oauth"]
        if route_kind in ("minimax_probe_stub", "minimax_anthropic"):
            candidate = str(facts["request_model"] or facts["provider_default_model"] or "MiniMax-M3")
            assert cap["normalize_calls"][-1][0] == (
                facts["request_model"] or facts["provider_default_model"] or "MiniMax-M3"
            )

    assert bool(cap["route_calls"]) == (outcome == "route"), case["name"]
    log_once, seen_after = _probe_log_once(facts["log_key"], facts["seen_absent"])
    route_model = cap["route_calls"][0][1] if cap["route_calls"] else ""
    return {
        "arm": arm,
        "base_url": base_url,
        "credentials_complete": credentials_complete,
        "is_oauth": facts["is_oauth"],
        "log_once": log_once,
        "log_once_seen_after": seen_after,
        "model_candidate": candidate,
        "outcome": outcome,
        "probe_ready": probe_ready,
        "raw_codex_forwarded": raw_codex_forwarded,
        "route_kind": route_kind,
        "route_model": route_model,
        "sdk_client_built": sdk_client_built,
        "unexpected_warn": unexpected_warn,
    }


def _case(name: str, facts: dict) -> dict:
    record = {"name": name, "facts": facts}
    record["_run"] = _run_arm(record)
    record["expected"] = python_expected(record)
    _check_shape(name, record)
    return {"name": name, "facts": facts, "expected": record["expected"]}


def build_cases() -> list[dict]:
    """22 deterministic cases spanning every helper and decision branch."""
    return [
        _case("vertex_route", _facts()),
        _case("vertex_client_absent", _facts(client_built=False)),
        _case(
            "bedrock_route_raw_codex",
            _facts(auth_type="aws_sdk", raw_codex=True, built_final_model="bedrock-final"),
        ),
        _case(
            "bedrock_absent_raw_codex",
            _facts(auth_type="aws_sdk", raw_codex=True, client_built=False),
        ),
        _case("unregistered_auth_type_is_absent", _facts(auth_type="api_key")),
        _case("plugin_oauth_device_code_delegates", _facts(auth_type="oauth_device_code")),
        _case("plugin_oauth_external_delegates", _facts(auth_type="oauth_external")),
        _case(
            "probe_ready_explicit_model",
            _facts(
                auth_type="oauth_minimax",
                probe_active=True,
                probe_access_token="FAKE-TOKEN",
                probe_base_url="https://minimax.invalid/v1/",
                request_model="MiniMax-M3-Custom",
                is_oauth=True,
            ),
        ),
        _case(
            "probe_missing_access_token",
            _facts(
                auth_type="oauth_minimax",
                probe_active=True,
                probe_access_token=None,
                probe_base_url="https://minimax.invalid/v1",
            ),
        ),
        _case(
            "probe_missing_base_url",
            _facts(
                auth_type="oauth_minimax",
                probe_active=True,
                probe_access_token="FAKE-TOKEN",
                probe_base_url="",
            ),
        ),
        _case(
            "probe_provider_default_with_trailing_slashes",
            _facts(
                auth_type="oauth_minimax",
                probe_active=True,
                probe_access_token="FAKE-TOKEN",
                probe_base_url="  https://minimax.invalid/v1///  ",
                provider_default_model="provider-default",
            ),
        ),
        _case(
            "probe_literal_model_fallback",
            _facts(
                auth_type="oauth_minimax",
                probe_active=True,
                probe_access_token="FAKE-TOKEN",
                probe_base_url="https://minimax.invalid/v1",
            ),
        ),
        _case(
            "normal_route_is_oauth",
            _facts(
                auth_type="oauth_minimax",
                credentials_base_url="https://minimax.invalid/v1/",
                request_model="model-a",
                is_oauth=True,
            ),
        ),
        _case(
            "normal_non_callable_token_provider",
            _facts(
                auth_type="oauth_minimax",
                credentials_base_url="https://minimax.invalid/v1",
                token_provider_callable=False,
            ),
        ),
        _case(
            "normal_empty_credentials_base_url",
            _facts(auth_type="oauth_minimax", credentials_base_url=None),
        ),
        _case(
            "normal_auth_error_seen_key",
            _facts(
                auth_type="oauth_minimax",
                credentials_outcome="auth_error",
                seen_absent=[MINIMAX_KEY],
            ),
        ),
        _case(
            "normal_unexpected_exception_warns_once",
            _facts(auth_type="oauth_minimax", credentials_outcome="unexpected"),
        ),
        _case(
            "normal_unexpected_exception_already_seen",
            _facts(
                auth_type="oauth_minimax",
                credentials_outcome="unexpected",
                seen_unexpected=[MINIMAX_KEY],
            ),
        ),
        _case(
            "normal_sdk_import_error",
            _facts(
                auth_type="oauth_minimax",
                credentials_base_url="https://minimax.invalid/v1",
                sdk_import_ok=False,
            ),
        ),
        _case(
            "normal_trailing_slashes_and_default_model",
            _facts(
                auth_type="oauth_minimax",
                credentials_base_url="HTTPS://MINIMAX.INVALID:443/v1///",
                request_model="",
                provider_default_model="default-model",
            ),
        ),
        _case(
            "probe_seen_key_stays_silent",
            _facts(
                auth_type="oauth_minimax",
                probe_active=True,
                probe_access_token=None,
                probe_base_url="https://minimax.invalid/v1",
                seen_absent=[MINIMAX_KEY],
            ),
        ),
        _case(
            "normal_default_model_fallback",
            _facts(
                auth_type="oauth_minimax",
                credentials_base_url="https://minimax.invalid/v1",
                provider_default_model="aux-default",
            ),
        ),
    ]


def _verify_python_contract() -> None:
    """Pin the helper behaviour the Rust port relies on (drift fails generation)."""
    assert set(REGISTRY_AUTHTYPE_ARMS) == {
        "vertex",
        "aws_sdk",
        "oauth_minimax",
        "oauth_device_code",
        "oauth_external",
    }
    assert REGISTRY_AUTHTYPE_ARMS["vertex"] is _resolve_vertex_arm
    assert REGISTRY_AUTHTYPE_ARMS["aws_sdk"] is _resolve_bedrock_arm
    assert REGISTRY_AUTHTYPE_ARMS["oauth_minimax"] is _resolve_minimax_oauth_arm
    assert REGISTRY_AUTHTYPE_ARMS["oauth_device_code"] is _resolve_plugin_oauth_arm
    assert REGISTRY_AUTHTYPE_ARMS["oauth_external"] is _resolve_plugin_oauth_arm
    assert _log_once_debug.__module__ == "agent.auxiliary_client_registry"
    assert _normalized_base_url(" https://example.invalid/v1/// ") == "https://example.invalid/v1"
    assert _normalized_base_url(None) == ""
    called, after = _probe_log_once("k", [])
    assert called and after == ["k"]
    called, after = _probe_log_once("k", ["k", "a"])
    assert not called and after == ["a", "k"]


def build_fixture() -> dict:
    _verify_python_contract()
    cases = build_cases()
    assert 15 <= len(cases) <= 25, f"expected 15-25 cases, got {len(cases)}"
    assert len({case["name"] for case in cases}) == len(cases)
    return {"schema": SCHEMA, "partial": PARTIAL, "source": SOURCE, "cases": cases}


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fixture['cases'])} cases")


if __name__ == "__main__":
    main()
