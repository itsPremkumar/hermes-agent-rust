"""Record deterministic platform-tool outputs from the pinned Python for the
native-backend parity tests.

Nothing touches a real Discord guild, Feishu tenant, catalog/plugin store,
persisted reaction session or ``~/.hermes``: a throwaway HERMES_HOME is installed
before any Hermes import, credential env vars are scrubbed, and every side
effect is replaced by a deterministic fake. The real Python handlers still run,
so the recorded strings are genuine tool results (key order, omission rules,
json.dumps separators).

Schemas come from
``model_tools.get_tool_definitions(enabled_toolsets=[...],
skip_tool_search_assembly=True)`` with ``check_fn`` probes forced True and the
Discord dynamic-schema inputs pinned, for the recording only. The native
backend owns no live platform client: every call goes through an injected
`PlatformToolBackend` that fails closed in production.

Run with the pinned test python:
  <test python> migration/gen_platform_tools_fixtures.py
"""

from __future__ import annotations

import contextlib
import json
import os
import sys
import tempfile
import types
from pathlib import Path
from unittest.mock import patch

_HERMES_HOME = tempfile.mkdtemp(prefix="hermes_platform_tools_fixture_")
os.environ["HERMES_HOME"] = _HERMES_HOME
for _key in (
    "OPENROUTER_API_KEY", "NOUS_API_KEY", "ANTHROPIC_API_KEY", "OPENAI_API_KEY",
    "GEMINI_API_KEY", "GOOGLE_API_KEY", "XAI_API_KEY", "GROQ_API_KEY",
    "DISCORD_BOT_TOKEN", "FEISHU_APP_ID", "FEISHU_APP_SECRET", "FEISHU_APP_TOKEN",
    "HERMES_SESSION_ID", "HERMES_SESSION_KEY", "HERMES_SESSION_PLATFORM",
    "HERMES_DESKTOP", "HERMES_KANBAN_TASK", "BROWSER_CDP_URL",
):
    os.environ.pop(_key, None)

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import model_tools  # noqa: E402
import tools.registry as registry_mod  # noqa: E402
from tools import discord_tool as dt  # noqa: E402
import tools.feishu_doc_tool as fdoc  # noqa: E402
import tools.feishu_drive_tool as fdrive  # noqa: E402
import tools.connectors.tool as conn_tool  # noqa: E402
from tools.connectors import catalog_tool  # noqa: E402
import tools.react_to_message_tool as react  # noqa: E402
import tools.computer_use.tool as cua  # noqa: E402
import tools.bot_desktop.lease as bd_lease  # noqa: E402
import tools.bot_desktop.runtime as bd_runtime  # noqa: E402
import tools.desktop_ui as desktop_ui  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "platform_tools.json"

TOOLS = (
    "computer_use", "discord", "discord_admin", "feishu_doc_read",
    "feishu_drive_add_comment", "feishu_drive_list_comment_replies",
    "feishu_drive_list_comments", "feishu_drive_reply_comment",
    "manage_catalog", "manage_connections", "react_to_message",
)
TOOLSETS = [
    "computer_use", "discord", "discord_admin", "feishu_doc", "feishu_drive",
    "connections", "catalog", "desktop_ui",
]

# Every handler in this batch serializes with json.dumps(..., ensure_ascii=False).
FLAT_UTF8 = "flat_utf8"


def _dump(value) -> str:
    return json.dumps(value, ensure_ascii=False)


# ── cases ─────────────────────────────────────────────────────────────────────


def _cases() -> list[dict]:
    cases: list[dict] = []

    def add(name, tool, args, expected, backend_result, *, local=False):
        cases.append({
            "name": name,
            "tool": tool,
            "args": args,
            "expected": expected,
            # None means the Python handler refused locally before reaching the
            # platform backend; the native handler reproduces it from args.
            "backend_result": None if local else backend_result,
            "serialization": FLAT_UTF8,
        })

    # ── computer_use ─────────────────────────────────────────────────────────
    # Lease/approval/backend/cdp capture all sit behind the injected backend; a
    # fake `_dispatch` returns the settled action payload verbatim.
    def _cua_patched(value):
        admitted = types.SimpleNamespace(epoch=0)
        stack = contextlib.ExitStack()
        for target, name, replacement in (
            (bd_lease, "assert_agent_may_act", lambda: admitted),
            (bd_lease, "get", lambda: admitted),
            (bd_runtime, "ensure_started_for_tool", lambda: None),
            (cua, "_backend_for_call", lambda sid: contextlib.nullcontext(object())),
            (cua, "_reject_unsafe", lambda action, args: None),
            (cua, "_request_approval", lambda action, args: None),
            (cua, "_dispatch", lambda backend, action, args, fence, session_id: _dump(value)),
        ):
            stack.enter_context(patch.object(target, name, replacement))
        return stack

    shot = {"ok": True, "action": "screenshot", "width": 1280, "height": 720}
    with _cua_patched(shot):
        add("cua_screenshot", "computer_use", {"action": "screenshot"},
            cua.handle_computer_use({"action": "screenshot"}), shot)
    clicked = {"ok": True, "action": "click", "x": 10, "y": 20}
    with _cua_patched(clicked):
        add("cua_click", "computer_use", {"action": "click", "coordinate": [10, 20]},
            cua.handle_computer_use({"action": "click", "coordinate": [10, 20]}), clicked)

    # ── discord / discord_admin ─────────────────────────────────────────────
    # The token + per-action API call are behind the backend; a fake action
    # function returns the settled result dict (serialized by the real helper).
    def _discord_call(name, subset, tool_label, args, value):
        actions = {name: lambda **kw: _dump(value)}
        params = {key: item for key, item in args.items() if key != "action"}
        with patch.object(dt, "_get_bot_token", lambda: "fake-token"), \
                patch.object(dt, "_load_allowed_actions_config", lambda: None):
            expected = dt._run_discord_action(name, actions, tool_label, **params)
        return expected

    messages = {"messages": [{"id": "m1", "author": "u1", "content": "hi"}], "has_more": False}
    add("discord_fetch_messages", "discord", {"action": "fetch_messages", "channel_id": "ch-1"},
        _discord_call("fetch_messages", dt._CORE_ACTIONS, "discord",
                      {"action": "fetch_messages", "channel_id": "ch-1"}, messages), messages)
    members = {"members": [{"id": "u1", "name": "Ada"}]}
    add("discord_search_members", "discord", {"action": "search_members", "guild_id": "g-1", "query": "Ad"},
        _discord_call("search_members", dt._CORE_ACTIONS, "discord",
                      {"action": "search_members", "guild_id": "g-1", "query": "Ad"}, members), members)
    guilds = {"guilds": [{"id": "g-1", "name": "Home"}]}
    add("discord_admin_list_guilds", "discord_admin", {"action": "list_guilds"},
        _discord_call("list_guilds", dt._ADMIN_ACTIONS, "discord_admin",
                      {"action": "list_guilds"}, guilds), guilds)
    roles = {"ok": True, "user_id": "u1", "role_id": "r1"}
    add("discord_admin_add_role", "discord_admin",
        {"action": "add_role", "guild_id": "g-1", "user_id": "u1", "role_id": "r1"},
        _discord_call("add_role", dt._ADMIN_ACTIONS, "discord_admin",
                      {"action": "add_role", "guild_id": "g-1", "user_id": "u1", "role_id": "r1"}, roles), roles)

    # ── feishu_doc_read ─────────────────────────────────────────────────────
    content = "Quarterly report: revenue up 12%."
    doc_result = {"success": True, "content": content}

    class _DocClient:
        def request(self, request):
            return types.SimpleNamespace(code=0)

    with patch.object(fdoc, "get_client", lambda: _DocClient()), \
            patch.object(fdoc, "build_request", lambda *a, **kw: object()), \
            patch.object(fdoc, "raw_body", lambda response: {"data": {"content": content}}):
        add("feishu_doc_ok", "feishu_doc_read", {"doc_token": "doc-1"},
            fdoc._handle_feishu_doc_read({"doc_token": "doc-1"}), doc_result)
    add("feishu_doc_missing", "feishu_doc_read", {"doc_token": "  "},
        fdoc._handle_feishu_doc_read({"doc_token": "  "}), None, local=True)

    # ── feishu_drive_* ──────────────────────────────────────────────────────
    def _drive_call(handler, args, value):
        with patch.object(fdrive, "get_client", lambda: object()), \
                patch.object(fdrive, "lark_call", lambda *a, **kw: (0, "ok", value)):
            return handler(args)

    comments = {"items": [{"comment_id": "c1", "content": "first"}], "has_more": False}
    add("feishu_list_comments", "feishu_drive_list_comments",
        {"file_token": "f-1", "page_size": 20},
        _drive_call(fdrive._handle_list_comments, {"file_token": "f-1", "page_size": 20}, comments), comments)
    with patch.object(fdrive, "get_client", lambda: object()):
        add("feishu_list_comments_missing", "feishu_drive_list_comments", {"file_token": ""},
            fdrive._handle_list_comments({"file_token": ""}), None, local=True)

    replies = {"items": [{"reply_id": "r1", "content": "agree"}], "total": 1}
    add("feishu_list_replies", "feishu_drive_list_comment_replies",
        {"file_token": "f-1", "comment_id": "c1"},
        _drive_call(fdrive._handle_list_replies, {"file_token": "f-1", "comment_id": "c1"}, replies), replies)
    with patch.object(fdrive, "get_client", lambda: object()):
        add("feishu_list_replies_missing", "feishu_drive_list_comment_replies",
            {"file_token": "f-1", "comment_id": ""},
            fdrive._handle_list_replies({"file_token": "f-1", "comment_id": ""}), None, local=True)

    replied = {"reply_id": "r2"}
    add("feishu_reply_comment", "feishu_drive_reply_comment",
        {"file_token": "f-1", "comment_id": "c1", "content": " thanks "},
        _drive_call(fdrive._handle_reply_comment,
                    {"file_token": "f-1", "comment_id": "c1", "content": " thanks "},
                    replied), replied)
    with patch.object(fdrive, "get_client", lambda: object()):
        add("feishu_reply_comment_missing", "feishu_drive_reply_comment",
            {"file_token": "f-1", "comment_id": "c1", "content": ""},
            fdrive._handle_reply_comment({"file_token": "f-1", "comment_id": "c1", "content": ""}),
            None, local=True)

    added = {"comment_id": "c2"}
    add("feishu_add_comment", "feishu_drive_add_comment",
        {"file_token": "f-1", "content": "nice"},
        _drive_call(fdrive._handle_add_comment, {"file_token": "f-1", "content": "nice"},
                    added), added)
    with patch.object(fdrive, "get_client", lambda: object()):
        add("feishu_add_comment_missing", "feishu_drive_add_comment",
            {"file_token": "", "content": "x"},
            fdrive._handle_add_comment({"file_token": "", "content": "x"}), None, local=True)

    # ── manage_catalog ──────────────────────────────────────────────────────
    def _catalog_call(args, value, paged):
        call = (lambda *a, **kw: _dump(value)) if paged else (lambda *a, **kw: value)
        target = "install" if args["action"] == "install" else "search"
        with patch.object(catalog_tool, target, call):
            return catalog_tool.manage_catalog(
                args, connection_callback=lambda payload: None, card_surface=True)

    found = {"results": [{"id": "hermes-web", "kind": "plugin", "display": "Hermes Web",
                          "tier": "official", "platforms": ["linux"], "installed": False}],
             "installed_in": "default"}
    add("catalog_search", "manage_catalog", {"action": "search", "query": "web"},
        _catalog_call({"action": "search", "query": "web"}, found, False), found)
    installed = {"results": [{"id": "hermes-web", "status": "installed"}]}
    add("catalog_install", "manage_catalog",
        {"action": "install", "items": [{"kind": "plugin", "id": "hermes-web"}], "reason": "requested"},
        _catalog_call({"action": "install", "items": [{"kind": "plugin", "id": "hermes-web"}]},
                      installed, True), installed)
    add("catalog_bad_kind", "manage_catalog", {"action": "search", "kind": "nope"},
        catalog_tool.manage_catalog({"action": "search", "kind": "nope"}), None, local=True)

    # ── manage_connections ──────────────────────────────────────────────────
    def _conn_call(args, value, mcp=False):
        fake = lambda *a, **kw: _dump(value)
        target = "run_mcp_operation" if mcp else "run_managed_action"
        with patch.object(conn_tool, target, fake):
            return conn_tool.manage_connections(args)

    status = {"success": True, "connectors": []}
    add("connections_status", "manage_connections", {"action": "status"},
        _conn_call({"action": "status"}, status), status)
    mcp_installed = {"success": True, "installed": ["linear"]}
    add("connections_mcp_install", "manage_connections",
        {"action": "install", "connectors": [{"name": "linear", "mcp": True}]},
        _conn_call({"action": "install", "connectors": [{"name": "linear", "mcp": True}]},
                   mcp_installed, mcp=True), mcp_installed)
    add("connections_bad_connectors", "manage_connections", {"connectors": 123},
        conn_tool.manage_connections({"connectors": 123}), None, local=True)
    add("connections_mcp_misroute", "manage_connections",
        {"action": "install", "connectors": ["gmail"]},
        conn_tool.manage_connections({"action": "install", "connectors": ["gmail"]}), None, local=True)
    add("connections_bad_action", "manage_connections", {"action": "frobnicate"},
        conn_tool.manage_connections({"action": "frobnicate"}), None, local=True)

    # ── react_to_message ────────────────────────────────────────────────────
    def _react_call(args, reaction_at, row_id):
        reaction = types.SimpleNamespace(emoji=args.get("emoji", ""), author="agent",
                                         at=reaction_at, seen=False)
        class _Messages:
            def latest_row_id(self, key, role, offset):
                return row_id

            def message_role(self, key, rid):
                return "user"

            def set_reaction(self, key, rid, emoji, author):
                return [] if not emoji else [reaction]

        class _Persistence:
            messages = _Messages()

            def close(self):
                return None

        with patch.object(react, "get_session_env", lambda key, default="": "sess-1"), \
                patch.object(react, "_open_session_db", lambda: _Persistence()), \
                patch.object(desktop_ui, "emit", lambda *a, **kw: True):
            return react.react_to_message_tool(**args)

    reacted = {"success": True, "row_id": 42,
               "reactions": [{"emoji": "😂", "author": "agent", "at": "2026-01-01T00:00:00Z"}]}
    add("react_add", "react_to_message", {"emoji": "😂"},
        _react_call({"emoji": "😂"}, "2026-01-01T00:00:00Z", 42), reacted)
    retracted = {"success": True, "row_id": 7, "reactions": []}
    add("react_retract", "react_to_message", {"emoji": "", "message_row_id": 7},
        _react_call({"emoji": "", "message_row_id": 7}, "2026-01-01T00:00:00Z", 7), retracted)

    return cases


def _normalize(value):
    if isinstance(value, str):
        for spelling in (_HERMES_HOME, _HERMES_HOME.replace("\\", "\\\\"),
                         _HERMES_HOME.replace("\\", "/")):
            value = value.replace(spelling, "<TMP>")
        return value
    if isinstance(value, list):
        return [_normalize(item) for item in value]
    if isinstance(value, dict):
        return {key: _normalize(item) for key, item in value.items()}
    return value


def _schemas() -> dict:
    defs = model_tools.get_tool_definitions(
        enabled_toolsets=TOOLSETS, skip_tool_search_assembly=True)
    functions = [item["function"] if "function" in item else item for item in defs]
    schemas = {item["name"]: item for item in functions if item["name"] in TOOLS}
    miss = set(TOOLS) - set(schemas)
    if miss:
        raise AssertionError(f"missing schemas for {sorted(miss)}")
    return _normalize(schemas)


def _schema_patches():
    """Patches needed so get_tool_definitions() exposes every recorded tool."""
    return (
        patch.object(registry_mod, "_call_check_fn", lambda fn, **kw: True),
        patch.object(dt, "_get_bot_token", lambda: "fake-token"),
        patch.object(dt, "_detect_capabilities_nonblocking", lambda token: {"detected": False}),
        patch.object(dt, "_load_allowed_actions_config", lambda: None),
    )


def main() -> None:
    with contextlib.ExitStack() as stack:
        for p in _schema_patches():
            stack.enter_context(p)
        schemas = _schemas()
        cases = _cases()
    cases = _normalize(cases)
    doc = {
        "schemas": schemas,
        "cases": cases,
        "meta": {
            "toolsets": TOOLSETS,
            "check_fn_forced_true": True,
            "discord_schema_inputs_pinned": True,
            "temp_home_normalized_to": "<TMP>",
            "ported": {
                tool: "exact schema + local validation + injected platform backend result "
                      "(PARTIAL: no live Discord/Feishu client, catalog store or reaction session)"
                for tool in TOOLS
            },
        },
    }
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(doc, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({len(cases)} cases, {len(schemas)} schemas)")


if __name__ == "__main__":
    main()
