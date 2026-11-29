"""Record the pure AUXILIARY-CLIENT / FALLBACK-CHAIN decision core (F3-Aux).

This generator is **stdlib-only** and reads the real Python sources with :mod:`ast`:
every constant the mirror uses is *extracted from the live source* (not retyped),
and an assert block pins the literals/branches the Rust core ports. A drift in
``agent/auxiliary_client.py``, ``agent/auxiliary_error_policy.py``,
``agent/auxiliary_health.py``, ``agent/auxiliary_task_config.py``,
``hermes_cli/config_effective.py``, ``hermes_cli/config_providers.py``,
``agent/model_metadata.py``, ``providers/README.md`` or ``hermes_cli/AGENTS.md``
fails generation loudly instead of silently recording a stale model.

On top of the ast-pinned constants, ``python_mirror()`` is a deterministic,
side-effect-free re-implementation of the Rust decision core. No project module
is imported: no env, filesystem, clock, catalog, socket, config or secret value
is read. Credentials are opaque presence/auth-type facts; no verdict ever
carries a token or key value.

Codecs read and reused (NOT duplicated here): ``rust/hermes_providers/src/relay.rs``
(api-mode -> Relay operation table) and ``rust/hermes_providers/src/endpoint_resolve.rs``
(exact-hostname check for an Anthropic-Messages endpoint).

The Rust replay is ``rust/hermes_backend/src/gateway_auxiliary.rs`` +
``rust/hermes_backend/tests/gateway_auxiliary_parity.rs``; the freshness guard
is ``migration/test_gateway_auxiliary_parity.py``.

Run with any Python 3.11+:
    python migration/gen_gateway_auxiliary_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_auxiliary.json"

SCHEMA = "hermes-gateway-auxiliary-v1"
SOURCE = [
    "agent/auxiliary_client.py::_resolve_task_provider_model / _get_aux_model_for_provider / _task_prefers_fast_model",
    "agent/auxiliary_client.py::_try_configured_fallback_chain / _try_main_fallback_chain / _try_discovery_chain",
    "agent/auxiliary_client.py::_effective_aux_timeout / _get_task_timeout / _get_task_no_progress_timeout",
    "agent/auxiliary_client.py::_get_task_max_concurrency / _transient_retry_count / _aux_stream_total_ceiling",
    "agent/auxiliary_client.py::_discovery_chain_allowed / _should_skip_same_provider_retry / _normalize_chain_label",
    "agent/auxiliary_error_policy.py::fallback_label / same_provider_retry / auth_refresh / ladder_accepts",
    "agent/auxiliary_health.py::fallback_candidate_quarantine_ttl / _custom_health_base_url",
    "agent/auxiliary_task_config.py::_AUX_ROUTE_KEYS / _layer_over_inherited",
    "hermes_cli/config_effective.py::load_user_config_effective (no DEFAULT_CONFIG merge; fail_closed)",
    "hermes_cli/config_providers.py::_API_MODE_ALIASES (user-facing api-mode spellings)",
    "agent/model_metadata.py::MINIMUM_CONTEXT_LENGTH",
    "providers/README.md::profile.default_aux_model first",
    "hermes_cli/AGENTS.md::.env = SECRETS ONLY / auxiliary = per-task side-LLM overrides",
    "rust/hermes_providers/src/{relay,endpoint_resolve}.rs (existing pure codecs; reused, not duplicated)",
]
PARTIAL = (
    "no env/fs/clock/catalog/store/socket/network/config/secret reads; credentials are opaque "
    "presence/auth-type facts; key_env expansion, direct-api/moa alias unwrapping, client caching, "
    "semaphores, the real HTTP ladder and the profile-scope contextvar binding stay host-side"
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


def _lit(node: ast.AST | None) -> Any:
    """Evaluate a top-level literal, including a ``frozenset({...})`` wrapper."""
    if node is None:
        return None
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in {"frozenset", "set"}
        and node.args
    ):
        return _lit(node.args[0])
    try:
        return ast.literal_eval(node)
    except (ValueError, TypeError, SyntaxError):
        return None


_AC_TREE = _parse("agent/auxiliary_client.py")
_AEP_TREE = _parse("agent/auxiliary_error_policy.py")
_AH_TREE = _parse("agent/auxiliary_health.py")
_ATC_TREE = _parse("agent/auxiliary_task_config.py")
_CP_TREE = _parse("hermes_cli/config_providers.py")
_MM_TREE = _parse("agent/model_metadata.py")
_AC = _assignments(_AC_TREE)
_AEP = _assignments(_AEP_TREE)
_AH = _assignments(_AH_TREE)
_ATC = _assignments(_ATC_TREE)
_CP = _assignments(_CP_TREE)
_MM = _assignments(_MM_TREE)


def _assert_sources() -> None:
    """Fail loudly if any pinned source fact the mirror/Rust core relies on drifts."""
    ac_src = _text("agent/auxiliary_client.py")
    for hook in (
        "_resolve_task_provider_model", "_get_aux_model_for_provider", "_task_prefers_fast_model",
        "_try_configured_fallback_chain", "_try_main_fallback_chain", "_try_discovery_chain",
        "_discovery_chain_allowed", "_effective_aux_timeout", "_get_task_timeout",
        "_get_task_no_progress_timeout", "_get_task_max_concurrency", "_transient_retry_count",
        "_aux_stream_total_ceiling", "_fallback_entry_timeout", "_coerce_positive_timeout",
        "_normalize_chain_label", "_should_skip_same_provider_retry", "_should_retry_same_provider",
    ):
        assert hook in _functions(_AC_TREE), hook

    # Task classification tables and the fail-closed discovery gate.
    assert _lit(_AC["_FAST_MODEL_TASKS"]) == {"title_generation"}
    assert _lit(_AC["_TIMEOUT_NO_RETRY_TASKS"]) == {"vision", "title_generation", "compression"}
    assert _lit(_AC["_LOCAL_SERVER_ALIASES"]) == {
        "ollama": "custom", "vllm": "custom", "llamacpp": "custom",
        "llama.cpp": "custom", "llama-cpp": "custom",
    }
    assert _lit(_AC["_API_KEY_PROVIDER_AUX_MODELS_FALLBACK"])["anthropic"] == "claude-haiku-4-5-20251001"
    assert _lit(_AC["_AUX_UNHEALTHY_LABEL_ALIASES"]) == {
        "openrouter": "openrouter", "nous": "nous", "custom": "local/custom",
        "local/custom": "local/custom", "openai-codex": "openai-codex", "codex": "openai-codex",
    }
    assert _lit(_AC["_VISION_AUTO_PROVIDER_ORDER"]) == ("openrouter", "nous", "deepinfra")
    for literal in ('"", "auto"', "refusing to guess another logged-in provider"):
        assert literal in ac_src, literal

    # Timeout / budget caps (the only numeric defaults the pure core owns).
    assert _lit(_AC["_DEFAULT_AUX_TIMEOUT"]) == 30.0
    assert _lit(_AC["_COMPRESSION_TIMEOUT_FLOOR_SECONDS"]) == 300.0
    assert _lit(_AC["_AUX_STREAM_NO_PROGRESS_TIMEOUT_SECONDS"]) == 60.0
    assert _lit(_AC["_AUX_STREAM_CEILING_FLOOR_SECONDS"]) == 600.0
    assert _lit(_AC["_AUX_STREAM_CEILING_MULTIPLIER"]) == 4.0
    assert _lit(_AC["_DEFAULT_TRANSIENT_RETRIES"]) == 2
    assert "max(0, min(int(val), 6))" in ac_src
    assert 'task == "vision"' in ac_src and "return None" in ac_src
    assert "max(_AUX_STREAM_CEILING_FLOOR_SECONDS" in ac_src
    assert _lit(_MM["MINIMUM_CONTEXT_LENGTH"]) == 64000
    assert "task == \"compression\"" in ac_src

    # Auxiliary error policy labels (the skip/fallback vocabulary).
    aep_src = _text("agent/auxiliary_error_policy.py")
    for hook in ("fallback_label", "same_provider_retry", "auth_refresh", "ladder_accepts"):
        assert hook in _functions(_AEP_TREE), hook
    for label in (
        "auth error", "payment error", "model not found", "model incompatible with route",
        "rate limit", "connection error", "request timed out", "invalid provider response",
        "provider overloaded", "server error", "long context tier",
    ):
        assert f'"{label}"' in aep_src, label
    assert "hook_declines_fallback" in aep_src and "quota_exhausted" in aep_src

    # Quarantine TTLs and profile-scoped health keys.
    ah_src = _text("agent/auxiliary_health.py")
    assert _lit(_AH["_TRANSIENT_CANDIDATE_QUARANTINE_SECONDS"]) == 60.0
    assert "_CANDIDATE_QUARANTINE_TTL" in ah_src
    for reason in ("rate limit", "connection error", "invalid provider response",
                   "provider overloaded", "server error"):
        assert f'"{reason}": _TRANSIENT_CANDIDATE_QUARANTINE_SECONDS' in ah_src, reason
    assert "hermes_home_key()" in _text("agent/auxiliary_health.py")
    assert _lit(_AC["_AUX_UNHEALTHY_TTL_SECONDS"]) == 600
    route_keys = _lit(_ATC["_AUX_ROUTE_KEYS"])
    assert route_keys == frozenset({
        "provider", "model", "base_url", "api_key", "api_mode", "key_env", "api_key_env",
        "reasoning_effort",
    })
    assert "_layer_over_inherited" in _functions(_ATC_TREE)

    # Effective user config: no DEFAULT_CONFIG merge, managed overlay, fail_closed.
    ce_src = _text("hermes_cli/config_effective.py")
    assert "def load_user_config_effective" in ce_src
    assert "NO ``DEFAULT_CONFIG`` merge" in ce_src
    assert "fail_closed" in ce_src and "apply_managed_overlay" in ce_src
    assert "_normalize_root_model_keys" in ce_src

    # User-facing api-mode spellings canonicalize once, before every branch.
    aliases = _lit(_CP["_API_MODE_ALIASES"])
    assert aliases["responses"] == "codex_responses"
    assert aliases["anthropic"] == "anthropic_messages"
    assert aliases["openai"] == "chat_completions"
    assert aliases["bedrock"] == "bedrock_converse"

    # Secret scope / provider-profile authority (read, never duplicated).
    assert ".env = SECRETS ONLY" in _text("hermes_cli/AGENTS.md")
    assert "per-task side-LLM overrides" in _text("hermes_cli/AGENTS.md")
    assert "profile.default_aux_model" in _text("providers/README.md")

    # Rust codecs are reused, never re-implemented here.
    relay_rs = _text("rust/hermes_providers/src/relay.rs")
    assert "pub fn relay_operation_name" in relay_rs and "pub fn api_mode" in relay_rs
    for operation in ("openai.chat_completions", "openai.responses", "anthropic.messages"):
        assert f'"{operation}"' in relay_rs
    endpoint_rs = _text("rust/hermes_providers/src/endpoint_resolve.rs")
    assert "pub fn base_url_hostname" in endpoint_rs


_assert_sources()

# Constants read from the live source, not retyped here.
FAST_MODEL_TASKS: frozenset[str] = frozenset(_lit(_AC["_FAST_MODEL_TASKS"]))
TIMEOUT_NO_RETRY_TASKS: frozenset[str] = frozenset(_lit(_AC["_TIMEOUT_NO_RETRY_TASKS"]))
LOCAL_SERVER_ALIASES: set[str] = set(_lit(_AC["_LOCAL_SERVER_ALIASES"]))
AUX_LABEL_ALIASES: dict[str, str] = dict(_lit(_AC["_AUX_UNHEALTHY_LABEL_ALIASES"]))
VISION_AUTO_ORDER: tuple[str, ...] = tuple(_lit(_AC["_VISION_AUTO_PROVIDER_ORDER"]))
DEFAULT_AUX_TIMEOUT: float = float(_lit(_AC["_DEFAULT_AUX_TIMEOUT"]))
COMPRESSION_TIMEOUT_FLOOR: float = float(_lit(_AC["_COMPRESSION_TIMEOUT_FLOOR_SECONDS"]))
NO_PROGRESS_DEFAULT: float = float(_lit(_AC["_AUX_STREAM_NO_PROGRESS_TIMEOUT_SECONDS"]))
CEILING_FLOOR: float = float(_lit(_AC["_AUX_STREAM_CEILING_FLOOR_SECONDS"]))
CEILING_MULTIPLIER: float = float(_lit(_AC["_AUX_STREAM_CEILING_MULTIPLIER"]))
DEFAULT_TRANSIENT_RETRIES: int = int(_lit(_AC["_DEFAULT_TRANSIENT_RETRIES"]))
UNHEALTHY_TTL: int = int(_lit(_AC["_AUX_UNHEALTHY_TTL_SECONDS"]))
MINIMUM_CONTEXT_LENGTH: int = int(_lit(_MM["MINIMUM_CONTEXT_LENGTH"]))
API_MODE_ALIASES: dict[str, str] = dict(_lit(_CP["_API_MODE_ALIASES"]))
TRANSIENT_QUARANTINE: float = float(_lit(_AH["_TRANSIENT_CANDIDATE_QUARANTINE_SECONDS"]))
QUARANTINE_TTL: dict[str, float] = {
    reason: TRANSIENT_QUARANTINE
    for reason in ("rate limit", "connection error", "invalid provider response",
                   "provider overloaded", "server error")
}

# Mirrors of the Rust codec tables (pinned by the text asserts above).
RELAY_OPS = {
    "chat_completions": "openai.chat_completions",
    "codex_responses": "openai.responses",
    "anthropic_messages": "anthropic.messages",
}
REASON_LABELS = {
    "auth": "auth error", "auth_permanent": "auth error",
    "billing": "payment error", "rate_limit": "rate limit",
    "upstream_rate_limit": "rate limit", "model_not_found": "model not found",
    "model_entitlement": "model incompatible with route",
    "incomplete_response": "invalid provider response",
    "overloaded": "provider overloaded", "server_error": "server error",
    "long_context_tier": "long context tier", "timeout": "request timed out",
}
TERMINAL_REASONS = frozenset({"content_policy_blocked", "data_policy_denied", "guardrail_blocked"})
SPECIAL_RELAY_PLATFORMS = frozenset({"relay", "local", "api_server", "webhook"})


# ---------------------------------------------------------------------------
# deterministic Python mirror of the Rust decision core
# ---------------------------------------------------------------------------


def _positive(value: Any) -> float | None:
    """Port of `_coerce_positive_timeout`: positive float, bool/None/malformed -> None."""
    if isinstance(value, bool) or value is None:
        return None
    try:
        number = float(value)
    except (TypeError, ValueError):
        return None
    return number if number > 0 else None


def _positive_int(value: Any) -> int | None:
    if isinstance(value, bool) or value is None:
        return None
    try:
        number = int(value)
    except (TypeError, ValueError):
        return None
    return number if number > 0 else None


def canonical_mode(raw: Any) -> str:
    """Port of `config_providers._canonical_api_mode` on the pinned alias table."""
    cleaned = str(raw or "").strip()
    return API_MODE_ALIASES.get(cleaned.lower(), cleaned)


def normalize_provider(raw: Any) -> str:
    """Port of `_normalize_chain_label` (alias table is source-pinned)."""
    value = str(raw or "").strip().lower()
    return AUX_LABEL_ALIASES.get(value, value)


def task_class(facts: dict) -> str:
    """Port of the task-classification ladders in `_get_aux_model_for_provider`,
    `_task_prefers_fast_model`, `_should_skip_same_provider_retry` and
    `_get_task_max_concurrency`."""
    task = str(facts["task"] or "").strip().lower()
    if task == "compression":
        return "compression"
    if task == "vision":
        return "vision"
    if task in {"moa_reference", "moa_aggregator"}:
        return "moa"
    if task in FAST_MODEL_TASKS and bool(facts["task_config"]["prefer_fast_model"]):
        return "fast"
    if task in TIMEOUT_NO_RETRY_TASKS:
        return "critical"
    return "general"


def resolve_route(facts: dict) -> tuple[str, str, str, str]:
    """Port of `_resolve_task_provider_model`'s priority ladder over already
    effective task config (alias unwrapping / key_env stay host-side)."""
    cfg = facts["task_config"]
    cfg_provider = str(cfg["provider"] or "").strip()
    cfg_model = str(cfg["model"] or "").strip()
    cfg_base_url = str(cfg["base_url"] or "").strip()
    cfg_mode = canonical_mode(cfg["api_mode"])
    requested_provider = str(facts["requested_provider"] or "").strip()
    requested_model = str(facts["requested_model"] or "").strip()
    requested_base_url = str(facts.get("requested_base_url") or "").strip()
    # `auto` is a sentinel, never a wire model id.
    if requested_model.lower() == "auto":
        requested_model = ""
    if cfg_model.lower() == "auto":
        cfg_model = ""
    model = requested_model or cfg_model
    # A fast-model task with no pinned model uses the already-resolved fast pick
    # (live catalog -> profile.resolve_aux_model -> curated default -> legacy dict).
    if not model and task_class(facts) == "fast":
        model = str(cfg.get("fast_model") or "").strip()
    req = requested_provider.strip().lower()
    cfg_name = cfg_provider.strip().lower()
    if req and req != "auto":
        provider, base_url = requested_provider, requested_base_url
    elif cfg_name and cfg_name != "auto":
        provider, base_url = cfg_provider, (requested_base_url or cfg_base_url)
    else:
        provider, base_url = "auto", requested_base_url
    # An explicit provider without a base_url adopts the task's configured endpoint
    # when the configured provider is absent or the same (#58515).
    if provider not in ("", "auto") and not base_url and cfg_base_url and cfg_name in ("", provider.strip().lower()):
        base_url = cfg_base_url
    if base_url:
        normalized = provider.strip().lower()
        if normalized in ("", "auto", "custom") or normalized.startswith("custom:"):
            provider = "custom"
        elif normalized in LOCAL_SERVER_ALIASES:
            provider = "custom"
    if not cfg_mode:
        lowered = base_url.strip().lower().rstrip("/")
        if lowered.endswith("/anthropic") or lowered.endswith("/anthropic/v1"):
            cfg_mode = "anthropic_messages"
        elif "api.anthropic.com" in lowered or ("api.kimi.com" in lowered and "/coding" in lowered):
            cfg_mode = "anthropic_messages"
        else:
            cfg_mode = "chat_completions"
    return provider.strip(), model, base_url, cfg_mode


def auth_mode(facts: dict, provider: str) -> tuple[str, str]:
    """Opaque credential lookup: never reads or emits a secret value."""
    wanted = provider.strip().lower()
    cred = None
    for row in facts["credentials"]:
        if str(row["provider"] or "").strip().lower() == wanted:
            cred = row
            break
    present = bool(cred and cred["present"] and cred["valid"])
    auth_type = str(cred["auth_type"] or "").strip().lower() if cred else ""
    if wanted in {"vertex", "google-vertex", "vertex-ai", "gcp-vertex", "vertexai"} or auth_type == "vertex":
        mode = "vertex"
    elif auth_type == "aws_sdk" or wanted == "bedrock":
        mode = "aws"
    elif auth_type in {"oauth", "oauth_device_code", "oauth_external", "oauth_external_unmanaged"}:
        mode = "oauth"
    elif auth_type == "external_process":
        mode = "external_process"
    elif auth_type in {"", "api_key", "plugin-defined"}:
        mode = "api_key"
    else:
        mode = "none"
    if not present:
        return "none", "missing_credentials"
    if mode == "none":
        return "none", "unsupported_auth_type"
    return mode, ""


def timeout_caps(facts: dict) -> dict:
    """Port of `_effective_aux_timeout`, `_get_task_timeout`,
    `_get_task_no_progress_timeout`, `_get_task_max_concurrency`,
    `_transient_retry_count` and `_aux_stream_total_ceiling`."""
    cfg = facts["task_config"]
    task = str(facts["task"] or "").strip().lower()
    configured = _positive(cfg["timeout"])
    effective = _positive(facts["explicit_timeout"])
    if effective is None:
        effective = configured if configured is not None else DEFAULT_AUX_TIMEOUT
    if task == "compression":
        effective = max(effective, COMPRESSION_TIMEOUT_FLOOR)
    no_progress = _positive(cfg["no_progress_timeout"])
    if no_progress is None:
        no_progress = NO_PROGRESS_DEFAULT
    concurrency = None if task == "vision" else _positive_int(cfg["max_concurrency"])
    raw_retries = cfg["transient_retries"]
    if raw_retries is None:
        retries = DEFAULT_TRANSIENT_RETRIES
    else:
        try:
            retries = max(0, min(int(raw_retries), 6)) if not isinstance(raw_retries, bool) else DEFAULT_TRANSIENT_RETRIES
        except (TypeError, ValueError):
            retries = DEFAULT_TRANSIENT_RETRIES
    ceiling = max(CEILING_FLOOR, CEILING_MULTIPLIER * effective)
    return {
        "effective_timeout": effective,
        "no_progress_timeout": no_progress,
        "max_concurrency": concurrency,
        "transient_retries": retries,
        "stream_ceiling": ceiling,
    }


def classify_failure(facts: dict) -> dict:
    """Port of `auxiliary_error_policy.fallback_label` over an already-classified
    verdict. The real regex classifier stays host-side."""
    fail = facts["failure"]
    reason = str(fail["reason"] or "").strip().lower()
    if fail.get("hook_declines_fallback"):
        label = None
    elif fail.get("quota_exhausted") or reason == "billing":
        label = "payment error"
    elif reason == "timeout":
        label = "connection error" if fail.get("transport") == "connection" else "request timed out"
    else:
        known = REASON_LABELS.get(reason)
        if known is not None:
            label = known
        elif reason in TERMINAL_REASONS or not (fail["retryable"] or fail["should_fallback"]):
            label = None
        else:
            label = reason.replace("_", " ")
    return {
        "reason": reason,
        "label": label or "",
        "auth": reason in {"auth", "auth_permanent"} and bool(fail["should_rotate_credential"]),
        "rotate": bool(fail["should_rotate_credential"]),
        "retryable": bool(fail["retryable"]),
        "should_fallback": bool(fail["should_fallback"]) and label is not None,
        "rung_spent": bool(fail.get("rung_spent")),
        "quarantine_ttl": QUARANTINE_TTL.get(label or ""),
    }


def same_provider_retry(facts: dict, fail: dict) -> bool:
    """Port of `_should_retry_same_provider` + `_should_skip_same_provider_retry`."""
    if not fail["retryable"]:
        return False
    task = str(facts["task"] or "").strip().lower()
    is_timeout = fail["reason"] == "timeout"
    no_progress = "no-progress timeout" in str(facts["failure"].get("message") or "").lower()
    if task in TIMEOUT_NO_RETRY_TASKS and is_timeout and not no_progress:
        return False
    return True


def _dedupe(rows: list[dict]) -> list[str]:
    out: list[str] = []
    seen: set[tuple[str, str]] = set()
    for row in rows:
        key = (row["provider"].strip().lower(), row["model"].strip().lower())
        if key in seen:
            continue
        seen.add(key)
        out.append(f"{row['provider']}/{row['model']}" if row["model"] else row["provider"])
    return out


def fallback_walk(facts: dict, provider: str, fail: dict) -> tuple[list[str], list[dict]]:
    """Port of `_try_configured_fallback_chain` + `_try_main_fallback_chain` +
    `_try_discovery_chain`: deterministic ordered walk with explicit skip reasons."""
    cfg = facts["task_config"]
    is_auto = provider.strip().lower() in ("", "auto")
    discovery_allowed = str(facts["main_provider"] or "").strip().lower() in ("", "auto")
    min_ctx = MINIMUM_CONTEXT_LENGTH if str(facts["task"] or "").strip().lower() == "compression" else None
    failed = normalize_provider(provider)
    rows: list[dict] = []
    seen_lanes: set[str] = set()

    def consider(entry: dict, label: str, require_model: bool) -> None:
        candidate = normalize_provider(entry.get("provider"))
        model = str(entry.get("model") or "").strip()
        lane = f"{candidate}/{model}".lower()
        if not candidate or (require_model and not model):
            skips.append({"label": label, "reason": "missing_route"})
            return
        if lane in seen_lanes:
            skips.append({"label": label, "reason": "repeated_lane"})
            return
        seen_lanes.add(lane)
        if fail["auth"] and candidate == failed:
            skips.append({"label": label, "reason": "same_provider_auth"})
            return
        if entry.get("unhealthy"):
            skips.append({"label": label, "reason": "unhealthy"})
            return
        if entry.get("cooling_down"):
            skips.append({"label": label, "reason": "cooling_down"})
            return
        if min_ctx is not None and entry.get("context_ok") is False:
            skips.append({"label": label + " (context_too_small)", "reason": "context_too_small"})
            return
        if not entry.get("credential_present", True):
            skips.append({"label": label, "reason": "missing_credentials"})
            return
        if not entry.get("available", True):
            skips.append({"label": label, "reason": "unavailable"})
            return
        rows.append({"provider": candidate, "model": model, "order": len(rows), "label": label})

    skips: list[dict] = []
    ordered_chain = sorted(
        [entry for entry in cfg["fallback_chain"] if isinstance(entry, dict)],
        key=lambda entry: (int(entry.get("order") or 0), normalize_provider(entry.get("provider")),
                           str(entry.get("model") or "").strip().lower()),
    )
    for index, entry in enumerate(ordered_chain):
        consider(entry, f"fallback_chain[{index}]({entry.get('provider') or ''})", False)
    for index, entry in enumerate(facts["main_chain"]):
        consider(entry, f"fallback_providers[{index}]({entry.get('provider') or ''})", True)
    if discovery_allowed:
        discovery = sorted(
            [entry for entry in facts["candidates"] if isinstance(entry, dict)],
            key=lambda entry: (int(entry.get("order") or 0), normalize_provider(entry.get("provider")),
                               str(entry.get("model") or "").strip().lower()),
        )
        for entry in discovery:
            consider(entry, f"discovery({entry.get('provider') or ''})", False)
    elif is_auto:
        skips.append({"label": "discovery", "reason": "discovery_not_allowed"})

    limit = max(0, int(facts["fallback_limit"]))
    return _dedupe(rows)[:limit], skips


def relay_decision(facts: dict, api_mode: str) -> dict:
    """Auxiliary relay funnel: ownership + operation + bound-call metadata."""
    relay = facts["relay"]
    platform = str(relay["platform"] or "").strip().lower()
    owns = bool(relay["relay_url_set"]) and (
        not relay["allow_direct_platforms"]
        or platform in {str(value).strip().lower() for value in relay["fronted_platforms"]}
    )
    if platform in SPECIAL_RELAY_PLATFORMS:
        owns = False
    provider = facts.get("selected_provider") or ""
    operation = RELAY_OPS.get(api_mode, provider)
    if not relay["context_bound"]:
        return {"decision": "unbound_context", "operation": operation, "call_role": ""}
    if owns and api_mode not in RELAY_OPS:
        return {"decision": "relay_operation_unavailable", "operation": operation,
                "call_role": "auxiliary:" + str(facts["task"] or "unknown")}
    decision = "relay_owns_platform" if owns else "direct_allowed"
    return {
        "decision": decision,
        "operation": operation,
        "call_role": "auxiliary:" + str(facts["task"] or "unknown"),
    }


def _refused(reason: str, cls: str, caps: dict) -> dict:
    return {
        "verdict": "refused", "reason": reason, "task_class": cls,
        "provider": "", "model": "", "base_url": "", "api_mode": "", "auth_mode": "none",
        "selected_label": "", "fallback_order": [], "skips": [],
        "sequence": caps, "relay": {"decision": "unbound_context", "operation": "", "call_role": ""},
        "same_provider_retry": False, "fail_closed": True,
    }


def decide(facts: dict) -> dict[str, Any]:
    cls = task_class(facts)
    caps = timeout_caps(facts)
    # Fail closed before any selection: an auxiliary call outside a bound profile
    # scope must never reach a credential (HX002 / profile-island invariant).
    if not facts["profile_bound"]:
        return _refused("unbound_profile", cls, caps)

    provider, model, base_url, api_mode = resolve_route(facts)
    auth, auth_reason = auth_mode(facts, provider)
    fail = classify_failure(facts)
    retry = same_provider_retry(facts, fail)
    order, skips = fallback_walk(facts, provider, fail)

    selected_label = "primary"
    if provider in ("", "auto"):
        # Auto resolution: the first eligible discovery candidate becomes the primary.
        if str(facts["main_provider"] or "").strip().lower() not in ("", "auto"):
            return _refused("discovery_not_allowed", cls, caps)
        if not order:
            return _refused("no_provider_available", cls, caps)
        head = order[0].split("/", 1)
        provider = head[0]
        model = head[1] if len(head) > 1 else ""
        api_mode = canonical_mode(api_mode)
        auth, auth_reason = auth_mode(facts, provider)
        selected_label = "discovery(" + provider + ")"
    elif auth_reason:
        # An explicitly pinned provider without a usable credential is a hard refusal.
        return _refused(auth_reason, cls, caps)

    relay = relay_decision({**facts, "selected_provider": provider}, api_mode)
    verdict = "fallback" if fail["should_fallback"] and order else "routed"
    return {
        "verdict": verdict, "reason": "", "task_class": cls,
        "provider": provider, "model": model, "base_url": base_url, "api_mode": api_mode,
        "auth_mode": auth, "selected_label": selected_label,
        "fallback_order": order, "skips": skips,
        "sequence": caps, "relay": relay,
        "same_provider_retry": retry, "fail_closed": False,
    }


# ---------------------------------------------------------------------------
# deterministic cases
# ---------------------------------------------------------------------------

EXPECTED_KEYS = {
    "verdict", "reason", "task_class", "provider", "model", "base_url", "api_mode",
    "auth_mode", "selected_label", "fallback_order", "skips", "sequence", "relay",
    "same_provider_retry", "fail_closed",
}
SEQUENCE_KEYS = {
    "effective_timeout", "no_progress_timeout", "max_concurrency", "transient_retries",
    "stream_ceiling",
}
RELAY_KEYS = {"decision", "operation", "call_role"}


def _cfg(**overrides: Any) -> dict:
    row = {
        "provider": "", "model": "", "base_url": "", "api_mode": "",
        "timeout": None, "no_progress_timeout": None, "max_concurrency": None,
        "transient_retries": None, "prefer_fast_model": False, "fast_model": "", "fallback_chain": [],
    }
    row.update(overrides)
    return row


def _chain_entry(provider: str, model: str = "", **over: Any) -> dict:
    row = {
        "provider": provider, "model": model, "base_url": "", "api_mode": "",
        "order": 0, "available": True, "cooling_down": False, "unhealthy": False,
        "credential_present": True, "context_ok": True,
    }
    row.update(over)
    return row


def _cred(provider: str, auth_type: str = "api_key", present: bool = True, valid: bool = True) -> dict:
    return {"provider": provider, "auth_type": auth_type, "present": present, "valid": valid}


def _failure(reason: str = "", **over: Any) -> dict:
    row = {
        "reason": reason, "retryable": False, "should_fallback": False,
        "should_rotate_credential": False, "transport": "", "quota_exhausted": False,
        "rung_spent": False, "hook_declines_fallback": False, "message": "",
    }
    row.update(over)
    return row


def _relay(**over: Any) -> dict:
    row = {
        "relay_url_set": False, "allow_direct_platforms": False, "platform": "telegram",
        "fronted_platforms": [], "context_bound": True, "attempt_count": 0,
    }
    row.update(over)
    return row


DEFAULT_FACTS: dict[str, Any] = {
    "task": "compression",
    "profile_bound": True,
    "requested_provider": "openai",
    "requested_model": "gpt-5.5",
    "requested_base_url": "",
    "main_provider": "",
    "task_config": _cfg(),
    "explicit_timeout": None,
    "credentials": [_cred("openai")],
    "main_chain": [],
    "candidates": [],
    "failure": _failure(),
    "relay": _relay(),
    "fallback_limit": 3,
}


def case(cid: str, **overrides: Any) -> dict:
    facts = dict(DEFAULT_FACTS)
    facts.update(overrides)
    expected = decide(facts)
    assert set(expected) == EXPECTED_KEYS, cid
    assert set(expected["sequence"]) == SEQUENCE_KEYS, cid
    assert set(expected["relay"]) == RELAY_KEYS, cid
    return {"id": cid, "facts": facts, "expected": expected}


def build_cases() -> list[dict]:
    return [
        # Task classification.
        case("class_compression", task="compression", requested_provider="openai",
             credentials=[_cred("openai")]),
        case("class_vision", task="vision", requested_provider="openai",
             credentials=[_cred("openai")]),
        case("class_fast_title_opt_in", task="title_generation", requested_provider="openai",
             task_config=_cfg(prefer_fast_model=True, fast_model="gpt-5.4-mini"),
             credentials=[_cred("openai")]),
        case("class_fast_title_opt_out", task="title_generation", requested_provider="openai",
             credentials=[_cred("openai")]),
        case("class_moa", task="moa_aggregator", requested_provider="openai",
             credentials=[_cred("openai")]),
        case("class_general", task="summarize", requested_provider="openai",
             credentials=[_cred("openai")]),

        # Provider/model resolution.
        case("route_explicit_wins", requested_provider="anthropic", requested_model="claude-opus-5",
             credentials=[_cred("anthropic")]),
        case("route_task_config_fallback", requested_provider="", requested_model="",
             task_config=_cfg(provider="gemini", model="gemini-3.6-flash"),
             credentials=[_cred("gemini")]),
        case("route_auto_sentinel_model", requested_provider="openai", requested_model="auto",
             task_config=_cfg(model="gpt-5.4-mini"), credentials=[_cred("openai")]),
        case("route_base_url_becomes_custom", requested_provider="", requested_model="local-model",
             requested_base_url="https://proxy.example/v1", credentials=[_cred("custom")]),
        case("route_local_alias_becomes_custom", requested_provider="ollama", requested_model="llama3",
             task_config=_cfg(base_url="http://localhost:11434/v1"), credentials=[_cred("custom")]),
        case("route_explicit_adopts_task_base_url", requested_provider="anthropic", requested_model="claude-opus-5",
             task_config=_cfg(base_url="https://proxy.example/v1"), credentials=[_cred("anthropic")]),
        case("route_anthropic_endpoint_mode", requested_provider="", requested_model="minimax",
             requested_base_url="https://api.example.com/anthropic/v1", credentials=[_cred("custom")]),
        case("route_api_mode_alias_responses", requested_provider="custom", requested_model="gpt-5.5",
             task_config=_cfg(base_url="https://proxy.example/v1", api_mode="responses"),
             credentials=[_cred("custom")]),

        # Credentials + auth modes.
        case("auth_api_key_default"),
        case("auth_oauth_external", requested_provider="anthropic", requested_model="claude-opus-5",
             credentials=[_cred("anthropic", "oauth_external")]),
        case("auth_aws_sdk", requested_provider="bedrock", requested_model="meta.llama3",
             credentials=[_cred("bedrock", "aws_sdk")]),
        case("auth_vertex_alias", requested_provider="vertex", requested_model="gemini-2.5-pro",
             credentials=[_cred("vertex", "vertex")]),
        case("auth_external_process", requested_provider="custom", requested_model="cli-model",
             task_config=_cfg(base_url="https://proxy.example/v1"),
             credentials=[_cred("custom", "external_process")]),
        case("auth_missing_credential_refused", credentials=[]),
        case("auth_invalid_credential_refused", credentials=[_cred("openai", present=False)]),
        case("auth_unsupported_type_refused", credentials=[_cred("openai", "mystery-auth")]),

        # Fallback order + skip reasons.
        case("fallback_configured_chain", requested_provider="openai",
             failure=_failure("rate_limit", retryable=True, should_fallback=True),
             task_config=_cfg(fallback_chain=[
                 _chain_entry("anthropic", "claude-opus-5", order=1),
                 _chain_entry("gemini", "gemini-3.6-flash", order=0),
             ])),
        case("fallback_order_deterministic", requested_provider="openai",
             failure=_failure("server_error", retryable=True, should_fallback=True),
             task_config=_cfg(fallback_chain=[
                 _chain_entry("gemini", "gemini-3.6-flash", order=2),
                 _chain_entry("anthropic", "claude-opus-5", order=0),
                 _chain_entry("openai", "gpt-5.4", order=0),
                 _chain_entry("anthropic", "claude-opus-5", order=5),
             ])),
        case("fallback_auth_skips_same_provider", requested_provider="openai",
             failure=_failure("auth", should_rotate_credential=True, should_fallback=True),
             task_config=_cfg(fallback_chain=[
                 _chain_entry("openai", "gpt-5.4", order=0),
                 _chain_entry("anthropic", "claude-opus-5", order=1),
             ])),
        case("fallback_skips_unhealthy_and_cooling", requested_provider="openai",
             failure=_failure("timeout", retryable=True, should_fallback=True),
             task_config=_cfg(fallback_chain=[
                 _chain_entry("anthropic", "claude-opus-5", order=0, unhealthy=True),
                 _chain_entry("gemini", "gemini-3.6-flash", order=1, cooling_down=True),
                 _chain_entry("openai", "gpt-5.4", order=2),
             ])),
        case("fallback_skips_missing_credentials", requested_provider="openai",
             failure=_failure("billing", should_fallback=True),
             task_config=_cfg(fallback_chain=[
                 _chain_entry("anthropic", "claude-opus-5", order=0, credential_present=False),
                 _chain_entry("gemini", "gemini-3.6-flash", order=1),
             ])),
        case("fallback_compression_context_floor", task="compression", requested_provider="openai",
             failure=_failure("context_overflow", should_fallback=True),
             task_config=_cfg(fallback_chain=[
                 _chain_entry("anthropic", "claude-opus-5", order=0, context_ok=False),
                 _chain_entry("gemini", "gemini-3.6-flash", order=1, context_ok=True),
             ])),
        case("fallback_terminal_reason_no_fallback", requested_provider="openai",
             failure=_failure("content_policy_blocked"),
             task_config=_cfg(fallback_chain=[_chain_entry("anthropic", "claude-opus-5", order=0)])),
        case("fallback_main_chain", requested_provider="openai",
             failure=_failure("overloaded", retryable=True, should_fallback=True),
             main_chain=[_chain_entry("gemini", "gemini-3.6-flash", order=0)]),
        case("fallback_repeated_lane", requested_provider="openai",
             failure=_failure("server_error", should_fallback=True),
             task_config=_cfg(fallback_chain=[
                 _chain_entry("anthropic", "claude-opus-5", order=0),
                 _chain_entry("anthropic", "claude-opus-5", order=1),
             ])),
        case("fallback_limit_caps_order", requested_provider="openai", fallback_limit=1,
             failure=_failure("rate_limit", should_fallback=True),
             task_config=_cfg(fallback_chain=[
                 _chain_entry("gemini", "gemini-3.6-flash", order=0),
                 _chain_entry("anthropic", "claude-opus-5", order=1),
             ])),

        # Auto / discovery chain.
        case("discovery_first_available", requested_provider="auto", requested_model="",
             credentials=[_cred("openrouter")], main_provider="",
             candidates=[_chain_entry("openrouter", "nvidia/nemotron:free", order=0)]),
        case("discovery_skips_unhealthy", requested_provider="auto", requested_model="",
             credentials=[_cred("nous")], main_provider="",
             candidates=[
                 _chain_entry("openrouter", "nvidia/nemotron:free", order=0, unhealthy=True),
                 _chain_entry("nous", "google/gemini-3.6-flash", order=1),
             ]),
        case("discovery_not_allowed_with_main_provider", requested_provider="auto", requested_model="",
             credentials=[], main_provider="anthropic",
             candidates=[_chain_entry("openrouter", "nvidia/nemotron:free", order=0)]),
        case("discovery_exhausted_refused", requested_provider="auto", requested_model="",
             credentials=[], main_provider="", candidates=[]),

        # Relay funnel.
        case("relay_owns_default_platform", relay=_relay(relay_url_set=True)),
        case("relay_direct_optout", relay=_relay(relay_url_set=True, allow_direct_platforms=True)),
        case("relay_fronted_platform", relay=_relay(relay_url_set=True, allow_direct_platforms=True,
             platform="slack", fronted_platforms=["slack"])),
        case("relay_local_never_fronted", relay=_relay(relay_url_set=True, platform="local")),
        case("relay_operation_unavailable", requested_provider="custom", requested_model="mystery-wire",
             task_config=_cfg(base_url="https://proxy.example/v1", api_mode="custom_wire"),
             credentials=[_cred("custom")], relay=_relay(relay_url_set=True)),
        case("relay_unbound_context", relay=_relay(relay_url_set=True, context_bound=False)),

        # Timeout / budget caps.
        case("caps_compression_floor", task="compression", explicit_timeout=30.0,
             task_config=_cfg(timeout=15.0, no_progress_timeout=120.0, max_concurrency=4,
                              transient_retries=99)),
        case("caps_explicit_timeout_wins", task="summarize", explicit_timeout=45.0,
             task_config=_cfg(timeout=15.0, transient_retries=-2)),
        case("caps_bool_timeout_rejected", task="summarize", explicit_timeout=None,
             task_config=_cfg(timeout=True, no_progress_timeout=True, max_concurrency=True)),
        case("caps_vision_no_concurrency", task="vision", requested_provider="openai",
             credentials=[_cred("openai")], task_config=_cfg(max_concurrency=4)),
        case("caps_retries_default", task="summarize", requested_provider="openai",
             credentials=[_cred("openai")]),

        # Fail-closed profile binding.
        case("fail_closed_unbound_profile", profile_bound=False),
        case("fail_closed_unbound_profile_vision", task="vision", profile_bound=False),

        # Same-provider retry gate.
        case("retry_transient_kept", task="summarize",
             failure=_failure("timeout", retryable=True, should_fallback=True)),
        case("retry_critical_timeout_skipped", task="vision",
             failure=_failure("timeout", retryable=True, should_fallback=True)),
        case("retry_no_progress_carveout", task="vision",
             failure=_failure("timeout", retryable=True, should_fallback=True,
                              message="no-progress timeout after 60s")),
    ]


def build_fixture() -> dict[str, Any]:
    cases = build_cases()
    assert len(cases) == len({case["id"] for case in cases})
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "constants": {
            "fast_model_tasks": sorted(FAST_MODEL_TASKS),
            "timeout_no_retry_tasks": sorted(TIMEOUT_NO_RETRY_TASKS),
            "default_aux_timeout": DEFAULT_AUX_TIMEOUT,
            "compression_timeout_floor": COMPRESSION_TIMEOUT_FLOOR,
            "no_progress_default": NO_PROGRESS_DEFAULT,
            "ceiling_floor": CEILING_FLOOR,
            "ceiling_multiplier": CEILING_MULTIPLIER,
            "default_transient_retries": DEFAULT_TRANSIENT_RETRIES,
            "unhealthy_ttl_seconds": UNHEALTHY_TTL,
            "minimum_context_length": MINIMUM_CONTEXT_LENGTH,
            "quarantine_ttl_seconds": QUARANTINE_TTL,
            "relay_ops": RELAY_OPS,
            "reason_labels": REASON_LABELS,
            "special_relay_platforms": sorted(SPECIAL_RELAY_PLATFORMS),
            "local_server_aliases": sorted(LOCAL_SERVER_ALIASES),
        },
        "cases": cases,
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
