"""Record deterministic PLATFORM ADAPTER ROUTING + AUTHZ decisions from pinned Python.

The Rust port (`rust/hermes_backend/src/gateway_adapters.rs`) is a pure decision
layer over injected facts. Every expected value here is computed by a Python
mirror of the REAL pinned helpers, and the mirror itself is pinned to the source
with ``ast`` asserts: if a decision constant or function name changes, this
generator refuses to run before any fixture is written.

Read sources (no network, no credentials, no user state, no live clients):

* ``gateway/platforms/base.py`` — sender authz, canonicalization, media routing.
* ``gateway/run_inbound.py::_hm_admit_event`` — ingress gate order.
* ``gateway/authz_mixin.py`` — allowlist coercion, principal authz, delivery bot.
* ``gateway/session_identity.py`` — identity resolution/restoration.
* ``gateway/relay/adapter.py`` — dedupe, capability negotiation, teardown.
* ``gateway/relay/ws_transport.py`` — outbound frame scope.
* ``gateway/status_scoped_locks.py`` — scoped token-lock release.
* ``gateway/platforms/api_server_profile_prefix.py`` — ``/p/<profile>/`` routing.
* ``gateway/platforms/api_server_run_idempotency.py`` — reservation outcomes.

Only the impure leaves are injected as facts (profiles_to_serve, secret reads,
lock probes, SQLite storage, sockets). The one real pure helper imported and
called directly is ``hermes_cli.profiles.normalize_profile_name``; the rest are
mirrored because importing ``gateway.platforms.base`` pulls optional YAML/proxy
dependencies that are not guaranteed in the fixture environment.

Run with the pinned test python:
  <test python> migration/gen_gateway_adapters_fixtures.py
"""

from __future__ import annotations

import ast
import json
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

# NOTE: `fixtures/gateway_adapters.json` is already owned by the generated
# contract mirror (`migration/gen_gateway_adapters.py`). This decision core uses
# its own fixture name so that mirror and its freshness test stay untouched.
OUT = _REPO / "migration" / "fixtures" / "gateway_adapters_routing.json"

# --------------------------------------------------------------------------- #
# AST freshness guard — pin the exact decision points this core models.
# Each entry is (source path, required string literals / names). A missing pin
# means the Python source drifted and the mirror must be reviewed before the
# fixtures are regenerated.
# --------------------------------------------------------------------------- #
_PINS: dict[str, tuple[str, ...]] = {
    "gateway/platforms/base.py": (
        "_is_sender_authorized", "_canonicalize", "_drop_unresolved",
        "_session_key_profile", "should_send_media_as_audio", "telegram",
        ".ogg", ".opus", ".mp3", ".m4a", ".flac", ".m2a", ".wav",
    ),
    "gateway/run_inbound.py": (
        "_hm_admit_event", "profile_route_rejected", "_fifo_only",
        "_startup_restore_in_progress", "_hermes_startup_restore_replay",
        "_is_user_authorized_for_source", "_admit_bot_message_for_source",
        "_admit_bot_chain", "_hm_pre_gateway_dispatch_hook",
    ),
    "gateway/authz_mixin.py": (
        "_principal_authorized", "_coerce_allow_set", "_allows", "_env_truthy",
        "GATEWAY_ALLOW_ALL_USERS", "_GROUP_CHAT_TYPES", "_GROUP_FORUM_TYPES",
        "true", "1", "yes", "authorization_is_upstream", "role_authorized",
        "enforces_own_access_policy", "allow_bots_env",
    ),
    "gateway/session_identity.py": (
        "resolve_identity", "restore_identity", "IdentityUnresolved",
        "transport_profile", "runtime_profile", "transport_inferred",
    ),
    "gateway/relay/adapter.py": (
        "_inbound_dedupe_key", "_SEEN_INBOUND_MAX", "512", "_on_inbound",
        "CancelledError", "descriptor_for_platform", "supported_ops", "draft",
        "stream_is_message_for_chat", "slack", "_coerce_flag",
    ),
    "gateway/relay/ws_transport.py": ("_event_from_wire",),
    "gateway/status_scoped_locks.py": (
        "release_scoped_lock", "start_time", "pidns",
    ),
    "gateway/platforms/api_server_profile_prefix.py": (
        "resolve_request_profile", "_prefix_profile", "_handle_is_free",
        "DEFAULT_PROFILE_HANDLE", "hermes", "profile_unknown",
        "Unknown or unconfigured profile", "profile_not_served",
        "multiplex_profiles", "profiles_to_serve",
    ),
    "gateway/platforms/api_server_run_idempotency.py": (
        "_CLOSED_FINGERPRINT", "closed", "reused", "conflict", "created",
        "fingerprint", "scope",
    ),
}


def _ast_tokens(rel: str) -> set[str]:
    """String constants + identifiers/attributes present in one parsed source."""
    tree = ast.parse((_REPO / rel).read_text(encoding="utf-8"))
    tokens: set[str] = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Constant) and isinstance(node.value, str):
            tokens.add(node.value)
        elif isinstance(node, ast.Constant) and isinstance(node.value, (int, float)) \
                and not isinstance(node.value, bool):
            tokens.add(str(node.value))
        elif isinstance(node, ast.Name):
            tokens.add(node.id)
        elif isinstance(node, ast.Attribute):
            tokens.add(node.attr)
        elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
            tokens.add(node.name)
    return tokens


def assert_source_pins() -> None:
    """Fail loudly before writing anything if a pinned decision point drifted."""
    for rel, required in _PINS.items():
        tokens = _ast_tokens(rel)
        missing = [pin for pin in required if pin not in tokens]
        if missing:
            raise AssertionError(f"{rel} no longer contains pinned tokens: {missing}")


# --------------------------------------------------------------------------- #
# Real pure helper (the only import that is safe in the fixture environment).
# --------------------------------------------------------------------------- #
try:  # pragma: no cover - exercised by the freshness test on a full checkout
    from hermes_cli.profiles import normalize_profile_name as _real_normalize
except Exception:  # pragma: no cover - keep the generator runnable standalone
    _real_normalize = None


def normalize(name: str) -> str | None:
    """Rust `normalize_profile_name`: trim, `default` case-insensitive, else lower."""
    stripped = name.strip()
    if not stripped:
        return None
    if _real_normalize is not None:
        return _real_normalize(stripped)
    return "default" if stripped.casefold() == "default" else stripped.lower()


# --------------------------------------------------------------------------- #
# Python mirror of the Rust decision core (each function mirrors one Rust fn).
# --------------------------------------------------------------------------- #
AUTHZ_TRUTHY = frozenset({"true", "1", "yes"})          # authz_mixin._TRUTHY
FLAG_TRUTHY = frozenset({"1", "true", "yes", "on"})    # relay.adapter._TRUTHY
DEFAULT_HANDLE = "hermes"
CLOSED_FINGERPRINT = "closed"
TELEGRAM_AUDIO_ATTACHMENT_EXTS = frozenset({".mp3", ".m4a"})
AUDIO_EXTS = frozenset({".ogg", ".opus", ".mp3", ".m2a", ".wav", ".m4a", ".flac"})
LEN_UNITS = frozenset({"chars", "utf16"})


def authz_truthy(value: str | None) -> bool:
    return value is not None and value.strip().lower() in AUTHZ_TRUTHY


def coerce_flag(raw: str | None, default: bool) -> bool:
    return default if raw is None else raw.strip().lower() in FLAG_TRUTHY


def coerce_allow_set(raw: list[str]) -> list[str]:
    return sorted({entry.strip() for entry in raw if entry.strip()})


def allows(allowed: list[str], candidate: str) -> bool:
    return bool(candidate) and ("*" in allowed or candidate in allowed)


# -- adapter selection ------------------------------------------------------ #
def select_adapter(facts: dict[str, Any]) -> dict[str, Any]:
    target = normalize(facts["target_profile"])
    if target is None:
        return {"verdict": "unbound_scope", "name": None}
    candidates = sorted(
        facts["candidates"],
        key=lambda c: (c["name"], c["platform"], c["transport"], c["owner_profile"]),
    )
    foreign = no_credential = scope_mismatch = transport_mismatch = False
    for c in candidates:
        if c["platform"] != facts["platform"]:
            continue
        if c["transport"] != facts["transport"]:
            transport_mismatch = True
            continue
        if c["foreign"]:
            foreign = True
            continue
        if normalize(c["owner_profile"]) != target:
            scope_mismatch = True
            continue
        if not c["credential_present"]:
            no_credential = True
            continue
        return {"verdict": "selected", "name": c["name"]}
    verdict = (
        "foreign_adapter" if foreign else
        "no_credential" if no_credential else
        "unbound_scope" if scope_mismatch else
        "transport_mismatch" if transport_mismatch else
        "unknown_platform"
    )
    return {"verdict": verdict, "name": None}


# -- ingress admission ----------------------------------------------------- #
def principal_authorized(f: dict[str, Any]) -> bool:
    if f["delivered_via_upstream_relay"] or f["authorization_is_upstream"]:
        return True
    chat_type = f["chat_type"].strip().lower()
    is_group = chat_type in {"group", "forum", ""}
    if is_group and f["chat_id"] and allows(coerce_allow_set(f["group_allowed_chats"]), f["chat_id"]):
        return True
    allow_bots = f["allow_bots_mode"].strip().lower()
    if f["is_bot"] and allow_bots in {"mentions", "all"}:
        return True
    if not f["user_id_present"] or not f["user_id"]:
        return False
    if f["platform_allow_all"] or f["role_authorized"] or f["pairing_approved"]:
        return True
    allowed = sorted(set(
        coerce_allow_set(f["platform_allowed_users"])
        + coerce_allow_set(f["group_allowed_users"])
        + coerce_allow_set(f["global_allowed_users"])
    ))
    if allowed:
        return "*" in allowed or f["user_id"] in allowed
    if f["own_policy_verdict"] is not None:
        return f["own_policy_verdict"]
    if allows(coerce_allow_set(f["adapter_extra_allow"]), f["user_id"]):
        return True
    return f["global_allow_all"]


def admit_inbound(f: dict[str, Any]) -> dict[str, Any]:
    def drop(verdict: str) -> dict[str, Any]:
        return {"verdict": verdict, "is_internal": False, "authorized": False}

    if f["profile_route_rejected"]:
        return drop("dropped_rejected_route")
    if not f["internal"] and f["slack_ignored_channel"]:
        return drop("dropped_ignored_channel")
    if not f["internal"] and f["startup_restore_in_progress"] and not f["startup_restore_replay"]:
        return drop("queued_startup_restore")
    if f["internal"]:
        return {"verdict": "admitted", "is_internal": True, "authorized": True}
    if f["fifo_only"]:
        return {"verdict": "admitted", "is_internal": False, "authorized": True}
    if f["pre_gateway_dispatch_dropped"]:
        return drop("dropped_by_hook")
    authorized = principal_authorized(f)
    if not authorized:
        return drop("dropped_unauthorized")
    if f["is_bot"] and (not f["bot_loop_admitted"] or f["bot_loop_blocked"]):
        return {"verdict": "dropped_bot_loop", "is_internal": False, "authorized": True}
    return {"verdict": "admitted", "is_internal": False, "authorized": True}


# -- profile prefix -------------------------------------------------------- #
def resolve_prefix(f: dict[str, Any]) -> dict[str, Any]:
    profile = normalize(f["prefix"])
    if profile is None:
        return {"verdict": "no_prefix", "profile": None}
    alias = profile == DEFAULT_HANDLE
    rejected = "rejected_not_served" if alias and not f["handle_is_free"] else "rejected_unknown"

    def result(verdict: str, name: str | None) -> dict[str, Any]:
        return {"verdict": verdict, "profile": name}

    if not f["multiplex"]:
        served = f["prefix_names_served_profile"] or (
            alias and f["default_is_own_profile"] and f["handle_is_free"]
        )
        return result("serve_default", "default") if served else result(rejected, None)
    served_names = [name for entry in f["served_profiles"] if (name := normalize(entry))]
    if profile in served_names:
        return result("serve_named", profile)
    if alias and f["handle_is_free"] and "default" in served_names:
        return result("serve_default", "default")
    return result(rejected, None)


# -- dedupe ---------------------------------------------------------------- #
def inbound_dedupe_key(f: dict[str, Any]) -> str | None:
    if f["native_admission"] or not f["message_id"] or not f["chat_id"]:
        return None
    return f"{f['platform']}:{f['chat_id']}:{f['message_id']}"


def reservation_outcome(f: dict[str, Any]) -> str:
    existing = f["existing_fingerprint"]
    if existing is None:
        return "created"
    if existing == CLOSED_FINGERPRINT:
        return "conflict"
    if existing == f["request_fingerprint"]:
        return "reused"
    return "conflict"


def decide_dedupe(f: dict[str, Any]) -> dict[str, Any]:
    key = inbound_dedupe_key(f)
    if key is None:
        verdict = "no_key"
    elif key in f["seen_keys"]:
        verdict = "duplicate"
    else:
        verdict = "admitted_key"
    return {
        "verdict": verdict,
        "key": key,
        "reservation": reservation_outcome(f),
        "claim_released": bool(f["teardown_cancelled"] and key is not None),
    }


# -- outbound target ------------------------------------------------------- #
def resolve_outbound_target(f: dict[str, Any]) -> dict[str, Any]:
    def result(verdict: str, profile: str | None) -> dict[str, Any]:
        return {"verdict": verdict, "target_profile": profile}

    runtime = normalize(f["runtime_profile"])
    if runtime is None:
        return result("unbound_scope", None)
    served = [name for entry in f["served_profiles"] if (name := normalize(entry))]
    if runtime not in served:
        return result("unserved_profile", None)
    live = normalize(f["live_transport_profile"]) if f["live_transport_profile"] else None
    if live is not None:
        return result("receiving_bot", live)
    restored = normalize(f["restored_transport_profile"]) if f["restored_transport_profile"] else None
    owners = sorted({name for entry in f["owners_for_platform_runtime"] if (name := normalize(entry))})
    owner = owners[0] if len(owners) == 1 and f["owner_connected"] else None
    if restored is not None:
        if owner == restored:
            return result("unique_owner", restored)
        if f["fronting_relay"]:
            return result("fronting_relay", "relay")
        return result("no_delivery", None)
    if owner is not None:
        return result("unique_owner", owner)
    if f["fronting_relay"]:
        return result("fronting_relay", "relay")
    return result("no_delivery", None)


# -- token lock / rate limit ----------------------------------------------- #
def decide_token_lock(f: dict[str, Any]) -> dict[str, Any]:
    requester = normalize(f["requesting_profile"])
    if requester is None:
        token = "unbound_scope"
    else:
        holder = normalize(f["lock_holder_profile"]) if f["lock_holder_profile"] else None
        if holder is None:
            token = "lock_acquired"
        elif holder == requester and (f["is_reconnect"] or f["holder_pid_alive"]):
            token = "lock_acquired"
        elif not f["holder_pid_alive"] or not f["holder_start_time_matches"]:
            token = "stale_lock_recovered"
        else:
            token = "lock_held_by_other_profile"
    if f["chat_cooling_down"]:
        rate = "cooling_down"
    elif not f["bot_loop_admitted"]:
        rate = "tripped"
    else:
        rate = "allowed"
    return {"token_lock": token, "rate_limit": rate}


# -- media capability ------------------------------------------------------ #
def should_send_media_as_audio(f: dict[str, Any]) -> bool:
    ext = f["ext"].strip().lower()
    if ext not in AUDIO_EXTS:
        return False
    if f["platform"] != "telegram":
        return True
    return f["is_voice"] or ext in TELEGRAM_AUDIO_ATTACHMENT_EXTS


def decide_media_capability(f: dict[str, Any]) -> dict[str, Any]:
    if not should_send_media_as_audio(f):
        audio = "document"
    elif f["platform"] == "telegram" and f["is_voice"]:
        audio = "voice_sender"
    else:
        audio = "audio_sender"
    chat_platform = f["chat_platform"] if f["chat_platform"] is not None else f["platform"]
    len_unit = f["len_unit"] if f["len_unit"] in LEN_UNITS else "chars"
    return {
        "audio_route": audio,
        "len_unit": len_unit,
        "max_message_length": f["max_message_length"],
        "stream_is_message": chat_platform == "slack",
        "supports_draft_streaming": bool(
            f["supports_draft_streaming"]
            and "draft" in f["supported_ops"]
            and not f["slack_unfurl_forced"]
        ),
        "fresh_final": bool(f["slack_unfurl_forced"] and f["final_has_url"]),
    }


# -- shutdown / reconnect -------------------------------------------------- #
def decide_shutdown(f: dict[str, Any]) -> dict[str, Any]:
    if f["teardown_cancelled_mid_frame"]:
        verdict = "claim_refunded"
    elif f["disconnect_called"]:
        verdict = "disconnected"
    elif f["go_dormant"]:
        verdict = "dormant"
    elif f["redial_held"]:
        verdict = "redial_held"
    elif f["is_reconnect"] and f["transport_supports_reconnect"]:
        verdict = "reconnect_accepted"
    else:
        verdict = "fresh_transport_required"
    return {
        "verdict": verdict,
        "refund_dedupe_claim": bool(f["teardown_cancelled_mid_frame"] and f["dedupe_key_present"]),
        "release_scoped_lock": f["disconnect_called"],
    }


# --------------------------------------------------------------------------- #
# Case assembly — every bundle is present in every case; only overrides vary.
# --------------------------------------------------------------------------- #
_SELECTION_DEFAULT: dict[str, Any] = {
    "platform": "", "transport": "", "target_profile": "", "candidates": [],
}
_INGRESS_DEFAULT: dict[str, Any] = {
    "profile_route_rejected": False, "internal": False, "fifo_only": False,
    "slack_ignored_channel": False, "startup_restore_in_progress": False,
    "startup_restore_replay": False, "pre_gateway_dispatch_dropped": False,
    "user_id_present": False, "user_id": "", "is_bot": False,
    "chat_type": "", "chat_id": "", "delivered_via_upstream_relay": False,
    "authorization_is_upstream": False, "role_authorized": False,
    "pairing_approved": False, "platform_allow_all": False,
    "global_allow_all": False, "platform_allowed_users": [],
    "group_allowed_users": [], "global_allowed_users": [],
    "group_allowed_chats": [], "adapter_extra_allow": [],
    "own_policy_verdict": None, "allow_bots_mode": "none",
    "bot_loop_admitted": True, "bot_loop_blocked": False,
}
_PREFIX_DEFAULT: dict[str, Any] = {
    "prefix": "", "multiplex": True, "served_profiles": [],
    "prefix_names_served_profile": False, "default_is_own_profile": False,
    "handle_is_free": True,
}
_DEDUPE_DEFAULT: dict[str, Any] = {
    "platform": "", "chat_id": "", "message_id": "", "native_admission": False,
    "seen_keys": [], "existing_fingerprint": None, "request_fingerprint": "",
    "teardown_cancelled": False,
}
_OUTBOUND_DEFAULT: dict[str, Any] = {
    "runtime_profile": "", "live_transport_profile": None,
    "restored_transport_profile": None, "owners_for_platform_runtime": [],
    "owner_connected": False, "fronting_relay": False, "served_profiles": [],
}
_TOKEN_DEFAULT: dict[str, Any] = {
    "requesting_profile": "", "lock_holder_profile": None,
    "holder_pid_alive": False, "holder_start_time_matches": False,
    "is_reconnect": False, "bot_loop_admitted": True, "chat_cooling_down": False,
}
_MEDIA_DEFAULT: dict[str, Any] = {
    "platform": "", "ext": "", "is_voice": False, "max_message_length": 0,
    "len_unit": "chars", "supports_draft_streaming": False,
    "supported_ops": [], "chat_platform": None, "slack_unfurl_forced": False,
    "final_has_url": False,
}
_SHUTDOWN_DEFAULT: dict[str, Any] = {
    "is_reconnect": False, "transport_supports_reconnect": False,
    "teardown_cancelled_mid_frame": False, "dedupe_key_present": False,
    "go_dormant": False, "redial_held": False, "disconnect_called": False,
}

_DEFAULTS = {
    "selection": _SELECTION_DEFAULT, "ingress": _INGRESS_DEFAULT,
    "prefix": _PREFIX_DEFAULT, "dedupe": _DEDUPE_DEFAULT,
    "outbound": _OUTBOUND_DEFAULT, "token_lock": _TOKEN_DEFAULT,
    "media": _MEDIA_DEFAULT, "shutdown": _SHUTDOWN_DEFAULT,
}
_MIRRORS = {
    "selection": select_adapter, "ingress": admit_inbound,
    "prefix": resolve_prefix, "dedupe": decide_dedupe,
    "outbound": resolve_outbound_target, "token_lock": decide_token_lock,
    "media": decide_media_capability, "shutdown": decide_shutdown,
}


def _candidate(
    name: str, platform: str, transport: str, *, credential: bool = True,
    foreign: bool = False, owner: str = "default",
) -> dict[str, Any]:
    return {
        "name": name, "platform": platform, "transport": transport,
        "credential_present": credential, "foreign": foreign, "owner_profile": owner,
    }


def _case(name: str, **bundles: dict[str, Any]) -> dict[str, Any]:
    """Build one case: merge per-bundle overrides onto the defaults, replay all decisions."""
    facts = {key: dict(_DEFAULTS[key]) | bundles.get(key, {}) for key in _DEFAULTS}
    expected = {key: _MIRRORS[key](facts[key]) for key in _DEFAULTS}
    return {"kind": "adapters", "name": name, "facts": facts, "expected": expected}


def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = []

    # -- adapter selection -------------------------------------------------- #
    valid = _candidate("telegram", "telegram", "http")
    cases.append(_case(
        "ga_sel_ok", selection={"platform": "telegram", "transport": "http",
                                "target_profile": "default", "candidates": [valid]},
    ))
    cases.append(_case(
        "ga_sel_no_credential", selection={"platform": "telegram", "transport": "http",
            "target_profile": "default", "candidates": [_candidate("telegram", "telegram", "http", credential=False)]},
    ))
    cases.append(_case(
        "ga_sel_foreign", selection={"platform": "telegram", "transport": "http",
            "target_profile": "default", "candidates": [_candidate("telegram", "telegram", "http", foreign=True)]},
    ))
    cases.append(_case(
        "ga_sel_unbound_scope", selection={"platform": "telegram", "transport": "http",
            "candidates": [valid]},
    ))
    cases.append(_case(
        "ga_sel_cross_profile", selection={"platform": "telegram", "transport": "http",
            "target_profile": "default", "candidates": [_candidate("telegram", "telegram", "http", owner="alice")]},
    ))
    cases.append(_case(
        "ga_sel_transport_mismatch", selection={"platform": "telegram", "transport": "websocket",
            "target_profile": "default", "candidates": [valid]},
    ))
    cases.append(_case(
        "ga_sel_unknown_platform", selection={"platform": "carrier_pigeon", "transport": "http",
            "target_profile": "default", "candidates": [valid]},
    ))
    cases.append(_case(
        "ga_sel_deterministic_order", selection={"platform": "telegram", "transport": "http",
            "target_profile": "default", "candidates": [
                _candidate("zulegram", "telegram", "http"),
                _candidate("atelegram", "telegram", "http"),
            ]},
    ))

    # -- ingress admission -------------------------------------------------- #
    cases.append(_case("ga_ing_internal_bypass", ingress={"internal": True, "slack_ignored_channel": True}))
    cases.append(_case("ga_ing_rejected_route_wins", ingress={
        "internal": True, "profile_route_rejected": True}))
    cases.append(_case("ga_ing_ignored_channel", ingress={"slack_ignored_channel": True}))
    cases.append(_case("ga_ing_startup_restore", ingress={"startup_restore_in_progress": True}))
    cases.append(_case("ga_ing_startup_replay", ingress={
        "startup_restore_in_progress": True, "startup_restore_replay": True,
        "user_id_present": True, "user_id": "u1", "platform_allow_all": True}))
    cases.append(_case("ga_ing_hook_drop", ingress={"pre_gateway_dispatch_dropped": True}))
    cases.append(_case("ga_ing_no_user", ingress={"user_id_present": False}))
    cases.append(_case("ga_ing_allowlist_hit", ingress={
        "user_id_present": True, "user_id": "u1", "platform_allowed_users": [" u2 ", "u1"]}))
    cases.append(_case("ga_ing_wildcard", ingress={
        "user_id_present": True, "user_id": "anyone", "global_allowed_users": ["*"]}))
    cases.append(_case("ga_ing_upstream_delegation", ingress={
        "delivered_via_upstream_relay": True}))
    cases.append(_case("ga_ing_group_chat_allowlist", ingress={
        "chat_type": "group", "chat_id": "C1", "group_allowed_chats": ["C1"]}))
    cases.append(_case("ga_ing_allow_bots", ingress={
        "is_bot": True, "allow_bots_mode": "mentions"}))
    cases.append(_case("ga_ing_role_authorized", ingress={
        "user_id_present": True, "user_id": "u1", "role_authorized": True}))
    cases.append(_case("ga_ing_pairing_approved", ingress={
        "user_id_present": True, "user_id": "u1", "pairing_approved": True}))
    cases.append(_case("ga_ing_own_policy", ingress={
        "user_id_present": True, "user_id": "u1", "own_policy_verdict": False,
        "global_allow_all": True}))
    cases.append(_case("ga_ing_bot_loop_trip", ingress={
        "user_id_present": True, "user_id": "u1", "platform_allow_all": True,
        "is_bot": True, "bot_loop_admitted": False}))
    cases.append(_case("ga_ing_bot_loop_cooldown", ingress={
        "user_id_present": True, "user_id": "u1", "platform_allow_all": True,
        "is_bot": True, "bot_loop_blocked": True}))
    cases.append(_case("ga_ing_global_allow_all", ingress={
        "user_id_present": True, "user_id": "u1", "global_allow_all": True}))

    # -- profile prefix ----------------------------------------------------- #
    cases.append(_case("ga_pre_none", prefix={}))
    cases.append(_case("ga_pre_single_own", prefix={
        "prefix": "default", "multiplex": False, "default_is_own_profile": True}))
    cases.append(_case("ga_pre_single_foreign", prefix={
        "prefix": "bob", "multiplex": False}))
    cases.append(_case("ga_pre_handle_free", prefix={
        "prefix": "hermes", "served_profiles": ["default"]}))
    cases.append(_case("ga_pre_handle_taken", prefix={
        "prefix": "hermes", "served_profiles": ["default"], "handle_is_free": False}))
    cases.append(_case("ga_pre_mux_named", prefix={
        "prefix": "alice", "served_profiles": ["default", "alice"]}))
    cases.append(_case("ga_pre_mux_unknown", prefix={
        "prefix": "carol", "served_profiles": ["default", "alice"]}))
    cases.append(_case("ga_pre_case_insensitive", prefix={
        "prefix": "  Alice  ", "served_profiles": ["default", "alice"]}))

    # -- dedupe / idempotency ----------------------------------------------- #
    cases.append(_case("ga_ded_native_no_key", dedupe={
        "platform": "discord", "chat_id": "C1", "message_id": "m1", "native_admission": True}))
    cases.append(_case("ga_ded_no_message_id", dedupe={"platform": "discord", "chat_id": "C1"}))
    cases.append(_case("ga_ded_duplicate", dedupe={
        "platform": "discord", "chat_id": "C1", "message_id": "m1",
        "seen_keys": ["discord:C1:m1"]}))
    cases.append(_case("ga_ded_admitted_refund", dedupe={
        "platform": "discord", "chat_id": "C1", "message_id": "m1",
        "teardown_cancelled": True}))
    cases.append(_case("ga_ded_reservation_created", dedupe={"request_fingerprint": "fp1"}))
    cases.append(_case("ga_ded_reservation_reused", dedupe={
        "request_fingerprint": "fp1", "existing_fingerprint": "fp1"}))
    cases.append(_case("ga_ded_reservation_closed", dedupe={
        "request_fingerprint": "fp1", "existing_fingerprint": "closed"}))
    cases.append(_case("ga_ded_reservation_conflict", dedupe={
        "request_fingerprint": "fp1", "existing_fingerprint": "fp2"}))

    # -- outbound target ---------------------------------------------------- #
    cases.append(_case("ga_out_live_receiving", outbound={
        "runtime_profile": "alice", "live_transport_profile": "default",
        "served_profiles": ["default", "alice"]}))
    cases.append(_case("ga_out_restored_owner", outbound={
        "runtime_profile": "alice", "restored_transport_profile": "alice",
        "owners_for_platform_runtime": ["alice"], "owner_connected": True,
        "served_profiles": ["default", "alice"]}))
    cases.append(_case("ga_out_restored_relay", outbound={
        "runtime_profile": "alice", "restored_transport_profile": "alice",
        "fronting_relay": True, "served_profiles": ["default", "alice"]}))
    cases.append(_case("ga_out_no_delivery", outbound={
        "runtime_profile": "alice", "served_profiles": ["default", "alice"]}))
    cases.append(_case("ga_out_disconnected_owner", outbound={
        "runtime_profile": "alice", "owners_for_platform_runtime": ["alice"],
        "owner_connected": False, "served_profiles": ["default", "alice"]}))
    cases.append(_case("ga_out_unserved", outbound={
        "runtime_profile": "bob", "served_profiles": ["default", "alice"]}))
    cases.append(_case("ga_out_unbound", outbound={"served_profiles": ["default"]}))

    # -- token lock / rate limit -------------------------------------------- #
    cases.append(_case("ga_tok_acquired", token_lock={"requesting_profile": "default"}))
    cases.append(_case("ga_tok_other_profile", token_lock={
        "requesting_profile": "alice", "lock_holder_profile": "default",
        "holder_pid_alive": True, "holder_start_time_matches": True}))
    cases.append(_case("ga_tok_stale", token_lock={
        "requesting_profile": "alice", "lock_holder_profile": "default",
        "holder_pid_alive": False, "holder_start_time_matches": True}))
    cases.append(_case("ga_tok_reconnect_same", token_lock={
        "requesting_profile": "default", "lock_holder_profile": "default",
        "holder_pid_alive": True, "holder_start_time_matches": True, "is_reconnect": True}))
    cases.append(_case("ga_tok_unbound", token_lock={"lock_holder_profile": "default"}))
    cases.append(_case("ga_rate_tripped", token_lock={
        "requesting_profile": "default", "bot_loop_admitted": False}))
    cases.append(_case("ga_rate_cooldown", token_lock={
        "requesting_profile": "default", "chat_cooling_down": True,
        "bot_loop_admitted": False}))

    # -- media capability --------------------------------------------------- #
    cases.append(_case("ga_media_discord_ogg", media={"platform": "discord", "ext": ".OGG",
                                                     "max_message_length": 2000}))
    cases.append(_case("ga_media_telegram_ogg_doc", media={"platform": "telegram", "ext": ".ogg"}))
    cases.append(_case("ga_media_telegram_ogg_voice", media={
        "platform": "telegram", "ext": ".ogg", "is_voice": True}))
    cases.append(_case("ga_media_telegram_mp3", media={"platform": "telegram", "ext": ".mp3"}))
    cases.append(_case("ga_media_no_audio", media={"platform": "discord", "ext": ".png"}))
    cases.append(_case("ga_media_stream_native", media={
        "platform": "relay", "ext": ".txt", "chat_platform": "slack",
        "max_message_length": 39000, "len_unit": "chars",
        "supports_draft_streaming": True, "supported_ops": ["draft", "final"]}))
    cases.append(_case("ga_media_stream_no_draft_op", media={
        "platform": "relay", "supports_draft_streaming": True, "supported_ops": []}))
    cases.append(_case("ga_media_fresh_final", media={
        "platform": "slack", "chat_platform": "slack", "slack_unfurl_forced": True,
        "final_has_url": True, "supports_draft_streaming": True, "supported_ops": ["draft"]}))
    cases.append(_case("ga_media_utf16", media={
        "platform": "telegram", "ext": ".mp3", "len_unit": "utf16", "max_message_length": 4096}))

    # -- shutdown / reconnect ----------------------------------------------- #
    cases.append(_case("ga_shut_reconnect", shutdown={
        "is_reconnect": True, "transport_supports_reconnect": True}))
    cases.append(_case("ga_shut_fresh_transport", shutdown={"is_reconnect": True}))
    cases.append(_case("ga_shut_claim_refunded", shutdown={
        "teardown_cancelled_mid_frame": True, "dedupe_key_present": True}))
    cases.append(_case("ga_shut_dormant", shutdown={"go_dormant": True}))
    cases.append(_case("ga_shut_redial_held", shutdown={"redial_held": True}))
    cases.append(_case("ga_shut_disconnect", shutdown={
        "disconnect_called": True, "redial_held": True}))

    return cases


def main() -> None:
    assert_source_pins()
    cases = build_cases()
    assert len(cases) == 71, len(cases)
    assert len({case["name"] for case in cases}) == len(cases), "duplicate case names"
    assert all(case["kind"] == "adapters" for case in cases)
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8", newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
