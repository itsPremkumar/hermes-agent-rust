"""Record the F10 gateway-rooms decision contract from the real Python/TS sources.

This is a **read-only** generator. It never opens a socket, spawns a server, reads a
config file, reads the clock or opens a transcript: every case is built from
injected facts. Two guards keep it honest:

* AST probes parse the first-party sources and assert the exact literals and rules
  this core mirrors (the 16 KiB tail and snapshot field tuple, the exact "Bot Chat"
  title and adopt-before-mint rules, exact-owner + durable-lineage subagent
  visibility, exact transport/generation steering authority, the mention regex,
  roster bounds, target digests, and the AGENTS.md invariants). Drift fails
  generation loudly.
* A Python mirror re-derives every verdict with stdlib ``re``/``json``. The Rust
  port ``rust/hermes_backend/src/gateway_rooms.rs`` independently implements the
  same rules; ``rust/hermes_backend/tests/gateway_rooms_parity.rs`` replays them
  and ``migration/test_gateway_rooms_parity.py`` is the freshness guard.

Run with the pinned test python:
  <test python> migration/gen_gateway_rooms_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]

OUT = _REPO / "migration" / "fixtures" / "gateway_rooms.json"

# ── Pinned constants (AST-asserted below) ────────────────────────────────────
SUBAGENT_TAIL_BYTES = 16384
SUBAGENT_SNAPSHOT_FIELDS = [
    "subagent_id", "parent_id", "depth", "goal", "delegation_id", "model",
    "started_at", "status", "tool_count", "last_tool", "accepting_steer",
]
CANONICAL_CHAT_TITLE = "Bot Chat"
PROFILE_SESSION_LIST_LIMIT = 200
SCHEDULED_POST_PREFIX = "cron:"
SCHEDULED_NOTICE_PREFIX = "cron-notice:"
MIN_DISCUSSION_MEMBERS = 2
MAX_DISCUSSION_MEMBERS = 6
CAPABILITY_DIGEST_HEX_LEN = 64
RESERVED_MENTION_HANDLES = ["all", "everyone"]
ERR_INVALID_PARAMS = 4000
ERR_NO_AUTHORITY = 4001

_MENTION_RE = re.compile(r"@([A-Za-z0-9][A-Za-z0-9._:-]*)", re.IGNORECASE)


# --------------------------------------------------------------------------- #
# AST probes into the first-party Python (drift-catching for literals/rules)
# --------------------------------------------------------------------------- #
def _tree(rel: str) -> ast.Module:
    return ast.parse((_REPO / rel).read_text(encoding="utf-8"))


def _source(rel: str) -> str:
    return (_REPO / rel).read_text(encoding="utf-8")


def _constants(tree: ast.Module) -> dict[str, Any]:
    found: dict[str, Any] = {}
    for node in tree.body:
        if not isinstance(node, (ast.Assign, ast.AnnAssign)):
            continue
        targets = node.targets if isinstance(node, ast.Assign) else [node.target]
        value = node.value
        if value is None:
            continue
        try:
            literal = ast.literal_eval(value)
        except (ValueError, TypeError, SyntaxError):
            continue
        for target in targets:
            if isinstance(target, ast.Name):
                found[target.id] = literal
    return found


def _verify_python_contract() -> None:
    """Pin every Python/TS fact this core relies on. Drift fails generation."""
    methods = _constants(_tree("tui_gateway/methods_subagents.py"))
    assert methods["_SUBAGENT_TAIL_BYTES"] == SUBAGENT_TAIL_BYTES
    assert list(methods["_SUBAGENT_SNAPSHOT_FIELDS"]) == SUBAGENT_SNAPSHOT_FIELDS
    methods_src = _source("tui_gateway/methods_subagents.py")
    for snippet in (
        "def _owned_subagent_records(",
        "def _visible_subagent_records(",
        "or _owns_subagent_record(r, agent)",
        '"delegations": _failed_delegations(session_id, owner)',
        "stream.seek(max(0, size - _SUBAGENT_TAIL_BYTES))",
        "truncated\": size > _SUBAGENT_TAIL_BYTES",
        "session not found or not owned by this transport",
    ):
        assert snippet in methods_src, f"methods_subagents.py drifted: {snippet}"

    delegate_src = _source("tools/delegate_tool_registry.py")
    for snippet in (
        "def _subagent_transport_matches(",
        "def _owns_subagent_record(",
        "durable lineage — the record's immediate or retained ancestor owner",
        "ancestor_owner_session_ids",
        "owner_agent_session_id",
        "accepting_steer",
        "steer_subagent(",
        "Steering text queued",
        "missed_steer",
        "_PRIVATE_RECORD_KEYS = frozenset(",
    ):
        assert snippet in delegate_src, f"delegate_tool_registry.py drifted: {snippet}"

    server_src = _source("tui_gateway/server.py")
    for snippet in (
        "def _current_session_steer_authority(",
        "_session_transport_contains(session, transport)",
        "expected_session is not None and session is not expected_session",
    ):
        assert snippet in server_src, f"server.py drifted: {snippet}"

    context = _constants(_tree("gateway/hosted_room_context.py"))
    assert context["SCHEDULED_POST_PREFIX"] == SCHEDULED_POST_PREFIX
    assert context["SCHEDULED_NOTICE_PREFIX"] == SCHEDULED_NOTICE_PREFIX

    discussion = _constants(_tree("gateway/hosted_room_discussion.py"))
    assert discussion["MIN_DISCUSSION_MEMBERS"] == MIN_DISCUSSION_MEMBERS
    assert discussion["MAX_DISCUSSION_MEMBERS"] == MAX_DISCUSSION_MEMBERS
    discussion_src = _source("gateway/hosted_room_discussion.py")
    for snippet in (
        r'resolve_mentions',
        r'@([A-Za-z0-9][A-Za-z0-9._:-]*)',
        r'[0-9a-f]{64}',
        '"local": frozenset({"kind", "profile"})',
        '"peer": frozenset({"kind", "peer_id", "installation_id", "profile", "capability_digest"})',
        'handles: set[str] = {"all", "everyone"}',
        "def _first_round_responders(",
    ):
        assert snippet in discussion_src, f"hosted_room_discussion.py drifted: {snippet}"

    router = _constants(_tree("gateway/hosted_room_router.py"))
    assert router["ROUTED_EVENT_KIND"] == "room.routed"
    router_src = _source("gateway/hosted_room_router.py")
    for snippet in (
        "ROUTE_PENDING = object()",
        'picked = answer["members"]',
        "if picked == \"everyone\":",
        '"fallback": member_ids is None',
    ):
        assert snippet in router_src, f"hosted_room_router.py drifted: {snippet}"

    lead = _constants(_tree("gateway/hosted_room_lead.py"))
    assert lead["ASSIGNMENT_EVENT_KIND"] == "room.assignment"
    lead_src = _source("gateway/hosted_room_lead.py")
    for snippet in (
        "def routes_through_lead(",
        "def parse_assignment(",
        '"assign" in value',
        '"fallback": not chosen',
    ):
        assert snippet in lead_src, f"hosted_room_lead.py drifted: {snippet}"

    # TypeScript canonical Bot Chat resolver — identity by title, no pointer.
    cc = _source("apps/desktop/src/plugins/hermes-bots/canonical-chat.ts")
    for snippet in (
        "export const CANONICAL_CHAT_TITLE = 'Bot Chat'",
        "export const PROFILE_SESSION_LIST_LIMIT = 200",
        "include_hidden: true",
        "title: CANONICAL_CHAT_TITLE",
        "already in use/i",
        "findExistingCanonicalChat",
        "createCanonicalChat",
        "No id pointer is read or written",
        "background re-resume never MINTS",
    ):
        assert snippet in cc, f"canonical-chat.ts drifted: {snippet}"

    guide = _source("tui_gateway/AGENTS.md")
    for snippet in (
        "records plus children whose durable lineage",
        "`last_tool` is the last started tool",
        "Async completion units are not agents",
        "`status: queued` acknowledges acceptance, not delivery",
        "`subagent.interrupt({session_id, subagent_id})` requires the same exact live",
        "foreign or retired generations remain uncontrollable",
        "children return an unavailable empty snapshot",
    ):
        assert snippet in guide, f"tui_gateway/AGENTS.md drifted: {snippet}"

    desktop = _source("apps/desktop/src/AGENTS.md")
    for snippet in (
        "one bot = ONE canonical forever-chat, identified by NAME",
        "**There is NO session-id pin.**",
        "**Recency must never win**",
        "adopts-before-minting",
    ):
        assert snippet in desktop, f"apps/desktop/src/AGENTS.md drifted: {snippet}"

    profiles = _source("tui_gateway/methods_profiles.py")
    for snippet in (
        'get_by_title("Bot Chat")',
        "canonical_session",
        "no client carries a session pointer",
    ):
        assert snippet in profiles, f"methods_profiles.py drifted: {snippet}"


def python_defaults() -> dict[str, Any]:
    """Mirror `gateway_rooms::python_defaults` exactly, from pinned literals."""
    return {
        "subagent_tail_bytes": SUBAGENT_TAIL_BYTES,
        "subagent_snapshot_fields": list(SUBAGENT_SNAPSHOT_FIELDS),
        "canonical_chat_title": CANONICAL_CHAT_TITLE,
        "profile_session_list_limit": PROFILE_SESSION_LIST_LIMIT,
        "scheduled_post_prefix": SCHEDULED_POST_PREFIX,
        "scheduled_notice_prefix": SCHEDULED_NOTICE_PREFIX,
        "min_discussion_members": MIN_DISCUSSION_MEMBERS,
        "max_discussion_members": MAX_DISCUSSION_MEMBERS,
        "capability_digest_hex_len": CAPABILITY_DIGEST_HEX_LEN,
        "reserved_mention_handles": list(RESERVED_MENTION_HANDLES),
        "err_invalid_params": ERR_INVALID_PARAMS,
        "err_no_authority": ERR_NO_AUTHORITY,
        "delegations_always_empty": True,
        "last_tool_is_last_started": True,
        "recency_never_wins": True,
    }


# --------------------------------------------------------------------------- #
# Injected fact builders (all fields present, matching Rust serde field names)
# --------------------------------------------------------------------------- #
def _target_local(profile: str) -> dict[str, Any]:
    return {
        "kind": "local", "profile": profile, "peer_id": "", "installation_id": "",
        "capability_digest": "", "shape_ok": True,
    }


def _target_peer(profile: str, peer_id: str, installation_id: str, digest: str) -> dict[str, Any]:
    return {
        "kind": "peer", "profile": profile, "peer_id": peer_id,
        "installation_id": installation_id, "capability_digest": digest, "shape_ok": True,
    }


def _member(member_id: str, profile: str, handle: str, target: dict[str, Any] | None = None,
            **kw: Any) -> dict[str, Any]:
    base = {
        "member_id": member_id, "profile": profile, "handle": handle, "display_name": "",
        "target": target if target is not None else _target_local(profile),
        "remote_fields_present": False, "shape_ok": True,
        "member_id_valid": True, "profile_valid": True, "handle_valid": True,
    }
    base.update(kw)
    return base


ROSTER = [
    _member("m-ada", "ada", "ada"),
    _member("m-lin", "lin", "lin"),
    _member("m-kai", "kai", "kai"),
]
LOCAL_PROFILES = ["ada", "lin", "kai"]
AUTHORITY = {"session_id": "sess-1", "transport_id": "tr-1", "session_generation": "gen-1"}


def _room(**kw: Any) -> dict[str, Any]:
    base = {
        "members": [dict(member) for member in ROSTER],
        "local_profiles": list(LOCAL_PROFILES),
        "routing": "everyone",
        "lead_member_id": "",
        "discussion_text": "hello team",
        "discussion_thread_id": "",
        "discussion_actor_id": "",
        "prior_message_threads": [],
        "router_answer": None,
        "assignment_answer": None,
        "terminal_turn_task_ids": [],
        "routing_task_id": "dtask:1",
    }
    base.update(kw)
    return base


def _row(room_id: str, resolved_id: str = "", title: str = "Bot Chat", root_title: str = "",
         archived: bool = False) -> dict[str, Any]:
    return {
        "id": room_id, "resolved_id": resolved_id, "title": title,
        "root_title": root_title, "archived": archived,
    }


def _bot(**kw: Any) -> dict[str, Any]:
    base = {
        "lookup": "failure", "lookup_rows": [], "roster_pointer_id": None,
        "pointer_probe": "not_probed", "title_write_conflict": False,
        "conflict_winner": None, "background": False,
    }
    base.update(kw)
    return base


def _record(subagent_id: str, **kw: Any) -> dict[str, Any]:
    base = {
        "subagent_id": subagent_id, "parent_id": "parent-1", "depth": 1, "goal": "do work",
        "delegation_id": "del-1", "model": "test-model", "started_at": 100, "status": "running",
        "tool_count": 0, "last_tool": None, "accepting_steer": True, "live_agent_present": True,
        "exact_agent_identity_match": True, "owner_session_id": "sess-1",
        "owner_transport_present": True, "bound_transport_id": "tr-1",
        "fanout_contains_request": False, "owner_record_generation": "gen-1",
        "ancestor_owner_session_ids": [], "owner_agent_session_id": "",
        "owner_lineage_tips": [], "agent_session_id": None, "is_async_completion_unit": False,
        "finished": False, "live_transcript_path_present": False,
        "is_descendant_of_parent": False, "subtree_member": False,
        "controllable_via_ancestor": False,
    }
    base.update(kw)
    return base


def _subs(records: list[dict[str, Any]] | None = None, **kw: Any) -> dict[str, Any]:
    base = {
        "session_id": "sess-1", "request_transport_id": "tr-1", "parent_lineage_tips": [],
        "records": [] if records is None else records, "authority": dict(AUTHORITY),
        "tail_subagent_id": "", "tail_text": "", "tail_transcript_bytes": 0,
        "tail_read_ok": False, "steer_subagent_id": "", "steer_text": "",
        "missed_steer": False, "interrupt_subagent_id": "", "legacy_in_process": False,
    }
    base.update(kw)
    if base["authority"] is not None:
        base["authority"] = dict(base["authority"])
    return base


def _delivery(members: list[dict[str, Any]] | None = None, local_profiles: list[str] | None = None,
              **kw: Any) -> dict[str, Any]:
    base = {
        "members": [dict(member) for member in ROSTER] if members is None else members,
        "local_profiles": list(LOCAL_PROFILES) if local_profiles is None else local_profiles,
    }
    base.update(kw)
    return base


# --------------------------------------------------------------------------- #
# Python mirror of the Rust decisions
# --------------------------------------------------------------------------- #
def _norm(value: str) -> str:
    return value.strip().lower()


def py_mentions(text: str) -> list[str]:
    return [_norm(handle) for handle in _MENTION_RE.findall(text or "")]


def py_resolve_mentions(texts: list[str], members: list[dict[str, Any]], default_all: bool) -> list[str]:
    by_handle = {_norm(member["handle"]) for member in members}
    mentioned: set[str] = set()
    everyone = False
    for text in texts:
        for handle in py_mentions(text):
            if handle in RESERVED_MENTION_HANDLES:
                everyone = True
            elif handle in by_handle:
                mentioned.add(handle)
    if everyone or (default_all and not mentioned):
        return [member["member_id"] for member in members]
    return [member["member_id"] for member in members if _norm(member["handle"]) in mentioned]


def py_parse_router_answer(text: str | None, members: list[dict[str, Any]]) -> dict[str, Any]:
    invalid = {"valid": False, "member_ids": [], "everyone": False}
    raw = (text or "").strip()
    if raw.startswith("```"):
        raw = raw.strip("`").removeprefix("json").strip()
    try:
        answer = json.loads(raw)
    except ValueError:
        return invalid
    if not isinstance(answer, dict) or set(answer) != {"members"}:
        return invalid
    picked = answer["members"]
    if picked == "everyone":
        return {"valid": True, "member_ids": [], "everyone": True}
    if not isinstance(picked, list) or not picked or not all(isinstance(item, str) for item in picked):
        return invalid
    handles = {_norm(member["handle"]) for member in members}
    keys = [_norm(item.strip().lstrip("@")) for item in picked]
    if len(set(keys)) != len(keys) or any(key not in handles for key in keys):
        return invalid
    ids = [member["member_id"] for key in keys for member in members if _norm(member["handle"]) == key]
    return {"valid": True, "member_ids": ids, "everyone": False}


def py_parse_assignment(text: str | None, members: list[dict[str, Any]]) -> dict[str, Any]:
    raw = text or ""
    start = 0
    while True:
        relative = raw.find("{", start)
        if relative < 0:
            break
        open_at = start + relative
        decoder = json.JSONDecoder()
        candidate = None
        try:
            value, end = decoder.raw_decode(raw, open_at)
            if isinstance(value, dict) and "assign" in value:
                candidate = value
        except ValueError:
            end = open_at + 1
        if candidate is not None:
            picked: set[str] = set()
            assigned = candidate.get("assign")
            if isinstance(assigned, list):
                picked = {_norm(str(item).strip().lstrip("@")) for item in assigned if isinstance(item, str)}
            ids = [member["member_id"] for member in members if _norm(member["handle"]) in picked]
            return {"member_ids": ids, "fallback": not picked}
        start = open_at + 1
    return {"member_ids": [], "fallback": True}


def py_scheduled_kind(actor_id: str) -> str | None:
    if actor_id.startswith(SCHEDULED_NOTICE_PREFIX):
        return "notice"
    if actor_id.startswith(SCHEDULED_POST_PREFIX):
        return "post"
    return None


def py_room_route(facts: dict[str, Any]) -> dict[str, Any]:
    scheduled = py_scheduled_kind(facts["discussion_actor_id"])
    members = facts["members"]
    if scheduled == "notice":
        return {"action": "none", "responders": [], "bypassed_routing": True}
    mentioned = any(
        handle in RESERVED_MENTION_HANDLES
        or any(_norm(member["handle"]) == handle for member in members)
        for handle in py_mentions(facts["discussion_text"])
    )
    thread_reply = bool(facts["discussion_thread_id"]) and any(
        event["seq"] > 0 and event["thread_id"] == facts["discussion_thread_id"]
        for event in facts["prior_message_threads"]
    )
    bypass = scheduled is not None or mentioned or thread_reply
    if facts["routing"] == "everyone" or bypass:
        responders = py_resolve_mentions([facts["discussion_text"]], members, scheduled is None)
        action = "none" if not responders else ("everyone" if len(responders) == len(members) else "mentioned")
        return {"action": action, "responders": responders, "bypassed_routing": bypass}
    if facts["routing"] == "lead":
        lead = next((member for member in members if member["member_id"] == facts["lead_member_id"]), None)
        if lead is None:
            responders = py_resolve_mentions([facts["discussion_text"]], members, scheduled is None)
            action = "none" if not responders else ("everyone" if len(responders) == len(members) else "mentioned")
            return {"action": action, "responders": responders, "bypassed_routing": True}
        lead_id = lead["member_id"]
        if facts["assignment_answer"] is not None:
            answer = py_parse_assignment(facts["assignment_answer"], members)
            responders = [lead_id] if not answer["member_ids"] else answer["member_ids"]
            return {"action": "lead_assigned", "responders": responders, "bypassed_routing": False}
        if facts["routing_task_id"] in facts["terminal_turn_task_ids"]:
            return {"action": "lead_assigned", "responders": [lead_id], "bypassed_routing": False}
        return {"action": "lead_pending", "responders": [], "bypassed_routing": False}
    # auto
    if facts["router_answer"] is None:
        return {"action": "route_pending", "responders": [], "bypassed_routing": False}
    answer = py_parse_router_answer(facts["router_answer"], members)
    if not answer["valid"]:
        responders = [member["member_id"] for member in members]
    elif not answer["member_ids"]:
        responders = [member["member_id"] for member in members]
    else:
        responders = answer["member_ids"]
    return {"action": "routed", "responders": responders, "bypassed_routing": False}


def py_is_canonical_row(row: dict[str, Any]) -> bool:
    root = str(row["root_title"]).strip()
    if root == CANONICAL_CHAT_TITLE:
        return True
    return not root and str(row["title"]).strip() == CANONICAL_CHAT_TITLE


def py_canonical_bot_chat(facts: dict[str, Any]) -> dict[str, Any]:
    refuse = lambda reason: {
        "action": "refuse", "registry_id": "", "opened_id": "", "refusal": reason,
    }
    if facts["lookup"] == "failure":
        return refuse("registry_failure")
    rows = sorted((row for row in facts["lookup_rows"] if py_is_canonical_row(row)), key=lambda row: row["id"])
    if rows:
        row = rows[0]
        opened = row["id"] if not row["resolved_id"] else row["resolved_id"]
        return {"action": "open", "registry_id": row["id"], "opened_id": opened, "refusal": None}
    pointer = facts["roster_pointer_id"]
    confirmed = not pointer
    if pointer:
        confirmed = facts["pointer_probe"] in ("not_found", "archived_or_tombstone")
    if facts["title_write_conflict"]:
        winner = facts["conflict_winner"]
        if winner is not None and py_is_canonical_row(winner):
            opened = winner["id"] if not winner["resolved_id"] else winner["resolved_id"]
            return {"action": "adopt", "registry_id": winner["id"], "opened_id": opened, "refusal": None}
        return refuse("title_conflict_unresolved")
    if not confirmed:
        return refuse("registry_unconfirmed")
    if facts["background"]:
        return {"action": "no_action", "registry_id": "", "opened_id": "", "refusal": None}
    return {"action": "mint", "registry_id": "", "opened_id": "", "refusal": None}


def py_transport_matches(record: dict[str, Any], transport_id: str) -> bool:
    return bool(record["owner_transport_present"]) and (
        record["bound_transport_id"] == transport_id or bool(record["fanout_contains_request"])
    )


def py_exact_owner(record: dict[str, Any], facts: dict[str, Any]) -> bool:
    authority = facts["authority"]
    if authority is None:
        return False
    return (
        record["owner_session_id"] == facts["session_id"]
        and record["owner_session_id"] == authority["session_id"]
        and record["owner_record_generation"] == authority["session_generation"]
        and py_transport_matches(record, authority["transport_id"])
        and py_transport_matches(record, facts["request_transport_id"])
    )


def py_lineage_owner(record: dict[str, Any], facts: dict[str, Any]) -> bool:
    if record["is_descendant_of_parent"]:
        return True
    owners = {owner for owner in record["ancestor_owner_session_ids"] if owner}
    if record["owner_agent_session_id"]:
        owners.add(record["owner_agent_session_id"])
    if not owners or not facts["session_id"]:
        return False
    if facts["session_id"] in owners:
        return True
    tips = set(facts["parent_lineage_tips"]) | {facts["session_id"]}
    return any(tip in tips for tip in record["owner_lineage_tips"])


def py_snapshot(record: dict[str, Any]) -> dict[str, Any]:
    return {
        "subagent_id": record["subagent_id"], "parent_id": record["parent_id"],
        "depth": record["depth"], "goal": record["goal"], "delegation_id": record["delegation_id"],
        "model": record["model"], "started_at": record["started_at"], "status": record["status"],
        "tool_count": record["tool_count"], "last_tool": record["last_tool"],
        "accepting_steer": record["accepting_steer"], "child_session_id": record["agent_session_id"],
    }


def py_subagent_list(facts: dict[str, Any]) -> dict[str, Any]:
    visible = [
        record for record in facts["records"]
        if not record["is_async_completion_unit"]
        and (py_exact_owner(record, facts) or py_lineage_owner(record, facts))
    ]
    visible.sort(key=lambda record: record["subagent_id"])
    return {"subagents": [py_snapshot(record) for record in visible], "delegations": []}


def py_tail(facts: dict[str, Any]) -> dict[str, Any]:
    unavailable = lambda error: {
        "subagent_id": facts["tail_subagent_id"], "available": False,
        "text": "", "truncated": False, "error": error,
    }
    if facts["authority"] is None:
        return unavailable(ERR_NO_AUTHORITY)
    if not facts["tail_subagent_id"]:
        return unavailable(ERR_INVALID_PARAMS)
    record = next(
        (record for record in facts["records"]
         if record["subagent_id"] == facts["tail_subagent_id"] and py_exact_owner(record, facts)),
        None,
    )
    if record is None:
        return unavailable(None)
    if record["finished"] or not record["live_transcript_path_present"] or not facts["tail_read_ok"]:
        return unavailable(None)
    return {
        "subagent_id": facts["tail_subagent_id"], "available": True, "text": facts["tail_text"],
        "truncated": facts["tail_transcript_bytes"] > SUBAGENT_TAIL_BYTES, "error": None,
    }


def py_record_for_control(facts: dict[str, Any], subagent_id: str) -> dict[str, Any] | None:
    authority = facts["authority"]
    for record in facts["records"]:
        if record["subagent_id"] != subagent_id:
            continue
        if authority is not None:
            if py_exact_owner(record, facts):
                return record
            if record["subtree_member"] and record["controllable_via_ancestor"]:
                return record
        elif facts["legacy_in_process"] and record["live_agent_present"]:
            return record
    return None


def py_control_reject(record: dict[str, Any], facts: dict[str, Any]) -> str:
    authority = facts["authority"]
    if authority is None:
        return "no_authority"
    if (record["owner_session_id"] != facts["session_id"]
            or record["owner_session_id"] != authority["session_id"]):
        return "no_authority"
    if not py_transport_matches(record, authority["transport_id"]) or not py_transport_matches(
            record, facts["request_transport_id"]):
        return "foreign_transport"
    if record["owner_record_generation"] != authority["session_generation"]:
        return "foreign_generation"
    if not record["live_agent_present"]:
        return "no_agent"
    return "not_found"


def py_steer(facts: dict[str, Any]) -> dict[str, Any]:
    rejected = lambda reason: {
        "subagent_id": facts["steer_subagent_id"], "status": "rejected", "accepted": False,
        "missed_steer": False, "reject": reason,
    }
    if not facts["steer_text"].strip():
        return rejected("empty_text")
    record = py_record_for_control(facts, facts["steer_subagent_id"])
    if record is None:
        if facts["authority"] is None:
            return rejected("no_authority")
        other = next((r for r in facts["records"] if r["subagent_id"] == facts["steer_subagent_id"]), None)
        return rejected(py_control_reject(other, facts) if other is not None else "not_found")
    if facts["authority"] is None:
        return rejected("no_authority")
    if not record["accepting_steer"] or record["finished"]:
        return rejected("retired")
    reason = py_control_reject(record, facts)
    if reason != "not_found":
        return rejected(reason)
    return {
        "subagent_id": facts["steer_subagent_id"], "status": "queued", "accepted": True,
        "missed_steer": facts["missed_steer"], "reject": None,
    }


def py_interrupt(facts: dict[str, Any]) -> dict[str, Any]:
    rejected = lambda reason: {
        "subagent_id": facts["interrupt_subagent_id"], "found": False,
        "rejected": True, "reject": reason,
    }
    if facts["authority"] is None and not facts["legacy_in_process"]:
        return rejected("no_authority")
    record = py_record_for_control(facts, facts["interrupt_subagent_id"])
    if record is None:
        if facts["authority"] is not None:
            other = next((r for r in facts["records"]
                          if r["subagent_id"] == facts["interrupt_subagent_id"]), None)
            if other is not None:
                return rejected(py_control_reject(other, facts))
        return rejected("not_found")
    if not record["live_agent_present"]:
        return rejected("no_agent")
    if facts["authority"] is not None:
        reason = py_control_reject(record, facts)
        if reason != "not_found":
            return rejected(reason)
        if not facts["authority"]["session_id"]:
            return rejected("no_authority")
    return {
        "subagent_id": facts["interrupt_subagent_id"], "found": True,
        "rejected": False, "reject": None,
    }


def py_is_hex_digest(value: str) -> bool:
    return len(value) == CAPABILITY_DIGEST_HEX_LEN and bool(re.fullmatch(r"[0-9a-f]{64}", value))


def py_member_target_failure(member: dict[str, Any], known: set[str]) -> str | None:
    if (not member["shape_ok"] or not member["member_id_valid"]
            or not member["profile_valid"] or not member["handle_valid"]):
        return "member.identifier"
    if member["remote_fields_present"]:
        return "member.remote_fields"
    target = member["target"]
    if target is None:
        return None if member["profile"] in known else "member.local.unknown_profile"
    if not target["shape_ok"]:
        return "member.target.shape"
    kind = target["kind"]
    if kind == "local":
        if target["profile"] != member["profile"]:
            return "member.local.profile_mismatch"
        return None if member["profile"] in known else "member.local.unknown_profile"
    if kind == "peer":
        if target["profile"] != member["profile"]:
            return "member.peer.profile_mismatch"
        if not py_is_hex_digest(target["capability_digest"]):
            return "member.peer.digest"
        if not target["peer_id"] or not target["installation_id"]:
            return "member.peer.identifier"
        return None
    return "member.target.kind"


def py_delivery(facts: dict[str, Any]) -> dict[str, Any]:
    known = set(facts["local_profiles"])
    failures: set[str] = set()
    members = facts["members"]
    if not MIN_DISCUSSION_MEMBERS <= len(members) <= MAX_DISCUSSION_MEMBERS:
        failures.add("roster.size")
    handles: set[str] = set()
    ids: set[str] = set()
    target_keys: set[str] = set()
    targets: list[dict[str, Any]] = []
    for member in members:
        failure = py_member_target_failure(member, known)
        if failure:
            failures.add(failure)
        handle = _norm(member["handle"])
        if handle in RESERVED_MENTION_HANDLES:
            failures.add("member.handle.reserved")
        elif handle in handles:
            failures.add("member.duplicate_handle")
        handles.add(handle)
        member_id = _norm(member["member_id"])
        if member_id in ids:
            failures.add("member.duplicate_id")
        ids.add(member_id)
        target = member["target"]
        if target is None:
            key = f"local|{target_profile(member)}".lower()
        else:
            key = "|".join([
                target["kind"], target["profile"], target["peer_id"],
                target["installation_id"], target["capability_digest"],
            ]).lower()
        if key in target_keys:
            failures.add("member.duplicate_target")
        target_keys.add(key)
        kind = "peer" if target is not None and target["kind"] == "peer" else "local"
        targets.append({"member_id": member["member_id"], "kind": kind, "profile": member["profile"]})
    return {
        "valid": not failures, "failures": sorted(failures),
        "member_ids": [member["member_id"] for member in members], "targets": targets,
    }


def target_profile(member: dict[str, Any]) -> str:
    """Rust formats `local|<member.profile>`; the member profile is the target's own."""
    return member["profile"]


def python_verdict(facts: dict[str, Any]) -> dict[str, Any]:
    return {
        "room": py_room_route(facts["room"]),
        "router_answer": py_parse_router_answer(facts["room"]["router_answer"], facts["room"]["members"]),
        "assignment_answer": py_parse_assignment(facts["room"]["assignment_answer"], facts["room"]["members"]),
        "bot_chat": py_canonical_bot_chat(facts["bot_chat"]),
        "subagents": py_subagent_list(facts["subagents"]),
        "tail": py_tail(facts["subagents"]),
        "steer": py_steer(facts["subagents"]),
        "interrupt": py_interrupt(facts["subagents"]),
        "delivery": py_delivery(facts["delivery"]),
    }


def _case(case_id: str, **kw: Any) -> dict[str, Any]:
    facts = {
        "room": kw.get("room", _room()),
        "bot_chat": kw.get("bot_chat", _bot()),
        "subagents": kw.get("subagents", _subs()),
        "delivery": kw.get("delivery", _delivery()),
    }
    return {"id": case_id, "facts": facts, "expected": python_verdict(facts)}


# --------------------------------------------------------------------------- #
# Deterministic cases spanning every decision and fail-closed path
# --------------------------------------------------------------------------- #
def build_cases() -> list[dict[str, Any]]:
    cases: list[dict[str, Any]] = [
        # Room membership / routing.
        _case("room_everyone_unaddressed", room=_room()),
        _case("room_mention_single", room=_room(discussion_text="hey @lin please")),
        _case("room_mention_all", room=_room(discussion_text="@all status?")),
        _case("room_mention_unknown_ignored", room=_room(discussion_text="@nobody hello")),
        _case("room_scheduled_notice_none", room=_room(discussion_actor_id="cron-notice:gate")),
        _case("room_scheduled_post_mentions_only", room=_room(
            discussion_actor_id="cron:nightly", discussion_text="status @kai")),
        _case("room_thread_reply_bypasses_lead", room=_room(
            routing="lead", lead_member_id="m-ada", discussion_thread_id="t-1",
            prior_message_threads=[{"seq": 4, "thread_id": "t-1"}])),
        _case("room_lead_pending", room=_room(routing="lead", lead_member_id="m-ada",
                                              discussion_text="unaddressed question")),
        _case("room_lead_assigned", room=_room(
            routing="lead", lead_member_id="m-ada",
            assignment_answer='{"assign": ["@lin", "@kai"], "note": "see {draft}"}')),
        _case("room_lead_fallback_terminal", room=_room(
            routing="lead", lead_member_id="m-ada",
            terminal_turn_task_ids=["dtask:1"], routing_task_id="dtask:1")),
        _case("room_lead_fallback_empty_assignment", room=_room(
            routing="lead", lead_member_id="m-ada", assignment_answer='{"assign": []}')),
        _case("room_lead_missing_lead_deterministic", room=_room(
            routing="lead", lead_member_id="m-ghost", discussion_text="hey @ada")),
        _case("room_auto_pending", room=_room(routing="auto")),
        _case("room_auto_router_members", room=_room(
            routing="auto", router_answer='{"members": ["lin", "@kai"]}')),
        _case("room_auto_router_everyone", room=_room(
            routing="auto", router_answer='```json\n{"members": "everyone"}\n```')),
        _case("room_auto_router_invalid_falls_back", room=_room(
            routing="auto", router_answer='{"members": ["ghost"]}')),
        _case("room_auto_mention_bypasses_router", room=_room(
            routing="auto", router_answer='{"members": ["lin"]}', discussion_text="@ada direct question")),
        # Canonical Bot Chat resolution.
        _case("bot_exact_title_open", bot_chat=_bot(
            lookup="ok", lookup_rows=[_row("chat-1", title="Bot Chat")])),
        _case("bot_compression_tip_open", bot_chat=_bot(
            lookup="ok", lookup_rows=[_row("root-1", resolved_id="tip-9", title="Bot Chat")])),
        _case("bot_root_title_open", bot_chat=_bot(
            lookup="ok", lookup_rows=[_row("root-1", title="segment", root_title="Bot Chat")])),
        _case("bot_registry_failure_refused", bot_chat=_bot(lookup="failure")),
        _case("bot_live_pointer_probe_refused", bot_chat=_bot(
            lookup="ok", lookup_rows=[], roster_pointer_id="chat-live", pointer_probe="live_hidden")),
        _case("bot_probe_other_error_refused", bot_chat=_bot(
            lookup="ok", lookup_rows=[], roster_pointer_id="chat-x", pointer_probe="other_error")),
        _case("bot_stale_pointer_confirmed_absence_mint", bot_chat=_bot(
            lookup="ok", lookup_rows=[], roster_pointer_id="retired-1",
            pointer_probe="archived_or_tombstone")),
        _case("bot_missing_pointer_mint", bot_chat=_bot(
            lookup="ok", lookup_rows=[], roster_pointer_id="gone-1", pointer_probe="not_found")),
        _case("bot_no_pointer_mint", bot_chat=_bot(lookup="ok", lookup_rows=[])),
        _case("bot_background_miss_no_action", bot_chat=_bot(
            lookup="ok", lookup_rows=[], background=True)),
        _case("bot_title_conflict_adopt_winner", bot_chat=_bot(
            lookup="ok", lookup_rows=[], title_write_conflict=True,
            conflict_winner=_row("winner-1", resolved_id="tip-1", title="Bot Chat"))),
        _case("bot_title_conflict_unresolved_refused", bot_chat=_bot(
            lookup="ok", lookup_rows=[], title_write_conflict=True, conflict_winner=None)),
        _case("bot_recency_never_wins", bot_chat=_bot(
            lookup="ok", lookup_rows=[_row("zzz-newest", title="Side chat"), _row("aaa-canonical", title="Bot Chat")])),
        # Subagent.list projection (owner + lineage tip, no recency).
        _case("subagents_exact_owner_only", subagents=_subs([_record("child-1")])),
        _case("subagents_lineage_tip_visible", subagents=_subs(
            [_record("child-2", owner_session_id="sess-old", owner_agent_session_id="agent-root",
                     ancestor_owner_session_ids=["sess-old"], owner_lineage_tips=["tip-9"])],
            parent_lineage_tips=["tip-9"])),
        _case("subagents_foreign_record_hidden", subagents=_subs(
            [_record("foreign", owner_session_id="other-session")])),
        _case("subagents_foreign_transport_hidden", subagents=_subs(
            [_record("foreign-tr", bound_transport_id="tr-other")])),
        _case("subagents_stale_generation_hidden", subagents=_subs(
            [_record("stale", owner_record_generation="gen-old")])),
        _case("subagents_recency_ignored_and_sorted", subagents=_subs([
            _record("child-b", started_at=900, tool_count=9),
            _record("child-a", started_at=10),
            _record("child-z", started_at=9999, owner_session_id="other-session"),
        ])),
        _case("subagents_async_unit_hidden", subagents=_subs([
            _record("unit-1", is_async_completion_unit=True, is_descendant_of_parent=True),
            _record("child-1"),
        ])),
        _case("subagents_last_tool_and_child_session", subagents=_subs([
            _record("child-1", status="running", tool_count=5, last_tool="terminal",
                    agent_session_id="child-store-1"),
        ])),
        # Subagent.tail availability / truncation.
        _case("tail_available_short", subagents=_subs([
            _record("child-1", live_transcript_path_present=True)],
            tail_subagent_id="child-1", tail_text="hello world", tail_transcript_bytes=120,
            tail_read_ok=True)),
        _case("tail_available_truncated", subagents=_subs([
            _record("child-1", live_transcript_path_present=True)],
            tail_subagent_id="child-1", tail_text="x" * SUBAGENT_TAIL_BYTES,
            tail_transcript_bytes=40000, tail_read_ok=True)),
        _case("tail_finished_unavailable", subagents=_subs([
            _record("child-1", finished=True, live_transcript_path_present=True)],
            tail_subagent_id="child-1", tail_text="old", tail_transcript_bytes=100,
            tail_read_ok=True)),
        _case("tail_foreign_unavailable", subagents=_subs([
            _record("child-1", live_transcript_path_present=True)],
            tail_subagent_id="missing", tail_text="x", tail_transcript_bytes=100,
            tail_read_ok=True)),
        _case("tail_missing_authority_error_4001", subagents=_subs([
            _record("child-1", live_transcript_path_present=True)],
            authority=None, tail_subagent_id="child-1", tail_text="x",
            tail_transcript_bytes=100, tail_read_ok=True)),
        # Steer / interrupt authority.
        _case("steer_queued_accepted", subagents=_subs([_record("child-1")],
            steer_subagent_id="child-1", steer_text="please continue")),
        _case("steer_missed_steer_flag", subagents=_subs([_record("child-1")],
            steer_subagent_id="child-1", steer_text="continue", missed_steer=True)),
        _case("steer_empty_text_rejected", subagents=_subs([_record("child-1")],
            steer_subagent_id="child-1", steer_text="   ")),
        _case("steer_foreign_generation_rejected", subagents=_subs(
            [_record("child-1", owner_record_generation="gen-old")],
            steer_subagent_id="child-1", steer_text="continue")),
        _case("steer_foreign_transport_rejected", subagents=_subs(
            [_record("child-1", bound_transport_id="tr-other")],
            steer_subagent_id="child-1", steer_text="continue")),
        _case("steer_retired_rejected", subagents=_subs(
            [_record("child-1", accepting_steer=False)],
            steer_subagent_id="child-1", steer_text="continue")),
        _case("steer_missing_authority_rejected", subagents=_subs([_record("child-1")],
            authority=None, steer_subagent_id="child-1", steer_text="continue")),
        _case("interrupt_exact_owner_found", subagents=_subs([_record("child-1")],
            interrupt_subagent_id="child-1")),
        _case("interrupt_subtree_via_ancestor_found", subagents=_subs(
            [_record("grandchild", subtree_member=True, controllable_via_ancestor=True)],
            interrupt_subagent_id="grandchild")),
        _case("interrupt_foreign_transport_rejected", subagents=_subs(
            [_record("child-1", bound_transport_id="tr-other")],
            interrupt_subagent_id="child-1")),
        _case("interrupt_missing_authority_rejected", subagents=_subs([_record("child-1")],
            authority=None, interrupt_subagent_id="child-1")),
        _case("interrupt_legacy_in_process_found", subagents=_subs([_record("child-1")],
            authority=None, legacy_in_process=True, interrupt_subagent_id="child-1")),
        # Profile-routed delivery target checks.
        _case("delivery_local_roster_valid", delivery=_delivery()),
        _case("delivery_peer_target_valid", delivery=_delivery(members=[
            _member("m-ada", "ada", "ada", _target_peer("ada", "peer-1", "inst-1", "a" * 64)),
            _member("m-lin", "lin", "lin"), _member("m-kai", "kai", "kai"),
        ])),
        _case("delivery_local_unknown_profile_rejected", delivery=_delivery(members=[
            _member("m-ada", "remote", "ada", None),
            _member("m-lin", "lin", "lin"), _member("m-kai", "kai", "kai"),
        ])),
        _case("delivery_peer_bad_digest_rejected", delivery=_delivery(members=[
            _member("m-ada", "ada", "ada", _target_peer("ada", "peer-1", "inst-1", "not-hex")),
            _member("m-lin", "lin", "lin"), _member("m-kai", "kai", "kai"),
        ])),
        _case("delivery_peer_profile_mismatch_rejected", delivery=_delivery(members=[
            _member("m-ada", "ada", "ada", _target_peer("lin", "peer-1", "inst-1", "a" * 64)),
            _member("m-lin", "lin", "lin"), _member("m-kai", "kai", "kai"),
        ])),
        _case("delivery_duplicate_handles_rejected", delivery=_delivery(members=[
            _member("m-ada", "ada", "ada"), _member("m-lin", "lin", "ada"),
            _member("m-kai", "kai", "kai"),
        ])),
        _case("delivery_reserved_handle_rejected", delivery=_delivery(members=[
            _member("m-ada", "ada", "everyone"), _member("m-lin", "lin", "lin"),
            _member("m-kai", "kai", "kai"),
        ])),
        _case("delivery_too_few_members_rejected", delivery=_delivery(members=ROSTER[:1])),
        _case("delivery_remote_member_fields_rejected", delivery=_delivery(members=[
            _member("m-ada", "ada", "ada", remote_fields_present=True),
            _member("m-lin", "lin", "lin"), _member("m-kai", "kai", "kai"),
        ])),
    ]
    return cases


def build_fixture() -> dict[str, Any]:
    _verify_python_contract()
    cases = build_cases()
    ids = [case["id"] for case in cases]
    assert len(ids) == len(set(ids)), "case ids must be unique"
    return {
        "schema": "hermes-gateway-rooms-v1",
        "partial": (
            "pure decisions only: no fs/env/clock/socket; transcript tails, compression "
            "tips, sha256 digests and RPC transports are injected, never recomputed"
        ),
        "source": (
            "gateway/hosted_room_router.py + hosted_room_lead.py + hosted_room_discussion.py "
            "+ tui_gateway/methods_subagents.py + tools/delegate_tool_registry.py + "
            "tui_gateway/server.py + tui_gateway/AGENTS.md + "
            "apps/desktop/src/plugins/hermes-bots/canonical-chat.ts"
        ),
        "constants": python_defaults(),
        "cases": cases,
    }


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
