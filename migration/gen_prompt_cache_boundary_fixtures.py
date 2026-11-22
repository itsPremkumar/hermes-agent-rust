"""Record deterministic prompt-cache boundary / scope / invalidation results.

F4 port of the CPU-bound, no-I/O subset of:

* ``agent/prompt_cache_boundary.py`` — ``find_stable_prefix`` (lines 39-58) and the
  LRU/char bounds of ``register_stable_prefix`` (lines 17-36).
* ``agent/prompt_cache_scope.py`` — the deterministic hashing/selection core of
  ``declared_conversation_scope`` (179-181), ``sibling_cache_scope`` (220-231),
  ``is_sibling_cache_scope`` (234-236), ``is_slot_keyed_cache_route`` (247-261),
  ``is_fork_cache_scope`` (264-266) and ``_apply_fork_tag`` (269-282).
* ``agent/cache_bounds.py`` — the eviction *decisions* of ``drop_expired`` (11-14),
  ``evict_oldest`` (18-24) and ``publish_lru`` (27-38).
* ``hermes_cli/observability/shared_metrics_contract.py::CACHE_BREAK_CAUSES`` (659-662)
  and ``shared_metrics_efficiency.py::record_prompt_rebuild`` (347-363) — the real
  cache-invalidation cause vocabulary and the model-switch / prompt-rebuild split.
* ``agent/context_compressor_tail.py::lean_tail_budget`` (26-38) for ``bound_from_budget``.

Every helper below is inlined (with source line citations) rather than imported:
the real helpers are bound to locks, agents, DB handles, clocks or config. Each fact
they need is injected per case; all inputs are literals — no real user home, config,
network, clock, filesystem, lock or LLM call. Byte-identical inputs give byte-identical
outputs, which is the per-conversation prompt-cache invariant.

PARTIAL by design: ``base_url_hostname`` is a lexical host extractor (no full RFC
3986 parsing: no IPv6 brackets, userinfo or percent-decoding). ``cache_boundary`` is
a thin composition that applies the real ``find_stable_prefix`` to a leading run of
messages; there is no Python helper by that name. Memory revisions and steer epochs
are carried as facts but deliberately produce NO cache break — those ride user
messages / tool results and must never break the cached prefix.

Run with the pinned test python:
  <test python> migration/gen_prompt_cache_boundary_fixtures.py
"""

from __future__ import annotations

import hashlib
import json
import sys
from collections import OrderedDict
from pathlib import Path

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

OUT = _REPO / "migration" / "fixtures" / "prompt_cache_boundary.json"

# ---- constants (verbatim values from the cited Python) ----------------------

MAX_PREFIX_ENTRIES = 32  # prompt_cache_boundary.py:17
MAX_PREFIX_CHARS = 4 * 1024 * 1024  # prompt_cache_boundary.py:20
DECLARED_SCOPE_PREFIX = "gwk_"  # prompt_cache_scope.py:22
SIBLING_SCOPE_PREFIX = "sub_"  # prompt_cache_scope.py:23
FORK_SCOPE_SEPARATOR = "::"  # prompt_cache_scope.py:241
GROK_AGGREGATOR_MODEL_PREFIXES = ("x-ai/grok-", "xai/grok-")  # prompt_cache_scope.py:244

TAIL_MAX_THRESHOLD_FRACTION = 0.50  # context_compressor_tail.py:23
MIN_SUMMARY_TOKENS = 2000  # context_compressor.py:757
LEAN_TAIL_FLOOR_TOKENS = 10_000  # context_compressor.py:856
LEAN_TAIL_CAP_TOKENS = 25_000  # context_compressor.py:857

# shared_metrics_contract.py:659-662 — the only real cause codes.
CACHE_BREAK_CAUSES = (
    "cache_expired",
    "compression",
    "model_switch",
    "provider_reported_miss",
    "system_prompt_rebuild",
    "toolset_change",
)


# ---- verbatim pure ports ---------------------------------------------------


def find_stable_prefix(content: str, prefixes: list[str]) -> str | None:
    """prompt_cache_boundary.py:39-58 — longest registered *proper* prefix with a
    non-whitespace tail. The LRU refresh is a process side effect and is omitted;
    ``prefixes`` is injected in registration order. A hit requires a non-empty,
    non-whitespace tail so the split never yields an empty Anthropic text block."""
    best = None
    for prefix in prefixes:
        if (
            content.startswith(prefix)
            and content[len(prefix):].strip()
            and (best is None or len(prefix) > len(best))
        ):
            best = prefix
    return best


def bound_prefixes(order: list[str], max_entries: int, max_chars: int) -> list[str]:
    """prompt_cache_boundary.py:28-36 — the retained registry after registering
    ``order`` in sequence. Newest always kept so one oversized scaffold still gets
    a boundary. Pure: no lock, no module global."""
    prefixes: OrderedDict[str, None] = OrderedDict()
    for prefix in order:
        if not prefix:
            continue
        prefixes[prefix] = None
        prefixes.move_to_end(prefix)
        while len(prefixes) > max_entries:
            prefixes.popitem(last=False)
        while len(prefixes) > 1 and sum(map(len, prefixes)) > max_chars:
            prefixes.popitem(last=False)
    return list(prefixes)


def cache_boundary(messages: list[dict], prefixes: list[str]) -> dict | None:
    """Composition over ``find_stable_prefix`` (no Python helper by this name).

    The cacheable prefix is the leading run of messages whose content starts with
    a registered stable scaffold. Returns ``{"message_index": N, "prefix_chars": M}``
    where ``message_index`` is the count of such leading messages (the first volatile
    message's index) and ``prefix_chars`` is the sum of their longest-match lengths
    (the character split point). ``None`` when the very first message is volatile."""
    index = 0
    chars = 0
    for message in messages:
        match = find_stable_prefix(message["content"], prefixes)
        if match is None:
            break
        index += 1
        chars += len(match)
    if index == 0:
        return None
    return {"message_index": index, "prefix_chars": chars}


def _digest(carrier: str) -> str:
    """hashlib.sha256(carrier.encode('utf-8', errors='replace')).hexdigest()[:24].

    Rust String values are valid UTF-8, so errors='replace' cannot trigger."""
    return hashlib.sha256(carrier.encode("utf-8", errors="replace")).hexdigest()[:24]


def declared_conversation_scope(source: str, key: str, generation: str) -> str | None:
    """prompt_cache_scope.py:178-181 — ``gwk_<sha256[:24]>`` of ``source|key|generation``.
    Returns None when no gateway key is declared (the caller falls back to lineage)."""
    if not key.strip():
        return None
    carrier = f"{source}|{key}|{generation}"
    return f"{DECLARED_SCOPE_PREFIX}{_digest(carrier)}"


def sibling_cache_scope(parent_scope: str) -> str | None:
    """prompt_cache_scope.py:220-231 — ``sub_<sha256[:24]>`` of the parent's scope."""
    if not parent_scope:
        return None
    return f"{SIBLING_SCOPE_PREFIX}{_digest(parent_scope)}"


def is_sibling_cache_scope(scope: str) -> bool:
    """prompt_cache_scope.py:234-236."""
    return scope.startswith(SIBLING_SCOPE_PREFIX)


def is_fork_cache_scope(scope: str) -> bool:
    """prompt_cache_scope.py:264-266."""
    return FORK_SCOPE_SEPARATOR in scope


def base_url_hostname(base_url: str) -> str:
    """utils/urls.py:6-23 — lexical hostname extractor (PARTIAL: no full RFC 3986)."""
    raw = base_url.strip()
    if not raw:
        return ""
    if "://" in raw:
        host = raw.split("://", 1)[1]
    else:
        host = raw[2:] if raw.startswith("//") else raw
    host = host.split("/", 1)[0].split("?", 1)[0].split("#", 1)[0]
    if "@" in host:
        host = host.rsplit("@", 1)[1]
    host = host.split(":", 1)[0]
    return host.lower().rstrip(".")


def is_slot_keyed_cache_route(provider: str, model: str, base_url: str = "") -> bool:
    """prompt_cache_scope.py:247-261."""
    if str(provider or "").strip().lower() in {"xai", "xai-oauth"}:
        return True
    if base_url_hostname(str(base_url or "")) == "api.x.ai":
        return True
    return str(model or "").strip().lower().startswith(GROK_AGGREGATOR_MODEL_PREFIXES)


def apply_fork_tag(
    scope: str,
    tag: str,
    compression_count: int,
    provider: str,
    model: str,
    base_url: str,
) -> str:
    """prompt_cache_scope.py:269-282 (``_apply_fork_tag``)."""
    if not scope or not tag:
        return scope
    if compression_count < 1:
        return scope
    if not is_slot_keyed_cache_route(provider, model, base_url):
        return scope
    return f"{scope}{FORK_SCOPE_SEPARATOR}{tag}"


def cache_scope_key(f: dict) -> str:
    """Composition mirroring ``resolve_prompt_cache_scope`` (prompt_cache_scope.py:184-217)
    but fully injected: no agent, memo attribute, DB or off-loop walk."""
    provider, model, base_url = f["provider"], f["model"], f["base_url"]
    inherited = f["inherited_scope"]
    slot_keyed = is_slot_keyed_cache_route(provider, model, base_url)
    if is_sibling_cache_scope(inherited) and slot_keyed:
        inherited = ""
    if inherited:
        return apply_fork_tag(
            inherited, f["fork_tag"], f["compression_count"], provider, model, base_url
        )
    sid = f["session_id"]
    if not sid:
        return ""
    root = declared_conversation_scope(f["source"], f["gateway_session_key"], f["generation"])
    if root is None:
        root = f["lineage_root"] or None
    scope = root or sid
    return apply_fork_tag(
        scope, f["fork_tag"], f["compression_count"], provider, model, base_url
    )


def expired_keys(keys: list[str], stamps: dict, ttl: int, now: int) -> list[str]:
    """cache_bounds.py:11-14 — keys ``drop_expired`` would pop (missing stamp = 0)."""
    return [k for k in keys if now - stamps.get(k, 0) >= ttl]


def evict_key_for(cache: dict, key: str, limit: int) -> str | None:
    """cache_bounds.py:18-24 — key ``evict_oldest`` would drop for a NEW ``key``."""
    if key in cache or len(cache) < limit:
        return None
    return min(list(cache.items()), key=lambda item: item[1])[0]


def lru_evicted(order: list[str], key: str, limit: int) -> list[str]:
    """cache_bounds.py:27-38 — keys ``publish_lru`` would evict (insertion order = LRU)."""
    table: OrderedDict[str, None] = OrderedDict((k, None) for k in order)
    table.pop(key, None)
    table[key] = None
    evicted: list[str] = []
    while len(table) > limit:
        stale = next(iter(table))
        evicted.append(stale)
        table.pop(stale, None)
    return evicted


def classify_cache_invalidation(before: dict, after: dict) -> list[str]:
    """Cache-break cause codes derived from the real call sites.

    * cache_expired — cache_bounds.py TTL rule (``now - created_at >= ttl``).
    * compression — committed compaction (shared_metrics_events.py:108).
    * model_switch / system_prompt_rebuild — record_prompt_rebuild (347-363): a
      changed prompt with a changed Model/Provider identity is a model switch; a
      changed prompt alone (or a null/empty stored prompt) is a rebuild.
    * toolset_change — conversation_loop.py:872, delegation_backends.py:144.
    * provider_reported_miss — provider signaled a cold read we did not cause.

    Memory revisions and steer epochs are intentionally NOT causes (they ride user
    messages / tool results; breaking the cached prefix for them would violate the
    prompt-cache invariant).
    """
    causes = set()
    if after["now"] - before["created_at"] >= after["ttl"]:
        causes.add("cache_expired")
    if after["compression_count"] > before["compression_count"]:
        causes.add("compression")
    prompt_changed = after["system_prompt"] != before["system_prompt"]
    if prompt_changed:
        identity_changed = (
            after["model"] != before["model"] or after["provider"] != before["provider"]
        )
        causes.add("model_switch" if identity_changed else "system_prompt_rebuild")
    elif not before["system_prompt"] and after["system_prompt"]:
        causes.add("system_prompt_rebuild")
    if sorted(after["toolset"]) != sorted(before["toolset"]):
        causes.add("toolset_change")
    if after["provider_reported_miss"] and not before["provider_reported_miss"]:
        causes.add("provider_reported_miss")
    return [cause for cause in CACHE_BREAK_CAUSES if cause in causes]


def bound_from_budget(context_length: int, threshold_tokens: int) -> int:
    """context_compressor_tail.py:26-38 (``lean_tail_budget``)."""
    floor, window_term = LEAN_TAIL_FLOOR_TOKENS, min(
        LEAN_TAIL_CAP_TOKENS, int(context_length * 0.025)
    )
    if threshold_tokens > 0:
        share = int(threshold_tokens * TAIL_MAX_THRESHOLD_FRACTION)
        floor = min(floor, share)
        if threshold_tokens > MIN_SUMMARY_TOKENS:
            window_term = min(window_term, share)
    return max(floor, window_term)


# ---- deterministic cases ---------------------------------------------------


def msg(msg_id, role, content, tool_result=None):
    return {
        "id": msg_id,
        "role": role,
        "content": content,
        "is_tool_result": (role == "tool") if tool_result is None else tool_result,
    }


def scope(**overrides):
    base = {
        "session_id": "sess-live",
        "source": "cli",
        "gateway_session_key": "chat-42",
        "generation": "3",
        "lineage_root": "root-7",
        "inherited_scope": "",
        "sibling_parent_scope": "gwk_abc",
        "fork_tag": "",
        "compression_count": 0,
        "provider": "anthropic",
        "model": "claude-sonnet-4-6",
        "base_url": "https://api.anthropic.com/v1",
    }
    base.update(overrides)
    return base


def bounds(**overrides):
    base = {
        "registered_order": ["STATIC\n", "STATIC\nTAIL"],
        "max_entries": MAX_PREFIX_ENTRIES,
        "max_chars": MAX_PREFIX_CHARS,
        "values_keys": ["a", "b", "c"],
        "stamps": {"a": 10, "b": 2, "c": 7},
        "ttl": 5,
        "now": 12,
        "cache_stamps": {"old": 1, "mid": 5, "new": 9},
        "evict_key": "fresh",
        "evict_limit": 2,
        "publish_order": ["u1", "u2", "u3"],
        "publish_key": "u3",
        "publish_limit": 3,
    }
    base.update(overrides)
    return base


def cache(
    *,
    system_prompt="SYS-V1",
    model="claude-sonnet-4-6",
    provider="anthropic",
    toolset=("terminal", "read_file"),
    memory_revision="m0",
    steer_epoch=0,
    created_at=0,
    ttl=100,
    now=10,
    compression_count=0,
    provider_reported_miss=False,
):
    return {
        "system_prompt": system_prompt,
        "model": model,
        "provider": provider,
        "toolset": list(toolset),
        "memory_revision": memory_revision,
        "steer_epoch": steer_epoch,
        "created_at": created_at,
        "ttl": ttl,
        "now": now,
        "compression_count": compression_count,
        "provider_reported_miss": provider_reported_miss,
    }


SCAFFOLD = "You are a helpful assistant.\nSTATIC RULES\n"
SHORT = "SHORT-HEADER\n"


CASES = [
    {
        "name": "empty_messages_no_cacheable_prefix",
        "messages": [],
        "prefixes": [SCAFFOLD],
        "scope": scope(),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "stable_prefix_with_volatile_tail",
        "messages": [
            msg("m0", "user", SCAFFOLD + "volatile payload"),
            msg("m1", "assistant", "volatile answer"),
        ],
        "prefixes": [SCAFFOLD],
        "scope": scope(),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "longest_proper_prefix_wins",
        "messages": [
            msg("m0", "user", SCAFFOLD + "SECTION-A\n" + "tail"),
        ],
        "prefixes": [SCAFFOLD, SCAFFOLD + "SECTION-A\n", SCAFFOLD + "SECTION-AB\n"],
        "scope": scope(),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "whole_content_is_prefix_no_tail",
        "messages": [msg("m0", "user", SCAFFOLD)],
        "prefixes": [SCAFFOLD],
        "scope": scope(),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "whitespace_only_tail_rejected",
        "messages": [msg("m0", "user", SCAFFOLD + "   \n\t")],
        "prefixes": [SCAFFOLD],
        "scope": scope(),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "two_leading_scaffold_messages",
        "messages": [
            msg("m0", "user", SCAFFOLD + "first"),
            msg("m1", "user", SHORT + "second"),
            msg("m2", "assistant", "volatile"),
        ],
        "prefixes": [SCAFFOLD, SHORT],
        "scope": scope(),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "first_message_volatile_kills_prefix",
        "messages": [
            msg("m0", "user", "unregistered volatile"),
            msg("m1", "user", SCAFFOLD + "later"),
        ],
        "prefixes": [SCAFFOLD],
        "scope": scope(),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "declared_scope_hash_bytes",
        "messages": [],
        "prefixes": [],
        "scope": scope(source="telegram", gateway_session_key="chat:99", generation="0"),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 8_000, "threshold_tokens": 0},
    },
    {
        "name": "no_declared_key_falls_back_to_lineage",
        "messages": [],
        "prefixes": [],
        "scope": scope(gateway_session_key="", lineage_root="root-legacy"),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "empty_session_id_returns_empty_scope",
        "messages": [],
        "prefixes": [],
        "scope": scope(session_id="", gateway_session_key=""),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "inherited_declared_scope_wins",
        "messages": [],
        "prefixes": [],
        "scope": scope(inherited_scope="gwk_inherited"),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "inherited_sibling_scope_ignored_on_content_addressed_route",
        "messages": [],
        "prefixes": [],
        "scope": scope(inherited_scope="sub_aaa", provider="anthropic"),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "inherited_sibling_scope_ignored_on_slot_keyed_route",
        "messages": [],
        "prefixes": [],
        "scope": scope(inherited_scope="sub_aaa", provider="xai-oauth"),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "grok_aggregator_model_is_slot_keyed",
        "messages": [],
        "prefixes": [],
        "scope": scope(
            provider="openrouter", model="X-AI/Grok-4", base_url="https://openrouter.ai/api/v1"
        ),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 1_000_000, "threshold_tokens": 100_000},
    },
    {
        "name": "bare_host_base_url_parsed",
        "messages": [],
        "prefixes": [],
        "scope": scope(base_url="api.x.ai/v1", provider="", model=""),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 1_000_000, "threshold_tokens": 20_000},
    },
    {
        "name": "fork_tag_applied_after_compaction_on_slot_route",
        "messages": [],
        "prefixes": [],
        "scope": scope(
            provider="xai", model="grok-4", fork_tag="review", compression_count=2
        ),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "fork_tag_ignored_before_compaction",
        "messages": [],
        "prefixes": [],
        "scope": scope(
            provider="xai", model="grok-4", fork_tag="review", compression_count=0
        ),
        "bounds": bounds(),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "prefix_registry_evicts_oldest_by_count",
        "messages": [],
        "prefixes": [],
        "scope": scope(),
        "bounds": bounds(
            registered_order=["p1", "p2", "p3"], max_entries=2, max_chars=1_000_000
        ),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "prefix_registry_evicts_oldest_by_chars",
        "messages": [],
        "prefixes": [],
        "scope": scope(),
        "bounds": bounds(
            registered_order=["aaa", "bbb", "ccc"], max_entries=32, max_chars=5
        ),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "expired_and_eviction_decisions",
        "messages": [],
        "prefixes": [],
        "scope": scope(),
        "bounds": bounds(
            values_keys=["a", "b", "c", "never"],
            stamps={"a": 10, "b": 2, "c": 7},
            ttl=5,
            now=12,
        ),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "lru_publish_evicts_least_recently_used",
        "messages": [],
        "prefixes": [],
        "scope": scope(),
        "bounds": bounds(
            publish_order=["u1", "u2", "u3"], publish_key="u1", publish_limit=2
        ),
        "invalidation": {"before": cache(), "after": cache()},
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "invalidation_compression_and_toolset_change",
        "messages": [],
        "prefixes": [],
        "scope": scope(),
        "bounds": bounds(),
        "invalidation": {
            "before": cache(created_at=0, now=2, compression_count=1),
            "after": cache(
                created_at=0,
                now=4,
                ttl=100,
                compression_count=2,
                toolset=("terminal", "read_file", "web_search"),
            ),
        },
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "invalidation_model_switch_vs_prompt_rebuild",
        "messages": [],
        "prefixes": [],
        "scope": scope(),
        "bounds": bounds(),
        "invalidation": {
            "before": cache(system_prompt="SYS-V1", model="model-a", now=1),
            "after": cache(system_prompt="SYS-V2", model="model-b", now=2),
        },
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "invalidation_memory_and_steer_do_not_break_cache",
        "messages": [],
        "prefixes": [],
        "scope": scope(),
        "bounds": bounds(),
        "invalidation": {
            "before": cache(memory_revision="m0", steer_epoch=1, now=1),
            "after": cache(memory_revision="m7", steer_epoch=9, now=2),
        },
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
    {
        "name": "invalidation_cache_expired_and_provider_miss",
        "messages": [],
        "prefixes": [],
        "scope": scope(),
        "bounds": bounds(),
        "invalidation": {
            "before": cache(created_at=0, now=0, ttl=5),
            "after": cache(created_at=0, now=6, ttl=5, provider_reported_miss=True),
        },
        "budget": {"context_length": 100_000, "threshold_tokens": 12_000},
    },
]


def _expected(case: dict) -> dict:
    messages = case["messages"]
    prefixes = case["prefixes"]
    s = case["scope"]
    b = case["bounds"]
    inv = case["invalidation"]
    budget = case["budget"]
    return {
        "find_stable_prefix": find_stable_prefix(messages[0]["content"], prefixes)
        if messages
        else None,
        "cache_boundary": cache_boundary(messages, prefixes),
        "bound_prefixes": bound_prefixes(
            b["registered_order"], b["max_entries"], b["max_chars"]
        ),
        "declared_conversation_scope": declared_conversation_scope(
            s["source"], s["gateway_session_key"], s["generation"]
        ),
        "sibling_cache_scope": sibling_cache_scope(s["sibling_parent_scope"]),
        "is_sibling_cache_scope": is_sibling_cache_scope(s["inherited_scope"]),
        "is_fork_cache_scope": is_fork_cache_scope(s["inherited_scope"]),
        "is_slot_keyed_cache_route": is_slot_keyed_cache_route(
            s["provider"], s["model"], s["base_url"]
        ),
        "apply_fork_tag": apply_fork_tag(
            s["session_id"],
            s["fork_tag"],
            s["compression_count"],
            s["provider"],
            s["model"],
            s["base_url"],
        ),
        "cache_scope_key": cache_scope_key(s),
        "expired_keys": expired_keys(b["values_keys"], b["stamps"], b["ttl"], b["now"]),
        "evict_key_for": evict_key_for(b["cache_stamps"], b["evict_key"], b["evict_limit"]),
        "lru_evicted": lru_evicted(
            b["publish_order"], b["publish_key"], b["publish_limit"]
        ),
        "classify_cache_invalidation": classify_cache_invalidation(
            inv["before"], inv["after"]
        ),
        "bound_from_budget": bound_from_budget(
            budget["context_length"], budget["threshold_tokens"]
        ),
    }


def main() -> None:
    cases = []
    for case in CASES:
        cases.append({**case, "expected": _expected(case)})
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
