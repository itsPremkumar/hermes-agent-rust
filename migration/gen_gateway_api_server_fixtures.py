"""Record the pure decision core for the OPENAI-COMPATIBLE API SERVER (F3-API).

This generator is **stdlib-only** and reads the real Python sources with :mod:`ast`:
the route table, the boolean/content vocabularies, the usage keys and the
error/streaming literals are *extracted from the live source* (not retyped), and
an assert block pins every branch the Rust core ports. A drift in any of the
sources below fails generation loudly instead of silently recording a stale
model.

Sources read with ast (never imported):
  ``gateway/platforms/api_server.py`` (route table, auth gate, profile prefix,
  request validation, usage payloads, model-route parsing, session ids),
  ``gateway/platforms/api_server_openai_routes.py`` (finish_reason, response
  status, chat/responses parsing, SSE selection, tool-call round trip),
  ``gateway/platforms/api_server_profile_prefix.py`` (prefix constants + ladder),
  ``gateway/relay/ws_transport.py`` (profile stamped on inbound frames),
  ``gateway/AGENTS.md`` (profile-scope invariants).

Codecs read and reused (NOT duplicated here): ``rust/hermes_providers/src/sse.rs``
(provider SSE / error finish reasons), ``usage_ledger.rs`` (usage normalization),
``relay.rs`` (api-mode -> Relay operation), ``profile_helpers.rs`` (model id
normalization) and ``endpoint_resolve.rs`` (endpoint host facts).

The Rust replay is ``rust/hermes_backend/src/gateway_api_server.rs`` +
``rust/hermes_backend/tests/gateway_api_server_parity.rs``; the freshness guard
is ``migration/test_gateway_api_server_parity.py``.

Purity: no env, filesystem read beyond the pinned sources, clock, config,
catalog, store, socket, network, thread or secret value is consulted by the
mirror. Credentials are opaque presence/match facts; no verdict field carries a
token, key or API key value.

Run with any Python 3.11+:
    python migration/gen_gateway_api_server_fixtures.py
"""

from __future__ import annotations

import ast
import copy
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_api_server.json"

SCHEMA = "hermes-gateway-api-server-v1"
SOURCE = [
    "gateway/platforms/api_server.py::_http_route_table (method/path/handler rows + /p/{profile} mirrors)",
    "gateway/platforms/api_server.py::_check_auth / _expected_api_key / _resolve_request_profile",
    "gateway/platforms/api_server.py::_coerce_request_bool / _normalize_multimodal_content / _content_has_visible_payload",
    "gateway/platforms/api_server.py::_chat_usage_payload / _responses_usage_payload / _error_response / _openai_error",
    "gateway/platforms/api_server.py::_request_agent_overrides / _parse_model_routes / _resolve_route / _split_provider_prefixed_model",
    "gateway/platforms/api_server.py::_request_route_conflict_error / _derive_chat_session_id / _make_request_fingerprint",
    "gateway/platforms/api_server_openai_routes.py::_finish_reason / _result_flags / _response_status / _hermes_extras",
    "gateway/platforms/api_server_openai_routes.py::_parse_chat_messages / _parse_responses_input / _extract_output_items",
    "gateway/platforms/api_server_openai_routes.py::_handle_chat_completions / _handle_responses (SSE vs JSON)",
    "gateway/platforms/api_server_openai_routes.py::_TAG_HANDLERS / emit_tool_started / emit_tool_completed / _trim_tool_items",
    "gateway/platforms/api_server_profile_prefix.py::DEFAULT_PROFILE_HANDLE / UNKNOWN_PROFILE_* / resolve_request_profile",
    "gateway/relay/ws_transport.py::_event_from_wire / _passthrough_from_wire (profile stamped off the wire)",
    "gateway/AGENTS.md::scope is bound per profile activity; multiplex env reads fail closed",
    "rust/hermes_providers/src/{sse,usage_ledger,relay,profile_helpers,endpoint_resolve}.rs (pure codecs; reused, not duplicated)",
]
PARTIAL = (
    "no env/fs/clock/catalog/store/socket/network/config/secret reads; credentials are opaque "
    "presence/match facts; real HTTP serving, aiohttp middleware, idempotency caches, stores, "
    "uuid/time ids, agent turns and provider codecs stay host-side"
)


# ---------------------------------------------------------------------------
# ast extraction + freshness asserts
# ---------------------------------------------------------------------------


def _parse(rel: str) -> ast.Module:
    return ast.parse((_REPO / rel).read_text(encoding="utf-8"), filename=rel)


def _text(rel: str) -> str:
    return (_REPO / rel).read_text(encoding="utf-8")


def _assignments(tree: ast.Module) -> dict[str, ast.AST | None]:
    out: dict[str, ast.AST | None] = {}
    for node in tree.body:
        if isinstance(node, ast.Assign):
            targets = node.targets
        elif isinstance(node, ast.AnnAssign):
            targets = [node.target]
        else:
            continue
        for target in targets:
            if isinstance(target, ast.Name):
                out[target.id] = node.value
    return out


def _functions(tree: ast.Module) -> set[str]:
    return {
        node.name
        for node in ast.walk(tree)
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _lit(node: ast.AST | None) -> Any:
    """Evaluate a top-level literal, unwrapping ``frozenset({...})`` / ``set(...)``."""
    if node is None:
        return None
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in {"frozenset", "set", "tuple"}
        and node.args
    ):
        return _lit(node.args[0])
    try:
        return ast.literal_eval(node)
    except (ValueError, TypeError, SyntaxError):
        return None


def _route_table(tree: ast.Module) -> list[tuple[str, str, str]]:
    """Extract the static (method, path, handler-name) rows from _http_route_table."""
    fn = next(
        node
        for node in ast.walk(tree)
        if isinstance(node, ast.FunctionDef) and node.name == "_http_route_table"
    )
    rows = next(
        node
        for node in ast.walk(fn)
        if isinstance(node, (ast.Assign, ast.AnnAssign))
        and isinstance(getattr(node, "value", None), ast.List)
    )
    out: list[tuple[str, str, str]] = []
    for element in rows.value.elts:
        if not isinstance(element, ast.Tuple) or len(element.elts) < 2:
            continue
        method, path = _lit(element.elts[0]), _lit(element.elts[1])
        handler = ""
        if len(element.elts) > 2 and isinstance(element.elts[2], ast.Attribute):
            handler = element.elts[2].attr
        elif len(element.elts) > 2 and isinstance(element.elts[2], ast.Call):
            handler = "dynamic"
        out.append((str(method), str(path), handler))
    return out


_API_TREE = _parse("gateway/platforms/api_server.py")
_ROUTES_TREE = _parse("gateway/platforms/api_server_openai_routes.py")
_PREFIX_TREE = _parse("gateway/platforms/api_server_profile_prefix.py")
_WS_TREE = _parse("gateway/relay/ws_transport.py")
_API = _assignments(_API_TREE)
_ROUTES = _assignments(_ROUTES_TREE)
_PREFIX = _assignments(_PREFIX_TREE)
_WS = _assignments(_WS_TREE)


def _assert_sources() -> None:
    """Fail loudly if any pinned source fact the mirror/Rust core relies on drifts."""
    api_src = _text("gateway/platforms/api_server.py")
    routes_src = _text("gateway/platforms/api_server_openai_routes.py")
    prefix_src = _text("gateway/platforms/api_server_profile_prefix.py")
    ws_src = _text("gateway/relay/ws_transport.py")

    # Numeric / vocabulary constants (the only defaults the pure core owns).
    assert _lit(_API["MAX_REQUEST_BYTES"]) == 10_000_000
    assert _lit(_API["CHAT_COMPLETIONS_SSE_KEEPALIVE_SECONDS"]) == 10.0
    assert _lit(_API["MAX_NORMALIZED_TEXT_LENGTH"]) == 65_536
    assert _lit(_API["MAX_CONTENT_LIST_SIZE"]) == 1_000
    assert _lit(_API["DEFAULT_HOST"]) == "127.0.0.1"
    assert _lit(_API["DEFAULT_PORT"]) == 8642
    assert _lit(_API["_TRUE_REQUEST_BOOL_STRINGS"]) == {"1", "true", "yes", "on"}
    assert _lit(_API["_FALSE_REQUEST_BOOL_STRINGS"]) == {"0", "false", "no", "off"}
    assert _lit(_API["_TEXT_PART_TYPES"]) == {"text", "input_text", "output_text"}
    assert _lit(_API["_IMAGE_PART_TYPES"]) == {"image_url", "input_image"}
    assert _lit(_API["_FILE_PART_TYPES"]) == {"file", "input_file"}
    assert _lit(_API["_USAGE_TOKEN_KEYS"]) == ("input_tokens", "output_tokens", "total_tokens")
    assert "_MAX_SESSION_HEADER_LEN = 256" in api_src

    # Helpers the mirror ports one-for-one.
    for hook in (
        "_coerce_request_bool", "_normalize_chat_content", "_normalize_multimodal_content",
        "_content_has_visible_payload", "_multimodal_validation_error", "_openai_error",
        "_error_response", "_invalid_request", "_chat_usage_payload", "_responses_usage_payload",
        "_check_auth", "_expected_api_key", "_resolve_request_profile", "_parse_model_routes",
        "_resolve_route", "_split_provider_prefixed_model", "_request_agent_overrides",
        "_request_route_conflict_error", "_derive_chat_session_id", "_make_request_fingerprint",
        "_http_route_table", "_resolve_model_name",
    ):
        assert hook in _functions(_API_TREE), hook

    # The static route table is the core's dispatch authority; the /p/ mirrors are
    # registered mechanically from it, never by a second condition ladder.
    table = _route_table(_API_TREE)
    assert ("POST", "/v1/chat/completions", "_handle_chat_completions") in table
    assert ("POST", "/v1/responses", "_handle_responses") in table
    assert ("GET", "/v1/responses/{response_id}", "_handle_get_response") in table
    assert ("DELETE", "/v1/responses/{response_id}", "_handle_delete_response") in table
    assert ("GET", "/v1/models", "_handle_models") in table
    assert ("POST", "/api/platforms/{platform}/events", "_handle_platform_event_callback") in table
    assert "for method, path, handler in self._http_route_table():" in api_src
    assert 'self._app.router.add_route(method, f"/p/{{profile}}{path}", handler)' in api_src
    assert "def _admit_api_agent_request" in api_src
    assert "_handle_chat_completions = _admit_api_agent_request(" in api_src
    assert "_handle_responses = _admit_api_agent_request(" in api_src
    assert 'auth_header.startswith("Bearer ")' in api_src
    assert 'secrets_match(token, expected_key)' in api_src
    assert '"Invalid gateway API key (API_SERVER_KEY)"' in api_src
    assert '"code": "gateway_auth_failed"' in api_src
    assert "profile and profile != \"default\"" in api_src
    assert "Missing or invalid 'messages' field" in routes_src
    assert "No user message found in messages" in routes_src
    assert "_coerce_request_bool(body.get(\"stream\"), default=False)" in routes_src
    assert "_coerce_request_bool(body.get(\"store\"), default=True)" in routes_src
    assert "if conversation and previous_response_id:" in routes_src
    assert "'input' must be a string or array" in routes_src

    # OpenAI-route helpers.
    for hook in (
        "_finish_reason", "_result_flags", "_budget_exhausted", "_response_status",
        "_hermes_extras", "_parse_chat_messages", "_parse_responses_input",
        "_parse_conversation_history", "_extract_output_items", "_trim_tool_items",
        "_message_item", "_cap_text", "_is_reasoning_input_item", "_handle_chat_completions",
        "_handle_responses", "_write_sse_chat_completion", "_write_sse_responses",
        "emit_tool_started", "emit_tool_completed", "dispatch", "flush_batch",
    ):
        assert hook in _functions(_ROUTES_TREE), hook
    for literal in (
        'return "length"', "return 'cancelled' if not completed else 'stop'",
        '"truncat" in err_msg.lower()', "return 'incomplete'",
        "return 'failed'", "return 'cancelled'", "return 'completed'",
        '"iteration_budget_exhausted"', '"output_truncated"', '"agent_error"',
        "data: [DONE]", "__tool_started__", "__tool_completed__", "__tool_progress__",
        '__reasoning__', '__status__', '__approval__',
        '"agent_incomplete"', "status=502", "function_call_output", "input_text",
    ):
        assert literal in routes_src, literal
    assert _lit(_ROUTES["_RESPONSES_FINGERPRINT_KEYS"]) == (
        "input", "instructions", "previous_response_id", "conversation", "conversation_history",
        "model", "provider", "model_options", "tools",
    )

    # Profile prefix ladder and relay wire profile stamping.
    assert _lit(_PREFIX["DEFAULT_PROFILE_HANDLE"]) == "hermes"
    assert _lit(_PREFIX["UNKNOWN_PROFILE_ERROR"]) == "Unknown or unconfigured profile"
    assert _lit(_PREFIX["UNKNOWN_PROFILE_CODE"]) == "profile_unknown"
    assert "profile_not_served" in prefix_src
    assert "if not getattr(cfg, \"multiplex_profiles\", False):" in prefix_src
    assert "profile in served" in prefix_src
    assert 'alias and "default" in served' in prefix_src
    assert "return _PROFILE_REJECTED" in prefix_src
    assert _lit(_WS["_RELAY_UNAUTHORIZED_CLOSE_CODE"]) == 4401
    assert 'profile=src.get("profile")' in ws_src
    assert "profile=raw.get(\"profile\")" in ws_src

    # Profile-scope authority (read, never re-implemented here).
    agents = _text("gateway/AGENTS.md")
    assert "api_server` rebuilds the agent per request but not the memory provider" in agents
    assert "Multiplex profile-scoped env reads MUST fail closed" in agents
    assert "Scope is bound per profile activity, not per turn" in agents

    # Rust codecs are reused, never re-implemented here.
    for rel, needles in (
        ("rust/hermes_providers/src/sse.rs", ("pub fn status_code_from_payload", "ERROR_FINISH_REASONS")),
        ("rust/hermes_providers/src/usage_ledger.rs", ("pub fn normalize_usage", "pub struct UsageFacts")),
        ("rust/hermes_providers/src/relay.rs", ("pub fn relay_operation_name", "openai.chat_completions")),
        ("rust/hermes_providers/src/profile_helpers.rs", ("pub fn normalize_model_id", "pub fn api_mode_for_model")),
        ("rust/hermes_providers/src/endpoint_resolve.rs", ("pub fn base_url_hostname", "pub fn requires_bearer_auth")),
    ):
        body = _text(rel)
        for needle in needles:
            assert needle in body, (rel, needle)


_assert_sources()

# Constants read from the live source, not retyped here.
TRUE_STRINGS: frozenset[str] = frozenset(_lit(_API["_TRUE_REQUEST_BOOL_STRINGS"]))
FALSE_STRINGS: frozenset[str] = frozenset(_lit(_API["_FALSE_REQUEST_BOOL_STRINGS"]))
TEXT_PARTS: frozenset[str] = frozenset(_lit(_API["_TEXT_PART_TYPES"]))
IMAGE_PARTS: frozenset[str] = frozenset(_lit(_API["_IMAGE_PART_TYPES"]))
FILE_PARTS: frozenset[str] = frozenset(_lit(_API["_FILE_PART_TYPES"]))
USAGE_KEYS: tuple[str, ...] = tuple(_lit(_API["_USAGE_TOKEN_KEYS"]))
MAX_REQUEST_BYTES: int = int(_lit(_API["MAX_REQUEST_BYTES"]))
MAX_TEXT: int = int(_lit(_API["MAX_NORMALIZED_TEXT_LENGTH"]))
MAX_LIST: int = int(_lit(_API["MAX_CONTENT_LIST_SIZE"]))
DEFAULT_PROFILE_HANDLE: str = str(_lit(_PREFIX["DEFAULT_PROFILE_HANDLE"]))
UNKNOWN_PROFILE_ERROR: str = str(_lit(_PREFIX["UNKNOWN_PROFILE_ERROR"]))
UNKNOWN_PROFILE_CODE: str = str(_lit(_PREFIX["UNKNOWN_PROFILE_CODE"]))
ROUTE_TABLE: list[tuple[str, str, str]] = _route_table(_API_TREE)

# The handler-name -> verdict-name mapping is mechanical: strip `_handle_`.
RESPONSES_FINGERPRINT_KEYS: tuple[str, ...] = tuple(_lit(_ROUTES["_RESPONSES_FINGERPRINT_KEYS"]))
CHAT_FINGERPRINT_KEYS: tuple[str, ...] = (
    "model", "provider", "model_options", "messages", "tools", "tool_choice", "stream",
    "hermes_notification_category",
)
RELAY_UNAUTHORIZED_CLOSE_CODE: int = int(_lit(_WS["_RELAY_UNAUTHORIZED_CLOSE_CODE"]))


# A failed gate is one stable, typed envelope. `shape` marks the two non-OpenAI
# bodies (bare invalid_request and the profile prefix 404).
def envelope(status: int = 0, message: str = "", err_type: str = "", code: str = "",
             param: str = "", shape: str = "openai") -> dict[str, Any]:
    return {"status": status, "message": message, "type": err_type,
            "code": code, "param": param, "shape": shape}


def invalid_request(message: str, param: str = "") -> dict[str, Any]:
    return envelope(400, message, "invalid_request_error", "", param, "bare")


def error_response(message: str, status: int, code: str = "",
                   err_type: str = "invalid_request_error", param: str = "") -> dict[str, Any]:
    return envelope(status, message, err_type, code, param)


# ---------------------------------------------------------------------------
# deterministic Python mirror of the Rust decision core
# ---------------------------------------------------------------------------


def clean(value: Any) -> str:
    return value.strip() if isinstance(value, str) else ""


def coerce_bool(value: Any, default: bool = False) -> bool:
    """Port of api_server._coerce_request_bool on the source-pinned vocabularies."""
    if isinstance(value, bool):
        return value
    if value is None:
        return default
    if isinstance(value, str):
        normalized = value.strip().lower()
        if normalized in TRUE_STRINGS:
            return True
        return False if normalized in FALSE_STRINGS else default
    if isinstance(value, (int, float)):
        return bool(value)
    return default


def cap_text(text: str) -> str:
    return text[:MAX_TEXT] if len(text) > MAX_TEXT else text


def normalize_chat_content(content: Any, depth: int = 0) -> str:
    """Port of _normalize_chat_content (text parts only, bounded depth/list/length)."""
    if depth > 10 or content is None:
        return ""
    if isinstance(content, str):
        return cap_text(content)
    if isinstance(content, list):
        parts: list[str] = []
        total = 0
        for item in content[:MAX_LIST]:
            part = ""
            if isinstance(item, str):
                part = item
            elif isinstance(item, dict):
                if clean(str(item.get("type") or "")).lower() in TEXT_PARTS:
                    text = item.get("text", "")
                    if text:
                        part = str(text)
            elif isinstance(item, list):
                part = normalize_chat_content(item, depth + 1)
            if part:
                part = cap_text(part)
                parts.append(part)
                total += len(part)
            if total >= MAX_TEXT:
                break
        return cap_text("\n".join(parts))
    try:
        return cap_text(str(content))
    except Exception:
        return ""


def _normalize_image_part(part: dict[str, Any]) -> dict[str, Any]:
    detail = part.get("detail")
    image_ref = part.get("image_url")
    if isinstance(image_ref, dict):
        url_value = image_ref.get("url")
        detail = image_ref.get("detail", detail)
    else:
        url_value = image_ref
    if not isinstance(url_value, str) or not url_value.strip():
        raise ValueError("invalid_image_url:Image parts must include a non-empty image URL.")
    url_value = url_value.strip()
    lowered = url_value.lower()
    if lowered.startswith("data:"):
        if not lowered.startswith("data:image/") or "," not in url_value:
            raise ValueError(
                "unsupported_content_type:Only image data URLs are supported. "
                "Non-image data payloads are not supported.")
    elif not (lowered.startswith("http://") or lowered.startswith("https://")):
        raise ValueError(
            "invalid_image_url:Image inputs must use http(s) URLs or data:image/... URLs.")
    image_part: dict[str, Any] = {"type": "image_url", "image_url": {"url": url_value}}
    if detail is not None:
        if not isinstance(detail, str) or not detail.strip():
            raise ValueError("invalid_content_part:Image detail must be a non-empty string when provided.")
        image_part["image_url"]["detail"] = detail.strip()
    return image_part


def normalize_multimodal_content(content: Any) -> Any:
    """Port of _normalize_multimodal_content; raises ValueError('code:message')."""
    if content is None:
        return ""
    if isinstance(content, str):
        return cap_text(content)
    if not isinstance(content, list):
        return normalize_chat_content(content)
    normalized: list[dict[str, Any]] = []
    for part in content[:MAX_LIST]:
        if isinstance(part, str):
            if part:
                normalized.append({"type": "text", "text": cap_text(part)})
            continue
        if not isinstance(part, dict):
            continue
        part_type = clean(str(part.get("type") or "")).lower()
        if part_type in TEXT_PARTS:
            text = part.get("text")
            if text is not None and str(text):
                normalized.append({"type": "text", "text": cap_text(str(text))})
        elif part_type in IMAGE_PARTS:
            normalized.append(_normalize_image_part(part))
        elif part_type in FILE_PARTS:
            raise ValueError(
                "unsupported_content_type:Inline image inputs are supported, "
                "but uploaded files and document inputs are not supported on this endpoint.")
        else:
            raise ValueError(
                f"unsupported_content_type:Unsupported content part type {part.get('type')!r}. "
                "Only text and image_url/input_image parts are supported.")
    if not normalized:
        return ""
    if all(part.get("type") == "text" for part in normalized):
        return "\n".join(part["text"] for part in normalized if part.get("text"))
    return normalized


def content_has_visible_payload(content: Any) -> bool:
    if isinstance(content, str):
        return bool(content.strip())
    if isinstance(content, list):
        for part in content:
            if isinstance(part, dict):
                ptype = clean(str(part.get("type") or "")).lower()
                if ptype in IMAGE_PARTS or (
                    ptype in TEXT_PARTS and bool(clean(str(part.get("text") or "")))
                ):
                    return True
    return False


def multimodal_error(exc: ValueError, param: str) -> dict[str, Any]:
    raw = str(exc)
    code, sep, message = raw.partition(":")
    if not sep or not message:
        code, message = "invalid_content_part", raw
    return envelope(400, message, "invalid_request_error", code, param)


def match_route(method: str, path: str) -> tuple[str, bool]:
    """-> (handler name without `_handle_`, path-exists flag)."""
    exists = False
    for row_method, row_path, handler in ROUTE_TABLE:
        if _path_matches(path, row_path):
            exists = True
            if row_method == method:
                return handler.removeprefix("_handle_"), True
    return "", exists


def _path_matches(path: str, template: str) -> bool:
    left = [seg for seg in path.split("/") if seg]
    right = [seg for seg in template.split("/") if seg]
    if len(left) != len(right):
        return False
    return all(
        (seg.startswith("{") and seg.endswith("}")) or seg == candidate
        for seg, candidate in zip(right, left)
    )


def resolve_route(facts: dict[str, Any]) -> dict[str, Any]:
    req = facts["request"]
    raw = req["path"]
    prefix = ""
    tail = raw
    if raw.startswith("/p/"):
        segments = raw.split("/")
        if len(segments) >= 3 and segments[2]:
            prefix = segments[2].strip().lower()
            tail = "/" + "/".join(segments[3:]) if len(segments) > 3 else ""

    if not prefix:
        profile, decision = "", "default"
    else:
        alias = prefix == DEFAULT_PROFILE_HANDLE
        if not req["multiplex_profiles"]:
            served = bool(req["prefix_matches_home"]) or (
                alias and bool(req["default_matches_home"]) and bool(req["handle_is_free"])
            )
            profile, decision = ("", "default") if served else ("", "rejected")
        else:
            served_profiles = set(req["served_profiles"])
            if prefix in served_profiles:
                profile, decision = prefix, "named"
            elif alias and "default" in served_profiles and req["handle_is_free"]:
                profile, decision = "default", "default"
            else:
                profile, decision = "", "rejected"

    name, path_exists = match_route(req["method"], tail)
    if name == "health" or name == "health_detailed":
        auth_surface = "public"
    elif name == "platform_event_callback":
        auth_surface = "platform_verifier"
    else:
        auth_surface = "api_key"

    origin = req["origin"]
    cors_allowed = (
        not origin or "*" in req["cors_origins"] or origin in req["cors_origins"]
    )
    body_error = ""
    raw_length = req["content_length"]
    if raw_length is not None:
        if isinstance(raw_length, bool):
            body_error = "invalid_content_length"
        else:
            try:
                length = int(raw_length)
            except (TypeError, ValueError):
                body_error = "invalid_content_length"
            else:
                if length > MAX_REQUEST_BYTES:
                    body_error = "too_large"
                elif length < 0:
                    body_error = "invalid_content_length"

    return {
        "name": name, "tail": tail, "profile": profile, "profile_decision": decision,
        "method_ok": bool(name), "path_exists": path_exists, "auth_surface": auth_surface,
        "cors_allowed": bool(cors_allowed), "body_error": body_error,
    }


def auth_gate(facts: dict[str, Any], route: dict[str, Any]) -> dict[str, Any]:
    auth = facts["auth"]
    surface = route["auth_surface"]
    if surface == "platform_verifier":
        if auth["platform_verifier_ok"]:
            return {"gate": "allowed", "status": 0, "code": "", "message": ""}
        code = clean(auth["platform_verifier_code"]) or "invalid_platform_event_authorization"
        return {
            "gate": "refused", "status": 401, "code": code,
            "message": "Invalid platform event authorization",
        }
    if not auth["expected_key_present"]:
        if route["profile_decision"] == "named":
            return {
                "gate": "refused", "status": 401, "code": "gateway_auth_failed",
                "message": "Invalid gateway API key (API_SERVER_KEY)",
            }
        return {"gate": "allowed", "status": 0, "code": "", "message": ""}
    if auth["bearer_match"]:
        return {"gate": "allowed", "status": 0, "code": "", "message": ""}
    return {
        "gate": "refused", "status": 401, "code": "gateway_auth_failed",
        "message": "Invalid gateway API key (API_SERVER_KEY)",
    }


def clean_runtime_id(value: Any, max_len: int = 200) -> str:
    text = "" if value is None else clean(str(value))
    if len(text) > max_len or re.search(r"[\r\n\x00]", text):
        return ""
    return text


def split_provider_prefixed_model(raw: Any) -> tuple[str, str]:
    text = clean_runtime_id(raw)
    if "::" in text:
        provider, remainder = text.split("::", 1)
        if re.fullmatch(r"[a-zA-Z0-9_.-]{2,64}", provider) and remainder.strip():
            return provider, remainder.strip()
    return "", text


def translate_model(facts: dict[str, Any]) -> dict[str, Any]:
    model = facts["model"]
    body_model = clean(model["body_model"])
    body_provider = clean(model["body_provider"])
    virtual = clean(model["virtual_model"])
    requested_provider = body_provider
    requested_model = (
        body_model
        if body_model and body_model != virtual and (body_provider or model["allow_bare_model"])
        else ""
    )
    alias_key = body_model or virtual
    route = next((r for r in model["model_routes"] if clean(r.get("alias")) == alias_key), None)

    conflict = ""
    if requested_provider and route is not None and not model["session_override_present"]:
        route_provider = clean(route.get("provider"))
        route_alias = clean(requested_model) or "requested model"
        if route_provider and requested_provider != route_provider:
            conflict = (
                f"Model route '{route_alias}' is pinned to provider '{route_provider}'. "
                f"Remove 'provider' or use '{route_provider}'."
            )
        elif not route_provider and (clean(route.get("api_key")) or clean(route.get("base_url"))):
            conflict = (
                f"Model route '{route_alias}' pins route credentials/base_url. "
                "Do not combine it with an explicit 'provider'."
            )

    if model["confirmed_runtime_lock"] or model["session_override_present"]:
        wire_provider, wire_model = "", ""
    elif route is not None:
        wire_provider = clean(route.get("provider")) or requested_provider
        wire_model = clean(route.get("model"))
    elif requested_model or requested_provider:
        wire_provider, wire_model = requested_provider, requested_model
    else:
        wire_provider, wire_model = "", ""
    if wire_model == virtual and virtual:
        wire_model = ""

    route_source = (
        "model_routes" if route is not None
        else ("raw_request" if (requested_model or requested_provider) else "global")
    )
    split_provider, split_model = split_provider_prefixed_model(body_model)
    return {
        "requested_provider": requested_provider, "requested_model": requested_model,
        "route_name": alias_key if route is not None else "",
        "route_model": clean(route.get("model")) if route is not None else "",
        "route_provider": clean(route.get("provider")) if route is not None else "",
        "wire_provider": wire_provider, "wire_model": wire_model,
        "route_source": route_source, "conflict": conflict,
        "split_provider": split_provider, "split_model": split_model,
    }


def validate_chat(facts: dict[str, Any], route: dict[str, Any]) -> dict[str, Any]:
    chat = facts["chat"]
    messages = chat["messages"]
    stream = coerce_bool(chat["stream_raw"], False)
    result = {
        "error_status": 0, "error_code": "", "error_param": "", "error_message": "",
        "stream": stream, "transport": "sse" if stream else "json",
        "system_prompt": "", "user_message": "", "history": [],
        "visible_tools": [
            clean(name) for name in chat["tools"]
            if clean(name) and not clean(name).startswith("_")
        ],
        "namespaced_session": bool(
            route["profile_decision"] == "named"
            and route["profile"] not in ("", "default")
            and not facts["request"]["prefix_names_launch"]
        ),
    }
    if not isinstance(messages, list) or not messages:
        err = invalid_request("Missing or invalid 'messages' field")
        result.update(error_status=err["status"], error_code=err["code"],
                      error_param=err["param"], error_message=err["message"])
        return result

    system_parts: list[str] = []
    conversation: list[dict[str, Any]] = []
    for index, message in enumerate(messages):
        if not isinstance(message, dict):
            continue
        role = message.get("role", "")
        raw_content = message.get("content", "")
        if role == "system":
            content = normalize_chat_content(raw_content)
            system_parts.append(content)
        elif role in ("user", "assistant"):
            try:
                content = normalize_multimodal_content(raw_content)
            except ValueError as exc:
                err = multimodal_error(exc, f"messages[{index}].content")
                result.update(error_status=err["status"], error_code=err["code"],
                              error_param=err["param"], error_message=err["message"])
                return result
            conversation.append({"role": role, "content": content})
    result["system_prompt"] = "\n".join(system_parts)
    result["history"] = conversation[:-1]
    result["user_message"] = conversation[-1]["content"] if conversation else ""
    if not content_has_visible_payload(result["user_message"]):
        err = invalid_request("No user message found in messages")
        result.update(error_status=err["status"], error_code=err["code"],
                      error_param=err["param"], error_message=err["message"])
    return result


def validate_responses(facts: dict[str, Any]) -> dict[str, Any]:
    responses = facts["responses"]
    stream = coerce_bool(responses["stream_raw"], False)
    result: dict[str, Any] = {
        "error_status": 0, "error_code": "", "error_message": "",
        "stream": stream, "transport": "sse" if stream else "json",
        "store": coerce_bool(responses["store_raw"], True),
        "input_messages": [],
    }
    raw_input = responses["input_raw"]
    if raw_input is None:
        err = error_response("Missing 'input' field", 400)
        result.update(error_status=err["status"], error_message=err["message"])
        return result
    if isinstance(raw_input, str):
        result["input_messages"] = [{"role": "user", "content": raw_input}]
    elif isinstance(raw_input, list):
        for index, item in enumerate(raw_input):
            if isinstance(item, str):
                result["input_messages"].append({"role": "user", "content": item})
            elif isinstance(item, dict) and item.get("type") == "reasoning":
                continue
            elif isinstance(item, dict):
                try:
                    content = normalize_multimodal_content(item.get("content", ""))
                except ValueError as exc:
                    err = multimodal_error(exc, f"input[{index}].content")
                    result.update(error_status=err["status"], error_code=err["code"],
                                  error_message=err["message"])
                    return result
                result["input_messages"].append(
                    {"role": clean(str(item.get("role", ""))) or "user", "content": content})
            else:
                err = error_response("'input' must be a string or array", 400)
                result.update(error_status=err["status"], error_message=err["message"])
                return result
    else:
        err = error_response("'input' must be a string or array", 400)
        result.update(error_status=err["status"], error_message=err["message"])
        return result
    if clean(responses["conversation"]) and clean(responses["previous_response_id"]):
        err = error_response("Cannot use both 'conversation' and 'previous_response_id'", 400)
        result.update(error_status=err["status"], error_message=err["message"])
    return result


def result_flags(result: Any) -> tuple[bool, bool, bool, str]:
    if not isinstance(result, dict):
        return True, False, False, ""
    error = result.get("error")
    return (
        bool(result.get("completed", True)) and not result.get("interrupted"),
        bool(result.get("partial")),
        bool(result.get("failed")),
        str(error) if error is not None else "",
    )


def finish_reason(completed: bool, partial: bool, failed: bool, err_msg: str,
                  agent_error_set: bool = False, budget_exhausted: bool = False) -> str:
    if partial and err_msg and "truncat" in err_msg.lower():
        return "length"
    if agent_error_set or failed or (not completed and err_msg):
        return "error"
    if budget_exhausted:
        return "length"
    return "cancelled" if not completed else "stop"


def response_status(facts: dict[str, Any], flags: tuple[bool, bool, bool, str]) -> str:
    result = facts["result"] if facts["result"]["is_dict"] else {}
    completed, partial, failed, err_msg = flags
    if result.get("interrupted"):
        return "cancelled"
    if failed or err_msg:
        return "failed"
    if not completed:
        return "incomplete"
    return "completed"


def project_result(facts: dict[str, Any]) -> dict[str, Any]:
    result = facts["result"]
    flags = result_flags(result if result["is_dict"] else {})
    completed, partial, failed, err_msg = flags
    reason = clean(result["turn_exit_reason"])
    budget = reason.startswith("budget_exhausted") or reason.startswith("max_iterations_reached(")
    fr = finish_reason(completed, partial, failed, err_msg,
                       bool(result["agent_error_set"]), budget)
    error_code = (
        "iteration_budget_exhausted" if budget and fr == "length"
        else "output_truncated" if fr == "length"
        else "agent_error"
    )
    usage = result["usage"]
    chat_usage = {
        "prompt_tokens": int(usage.get("input_tokens", 0)),
        "completion_tokens": int(usage.get("output_tokens", 0)),
        "total_tokens": int(usage.get("total_tokens", 0)),
    }
    responses_usage = {key: int(usage.get(key, 0)) for key in USAGE_KEYS}
    final = clean(result["final_response"])
    hard_fail = (not final) and (failed or partial)
    return {
        "completed": completed, "partial": partial, "failed": failed, "error": err_msg,
        "budget_exhausted": budget, "finish_reason": fr,
        "response_status": response_status(facts, flags),
        "chat_usage": chat_usage, "responses_usage": responses_usage,
        "hermes": {
            "completed": completed, "partial": partial, "failed": failed,
            "error": err_msg, "error_code": error_code,
        },
        "hard_fail": hard_fail,
    }


def roundtrip_tools(facts: dict[str, Any], route: dict[str, Any]) -> dict[str, Any]:
    tool = facts["tool"]
    lane = "chat" if route["name"] == "chat_completions" else "responses"
    pending: dict[str, dict[str, Any]] = {}
    started: list[str] = []
    progress: list[str] = []
    dropped: list[dict[str, Any]] = []
    items: list[dict[str, Any]] = []
    reasoning_parts: list[str] = []
    counter = 0

    def close_reasoning() -> None:
        if reasoning_parts:
            items.append({
                "kind": "reasoning", "call_id": "", "name": "",
                "arguments": None, "output": "\n".join(reasoning_parts),
            })
            reasoning_parts.clear()

    for index, event in enumerate(tool["events"]):
        tag = clean(event.get("tag"))
        call_id = clean(event.get("tool_call_id"))
        name = clean(event.get("name"))
        if tag == "__tool_started__":
            close_reasoning()
            counter += 1
            if not call_id:
                call_id = f"call_{clean(tool['id_seed'])}_{counter}"
            if lane == "chat" and name.startswith("_"):
                dropped.append({"event": index, "reason": "underscore_tool"})
                continue
            pending[call_id] = {
                "name": name, "arguments": event.get("arguments", {}),
            }
            started.append(call_id)
            items.append({
                "kind": "function_call", "call_id": call_id, "name": name,
                "arguments": event.get("arguments", {}), "output": None,
            })
        elif tag == "__tool_completed__":
            close_reasoning()
            entry = pending.pop(call_id, None) if call_id else None
            if entry is None:
                dropped.append({"event": index, "reason": "orphan_completion"})
                continue
            items.append({
                "kind": "function_call_output", "call_id": call_id,
                "name": entry["name"], "arguments": entry["arguments"],
                "output": event.get("result", ""),
            })
        elif tag == "__tool_progress__":
            close_reasoning()
            if lane != "chat" or not tool["tool_progress_events"]:
                dropped.append({"event": index, "reason": "progress_opted_out"})
            elif name.startswith("_"):
                dropped.append({"event": index, "reason": "underscore_tool"})
            elif clean(event.get("status")) == "completed" and call_id not in started:
                dropped.append({"event": index, "reason": "unstarted_completion"})
            else:
                progress.append(call_id)
        elif tag == "__reasoning__":
            text = clean(event.get("text"))
            if text:
                reasoning_parts.append(text)
        elif tag == "__status__" or tag == "__approval__":
            continue
        else:
            close_reasoning()
    close_reasoning()

    for message in tool["result_messages"]:
        role = message.get("role")
        reasoning = message.get("reasoning")
        if role == "assistant" and isinstance(reasoning, str) and reasoning.strip():
            items.append({
                "kind": "reasoning", "call_id": "", "name": "",
                "arguments": None, "output": reasoning,
            })
        if role == "assistant" and message.get("tool_calls"):
            for call in message["tool_calls"]:
                func = call.get("function", {}) if isinstance(call, dict) else {}
                items.append({
                    "kind": "function_call", "call_id": clean(call.get("id")) if isinstance(call, dict) else "",
                    "name": clean(func.get("name")), "arguments": func.get("arguments", ""),
                    "output": None,
                })
        elif role == "tool":
            items.append({
                "kind": "function_call_output", "call_id": clean(message.get("tool_call_id")),
                "name": "", "arguments": None, "output": message.get("content", ""),
            })
    items.append({
        "kind": "message", "call_id": "", "name": "", "arguments": None,
        "output": clean(facts["result"]["final_response"]) or clean(facts["result"]["error"]),
    })

    return {
        "started": started, "progress_frames": progress,
        "orphans_dropped": sum(1 for drop in dropped if drop["reason"] == "orphan_completion"),
        "dropped": dropped, "output_items": items,
    }


def decide(facts: dict[str, Any]) -> dict[str, Any]:
    route = resolve_route(facts)
    auth = auth_gate(facts, route)
    model = translate_model(facts)
    chat = validate_chat(facts, route)
    responses = validate_responses(facts)
    result = project_result(facts)
    tools = roundtrip_tools(facts, route)

    err = envelope()
    if route["profile_decision"] == "rejected":
        if clean(facts["request"]["path"]).lower().startswith("/p/hermes/") and not facts["request"]["handle_is_free"]:
            err = envelope(
                404,
                f"Profile '{DEFAULT_PROFILE_HANDLE}' exists on this host but this gateway does not serve it",
                "invalid_request_error", "profile_not_served", shape="openai",
            )
        else:
            err = envelope(404, UNKNOWN_PROFILE_ERROR, "invalid_request_error",
                           UNKNOWN_PROFILE_CODE, shape="profile_unknown")
    elif not route["method_ok"]:
        err = envelope(405 if route["path_exists"] else 404)
    elif not route["cors_allowed"]:
        err = envelope(403)
    elif route["body_error"] == "too_large":
        err = error_response("Request body too large.", 413, code="body_too_large")
    elif route["body_error"] == "invalid_content_length":
        err = error_response("Invalid Content-Length header.", 400, code="invalid_content_length")
    elif auth["gate"] == "refused":
        err = envelope(auth["status"], auth["message"], "gateway_auth_error", auth["code"])
    elif route["name"] == "chat_completions":
        if chat["error_status"]:
            err = envelope(chat["error_status"], chat["error_message"],
                           "invalid_request_error", chat["error_code"], chat["error_param"],
                           shape="bare" if not chat["error_code"] else "openai")
        elif model["conflict"]:
            err = error_response(model["conflict"], 400)
        elif result["hard_fail"]:
            err = envelope(502, "" if facts["result"]["presentation_muted"] else (
                result["error"] or "Agent run did not produce a response."),
                "server_error", "agent_incomplete")
    elif route["name"] in ("responses", "get_response", "delete_response"):
        if responses["error_status"]:
            err = envelope(responses["error_status"], responses["error_message"],
                           "invalid_request_error", responses["error_code"])
        elif route["name"] in ("get_response", "delete_response") and not facts["result"]["record_found"]:
            err = error_response(f"Response not found: {clean(facts['request']['response_id'])}", 404)
    elif model["conflict"]:
        err = error_response(model["conflict"], 400)

    return {
        "gate": "refused" if err["status"] else "admitted",
        "status": err["status"],
        "route": route, "error": err, "auth": auth, "model": model,
        "chat": chat, "responses": responses, "result": result, "tools": tools,
    }


# ---------------------------------------------------------------------------
# recorded cases (deterministic, in-memory)
# ---------------------------------------------------------------------------

DEFAULT_FACTS: dict[str, Any] = {
    "request": {
        "method": "POST", "path": "/v1/chat/completions",
        "multiplex_profiles": False, "served_profiles": [],
        "prefix_matches_home": False, "default_matches_home": True,
        "handle_is_free": True, "prefix_names_launch": False,
        "origin": "", "cors_origins": [], "content_length": None,
        "response_id": "resp_123",
    },
    "auth": {
        "expected_key_present": True, "bearer_match": True,
        "platform_verifier_ok": True, "platform_verifier_code": "",
    },
    "model": {
        "body_model": "", "body_provider": "", "virtual_model": "hermes-agent",
        "allow_bare_model": False, "model_routes": [],
        "session_override_present": False, "session_model": "",
        "confirmed_runtime_lock": False,
    },
    "chat": {
        "messages": [
            {"role": "user", "content": "hello"},
        ],
        "stream_raw": False, "tools": [],
    },
    "responses": {
        "input_raw": "hello", "instructions": "", "conversation": "",
        "previous_response_id": "", "store_raw": None, "stream_raw": False,
    },
    "result": {
        "is_dict": True, "completed": True, "interrupted": False, "partial": False,
        "failed": False, "error": "", "turn_exit_reason": "",
        "final_response": "done", "presentation_muted": False,
        "agent_error_set": False, "record_found": True,
        "usage": {"input_tokens": 3, "output_tokens": 5, "total_tokens": 8},
    },
    "tool": {
        "tool_progress_events": True, "id_seed": "abc", "events": [],
        "result_messages": [],
    },
}


def _apply(base: dict[str, Any], dotted: str, value: Any) -> None:
    parts = dotted.split(".")
    node = base
    for part in parts[:-1]:
        node = node[part]
    node[parts[-1]] = copy.deepcopy(value)


def case(case_id: str, **overrides: Any) -> dict[str, Any]:
    facts = copy.deepcopy(DEFAULT_FACTS)
    for key, value in overrides.items():
        _apply(facts, key, value)
    return {"id": case_id, "facts": facts}


CASES: list[dict[str, Any]] = [
    # route resolution + /v1 surface
    case("route_health_public", **{"request.method": "GET", "request.path": "/health", "auth.expected_key_present": False}),
    case("route_health_detailed", **{"request.method": "GET", "request.path": "/health/detailed"}),
    case("route_models_api_key", **{"request.method": "GET", "request.path": "/v1/models"}),
    case("route_chat_completions", **{"request.path": "/v1/chat/completions"}),
    case("route_responses", **{"request.path": "/v1/responses"}),
    case("route_response_get", **{"request.method": "GET", "request.path": "/v1/responses/resp_123"}),
    case("route_response_delete", **{"request.method": "DELETE", "request.path": "/v1/responses/resp_123"}),
    case("route_platform_events_verifier", **{"request.path": "/api/platforms/telegram/events"}),
    case("route_unknown_404", **{"request.path": "/v1/nope"}),
    case("route_wrong_method_405", **{"request.method": "GET", "request.path": "/v1/chat/completions"}),
    case("route_options_preflight_allowed", **{"request.method": "OPTIONS", "request.path": "/v1/models", "request.origin": "https://app.example", "request.cors_origins": ["https://app.example"]}),
    case("route_options_preflight_forbidden", **{"request.method": "OPTIONS", "request.path": "/v1/models", "request.origin": "https://evil.example", "request.cors_origins": ["https://app.example"]}),
    case("route_body_too_large_413", **{"request.content_length": MAX_REQUEST_BYTES + 1}),
    case("route_invalid_content_length_400", **{"request.content_length": "not-a-number"}),
    # profile prefixes
    case("profile_no_prefix_default"),
    case("profile_prefixed_named_served", **{"request.path": "/p/research/v1/chat/completions", "request.multiplex_profiles": True, "request.served_profiles": ["research"]}),
    case("profile_prefixed_unknown_rejected", **{"request.path": "/p/ghost/v1/chat/completions", "request.multiplex_profiles": True, "request.served_profiles": ["research"]}),
    case("profile_alias_hermes_free_to_default", **{"request.path": "/p/hermes/v1/models", "request.method": "GET", "request.multiplex_profiles": True, "request.served_profiles": ["default"]}),
    case("profile_alias_hermes_taken_not_served", **{"request.path": "/p/hermes/v1/models", "request.method": "GET", "request.multiplex_profiles": True, "request.served_profiles": ["research"], "request.handle_is_free": False}),
    case("profile_single_gateway_prefix_owner", **{"request.path": "/p/owner/v1/models", "request.method": "GET", "request.prefix_matches_home": True}),
    case("profile_session_id_namespaced", **{"request.path": "/p/research/v1/chat/completions", "request.multiplex_profiles": True, "request.served_profiles": ["research"]}),
    case("profile_launch_prefix_keeps_id", **{"request.path": "/p/owner/v1/chat/completions", "request.multiplex_profiles": True, "request.served_profiles": ["owner"], "request.prefix_names_launch": True}),
    # auth gate
    case("auth_default_no_key_allowed", **{"auth.expected_key_present": False}),
    case("auth_default_bad_bearer_refused", **{"auth.bearer_match": False}),
    case("auth_default_good_bearer_allowed", **{"auth.bearer_match": True}),
    case("auth_profile_key_missing_fail_closed", **{"request.path": "/p/research/v1/chat/completions", "request.multiplex_profiles": True, "request.served_profiles": ["research"], "auth.expected_key_present": False}),
    case("auth_profile_key_present_bad_bearer_refused", **{"request.path": "/p/research/v1/chat/completions", "request.multiplex_profiles": True, "request.served_profiles": ["research"], "auth.bearer_match": False}),
    case("auth_platform_event_verifier_ok", **{"request.path": "/api/platforms/telegram/events", "auth.platform_verifier_ok": True}),
    case("auth_platform_event_verifier_bad", **{"request.path": "/api/platforms/telegram/events", "auth.platform_verifier_ok": False, "auth.platform_verifier_code": "bad_signature"}),
    # model id -> provider/model translation
    case("model_alias_route_wins", **{"model.body_model": "fast", "model.body_provider": "openrouter", "model.model_routes": [{"alias": "fast", "model": "gemini-3-flash", "provider": "openrouter"}]}),
    case("model_bare_model_ignored_without_optin", **{"model.body_model": "gpt-4o"}),
    case("model_bare_model_honored_with_optin", **{"model.body_model": "gpt-4o", "model.allow_bare_model": True}),
    case("model_explicit_provider_honored", **{"model.body_provider": "anthropic", "model.body_model": "claude-opus-5"}),
    case("model_route_provider_conflict_400", **{"model.body_model": "fast", "model.body_provider": "openai", "model.model_routes": [{"alias": "fast", "model": "gemini-3-flash", "provider": "openrouter"}]}),
    case("model_route_credentials_conflict_400", **{"model.body_model": "private", "model.body_provider": "openai", "model.model_routes": [{"alias": "private", "model": "local-model", "api_key": "UPSTREAM"}]}),
    case("model_session_override_skips_conflict", **{"model.body_model": "fast", "model.body_provider": "openai", "model.session_override_present": True, "model.model_routes": [{"alias": "fast", "model": "gemini-3-flash", "provider": "openrouter"}]}),
    case("model_virtual_alias_never_upstream", **{"model.body_model": "hermes-agent", "model.allow_bare_model": True}),
    case("model_provider_prefixed_split", **{"model.body_model": "openrouter::gemini-3-flash", "model.allow_bare_model": True}),
    case("model_raw_request_route_source", **{"model.body_model": "gpt-4o", "model.allow_bare_model": True}),
    # chat validation
    case("chat_missing_messages_400", **{"chat.messages": []}),
    case("chat_invalid_messages_shape_400", **{"chat.messages": {"role": "user"}}),
    case("chat_system_flattened", **{"chat.messages": [
        {"role": "system", "content": [{"type": "text", "text": "be"}, {"type": "text", "text": "brief"}]},
        {"role": "user", "content": "hello"},
    ]}),
    case("chat_user_text_only_collapsed", **{"chat.messages": [
        {"role": "user", "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]},
    ]}),
    case("chat_image_part_canonicalized", **{"chat.messages": [
        {"role": "user", "content": [
            {"type": "text", "text": "look"},
            {"type": "image_url", "image_url": {"url": "https://example.test/a.png", "detail": "high"}},
        ]},
    ]}),
    case("chat_file_part_400_unsupported", **{"chat.messages": [
        {"role": "user", "content": [{"type": "file", "file": {"file_id": "x"}}]},
    ]}),
    case("chat_unknown_part_400", **{"chat.messages": [
        {"role": "user", "content": [{"type": "audio", "audio": "x"}]},
    ]}),
    case("chat_data_url_non_image_400", **{"chat.messages": [
        {"role": "user", "content": [{"type": "image_url", "image_url": "data:text/plain;base64,QQ=="}]},
    ]}),
    case("chat_invalid_image_url_400", **{"chat.messages": [
        {"role": "user", "content": [{"type": "image_url", "image_url": "ftp://example.test/a.png"}]},
    ]}),
    case("chat_no_visible_payload_400", **{"chat.messages": [
        {"role": "user", "content": [{"type": "text", "text": "   "}]},
    ]}),
    case("chat_stream_string_false", **{"chat.stream_raw": "false"}),
    case("chat_stream_string_true", **{"chat.stream_raw": "YES"}),
    case("chat_visible_tools_filtered", **{"chat.tools": ["shell", "_internal", "read_file"]}),
    # responses validation
    case("responses_missing_input_400", **{"request.path": "/v1/responses", "responses.input_raw": None}),
    case("responses_input_non_string_array_400", **{"request.path": "/v1/responses", "responses.input_raw": 42}),
    case("responses_conversation_and_previous_conflict_400", **{"request.path": "/v1/responses", "responses.conversation": "c-1", "responses.previous_response_id": "resp_1"}),
    case("responses_store_default_true", **{"request.path": "/v1/responses"}),
    case("responses_stream_sse", **{"request.path": "/v1/responses", "responses.stream_raw": True}),
    case("responses_reasoning_input_item_skipped", **{"request.path": "/v1/responses", "responses.input_raw": [
        {"type": "reasoning", "summary": []}, "hello",
    ]}),
    # usage / finish reason / error status
    case("finish_stop", **{}),
    case("finish_length_truncated_partial", **{"result.partial": True, "result.error": "Output truncated by max tokens"}),
    case("finish_length_budget", **{"result.turn_exit_reason": "budget_exhausted(5)"}),
    case("finish_error_failed", **{"result.failed": True, "result.error": "upstream 500"}),
    case("finish_error_incomplete_with_err", **{"result.completed": False, "result.error": "halted"}),
    case("finish_cancelled_interrupted", **{"result.interrupted": True}),
    case("result_non_dict_defaults", **{"result.is_dict": False}),
    case("hard_fail_502_agent_incomplete", **{"result.final_response": "", "result.failed": True, "result.error": "boom"}),
    case("hard_fail_muted_502", **{"result.final_response": "", "result.failed": True, "result.error": "secret", "result.presentation_muted": True}),
    # tool-call round trip
    case("tool_started_completed_roundtrip", **{"tool.events": [
        {"tag": "__tool_started__", "tool_call_id": "call_1", "name": "shell", "arguments": {"cmd": "ls"}},
        {"tag": "__tool_completed__", "tool_call_id": "call_1", "name": "shell", "result": "ok"},
    ]}),
    case("tool_underscore_name_dropped", **{"tool.events": [
        {"tag": "__tool_started__", "tool_call_id": "call_9", "name": "_internal", "arguments": {}},
    ]}),
    case("tool_orphan_completion_dropped", **{"tool.events": [
        {"tag": "__tool_completed__", "tool_call_id": "call_missing", "name": "shell", "result": "x"},
    ]}),
    case("tool_progress_gate_off", **{"tool.tool_progress_events": False, "tool.events": [
        {"tag": "__tool_progress__", "tool_call_id": "call_1", "name": "shell", "status": "running"},
    ]}),
    case("tool_progress_completed_kept", **{"tool.events": [
        {"tag": "__tool_started__", "tool_call_id": "call_1", "name": "shell", "arguments": {}},
        {"tag": "__tool_progress__", "tool_call_id": "call_1", "name": "shell", "status": "completed"},
    ]}),
    case("tool_reasoning_then_call", **{"tool.events": [
        {"tag": "__reasoning__", "text": "thinking"},
        {"tag": "__tool_started__", "tool_call_id": "call_2", "name": "read_file", "arguments": {"path": "/tmp/a"}},
    ]}),
    case("tool_extract_output_items", **{"tool.result_messages": [
        {"role": "assistant", "reasoning": "why", "tool_calls": [
            {"id": "call_7", "function": {"name": "shell", "arguments": "{\"cmd\":\"ls\"}"}},
        ]},
        {"role": "tool", "tool_call_id": "call_7", "content": "listed"},
    ]}),
]


EXPECTED_KEYS = {
    "gate", "status", "route", "error", "auth", "model", "chat", "responses", "result", "tools",
}
ROUTE_KEYS = {
    "name", "tail", "profile", "profile_decision", "method_ok", "path_exists",
    "auth_surface", "cors_allowed", "body_error",
}
ERROR_KEYS = {"status", "message", "type", "code", "param", "shape"}
AUTH_KEYS = {"gate", "status", "code", "message"}
MODEL_KEYS = {
    "requested_provider", "requested_model", "route_name", "route_model", "route_provider",
    "wire_provider", "wire_model", "route_source", "conflict", "split_provider", "split_model",
}
CHAT_KEYS = {
    "error_status", "error_code", "error_param", "error_message", "stream", "transport",
    "system_prompt", "user_message", "history", "visible_tools", "namespaced_session",
}
RESPONSES_KEYS = {
    "error_status", "error_code", "error_message", "stream", "transport", "store", "input_messages",
}
RESULT_KEYS = {
    "completed", "partial", "failed", "error", "budget_exhausted", "finish_reason",
    "response_status", "chat_usage", "responses_usage", "hermes", "hard_fail",
}
TOOLS_KEYS = {"started", "progress_frames", "orphans_dropped", "dropped", "output_items"}


def build_fixture() -> dict[str, Any]:
    assert len(CASES) == len({entry["id"] for entry in CASES}), "duplicate case id"
    def jsonable(value: Any) -> Any:
        return json.loads(json.dumps(value))

    cases = [
        {"id": entry["id"], "facts": jsonable(entry["facts"]), "expected": jsonable(decide(entry["facts"]))}
        for entry in CASES
    ]
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "constants": {
            "default_host": "127.0.0.1",
            "default_port": 8642,
            "max_request_bytes": MAX_REQUEST_BYTES,
            "sse_keepalive_seconds": 10.0,
            "max_normalized_text_length": MAX_TEXT,
            "true_bool_strings": sorted(TRUE_STRINGS),
            "false_bool_strings": sorted(FALSE_STRINGS),
            "text_part_types": sorted(TEXT_PARTS),
            "image_part_types": sorted(IMAGE_PARTS),
            "file_part_types": sorted(FILE_PARTS),
            "usage_token_keys": list(USAGE_KEYS),
            "responses_fingerprint_keys": list(RESPONSES_FINGERPRINT_KEYS),
            "chat_fingerprint_keys": list(CHAT_FINGERPRINT_KEYS),
            "default_profile_handle": DEFAULT_PROFILE_HANDLE,
            "unknown_profile_error": UNKNOWN_PROFILE_ERROR,
            "unknown_profile_code": UNKNOWN_PROFILE_CODE,
            "relay_unauthorized_close_code": RELAY_UNAUTHORIZED_CLOSE_CODE,
            "route_count": len(ROUTE_TABLE),
        },
        "cases": cases,
    }


if __name__ == "__main__":
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(build_fixture(), indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(CASES)} cases)")
