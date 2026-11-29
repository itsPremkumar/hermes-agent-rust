"""Record deterministic MATRIX adapter decision cases for Rust parity.

Reads only local source: the pinned Python Matrix adapter modules are parsed with
``ast`` and asserted against the literals this decision core depends on, then a
pure Python MIRROR of the eight decisions emits the expected verdicts. No network,
no credentials, no mautrix client, no user state, no clock. Writes
``migration/fixtures/gateway_matrix.json``.

The mirror deliberately re-implements the same pure decision as
``rust/hermes_backend/src/gateway_matrix.rs``; the AST assertions below are what
keep that mirror honest against the real source. Field NAMES are NOT copied here
— ``rust/hermes_contracts/src/gateway_adapters.rs`` is the field-name mirror and
this fixture only records decision facts/verdicts.

Run with the pinned test python:
  <test python> migration/gen_gateway_matrix_fixtures.py
"""

from __future__ import annotations

import ast
import copy
import json
import sys
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

FIXTURE = _REPO / "migration" / "fixtures" / "gateway_matrix.json"
ADAPTER = _REPO / "plugins" / "platforms" / "matrix" / "adapter.py"
VOICE = _REPO / "plugins" / "platforms" / "matrix" / "voice_mention.py"
TARGETS = _REPO / "plugins" / "platforms" / "matrix" / "send_targets.py"

GENERATED_BY = "migration/gen_gateway_matrix_fixtures.py"
BOT_USER_ID = "@hermes:example.org"
ROOM_ID = "!r:example.org"


# --------------------------------------------------------------------------- #
# AST grounding: assert the source literals the mirror + Rust core depend on
# --------------------------------------------------------------------------- #
def _tree(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"))


def _const(tree: ast.Module, name: str) -> Any:
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == name:
                    return ast.literal_eval(node.value)
        if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name) and node.target.id == name:
            if node.value is not None:
                return ast.literal_eval(node.value)
    raise AssertionError(f"literal {name} not found in pinned source")


def _func(tree: ast.Module, name: str) -> ast.AST:
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    raise AssertionError(f"function {name} not found in pinned source")


def _call_default(tree: ast.Module, func_name: str, call_name: str) -> Any:
    node = _func(tree, func_name)
    for sub in ast.walk(node):
        if isinstance(sub, ast.Call):
            fn = sub.func
            name = fn.id if isinstance(fn, ast.Name) else (fn.attr if isinstance(fn, ast.Attribute) else "")
            if name == call_name and sub.args:
                return ast.literal_eval(sub.args[-1])
    raise AssertionError(f"{call_name} call in {func_name} not found")


def _regex_pattern(tree: ast.Module, name: str) -> str:
    """Literal pattern passed to ``re.compile`` for a module-level constant."""
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                if isinstance(target, ast.Name) and target.id == name and isinstance(node.value, ast.Call):
                    return ast.literal_eval(node.value.args[0])
    raise AssertionError(f"re.compile literal {name} not found in pinned source")


def _class_attr(tree: ast.Module, cls: str, attr: str) -> Any:
    for node in ast.walk(tree):
        if isinstance(node, ast.ClassDef) and node.name == cls:
            for item in node.body:
                if isinstance(item, ast.Assign):
                    for target in item.targets:
                        if isinstance(target, ast.Name) and target.id == attr:
                            return ast.literal_eval(item.value)
    raise AssertionError(f"{cls}.{attr} not found")


def assert_source_grounding() -> None:
    """Fail loudly if the pinned Python drifts from the decisions recorded here."""
    adapter_tree = _tree(ADAPTER)
    voice_tree = _tree(VOICE)
    targets_tree = _tree(TARGETS)
    adapter_src = ADAPTER.read_text(encoding="utf-8")
    voice_src = VOICE.read_text(encoding="utf-8")
    targets_src = TARGETS.read_text(encoding="utf-8")

    # Command translation: the exact bang-command regex and typed prefix.
    assert _regex_pattern(adapter_tree, "_MATRIX_BANG_COMMAND_RE") == r"^!([A-Za-z][A-Za-z0-9_-]*)(?=$|\s)(.*)$"
    assert _class_attr(adapter_tree, "MatrixAdapter", "typed_command_prefix") == "!"
    assert "_resolve_matrix_bang_command(match.group(1))" in adapter_src
    assert 'f"/{resolved}{match.group(2) or \'\'}"' in adapter_src

    # Event routing constants + registered handlers.
    assert _const(adapter_tree, "_MAX_CONTENT_BYTES") == 45_000
    assert _const(adapter_tree, "_STARTUP_GRACE_SECONDS") == 5
    assert _const(adapter_tree, "_MAX_CONTENT_BYTES") // 3 == 15_000
    for registration in (
        "client.add_event_handler(EventType.ROOM_MESSAGE, self._on_room_message",
        "client.add_event_handler(EventType.REACTION, self._on_reaction",
        "client.add_event_handler(IntEvt.INVITE, self._on_invite",
    ):
        assert registration in adapter_src, registration
    assert 'relates_to.get("rel_type") == "m.replace"' in adapter_src
    assert 'msgtype == "m.notice" and not self._process_notices' in adapter_src
    assert 'msgtype in ("m.image", "m.audio", "m.video", "m.file")' in adapter_src
    assert 'msgtype in ("m.text", "m.notice")' in adapter_src
    assert "deque(maxlen=1000)" in adapter_src

    # Mention / room gates: authoritative m.mentions, DM member threshold, truthy set.
    assert "mentions.get(\"user_ids\")" in adapter_src
    assert "matrix.to/#/" in adapter_src
    assert "member_count is not None and member_count <= 2" in adapter_src
    assert '("true", "1", "yes")' in adapter_src
    assert _call_default(adapter_tree, "_parse_require_mention", "_extra_or_secret") is True
    assert _call_default(adapter_tree, "_parse_thread_require_mention", "_extra_or_secret") is False
    assert "body.startswith(\"/\")" in adapter_src

    # Thread / reply identity.
    assert 'relates_to.get("rel_type") == "m.thread"' in adapter_src
    assert "body.startswith(\"> \")" in adapter_src
    assert "_MATRIX_REPLY_FALLBACK_PILL_RE" in adapter_src
    assert '"rel_type"' in adapter_src and '"is_falling_back"' in adapter_src

    # Media classification + sizing.
    assert "MessageType.PHOTO" in adapter_src and "MessageType.DOCUMENT" in adapter_src
    assert 'event_mimetype or "image/png"' in adapter_src
    assert 'event_mimetype or "audio/ogg"' in adapter_src
    assert 'event_mimetype or "video/mp4"' in adapter_src
    assert 'event_mimetype or "application/octet-stream"' in adapter_src
    assert "max(500, min(value, MATRIX_MAX_MESSAGE_LENGTH_CEILING))" in adapter_src
    assert '"m.audio", "m.file", "m.video"' in adapter_src
    assert "org.matrix.msc3245.voice" in voice_src
    assert _const(voice_tree, "MAX_PARKED_PER_SENDER") == 4
    assert _const(voice_tree, "CLAIM_WINDOW_SECONDS") == 120.0

    # Outbound target parsing.
    assert 'rfind(":$")' in targets_src
    assert "split_idx > 0" in targets_src


# --------------------------------------------------------------------------- #
# Pure Python mirror of rust/hermes_backend/src/gateway_matrix.rs
# --------------------------------------------------------------------------- #
WORD = set("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_")
TRUTHY = {"true", "1", "yes"}
PUNCT = set(".,;:!?")
IMAGE_EXTS = (".jpg", ".jpeg", ".png", ".gif", ".webp", ".bmp", ".svg", ".heic", ".heif", ".avif")
MEDIA_EXTS = (
    ".ogg", ".oga", ".opus", ".m4a", ".mp3", ".wav", ".flac", ".aac", ".amr", ".mp4", ".webm", ".mov", ".mkv",
)
TEXT_MSGTYPES = ("m.text", "m.notice")
MEDIA_MSGTYPES = ("m.image", "m.audio", "m.video", "m.file")
DEFAULT_MAX_MESSAGE_LENGTH = 15_000
MIN_MAX_MESSAGE_LENGTH = 500
DEFAULT_MAX_MEDIA_BYTES = 100 * 1024 * 1024
SEEN_EVENT_MAX = 1_000


def normalize_profile(raw: str) -> str | None:
    trimmed = raw.strip()
    if not trimmed:
        return None
    if trimmed.lower() == "default":
        return "default"
    return trimmed.lower()


def profile_guard(facts: dict[str, Any]) -> dict[str, Any]:
    profile = normalize_profile(facts["bound_profile"])
    if profile is None:
        return {"verdict": "dropped_unbound", "profile": None}
    if not facts["first_party"]:
        return {"verdict": "dropped_foreign_adapter", "profile": None}
    served = [p for entry in facts["served_profiles"] if (p := normalize_profile(entry)) is not None]
    if profile not in served:
        return {"verdict": "dropped_unserved", "profile": None}
    if not facts["room_id"] or not facts["room_known"]:
        return {"verdict": "dropped_unknown_room", "profile": None}
    return {"verdict": "bound", "profile": profile}


def classify_event_type(event_type: str, membership: str) -> str:
    key = event_type.strip().lower()
    if key == "m.room.message":
        return "room_message"
    if key == "m.reaction":
        return "reaction"
    if key == "m.room.member":
        return "invite" if membership.strip().lower() == "invite" else "room_member"
    if key == "m.room.redaction":
        return "redaction"
    if key == "m.room.encrypted":
        return "encrypted"
    return "unsupported"


def route_event(facts: dict[str, Any]) -> dict[str, Any]:
    kind = classify_event_type(facts["event_type"], facts["membership"])
    guard = facts["guard_verdict"]
    if guard != "bound":
        verdict = "dropped_guard"
    elif kind == "redaction":
        verdict = "dropped_redaction"
    elif kind == "encrypted":
        verdict = "dropped_encrypted"
    elif kind == "room_member":
        verdict = "dropped_non_invite_member"
    elif kind == "unsupported":
        verdict = "dropped_unsupported"
    elif kind == "invite":
        if facts["is_self_sender"]:
            verdict = "dropped_self"
        elif facts["is_system_sender"]:
            verdict = "dropped_system_sender"
        elif facts["sender_ignored"]:
            verdict = "dropped_ignored_sender"
        else:
            verdict = "handle_invite"
    elif kind == "reaction":
        if facts["is_self_sender"]:
            verdict = "dropped_self"
        elif facts["is_duplicate"]:
            verdict = "dropped_duplicate"
        else:
            verdict = "handle_reaction"
    else:
        if facts["is_self_sender"]:
            verdict = "dropped_self"
        elif facts["is_system_sender"]:
            verdict = "dropped_system_sender"
        elif facts["sender_ignored"]:
            verdict = "dropped_ignored_sender"
        elif not facts["room_allowed"]:
            verdict = "dropped_room"
        elif facts["is_duplicate"]:
            verdict = "dropped_duplicate"
        elif facts["event_ts"] and facts["event_ts"] < facts["startup_ts"] - 5.0:
            verdict = "dropped_old"
        elif facts["rel_type"] == "m.replace":
            verdict = "dropped_edit"
        elif facts["msgtype"] == "m.notice" and not facts["process_notices"]:
            verdict = "dropped_notice"
        elif facts["msgtype"] in MEDIA_MSGTYPES:
            verdict = "handle_media"
        elif facts["msgtype"] in TEXT_MSGTYPES:
            verdict = "handle_text"
        else:
            verdict = "dropped_unsupported"
    return {"kind": kind, "verdict": verdict, "guard": guard}


def parse_bang(text: str) -> tuple[str, str] | None:
    if not text.startswith("!"):
        return None
    rest = text[1:]
    if not rest or rest[0] not in "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ":
        return None
    end = 1
    for idx in range(1, len(rest)):
        ch = rest[idx]
        if ch.isascii() and (ch.isalnum() or ch in "_-"):
            end = idx + 1
        elif ch.isspace():
            return rest[:idx], rest[idx:]
        else:
            return None
    return rest[:end], ""


def translate_command(facts: dict[str, Any]) -> dict[str, Any]:
    parsed = parse_bang(facts["body"])
    if parsed is None:
        return {"verdict": "plain_text", "prompt": facts["body"], "token": None}
    name, tail = parsed
    lower = name.lower()
    dashed = lower.replace("_", "-")
    candidates = [lower] + ([dashed] if dashed != lower else [])
    resolved = next((c for c in candidates if c in facts["known_commands"]), None)
    if resolved is None:
        resolved = next((c for c in candidates if f"/{c}" in facts["known_skills"]), None)
    if resolved is None:
        return {"verdict": "plain_text", "prompt": facts["body"], "token": None}
    return {"verdict": "command", "prompt": f"/{resolved}{tail}", "token": resolved}


def contains_word(haystack: str, needle: str) -> bool:
    if not needle:
        return False
    lower_hay = haystack.lower()
    token = needle.lower()
    start = 0
    while start + len(token) <= len(lower_hay):
        idx = lower_hay.find(token, start)
        if idx < 0:
            return False
        before = idx == 0 or lower_hay[idx - 1] not in WORD
        after = idx + len(token)
        if before and (after == len(lower_hay) or lower_hay[after] not in WORD):
            return True
        start = idx + 1
    return False


def user_localpart(user_id: str) -> str:
    if ":" not in user_id:
        return ""
    local = user_id.split(":", 1)[0]
    return local[1:] if local.startswith("@") else local


def strip_at_localpart(body: str, token: str) -> str:
    if not token:
        return body
    out: list[str] = []
    i = 0
    low_token = token.lower()
    low_body = body.lower()
    while i < len(body):
        matches = (
            low_body.startswith(low_token, i)
            and (i == 0 or low_body[i - 1] not in WORD)
            and (i + len(token) == len(low_body) or low_body[i + len(token)] not in WORD)
        )
        if matches:
            i += len(token)
        else:
            out.append(body[i])
            i += 1
    return "".join(out)


def normalize_mention_spacing(body: str) -> str:
    collapsed: list[str] = []
    i = 0
    while i < len(body):
        if body[i] in " \t":
            while i < len(body) and body[i] in " \t":
                i += 1
            collapsed.append(" ")
        else:
            collapsed.append(body[i])
            i += 1
    out: list[str] = []
    k = 0
    while k < len(collapsed):
        if collapsed[k].isspace():
            j = k
            while j < len(collapsed) and collapsed[j].isspace():
                j += 1
            if j == len(collapsed) or collapsed[j] not in PUNCT:
                out.append(collapsed[k])
            k = j
        else:
            out.append(collapsed[k])
            k += 1
    return "".join(out).strip()


def is_bot_mentioned(body: str, formatted_body: str, mention_ids: list[str], bot_id: str) -> bool:
    if bot_id and bot_id in mention_ids:
        return True
    if not body and not formatted_body:
        return False
    if bot_id and bot_id in body:
        return True
    if contains_word(body, user_localpart(bot_id)):
        return True
    return bool(bot_id and formatted_body and f"matrix.to/#/{bot_id}" in formatted_body)


def strip_mention(body: str, bot_id: str) -> str:
    without_id = body.replace(bot_id, "") if bot_id else body
    localpart = user_localpart(bot_id)
    without_token = strip_at_localpart(without_id, f"@{localpart}") if localpart else without_id
    return normalize_mention_spacing(without_token)


def decide_mention_auth(facts: dict[str, Any]) -> dict[str, Any]:
    bot_id = facts["bot_user_id"]
    body = facts["body"]
    mentioned = is_bot_mentioned(body, facts["formatted_body"], facts["mention_user_ids"], bot_id)
    stripped = strip_mention(body, bot_id) if mentioned and facts["require_mention"] else body
    guard = facts["guard_verdict"]
    if guard != "bound":
        verdict = "dropped_guard"
    elif not facts["sender_authorized"]:
        verdict = "dropped_unauthorized_sender"
    elif (
        not facts["is_dm"]
        and facts["allowed_rooms"]
        and facts["room_id"] not in facts["allowed_rooms"]
    ):
        verdict = "dropped_room_not_allowed"
    elif not facts["is_dm"]:
        is_free = facts["room_id"] in facts["free_rooms"]
        if (
            facts["require_mention"]
            and not is_free
            and not facts["in_bot_thread"]
            and not mentioned
            and not body.startswith("/")
        ):
            verdict = "dropped_no_mention"
        elif facts["thread_require_mention"] and facts["in_bot_thread"] and not is_free and not mentioned:
            verdict = "dropped_thread_no_mention"
        else:
            verdict = "admitted"
    else:
        verdict = "admitted"
    return {
        "verdict": verdict,
        "is_mentioned": mentioned,
        "stripped_body": stripped,
        "guard": guard,
    }


def extract_reply_fallback(body: str) -> tuple[str | None, str | None]:
    if not body.startswith("> "):
        return None, None
    quoted: list[str] = []
    author: str | None = None
    for line in body.split("\n"):
        if not line.startswith("> "):
            break
        raw = line[2:]
        trimmed = raw.lstrip()
        content = raw
        if author is None and trimmed.startswith("<@") and ">" in trimmed:
            pos = trimmed.find(">")
            # `_MATRIX_REPLY_FALLBACK_PILL_RE` group(1) is `(@[^>]+)` — keep the `@`.
            author = trimmed[1:pos]
            content = trimmed[pos + 1:].lstrip()
        quoted.append(content)
    joined = "\n".join(quoted)
    return (joined.strip() or None), author


def strip_reply_fallback(body: str) -> str:
    if not body.startswith("> "):
        return body
    kept: list[str] = []
    past = False
    for line in body.split("\n"):
        if not past:
            if line.startswith("> ") or line == ">":
                continue
            past = True
            if line == "":
                continue
        kept.append(line)
    return "\n".join(kept) if kept else body


def resolve_thread_identity(facts: dict[str, Any]) -> dict[str, Any]:
    thread_id = (
        facts["relates_event_id"]
        if facts["rel_type"] == "m.thread" and facts["relates_event_id"]
        else None
    )
    synthetic = False
    if not thread_id:
        if facts["is_dm"]:
            make_thread = (facts["dm_mention_threads"] and facts["is_mentioned"]) or facts["dm_auto_thread"]
        else:
            make_thread = facts["session_scope"] == "thread" or (
                facts["session_scope"] != "room" and facts["auto_thread"]
            )
        if make_thread:
            thread_id = facts["event_id"]
            synthetic = True
    body = facts["body"]
    reply_to = text = author = None
    if facts["in_reply_to_event_id"]:
        reply_to = facts["in_reply_to_event_id"]
        if body.startswith("> "):
            text, author = extract_reply_fallback(body)
            body = strip_reply_fallback(body)
    relation_fields: list[str] = []
    if reply_to:
        relation_fields.append("m.in_reply_to")
    if thread_id:
        relation_fields.extend(["rel_type", "event_id", "is_falling_back"])
        if not reply_to:
            relation_fields.append("m.in_reply_to")
    return {
        "thread_id": thread_id,
        "synthetic_thread": synthetic,
        "reply_to_message_id": reply_to,
        "reply_to_text": text,
        "reply_to_author_id": author,
        "stripped_body": body,
        "relation_fields": relation_fields,
    }


def looks_like_transport_filename(text: str, exts: tuple[str, ...], reject_spaces: bool) -> bool:
    candidate = text.strip()
    if not candidate or "\n" in candidate or candidate.endswith("/"):
        return False
    if reject_spaces and any(ch.isspace() for ch in candidate):
        return False
    if "/" in candidate or "\\" in candidate:
        return False
    suffix = candidate[candidate.rfind("."):].lower() if "." in candidate else ""
    return bool(suffix and suffix in exts)


def is_bare_media_filename(msgtype: str, body: str) -> bool:
    if msgtype == "m.image":
        return looks_like_transport_filename(body, IMAGE_EXTS, False)
    return msgtype in ("m.audio", "m.file", "m.video") and looks_like_transport_filename(body, MEDIA_EXTS, True)


def resolve_max_message_length(configured: int) -> int:
    if configured == 0:
        return DEFAULT_MAX_MESSAGE_LENGTH
    return max(MIN_MAX_MESSAGE_LENGTH, min(configured, DEFAULT_MAX_MESSAGE_LENGTH))


def decide_media(facts: dict[str, Any]) -> dict[str, Any]:
    max_bytes = facts["max_media_bytes"] or DEFAULT_MAX_MEDIA_BYTES
    mention_fields: list[str] = []
    if facts["outbound_mention_user_ids"]:
        mention_fields.append("user_ids")
    if facts["allow_room_mentions"] and facts["has_outbound_room_mention"]:
        mention_fields.append("room")
    chunk = resolve_max_message_length(facts["configured_max_message_length"])

    def base(verdict: str) -> dict[str, Any]:
        return {
            "verdict": verdict,
            "media_type": "",
            "is_voice": False,
            "body_is_caption": False,
            "max_message_length": chunk,
            "mention_fields": mention_fields,
        }

    if facts["url"] and not facts["url"].startswith("mxc://"):
        return base("dropped_non_mxc_url")
    if facts["size_bytes"] and facts["size_bytes"] > max_bytes:
        return base("dropped_oversized")
    mimetype = facts["mimetype"]
    msgtype = facts["msgtype"]
    if msgtype == "m.image":
        verdict, media_type, is_voice = "photo", mimetype or "image/png", False
    elif msgtype == "m.audio":
        verdict = "voice" if facts["voice_marker"] else "audio"
        media_type, is_voice = mimetype or "audio/ogg", facts["voice_marker"]
    elif msgtype == "m.video":
        verdict, media_type, is_voice = "video", mimetype or "video/mp4", False
    else:
        verdict, media_type, is_voice = "document", mimetype or "application/octet-stream", False
    return {
        "verdict": verdict,
        "media_type": media_type,
        "is_voice": is_voice,
        "body_is_caption": not is_bare_media_filename(msgtype, facts["body"]),
        "max_message_length": chunk,
        "mention_fields": mention_fields,
    }


def decide_dedupe(facts: dict[str, Any]) -> dict[str, Any]:
    event_id = facts["event_id"]
    if not event_id:
        return {"verdict": "no_key", "key": None, "evicted": None}
    if event_id in facts["seen_event_ids"]:
        return {"verdict": "duplicate", "key": event_id, "evicted": None}
    capacity = facts["capacity"] or SEEN_EVENT_MAX
    evicted = facts["seen_event_ids"][0] if len(facts["seen_event_ids"]) >= capacity else None
    return {"verdict": "admitted", "key": event_id, "evicted": evicted}


def resolve_send_target(facts: dict[str, Any]) -> dict[str, Any]:
    guard = facts["guard_verdict"]
    empty = {
        "verdict": "dropped_malformed_ref",
        "room_id": None,
        "resolved_event_id": None,
        "relation_fields": [],
        "guard": guard,
    }
    if guard != "bound":
        return {**empty, "verdict": "dropped_guard"}
    trimmed = facts["target_ref"].strip()
    split = trimmed.rfind(":$")
    if split > 0:
        # Python slices `split_idx + 1`, so the `$` of `$event` stays in the id.
        room_id, event_id = trimmed[:split], trimmed[split + 1:]
    elif trimmed.startswith("!"):
        room_id, event_id = trimmed, None
    else:
        return empty
    relation_fields: list[str] = []
    if facts["reply_to_event_id"]:
        relation_fields.append("m.in_reply_to")
    if facts["thread_id"]:
        relation_fields.extend(["rel_type", "event_id", "is_falling_back"])
        if not facts["reply_to_event_id"]:
            relation_fields.append("m.in_reply_to")
    return {
        "verdict": "thread" if event_id else "room",
        "room_id": room_id,
        "resolved_event_id": event_id,
        "relation_fields": relation_fields,
        "guard": guard,
    }


# --------------------------------------------------------------------------- #
# Fixture assembly
# --------------------------------------------------------------------------- #
def base_facts() -> dict[str, Any]:
    return {
        "profile": {
            "bound_profile": "default",
            "served_profiles": ["default"],
            "room_id": ROOM_ID,
            "room_known": True,
            "first_party": True,
        },
        "event": {
            "event_type": "m.room.message",
            "membership": "join",
            "msgtype": "m.text",
            "rel_type": "",
            "is_self_sender": False,
            "is_system_sender": False,
            "sender_ignored": False,
            "room_allowed": True,
            "is_duplicate": False,
            "event_ts": 100.0,
            "startup_ts": 0.0,
            "process_notices": False,
            "guard_verdict": "bound",
        },
        "command": {"body": "hello world", "known_commands": [], "known_skills": []},
        "mention": {
            "bot_user_id": BOT_USER_ID,
            "body": "hello world",
            "formatted_body": "",
            "mention_user_ids": [],
            "is_dm": False,
            "room_id": ROOM_ID,
            "allowed_rooms": [],
            "free_rooms": [],
            "require_mention": True,
            "thread_require_mention": False,
            "in_bot_thread": False,
            "sender_authorized": True,
            "guard_verdict": "bound",
        },
        "thread": {
            "rel_type": "",
            "relates_event_id": "",
            "in_reply_to_event_id": "",
            "body": "hello world",
            "is_dm": False,
            "is_mentioned": False,
            "session_scope": "auto",
            "auto_thread": True,
            "dm_auto_thread": False,
            "dm_mention_threads": False,
            "event_id": "$evt1",
        },
        "media": {
            "msgtype": "m.text",
            "mimetype": "",
            "voice_marker": False,
            "body": "hello world",
            "url": "",
            "size_bytes": 0,
            "max_media_bytes": 0,
            "configured_max_message_length": 0,
            "allow_room_mentions": False,
            "outbound_mention_user_ids": [],
            "has_outbound_room_mention": False,
        },
        "dedupe": {"event_id": "$evt1", "seen_event_ids": [], "capacity": 0},
        "target": {
            "target_ref": ROOM_ID,
            "reply_to_event_id": "",
            "thread_id": "",
            "guard_verdict": "bound",
        },
    }


def deep_merge(base: dict[str, Any], overrides: dict[str, Any]) -> dict[str, Any]:
    result = copy.deepcopy(base)
    for key, value in overrides.items():
        if isinstance(value, dict) and isinstance(result.get(key), dict):
            result[key] = deep_merge(result[key], value)
        else:
            result[key] = copy.deepcopy(value)
    return result


# Each case is (name, nested overrides). Order is deterministic and load-bearing
# for replay; every verdict variant has at least one literal case.
CASES: list[tuple[str, dict[str, Any]]] = [
    ("event-text", {}),
    ("event-media-image", {"event": {"msgtype": "m.image"}}),
    ("event-reaction", {"event": {"event_type": "m.reaction"}}),
    ("event-invite", {"event": {"event_type": "m.room.member", "membership": "invite"}}),
    ("event-redaction", {"event": {"event_type": "m.room.redaction"}}),
    ("event-encrypted", {"event": {"event_type": "m.room.encrypted"}}),
    ("event-member-not-invite", {"event": {"event_type": "m.room.member", "membership": "leave"}}),
    ("event-unsupported-type", {"event": {"event_type": "m.room.topic"}}),
    ("event-self", {"event": {"is_self_sender": True}}),
    ("event-system-bridge", {"event": {"is_system_sender": True}}),
    ("event-ignored-sender", {"event": {"sender_ignored": True}}),
    ("event-room-not-allowed", {"event": {"room_allowed": False}}),
    ("event-duplicate", {"event": {"is_duplicate": True}}),
    ("event-old", {"event": {"event_ts": 10.0, "startup_ts": 100.0}}),
    ("event-edit", {"event": {"rel_type": "m.replace"}}),
    ("event-notice", {"event": {"msgtype": "m.notice"}}),
    ("event-notice-processed", {"event": {"msgtype": "m.notice", "process_notices": True}}),
    ("event-unbound-profile", {"profile": {"bound_profile": "   "}}),
    ("event-unserved-profile", {"profile": {"bound_profile": "alice"}}),
    ("event-foreign-adapter", {"profile": {"first_party": False}}),
    ("event-unknown-room", {"profile": {"room_known": False}}),
    ("command-gateway-known", {"command": {"body": "!MODEL list", "known_commands": ["model"]}}),
    ("command-skill-known", {"command": {"body": "!arxiv summarize", "known_skills": ["/arxiv"]}}),
    ("command-alias-underscore", {"command": {"body": "!FAST_mode now", "known_commands": ["fast-mode"]}}),
    ("command-unknown-stays-text", {"command": {"body": "!hello there", "known_commands": ["model"]}}),
    ("command-not-bang", {"command": {"body": "/model list"}}),
    ("command-numeric-name", {"command": {"body": "!123 go", "known_commands": ["123"]}}),
    (
        "mention-authoritative",
        {"mention": {"body": "please help", "mention_user_ids": [BOT_USER_ID]}},
    ),
    ("mention-localpart-stripped", {"mention": {"body": "hi @hermes please"}}),
    ("mention-required-missing", {"mention": {"body": "hello there"}}),
    ("mention-room-not-allowed", {"mention": {"allowed_rooms": ["!other:example.org"]}}),
    ("mention-dm-exempt", {"mention": {"is_dm": True, "body": "hello there"}}),
    ("mention-free-room", {"mention": {"free_rooms": [ROOM_ID], "body": "hello there"}}),
    (
        "mention-thread-require",
        {"mention": {"in_bot_thread": True, "thread_require_mention": True, "body": "hello"}},
    ),
    ("mention-command-bypass", {"mention": {"body": "/status"}}),
    ("mention-unauthorized-sender", {"mention": {"sender_authorized": False}}),
    (
        "mention-formatted-pill",
        {
            "mention": {
                "body": "ping",
                "formatted_body": f'<a href="https://matrix.to/#/{BOT_USER_ID}">hermes</a>',
            }
        },
    ),
    (
        "thread-real-root",
        {"thread": {"rel_type": "m.thread", "relates_event_id": "$root", "body": "hello"}},
    ),
    ("thread-synthetic-auto", {"thread": {"body": "hello"}}),
    ("thread-session-room", {"thread": {"body": "hello", "session_scope": "room"}}),
    (
        "thread-dm-mention",
        {"thread": {"is_dm": True, "is_mentioned": True, "dm_mention_threads": True, "body": "hello"}},
    ),
    (
        "thread-reply-pill",
        {
            "thread": {
                "in_reply_to_event_id": "$reply",
                "body": "> <@alice:example.org> quoted\n> more\n\nactual reply",
            }
        },
    ),
    (
        "thread-reply-quote-only",
        {"thread": {"in_reply_to_event_id": "$reply", "body": "> quote\n> more"}},
    ),
    (
        "media-voice",
        {
            "media": {
                "msgtype": "m.audio",
                "voice_marker": True,
                "body": "voice.ogg",
                "url": "mxc://example.org/abc",
            }
        },
    ),
    (
        "media-audio-nonvoice",
        {"media": {"msgtype": "m.audio", "mimetype": "audio/mpeg", "body": "a song"}},
    ),
    ("media-image-caption", {"media": {"msgtype": "m.image", "body": "a photo of cats"}}),
    ("media-image-bare-filename", {"media": {"msgtype": "m.image", "body": "photo.png"}}),
    ("media-video", {"media": {"msgtype": "m.video", "body": "clip.mp4"}}),
    ("media-non-mxc-url", {"media": {"url": "https://example.org/a.png"}}),
    (
        "media-oversized",
        {"media": {"url": "mxc://example.org/abc", "size_bytes": DEFAULT_MAX_MEDIA_BYTES + 1}},
    ),
    ("media-chunk-clamp-high", {"media": {"configured_max_message_length": 99_999}}),
    ("media-chunk-clamp-low", {"media": {"configured_max_message_length": 100}}),
    (
        "media-outbound-mentions",
        {
            "media": {
                "allow_room_mentions": True,
                "outbound_mention_user_ids": [BOT_USER_ID],
                "has_outbound_room_mention": True,
            }
        },
    ),
    (
        "dedupe-new-evicts-oldest",
        {"dedupe": {"event_id": "$new", "seen_event_ids": ["$a", "$b"], "capacity": 2}},
    ),
    ("dedupe-duplicate", {"dedupe": {"event_id": "$a", "seen_event_ids": ["$a"]}}),
    ("dedupe-no-key", {"dedupe": {"event_id": ""}}),
    ("target-room", {}),
    ("target-thread-ref", {"target": {"target_ref": f"{ROOM_ID}:$evt"}}),
    ("target-unbound", {"profile": {"bound_profile": "  "}}),
    ("target-unserved", {"profile": {"bound_profile": "alice"}}),
    ("target-unknown-room", {"profile": {"room_known": False}}),
    ("target-malformed-ref", {"target": {"target_ref": "not-a-room"}}),
]


def decide_all(facts: dict[str, Any]) -> dict[str, Any]:
    """Mirror `hermes_backend::gateway_matrix::decide` field-for-field."""
    guard = profile_guard(facts["profile"])
    injected = copy.deepcopy(facts)
    injected["event"]["guard_verdict"] = guard["verdict"]
    injected["mention"]["guard_verdict"] = guard["verdict"]
    injected["target"]["guard_verdict"] = guard["verdict"]
    return {
        "profile": guard,
        "event": route_event(injected["event"]),
        "command": translate_command(injected["command"]),
        "mention": decide_mention_auth(injected["mention"]),
        "thread": resolve_thread_identity(injected["thread"]),
        "media": decide_media(injected["media"]),
        "dedupe": decide_dedupe(injected["dedupe"]),
        "target": resolve_send_target(injected["target"]),
    }


def build_fixture() -> dict[str, Any]:
    assert_source_grounding()
    cases: list[dict[str, Any]] = []
    for name, overrides in CASES:
        facts = deep_merge(base_facts(), overrides)
        facts["event"]["guard_verdict"] = profile_guard(facts["profile"])["verdict"]
        facts["mention"]["guard_verdict"] = facts["event"]["guard_verdict"]
        facts["target"]["guard_verdict"] = facts["event"]["guard_verdict"]
        cases.append({"name": name, "facts": facts, "expected": decide_all(facts)})
    names = [case["name"] for case in cases]
    assert len(names) == len(set(names)), "duplicate case name"
    counts: dict[str, int] = {}
    for case in cases:
        for field, decision in case["expected"].items():
            key = f"{field}.{decision.get('verdict', 'identity')}"
            counts[key] = counts.get(key, 0) + 1
    return {
        "generated_by": GENERATED_BY,
        "note": (
            "Pure MATRIX adapter decision replay: event routing, !command translation, "
            "mention/room authz, thread/reply identity, media capability, bounded dedupe, "
            "outbound target resolution and fail-closed profile/room guard. No live client."
        ),
        "field_name_mirror": "rust/hermes_contracts/src/gateway_adapters.rs (not duplicated here)",
        "case_count": len(cases),
        "counts": dict(sorted(counts.items())),
        "cases": cases,
    }


def main() -> None:
    fixture = build_fixture()
    FIXTURE.parent.mkdir(parents=True, exist_ok=True)
    FIXTURE.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {FIXTURE} ({fixture['case_count']} cases)")


if __name__ == "__main__":
    main()
