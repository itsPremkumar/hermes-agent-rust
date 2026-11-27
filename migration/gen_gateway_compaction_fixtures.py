"""Record deterministic context-compaction decisions from PINNED Python wire shapes.

The Rust port (``rust/hermes_backend/src/gateway_compaction.rs``) is a pure decision
layer over injected facts. This generator NEVER imports a service or runs an agent:
it reads the real sources with ``ast``, asserts every constant / branch / field set
the port relies on, then computes expected outputs with a small Python MIRROR of
those exact decisions. Drift in a source or a mirror fails generation loudly;
``migration/test_gateway_compaction_parity.py`` re-runs it as a freshness guard.

Sources asserted (all read-only):
  * ``agent/context_compressor.py`` -- threshold math, injected real usage, checkpoint
    sidecars (``_is_checkpoint_item`` / ``_newest_checkpoint_carrier`` /
    ``drop_shadowed_checkpoints``)
  * ``agent/context_compressor_window.py`` -- protected head / compressible window
  * ``agent/context_compressor_tail.py`` -- lean tail budget constants
  * ``agent/model_metadata.py`` -- MINIMUM_CONTEXT_LENGTH
  * ``agent/conversation_compression.py`` -- commit fence, lease gates, prompt-cache
    boundary rebuild
  * ``agent/conversation_compression_watermark.py`` -- held-row watermark / staleness
  * ``persistence/sqlite/authority/coordination.py`` -- compression-lock verbs
  * ``persistence/sqlite/conversation/_store/compression.py`` -- chain ordering / cap
  * ``agent/AGENTS.md`` -- compression is the ONE sanctioned cache break

This module complements (does not duplicate) ``hermes_core::context_compaction``
(preflight trigger tree) and ``hermes_core::compression_plan`` (tail boundary and
tool-result pruning): it ports the threshold/usage inputs those two consume, the
head-protected prefix, checkpoint/watermark ordering, compression-lock verdicts and
the post-commit prompt-cache boundary decision.

Run with the pinned test python:
  <test python> migration/gen_gateway_compaction_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_compaction.json"

# Constants mirrored from the pinned production sources (asserted below).
DEFAULT_THRESHOLD_PERCENT = 0.50
DEFAULT_PROTECT_FIRST_N = 3
DEFAULT_PROTECT_LAST_N = 20
MAX_TAIL_MESSAGE_FLOOR = 8
MIN_TAIL_MESSAGE_FLOOR = 3
MINIMUM_CONTEXT_LENGTH = 64_000
SMALL_CTX_WINDOW_LIMIT = 512_000
SMALL_CTX_THRESHOLD_PERCENT = 0.75
MIN_CTX_TRIGGER_RATIO = 0.85
TAIL_MAX_CONTEXT_FRACTION = 0.20
TAIL_MAX_THRESHOLD_FRACTION = 0.50
LEAN_TAIL_FLOOR_TOKENS = 10_000
LEAN_TAIL_CAP_TOKENS = 25_000
RESTART_HANDOFF_PROBE_EXTRA_MESSAGES = 4
ANTI_THRASH_RECOVERY_SECONDS = 300.0
COMPRESSION_LOCK_TTL_SECONDS = 300.0
CHAIN_CAP = 1000

CHECKPOINT_TYPE = "compaction"
SIDECAR_KEY = "codex_reasoning_items"


# --------------------------------------------------------------------------- source asserts ----


def _source(path: str) -> tuple[str, ast.Module]:
    text = (_REPO / path).read_text(encoding="utf-8")
    return text, ast.parse(text, filename=path)


def _literal(node: ast.AST) -> Any:
    """Safe recursive literal reader: bounded constructors/math, never eval()."""
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in {"frozenset", "set", "tuple", "list"}
        and len(node.args) == 1
        and not node.keywords
    ):
        ctor = {"frozenset": frozenset, "set": set, "tuple": tuple, "list": list}[node.func.id]
        return ctor(_literal(node.args[0]))
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Mult):
        return _literal(node.left) * _literal(node.right)
    if isinstance(node, ast.Dict):
        return {_literal(k): _literal(v) for k, v in zip(node.keys, node.values)}
    if isinstance(node, (ast.Tuple, ast.List, ast.Set)):
        values = [_literal(e) for e in node.elts]
        if isinstance(node, ast.Set):
            return set(values)
        return tuple(values) if isinstance(node, ast.Tuple) else values
    return ast.literal_eval(node)


def _const(tree: ast.Module, name: str) -> Any:
    for node in tree.body:
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Name) and t.id == name for t in node.targets
        ):
            return _literal(node.value)
    for node in ast.walk(tree):
        if isinstance(node, (ast.ClassDef, ast.FunctionDef)):
            for child in node.body:
                if isinstance(child, ast.Assign) and any(
                    isinstance(t, ast.Name) and t.id == name for t in child.targets
                ):
                    return _literal(child.value)
    raise AssertionError(f"{name} not assigned in source")


def _function(tree: ast.Module, name: str) -> ast.FunctionDef:
    for node in ast.walk(tree):
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    raise AssertionError(f"function {name} not found")


def _class(tree: ast.Module, name: str) -> ast.ClassDef:
    for node in ast.walk(tree):
        if isinstance(node, ast.ClassDef) and node.name == name:
            return node
    raise AssertionError(f"class {name} not found")


def _segment(text: str, node: ast.AST) -> str:
    return ast.get_source_segment(text, node) or ""


def _defaults(node: ast.FunctionDef) -> dict[str, Any]:
    args = node.args
    positional = args.posonlyargs + args.args
    out: dict[str, Any] = {}
    for arg, default in zip(positional[len(positional) - len(args.defaults):], args.defaults):
        out[arg.arg] = _literal(default)
    for arg, default in zip(args.kwonlyargs, args.kw_defaults):
        if default is not None:
            out[arg.arg] = _literal(default)
    return out


def assert_source_shapes() -> None:
    """Fail here -- not in a later Rust test -- when a pinned source shape changes."""
    comp_text, comp_tree = _source("agent/context_compressor.py")
    assert _const(comp_tree, "_MAX_TAIL_MESSAGE_FLOOR") == MAX_TAIL_MESSAGE_FLOOR
    assert _const(comp_tree, "_SMALL_CTX_WINDOW_LIMIT") == SMALL_CTX_WINDOW_LIMIT
    assert _const(comp_tree, "_SMALL_CTX_THRESHOLD_PERCENT") == SMALL_CTX_THRESHOLD_PERCENT
    assert _const(comp_tree, "TAIL_MAX_CONTEXT_FRACTION") == TAIL_MAX_CONTEXT_FRACTION
    assert _const(_class(comp_tree, "ContextCompressor"), "_MIN_CTX_TRIGGER_RATIO") == MIN_CTX_TRIGGER_RATIO
    assert _const(_class(comp_tree, "ContextCompressor"), "_ANTI_THRASH_RECOVERY_SECONDS") == ANTI_THRASH_RECOVERY_SECONDS
    init_defaults = _defaults(_function(_class(comp_tree, "ContextCompressor"), "__init__"))
    assert init_defaults["threshold_percent"] == DEFAULT_THRESHOLD_PERCENT
    assert init_defaults["protect_first_n"] == DEFAULT_PROTECT_FIRST_N
    assert init_defaults["protect_last_n"] == DEFAULT_PROTECT_LAST_N

    rank = _segment(comp_text, _function(comp_tree, "_model_threshold_key_rank"))
    for needle in ("key.partition(\":\")", "len(substr), 1", "scope.strip().lower() == provider"):
        assert needle in rank, needle
    resolve = _segment(comp_text, _function(comp_tree, "resolve_model_threshold"))
    assert "max(((rank, key) for rank, key in ranked if rank is not None), default=None)" in resolve

    eff_pct = _segment(comp_text, _function(_class(comp_tree, "ContextCompressor"), "_effective_threshold_percent"))
    assert "context_length < _SMALL_CTX_WINDOW_LIMIT" in eff_pct
    assert "max(threshold_percent, _SMALL_CTX_THRESHOLD_PERCENT)" in eff_pct
    eff_window = _segment(comp_text, _function(_class(comp_tree, "ContextCompressor"), "_effective_input_window"))
    assert "context_length - (max_tokens or 0)" in eff_window
    compute = _segment(comp_text, _function(_class(comp_tree, "ContextCompressor"), "_compute_threshold_tokens"))
    for needle in ("max(pct_value, MINIMUM_CONTEXT_LENGTH)", "_MIN_CTX_TRIGGER_RATIO",
                   "max(1, min(trigger_cap, effective_window - 1))"):
        assert needle in compute, needle
    derive = _segment(comp_text, _function(_class(comp_tree, "ContextCompressor"), "_derive_trigger"))
    assert "resolve_model_threshold" in derive and "_compute_threshold_tokens" in derive
    assert "min(threshold, cap)" in derive

    real = _segment(comp_text, _function(_class(comp_tree, "ContextCompressor"), "_apply_real_prompt_verdict"))
    for needle in ("self.last_prompt_tokens > 0", "self.last_prompt_tokens < self.threshold_tokens",
                   "self._verify_compaction_cleared_threshold", "self._ineffective_compression_count + 1"):
        assert needle in real, needle
    defer = _segment(comp_text, _function(_class(comp_tree, "ContextCompressor"), "should_defer_preflight_to_real_usage"))
    for needle in ("rough_tokens < self.threshold_tokens", "self.awaiting_real_usage_after_compression",
                   "self.last_real_prompt_tokens >= self.threshold_tokens", "not self._provider_omits_usage"):
        assert needle in defer, needle
    info = _segment(comp_text, _function(_class(comp_tree, "ContextCompressor"), "should_compress_info"))
    assert "tokens < self.threshold_tokens" in info and "_automatic_compression_blocked()" in info
    reason = _segment(comp_text, _function(_class(comp_tree, "ContextCompressor"), "_compression_block_reason"))
    for needle in ('"cooldown"', '"structural_backoff"', '"ineffective"', 'f"{label}:{remaining:.0f}"'):
        assert needle in reason, needle
    assert 'return self._ineffective_compression_count >= 2' in _segment(
        comp_text, _function(_class(comp_tree, "ContextCompressor"), "_tripped"))

    assert 'item.get("type") == "compaction"' in _segment(comp_text, _function(comp_tree, "_is_checkpoint_item"))
    newest = _segment(comp_text, _function(comp_tree, "_newest_checkpoint_carrier"))
    assert "range(len(messages) - 1, -1, -1)" in newest and 'msg.get("role") != "assistant"' in newest
    drop = _segment(comp_text, _function(comp_tree, "drop_shadowed_checkpoints"))
    for needle in ("stop = newest if before is None else min(newest, before)", "rewritten.append(i)"):
        assert needle in drop, needle

    win_text, win_tree = _source("agent/context_compressor_window.py")
    eff_first = _segment(win_text, _window_fn(win_tree, "_effective_protect_first_n"))
    for needle in ("if self.pin_task_turn:", "self.compression_count >= 1 or self._previous_summary", "return self.protect_first_n"):
        assert needle in eff_first, needle
    head = _window_fn(win_tree, "_protect_head_size")
    assert 'head = 1 if messages and messages[0].get("role") == "system" else 0' in _segment(win_text, head)
    window = _segment(win_text, _window_fn(win_tree, "_compress_window"))
    assert "_align_boundary_forward" in window and "_find_tail_cut_by_tokens" in window

    tail_text, tail_tree = _source("agent/context_compressor_tail.py")
    assert _const(tail_tree, "TAIL_MAX_THRESHOLD_FRACTION") == TAIL_MAX_THRESHOLD_FRACTION
    budget = _segment(tail_text, _function(tail_tree, "lean_tail_budget"))
    assert "min(threshold_tokens * TAIL_MAX_THRESHOLD_FRACTION)" not in budget  # guard against stale spelling
    assert "share = int(threshold_tokens * TAIL_MAX_THRESHOLD_FRACTION)" in budget

    meta_text, meta_tree = _source("agent/model_metadata.py")
    assert _const(meta_tree, "MINIMUM_CONTEXT_LENGTH") == MINIMUM_CONTEXT_LENGTH
    assert _const(comp_tree, "_RESTART_HANDOFF_PROBE_EXTRA_MESSAGES") == RESTART_HANDOFF_PROBE_EXTRA_MESSAGES

    convo_text, convo_tree = _source("agent/conversation_compression.py")
    assert "_sig is True or isinstance(_sig, str)" in _segment(
        convo_text, _function(convo_tree, "compression_skipped_due_to_lock"))
    boundary = _segment(convo_text, _function(convo_tree, "_rebuild_system_prompt_at_boundary"))
    for needle in ("_retain_seeded_system_prompt", "rebuilt_system_prompt == cached_system_prompt",
                   "new_system_prompt = agent._cached_system_prompt = cached_system_prompt",
                   "The cache argument", "agent._build_system_prompt(system_message)"):
        assert needle in boundary, needle
    acquire = _segment(convo_text, _function(convo_tree, "_acquire_compression_lease"))
    for needle in ("_compression_lock_holder(agent)", "_sit_out_lock_contention",
                   "proceeding without lock"):
        assert needle in acquire, needle
    finish = _segment(convo_text, _function(convo_tree, "_finish_compaction_boundary"))
    for needle in ("last_prompt_tokens = -1", "awaiting_real_usage_after_compression = True",
                   "set_usage_anchor(agent, None)", "compression_made_progress"):
        assert needle in finish, needle

    wm_text, wm_tree = _source("agent/conversation_compression_watermark.py")
    wm = _segment(wm_text, _function(wm_tree, "held_archive_watermark"))
    for needle in ("if watermark is None:", "newest_held = max(held)",
                   "if newest_held >= watermark and not stale_raises:", "return min(newest_held, watermark)",
                   "raise StaleHeldHistory"):
        assert needle in wm, needle

    coord_text, coord_tree = _source("persistence/sqlite/authority/coordination.py")
    claim = _segment(coord_text, _function(coord_tree, "_claim_lease_row"))
    for needle in ("stale(row[\"holder\"], row[\"expires_at\"])", "INSERT OR IGNORE",
                   "owner[\"holder\"] == holder"):
        assert needle in claim, needle
    try_lock = _segment(coord_text, _function(coord_tree, "try_acquire_compression_lock"))
    assert "lambda h, e: e < now or holder_process_is_dead(h)" in try_lock
    refresh = _segment(coord_text, _function(coord_tree, "refresh_compression_lock"))
    assert "UPDATE compression_locks SET expires_at = ? WHERE session_id = ? AND holder = ?" in refresh
    release = _segment(coord_text, _function(coord_tree, "release_compression_lock"))
    assert "DELETE FROM compression_locks WHERE session_id = ? AND holder = ?" in release

    store_text, store_tree = _source("persistence/sqlite/conversation/_store/compression.py")
    assert _const(store_tree, "_CHAIN_CAP") == CHAIN_CAP
    chain_sql = _segment(store_text, _assign_value(store_tree, "_CHAIN_STEP_SQL"))
    for needle in ("parent.end_reason = 'compression'", "end_reason = 'compression' THEN 0",
                   "ended_at IS NULL THEN 1", "DESC", "LIMIT 1"):
        assert needle in chain_sql, needle

    agents_md = (_REPO / "agent" / "AGENTS.md").read_text(encoding="utf-8")
    assert "Compression is the sanctioned" in agents_md and "cache break" in agents_md


def _window_fn(tree: ast.Module, name: str) -> ast.FunctionDef:
    cls = _class(tree, "CompactionWindowMixin")
    for node in cls.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name:
            return node
    raise AssertionError(f"window function {name} not found")


def _assign_value(tree: ast.Module, name: str) -> ast.AST:
    for node in tree.body:
        if isinstance(node, ast.Assign) and any(isinstance(t, ast.Name) and t.id == name for t in node.targets):
            return node.value
    raise AssertionError(f"assignment {name} not found")


# --------------------------------------------------------------------------- Python mirror ----


def model_threshold_rank(key: str, model: str, provider: str) -> tuple[int, int] | None:
    scope, sep, substr = key.partition(":")
    if not sep:
        return (len(key), 0) if key in model else None
    return (len(substr), 1) if scope.strip().lower() == provider and substr in model else None


def mirror_resolve_threshold(f: dict) -> float:
    if not f["model_thresholds"] or not f["model"]:
        return float(f["default"])
    provider = (f["provider"] or "").strip().lower()
    ranked = ((model_threshold_rank(k, f["model"], provider), k) for k in f["model_thresholds"])
    best = max(((rank, key) for rank, key in ranked if rank is not None), default=None)
    return float(f["model_thresholds"][best[1]]) if best else float(f["default"])


def effective_threshold_percent(context_length: int, threshold_percent: float) -> float:
    if context_length and context_length < SMALL_CTX_WINDOW_LIMIT:
        return max(threshold_percent, SMALL_CTX_THRESHOLD_PERCENT)
    return threshold_percent


def effective_input_window(context_length: int, max_tokens: int | None) -> int:
    effective = context_length - (max_tokens or 0)
    return effective if effective > 0 else context_length


def compute_threshold_tokens(context_length: int, threshold_percent: float, max_tokens: int | None = None) -> int:
    window = effective_input_window(context_length, max_tokens)
    pct = int(window * threshold_percent)
    floored = max(pct, MINIMUM_CONTEXT_LENGTH)
    trigger_cap = int(window * MIN_CTX_TRIGGER_RATIO)
    if window > 0 and floored > pct and floored > trigger_cap:
        floored = max(pct, trigger_cap)
    if window > 0 and floored >= window:
        return max(1, min(trigger_cap, window - 1))
    return floored


def effective_threshold_cap(context_length: int, cap: int | None) -> int | None:
    return min(cap, context_length) if cap is not None and cap > 0 else None


def mirror_trigger(f: dict) -> dict:
    base = mirror_resolve_threshold(f)
    percent = effective_threshold_percent(f["context_length"], base)
    tokens = compute_threshold_tokens(f["context_length"], percent, f["max_tokens"])
    cap = effective_threshold_cap(f["context_length"], f["threshold_tokens_cap"])
    if cap is not None:
        tokens = min(tokens, cap)
    return {"base_percent": base, "effective_percent": percent, "threshold_tokens": tokens}


def mirror_usage(f: dict) -> dict:
    prompt = f["prompt_tokens"]
    completion = f["completion_tokens"]
    total = f["total_tokens"] if f["total_tokens"] is not None else prompt + completion
    ineffective = f["ineffective_count"]
    if prompt > 0:
        if prompt < f["threshold_tokens"]:
            ineffective = 0
        if f["verify_compaction_cleared_threshold"]:
            ineffective = ineffective + 1 if prompt >= f["threshold_tokens"] else 0
    return {
        "prompt_tokens": prompt, "completion_tokens": completion, "total_tokens": total,
        "ineffective_count": ineffective,
    }


def mirror_defer(f: dict) -> bool:
    rough = f["rough_tokens"]
    if rough < f["threshold_tokens"]:
        return False
    if f["awaiting_real_usage_after_compression"]:
        return True
    if f["last_real_prompt_tokens"] >= f["threshold_tokens"]:
        return False
    return not f["provider_omits_usage"]


def tripped(count: int) -> bool:
    return count >= 2


def mirror_need(f: dict) -> str:
    if f["threshold_tokens"] <= 0:  # no injected trigger: never claim pressure
        return "below_threshold"
    if mirror_defer(f):
        return "deferred"
    tokens = f["prompt_tokens"]
    if tokens < f["threshold_tokens"]:
        return "below_threshold"
    for label, remaining in (
        ("cooldown", f["cooldown_remaining_seconds"]),
        ("structural_backoff", f["structural_backoff_remaining_seconds"]),
    ):
        if remaining > 0:
            return f"blocked:{label}:{remaining:.0f}"
    if tripped(f["ineffective_count"]):
        return "blocked:ineffective"
    return "ready"


def mirror_prefix(f: dict) -> dict:
    roles = f["roles"]
    n = len(roles)
    if f["pin_task_turn"]:
        effective = 1
    elif f["compression_count"] >= 1 or f["has_previous_summary"]:
        effective = 0
    else:
        first_non_system = 1 if n and roles[0] == "system" else 0
        end = min(n, first_non_system + f["protect_first_n"] + RESTART_HANDOFF_PROBE_EXTRA_MESSAGES)
        effective = 0 if any(
            roles[i]["is_summary"] for i in range(first_non_system, end)
        ) else f["protect_first_n"]
    head = 1 if n and roles[0]["role"] == "system" else 0
    head_size = head + effective
    head_end = min(head_size, n)
    while head_end < n and roles[head_end]["role"] == "tool":
        head_end += 1
    tail_start = min(max(f["tail_start"], head_end), n)
    protected = list(range(head_end)) + list(range(tail_start, n))
    return {
        "head_size": head_size,
        "head_end": head_end,
        "tail_start": tail_start,
        "protected_indices": protected,
        "protected_prefix_len": head_end,
        "compressible": list(range(head_end, tail_start)),
        "has_compressible_middle": tail_start > head_end,
    }


def is_checkpoint_item(item: dict) -> bool:
    return isinstance(item, dict) and item.get("type") == CHECKPOINT_TYPE


def newest_checkpoint_carrier(messages: list[dict]) -> int:
    for i in range(len(messages) - 1, -1, -1):
        msg = messages[i]
        if not isinstance(msg, dict) or msg.get("role") != "assistant":
            continue
        items = msg.get(SIDECAR_KEY)
        if isinstance(items, list) and any(is_checkpoint_item(item) for item in items):
            return i
    return -1


def mirror_drop_checkpoints(f: dict) -> dict:
    messages = f["messages"]
    newest = newest_checkpoint_carrier(messages)
    stop = newest if f["before"] is None else min(newest, f["before"])
    rewritten: list[int] = []
    survivors: list[list[str]] = []
    for i in range(max(stop, 0)):
        msg = messages[i]
        items = msg.get(SIDECAR_KEY) if isinstance(msg, dict) else None
        if not isinstance(items, list) or not any(is_checkpoint_item(item) for item in items):
            continue
        rewritten.append(i)
        survivors.append([item["type"] for item in items if not is_checkpoint_item(item)])
    return {
        "newest_carrier": newest,
        "rewritten_indices": rewritten,
        "survivors": survivors,
    }


def mirror_watermark(f: dict) -> dict:
    watermark = f["watermark"]
    if watermark is None:
        return {"kind": "no_watermark", "watermark": None}
    ids = [*f["held_ids"], *f["verbatim_tail_ids"]]
    held = [rid for rid in ids if rid is not None]
    if f["stale_raises"] and f["rewritten_held_ids"]:
        return {"kind": "stale_held", "watermark": min(f["rewritten_held_ids"])}
    if not ids or ids[-1] is None:
        return {"kind": "lease", "watermark": watermark}
    newest = max(held)
    if newest >= watermark and not f["stale_raises"]:
        return {"kind": "lease", "watermark": watermark}
    if not f["newest_role_active"]:
        return ({"kind": "stale_held", "watermark": newest} if f["stale_raises"]
                else {"kind": "lease", "watermark": watermark})
    return {"kind": "capped", "watermark": min(newest, watermark)}


def _child_rank(row: dict) -> tuple:
    if row["end_reason"] == "compression":
        rank = 0
    elif not row["ended"]:
        rank = 1
    else:
        rank = 2
    return (rank, -row["last_active"], -row["started_at"])


def preferred_child(rows: list[dict]) -> str | None:
    """``_CHAIN_STEP_SQL`` ORDER BY: compression-ended first, live next, ended last;
    then last_active DESC, started_at DESC, id DESC."""
    best: dict | None = None
    for row in rows:
        if best is None or _child_rank(row) < _child_rank(best) or (
            _child_rank(row) == _child_rank(best) and row["id"] > best["id"]
        ):
            best = row
    return None if best is None else best["id"]


def walk_chain(f: dict) -> dict:
    start, steps, cap = f["start"], f["steps"], f["cap"]
    chain = [start] if start else []
    seen = set(chain)
    current = start
    for _ in range(cap):
        candidates = [row for row in steps if row["parent"] == current]
        child = preferred_child(candidates)
        if not child or child in seen:
            return {"ids": chain, "stopped": "no_child" if not child else "cycle"}
        seen.add(child)
        current = child
        chain.append(child)
    return {"ids": chain, "stopped": "cap"}


def mirror_lock(f: dict) -> str:
    op, sid, holder = f["operation"], f["session_id"], f["holder"]
    if sid == "" or holder == "":
        return "failed_closed" if op != "release" else "released"
    if f["lookup_error"]:
        return "failed_closed"
    if op == "publish":
        if f["messages_empty"]:
            return "publish_denied"
        row_ok = f["row_holder"] is not None and f["row_holder"] == holder
        expiry = f["now"] + f["ttl_seconds"] if f["refreshed"] and row_ok else f["row_expiry"]
        if not row_ok or expiry is None or expiry <= f["now"]:
            return "publish_denied"
        return "publish_allowed"
    if op == "release":
        return "released"
    if not f["lock_api_available"]:
        return "unavailable"  # version skew: fail OPEN, holder stays None; no lease is claimed
    stale = f["row_expiry"] is not None and (f["row_expiry"] < f["now"] or f["row_owner_dead"])
    if op == "renew":
        return "renewed" if f["row_holder"] == holder else "conflict"
    if f["row_holder"] is None or stale:
        return "acquired" if f["row_holder"] is None else "reclaimed"
    return "acquired" if f["row_holder"] == holder else "conflict"


def mirror_cache(f: dict) -> dict:
    if not f["commit_admitted"]:
        return {
            "action": "deferred", "cache_break": False, "identity_preserved": False,
            "arm_real_usage_latch": False, "clear_usage_anchor": False,
            "usage_sentinel": False, "clear_rough_baseline": False, "record_completed": False,
        }
    if f["retain_seeded_system_prompt"]:
        action, identity = "keep_seeded", False
    elif not f["has_cached_system_prompt"]:
        action, identity = "rebuilt", False
    elif f["cached_fingerprint"] == f["rebuilt_fingerprint"]:
        action, identity = "keep_equal", True
    else:
        action, identity = "rebuilt", False
    return {
        "action": action,
        "cache_break": action == "rebuilt",
        "identity_preserved": identity,
        "arm_real_usage_latch": True,
        "clear_usage_anchor": True,
        "usage_sentinel": True,
        "clear_rough_baseline": f["native_checkpoint"],
        "record_completed": f["made_progress"],
    }


# --------------------------------------------------------------------------- cases -------------


def threshold_facts(**kw: Any) -> dict:
    base = {
        "model": "gpt-4o", "provider": "openai", "model_thresholds": {}, "default": DEFAULT_THRESHOLD_PERCENT,
        "context_length": 128_000, "max_tokens": None, "threshold_tokens_cap": None,
    }
    base.update(kw)
    return base


def usage_facts(**kw: Any) -> dict:
    base = {
        "prompt_tokens": 40_000, "completion_tokens": 1_000, "total_tokens": None,
        "threshold_tokens": 64_000, "last_real_prompt_tokens": 0,
        "provider_omits_usage": False, "awaiting_real_usage_after_compression": False,
        "verify_compaction_cleared_threshold": False, "ineffective_count": 0,
        "rough_tokens": 40_000, "cooldown_remaining_seconds": 0.0,
        "structural_backoff_remaining_seconds": 0.0,
    }
    base.update(kw)
    return base


def prefix_facts(roles: list[dict], **kw: Any) -> dict:
    base = {
        "roles": roles, "protect_first_n": DEFAULT_PROTECT_FIRST_N, "pin_task_turn": False,
        "compression_count": 0, "has_previous_summary": False, "tail_start": 0,
    }
    base.update(kw)
    return base


def checkpoint_msg(items: list[str], role: str = "assistant") -> dict:
    return {"role": role, SIDECAR_KEY: [{"type": t} for t in items]}


def watermark_facts(**kw: Any) -> dict:
    base = {
        "watermark": 100, "held_ids": [10, 20, 30], "verbatim_tail_ids": [],
        "rewritten_held_ids": [], "stale_raises": False, "newest_role_active": True,
    }
    base.update(kw)
    return base


def chain_row(sid: str, parent: str, **kw: Any) -> dict:
    row = {"id": sid, "parent": parent, "end_reason": "", "ended": False,
           "last_active": 0, "started_at": 0}
    row.update(kw)
    return row


def lock_facts(**kw: Any) -> dict:
    base = {
        "operation": "acquire", "session_id": "sess-root", "holder": "pid=1:tid=2:nonce=abc",
        "lock_api_available": True, "lookup_error": False, "row_holder": None,
        "row_expiry": None, "now": 1_000.0, "ttl_seconds": COMPRESSION_LOCK_TTL_SECONDS,
        "row_owner_dead": False, "messages_empty": False, "refreshed": False,
    }
    base.update(kw)
    return base


def cache_facts(**kw: Any) -> dict:
    base = {
        "commit_admitted": True, "retain_seeded_system_prompt": False,
        "has_cached_system_prompt": True, "cached_fingerprint": "v1", "rebuilt_fingerprint": "v1",
        "native_checkpoint": False, "made_progress": True,
    }
    base.update(kw)
    return base


def _case(kind: str, name: str, facts: dict, expected: Any) -> dict:
    return {"kind": kind, "name": name, "facts": facts, "expected": expected}


def build_cases() -> list[dict]:
    assert_source_shapes()
    cases: list[dict] = []

    # threshold (8)
    for name, facts in (
        ("th_default", threshold_facts()),
        ("th_bare_substr", threshold_facts(model="gpt-4o-2026", model_thresholds={"4o": 0.3, "gpt": 0.9})),
        ("th_scoped_beats_bare", threshold_facts(model="astra-1", provider="codex",
             model_thresholds={"astra": 0.5, "codex:astra": 0.85})),
        ("th_other_provider_ignored", threshold_facts(model="astra-1", provider="openai",
             model_thresholds={"codex:astra": 0.85})),
        ("th_small_ctx_floor", threshold_facts(context_length=64_000)),
        ("th_output_reservation", threshold_facts(context_length=128_000, max_tokens=65_536)),
        ("th_degenerate_window", threshold_facts(context_length=64_000, max_tokens=70_000)),
        ("th_cap_clamp", threshold_facts(context_length=200_000, threshold_tokens_cap=300_000)),
    ):
        cases.append(_case("threshold", name, facts, mirror_trigger(facts)))

    # usage (5)
    for name, facts in (
        ("us_real_below", usage_facts()),
        ("us_real_over", usage_facts(prompt_tokens=70_000)),
        ("us_verify_strike", usage_facts(prompt_tokens=70_000, verify_compaction_cleared_threshold=True,
                                        ineffective_count=1)),
        ("us_verify_clears", usage_facts(prompt_tokens=10_000, verify_compaction_cleared_threshold=True,
                                        ineffective_count=1)),
        ("us_missing_total", usage_facts(prompt_tokens=70_000, total_tokens=None)),
    ):
        cases.append(_case("usage", name, facts, mirror_usage(facts)))

    # need (6)
    for name, facts in (
        ("nd_below", usage_facts()),
        ("nd_ready", usage_facts(prompt_tokens=70_000)),
        ("nd_cooldown", usage_facts(prompt_tokens=70_000, cooldown_remaining_seconds=7.2)),
        ("nd_structural", usage_facts(prompt_tokens=70_000, structural_backoff_remaining_seconds=300.0)),
        ("nd_ineffective", usage_facts(prompt_tokens=70_000, ineffective_count=2)),
        ("nd_deferred", usage_facts(prompt_tokens=70_000, rough_tokens=90_000,
                                    awaiting_real_usage_after_compression=True)),
    ):
        cases.append(_case("need", name, facts, mirror_need(facts)))

    # prefix (7)
    sys = {"role": "system", "is_summary": False}
    user = {"role": "user", "is_summary": False}
    tool = {"role": "tool", "is_summary": False}
    asst = {"role": "assistant", "is_summary": False}
    summary = {"role": "assistant", "is_summary": True}
    for name, facts in (
        ("px_fresh", prefix_facts([sys, user, asst, tool, user, asst, user], tail_start=5)),
        ("px_decayed", prefix_facts([sys, user, asst, user, asst], compression_count=1, tail_start=3)),
        ("px_previous_summary", prefix_facts([sys, user, asst, user], has_previous_summary=True, tail_start=2)),
        ("px_pinned_task", prefix_facts([sys, user, asst, user], pin_task_turn=True, tail_start=3)),
        ("px_restart_probe", prefix_facts([sys, summary, user, asst, user], tail_start=4)),
        ("px_tool_head_aligned", prefix_facts([sys, user, tool, tool, tool, asst, user], tail_start=6)),
        ("px_empty_middle", prefix_facts([sys, user, asst], tail_start=2)),
    ):
        cases.append(_case("prefix", name, facts, mirror_prefix(facts)))

    # checkpoint sidecars (6)
    for name, facts in (
        ("ck_no_carrier", {"messages": [checkpoint_msg(["compaction"]), checkpoint_msg([])] , "before": None}),
        ("ck_newest_wins", {"messages": [checkpoint_msg(["compaction"]), checkpoint_msg([]),
                                          checkpoint_msg(["compaction"]), checkpoint_msg([])], "before": None}),
        ("ck_before_caps", {"messages": [checkpoint_msg(["compaction"]), checkpoint_msg(["compaction"], "user"),
                                          checkpoint_msg([]), checkpoint_msg([])], "before": 1}),
        ("ck_non_compaction_stays", {"messages": [checkpoint_msg(["compaction", "text", "compaction"]),
                                                   checkpoint_msg([])], "before": None}),
        ("ck_user_carrier_ignored", {"messages": [checkpoint_msg(["compaction"], "user"),
                                                   checkpoint_msg([])], "before": None}),
        ("ck_empty", {"messages": [], "before": None}),
    ):
        cases.append(_case("checkpoint", name, facts, mirror_drop_checkpoints(facts)))

    # watermark (5)
    for name, facts in (
        ("wm_no_watermark", watermark_facts(watermark=None)),
        ("wm_lease", watermark_facts()),
        ("wm_capped", watermark_facts(held_ids=[10, 20], watermark=100)),
        ("wm_unstamped_tail", watermark_facts(held_ids=[10, 20], verbatim_tail_ids=[None])),
        ("wm_stale_raises", watermark_facts(stale_raises=True, rewritten_held_ids=[20])),
    ):
        cases.append(_case("watermark", name, facts, mirror_watermark(facts)))

    # chain (4)
    for name, facts in (
        ("ch_single", {"start": "root", "steps": [], "cap": CHAIN_CAP}),
        ("ch_ordered", {"start": "root", "steps": [
             chain_row("a", "root", end_reason="compression", last_active=5, started_at=1),
             chain_row("b", "root", ended=False, last_active=9, started_at=2)], "cap": CHAIN_CAP}),
        ("ch_cycle", {"start": "root", "steps": [chain_row("root", "root", last_active=1)], "cap": CHAIN_CAP}),
        ("ch_cap", {"start": "s0", "steps": [chain_row(f"s{i+1}", f"s{i}", last_active=i)
                                             for i in range(4)], "cap": 2}),
    ):
        cases.append(_case("chain", name, facts, walk_chain(facts)))

    # lease (10)
    for name, facts in (
        ("lc_acquire_empty", lock_facts()),
        ("lc_acquire_other_live", lock_facts(row_holder="pid=9", row_expiry=2_000.0)),
        ("lc_acquire_expired", lock_facts(row_holder="pid=9", row_expiry=900.0)),
        ("lc_acquire_dead_holder", lock_facts(row_holder="pid=9", row_expiry=2_000.0, row_owner_dead=True)),
        ("lc_acquire_own", lock_facts(row_holder="pid=1:tid=2:nonce=abc", row_expiry=2_000.0)),
        ("lc_renew_own_expired", lock_facts(operation="renew", row_holder="pid=1:tid=2:nonce=abc",
                                             row_expiry=900.0)),
        ("lc_renew_other", lock_facts(operation="renew", row_holder="pid=9", row_expiry=2_000.0)),
        ("lc_release", lock_facts(operation="release", row_holder="pid=1:tid=2:nonce=abc", row_expiry=2_000.0)),
        ("lc_no_api", lock_facts(lock_api_available=False)),
        ("lc_lookup_error", lock_facts(lookup_error=True)),
        ("lc_publish_denied", lock_facts(operation="publish", row_holder="pid=1:tid=2:nonce=abc")),
        ("lc_publish_refresh", lock_facts(operation="publish", row_holder="pid=1:tid=2:nonce=abc",
                                           row_expiry=900.0, refreshed=True)),
        ("lc_empty_holder", lock_facts(holder="")),
    ):
        cases.append(_case("lease", name, facts, mirror_lock(facts)))

    # cache boundary (7)
    for name, facts in (
        ("cb_equal_bytes", cache_facts()),
        ("cb_drift", cache_facts(rebuilt_fingerprint="v2")),
        ("cb_seeded", cache_facts(retain_seeded_system_prompt=True, rebuilt_fingerprint="v2")),
        ("cb_no_cached", cache_facts(has_cached_system_prompt=False, rebuilt_fingerprint="v2")),
        ("cb_not_admitted", cache_facts(commit_admitted=False, rebuilt_fingerprint="v2")),
        ("cb_native_checkpoint", cache_facts(native_checkpoint=True, made_progress=False)),
        ("cb_no_progress", cache_facts(made_progress=False)),
    ):
        cases.append(_case("cache", name, facts, mirror_cache(facts)))

    counts: dict[str, int] = {}
    for case in cases:
        counts[case["kind"]] = counts.get(case["kind"], 0) + 1
    assert counts == {
        "threshold": 8, "usage": 5, "need": 6, "prefix": 7, "checkpoint": 6,
        "watermark": 5, "chain": 4, "lease": 13, "cache": 7,
    }, counts
    assert len({case["name"] for case in cases}) == len(cases)
    return cases


def main() -> None:
    cases = build_cases()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False, sort_keys=True) + "\n",
        encoding="utf-8", newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
