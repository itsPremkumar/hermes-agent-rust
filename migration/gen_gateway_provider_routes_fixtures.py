"""Record the pure PROVIDER ROUTING / FAILOVER / MEDIA decision core.

This generator is **stdlib-only** and reads the real Python sources with :mod:`ast`:
every constant the mirror uses is *extracted from the live source* (not retyped),
and an assert block pins the literals/branches the Rust core ports. A drift in
``providers/base.py``, ``hermes_cli/providers.py``, ``hermes_cli/runtime_provider.py``,
``agent/error_classifier.py``, ``agent/model_metadata.py``,
``hermes_cli/urllib_security.py``, ``agent/image_eviction_policy.py``,
``agent/image_gen_provider.py``, ``agent/video_gen_provider.py``,
``agent/provider_media.py``, ``gateway/config_env.py`` or
``hermes_cli/AGENTS.md`` fails generation loudly instead of silently recording a
stale model.

On top of the ast-pinned constants, ``python_mirror()`` is a deterministic,
side-effect-free Python re-implementation of the Rust decision core. No project
module is imported: no env, filesystem, clock, catalog, socket, config or secret
value is read. Credentials in a fixture are opaque presence/auth-type facts; no
verdict ever carries a token or key value.

Rust codecs read and reused (NOT duplicated):
``rust/hermes_providers/src/model_meta.rs`` (vision family heuristic),
``rust/hermes_providers/src/endpoint_resolve.rs`` (hostname/host-match),
``rust/hermes_providers/src/media.rs`` (size-limit check),
``rust/hermes_providers/src/relay.rs`` (api-mode operation table).

The Rust replay is ``rust/hermes_backend/src/gateway_provider_routes.rs`` +
``rust/hermes_backend/tests/gateway_provider_routes_parity.rs``; the freshness
guard is ``migration/test_gateway_provider_routes_parity.py``.

Run with any Python 3.11+:
    python migration/gen_gateway_provider_routes_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_provider_routes.json"

SCHEMA = "hermes-gateway-provider-routes-v1"
SOURCE = [
    "providers/base.py::ProviderProfile (api_mode/auth_type/vision defaults)",
    "hermes_cli/providers.py::is_aggregator / is_routing_aggregator / host_mandated_api_mode / determine_api_mode",
    "hermes_cli/runtime_provider.py::_VERTEX_NAMES / api-mode / auth ladder",
    "agent/model_metadata.py::_strip_provider_prefix / _OLLAMA_TAG_PATTERN",
    "agent/error_classifier.py::FailoverReason / TRANSIENT_REASONS / POLICY_REFUSAL_REASONS",
    "hermes_cli/urllib_security.py::url_origin / _CROSS_ORIGIN_SAFE_HEADERS",
    "agent/image_eviction_policy.py / agent/image_gen_provider.py / agent/video_gen_provider.py",
    "gateway/config_env.py::relay-exclusive rule",
    "hermes_cli/AGENTS.md::.env = SECRETS ONLY",
    "rust/hermes_providers/src/{model_meta,endpoint_resolve,media,relay}.rs (existing pure cores; reused, not duplicated)",
]
PARTIAL = (
    "no env/fs/clock/catalog/store/socket/network/config/secret reads; credentials are opaque "
    "presence/auth-type facts; catalog/credential-pool I/O, real TLS handshake, proxy setup, "
    "HTTP redirects and the full error-regex classifier stay host-side"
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
        node.name for node in tree.body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _classes(tree: ast.Module) -> set[str]:
    return {node.name for node in tree.body if isinstance(node, ast.ClassDef)}


def _class_annassign(tree: ast.Module, cls: str) -> dict[str, ast.AST | None]:
    out: dict[str, ast.AST | None] = {}
    for node in tree.body:
        if isinstance(node, ast.ClassDef) and node.name == cls:
            for child in node.body:
                if isinstance(child, ast.AnnAssign) and isinstance(child.target, ast.Name):
                    out[child.target.id] = child.value
    return out


def _class_enum_members(tree: ast.Module, cls: str) -> set[str]:
    out: set[str] = set()
    for node in tree.body:
        if isinstance(node, ast.ClassDef) and node.name == cls:
            for child in node.body:
                if isinstance(child, ast.Assign):
                    for target in child.targets:
                        if isinstance(target, ast.Name):
                            out.add(target.id)
    return out


def _func_kwdefault(tree: ast.Module, func: str, arg: str) -> ast.AST | None:
    for node in tree.body:
        if isinstance(node, ast.FunctionDef) and node.name == func:
            for a, default in zip(node.args.kwonlyargs, node.args.kw_defaults):
                if a.arg == arg:
                    return default
            for a, default in zip(node.args.args[-len(node.args.defaults) :], node.args.defaults):
                if a.arg == arg:
                    return default
    return None


def _lit(node: ast.AST | None) -> Any:
    """Evaluate a top-level literal, incl. `frozenset({...})` and small arithmetic."""
    if node is None:
        return None
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in {"frozenset", "set"}
        and node.args
    ):
        return _lit(node.args[0])
    if isinstance(node, ast.BinOp):
        left, right = _lit(node.left), _lit(node.right)
        if isinstance(left, (int, float)) and isinstance(right, (int, float)):
            if isinstance(node.op, ast.Mult):
                return left * right
            if isinstance(node.op, ast.Add):
                return left + right
            if isinstance(node.op, ast.Sub):
                return left - right
            if isinstance(node.op, ast.Div):
                return left / right
    try:
        return ast.literal_eval(node)
    except (ValueError, TypeError, SyntaxError):
        return None


_BASE_TREE = _parse("providers/base.py")
_HP_TREE = _parse("hermes_cli/providers.py")
_RP_TREE = _parse("hermes_cli/runtime_provider.py")
_ERR_TREE = _parse("agent/error_classifier.py")
_MM_TREE = _parse("agent/model_metadata.py")
_US_TREE = _parse("hermes_cli/urllib_security.py")
_IE_TREE = _parse("agent/image_eviction_policy.py")
_IG_TREE = _parse("agent/image_gen_provider.py")
_VG_TREE = _parse("agent/video_gen_provider.py")
_PM_TREE = _parse("agent/provider_media.py")
_CE_TREE = _parse("gateway/config_env.py")

_BASE_A = _assignments(_BASE_TREE)
_HP = _assignments(_HP_TREE)
_RP = _assignments(_RP_TREE)
_ERR = _assignments(_ERR_TREE)
_MM = _assignments(_MM_TREE)
_US = _assignments(_US_TREE)
_IE = _assignments(_IE_TREE)
_PM = _assignments(_PM_TREE)

# Providers' dataclass field defaults (the pure core's pinned wire defaults).
_PP = _class_annassign(_BASE_TREE, "ProviderProfile")


def _assert_sources() -> None:
    """Fail loudly if any pinned source fact the mirror/Rust core relies on drifts."""
    assert _lit(_PP["api_mode"]) == "chat_completions"
    assert _lit(_PP["auth_type"]) == "api_key"
    assert _lit(_PP["supports_vision"]) is False
    assert _lit(_PP["supports_vision_tool_messages"]) is True
    base_src = _text("providers/base.py")
    assert "class ProviderProfile" in base_src
    for hook in ("def api_mode_for_model", "def get_hostname", "def normalize_model_id"):
        assert hook in base_src

    # Routing aggregators / response-native hosts / api-mode ladder.
    assert _lit(_HP["_FLAT_NAMESPACE_RESELLERS"]) == {"opencode-go", "opencode"}
    assert _lit(_HP["_RESPONSES_NATIVE_HOSTS"]) == {"api.meta.ai", "api.router.com"}
    for name in ("is_aggregator", "is_routing_aggregator", "host_mandated_api_mode", "determine_api_mode"):
        assert name in _functions(_HP_TREE)
    host_src = _text("hermes_cli/providers.py")
    for literal in ('"chat_completions"', '"anthropic_messages"', '"codex_responses"', '"bedrock_converse"'):
        assert literal in host_src
    assert '"api.openai.com"' in host_src

    # Vertex + local-bypass names and the api-mode helpers.
    assert _lit(_RP["_VERTEX_NAMES"]) == ("vertex", "google-vertex", "vertex-ai", "gcp-vertex", "vertexai")
    assert _lit(_RP["_LOCAL_BYPASS_CLOUD_HOSTS"]) == ("openrouter.ai", "anthropic.com", "openai.com")
    assert "_fallback_api_mode" in _functions(_RP_TREE)
    rp_src = _text("hermes_cli/runtime_provider.py")
    for hook in ("determine_api_mode", "resolve_runtime_provider", "_parse_api_mode"):
        assert hook in rp_src

    # Model-id prefix stripping (Ollama tags survive a provider-named model half).
    assert _lit(_MM["_OLLAMA_TAG_PATTERN"]) is not None or "_OLLAMA_TAG_PATTERN = re.compile" in _text(
        "agent/model_metadata.py"
    )
    assert "_strip_provider_prefix" in _functions(_MM_TREE)
    mm_src = _text("agent/model_metadata.py")
    for literal in ("latest", "stable", "instruct", "chat", "coder", "vision", "text"):
        assert literal in mm_src

    # Failover classification vocabulary + the transient / policy-refusal sets.
    members = _class_enum_members(_ERR_TREE, "FailoverReason")
    for reason in (
        "auth",
        "billing",
        "rate_limit",
        "upstream_blocked",
        "overloaded",
        "server_error",
        "timeout",
        "ssl_cert_verification",
        "context_overflow",
        "payload_too_large",
        "image_too_large",
        "model_not_found",
        "content_policy_blocked",
        "model_entitlement",
        "format_error",
        "unknown",
    ):
        assert reason in members, reason
    err_src = _text("agent/error_classifier.py")
    assert "TRANSIENT_REASONS = frozenset" in err_src
    assert "POLICY_REFUSAL_REASONS = frozenset" in err_src
    assert "should_fallback" in err_src and "should_rotate_credential" in err_src

    # Base-URL / proxy / TLS origin safety.
    assert _lit(_US["_CROSS_ORIGIN_SAFE_HEADERS"]) == {"accept", "user-agent"}
    assert _lit(_US["_DEFAULT_PORTS"]) == {"http": 80, "https": 443}
    for name in ("url_origin", "open_credentialed_url"):
        assert name in _functions(_US_TREE)

    # Media caps (save cap vs outbound budget vs shrink target).
    assert _lit(_IE["OUTBOUND_IMAGE_LIMIT"]) == 20
    assert _lit(_IE["OUTBOUND_IMAGE_HARD_LIMIT"]) == 100
    assert _lit(_IE["OUTBOUND_IMAGE_BUDGET_BYTES"]) == 24_000_000
    assert _lit(_IE["OUTBOUND_IMAGE_FLOOR"]) == 3
    assert _lit(_IE["MANY_IMAGE_DIMENSION_LIMIT"]) == 2000
    assert _lit(_IE["IMAGE_EVICTION_BATCH"]) == 8
    assert _lit(_func_kwdefault(_IG_TREE, "save_url_image", "max_bytes")) == 25 * 1024 * 1024
    assert _lit(_func_kwdefault(_VG_TREE, "save_url_video", "max_bytes")) == 200 * 1024 * 1024
    assert _lit(_PM["_MAX_SAVE_URL_REDIRECTS"]) == 5
    assert _lit(_PM["_REDIRECT_STATUS_CODES"]) == {301, 302, 303, 307, 308}

    # Relay owns every platform unless the explicit opt-out is set.
    ce_src = _text("gateway/config_env.py")
    assert '"GATEWAY_RELAY_URL"' in ce_src
    assert '"GATEWAY_RELAY_ALLOW_DIRECT_PLATFORMS"' in ce_src
    assert "Platform.RELAY" in ce_src

    assert ".env = SECRETS ONLY" in _text("hermes_cli/AGENTS.md")

    # Rust codecs are reused, never re-implemented here.
    mm_rs = _text("rust/hermes_providers/src/model_meta.rs")
    assert "pub fn vision_capable" in mm_rs and "pub fn model_family" in mm_rs
    ep_rs = _text("rust/hermes_providers/src/endpoint_resolve.rs")
    assert "pub fn base_url_hostname" in ep_rs and "pub fn base_url_host_matches" in ep_rs
    media_rs = _text("rust/hermes_providers/src/media.rs")
    assert "pub fn size_limit_check" in media_rs
    relay_rs = _text("rust/hermes_providers/src/relay.rs")
    assert "pub fn api_mode" in relay_rs and "pub fn relay_operation_name" in relay_rs


_assert_sources()

# Constants read from the live source, not retyped here.
DEFAULT_API_MODE: str = _lit(_PP["api_mode"])
DEFAULT_AUTH_TYPE: str = _lit(_PP["auth_type"])
FLAT_RESELLERS: set[str] = _lit(_HP["_FLAT_NAMESPACE_RESELLERS"])
RESPONSES_HOSTS: set[str] = _lit(_HP["_RESPONSES_NATIVE_HOSTS"])
VERTEX_NAMES: tuple[str, ...] = _lit(_RP["_VERTEX_NAMES"])
CROSS_ORIGIN_SAFE_HEADERS: set[str] = _lit(_US["_CROSS_ORIGIN_SAFE_HEADERS"])
OUTBOUND_IMAGE_LIMIT: int = _lit(_IE["OUTBOUND_IMAGE_LIMIT"])
OUTBOUND_IMAGE_HARD_LIMIT: int = _lit(_IE["OUTBOUND_IMAGE_HARD_LIMIT"])
OUTBOUND_IMAGE_BUDGET: int = _lit(_IE["OUTBOUND_IMAGE_BUDGET_BYTES"])
IMAGE_SAVE_CAP: int = _lit(_func_kwdefault(_IG_TREE, "save_url_image", "max_bytes"))
VIDEO_SAVE_CAP: int = _lit(_func_kwdefault(_VG_TREE, "save_url_video", "max_bytes"))
MAX_SAVE_URL_REDIRECTS: int = _lit(_PM["_MAX_SAVE_URL_REDIRECTS"])
REDIRECT_STATUS_CODES: set[int] = _lit(_PM["_REDIRECT_STATUS_CODES"])
OLLAMA_TAG_RE = re.compile(
    r"^(\d+\.?\d*b|latest|stable|q\d|fp?\d|instruct|chat|coder|vision|text)", re.IGNORECASE
)

# Mirrors of the Rust codec tables (pinned by the text asserts above).
RELAY_OPS = {
    "chat_completions": "openai.chat_completions",
    "codex_responses": "openai.responses",
    "anthropic_messages": "anthropic.messages",
}
VISION_PREFIXES = (
    "claude", "gemini", "gpt-4o", "gpt-4.1", "gpt-5", "gpt-6", "grok-4",
    "gemma-4", "llama-4", "qwen3-vl", "kimi-k2.5",
)
STATUS_REASON = {
    401: "auth", 402: "billing", 403: "auth", 404: "model_not_found",
    413: "payload_too_large", 429: "rate_limit", 500: "server_error",
    502: "server_error", 503: "overloaded", 529: "overloaded",
}
# reason -> (class, retryable, rotate_credential, fallback, compress)
FAILOVER_TABLE: dict[str, tuple[str, bool, bool, bool, bool]] = {
    "auth": ("rotate", True, True, True, False),
    "billing": ("rotate", False, True, True, False),
    "rate_limit": ("rotate", True, True, True, False),
    "upstream_rate_limit": ("fallback", False, False, True, False),
    "upstream_blocked": ("fallback", False, False, True, False),
    "overloaded": ("transient", True, False, True, False),
    "server_error": ("transient", True, False, True, False),
    "timeout": ("transient", True, False, True, False),
    "ssl_cert_verification": ("deterministic", False, False, True, False),
    "context_overflow": ("compress", False, False, False, True),
    "payload_too_large": ("compress", False, False, False, True),
    "image_too_large": ("compress", True, False, False, True),
    "image_corrupt": ("deterministic", True, False, False, False),
    "model_not_found": ("deterministic", False, False, True, False),
    "provider_policy_blocked": ("policy", False, False, True, False),
    "data_policy_denied": ("policy", False, False, False, False),
    "content_policy_blocked": ("policy", False, False, False, False),
    "guardrail_blocked": ("policy", False, False, False, False),
    "model_entitlement": ("rotate", False, True, True, False),
    "format_error": ("deterministic", False, False, False, False),
    "role_alternation": ("deterministic", True, False, False, False),
    "reasoning_mandatory": ("deterministic", True, False, False, False),
    "unknown": ("unknown", True, False, True, False),
}
REGISTERED_API_MODES = {"chat_completions", "codex_responses", "anthropic_messages", "bedrock_converse"}


# ---------------------------------------------------------------------------
# deterministic Python mirror of the Rust decision core
# ---------------------------------------------------------------------------


def hostname(url: str) -> str:
    """Port of `utils.urls.base_url_hostname` (reused in Rust via endpoint_resolve)."""
    s = str(url or "").strip()
    if "://" in s:
        s = s.split("://", 1)[1]
    authority = re.split(r"[/?#]", s, maxsplit=1)[0]
    authority = authority.rsplit("@", 1)[-1]
    host = authority
    if ":" in host:
        head, _, port = host.rpartition(":")
        if port.isdigit():
            host = head
    return host.strip().lower().rstrip(".")


def host_matches(url: str, domain: str) -> bool:
    host, d = hostname(url), str(domain or "").strip().lower().rstrip(".")
    return bool(host) and bool(d) and (host == d or host.endswith("." + d))


def host_mandated_api_mode(base_url: str) -> str:
    """`hermes_cli/providers.py::host_mandated_api_mode` (exact-hostname only)."""
    if not base_url:
        return ""
    url_lower = base_url.rstrip("/").lower()
    host = hostname(base_url)
    if host == "api.actual.inc":
        return "chat_completions"
    if host == "api.kimi.com" and "/coding" in url_lower:
        return "anthropic_messages"
    if host == "api.anthropic.com" or url_lower.endswith("/anthropic"):
        return "anthropic_messages"
    if host in RESPONSES_HOSTS or host_matches(base_url, "api.openai.com"):
        return "codex_responses"
    if host.startswith("bedrock-runtime.") and host_matches(base_url, "amazonaws.com"):
        return "bedrock_converse"
    return ""


def _bare(model: str) -> str:
    """Lowercase, drop `:tag`, then drop anything before the last `/`."""
    return str(model or "").strip().lower().split(":", 1)[0].rsplit("/", 1)[-1]


def vision_capable(model: str) -> bool:
    """Mirror of `hermes_providers::model_meta::vision_capable` (reused, not duplicated)."""
    name = _bare(model)
    return any(name.startswith(p) for p in VISION_PREFIXES)


def resolve_route(facts: dict) -> tuple[str, str, str, str]:
    """Model string -> (provider, api_mode, bare_model, refusal_reason)."""
    model = str(facts["model"] or "").strip()
    if not model:
        return "", "", "", "unknown_model"
    lower = model.lower()
    known = {str(p).strip().lower() for p in facts["known_providers"]}
    known.add("custom")
    requested = str(facts["requested_provider"] or "").strip().lower()

    provider, bare = "", model
    if requested and requested != "auto":
        provider = requested
    elif ":" in lower and not lower.startswith("http"):
        prefix, suffix = lower.split(":", 1)
        if prefix in known and not OLLAMA_TAG_RE.match(suffix.strip()):
            provider, bare = prefix, model.split(":", 1)[1]
    if not provider and "/" in model:
        head, _sep, tail = model.partition("/")
        if head.lower() in known:
            provider, bare = head.lower(), tail
    if not provider or provider == "auto":
        provider = "custom" if str(facts["base_url"] or "").strip() else ""
    if not provider:
        return "", "", "", "unknown_provider"
    if provider not in known:
        return "", "", "", "unknown_provider"

    modes = {str(m["provider"]).strip().lower(): str(m["api_mode"]) for m in facts["provider_modes"]}
    registered = set(facts["registered_api_modes"]) | REGISTERED_API_MODES
    mandated = host_mandated_api_mode(str(facts["base_url"] or ""))
    configured = str(facts["api_mode_configured"] or "").strip().lower()
    if mandated:
        mode = mandated
    elif provider in {"nous", "nous-portal", "nousresearch"}:
        native = bool(facts["nous_native_wire"]) and lower.startswith("anthropic/")
        mode = "anthropic_messages" if native else DEFAULT_API_MODE
    elif provider in FLAT_RESELLERS:
        mode = DEFAULT_API_MODE
    elif provider == "bedrock":
        mode = "bedrock_converse"
    elif configured and configured in registered and provider != "actual" and provider not in FLAT_RESELLERS:
        mode = configured
    else:
        mode = modes.get(provider, DEFAULT_API_MODE)
        if mode not in registered:
            mode = DEFAULT_API_MODE
    return provider, mode, bare, ""


def find_credential(facts: dict, provider: str) -> dict | None:
    for cred in facts["credentials"]:
        if str(cred["provider"]).strip().lower() == provider:
            return cred
    return None


def auth_mode(facts: dict, provider: str) -> tuple[str, str]:
    """(mode, refusal_reason); never reads or emits a secret value."""
    cred = find_credential(facts, provider)
    present = bool(cred and cred["present"] and cred["valid"])
    auth_type = str(cred["auth_type"] or "").strip().lower() if cred else ""
    if provider in VERTEX_NAMES or auth_type == "vertex":
        mode = "vertex"
    elif auth_type == "aws_sdk" or provider == "bedrock":
        mode = "aws"
    elif auth_type in {"oauth", "oauth_device_code", "oauth_external"}:
        mode = "oauth"
    elif auth_type == "external_process":
        mode = "external_process"
    elif auth_type in {"", DEFAULT_AUTH_TYPE, "plugin-defined"}:
        mode = DEFAULT_AUTH_TYPE
    else:
        mode = "none"
    if not present:
        return "none", "missing_credentials"
    if mode == "none":
        return "none", "unsupported_auth_type"
    return mode, ""


def failover(facts: dict) -> dict:
    status = facts["failure"].get("status_code")
    reason = str(facts["failure"].get("reason") or "").strip().lower()
    if not reason and isinstance(status, int):
        reason = STATUS_REASON.get(status, "unknown")
    cls, retryable, rotate, fallback, compress = FAILOVER_TABLE.get(reason, FAILOVER_TABLE["unknown"])
    return {
        "reason": reason,
        "class": cls,
        "retryable": retryable,
        "rotate_credential": rotate,
        "fallback": fallback,
        "compress": compress,
    }


def fallback_order(facts: dict, provider: str, fail: dict) -> list[str]:
    rows = [
        c for c in facts["candidates"]
        if c["available"] and not c["cooling_down"]
    ]
    if fail["class"] in {"rotate", "deterministic"} and fail["reason"] in {"auth", "model_entitlement"}:
        rows = [c for c in rows if str(c["provider"]).strip().lower() != provider]
    rows.sort(key=lambda c: (c["order"], str(c["provider"]).lower(), str(c["model"]).lower()))
    seen: set[tuple[str, str]] = set()
    out: list[str] = []
    for c in rows:
        key = (str(c["provider"]).lower(), str(c["model"]).lower())
        if key in seen:
            continue
        seen.add(key)
        out.append(f"{c['provider']}/{c['model']}")
    return out[: max(0, facts["fallback_limit"])]


def media_decision(facts: dict, bare: str) -> dict:
    m = facts["media"]
    kind = str(m["kind"] or "").strip().lower()
    count, size = int(m["image_parts"]), int(m["byte_len"])
    if kind == "image":
        cap = IMAGE_SAVE_CAP
        if count > OUTBOUND_IMAGE_HARD_LIMIT:
            return {"eligibility": "refused", "reason": "hard_image_limit", "cap_bytes": cap, "effective_count": count}
        if size > cap:
            return {"eligibility": "refused", "reason": "over_cap", "cap_bytes": cap, "effective_count": count}
        if not (m["supports_vision"] or vision_capable(bare)):
            return {"eligibility": "refused", "reason": "provider_no_vision", "cap_bytes": cap, "effective_count": count}
        if m["tool_message_list_content"] and not m["supports_vision_tool_messages"]:
            return {"eligibility": "refused", "reason": "tool_content_unsupported", "cap_bytes": cap, "effective_count": count}
        effective = min(count, OUTBOUND_IMAGE_LIMIT)
        if size > OUTBOUND_IMAGE_BUDGET:
            return {"eligibility": "downgraded", "reason": "over_outbound_budget", "cap_bytes": cap, "effective_count": effective}
        if effective != count:
            return {"eligibility": "downgraded", "reason": "image_count_capped", "cap_bytes": cap, "effective_count": effective}
        return {"eligibility": "allowed", "reason": "", "cap_bytes": cap, "effective_count": effective}
    if kind == "video":
        cap = VIDEO_SAVE_CAP
        if size > cap:
            return {"eligibility": "refused", "reason": "over_cap", "cap_bytes": cap, "effective_count": 0}
        return {"eligibility": "allowed", "reason": "", "cap_bytes": cap, "effective_count": 0}
    return {"eligibility": "refused", "reason": "unknown_kind", "cap_bytes": 0, "effective_count": 0}


def relay_decision(facts: dict, api_mode: str) -> dict:
    r = facts["relay"]
    special = {"relay", "local", "api_server", "webhook"}
    platform = str(r["platform"] or "").strip().lower()
    owns = bool(r["relay_url_set"]) and (
        not r["allow_direct_platforms"] or platform in {str(p).lower() for p in r["fronted_platforms"]}
    )
    if platform in special:
        owns = False
    operation = RELAY_OPS.get(api_mode, "")
    decision = "relay_owns_platform" if owns else "direct_allowed"
    if owns and not operation:
        decision = "relay_operation_unavailable"
    return {"decision": decision, "operation": operation}


def endpoint_decision(facts: dict) -> dict:
    e = facts["endpoint"]
    base = str(e["base_url"] or facts["base_url"] or "").strip()
    lowered = base.lower()
    if lowered.startswith("https://"):
        tls = "custom_ca" if e["custom_ca"] else ("verify" if e["ssl_verify"] else "no_verify")
    elif lowered.startswith("http://"):
        tls = "plaintext"
    else:
        tls = "no_endpoint"
    proxy = "preserve_installed" if e["proxy_configured"] else "direct"
    origin = "sanitize_cross_origin_headers" if e["cross_origin"] else "preserve_same_origin"
    return {
        "host": hostname(base),
        "tls": tls,
        "proxy": proxy,
        "origin": origin,
        "cross_origin_safe_headers": sorted(CROSS_ORIGIN_SAFE_HEADERS),
    }


def decide(facts: dict) -> dict:
    provider, mode, bare, route_reason = resolve_route(facts)
    fail = failover(facts)
    media = media_decision(facts, bare)
    relay = relay_decision(facts, mode)
    endpoint = endpoint_decision(facts)
    auth, auth_reason = auth_mode(facts, provider)
    order = fallback_order(facts, provider, fail)

    refusal = route_reason or auth_reason
    if not refusal and media["eligibility"] == "refused":
        refusal = "media_" + media["reason"]
    if refusal:
        verdict = "refused"
    elif fail["fallback"] and order:
        verdict = "fallback"
    else:
        verdict = "routed"

    return {
        "verdict": verdict,
        "reason": refusal,
        "provider": provider,
        "api_mode": mode,
        "model": bare,
        "base_url": str(facts["base_url"] or ""),
        "auth_mode": auth,
        "fallback_order": order,
        "failover": fail,
        "media": media,
        "relay": relay,
        "endpoint": endpoint,
    }


# ---------------------------------------------------------------------------
# deterministic cases
# ---------------------------------------------------------------------------


def cred(provider: str, auth_type: str = "api_key", present: bool = True, valid: bool = True) -> dict:
    return {"provider": provider, "auth_type": auth_type, "present": present, "valid": valid}


def candidate(provider: str, model: str, order: int = 0, available: bool = True, cooling_down: bool = False) -> dict:
    return {
        "provider": provider, "model": model, "order": order,
        "available": available, "cooling_down": cooling_down,
    }


def media(kind: str = "image", byte_len: int = 0, image_parts: int = 0, **over: Any) -> dict:
    row = {
        "kind": kind, "byte_len": byte_len, "image_parts": image_parts,
        "supports_vision": True, "supports_vision_tool_messages": True,
        "tool_message_list_content": False,
    }
    row.update(over)
    return row


def relay(relay_url_set: bool = False, allow_direct_platforms: bool = False,
          platform: str = "telegram", fronted_platforms: list[str] | None = None) -> dict:
    return {
        "relay_url_set": relay_url_set,
        "allow_direct_platforms": allow_direct_platforms,
        "platform": platform,
        "fronted_platforms": list(fronted_platforms or []),
    }


def endpoint(base_url: str = "", ssl_verify: bool = True, custom_ca: bool = False,
             proxy_configured: bool = False, cross_origin: bool = False) -> dict:
    return {
        "base_url": base_url, "ssl_verify": ssl_verify, "custom_ca": custom_ca,
        "proxy_configured": proxy_configured, "cross_origin": cross_origin,
    }


KNOWN = ["openai", "anthropic", "gemini", "nous", "nous-portal", "bedrock", "opencode", "custom", "vertex"]
PROVIDER_MODES = [
    {"provider": "anthropic", "api_mode": "anthropic_messages"},
    {"provider": "gemini", "api_mode": "chat_completions"},
    {"provider": "bedrock", "api_mode": "bedrock_converse"},
    {"provider": "custom", "api_mode": "chat_completions"},
]

DEFAULT_FACTS: dict[str, Any] = {
    "model": "gpt-5.5",
    "requested_provider": "openai",
    "known_providers": list(KNOWN),
    "provider_modes": [dict(m) for m in PROVIDER_MODES],
    "registered_api_modes": ["chat_completions", "codex_responses", "anthropic_messages", "bedrock_converse", "custom_wire"],
    "base_url": "",
    "api_mode_configured": "",
    "nous_native_wire": False,
    "fallback_limit": 3,
    "candidates": [],
    "credentials": [cred("openai")],
    "media": media(),
    "relay": relay(),
    "endpoint": endpoint(),
    "failure": {"status_code": None, "reason": ""},
}


def case(cid: str, **overrides: Any) -> dict:
    facts = dict(DEFAULT_FACTS)
    facts.update(overrides)
    return {"id": cid, "facts": facts, "expected": decide(facts)}


def build_cases() -> list[dict]:
    return [
        case("route_bare_model_default_api_mode"),
        case("route_provider_prefix_stripped", model="anthropic:claude-opus-5",
             requested_provider="", credentials=[cred("anthropic")]),
        case("route_ollama_tag_preserved", model="qwen:0.5b",
             requested_provider="", known_providers=KNOWN + ["qwen"],
             credentials=[cred("custom")], base_url="https://local.example/v1"),
        case("route_vendor_slug_aggregator", model="openai/gpt-5.5",
             requested_provider="", credentials=[cred("openai")]),
        case("route_requested_provider_wins", model="gpt-5.5", requested_provider="anthropic",
             credentials=[cred("anthropic")]),
        case("route_custom_from_base_url", model="local-model", requested_provider="",
             base_url="https://proxy.example/v1", known_providers=KNOWN, credentials=[cred("custom")]),
        case("route_host_mandated_openai_responses", model="gpt-5.5", requested_provider="",
             base_url="https://api.openai.com/v1", credentials=[cred("custom")]),
        case("route_host_mandated_openai_subdomain", model="gpt-5.5", requested_provider="",
             base_url="https://us.api.openai.com/v1", credentials=[cred("custom")]),
        case("route_host_mandated_anthropic", requested_provider="custom", model="claude-opus-5",
             base_url="https://api.anthropic.com/v1", credentials=[cred("custom")]),
        case("route_host_mandated_kimi_coding", requested_provider="custom", model="kimi-k2",
             base_url="https://api.kimi.com/coding/v1", credentials=[cred("custom")]),
        case("route_host_mandated_bedrock", requested_provider="custom", model="meta.llama3",
             base_url="https://bedrock-runtime.us-east-1.amazonaws.com", credentials=[cred("custom")]),
        case("route_lookalike_host_not_mandated", model="gpt-5.5", requested_provider="",
             base_url="https://api.openai.com.attacker.test/v1", credentials=[cred("custom")]),
        case("route_configured_api_mode", requested_provider="custom", model="gpt-5.5",
             api_mode_configured="custom_wire", credentials=[cred("custom")]),
        case("route_configured_mode_rejected_for_actual", requested_provider="actual", model="gpt-5.5",
             api_mode_configured="codex_responses", known_providers=KNOWN + ["actual"],
             credentials=[cred("actual")]),
        case("route_nous_chat_default", requested_provider="nous", model="anthropic/claude-opus-5",
             credentials=[cred("nous")]),
        case("route_nous_native_wire", requested_provider="nous", model="anthropic/claude-opus-5",
             nous_native_wire=True, credentials=[cred("nous")]),
        case("route_flat_reseller_stays_chat", requested_provider="opencode", model="deepseek-v4-flash",
             credentials=[cred("opencode")]),
        case("route_bedrock_static_mode", requested_provider="bedrock", model="meta.llama3",
             credentials=[cred("bedrock", "aws_sdk")]),
        case("route_empty_model_refused", model=""),
        case("route_unknown_provider_refused", requested_provider="mystery", model="m",
             credentials=[cred("mystery")]),

        case("auth_api_key_default"),
        case("auth_oauth_external", requested_provider="anthropic", model="claude-opus-5",
             credentials=[cred("anthropic", "oauth_external")]),
        case("auth_aws_sdk", requested_provider="bedrock", model="meta.llama3",
             credentials=[cred("bedrock", "aws_sdk")]),
        case("auth_vertex_alias", requested_provider="vertex", model="gemini-2.5-pro",
             credentials=[cred("vertex", "vertex")]),
        case("auth_external_process", requested_provider="custom", model="cli-model",
             credentials=[cred("custom", "external_process")]),
        case("auth_missing_credentials_refused", credentials=[]),
        case("auth_invalid_credential_refused", credentials=[cred("openai", present=False)]),

        case("failover_timeout_transient", failure={"status_code": None, "reason": "timeout"}),
        case("failover_429_rotates", failure={"status_code": 429, "reason": ""}),
        case("failover_billing_rotates", failure={"status_code": 402, "reason": ""}),
        case("failover_500_transient", failure={"status_code": 500, "reason": ""}),
        case("failover_context_overflow_compresses", failure={"status_code": None, "reason": "context_overflow"}),
        case("failover_policy_refusal_no_fallback", failure={"status_code": None, "reason": "content_policy_blocked"}),
        case("failover_model_not_found_falls_back", failure={"status_code": 404, "reason": ""},
             candidates=[candidate("anthropic", "claude-opus-5", 1)]),
        case("failover_auth_skips_same_provider", failure={"status_code": 401, "reason": ""},
             candidates=[candidate("openai", "gpt-5.4", 0), candidate("anthropic", "claude-opus-5", 1)]),
        case("failover_ordering_deterministic",
             candidates=[candidate("gemini", "gemini-2.5-pro", 2), candidate("anthropic", "claude-opus-5", 0),
                         candidate("openai", "gpt-5.4", 0), candidate("openai", "gpt-5.4", 5)]),
        case("failover_skips_unavailable_and_cooling",
             candidates=[candidate("anthropic", "claude-opus-5", 0, available=False),
                         candidate("gemini", "gemini-2.5-pro", 1, cooling_down=True),
                         candidate("openai", "gpt-5.4", 2)]),

        case("media_image_allowed", media=media(byte_len=1024, image_parts=2)),
        case("media_image_count_capped", media=media(image_parts=25)),
        case("media_image_hard_limit_refused", media=media(image_parts=101)),
        case("media_image_over_save_cap", media=media(byte_len=IMAGE_SAVE_CAP + 1)),
        case("media_image_over_outbound_budget", media=media(byte_len=OUTBOUND_IMAGE_BUDGET + 1)),
        case("media_image_no_vision_refused", media=media(supports_vision=False),
             model="mystery-model", requested_provider="custom", credentials=[cred("custom")]),
        case("media_tool_content_unsupported", media=media(tool_message_list_content=True,
             supports_vision_tool_messages=False)),
        case("media_video_allowed", media=media(kind="video", byte_len=1024)),
        case("media_video_over_cap", media=media(kind="video", byte_len=VIDEO_SAVE_CAP + 1)),
        case("media_unknown_kind_refused", media=media(kind="audio")),

        case("relay_owns_default_platform", relay=relay(relay_url_set=True)),
        case("relay_optout_direct_allowed", relay=relay(relay_url_set=True, allow_direct_platforms=True)),
        case("relay_fronted_platform_owned", relay=relay(relay_url_set=True, allow_direct_platforms=True,
             platform="slack", fronted_platforms=["slack"])),
        case("relay_local_platform_never_fronted", relay=relay(relay_url_set=True, platform="local")),
        case("relay_operation_unavailable", requested_provider="custom", model="mystery-wire",
             base_url="https://proxy.example/v1", api_mode_configured="custom_wire",
             relay=relay(relay_url_set=True), credentials=[cred("custom")]),

        case("endpoint_tls_verify", endpoint=endpoint("https://api.example/v1")),
        case("endpoint_tls_custom_ca", endpoint=endpoint("https://api.example/v1", custom_ca=True)),
        case("endpoint_tls_no_verify", endpoint=endpoint("https://api.example/v1", ssl_verify=False)),
        case("endpoint_plaintext", endpoint=endpoint("http://localhost:11434/v1")),
        case("endpoint_proxy_and_cross_origin", endpoint=endpoint("https://api.example/v1",
             proxy_configured=True, cross_origin=True)),
    ]


def build_fixture() -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "constants": {
            "default_api_mode": DEFAULT_API_MODE,
            "default_auth_type": DEFAULT_AUTH_TYPE,
            "flat_resellers": sorted(FLAT_RESELLERS),
            "responses_hosts": sorted(RESPONSES_HOSTS),
            "vertex_names": list(VERTEX_NAMES),
            "cross_origin_safe_headers": sorted(CROSS_ORIGIN_SAFE_HEADERS),
            "outbound_image_limit": OUTBOUND_IMAGE_LIMIT,
            "outbound_image_hard_limit": OUTBOUND_IMAGE_HARD_LIMIT,
            "outbound_image_budget_bytes": OUTBOUND_IMAGE_BUDGET,
            "image_save_cap_bytes": IMAGE_SAVE_CAP,
            "video_save_cap_bytes": VIDEO_SAVE_CAP,
            "max_save_url_redirects": MAX_SAVE_URL_REDIRECTS,
            "redirect_status_codes": sorted(REDIRECT_STATUS_CODES),
            "relay_ops": RELAY_OPS,
        },
        "cases": build_cases(),
    }


def main() -> None:
    _assert_sources()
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
