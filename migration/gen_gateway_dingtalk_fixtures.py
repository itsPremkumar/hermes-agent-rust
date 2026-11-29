"""Record the DINGTALK adapter decision contract from pinned Python (read with :mod:`ast`).

Source of truth (parsed, never imported — these modules pull config, filesystem, the
``dingtalk-stream`` SDK, lark-free but network-bearing clients and profile scopes at import time):

  * `plugins/platforms/dingtalk/adapter.py` — stream callback ingress, message dedupe, user/chat
    gates, structured ``is_in_at_list`` mention routing, session-webhook vs AI-Card delivery,
    markdown normalization/truncation, scoped credential reads and standalone webhook sends.
  * `plugins/platforms/dingtalk/inbound.py` — pure text/media extraction; ``@`` handles are routing
    signals and are never regex-stripped (e-mails and SSH URLs must survive verbatim).
  * `plugins/platforms/dingtalk/gateway_env.py` + `plugin.yaml` — env bridge and authz keys.
  * `gateway/platforms/webhook.py` + `gateway/platforms/_shared.py` — signature families, body-only
    V1 rejection, timestamped V2 commit and the 300-second replay window (facts only, no HMAC).
  * `gateway/platforms/helpers.py` — `MessageDeduplicator` TTL/cap semantics.
  * `gateway/platforms/base.py` — the explicit AI-Card `REQUIRES_EDIT_FINALIZE` contract.
  * `gateway/AGENTS.md`, `plugins/AGENTS.md` — one identity per event, scoped secrets, intake-vs-
    delivery bot, no-wrong-bot-delivery and fail-closed multiplex reads.

The native decision core is `rust/hermes_backend/src/gateway_dingtalk.rs`; its byte replay is
`rust/hermes_backend/tests/gateway_dingtalk_parity.rs`; the freshness guard is
`migration/test_gateway_dingtalk_parity.py`. `rust/hermes_contracts/src/gateway_adapters.rs` is a
read-only field-name mirror and is deliberately NOT duplicated here.

Everything in the fixture is an injected fact. No secret, token, webhook URL, env, clock, network,
filesystem walk or live adapter is touched. Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_dingtalk_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_ADAPTER = _REPO / "plugins" / "platforms" / "dingtalk" / "adapter.py"
_INBOUND = _REPO / "plugins" / "platforms" / "dingtalk" / "inbound.py"
_GATEWAY_ENV = _REPO / "plugins" / "platforms" / "dingtalk" / "gateway_env.py"
_PLUGIN_YAML = _REPO / "plugins" / "platforms" / "dingtalk" / "plugin.yaml"
_WEBHOOK = _REPO / "gateway" / "platforms" / "webhook.py"
_SHARED = _REPO / "gateway" / "platforms" / "_shared.py"
_HELPERS = _REPO / "gateway" / "platforms" / "helpers.py"
_BASE = _REPO / "gateway" / "platforms" / "base.py"
_GATEWAY_DOC = _REPO / "gateway" / "AGENTS.md"
_PLUGINS_DOC = _REPO / "plugins" / "AGENTS.md"
_CONTRACTS = _REPO / "rust" / "hermes_contracts" / "src" / "gateway_adapters.rs"
_OUT = _REPO / "migration" / "fixtures" / "gateway_dingtalk.json"

SCHEMA = "hermes-gateway-dingtalk-v1"


# --------------------------------------------------------------------------- #
# ast helpers — read the real Python, assert every pinned marker
# --------------------------------------------------------------------------- #


def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _source(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def _const(node: ast.AST) -> Any:
    """`ast.literal_eval` plus `frozenset({...})` / simple arithmetic wrappers."""
    if isinstance(node, ast.BinOp):
        left, right = _const(node.left), _const(node.right)
        if isinstance(node.op, ast.Mult):
            return left * right
        if isinstance(node.op, ast.Add):
            return left + right
        if isinstance(node.op, ast.Sub):
            return left - right
        if isinstance(node.op, ast.FloorDiv):
            return left // right
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub):
        return -_const(node.operand)
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name):
        if node.func.id in {"frozenset", "set"} and len(node.args) == 1:
            return _const(node.args[0])
    if isinstance(node, ast.Set):
        return {_const(element) for element in node.elts}
    if isinstance(node, ast.Tuple):
        return tuple(_const(element) for element in node.elts)
    if isinstance(node, ast.List):
        return [_const(element) for element in node.elts]
    if isinstance(node, ast.Dict):
        return {
            _const(key): _const(value)
            for key, value in zip(node.keys, node.values)
        }
    return ast.literal_eval(node)


def _assign_literal(tree: ast.Module, name: str) -> Any:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == name:
                    return _const(node.value)
        if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            if node.target.id == name and node.value is not None:
                return _const(node.value)
    raise AssertionError(f"missing literal assignment {name}")


def _compiled_pattern(tree: ast.Module, name: str) -> str:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign) and any(
            isinstance(target, ast.Name) and target.id == name for target in node.targets
        ):
            value = node.value
            if (
                isinstance(value, ast.Call)
                and isinstance(value.func, ast.Attribute)
                and value.func.attr == "compile"
                and value.args
                and isinstance(value.args[0], ast.Constant)
            ):
                return str(value.args[0].value)
    raise AssertionError(f"missing compiled pattern {name}")


def _functions(tree: ast.Module) -> set[str]:
    return {
        node.name
        for node in ast.walk(tree)
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _dict_keys(tree: ast.Module, name: str) -> set[str]:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign) and any(
            isinstance(target, ast.Name) and target.id == name for target in node.targets
        ) and isinstance(node.value, ast.Dict):
            return {
                key.value
                for key in node.value.keys
                if isinstance(key, ast.Constant) and isinstance(key.value, str)
            }
    raise AssertionError(f"missing dict assignment {name}")


def _contains(tree: ast.Module, value: str) -> bool:
    return any(
        isinstance(node, ast.Constant) and node.value == value for node in ast.walk(tree)
    )


def _verify_python_contract() -> dict[str, Any]:
    adapter = _module(_ADAPTER)
    inbound = _module(_INBOUND)
    gateway_env = _module(_GATEWAY_ENV)
    webhook = _module(_WEBHOOK)
    shared = _module(_SHARED)
    helpers = _module(_HELPERS)
    base = _module(_BASE)

    # --- adapter constants / helpers ----------------------------------------
    for name in (
        "_csv_set", "_credentials", "_is_connected", "_dingtalk_require_mention",
        "_dingtalk_allowed_chats", "_compile_mention_patterns", "_is_user_allowed",
        "_message_matches_mention_patterns", "_should_process_message", "_on_message",
        "send", "send_image", "send_image_file", "send_document", "_get_valid_webhook",
        "_create_and_stream_card", "_stream_card_content", "_normalize_markdown",
        "_resolve_media_codes", "_fetch_download_url", "_send_emotion", "_fire_done_reaction",
        "_close_streaming_siblings", "edit_message", "_standalone_send", "interactive_setup",
    ):
        assert name in _functions(adapter), f"missing adapter helper {name}"

    assert _assign_literal(adapter, "MAX_MESSAGE_LENGTH") == 20_000
    assert _assign_literal(adapter, "_SESSION_WEBHOOKS_MAX") == 500
    assert _assign_literal(adapter, "_EMOTION_ID") == "2659900"
    assert _assign_literal(adapter, "_EMOTION_BG") == "im_bg_1"
    assert _assign_literal(adapter, "RECONNECT_BACKOFF") == [2, 5, 10, 30, 60]
    assert _assign_literal(adapter, "_TRUTHY") == {"true", "1", "yes", "on"}
    assert _assign_literal(adapter, "_YAML_BRIDGE") == (
        ("require_mention", "DINGTALK_REQUIRE_MENTION", "lower"),
        ("mention_patterns", "DINGTALK_MENTION_PATTERNS", "json"),
        ("free_response_chats", "DINGTALK_FREE_RESPONSE_CHATS", "csv"),
        ("allowed_chats", "DINGTALK_ALLOWED_CHATS", "csv"),
        ("allowed_users", "DINGTALK_ALLOWED_USERS", "csv"),
    )
    webhook_re = _compiled_pattern(adapter, "_DINGTALK_WEBHOOK_RE")
    assert webhook_re == r"^https://(?:api|oapi)\.dingtalk\.com/", webhook_re
    numbered_re = _compiled_pattern(adapter, "_NUMBERED_RE")
    assert numbered_re == r"^\d+\.\s", numbered_re
    assert "local" in _assign_literal(adapter, "_NO_LOCAL_UPLOAD")
    adapter_source = _source(_ADAPTER)
    for marker in (
        '_get_scoped_secret("DINGTALK_CLIENT_ID", "")',
        '_get_scoped_secret("DINGTALK_CLIENT_SECRET", "")',
        "self._dedup = MessageDeduplicator(max_size=1000)",
        "if not self._is_user_allowed(sender_id, sender_staff_id):",
        "or bool(getattr(message, \"is_in_at_list\", False))",
        "is_final_reply = reply_to is not None",
        'payload = {"msgtype": "markdown", "markdown": {"title": "Hermes",',
        'if prev and _NUMBERED_RE.match(line.strip()) and not _NUMBERED_RE.match(prev):',
        'out.append(line.lstrip() if line.strip().startswith("```") else line)',
        "if session_webhook and chat_id and _DINGTALK_WEBHOOK_RE.match(session_webhook):",
        "self._session_webhooks.pop(next(iter(self._session_webhooks)))",
        "+ 5 * 60 * 1000 >= expired_time_ms",
        '_get_scoped_secret("DINGTALK_WEBHOOK_URL", "")',
        'return {"success": True, "platform": "dingtalk", "chat_id": chat_id}',
    ):
        assert marker in adapter_source, f"adapter marker drifted: {marker}"

    # --- pure inbound parsers ------------------------------------------------
    for name in (
        "extract_text", "extract_media", "collect_download_codes", "_rich_list",
        "_ext_content", "_card_text", "_interactive_card_text", "_rich_item_text",
    ):
        assert name in _functions(inbound), f"missing inbound helper {name}"
    assert _assign_literal(inbound, "DINGTALK_TYPE_MAPPING") == {
        "picture": "image", "voice": "audio"
    }
    ext_map = _assign_literal(inbound, "EXT_MAP")
    assert ext_map["png"] == "image/png" and ext_map["jpg"] == "image/jpeg"
    assert _dict_keys(inbound, "_EMPTY_TEXT_FALLBACKS") == {
        "audio", "file", "card", "interactiveCard"
    }
    assert _dict_keys(inbound, "_RICH_MEDIA") == {"image", "video", "file"}
    inbound_source = _source(_INBOUND)
    assert 'Do NOT strip "@bot"' in inbound_source
    assert "rich_text_content.rich_text_list" in inbound_source
    assert 'MessageType.VOICE if item_type == "voice"' in inbound_source
    assert "if msg_type == MessageType.TEXT:" in inbound_source

    # --- plugin env/authz bridge ---------------------------------------------
    assert _assign_literal(gateway_env, "ENV_ENABLE_CREDENTIALS") == (
        "DINGTALK_CLIENT_ID", "DINGTALK_CLIENT_SECRET"
    )
    assert _assign_literal(gateway_env, "AUTHZ") == {
        "allowed_users_env": "DINGTALK_ALLOWED_USERS",
        "allow_all_env": "DINGTALK_ALLOW_ALL_USERS",
        "allowlist_suppresses_pairing": True,
    }
    plugin_yaml = _source(_PLUGIN_YAML)
    assert "name: dingtalk-platform" in plugin_yaml
    assert "DINGTALK_CLIENT_SECRET" in plugin_yaml

    # --- webhook signature / replay invariants --------------------------------
    assert _assign_literal(shared, "WEBHOOK_REPLAY_WINDOW_SECONDS") == 300
    for name in ("secrets_match", "timestamp_fresh", "get_scoped_secret"):
        assert name in _functions(shared), f"missing shared helper {name}"
    assert _assign_literal(webhook, "_INSECURE_NO_AUTH") == "INSECURE_NO_AUTH"
    schemes = _assign_literal(webhook, "_SIGNATURE_SCHEMES")
    assert schemes == {
        "generic": {"v2", "standard"},
        "github": {"github"},
        "gitlab": {"gitlab", "standard"},
        "linear": {"linear"},
    }
    assert "v1" not in set().union(*schemes.values())
    assert "_validate_signature" in _functions(webhook)
    webhook_source = _source(_WEBHOOK)
    assert "captured V1 MAC relabelled" in webhook_source
    assert "V2 header COMMITS to V2" in webhook_source
    assert "X-Webhook-Timestamp required" in webhook_source
    shared_source = _source(_SHARED)
    assert "hmac.compare_digest" in shared_source
    assert "within *window* of now" in shared_source

    # --- dedupe / base finalize contract -------------------------------------
    cls = next(
        node for node in ast.walk(helpers)
        if isinstance(node, ast.ClassDef) and node.name == "MessageDeduplicator"
    )
    init = next(
        node for node in cls.body
        if isinstance(node, ast.FunctionDef) and node.name == "__init__"
    )
    assert len(init.args.defaults) == 2
    assert _const(init.args.defaults[0]) == 2000
    assert _const(init.args.defaults[1]) == 300
    assert _assign_literal(base, "REQUIRES_EDIT_FINALIZE") is False
    base_source = _source(_BASE)
    assert "DingTalk AI Cards" in base_source
    assert "``finalize`` marks" in base_source

    # --- profile scope / plugin invariants ----------------------------------
    gateway_doc = _source(_GATEWAY_DOC)
    for marker in (
        "One identity per inbound event, canonicalized FIRST",
        "closed to `None` for a source with no live provenance",
        "never the default bot by heuristic",
        "Intake vs delivery adapter",
        "Multiplex profile-scoped env reads MUST fail closed",
        "Never re-implement the reader in an",
    ):
        assert marker in gateway_doc, f"gateway doc marker drifted: {marker}"
    plugins_doc = _source(_PLUGINS_DOC)
    assert "Platform adapters" in plugins_doc
    assert "irc`, `feishu` are canonical" in plugins_doc

    # Read-only field-name mirror: assert it exists and is NOT duplicated here.
    contracts_source = _source(_CONTRACTS)
    assert "DO NOT HAND-EDIT" in contracts_source
    assert "A contract MIRROR" in contracts_source
    assert "pub fn adapter(name: &str)" in contracts_source

    return {
        "webhook_hosts": ("api.dingtalk.com", "oapi.dingtalk.com"),
        "signature_families": ("github", "gitlab", "linear", "standard", "v2"),
        "valid_pin_families": {
            "generic": frozenset(schemes["generic"]),
            "github": frozenset(schemes["github"]),
            "gitlab": frozenset(schemes["gitlab"]),
            "linear": frozenset(schemes["linear"]),
        },
        "replay_window_s": 300,
        "max_message_length": 20_000,
        "dedup_cache_size": 1000,
        "dedup_ttl_ms": 300_000,
        "webhook_cache_max": 500,
        "require_mention": False,
        "allowlist_suppresses_pairing": True,
    }


CONTRACT = _verify_python_contract()
WEBHOOK_HOSTS = CONTRACT["webhook_hosts"]
SIGNATURE_FAMILIES = CONTRACT["signature_families"]
PIN_FAMILIES = CONTRACT["valid_pin_families"]
REPLAY_WINDOW_S = CONTRACT["replay_window_s"]
MAX_MESSAGE_LENGTH = CONTRACT["max_message_length"]
DEFAULT_DEDUP_CACHE_SIZE = CONTRACT["dedup_cache_size"]
DEFAULT_DEDUP_TTL_MS = CONTRACT["dedup_ttl_ms"]
SESSION_WEBHOOKS_MAX = CONTRACT["webhook_cache_max"]
DEFAULT_REQUIRE_MENTION = CONTRACT["require_mention"]
ALLOWLIST_SUPPRESSES_PAIRING = CONTRACT["allowlist_suppresses_pairing"]
DEFAULT_MAX_MEDIA_BYTES = 20 * 1024 * 1024
MARKDOWN_TITLE = "Hermes"
NUMBERED = re.compile(r"^\d+\.\s")

# --- fact / verdict field order (mirrored by the Rust structs) ---------------
FACT_KEYS = ("event", "signature", "message", "authz", "shape", "media", "dedup", "target")
EVENT_KEYS = (
    "kind", "has_message", "has_sender", "sender_id_present", "message_id", "chat_id",
    "is_group", "is_in_at_list", "command_text", "card_callback_id", "card_value_json",
    "callback_handler_registered", "dedup_seen", "loop_ready", "approval_route",
)
SIGNATURE_KEYS = (
    "secret_configured", "insecure_no_auth", "signature_header_present", "signature_family",
    "scheme_pin", "scheme_pin_valid", "timestamp_present", "timestamp_parseable",
    "timestamp_fresh", "signature_matches", "replay_window_s",
)
MESSAGE_KEYS = (
    "plain_text", "msg_type", "rich_text_parts", "text_fallback", "self_name", "is_in_at_list",
    "mention_pattern_matched", "media_urls", "media_types",
)
AUTHZ_KEYS = (
    "chat_id", "chat_known", "profile_bound", "is_secondary", "multiplex_active", "sender_id",
    "sender_staff_id", "sender_ids", "allowed_users", "allow_all_users", "allowed_chats",
    "free_response_chats", "require_mention", "is_in_at_list", "mention_pattern_matched",
    "is_group", "paired_users", "pairing_required", "allowlist_suppresses_pairing", "bot_ids",
    "is_bot", "transport_profile", "route_profile", "served_profiles", "bot_owner_profile",
    "delivery_profile_override", "delivery_adapter_present",
)
SHAPE_KEYS = (
    "content", "card_template_id_present", "card_sdk_available", "current_message_present",
    "is_final_reply", "prefer_markdown", "standalone_delivery", "max_length", "actions",
)
MEDIA_KEYS = (
    "media_type", "download_code_present", "code_resolved", "mime", "file_extension",
    "size_bytes", "max_bytes", "robot_sdk_available", "access_token_available",
    "outbound_local_file",
)
DEDUP_KEYS = (
    "message_id", "seen_at_ms", "now_ms", "ttl_ms", "cache_size", "order", "dedup_hit",
    "card_callback_id", "card_callback_seen", "webhook_cache_order", "webhook_cache_size",
    "chat_id",
)
TARGET_KEYS = (
    "chat_id", "chat_known", "session_webhook_present", "session_webhook_from_metadata",
    "webhook_host_allowed", "webhook_expired", "http_client_ready", "card_ready",
    "standalone_delivery", "standalone_webhook_present", "access_token_available",
    "conversation_id", "robot_code_present", "sender_staff_id", "delivery_profile",
    "transport_profile", "is_final_reply",
)
VERDICT_KEYS = (
    "routing", "signature", "message", "authz", "shape", "media", "dedup", "target",
    "decision", "reason", "no_wrong_bot_delivery", "prompt_cache_stable",
)
ROUTING_KEYS = (
    "kind", "action", "synthetic_text", "message_type", "drop_reason", "synthetic_chat_type",
    "settles_inline",
)
SIGNATURE_VERDICT_KEYS = (
    "verified", "reason", "family", "replay_window_s", "required_scheme", "no_secret_emitted",
)
MESSAGE_VERDICT_KEYS = (
    "text", "command", "is_command", "effective_type", "dropped", "at_preserved",
    "mention_source", "media_count",
)
AUTHZ_VERDICT_KEYS = (
    "admitted", "reason", "chat_type", "delivery_profile", "effective_require_mention", "trigger",
)
SHAPE_VERDICT_KEYS = (
    "msg_type", "reason", "text", "truncated", "finalized", "title", "actions",
)
MEDIA_VERDICT_KEYS = (
    "eligible", "kind", "reason", "upload_type", "download_required", "local_upload_allowed",
)
DEDUP_VERDICT_KEYS = (
    "key", "duplicate", "reason", "evicted", "retained", "card_duplicate",
    "webhook_evicted", "webhook_retained",
)
TARGET_VERDICT_KEYS = (
    "api", "reason", "receive_id", "receive_id_type", "open_space_id", "deliver_model", "refused",
)


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_dingtalk.rs
# --------------------------------------------------------------------------- #


def _contains_lower(values: list[str], needle: str) -> bool:
    lowered = [value.lower() for value in values]
    return needle.lower() in lowered


def _intersects(left: list[str], right: list[str]) -> bool:
    return bool(set(left) & set(right))


def _sorted_unique(values: list[str]) -> list[str]:
    return sorted(set(values))


def _scheme_allows(pin: str, family: str) -> bool:
    return family in PIN_FAMILIES.get(pin, frozenset())


def _routing_decision(f: dict) -> dict:
    verdict = {
        "kind": "refuse", "action": "", "synthetic_text": "", "message_type": "",
        "drop_reason": "", "synthetic_chat_type": "", "settles_inline": False,
    }
    chat_type = "group" if f["is_group"] else "dm"
    kind = f["kind"]
    if kind == "text":
        verdict["kind"] = "message"
        if not f["has_message"] or not f["has_sender"] or not f["sender_id_present"]:
            verdict["drop_reason"] = "malformed"
        elif f["dedup_seen"]:
            verdict["drop_reason"] = "duplicate"
        else:
            verdict["message_type"] = "command" if f["command_text"].startswith("/") else "text"
            verdict["synthetic_chat_type"] = chat_type
    elif kind in ("image", "voice", "file", "rich_text"):
        verdict["kind"] = "message"
        verdict["action"] = kind
        if not f["has_message"] or not f["has_sender"] or not f["sender_id_present"]:
            verdict["drop_reason"] = "malformed"
        elif f["dedup_seen"]:
            verdict["drop_reason"] = "duplicate"
        else:
            verdict["message_type"] = {
                "image": "photo", "voice": "voice", "file": "document", "rich_text": "rich_text",
            }[kind]
            verdict["synthetic_text"] = f["message_id"]
            verdict["synthetic_chat_type"] = chat_type
    elif kind == "card_callback":
        verdict["kind"] = "card_callback"
        verdict["action"] = "callback"
        if not f["callback_handler_registered"]:
            verdict["drop_reason"] = "no_handler"
        elif not f["card_callback_id"]:
            verdict["drop_reason"] = "missing_callback_id"
        elif f["dedup_seen"]:
            verdict["drop_reason"] = "card_duplicate"
        elif not f["loop_ready"]:
            verdict["drop_reason"] = "loop_not_ready"
        elif f["approval_route"]:
            verdict["settles_inline"] = True
            verdict["synthetic_chat_type"] = chat_type
        else:
            tag = f["card_value_json"] or "button"
            verdict["synthetic_text"] = "/card " + tag
            verdict["message_type"] = "command"
            verdict["synthetic_chat_type"] = chat_type
    elif kind == "bot_command":
        if not f["is_in_at_list"] and not f["command_text"].startswith("/"):
            verdict["drop_reason"] = "not_addressed"
        else:
            verdict["kind"] = "command"
            verdict["action"] = "trigger"
            verdict["synthetic_text"] = f["command_text"]
            verdict["message_type"] = "command"
            verdict["synthetic_chat_type"] = chat_type
    elif kind == "system":
        verdict["kind"] = "ignore"
        verdict["drop_reason"] = "ignored_event"
    else:
        verdict["drop_reason"] = "unknown_event"
    return verdict


def _signature_decision(f: dict) -> dict:
    verdict = {
        "verified": False, "reason": "", "family": f["signature_family"],
        "replay_window_s": f["replay_window_s"],
        "required_scheme": f["scheme_pin"] or "any", "no_secret_emitted": True,
    }
    if f["insecure_no_auth"]:
        verdict.update(verified=True, reason="no_auth_route")
        return verdict
    if not f["secret_configured"]:
        verdict["reason"] = "no_secret"
        return verdict
    if not f["signature_header_present"]:
        verdict["reason"] = "missing_signature"
        return verdict
    if f["scheme_pin"] and not f["scheme_pin_valid"]:
        verdict["reason"] = "invalid_pin"
        return verdict
    if f["signature_family"] == "v1":
        verdict["reason"] = "body_only_replayable"
        return verdict
    if f["signature_family"] not in SIGNATURE_FAMILIES:
        verdict["reason"] = "unknown_family"
        return verdict
    if f["scheme_pin"] and not _scheme_allows(f["scheme_pin"], f["signature_family"]):
        verdict["reason"] = "pinned_family_mismatch"
        return verdict
    if f["signature_family"] in ("standard", "v2"):
        if not f["timestamp_present"]:
            verdict["reason"] = "missing_timestamp"
            return verdict
        if not f["timestamp_parseable"]:
            verdict["reason"] = "bad_timestamp"
            return verdict
        if not f["timestamp_fresh"]:
            verdict["reason"] = "stale_timestamp"
            return verdict
    if not f["signature_matches"]:
        verdict["reason"] = "bad_signature"
        return verdict
    verdict.update(verified=True, reason="verified")
    return verdict


def _message_decision(f: dict) -> dict:
    rich = " ".join(part.strip() for part in f["rich_text_parts"] if part.strip())
    if f["plain_text"].strip():
        text = f["plain_text"].strip()
    elif rich.strip():
        text = rich.strip()
    else:
        text = f["text_fallback"].strip()
    trimmed = text.strip()
    is_command = trimmed.startswith("/")
    body = trimmed
    if not is_command and f["self_name"]:
        mention = "@" + f["self_name"]
        if trimmed.startswith(mention):
            rest = trimmed[len(mention):].strip()
            if rest:
                is_command = True
                body = rest
    command = body.lstrip("/").split()[0] if is_command and body.lstrip("/").split() else ""
    inbound = f["msg_type"]
    effective = (
        ("command" if is_command else "text") if inbound in ("", "text") else inbound
    )
    if f["is_in_at_list"]:
        source = "structured"
    elif f["mention_pattern_matched"]:
        source = "wakeword"
    else:
        source = "none"
    return {
        "text": text, "command": command, "is_command": is_command,
        "effective_type": effective,
        "dropped": not trimmed and not f["media_urls"],
        "at_preserved": True, "mention_source": source, "media_count": len(f["media_urls"]),
    }


def _authz_decision(f: dict) -> dict:
    chat_type = "dm" if f["chat_known"] and not f["is_group"] else "group"
    require_mention = f["is_group"] and f["require_mention"]
    served = f["served_profiles"]
    if f["delivery_profile_override"]:
        delivery = f["delivery_profile_override"]
    elif f["transport_profile"]:
        delivery = f["transport_profile"]
    elif f["bot_owner_profile"] in served:
        delivery = f["bot_owner_profile"]
    else:
        delivery = ""
    wrong_bot = bool(delivery) and bool(f["transport_profile"]) and delivery != f["transport_profile"]

    def refuse(reason: str, trigger: str = "none") -> dict:
        return {
            "admitted": False, "reason": reason, "chat_type": chat_type,
            "delivery_profile": delivery, "effective_require_mention": require_mention,
            "trigger": trigger,
        }

    if f["is_secondary"] and f["multiplex_active"] and not f["profile_bound"]:
        return refuse("unbound_secondary")
    if not f["chat_known"]:
        return refuse("unknown_chat")
    if f["route_profile"] and f["route_profile"] not in served:
        return refuse("unserved_profile")
    senders = [item.lower() for item in f["sender_ids"]]
    if not senders:
        return refuse("missing_sender")
    if _intersects(senders, [item.lower() for item in f["bot_ids"]]):
        return refuse("self_echo")
    allowed = [item.lower() for item in f["allowed_users"]]
    allowlist_active = bool(allowed) and "*" not in allowed
    sender_allowed = _intersects(senders, allowed)
    if allowlist_active and not f["allow_all_users"] and not sender_allowed:
        return refuse("user_denied")

    def finish(trigger: str) -> dict:
        if not f["delivery_adapter_present"]:
            return refuse("no_delivery_adapter", trigger)
        if wrong_bot:
            return refuse("wrong_bot", trigger)
        return {
            "admitted": True, "reason": "admitted", "chat_type": chat_type,
            "delivery_profile": delivery, "effective_require_mention": require_mention,
            "trigger": trigger,
        }

    if f["is_group"]:
        if f["allowed_chats"] and (not f["chat_id"] or f["chat_id"] not in f["allowed_chats"]):
            return refuse("group_not_allowlisted")
        free = f["chat_id"] in f["free_response_chats"]
        addressed = f["is_in_at_list"] or f["mention_pattern_matched"]
        if require_mention and not free and not addressed:
            return refuse("group_not_addressed")
        if free:
            trigger = "free_response"
        elif f["is_in_at_list"]:
            trigger = "mention"
        elif f["mention_pattern_matched"]:
            trigger = "wakeword"
        else:
            trigger = "require_mention_off"
        return finish(trigger)
    paired = bool(f["paired_users"]) and _intersects(
        senders, [item.lower() for item in f["paired_users"]]
    )
    allowlist_substitutes = (
        f["allowlist_suppresses_pairing"] and allowlist_active and sender_allowed
    )
    if f["pairing_required"] and not f["allow_all_users"] and not paired and not allowlist_substitutes:
        return refuse("dm_not_paired")
    return finish("dm")


def _numbered_line(line: str) -> bool:
    return bool(NUMBERED.match(line))


def _normalize_markdown(text: str) -> str:
    lines = text.split("\n")
    out: list[str] = []
    for index, line in enumerate(lines):
        stripped = line.strip()
        previous = lines[index - 1].strip() if index > 0 else ""
        if previous and _numbered_line(stripped) and not _numbered_line(previous):
            out.append("")
        out.append(line.lstrip() if stripped.startswith("```") else line)
    return "\n".join(out)


def _shape_decision(f: dict) -> dict:
    cap = max(0, f["max_length"])
    head = f["content"][:cap]
    truncated = len(f["content"]) > cap
    actions = _sorted_unique(f["actions"])
    if f["standalone_delivery"]:
        return {
            "msg_type": "text", "reason": "standalone_text", "text": head,
            "truncated": truncated, "finalized": False, "title": "", "actions": actions,
        }
    if f["card_template_id_present"] and f["card_sdk_available"] and f["current_message_present"]:
        return {
            "msg_type": "action_card", "reason": "card_ready", "text": head,
            "truncated": truncated, "finalized": f["is_final_reply"], "title": "",
            "actions": actions,
        }
    return {
        "msg_type": "markdown",
        "reason": "markdown_preferred" if f["prefer_markdown"] else "session_webhook",
        "text": _normalize_markdown(head), "truncated": truncated, "finalized": False,
        "title": MARKDOWN_TITLE, "actions": actions,
    }


def _media_decision(f: dict) -> dict:
    def result(eligible: bool, kind: str, reason: str, upload: str, download: bool) -> dict:
        return {
            "eligible": eligible, "kind": kind, "reason": reason, "upload_type": upload,
            "download_required": download, "local_upload_allowed": False,
        }

    if f["outbound_local_file"]:
        return result(False, "none", "local_upload_unsupported", "none", False)
    if not f["download_code_present"]:
        return result(False, "none", "no_media", "none", False)
    if not f["robot_sdk_available"] or not f["access_token_available"]:
        return result(False, "none", "no_resolver", "none", False)
    if f["size_bytes"] > f["max_bytes"]:
        return result(False, "none", "too_large", "none", False)
    download = not f["code_resolved"]
    kind = f["media_type"]
    if kind in ("image", "photo") and (
        f["mime"].startswith("image/") or f["file_extension"] == ".png"
    ):
        return result(True, "photo", "image", "inline_markdown_image", download)
    if kind in ("image", "photo"):
        return result(True, "photo", "image", "inline_markdown_image", download)
    if kind == "voice":
        return result(True, "voice", "native_voice_stt", "stt_text", download)
    if kind == "audio":
        return result(True, "audio", "audio_attachment", "stt_text", download)
    if kind == "video":
        return result(True, "video", "video_attachment", "attachment", download)
    if kind in ("file", "document"):
        return result(True, "document", "file_attachment", "attachment", download)
    return result(False, "none", "unsupported", "none", False)


def _evict_oldest(order: list[str], key: str, cap: int, evicted: list[str]) -> None:
    if key in order:
        order.remove(key)
    order.append(key)
    cap = max(0, cap)
    while len(order) > cap:
        evicted.append(order.pop(0))


def _dedup_decision(f: dict) -> dict:
    card_duplicate = bool(f["card_callback_id"] and f["card_callback_seen"])
    if not f["message_id"]:
        return {
            "key": "", "duplicate": False, "reason": "missing_id", "evicted": [],
            "retained": sorted(f["order"]), "card_duplicate": card_duplicate,
            "webhook_evicted": [], "webhook_retained": list(f["webhook_cache_order"]),
        }
    seen = f["seen_at_ms"]
    in_ttl = seen is not None and (
        f["ttl_ms"] <= 0 or max(0, f["now_ms"] - seen) < f["ttl_ms"]
    )
    duplicate = bool(f["dedup_hit"]) or in_ttl
    if f["dedup_hit"]:
        reason = "dedup_hit"
    elif in_ttl:
        reason = "seen_in_ttl"
    elif seen is not None:
        reason = "expired"
    else:
        reason = "new"
    order = list(f["order"])
    evicted: list[str] = []
    _evict_oldest(order, f["message_id"], f["cache_size"], evicted)
    webhook_order = list(f["webhook_cache_order"])
    webhook_evicted: list[str] = []
    if f["chat_id"]:
        _evict_oldest(webhook_order, f["chat_id"], f["webhook_cache_size"], webhook_evicted)
    return {
        "key": f["message_id"], "duplicate": duplicate, "reason": reason,
        "evicted": evicted, "retained": order, "card_duplicate": card_duplicate,
        "webhook_evicted": webhook_evicted, "webhook_retained": webhook_order,
    }


def _target_decision(f: dict) -> dict:
    verdict = {
        "api": "none", "reason": "", "receive_id": "", "receive_id_type": "",
        "open_space_id": "", "deliver_model": "", "refused": True,
    }
    wrong_bot = (
        bool(f["delivery_profile"])
        and bool(f["transport_profile"])
        and f["delivery_profile"] != f["transport_profile"]
    )
    if not f["chat_known"]:
        verdict["reason"] = "unknown_chat"
        return verdict
    if wrong_bot:
        verdict["reason"] = "wrong_bot"
        return verdict
    if f["standalone_delivery"]:
        if not f["standalone_webhook_present"]:
            verdict["reason"] = "no_standalone_webhook"
            return verdict
        verdict.update(
            api="standalone_webhook", reason="static_robot_webhook",
            receive_id=f["chat_id"], receive_id_type="chat_id", refused=False,
        )
        return verdict
    if f["card_ready"]:
        if not f["access_token_available"]:
            verdict["reason"] = "no_access_token"
            return verdict
        if f["conversation_id"] and f["robot_code_present"]:
            verdict["open_space_id"] = "dtv1.card//IM_GROUP." + f["conversation_id"]
            verdict["deliver_model"] = "im_group_open_deliver_model"
        elif f["sender_staff_id"]:
            verdict["open_space_id"] = "dtv1.card//IM_ROBOT." + f["sender_staff_id"]
            verdict["deliver_model"] = "im_robot_open_deliver_model"
        else:
            verdict["reason"] = "card_missing_space"
            return verdict
        verdict.update(
            api="ai_card",
            reason="card_finalized" if f["is_final_reply"] else "card_streaming",
            receive_id_type="open_space_id", refused=False,
        )
        return verdict
    if not f["session_webhook_present"]:
        verdict["reason"] = "no_session_webhook"
        return verdict
    if not f["webhook_host_allowed"]:
        verdict["reason"] = "webhook_host_denied"
        return verdict
    if f["webhook_expired"]:
        verdict["reason"] = "webhook_expired"
        return verdict
    if not f["http_client_ready"]:
        verdict["reason"] = "no_http_client"
        return verdict
    verdict.update(
        api="session_webhook",
        reason="metadata_webhook" if f["session_webhook_from_metadata"] else "cached_session_webhook",
        receive_id=f["chat_id"], receive_id_type="chat_id", refused=False,
    )
    return verdict


def mirror(facts: dict) -> dict:
    routing = _routing_decision(facts["event"])
    signature = _signature_decision(facts["signature"])
    message = _message_decision(facts["message"])
    authz = _authz_decision(facts["authz"])
    shape = _shape_decision(facts["shape"])
    media = _media_decision(facts["media"])
    dedup = _dedup_decision(facts["dedup"])
    target = _target_decision(facts["target"])

    if routing["kind"] == "ignore":
        decision = "ignore"
        reason = "ignored_event"
    elif not signature["verified"]:
        decision, reason = "refuse", signature["reason"]
    elif routing["drop_reason"]:
        decision, reason = "refuse", routing["drop_reason"]
    elif not authz["admitted"]:
        decision, reason = "refuse", authz["reason"]
    elif dedup["duplicate"] or dedup["card_duplicate"]:
        decision, reason = "refuse", "duplicate" if dedup["duplicate"] else "card_duplicate"
    elif routing["kind"] == "message" and message["dropped"]:
        decision, reason = "refuse", "empty_message"
    elif target["refused"]:
        decision, reason = "refuse", target["reason"]
    elif routing["kind"] in ("message", "command", "card_callback"):
        decision, reason = "accept", "accepted"
    else:
        decision, reason = "refuse", "unknown_event"

    a, t = facts["authz"], facts["target"]
    no_wrong_bot = not (
        bool(a["delivery_profile_override"])
        and bool(a["transport_profile"])
        and a["delivery_profile_override"] != a["transport_profile"]
    ) and not (
        bool(t["delivery_profile"])
        and bool(t["transport_profile"])
        and t["delivery_profile"] != t["transport_profile"]
    )
    return {
        "routing": routing, "signature": signature, "message": message, "authz": authz,
        "shape": shape, "media": media, "dedup": dedup, "target": target,
        "decision": decision, "reason": reason,
        "no_wrong_bot_delivery": no_wrong_bot, "prompt_cache_stable": True,
    }


# --------------------------------------------------------------------------- #
# Fact builders
# --------------------------------------------------------------------------- #


def event(kind: str = "text", **overrides: Any) -> dict:
    value = {
        "kind": kind, "has_message": True, "has_sender": True, "sender_id_present": True,
        "message_id": "mid1", "chat_id": "cid1", "is_group": False, "is_in_at_list": False,
        "command_text": "", "card_callback_id": "", "card_value_json": "",
        "callback_handler_registered": False, "dedup_seen": False, "loop_ready": True,
        "approval_route": False,
    }
    value.update(overrides)
    return value


def signature(**overrides: Any) -> dict:
    value = {
        "secret_configured": True, "insecure_no_auth": True, "signature_header_present": False,
        "signature_family": "none", "scheme_pin": "", "scheme_pin_valid": True,
        "timestamp_present": False, "timestamp_parseable": False, "timestamp_fresh": False,
        "signature_matches": False, "replay_window_s": REPLAY_WINDOW_S,
    }
    value.update(overrides)
    return value


def message(text: str = "hello", **overrides: Any) -> dict:
    value = {
        "plain_text": text, "msg_type": "text", "rich_text_parts": [], "text_fallback": "",
        "self_name": "", "is_in_at_list": False, "mention_pattern_matched": False,
        "media_urls": [], "media_types": [],
    }
    value.update(overrides)
    return value


def authz(**overrides: Any) -> dict:
    value = {
        "chat_id": "cid1", "chat_known": True, "profile_bound": True, "is_secondary": False,
        "multiplex_active": False, "sender_id": "u1", "sender_staff_id": "s1",
        "sender_ids": ["u1"], "allowed_users": [], "allow_all_users": False,
        "allowed_chats": [], "free_response_chats": [], "require_mention": DEFAULT_REQUIRE_MENTION,
        "is_in_at_list": False, "mention_pattern_matched": False, "is_group": False,
        "paired_users": [], "pairing_required": False,
        "allowlist_suppresses_pairing": ALLOWLIST_SUPPRESSES_PAIRING, "bot_ids": [],
        "is_bot": False, "transport_profile": "default", "route_profile": "",
        "served_profiles": ["default"], "bot_owner_profile": "default",
        "delivery_profile_override": "", "delivery_adapter_present": True,
    }
    value.update(overrides)
    return value


def shape(content: str = "plain answer", **overrides: Any) -> dict:
    value = {
        "content": content, "card_template_id_present": False, "card_sdk_available": False,
        "current_message_present": False, "is_final_reply": True, "prefer_markdown": False,
        "standalone_delivery": False, "max_length": MAX_MESSAGE_LENGTH, "actions": [],
    }
    value.update(overrides)
    return value


def media(media_type: str = "text", **overrides: Any) -> dict:
    value = {
        "media_type": media_type, "download_code_present": False, "code_resolved": False,
        "mime": "", "file_extension": "", "size_bytes": 0, "max_bytes": DEFAULT_MAX_MEDIA_BYTES,
        "robot_sdk_available": True, "access_token_available": True, "outbound_local_file": False,
    }
    value.update(overrides)
    return value


def dedup(**overrides: Any) -> dict:
    value = {
        "message_id": "mid1", "seen_at_ms": None, "now_ms": 1_000_000,
        "ttl_ms": DEFAULT_DEDUP_TTL_MS, "cache_size": DEFAULT_DEDUP_CACHE_SIZE,
        "order": [], "dedup_hit": False, "card_callback_id": "", "card_callback_seen": False,
        "webhook_cache_order": [], "webhook_cache_size": SESSION_WEBHOOKS_MAX, "chat_id": "cid1",
    }
    value.update(overrides)
    return value


def target(**overrides: Any) -> dict:
    value = {
        "chat_id": "cid1", "chat_known": True, "session_webhook_present": True,
        "session_webhook_from_metadata": False, "webhook_host_allowed": True,
        "webhook_expired": False, "http_client_ready": True, "card_ready": False,
        "standalone_delivery": False, "standalone_webhook_present": False,
        "access_token_available": True, "conversation_id": "cid1", "robot_code_present": True,
        "sender_staff_id": "s1", "delivery_profile": "default",
        "transport_profile": "default", "is_final_reply": True,
    }
    value.update(overrides)
    return value


CASES: list[dict] = []


def facts(name: str, **groups: dict) -> dict:
    value = {
        "event": groups.get("event", event()),
        "signature": groups.get("signature", signature()),
        "message": groups.get("message", message()),
        "authz": groups.get("authz", authz()),
        "shape": groups.get("shape", shape()),
        "media": groups.get("media", media()),
        "dedup": groups.get("dedup", dedup()),
        "target": groups.get("target", target()),
    }
    assert tuple(value) == FACT_KEYS, name
    return value


def add(name: str, fact: dict) -> None:
    expected = mirror(fact)
    assert tuple(expected) == VERDICT_KEYS, name
    for key, keys in (
        ("routing", ROUTING_KEYS), ("signature", SIGNATURE_VERDICT_KEYS),
        ("message", MESSAGE_VERDICT_KEYS), ("authz", AUTHZ_VERDICT_KEYS),
        ("shape", SHAPE_VERDICT_KEYS), ("media", MEDIA_VERDICT_KEYS),
        ("dedup", DEDUP_VERDICT_KEYS), ("target", TARGET_VERDICT_KEYS),
    ):
        assert tuple(expected[key]) == keys, (name, key)
    for key, keys in (
        ("event", EVENT_KEYS), ("signature", SIGNATURE_KEYS), ("message", MESSAGE_KEYS),
        ("authz", AUTHZ_KEYS), ("shape", SHAPE_KEYS), ("media", MEDIA_KEYS),
        ("dedup", DEDUP_KEYS), ("target", TARGET_KEYS),
    ):
        assert tuple(fact[key]) == keys, (name, key)
    CASES.append({"name": name, "input": fact, "expected": expected})


def cases() -> list[dict]:
    CASES.clear()

    # --- callback event routing ---------------------------------------------
    add("route_text", facts("route_text"))
    add("route_text_malformed", facts("route_text_malformed", event=event(has_sender=False)))
    add("route_text_duplicate", facts("route_text_duplicate", event=event(dedup_seen=True)))
    add("route_image", facts("route_image", event=event("image", message_id="img1")))
    add("route_voice", facts("route_voice", event=event("voice", message_id="voice1")))
    add("route_file", facts("route_file", event=event("file", message_id="file1")))
    add("route_rich_text", facts("route_rich_text", event=event("rich_text", message_id="rich1")))
    add("route_card_callback", facts(
        "route_card_callback",
        event=event("card_callback", callback_handler_registered=True,
                    card_callback_id="cb1", card_value_json='{"tag":"go"}')))
    add("route_card_callback_approval_settles", facts(
        "route_card_callback_approval_settles",
        event=event("card_callback", callback_handler_registered=True,
                    card_callback_id="cb2", approval_route=True)))
    add("route_card_callback_duplicate", facts(
        "route_card_callback_duplicate",
        event=event("card_callback", callback_handler_registered=True,
                    card_callback_id="cb1", dedup_seen=True)))
    add("route_card_callback_no_handler", facts(
        "route_card_callback_no_handler",
        event=event("card_callback", card_callback_id="cb1")))
    add("route_bot_command", facts(
        "route_bot_command",
        event=event("bot_command", is_in_at_list=True, command_text="/deploy prod")))
    add("route_bot_command_not_addressed", facts(
        "route_bot_command_not_addressed",
        event=event("bot_command", command_text="deploy prod")))
    add("route_group_chat_type", facts(
        "route_group_chat_type",
        event=event(is_group=True), authz=authz(is_group=True)))
    add("route_system_ignored", facts("route_system_ignored", event=event("system")))
    add("route_unknown", facts("route_unknown", event=event("something_else")))

    # --- signature / timestamp verification (facts only) ---------------------
    add("signature_v2_verified", facts(
        "signature_v2_verified",
        signature=signature(insecure_no_auth=False, signature_header_present=True,
                            signature_family="v2", timestamp_present=True,
                            timestamp_parseable=True, timestamp_fresh=True,
                            signature_matches=True)))
    add("signature_standard_verified", facts(
        "signature_standard_verified",
        signature=signature(insecure_no_auth=False, signature_header_present=True,
                            signature_family="standard", timestamp_present=True,
                            timestamp_parseable=True, timestamp_fresh=True,
                            signature_matches=True)))
    add("signature_stale_replay", facts(
        "signature_stale_replay",
        signature=signature(insecure_no_auth=False, signature_header_present=True,
                            signature_family="v2", timestamp_present=True,
                            timestamp_parseable=True, timestamp_fresh=False,
                            signature_matches=True)))
    add("signature_missing_timestamp", facts(
        "signature_missing_timestamp",
        signature=signature(insecure_no_auth=False, signature_header_present=True,
                            signature_family="v2", signature_matches=True)))
    add("signature_bad_timestamp", facts(
        "signature_bad_timestamp",
        signature=signature(insecure_no_auth=False, signature_header_present=True,
                            signature_family="v2", timestamp_present=True,
                            timestamp_parseable=False, signature_matches=True)))
    add("signature_body_only_v1", facts(
        "signature_body_only_v1",
        signature=signature(insecure_no_auth=False, signature_header_present=True,
                            signature_family="v1", signature_matches=True)))
    add("signature_bad_mac", facts(
        "signature_bad_mac",
        signature=signature(insecure_no_auth=False, signature_header_present=True,
                            signature_family="github", signature_matches=False)))
    add("signature_no_secret", facts(
        "signature_no_secret",
        signature=signature(insecure_no_auth=False, secret_configured=False)))
    add("signature_missing_header", facts(
        "signature_missing_header",
        signature=signature(insecure_no_auth=False)))
    add("signature_invalid_pin", facts(
        "signature_invalid_pin",
        signature=signature(insecure_no_auth=False, signature_header_present=True,
                            signature_family="v2", scheme_pin="typo", scheme_pin_valid=False)))
    add("signature_pinned_family_mismatch", facts(
        "signature_pinned_family_mismatch",
        signature=signature(insecure_no_auth=False, signature_header_present=True,
                            signature_family="github", scheme_pin="gitlab",
                            scheme_pin_valid=True, signature_matches=True)))

    # --- text extraction, @ preservation and command translation ------------
    add("message_plain", facts("message_plain"))
    add("message_rich_text_join", facts(
        "message_rich_text_join",
        message=message("", rich_text_parts=["hello ", "world"], msg_type="richText")))
    add("message_voice_recognition", facts(
        "message_voice_recognition",
        message=message("", text_fallback=" transcribed voice ", msg_type="audio")))
    add("message_card_title", facts(
        "message_card_title",
        message=message("", text_fallback="[文档] report", msg_type="card")))
    add("message_at_preserved_email", facts(
        "message_at_preserved_email",
        message=message("mail alice@example.com and @bot now")))
    add("message_command_slash", facts(
        "message_command_slash", message=message("/deploy prod")))
    add("message_command_at_bot", facts(
        "message_command_at_bot",
        message=message("@Hermes /deploy prod", self_name="Hermes", is_in_at_list=True)))
    add("message_command_at_bot_plain", facts(
        "message_command_at_bot_plain",
        message=message("@Hermes status", self_name="Hermes", is_in_at_list=True)))
    add("message_empty_dropped", facts(
        "message_empty_dropped", message=message("")))
    add("message_media_only_kept", facts(
        "message_media_only_kept",
        message=message("", media_urls=["dl1"], media_types=["image"])))
    add("message_wakeword_source", facts(
        "message_wakeword_source",
        message=message("hermes help", mention_pattern_matched=True)))

    # --- markdown / action-card shape with truncation -----------------------
    add("shape_markdown_default", facts("shape_markdown_default"))
    add("shape_markdown_preferred", facts(
        "shape_markdown_preferred", shape=shape("| a | b |", prefer_markdown=True)))
    add("shape_numbered_list_blank_line", facts(
        "shape_numbered_list_blank_line",
        shape=shape("intro\n1. first\n2. second")))
    add("shape_numbered_line_first", facts(
        "shape_numbered_line_first", shape=shape("1. first\n2. second")))
    add("shape_fence_dedent", facts(
        "shape_fence_dedent", shape=shape("text\n   ```py\n   code\n   ```")))
    add("shape_truncation", facts(
        "shape_truncation", shape=shape("x" * (MAX_MESSAGE_LENGTH + 3))))
    add("shape_card_ready", facts(
        "shape_card_ready", shape=shape(
            "answer", card_template_id_present=True, card_sdk_available=True,
            current_message_present=True, actions=["b", "a", "a"])))
    add("shape_card_missing_context", facts(
        "shape_card_missing_context", shape=shape(
            "answer", card_template_id_present=True, card_sdk_available=True)))
    add("shape_card_streaming", facts(
        "shape_card_streaming", shape=shape(
            "partial", card_template_id_present=True, card_sdk_available=True,
            current_message_present=True, is_final_reply=False)))
    add("shape_standalone_text", facts(
        "shape_standalone_text",
        shape=shape("cron answer", standalone_delivery=True)))

    # --- attachment eligibility and caps ------------------------------------
    add("media_image_inline", facts(
        "media_image_inline",
        media=media("image", download_code_present=True, mime="image/png",
                    file_extension=".png", code_resolved=True)))
    add("media_voice_stt", facts(
        "media_voice_stt",
        media=media("voice", download_code_present=True, mime="audio")))
    add("media_audio_attachment", facts(
        "media_audio_attachment",
        media=media("audio", download_code_present=True, mime="audio/mpeg")))
    add("media_video", facts(
        "media_video",
        media=media("video", download_code_present=True, mime="video/mp4")))
    add("media_file_document", facts(
        "media_file_document",
        media=media("file", download_code_present=True, mime="application/pdf",
                    file_extension=".pdf", code_resolved=True)))
    add("media_too_large", facts(
        "media_too_large",
        media=media("file", download_code_present=True, size_bytes=DEFAULT_MAX_MEDIA_BYTES + 1)))
    add("media_no_resolver", facts(
        "media_no_resolver",
        media=media("file", download_code_present=True, access_token_available=False)))
    add("media_no_download_code", facts("media_no_download_code"))
    add("media_local_upload_refused", facts(
        "media_local_upload_refused", media=media(outbound_local_file=True)))

    # --- dedupe and webhook-cache eviction ----------------------------------
    add("dedup_fresh", facts("dedup_fresh"))
    add("dedup_hit_injected", facts("dedup_hit_injected", dedup=dedup(dedup_hit=True)))
    add("dedup_seen_in_ttl", facts(
        "dedup_seen_in_ttl", dedup=dedup(seen_at_ms=999_000, now_ms=1_000_000)))
    add("dedup_expired", facts(
        "dedup_expired", dedup=dedup(seen_at_ms=100_000, now_ms=86_500_000)))
    add("dedup_cache_eviction", facts(
        "dedup_cache_eviction",
        dedup=dedup(message_id="m_new", cache_size=2, order=["m_old", "m_mid"])))
    add("dedup_webhook_eviction", facts(
        "dedup_webhook_eviction",
        dedup=dedup(webhook_cache_order=["c_old", "c_mid", "cid1"], webhook_cache_size=2)))
    add("dedup_card_callback", facts(
        "dedup_card_callback",
        dedup=dedup(card_callback_id="cb1", card_callback_seen=True)))

    # --- authz chain: allowlists, pairing, profile binding, no wrong bot -----
    add("authz_dm_allowed", facts("authz_dm_allowed"))
    add("authz_dm_paired", facts(
        "authz_dm_paired",
        authz=authz(pairing_required=True, paired_users=["U1"])))
    add("authz_dm_pairing_denied", facts(
        "authz_dm_pairing_denied",
        authz=authz(pairing_required=True, paired_users=["someone_else"])))
    add("authz_dm_allowlist_suppresses_pairing", facts(
        "authz_dm_allowlist_suppresses_pairing",
        authz=authz(pairing_required=True, paired_users=["other"], allowed_users=["U1"])))
    add("authz_group_mention_allowed", facts(
        "authz_group_mention_allowed",
        event=event(is_group=True),
        authz=authz(is_group=True, require_mention=True, is_in_at_list=True,
                    allowed_chats=["cid1"])))
    add("authz_group_not_allowlisted", facts(
        "authz_group_not_allowlisted",
        event=event(is_group=True),
        authz=authz(is_group=True, allowed_chats=["cid_other"])))
    add("authz_group_mention_required", facts(
        "authz_group_mention_required",
        event=event(is_group=True), authz=authz(is_group=True, require_mention=True)))
    add("authz_group_wakeword_allowed", facts(
        "authz_group_wakeword_allowed",
        event=event(is_group=True),
        authz=authz(is_group=True, require_mention=True, mention_pattern_matched=True)))
    add("authz_group_free_response", facts(
        "authz_group_free_response",
        event=event(is_group=True),
        authz=authz(is_group=True, require_mention=True, free_response_chats=["cid1"])))
    add("authz_group_open", facts(
        "authz_group_open", event=event(is_group=True), authz=authz(is_group=True)))
    add("authz_user_denied", facts(
        "authz_user_denied", authz=authz(allowed_users=["admin"])))
    add("authz_allow_all", facts(
        "authz_allow_all", authz=authz(allowed_users=["admin"], allow_all_users=True)))
    add("authz_self_echo", facts(
        "authz_self_echo", authz=authz(bot_ids=["u1"])))
    add("authz_missing_sender", facts(
        "authz_missing_sender", authz=authz(sender_ids=[])))
    add("authz_unbound_secondary", facts(
        "authz_unbound_secondary",
        authz=authz(is_secondary=True, multiplex_active=True, profile_bound=False)))
    add("authz_unserved_route", facts(
        "authz_unserved_route", authz=authz(route_profile="satellite")))
    add("authz_unknown_chat", facts(
        "authz_unknown_chat",
        authz=authz(chat_known=False), target=target(chat_known=False)))
    add("authz_wrong_bot", facts(
        "authz_wrong_bot",
        authz=authz(delivery_profile_override="satellite"),
        target=target(delivery_profile="satellite")))
    add("authz_no_delivery_adapter", facts(
        "authz_no_delivery_adapter", authz=authz(delivery_adapter_present=False)))

    # --- outbound target resolution -----------------------------------------
    add("target_session_webhook", facts("target_session_webhook"))
    add("target_metadata_webhook", facts(
        "target_metadata_webhook", target=target(session_webhook_from_metadata=True)))
    add("target_no_webhook", facts(
        "target_no_webhook", target=target(session_webhook_present=False)))
    add("target_host_denied", facts(
        "target_host_denied", target=target(webhook_host_allowed=False)))
    add("target_webhook_expired", facts(
        "target_webhook_expired", target=target(webhook_expired=True)))
    add("target_no_http_client", facts(
        "target_no_http_client", target=target(http_client_ready=False)))
    add("target_ai_card_group", facts(
        "target_ai_card_group",
        shape=shape("x", card_template_id_present=True, card_sdk_available=True,
                    current_message_present=True),
        target=target(card_ready=True, conversation_id="cid_group")))
    add("target_ai_card_robot", facts(
        "target_ai_card_robot",
        shape=shape("x", card_template_id_present=True, card_sdk_available=True,
                    current_message_present=True),
        target=target(card_ready=True, conversation_id="", sender_staff_id="staff9")))
    add("target_ai_card_missing_space", facts(
        "target_ai_card_missing_space",
        target=target(card_ready=True, conversation_id="", sender_staff_id="")))
    add("target_ai_card_no_token", facts(
        "target_ai_card_no_token",
        target=target(card_ready=True, access_token_available=False)))
    add("target_standalone_webhook", facts(
        "target_standalone_webhook",
        shape=shape("cron", standalone_delivery=True),
        target=target(standalone_delivery=True, standalone_webhook_present=True)))
    add("target_standalone_missing_webhook", facts(
        "target_standalone_missing_webhook",
        shape=shape("cron", standalone_delivery=True),
        target=target(standalone_delivery=True)))

    assert len({case["name"] for case in CASES}) == len(CASES)
    return list(CASES)


def build() -> dict:
    return {
        "schema": SCHEMA,
        "partial": (
            "Pure decisions only: SDK callbacks, HMAC/timestamp checks, access tokens, scoped "
            "secret reads, webhook URLs, clock, profile scope binding and HTTP/card SDK calls are "
            "injected facts; no network, env, process state or live adapter is touched."
        ),
        "source": (
            "plugins/platforms/dingtalk/adapter.py + inbound.py + gateway_env.py + plugin.yaml + "
            "gateway/platforms/webhook.py + gateway/platforms/_shared.py + "
            "gateway/platforms/helpers.py + gateway/platforms/base.py + gateway/AGENTS.md"
        ),
        "defaults": {
            "max_message_length": MAX_MESSAGE_LENGTH,
            "session_webhooks_max": SESSION_WEBHOOKS_MAX,
            "dedup_cache_size": DEFAULT_DEDUP_CACHE_SIZE,
            "dedup_ttl_ms": DEFAULT_DEDUP_TTL_MS,
            "replay_window_s": REPLAY_WINDOW_S,
            "max_media_bytes": DEFAULT_MAX_MEDIA_BYTES,
            "require_mention": DEFAULT_REQUIRE_MENTION,
            "allowlist_suppresses_pairing": ALLOWLIST_SUPPRESSES_PAIRING,
            "webhook_hosts": list(WEBHOOK_HOSTS),
        },
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": list(VERDICT_KEYS),
        "cases": cases(),
    }


def main() -> None:
    fixture = build()
    _OUT.parent.mkdir(parents=True, exist_ok=True)
    _OUT.write_text(
        json.dumps(fixture, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n"
    )
    print(f"wrote {_OUT} ({len(fixture['cases'])} cases)")


if __name__ == "__main__":
    main()
