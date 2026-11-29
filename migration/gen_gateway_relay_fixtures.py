"""Record pure RELAY / WS BRIDGE transport decisions from the pinned Python source.

Regenerate with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_relay_fixtures.py

Writes migration/fixtures/gateway_relay.json. Rust
`rust/hermes_backend/src/gateway_relay.rs` replays it in
`rust/hermes_backend/tests/gateway_relay_parity.rs`; the freshness guard is
`migration/test_gateway_relay_parity.py`.

Source of truth (read with :mod:`ast`, NEVER imported — the gateway package needs
websockets/config at import time):
  * gateway/relay/ws_transport.py — frame dispatch, 4401 ladder, backoff, drain
  * gateway/relay/auth.py — bearer token shape
  * gateway/relay/descriptor.py — capability defaults / LEGACY_OPS
  * gateway/relay/adapter.py — replay dedupe / refusals / shutdown order
  * gateway/relay/egress.py — fail-closed target attestation
  * tui_gateway/methods_bot_relay.py — cross-connection deliver refusals
  * tools/bot_relay.py, tools/bot_live_delivery.py — id / handle validators

PARTIAL: HMAC verification, edge authorization, asyncio task lifecycle and the
Discord command-manifest enrichment stay Python-owned. The relay *response codec*
lives in hermes_providers::relay and is deliberately not duplicated here.
"""

from __future__ import annotations

import ast
import base64
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_relay.json"

_WS = _REPO / "gateway" / "relay" / "ws_transport.py"
_AUTH = _REPO / "gateway" / "relay" / "auth.py"
_DESC = _REPO / "gateway" / "relay" / "descriptor.py"
_ADAPTER = _REPO / "gateway" / "relay" / "adapter.py"
_EGRESS = _REPO / "gateway" / "relay" / "egress.py"
_BOT_RELAY = _REPO / "tui_gateway" / "methods_bot_relay.py"
_TOOL_RELAY = _REPO / "tools" / "bot_relay.py"
_TOOL_DELIVERY = _REPO / "tools" / "bot_live_delivery.py"

SOURCE_PATHS = {
    "ws_transport": "gateway/relay/ws_transport.py",
    "auth": "gateway/relay/auth.py",
    "descriptor": "gateway/relay/descriptor.py",
    "adapter": "gateway/relay/adapter.py",
    "egress": "gateway/relay/egress.py",
    "methods_bot_relay": "tui_gateway/methods_bot_relay.py",
}

EXPECTED_FRAME_TYPES = (
    "descriptor",
    "inbound",
    "going_idle_ack",
    "outbound_result",
    "interrupt_inbound",
    "passthrough_forward",
)
EXPECTED_ECHO_TYPES = ("hello", "outbound", "interrupt", "inbound_ack", "going_idle")
EXPECTED_PERMANENT_REFUSALS = (
    "permission_denied",
    "invalid_params",
    "admission_conflict",
    "profile_mismatch",
    "not_found",
)
EXPECTED_BOT_METHODS = (
    "bot_relay.roster.sync",
    "bot_relay.outbox.drain",
    "bot_relay.deliver",
    "bot_relay.reply",
)
HANDLE_RE = "^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$"


# --------------------------------------------------------------------------- #
# ast reads / import-time assertions
# --------------------------------------------------------------------------- #

def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _literal(tree: ast.AST, name: str) -> Any:
    """Module- or class-level literal assignment, unwrapping frozenset(...) calls."""
    for node in ast.walk(tree):
        value = None
        targets: list[ast.expr] = []
        if isinstance(node, ast.Assign):
            targets = list(node.targets)
            value = node.value
        elif isinstance(node, ast.AnnAssign) and node.value is not None:
            targets = [node.target]
            value = node.value
        if not any(isinstance(t, ast.Name) and t.id == name for t in targets):
            continue
        if isinstance(value, ast.Call) and isinstance(value.func, ast.Name) and value.func.id == "frozenset":
            value = value.args[0]
        return ast.literal_eval(value)
    raise AssertionError(f"missing literal assignment {name}")


def _dict_keys(tree: ast.AST, name: str) -> tuple[str, ...]:
    """Keys of a literal dict whose VALUES may be function references."""
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Name) and t.id == name for t in node.targets
        ) and isinstance(node.value, ast.Dict):
            return tuple(
                key.value
                for key in node.value.keys
                if isinstance(key, ast.Constant) and isinstance(key.value, str)
            )
    raise AssertionError(f"missing dict assignment {name}")


def _regex_pattern(tree: ast.AST, name: str) -> str:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Name) and t.id == name for t in node.targets
        ) and isinstance(node.value, ast.Call) and node.value.args:
            pattern = node.value.args[0]
            if isinstance(pattern, ast.Constant) and isinstance(pattern.value, str):
                return pattern.value
    raise AssertionError(f"missing regex assignment {name}")


def _function(tree: ast.AST, name: str) -> str:
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return ast.unparse(node)
    raise AssertionError(f"missing function {name}")


def _import_time_assertions() -> dict:
    ws = _module(_WS)
    auth = _module(_AUTH)
    desc = _module(_DESC)
    adapter = _module(_ADAPTER)
    egress = _module(_EGRESS)
    bot = _module(_BOT_RELAY)

    unauthorized = _literal(ws, "_RELAY_UNAUTHORIZED_CLOSE_CODE")
    assert unauthorized == 4401, unauthorized
    expired_reason = _literal(ws, "_RELAY_EXPIRED_CLOSE_REASON")
    assert expired_reason == "expired", expired_reason
    assert _literal(ws, "_HANDSHAKE_TIMEOUT_S") == 30.0
    assert _literal(ws, "_OUTBOUND_TIMEOUT_S") == 30.0
    assert _literal(ws, "_TEARDOWN_AWAIT_TIMEOUT_S") == 1.0
    assert _literal(ws, "_DISCONNECT_DRAIN_GRACE_S") == 5.0
    assert _literal(ws, "REDIAL_HOLD_MAX_S") == 60.0
    assert tuple(_literal(ws, "_AMBIGUOUS_ON_READER_EXIT_OPS")) == ("send_media",)
    handlers = _dict_keys(ws, "_FRAME_HANDLERS")
    assert tuple(handlers) == EXPECTED_FRAME_TYPES, tuple(handlers)
    reader = _function(ws, "_read_loop")
    assert "_RELAY_UNAUTHORIZED_CLOSE_CODE" in reader and "_RELAY_EXPIRED_CLOSE_REASON" in reader

    assert _literal(auth, "_DEFAULT_UPGRADE_TTL_SECONDS") == 300
    sign_src = _function(auth, "sign")
    assert "sha256" in sign_src and "hexdigest" in sign_src, sign_src
    token_src = _function(auth, "make_token")
    assert "urlsafe_b64encode" in token_src and "rstrip" in token_src, token_src

    assert _literal(desc, "CONTRACT_VERSION") == 1
    assert tuple(_literal(desc, "LEGACY_OPS")) == ("send", "edit", "typing", "follow_up")
    from_json = _function(desc, "from_json")
    assert "4096" in from_json and "supported_ops" in from_json, from_json

    assert _literal(adapter, "_SEEN_INBOUND_MAX") == 512
    assert _literal(adapter, "_DRAFT_STATE_CAP") == 512
    assert _literal(adapter, "_RESOLVED_PROMPT_MEMORY") == 256
    assert _literal(adapter, "_RELAY_GO_IDLE_ON_DISCONNECT_TIMEOUT_S") == 2.0
    assert set(_literal(adapter, "_PERMANENT_REFUSALS")) == set(EXPECTED_PERMANENT_REFUSALS)
    assert "{platform}:{chat_id}:{message_id}" in _function(adapter, "_inbound_dedupe_key")

    assert _literal(egress, "EGRESS_DECLINE_CODE") == "egress_declined"
    assert _literal(egress, "_AMBIGUOUS_MARKER") == "ack lost"

    assert _literal(bot, "TURN_MAX_ATTEMPTS") == 2
    methods: list[str] = []
    for node in ast.walk(bot):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "method":
            if node.args and isinstance(node.args[0], ast.Constant) and isinstance(node.args[0].value, str):
                methods.append(node.args[0].value)
    assert tuple(methods) == EXPECTED_BOT_METHODS, tuple(methods)
    assert "[0-9a-f]{32,64}" in _function(_module(_TOOL_DELIVERY), "_delivery_id")
    assert _regex_pattern(_module(_TOOL_RELAY), "_HANDLE_RE") == HANDLE_RE

    return {
        "unauthorized_close_code": unauthorized,
        "expired_close_reason": expired_reason,
        "upgrade_ttl_seconds": 300,
        "contract_version": 1,
        "legacy_ops": list(_literal(desc, "LEGACY_OPS")),
        "default_max_message_length": 4096,
        "seen_inbound_max": 512,
        "frame_handler_types": list(handlers),
        "echoed_frame_types": list(EXPECTED_ECHO_TYPES),
        "permanent_refusals": list(EXPECTED_PERMANENT_REFUSALS),
        "ambiguous_reader_exit_ops": ["send_media"],
        "bot_relay_methods": list(methods),
        "turn_max_attempts": 2,
        "handle_regex": HANDLE_RE,
        "handshake_timeout_s": 30,
        "outbound_timeout_s": 30,
        "teardown_await_timeout_s": 1,
        "disconnect_drain_grace_s": 5,
        "go_idle_on_disconnect_timeout_s": 2,
        "redial_hold_max_s": 60,
    }


CONST = _import_time_assertions()


# --------------------------------------------------------------------------- #
# Pure Python mirrors of gateway_relay.rs
# --------------------------------------------------------------------------- #

def trim_lower(value: str) -> str:
    return value.strip().lower()


def string_set(values: list[str]) -> set[str]:
    return set(values)


def classify_frame(frame: Any) -> dict:
    handler = {
        "descriptor": "_on_descriptor",
        "inbound": "_on_inbound",
        "going_idle_ack": "_on_going_idle_ack",
        "outbound_result": "_on_outbound_result",
        "interrupt_inbound": "_on_interrupt_inbound",
        "passthrough_forward": "_on_passthrough_forward",
    }
    if not isinstance(frame, dict):
        kind, name, routed = "malformed", "", False
    else:
        kind = frame.get("type")
        if not isinstance(kind, str):
            kind, name, routed = "malformed", "", False
        elif kind in handler:
            name, routed = handler[kind], True
        elif kind in CONST["echoed_frame_types"]:
            kind, name, routed = "ignored_echo", "", False
        else:
            kind, name, routed = "ignored_unknown", "", False
    return {"kind": kind, "handler": name, "routed": routed}


def b64url_decode(raw: str) -> str | None:
    try:
        padded = raw + "=" * (-len(raw) % 4)
        return base64.urlsafe_b64decode(padded.encode("ascii")).decode("utf-8")
    except Exception:
        return None


def is_hex64(value: str) -> bool:
    return len(value) == 64 and all(c in "0123456789abcdef" for c in value)


def make_token(payload: str, exp: int, secret: str = "s") -> str:
    import hashlib
    import hmac

    signed = f"{payload}:{exp}"
    sig = hmac.new(secret.encode(), signed.encode(), hashlib.sha256).hexdigest()
    raw = f"{signed}:{sig}".encode()
    return base64.urlsafe_b64encode(raw).decode("ascii").rstrip("=")


def verify_token_shape(token: str, now: int) -> dict:
    out = {
        "well_formed": False,
        "payload": "",
        "exp": 0,
        "expired": False,
        "signature_shape_ok": False,
    }
    raw = token[7:].strip() if token.startswith("Bearer ") else token.strip()
    text = b64url_decode(raw)
    if text is None:
        return out
    parts = text.split(":", 2)
    if len(parts) != 3 or not parts[0] or not parts[2]:
        return out
    try:
        exp = int(parts[1])
    except ValueError:
        return out
    if exp < 0:
        return out
    out.update(
        well_formed=True,
        payload=parts[0],
        exp=exp,
        expired=exp > 0 and now >= exp,
        signature_shape_ok=is_hex64(parts[2]),
    )
    return out


def auth_close_verdict(f: dict) -> dict:
    may_supervise = f["reconnect"] and not f["already_revoked"] and not f["dialer_running"]
    base = {
        "action": "no_reconnect",
        "revoked": f["already_revoked"],
        "fresh_token_retry": False,
        "supervisor": False,
        "retry_pending": f["auth_retry_pending"],
    }
    if f["closing"]:
        return {**base, "action": "intentional_close"}
    if f["close_code"] == 4401:
        if not f["handshake_succeeded"]:
            return {**base, "action": "cold_start_retryable", "revoked": False,
                    "supervisor": may_supervise}
        if trim_lower(f["close_reason"]) == "expired":
            return {**base, "action": "expired_token", "revoked": False,
                    "supervisor": may_supervise}
        if f["auth_retry_generation"] == f["generation"]:
            return {**base, "action": "fresh_token_refused", "revoked": True,
                    "retry_pending": False}
        fresh = not f["dialer_running"]
        return {**base, "action": "provisional_fresh_token_retry", "revoked": False,
                "fresh_token_retry": fresh, "retry_pending": fresh}
    if may_supervise:
        return {**base, "action": "supervisor_reconnect"}
    return {**base, "action": "non_auth_close"}


def mark_fresh_token_dial(f: dict) -> dict:
    if f["retry_pending"]:
        return {"auth_retry_generation": f["generation"], "retry_pending": False}
    return {"auth_retry_generation": f["auth_retry_generation"], "retry_pending": False}


def auth_upgrade_verdict(f: dict) -> dict:
    if not f["retry_pending"] or f["close_code"] != 4401:
        return {"latched": False, "revoked": False, "retry_pending": f["retry_pending"]}
    if trim_lower(f["close_reason"]) == "expired":
        return {"latched": False, "revoked": False, "retry_pending": False}
    return {"latched": True, "revoked": True, "retry_pending": False}


DESCRIPTOR_DEFAULTS = {
    "contract_version": 1,
    "platform": "",
    "label": "",
    "max_message_length": 4096,
    "supports_draft_streaming": False,
    "supports_edit": False,
    "supports_threads": False,
    "markdown_dialect": "",
    "len_unit": "chars",
    "emoji": "\U0001f50c",
    "platform_hint": "",
    "pii_safe": False,
    "supports_context": False,
    "supports_inchannel_continuable": False,
    "supports_block_formatting": False,
    "supported_ops": [],
}


def normalize_descriptor(raw: dict | None) -> dict:
    out: dict = {}
    raw = raw if isinstance(raw, dict) else {}
    for key, default in DESCRIPTOR_DEFAULTS.items():
        out[key] = raw.get(key, default)
    length = raw.get("max_message_length")
    try:
        positive = int(length) > 0
    except (TypeError, ValueError):
        positive = False
    out["max_message_length"] = int(length) if positive else 4096
    ops = raw.get("supported_ops")
    out["supported_ops"] = (
        [str(op) for op in ops if isinstance(op, str) and op]
        if isinstance(ops, (list, tuple))
        else []
    )
    return out


def capability_verdict(f: dict) -> dict:
    desc = normalize_descriptor(f["descriptor"])
    ops = desc["supported_ops"]
    advertised = ops or CONST["legacy_ops"]
    platform = desc["platform"]
    return {
        "platform": platform,
        "contract_version": desc["contract_version"],
        "len_unit": desc["len_unit"],
        "max_message_length": desc["max_message_length"],
        "supports_op": f["op"] in advertised,
        "supports_draft": bool(desc["supports_draft_streaming"]) and "draft" in ops,
        "supports_task_card": "task_card" in ops,
        "stream_is_message": trim_lower(platform) == "slack",
        "becomes_default": f["first"],
    }


def hello_frames(identities: list[dict]) -> list[dict]:
    return [
        {"type": "hello", "platform": item["platform"], "botId": item["bot_id"]}
        for item in identities
    ]


def ingress_dedupe(f: dict) -> dict:
    key = ""
    if not f["native"] and f["message_id"] and f["chat_id"] and f["platform"]:
        key = f'{f["platform"]}:{f["chat_id"]}:{f["message_id"]}'
    seen = list(f["seen"])
    if not key:
        return {"action": "admit", "key": "", "seen_after": seen, "evicted": 0}
    if f["cancelled"]:
        seen = [item for item in seen if item != key]
        return {"action": "admit", "key": key, "seen_after": seen, "evicted": 0}
    if key in seen:
        return {"action": "drop_replay", "key": key, "seen_after": seen, "evicted": 0}
    seen.append(key)
    cap = f["cap"] or 512
    evicted = 0
    while len(seen) > cap:
        seen.pop(0)
        evicted += 1
    return {"action": "admit", "key": key, "seen_after": seen, "evicted": evicted}


def ack_decision(f: dict) -> dict:
    if not f["buffer_id"]:
        return {"decision": "no_ack", "cursor_advance": False}
    admission = f["admission"]
    if admission in ("committed", "parked"):
        send = True
    elif admission == "permanent_refusal":
        send = trim_lower(f["refusal_reason"]) in string_set(f["permanent_refusals"])
    else:
        send = False
    return {"decision": "send_ack" if send else "withhold_ack", "cursor_advance": send}


def replay_cursor(f: dict) -> dict:
    unique = sorted({seq for seq in f["sequences"] if seq > f["last_acked_seq"]})
    return {
        "ack_sequences": unique,
        "cursor": max([f["last_acked_seq"], *unique]),
    }


def backoff_verdict(f: dict) -> dict:
    if f["dormant"]:
        base = f["dormant_ms"] or 1000
    else:
        base = f["base_ms"] or 1000
    max_ms = f["max_ms"] or 30000
    delay = min(base * (2 ** f["attempt"]), max_ms)
    hold_max = f["hold_max_ms"] or 60000
    return {
        "delay_ms": delay,
        "next_attempt": f["attempt"] + 1,
        "capped": delay == max_ms,
        "hold": bool(f["held"] and f["hold_elapsed_ms"] < hold_max),
    }


def resolve_target(f: dict) -> dict:
    name = trim_lower(f["platform"])

    def refuse(reason: str) -> dict:
        return {"decision": "refuse", "reason": reason, "bot_id": "", "routed": False}

    if not name or f["route_unknown"]:
        return refuse("route_unknown")
    fronted = string_set([trim_lower(p) for p in f["fronted"]])
    natives = string_set([trim_lower(p) for p in f["native_platforms"]])
    routed = name == "relay" or (name in fronted and name not in natives)
    if not routed:
        return {"decision": "send", "reason": None, "bot_id": "", "routed": False}
    bot_id = ""
    for identity in f["identities"]:
        if trim_lower(identity["platform"]) == name and identity["bot_id"]:
            bot_id = identity["bot_id"]
            break
    if not bot_id:
        return refuse("route_unknown")
    target = f["chat_id"].strip()
    if not target:
        return {"decision": "send", "reason": None, "bot_id": bot_id, "routed": True}
    attested = string_set(f["attested"])
    handle = name == "telegram" and target.startswith("@") and f["unresolved_telegram_handle"]
    if target not in attested and not handle:
        return refuse("unattested_target")
    thread = f["thread_id"].strip()
    if thread and thread != target and f"{target}:{thread}" not in attested:
        return refuse("unattested_thread")
    return {"decision": "send", "reason": None, "bot_id": bot_id, "routed": True}


def resolve_delivery(f: dict) -> str:
    if f["intake_adapter"]:
        return "receiving"
    if f["restored"]:
        if f["owner_adapter"]:
            return "owner"
        if f["fronting_relay_adapter"] and trim_lower(f["platform"]) in string_set(
            [trim_lower(p) for p in f["fronting_relay_platforms"]]
        ):
            return "fronting_relay"
    return "unavailable"


def shutdown_plan(f: dict) -> dict:
    remaining = max(0, f["budget_ms"] - f["elapsed_ms"])
    reserved = 1 * 1000 * 3 + 500
    grace = min(5 * 1000, max(0, remaining - reserved))
    timeout = f["go_idle_timeout_ms"] or 2 * 1000
    attempt = bool(f["go_idle_available"] and timeout > 0 and remaining > 0)
    steps: list[str] = []
    if f["monitor_present"]:
        steps.append("cancel_revocation_monitor")
    if attempt:
        steps.append("go_idle")
    if grace > 0:
        steps.append("drain_pending")
    steps += ["cancel_supervisor", "cancel_reader", "close_socket", "fail_pending"]
    return {
        "drain_grace_ms": grace,
        "go_idle_attempt": attempt,
        "steps": steps,
        "fail_pending": True,
    }


def settle_outbound(f: dict) -> dict:
    if f["closed"]:
        return {"success": False, "error": "relay transport closed", "ambiguous": False}
    if f["not_connected"]:
        return {"success": False, "error": "relay transport not connected", "ambiguous": False}
    if f["timed_out"]:
        return {"success": False, "error": "relay outbound timed out", "ambiguous": True}
    if f["reader_exit"]:
        return {
            "success": False,
            "error": "relay transport connection lost",
            "ambiguous": f["op"] in CONST["ambiguous_reader_exit_ops"],
        }
    return {"success": False, "error": "relay send failed", "ambiguous": f["frame_sent"]}


def profile_gate(f: dict) -> dict:
    profile = trim_lower(f["profile"])
    bound = trim_lower(f["bound_profile"])

    def refuse(reason: str) -> dict:
        return {"admitted": False, "reason": reason}

    if f["multiplex"] and (not profile or not bound):
        return refuse("unbound_profile")
    if bound and profile and profile != bound:
        return refuse("profile_mismatch")
    if profile and profile not in string_set([trim_lower(p) for p in f["served_profiles"]]):
        return refuse("unknown_profile")
    if f["current_generation"] > 0 and f["generation"] != f["current_generation"]:
        return refuse("stale_generation")
    return {"admitted": True, "reason": None}


def valid_hex_id(value: str) -> bool:
    return 32 <= len(value) <= 64 and all(c in "0123456789abcdef" for c in value)


def valid_handle(value: str) -> bool:
    if not value or len(value) > 64 or not (value[0].isalnum() and value[0].isascii()):
        return False
    return all(c.isalnum() and c.isascii() or c in "_-" for c in value[1:])


def bot_relay_deliver(f: dict) -> dict:
    if not valid_hex_id(f["id"]) or not valid_handle(f["profile"]):
        return {"action": "invalid_params", "error_code": 4090, "reason": "invalid_params"}
    if trim_lower(f["profile"]) not in string_set(f["known_profiles"]):
        return {"action": "unknown_profile", "error_code": 4092, "reason": "unknown_profile"}
    if not f["runtime_available"]:
        return {"action": "runtime_unavailable", "error_code": 5094,
                "reason": "runtime_unavailable"}
    return {"action": "deliver", "error_code": 0, "reason": ""}


# --------------------------------------------------------------------------- #
# Case collectors
# --------------------------------------------------------------------------- #

def _identity(platform: str, bot_id: str) -> dict:
    return {"platform": platform, "bot_id": bot_id}


def _auth(**overrides: Any) -> dict:
    f = {
        "close_code": None,
        "close_reason": "",
        "handshake_succeeded": False,
        "generation": 1,
        "auth_retry_generation": None,
        "auth_retry_pending": False,
        "closing": False,
        "dialer_running": False,
        "reconnect": True,
        "already_revoked": False,
    }
    f.update(overrides)
    return f


def _ingress(**overrides: Any) -> dict:
    f = {
        "message_id": "",
        "chat_id": "",
        "platform": "",
        "native": False,
        "seen": [],
        "cap": 0,
        "cancelled": False,
    }
    f.update(overrides)
    return f


def _target(**overrides: Any) -> dict:
    f = {
        "platform": "",
        "chat_id": "",
        "thread_id": "",
        "identities": [],
        "fronted": [],
        "native_platforms": [],
        "attested": [],
        "route_unknown": False,
        "unresolved_telegram_handle": False,
    }
    f.update(overrides)
    return f


def cases() -> dict[str, list[dict]]:
    out: dict[str, list[dict]] = {}

    def add(section: str, name: str, inp: dict, expected: dict) -> None:
        out.setdefault(section, []).append({"name": name, "input": inp, "expected": expected})

    # 1. frame classification
    for frame_type in EXPECTED_FRAME_TYPES:
        add("frame", frame_type, {"frame": {"type": frame_type, "event": {}}},
            classify_frame({"type": frame_type}))
    for frame_type in EXPECTED_ECHO_TYPES:
        add("frame", f"echo_{frame_type}", {"frame": {"type": frame_type}},
            classify_frame({"type": frame_type}))
    add("frame", "unknown_type", {"frame": {"type": "future_op"}},
        classify_frame({"type": "future_op"}))
    add("frame", "non_object", {"frame": 7}, classify_frame(7))
    add("frame", "non_string_type", {"frame": {"type": 9}}, classify_frame({"type": 9}))

    # 2. token shape (never emit the token itself)
    valid = make_token("gateway-7", 300)
    expired = make_token("gateway-7", 100)
    never = make_token("gateway-7", 0)
    add("token", "valid", {"token": f"Bearer {valid}", "now": 10},
        verify_token_shape(f"Bearer {valid}", 10))
    add("token", "expired_at_boundary", {"token": f"Bearer {expired}", "now": 100},
        verify_token_shape(f"Bearer {expired}", 100))
    add("token", "never_expires", {"token": f"Bearer {never}", "now": 999999},
        verify_token_shape(f"Bearer {never}", 999999))
    add("token", "bare_token", {"token": valid, "now": 10},
        verify_token_shape(valid, 10))
    add("token", "bad_base64", {"token": "Bearer !!!not-base64!!!", "now": 10},
        verify_token_shape("Bearer !!!not-base64!!!", 10))
    add("token", "missing_signature", {"token": "Bearer Z2lkOjEwMA==", "now": 10},
        verify_token_shape("Bearer Z2lkOjEwMA==", 10))
    add("token", "bad_exp", {"token": "Bearer Z2lkOm5vdC1udW1iZXI6YWJj", "now": 10},
        verify_token_shape("Bearer Z2lkOm5vdC1udW1iZXI6YWJj", 10))

    # 3. auth close ladder
    auth_cases = [
        ("deliberate_close", _auth(closing=True, close_code=4401, handshake_succeeded=True)),
        ("cold_start_4401", _auth(close_code=4401)),
        ("expired_reason", _auth(close_code=4401, handshake_succeeded=True,
                                 close_reason="expired")),
        ("expired_reason_casefold", _auth(close_code=4401, handshake_succeeded=True,
                                          close_reason="Expired")),
        ("provisional_4401", _auth(close_code=4401, handshake_succeeded=True)),
        ("provisional_with_dialer", _auth(close_code=4401, handshake_succeeded=True,
                                          dialer_running=True)),
        ("second_strike", _auth(close_code=4401, handshake_succeeded=True, generation=5,
                                auth_retry_generation=5)),
        ("network_close_reconnect", _auth(close_code=1006)),
        ("network_close_no_reconnect", _auth(close_code=1006, reconnect=False)),
        ("already_revoked", _auth(close_code=1006, already_revoked=True)),
    ]
    for name, fact in auth_cases:
        add("auth_close", name, fact, auth_close_verdict(fact))

    dial_facts = [
        ("stamp_fresh_generation", {"generation": 4, "retry_pending": True,
                                    "auth_retry_generation": None}),
        ("no_marker_keeps_none", {"generation": 4, "retry_pending": False,
                                  "auth_retry_generation": None}),
        ("no_marker_keeps_previous", {"generation": 4, "retry_pending": False,
                                      "auth_retry_generation": 2}),
    ]
    for name, fact in dial_facts:
        add("auth_dial", name, fact, mark_fresh_token_dial(fact))

    upgrade_facts = [
        ("fresh_token_refused", {"close_code": 4401, "close_reason": "unauthorized",
                                 "retry_pending": True}),
        ("fresh_token_expired", {"close_code": 4401, "close_reason": "expired",
                                 "retry_pending": True}),
        ("non_auth_keeps_marker", {"close_code": 1006, "close_reason": "",
                                   "retry_pending": True}),
        ("no_marker", {"close_code": 4401, "close_reason": "", "retry_pending": False}),
    ]
    for name, fact in upgrade_facts:
        add("auth_upgrade", name, fact, auth_upgrade_verdict(fact))

    # 4. descriptor / capability negotiation
    cap_facts = [
        ("legacy_ops", {"descriptor": {}, "op": "send", "first": True}),
        ("legacy_follow_up", {"descriptor": {}, "op": "follow_up", "first": True}),
        ("new_op_not_legacy", {"descriptor": {}, "op": "draft", "first": True}),
        ("draft_explicit", {"descriptor": {"supported_ops": ["draft"],
                                           "supports_draft_streaming": True},
                            "op": "send", "first": True}),
        ("draft_flag_without_op", {"descriptor": {"supports_draft_streaming": True},
                                   "op": "draft", "first": True}),
        ("task_card_explicit", {"descriptor": {"supported_ops": ["task_card"]},
                                "op": "send", "first": False}),
        ("length_clamped", {"descriptor": {"max_message_length": -1, "len_unit": "utf16"},
                            "op": "edit", "first": False}),
        ("malformed_ops_dropped", {"descriptor": {"supported_ops": ["send", "", 7, None]},
                                   "op": "edit", "first": False}),
        ("slack_stream_is_message", {"descriptor": {"platform": "Slack"},
                                     "op": "send", "first": True}),
        ("telegram_not_stream", {"descriptor": {"platform": "telegram"},
                                 "op": "send", "first": False}),
    ]
    for name, fact in cap_facts:
        add("capability", name, fact, capability_verdict(fact))

    hello_inputs = [
        ("one_identity", [_identity("discord", "bot-d")]),
        ("two_identities", [_identity("discord", "bot-d"), _identity("telegram", "bot-t")]),
        ("none", []),
    ]
    for name, identities in hello_inputs:
        add("hello", name, {"identities": identities}, hello_frames(identities))

    # 5. dedupe / cursor
    first = ingress_dedupe(_ingress(message_id="m1", chat_id="c1", platform="discord"))
    ingress_inputs = [
        ("first_delivery", _ingress(message_id="m1", chat_id="c1", platform="discord")),
        ("replay", _ingress(message_id="m1", chat_id="c1", platform="discord",
                            seen=first["seen_after"])),
        ("no_message_id", _ingress(chat_id="c1", platform="discord")),
        ("no_chat_id", _ingress(message_id="m1", platform="discord")),
        ("native_bypass", _ingress(message_id="m1", chat_id="c1", platform="discord",
                                    native=True, seen=first["seen_after"])),
        ("cancelled_rollback", _ingress(message_id="m1", chat_id="c1", platform="discord",
                                         seen=first["seen_after"], cancelled=True)),
        ("fifo_eviction", _ingress(message_id="m4", chat_id="c1", platform="discord",
                                    seen=["discord:c1:m1", "discord:c1:m2"], cap=2)),
        ("platform_enum_value", _ingress(message_id="m1", chat_id="c1", platform="Slack")),
    ]
    for name, fact in ingress_inputs:
        add("ingress", name, fact, ingress_dedupe(fact))

    permanent = CONST["permanent_refusals"]
    ack_inputs = [
        ("live_frame", {"buffer_id": "", "admission": "committed",
                        "permanent_refusals": permanent, "refusal_reason": ""}),
        ("committed", {"buffer_id": "b1", "admission": "committed",
                       "permanent_refusals": permanent, "refusal_reason": ""}),
        ("parked", {"buffer_id": "b2", "admission": "parked",
                    "permanent_refusals": permanent, "refusal_reason": ""}),
        ("permanent_refusal", {"buffer_id": "b3", "admission": "permanent_refusal",
                               "permanent_refusals": permanent, "refusal_reason": "not_found"}),
        ("unknown_refusal", {"buffer_id": "b4", "admission": "permanent_refusal",
                             "permanent_refusals": permanent, "refusal_reason": "mystery"}),
        ("transient", {"buffer_id": "b5", "admission": "transient_failure",
                       "permanent_refusals": permanent, "refusal_reason": ""}),
        ("cancelled", {"buffer_id": "b6", "admission": "cancelled",
                       "permanent_refusals": permanent, "refusal_reason": ""}),
    ]
    for name, fact in ack_inputs:
        add("ack", name, fact, ack_decision(fact))

    cursor_inputs = [
        ("empty", {"last_acked_seq": 0, "sequences": []}),
        ("dedupe_and_sort", {"last_acked_seq": 0, "sequences": [3, 1, 3, 2]}),
        ("skip_stale", {"last_acked_seq": 4, "sequences": [2, 4, 5, 6]}),
        ("all_stale", {"last_acked_seq": 9, "sequences": [1, 2, 9]}),
        ("single_replay", {"last_acked_seq": 0, "sequences": [7]}),
    ]
    for name, fact in cursor_inputs:
        add("cursor", name, fact, replay_cursor(fact))

    # 6. backoff
    backoff_inputs = [
        ("first_redial", {"attempt": 0}),
        ("second_redial", {"attempt": 1}),
        ("capped", {"attempt": 6}),
        ("dormant", {"attempt": 0, "dormant": True}),
        ("held_inside_cap", {"attempt": 1, "held": True, "hold_elapsed_ms": 1000}),
        ("held_past_cap", {"attempt": 1, "held": True, "hold_elapsed_ms": 60000}),
        ("custom_bounds", {"attempt": 2, "base_ms": 500, "max_ms": 1500,
                           "hold_max_ms": 8000, "held": True, "hold_elapsed_ms": 7000}),
    ]
    for name, fact in backoff_inputs:
        fact = {
            "attempt": 0, "base_ms": 0, "max_ms": 0, "dormant": False, "dormant_ms": 0,
            "held": False, "hold_elapsed_ms": 0, "hold_max_ms": 0, **fact,
        }
        add("backoff", name, fact, backoff_verdict(fact))

    # 7. fan-out / delivery
    telegram = [_identity("telegram", "bot-t")]
    discord = [_identity("discord", "bot-d")]
    target_inputs = [
        ("relay_plane", _target(platform="relay", chat_id="chat-1",
                                identities=[_identity("relay", "bot-r")],
                                attested=["chat-1"])),
        ("native_platform", _target(platform="telegram", chat_id="123",
                                    identities=telegram, fronted=["telegram"],
                                    native_platforms=["telegram"], attested=["123"])),
        ("route_unknown", _target(platform="discord", chat_id="c1", route_unknown=True)),
        ("empty_platform", _target(platform="", chat_id="c1")),
        ("wrong_bot_refused", _target(platform="discord", chat_id="c1",
                                      fronted=["discord"], attested=["c1"])),
        ("unattested", _target(platform="discord", chat_id="c1", identities=discord,
                               fronted=["discord"], attested=["other"])),
        ("telegram_handle", _target(platform="telegram", chat_id="@channel", identities=telegram,
                                    fronted=["telegram"], unresolved_telegram_handle=True)),
        ("unattested_thread", _target(platform="discord", chat_id="c1", thread_id="t9",
                                      identities=discord, fronted=["discord"],
                                      attested=["c1", "other:t9"])),
        ("attested_thread", _target(platform="discord", chat_id="c1", thread_id="t9",
                                    identities=discord, fronted=["discord"],
                                    attested=["c1", "c1:t9"])),
    ]
    for name, fact in target_inputs:
        add("target", name, fact, resolve_target(fact))

    delivery_facts = [
        ("receiving", {"platform": "discord", "intake_adapter": "relay@discord",
                       "owner_adapter": None, "restored": False,
                       "fronting_relay_adapter": None, "fronting_relay_platforms": []}),
        ("owner_after_restore", {"platform": "discord", "intake_adapter": None,
                                 "owner_adapter": "relay@discord", "restored": True,
                                 "fronting_relay_adapter": None,
                                 "fronting_relay_platforms": []}),
        ("fronting_relay", {"platform": "discord", "intake_adapter": None,
                            "owner_adapter": None, "restored": True,
                            "fronting_relay_adapter": "relay@default",
                            "fronting_relay_platforms": ["discord"]}),
        ("fronting_mismatch", {"platform": "slack", "intake_adapter": None,
                               "owner_adapter": None, "restored": True,
                               "fronting_relay_adapter": "relay@default",
                               "fronting_relay_platforms": ["discord"]}),
        ("live_beats_owner", {"platform": "discord", "intake_adapter": "relay@discord",
                              "owner_adapter": "relay@other", "restored": True,
                              "fronting_relay_adapter": None,
                              "fronting_relay_platforms": []}),
        ("no_provenance", {"platform": "discord", "intake_adapter": None,
                           "owner_adapter": None, "restored": True,
                           "fronting_relay_adapter": None,
                           "fronting_relay_platforms": []}),
    ]
    for name, fact in delivery_facts:
        add("delivery", name, fact, {"verdict": resolve_delivery(fact)})

    # 8. shutdown / settlement
    shutdown_inputs = [
        ("full_budget", {"budget_ms": 5000, "elapsed_ms": 0, "monitor_present": True,
                         "go_idle_available": True, "go_idle_timeout_ms": 0}),
        ("tight_budget", {"budget_ms": 3000, "elapsed_ms": 0, "monitor_present": True,
                          "go_idle_available": True, "go_idle_timeout_ms": 0}),
        ("no_monitor", {"budget_ms": 5000, "elapsed_ms": 0, "monitor_present": False,
                        "go_idle_available": True, "go_idle_timeout_ms": 0}),
        ("no_go_idle", {"budget_ms": 5000, "elapsed_ms": 0, "monitor_present": True,
                        "go_idle_available": False, "go_idle_timeout_ms": 0}),
        ("elapsed_eats_budget", {"budget_ms": 5000, "elapsed_ms": 4000,
                                 "monitor_present": True, "go_idle_available": True,
                                 "go_idle_timeout_ms": 0}),
        ("custom_idle_timeout", {"budget_ms": 5000, "elapsed_ms": 0,
                                 "monitor_present": True, "go_idle_available": True,
                                 "go_idle_timeout_ms": 500}),
    ]
    for name, fact in shutdown_inputs:
        add("shutdown", name, fact, shutdown_plan(fact))

    settle_inputs = [
        ("timeout", {"op": "send", "frame_sent": True, "timed_out": True}),
        ("reader_exit_send", {"op": "send", "frame_sent": True, "reader_exit": True}),
        ("reader_exit_media", {"op": "send_media", "frame_sent": True, "reader_exit": True}),
        ("closed", {"op": "send_media", "closed": True, "reader_exit": True}),
        ("not_connected", {"op": "send", "not_connected": True}),
        ("write_failed", {"op": "send", "frame_sent": False}),
        ("write_failed_after_send", {"op": "send", "frame_sent": True}),
    ]
    for name, fact in settle_inputs:
        fact = {"op": "", "frame_sent": False, "timed_out": False,
                "reader_exit": False, "closed": False, "not_connected": False, **fact}
        add("settle", name, fact, settle_outbound(fact))

    # 9. fail-closed profile gate
    gate_inputs = [
        ("admit", {"profile": "alpha", "bound_profile": "alpha",
                   "served_profiles": ["alpha"], "generation": 2,
                   "current_generation": 2, "multiplex": True}),
        ("unbound", {"profile": "", "bound_profile": "alpha",
                     "served_profiles": ["alpha"], "generation": 2,
                     "current_generation": 2, "multiplex": True}),
        ("unbound_scope", {"profile": "alpha", "bound_profile": "",
                           "served_profiles": ["alpha"], "generation": 2,
                           "current_generation": 2, "multiplex": True}),
        ("unknown_profile", {"profile": "beta", "bound_profile": "beta",
                             "served_profiles": ["alpha"], "generation": 2,
                             "current_generation": 2, "multiplex": True}),
        ("mismatch", {"profile": "beta", "bound_profile": "alpha",
                      "served_profiles": ["alpha", "beta"], "generation": 2,
                      "current_generation": 2, "multiplex": True}),
        ("stale_generation", {"profile": "alpha", "bound_profile": "alpha",
                              "served_profiles": ["alpha"], "generation": 1,
                              "current_generation": 2, "multiplex": True}),
        ("single_profile_empty", {"profile": "", "bound_profile": "",
                                  "served_profiles": [], "generation": 1,
                                  "current_generation": 0, "multiplex": False}),
        ("transport_runtime_difference", {"profile": "alpha", "bound_profile": "alpha",
                                          "served_profiles": ["ALPHA"], "generation": 3,
                                          "current_generation": 3, "multiplex": True}),
    ]
    for name, fact in gate_inputs:
        add("gate", name, fact, profile_gate(fact))

    # 10. bot relay deliver
    hex_id = "a" * 32
    bot_inputs = [
        ("deliver", {"id": hex_id, "profile": "alice",
                     "known_profiles": ["alice"], "runtime_available": True}),
        ("bad_id", {"id": "short", "profile": "alice",
                    "known_profiles": ["alice"], "runtime_available": True}),
        ("bad_handle", {"id": hex_id, "profile": "-bad",
                        "known_profiles": ["-bad"], "runtime_available": True}),
        ("unknown_profile", {"id": hex_id, "profile": "ghost",
                             "known_profiles": ["alice"], "runtime_available": True}),
        ("runtime_unavailable", {"id": hex_id, "profile": "alice",
                                 "known_profiles": ["alice"], "runtime_available": False}),
    ]
    for name, fact in bot_inputs:
        add("bot_relay", name, fact, bot_relay_deliver(fact))

    expected_counts = {
        "frame": 14, "token": 7, "auth_close": 10, "auth_dial": 3, "auth_upgrade": 4,
        "capability": 10, "hello": 3, "ingress": 8, "ack": 7, "cursor": 5,
        "backoff": 7, "target": 9, "delivery": 6, "shutdown": 6, "settle": 7,
        "gate": 8, "bot_relay": 5,
    }
    actual_counts = {key: len(value) for key, value in out.items()}
    assert actual_counts == expected_counts, (actual_counts, expected_counts)
    names = {(section, case["name"]) for section, cases_in in out.items() for case in cases_in}
    assert len(names) == sum(len(value) for value in out.values()), "duplicate case names"
    for section, cases_in in out.items():
        for case in cases_in:
            assert isinstance(case["expected"], (dict, list)), (section, case["name"])
    return out


def build() -> dict:
    return {
        "schema": {
            "sources": SOURCE_PATHS,
            "constants": CONST,
            "note": "Pure relay/WS-bridge decisions; no I/O, no token/secret emission.",
        },
        "cases": cases(),
    }


def main() -> None:
    OUT.write_text(json.dumps(build(), ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({sum(len(v) for v in cases().values())} cases)")


if __name__ == "__main__":
    main()
