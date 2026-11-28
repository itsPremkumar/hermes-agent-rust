"""Record deterministic gateway MEMORY.md / USER.md boundary decisions.

The Rust port (``rust/hermes_backend/src/gateway_memory.rs``) is a pure decision
layer over injected facts. This generator NEVER imports an agent, opens a user
home, reads a store, calls an LLM or touches the filesystem beyond the pinned
source files: it parses the real sources with ``ast``, asserts every constant,
branch and field set the port relies on, then computes expected outcomes with a
small Python MIRROR of those exact decisions. Drift in a source or a mirror
fails generation loudly; ``migration/test_gateway_memory_parity.py`` re-runs it
as a freshness guard.

Sources asserted (all read-only):
  * ``tools/memory_tool_store.py`` -- parsing, dedupe, caps, snapshot, gates,
    batch ordering and the consolidation retry cap.
  * ``agent/memory_provider.py`` -- profile-bound provider lifecycle and the
    pre-compress checkpoint API version.
  * ``agent/system_prompt.py`` -- the frozen block is the injected system text.
  * ``agent/prompt_cache_boundary.py`` -- registered stable-prefix bounds.
  * ``agent/conversation_compression.py`` -- memory publish after refusal gates,
    the immutable pre-compression snapshot and the boundary cache rebuild.
  * ``hermes_cli/config_defaults.py`` -- the Python char-limit defaults.
  * root ``AGENTS.md`` / ``agent/AGENTS.md`` -- prompt caching is sacred; the
    only context mutation is compression; homes are profile-scoped.

This module complements (does not duplicate) ``hermes_core::memory_model``
(per-entry parse/render/flush/batch) and ``gateway_compaction::boundary_verdict``
(post-commit cache action): it decides eligibility, profile scope, whether a
memory change may reach the cached prefix, and the commit ordering around it.

Run with the pinned test python:
  <test python> migration/gen_gateway_memory_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_memory.json"

# Constants mirrored from the pinned production sources (asserted below).
MEMORY_CHAR_LIMIT = 2200
USER_CHAR_LIMIT = 1375
MAX_CONSOLIDATION_FAILURES_PER_TURN = 3
ENTRY_DELIMITER = "\n§\n"
MEMORY_HEADER = "MEMORY (your personal notes)"
USER_HEADER = "USER PROFILE (who the user is)"
PRE_COMPRESS_CHECKPOINT_API_VERSION = 2
CORE_MEMORY_PROVIDER_SENTINELS = frozenset({"", "default", "builtin", "built-in", "none"})
MAX_PREFIX_ENTRIES = 32
MAX_PREFIX_CHARS = 4 * 1024 * 1024
COMPRESSION_REASON = "compression"
CACHE_BREAK_CAUSES = (
    "cache_expired",
    "compression",
    "model_switch",
    "provider_reported_miss",
    "system_prompt_rebuild",
    "toolset_change",
)


# ------------------------------------------------------------------ source reads ----


def _source(path: str) -> tuple[str, ast.Module]:
    text = (_REPO / path).read_text(encoding="utf-8")
    return text, ast.parse(text, filename=path)


def _text(path: str) -> str:
    return (_REPO / path).read_text(encoding="utf-8")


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
    """Fail here -- not in a Rust test -- when a pinned source shape changes."""
    store_text, store_tree = _source("tools/memory_tool_store.py")
    assert _const(store_tree, "ENTRY_DELIMITER") == ENTRY_DELIMITER
    assert _const(store_tree, "MEMORY_BLOCK_HEADERS") == {
        "memory": MEMORY_HEADER,
        "user": USER_HEADER,
    }
    store_cls = _class(store_tree, "MemoryStore")
    init_defaults = _defaults(_function(store_cls, "__init__"))
    assert init_defaults["memory_char_limit"] == MEMORY_CHAR_LIMIT
    assert init_defaults["user_char_limit"] == USER_CHAR_LIMIT
    assert _const(store_cls, "_MAX_CONSOLIDATION_FAILURES_PER_TURN") == MAX_CONSOLIDATION_FAILURES_PER_TURN
    assert "raw.split(ENTRY_DELIMITER)" in _segment(store_text, _function(store_cls, "_parse_entries"))
    assert "list(dict.fromkeys" in _segment(store_text, _function(store_cls, "load_from_disk"))
    assert "_system_prompt_snapshot.get(target" in _segment(
        store_text, _function(store_cls, "format_for_system_prompt")
    )
    assert '"═" * 46' in _segment(store_text, _function(store_cls, "_render_block"))
    assert "new_total = len(ENTRY_DELIMITER.join(working))" in _segment(
        store_text, _function(store_cls, "_batch")
    )
    assert "if content not in working:" in _segment(
        store_text, _function(store_cls, "_apply_batch_op")
    )
    assert "if not read_ok:" in _segment(store_text, _function(store_cls, "_mutate"))
    assert "> self._char_limit(target)" in _segment(
        store_text, _function(store_cls, "_has_oversized_entry")
    )
    assert "<= self._MAX_CONSOLIDATION_FAILURES_PER_TURN" in _segment(
        store_text, _function(store_cls, "_consolidation_failure")
    )

    provider_text, provider_tree = _source("agent/memory_provider.py")
    assert _const(provider_tree, "PRE_COMPRESS_CHECKPOINT_API_VERSION") == PRE_COMPRESS_CHECKPOINT_API_VERSION
    assert _const(provider_tree, "CORE_MEMORY_PROVIDER_SENTINELS") == CORE_MEMORY_PROVIDER_SENTINELS
    assert "copy_context" in provider_text  # child scopes inherit, never a bare thread
    _function(provider_tree, "is_core_memory_provider")

    _, prompt_tree = _source("agent/system_prompt.py")
    _function(prompt_tree, "_memory_parts")
    assert "format_for_system_prompt(kind)" in _text("agent/system_prompt.py")

    boundary_text, boundary_tree = _source("agent/prompt_cache_boundary.py")
    assert _const(boundary_tree, "_MAX_ENTRIES") == MAX_PREFIX_ENTRIES
    assert _const(boundary_tree, "_MAX_CHARS") == MAX_PREFIX_CHARS
    _function(boundary_tree, "register_stable_prefix")
    assert "non-whitespace tail" in boundary_text

    compression_text, compression_tree = _source("agent/conversation_compression.py")
    _function(compression_tree, "_rebuild_system_prompt_at_boundary")
    for needle in (
        "_retain_seeded_system_prompt",
        "_build_system_prompt(system_message)",
        "Publish memory only after every refusal gate",
        "agent.commit_memory_session(original_messages)",
    ):
        assert needle in compression_text, needle

    defaults_text = _text("hermes_cli/config_defaults.py")
    assert '"memory_char_limit": 2200' in defaults_text
    assert '"user_char_limit": 1375' in defaults_text

    assert "prompt caching is sacred" in _text("AGENTS.md")
    agent_guide = _text("agent/AGENTS.md")
    assert "byte-stable for the life of" in agent_guide
    assert "the ONLY context mutation is compression" in agent_guide
    assert "def get_hermes_home(" in _text("hermes_constants.py")

    # The sibling cores exist; this module must not absorb their decisions.
    assert "boundary_verdict" in _text("rust/hermes_backend/src/gateway_compaction.rs")
    assert "apply_automatic_transitions" in _text("rust/hermes_core/src/skill_curator.rs")
    assert "parse_sections" in _text("rust/hermes_core/src/memory_model.rs")


# ------------------------------------------------------------------- mirrors ----


def _default_limit(section: str) -> int:
    return USER_CHAR_LIMIT if section == "user" else MEMORY_CHAR_LIMIT


def _header(section: str) -> str:
    return USER_HEADER if section == "user" else MEMORY_HEADER


def mirror_normalize(f: dict[str, Any]) -> dict[str, Any]:
    section = "user" if f["section"] == "user" else "memory"
    raw = f["raw"]
    if f["has_bom"] and raw.startswith("\ufeff"):
        raw = raw[1:]
    entries: list[str] = []
    duplicates = 0
    for piece in raw.split(ENTRY_DELIMITER):
        text = piece.strip()
        if not text:
            continue
        if text in entries:
            duplicates += 1
            continue
        entries.append(text)
    limit = f["char_limit"] or _default_limit(section)
    chars = len(ENTRY_DELIMITER.join(entries))
    return {
        "section": section,
        "header": _header(section),
        "entries": entries,
        "duplicates_dropped": duplicates,
        "chars": chars,
        "limit": limit,
        "over_cap": chars > limit,
        "empty": not entries,
    }


def mirror_read(f: dict[str, Any]) -> dict[str, Any]:
    if not f["host_feature_enabled"]:
        decision, reason = "denied_hosted", "hosted_memory_unavailable"
    elif not f["profile_ok"]:
        decision, reason = "denied_foreign_profile", "foreign_profile"
    elif f["multiplex_active"] and not f["scope_bound"]:
        decision, reason = "denied_unscoped", "unscoped_multiplex_read"
    elif not f["target_enabled"]:
        decision, reason = "denied_target", "target_disabled"
    elif not f["read_ok"]:
        decision, reason = "empty_fallback", "read_failed_read_only"
    else:
        decision, reason = "loaded", "loaded"
    return {"decision": decision, "reason": reason}


def mirror_write(f: dict[str, Any]) -> dict[str, Any]:
    refusal: tuple[str, str] | None
    if not f["host_feature_enabled"]:
        refusal = ("denied_hosted", "hosted")
    elif not f["profile_ok"]:
        refusal = ("denied_foreign_profile", "foreign_profile")
    elif f["multiplex_active"] and not f["scope_bound"]:
        refusal = ("denied_unscoped", "unscoped")
    elif not f["target_enabled"]:
        refusal = ("denied_target", "target_disabled")
    elif f["threat_hit"]:
        refusal = ("threat_blocked", "scan_blocked")
    elif not f["read_ok"]:
        refusal = ("denied_unreadable", "read_failed")
    elif f["oversized_drift"] and f["grows"]:
        refusal = ("drift_refused", "drift")
    elif f["would_empty"] and not f["single_remove"]:
        refusal = ("would_empty", "would_empty")
    else:
        limit = f["char_limit"] or _default_limit(f["section"])
        refusal = (
            ("over_budget", "over_budget")
            if f["grows"] and f["final_chars"] > limit
            else None
        )

    if refusal is not None and f["consolidation_failures"] >= MAX_CONSOLIDATION_FAILURES_PER_TURN:
        return {
            "decision": "terminal_retry_cap",
            "failure_class": "retry_cap",
            "changed": False,
            "terminal": True,
        }
    if refusal is not None:
        return {
            "decision": refusal[0],
            "failure_class": refusal[1],
            "changed": False,
            "terminal": False,
        }
    return {
        "decision": "committed" if f["commit"] else "dry_run_ok",
        "failure_class": "none",
        "changed": bool(f["commit"]),
        "terminal": False,
    }


def mirror_scope(f: dict[str, Any]) -> dict[str, Any]:
    caller = f["caller_profile"]
    if (
        caller is not None
        and caller != f["owner_profile"]
        and caller not in f["inherited_profiles"]
    ):
        decision, reason = "denied_foreign_profile", "foreign_profile"
    elif f["multiplex_active"] and not f["scope_bound"]:
        decision, reason = "denied_unscoped", "unscoped_multiplex_caller"
    elif not f["current_home_matches_owner"]:
        decision, reason = "enter_owner", "home_mismatch_rebind"
    else:
        decision, reason = "keep_current", "owner_scope_current"
    denied = decision.startswith("denied_")
    return {
        "decision": decision,
        "reason": reason,
        "denied": denied,
        "may_serve": not denied and decision != "enter_owner",
    }


def mirror_boundary(f: dict[str, Any]) -> dict[str, Any]:
    denied = (
        {"action": "denied_foreign_profile", "reason": "foreign_profile"}
        if not f["profile_ok"]
        else (
            {"action": "denied_unregistered_boundary", "reason": "unregistered_boundary"}
            if not f["boundary_registered"]
            else None
        )
    )
    if denied is not None:
        return {**denied, "injected": False, "cache_break": False, "preserve_identity": False}
    has_block = f["target_enabled"] and f["snapshot_frozen"] and f["snapshot_nonempty"]
    if not has_block:
        return {
            "action": "skipped",
            "reason": "no_frozen_block",
            "injected": False,
            "cache_break": False,
            "preserve_identity": False,
        }
    if f["commit_admitted"] and f["compression"]:
        if f["retain_seeded"]:
            reason, cache_break, preserve = "seeded_prompt_retained", False, True
        elif f["has_cached_prompt"] and f["cached_fingerprint"] == f["rebuilt_fingerprint"]:
            reason, cache_break, preserve = "compression_keep_equal", False, True
        else:
            reason, cache_break, preserve = "compression_rebuild", True, False
        return {
            "action": "rebuilt_at_compression",
            "reason": reason,
            "injected": True,
            "cache_break": cache_break,
            "preserve_identity": preserve,
        }
    if f["builder_drift_pending"] and f["mid_conversation"]:
        return {
            "action": "deferred_to_compression",
            "reason": "drift_deferred_to_compression",
            "injected": True,
            "cache_break": False,
            "preserve_identity": True,
        }
    return {
        "action": "frozen_snapshot",
        "reason": "live_write_snapshot_frozen" if f["memory_revision_changed"] else "snapshot_unchanged",
        "injected": True,
        "cache_break": False,
        "preserve_identity": True,
    }


def mirror_commit(f: dict[str, Any]) -> dict[str, Any]:
    if not f["profile_ok"]:
        refusal = "foreign_profile"
    elif not f["boundary_registered"]:
        refusal = "unregistered_boundary"
    elif not f["admitted"]:
        refusal = "unadmitted"
    elif not f["refusal_gate_open"]:
        refusal = "refusal_gate"
    elif f["checkpoint_required"] and not f["checkpoint_ready"]:
        refusal = "checkpoint_unavailable"
    else:
        refusal = None
    if refusal is not None:
        if refusal == "unadmitted":
            decision = "deferred"
        elif refusal in {"refusal_gate", "checkpoint_unavailable"}:
            decision = "refused"
        else:
            decision = "denied"
        return {"decision": decision, "reason": refusal, "order": [], "memory_publish": False}

    order = ["refusal_gates"]
    publish = f["memory_flush_ready"] and f["snapshot_immutable"]
    if publish:
        order.append("memory_publish")
    if f["transcript_ready"]:
        order.append("transcript_commit")
    if f["session_rebind_ready"]:
        order.append("session_rebind")
    order.append("cache_boundary")
    return {
        "decision": "ordered",
        "reason": "compression_commit_order" if f["compression"] else "boundary_commit_order",
        "order": order,
        "memory_publish": publish,
    }


MIRRORS = {
    "normalize": mirror_normalize,
    "read": mirror_read,
    "write": mirror_write,
    "scope": mirror_scope,
    "boundary": mirror_boundary,
    "commit": mirror_commit,
}


# ------------------------------------------------------------------- cases ----


def _normalize(
    name: str, raw: str, *, section: str = "memory", has_bom: bool = False, char_limit: int = 0
) -> dict[str, Any]:
    return {
        "name": name,
        "kind": "normalize",
        "facts": {
            "section": section,
            "raw": raw,
            "has_bom": has_bom,
            "char_limit": char_limit,
        },
    }


def _read(name: str, **overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "section": "memory",
        "host_feature_enabled": True,
        "target_enabled": True,
        "profile_ok": True,
        "scope_bound": True,
        "multiplex_active": True,
        "read_ok": True,
    }
    facts.update(overrides)
    return {"name": name, "kind": "read", "facts": facts}


def _write(name: str, **overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "section": "memory",
        "host_feature_enabled": True,
        "target_enabled": True,
        "profile_ok": True,
        "scope_bound": True,
        "multiplex_active": True,
        "read_ok": True,
        "threat_hit": False,
        "oversized_drift": False,
        "grows": True,
        "final_chars": 10,
        "char_limit": 0,
        "would_empty": False,
        "single_remove": False,
        "commit": True,
        "consolidation_failures": 0,
    }
    facts.update(overrides)
    return {"name": name, "kind": "write", "facts": facts}


def _scope(name: str, **overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "multiplex_active": True,
        "owner_profile": "alpha",
        "caller_profile": "alpha",
        "scope_bound": True,
        "current_home_matches_owner": True,
        "inherited_profiles": [],
    }
    facts.update(overrides)
    return {"name": name, "kind": "scope", "facts": facts}


def _boundary(name: str, **overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "profile_ok": True,
        "boundary_registered": True,
        "target_enabled": True,
        "snapshot_frozen": True,
        "snapshot_nonempty": True,
        "mid_conversation": False,
        "memory_revision_changed": False,
        "builder_drift_pending": False,
        "commit_admitted": False,
        "compression": False,
        "retain_seeded": False,
        "has_cached_prompt": True,
        "cached_fingerprint": "v1",
        "rebuilt_fingerprint": "v1",
    }
    facts.update(overrides)
    return {"name": name, "kind": "boundary", "facts": facts}


def _commit(name: str, **overrides: Any) -> dict[str, Any]:
    facts: dict[str, Any] = {
        "profile_ok": True,
        "boundary_registered": True,
        "admitted": True,
        "refusal_gate_open": True,
        "checkpoint_required": False,
        "checkpoint_ready": False,
        "snapshot_immutable": True,
        "memory_flush_ready": True,
        "transcript_ready": True,
        "session_rebind_ready": True,
        "compression": True,
    }
    facts.update(overrides)
    return {"name": name, "kind": "commit", "facts": facts}


def build_cases() -> list[dict[str, Any]]:
    """46 deterministic cases: 7 normalize, 6 read, 11 write, 6 scope, 8 boundary, 8 commit."""
    assert_source_shapes()

    cases: list[dict[str, Any]] = [
        _normalize("normalize_empty_file", ""),
        _normalize("normalize_bare_section_sign_survives", "a § b" + ENTRY_DELIMITER + "c"),
        _normalize(
            "normalize_dedupe_first_wins",
            ENTRY_DELIMITER.join(["alpha", "alpha", "beta", "alpha"]),
        ),
        _normalize("normalize_bom_is_stripped", "\ufefffirst" + ENTRY_DELIMITER + "second", has_bom=True),
        _normalize("normalize_over_cap_warns_never_truncates", "x" * 12, char_limit=5),
        _normalize(
            "normalize_user_default_cap",
            ENTRY_DELIMITER.join(["u1", "u2"]),
            section="user",
        ),
        _normalize("normalize_blank_entries_dropped", "\n§\n   \n§\n  keep  "),
        _read("read_hosted_denied", host_feature_enabled=False),
        _read("read_foreign_profile_denied", profile_ok=False),
        _read("read_unscoped_multiplex_denied", scope_bound=False),
        _read("read_target_disabled", target_enabled=False),
        _read("read_unreadable_is_empty_for_read_only", read_ok=False),
        _read("read_loaded_from_owner_home", section="user"),
        _write("write_hosted_denied", host_feature_enabled=False),
        _write("write_foreign_profile_denied", profile_ok=False),
        _write("write_unscoped_multiplex_denied", scope_bound=False),
        _write("write_target_disabled", target_enabled=False),
        _write("write_threat_blocked_before_disk", threat_hit=True),
        _write("write_unreadable_refused", read_ok=False),
        _write("write_drift_refused_when_batch_grows", oversized_drift=True),
        _write("write_would_empty_refused", would_empty=True),
        _write("write_single_remove_of_last_entry_allowed", would_empty=True, single_remove=True, grows=False),
        _write("write_over_budget_checked_on_final_state", final_chars=2201),
        _write("write_retry_cap_is_terminal", final_chars=2201, consolidation_failures=3),
        _scope("scope_owner_keeps_current"),
        _scope("scope_foreign_caller_denied", caller_profile="beta"),
        _scope("scope_inherited_child_allowed", caller_profile="child", inherited_profiles=["child"]),
        _scope("scope_unscoped_multiplex_denied", scope_bound=False),
        _scope("scope_home_mismatch_requires_rebind", current_home_matches_owner=False),
        _scope("scope_single_profile_keeps_current", multiplex_active=False, scope_bound=False),
        _boundary("boundary_unregistered_denied", boundary_registered=False),
        _boundary("boundary_foreign_profile_denied", profile_ok=False),
        _boundary("boundary_no_frozen_block_skipped", snapshot_nonempty=False),
        _boundary(
            "boundary_live_write_keeps_frozen_snapshot",
            mid_conversation=True,
            memory_revision_changed=True,
        ),
        _boundary(
            "boundary_builder_drift_deferred",
            mid_conversation=True,
            builder_drift_pending=True,
            rebuilt_fingerprint="v2",
        ),
        _boundary(
            "boundary_compression_equal_keeps_identity",
            commit_admitted=True,
            compression=True,
        ),
        _boundary(
            "boundary_compression_drift_is_the_sanctioned_break",
            commit_admitted=True,
            compression=True,
            memory_revision_changed=True,
            rebuilt_fingerprint="v7",
        ),
        _boundary(
            "boundary_retained_seeded_prompt_keeps_prefix",
            commit_admitted=True,
            compression=True,
            retain_seeded=True,
            rebuilt_fingerprint="v2",
        ),
        _commit("commit_unadmitted_deferred", admitted=False),
        _commit("commit_foreign_profile_denied", profile_ok=False),
        _commit("commit_unregistered_boundary_denied", boundary_registered=False),
        _commit("commit_refusal_gate_refused", refusal_gate_open=False),
        _commit("commit_checkpoint_unavailable_refused", checkpoint_required=True),
        _commit("commit_full_ordered_sequence"),
        _commit("commit_no_memory_flush_skips_publish", memory_flush_ready=False),
        _commit("commit_no_rebind_still_ends_at_cache_boundary", session_rebind_ready=False),
    ]

    for case in cases:
        case["expected"] = MIRRORS[case["kind"]](case["facts"])
    return cases


def build_fixture() -> list[dict[str, Any]]:
    cases = build_cases()
    names = [case["name"] for case in cases]
    assert len(names) == len(set(names)), "duplicate case names"
    assert len(cases) == 46
    return cases


def main() -> None:
    fixture = build_fixture()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT}: {len(fixture)} cases")


if __name__ == "__main__":
    main()
