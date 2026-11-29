"""Record the skill-curator / bundles / hub decision contract from pinned Python.

Source of truth (read with :mod:`ast`, never imported — these modules pull config, filesystem
and network dependencies at import time):
  * `agent/curator.py` + `agent/idle_schedule.py` — interval eligibility and first-sight seeding.
  * `hermes_cli/config_defaults.py` — the `curator:` defaults.
  * `agent/skill_bundles.py` — content-digest signatures, duplicate-slug resolution and
    disabled/missing bundle members.
  * `agent/skill_utils.py` + `agent/skill_commands.py` + `cli.py` — tier shadowing, disabled
    gates, slash-key normalization and bundle-wins dispatch.
  * `tools/skills_hub_*.py` — trust ranking/dedupe, per-source trust and update status.
  * `tools/skills_guard.py` — trusted repositories and install policy (reused by the Rust core).
  * `skills/AGENTS.md`, root `AGENTS.md`, `agent/AGENTS.md` — authoring and prompt-cache rules.

The native decision core is `rust/hermes_backend/src/gateway_skill_curator.rs`; it composes the
existing pure cores `hermes_core::skill_curator` (thresholds/classification/merge) and
`rust/hermes_backend/src/gateway_skill_guard.rs` (trust/install policy) rather than duplicating
them. Its byte replay is `rust/hermes_backend/tests/gateway_skill_curator_parity.rs`; the
freshness guard is `migration/test_gateway_skill_curator_parity.py`.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_skill_curator_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_CURATOR = _REPO / "agent" / "curator.py"
_IDLE = _REPO / "agent" / "idle_schedule.py"
_DEFAULTS = _REPO / "hermes_cli" / "config_defaults.py"
_BUNDLES = _REPO / "agent" / "skill_bundles.py"
_UTILS = _REPO / "agent" / "skill_utils.py"
_COMMANDS = _REPO / "agent" / "skill_commands.py"
_CLI = _REPO / "cli.py"
_HUB_MODELS = _REPO / "tools" / "skills_hub_models.py"
_HUB_GITHUB = _REPO / "tools" / "skills_hub_github.py"
_HUB_OFFICIAL = _REPO / "tools" / "skills_hub_official.py"
_HUB_INSTALL = _REPO / "tools" / "skills_hub_install.py"
_GUARD = _REPO / "tools" / "skills_guard.py"
_SKILLS_DOC = _REPO / "skills" / "AGENTS.md"
_ROOT_DOC = _REPO / "AGENTS.md"
_AGENT_DOC = _REPO / "agent" / "AGENTS.md"
OUT = _REPO / "migration" / "fixtures" / "gateway_skill_curator.json"


def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _const(node: ast.AST) -> Any:
    """`ast.literal_eval` plus arithmetic (`24 * 7`) and `frozenset({...})` wrappers."""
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
        return {ast.literal_eval(element) for element in node.elts}
    return ast.literal_eval(node)


def _assign_literal(tree: ast.Module, name: str) -> Any:
    def pairs(target: ast.AST, value: ast.AST) -> list[tuple[str, ast.AST]]:
        if isinstance(target, ast.Name):
            return [(target.id, value)]
        if isinstance(target, (ast.Tuple, ast.List)) and isinstance(value, (ast.Tuple, ast.List)):
            return [
                pair
                for sub, sub_value in zip(target.elts, value.elts)
                for pair in pairs(sub, sub_value)
            ]
        return []

    for node in ast.walk(tree):
        if isinstance(node, ast.Assign):
            for target in node.targets:
                for found, value_node in pairs(target, node.value):
                    if found == name:
                        return _const(value_node)
        if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            if node.target.id == name and node.value is not None:
                return _const(node.value)
    raise AssertionError(f"missing literal assignment {name}")


def _functions(tree: ast.Module) -> set[str]:
    return {
        node.name
        for node in tree.body
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _all_functions(tree: ast.Module) -> set[str]:
    return {
        node.name for node in ast.walk(tree) if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _contains_string(tree: ast.Module, value: str) -> bool:
    return any(
        isinstance(node, ast.Constant) and node.value == value for node in ast.walk(tree)
    )


def _nested_dict(tree: ast.Module, key: str, required: tuple[str, ...]) -> dict[str, Any]:
    """Find a literal dict value under *key* inside any top-level assignment."""
    def find(node: ast.AST) -> dict[str, Any] | None:
        if isinstance(node, ast.Dict):
            for k, v in zip(node.keys, node.values):
                if isinstance(k, ast.Constant) and k.value == key and isinstance(v, ast.Dict):
                    if not all(isinstance(kk, ast.Constant) for kk in v.keys):
                        continue
                    try:
                        found = {kk.value: _const(vv) for kk, vv in zip(v.keys, v.values)}
                    except (ValueError, TypeError):
                        continue
                    if all(name in found for name in required):
                        return found
        for child in ast.iter_child_nodes(node):
            hit = find(child)
            if hit is not None:
                return hit
        return None

    for node in tree.body:
        if isinstance(node, ast.Assign):
            hit = find(node.value)
            if hit is not None:
                return hit
    raise AssertionError(f"missing nested dict {key}")


def _verify_python_contract() -> dict[str, Any]:
    """Pin every constant, marker and helper the Rust core relies on; drift fails at import."""
    curator = _module(_CURATOR)
    idle = _module(_IDLE)
    defaults = _module(_DEFAULTS)
    bundles = _module(_BUNDLES)
    utils = _module(_UTILS)
    commands = _module(_COMMANDS)
    cli = _module(_CLI)
    hub_models = _module(_HUB_MODELS)
    github = _module(_HUB_GITHUB)
    official = _module(_HUB_OFFICIAL)
    install = _module(_HUB_INSTALL)
    guard = _module(_GUARD)

    for name in ("should_run_now", "apply_automatic_transitions", "_bounded_count", "_config_number"):
        assert name in _functions(curator), f"missing curator helper {name}"
    assert _assign_literal(curator, "DEFAULT_INTERVAL_HOURS") == 168
    assert _assign_literal(curator, "DEFAULT_MIN_IDLE_HOURS") == 2
    assert _assign_literal(curator, "DEFAULT_STALE_AFTER_DAYS") == 14
    assert _assign_literal(curator, "DEFAULT_ARCHIVE_AFTER_DAYS") == 30
    seed_summary = (
        "deferred first run — curator seeded, will run after one interval; "
        "use `hermes curator run --dry-run` to preview now"
    )
    assert _contains_string(curator, seed_summary), "seed summary drifted"

    for name in ("interval_due", "parse_iso"):
        assert name in _functions(idle), f"missing idle helper {name}"
    assert _contains_string(idle, "last_run_at")
    interval_due_node = next(
        node for node in idle.body if isinstance(node, ast.FunctionDef) and node.name == "interval_due"
    )
    assert "seed_summary" in [
        arg.arg for arg in (*interval_due_node.args.args, *interval_due_node.args.kwonlyargs)
    ]
    idle_source = _IDLE.read_text(encoding="utf-8")
    assert "timedelta(hours=interval_hours)" in idle_source

    curator_cfg = _nested_dict(
        defaults,
        "curator",
        ("enabled", "interval_hours", "min_idle_hours", "stale_after_days", "archive_after_days"),
    )
    assert {key: curator_cfg[key] for key in (
        "enabled", "interval_hours", "min_idle_hours", "stale_after_days",
        "archive_after_days", "consolidate", "prune_builtins", "archive_ttl_days",
    )} == {
        "enabled": True,
        "interval_hours": 168,
        "min_idle_hours": 2,
        "stale_after_days": 14,
        "archive_after_days": 30,
        "consolidate": False,
        "prune_builtins": False,
        "archive_ttl_days": 0,
    }, curator_cfg

    for name in ("_bundles_sig", "scan_bundles", "get_skill_bundles", "build_bundle_invocation_message"):
        assert name in _functions(bundles), f"missing bundle helper {name}"
    bundles_source = _BUNDLES.read_text(encoding="utf-8")
    assert "hashlib.sha256" in bundles_source
    assert "Duplicate bundle slug" in bundles_source
    assert _contains_string(bundles, "*.yaml")

    for name in (
        "get_disabled_skill_names",
        "resolve_skill_catalog",
        "pick_skill_candidate",
        "provably_same_skill",
        "is_disabled_entry",
    ):
        assert name in _functions(utils), f"missing skill-utils helper {name}"
    assert _assign_literal(utils, "ESSENTIAL_SKILLS") == {"hermes-agent"}
    assert _contains_string(utils, "Ambiguous skill name ")
    assert _contains_string(utils, "platform_disabled")
    for name in ("resolve_slash_key", "slugify_skill_name", "_load_skill_blocks", "_disabled_skill_names"):
        assert name in _functions(commands), f"missing command helper {name}"
    assert "bundles win over same-named skills" in _CLI.read_text(encoding="utf-8")

    assert _assign_literal(hub_models, "TRUST_RANK") == {"builtin": 2, "trusted": 1, "community": 0}
    assert "_dedupe_by_trust" in _functions(hub_models)
    assert "trust_level_for" in _all_functions(github) and "trust_level_for" in _all_functions(official)
    assert "TRUSTED_REPOS" in _HUB_GITHUB.read_text(encoding="utf-8")
    assert _contains_string(official, "trust_level")
    assert "check_for_skill_updates" in _functions(install)
    for status in ("invalid_install", "orphaned", "unavailable", "up_to_date", "update_available"):
        assert _contains_string(install, status), status

    trusted_repos = _assign_literal(guard, "TRUSTED_REPOS")
    assert "openai/skills" in trusted_repos and "anthropics/skills" in trusted_repos
    install_policy = _assign_literal(guard, "INSTALL_POLICY")
    assert install_policy == {
        "builtin": ("allow", "allow", "allow"),
        "trusted": ("allow", "allow", "block"),
        "community": ("allow", "block", "block"),
        "agent-created": ("allow", "allow", "ask"),
    }, install_policy
    verdict_index = _assign_literal(guard, "VERDICT_INDEX")
    assert verdict_index == {"safe": 0, "caution": 1, "dangerous": 2}
    assert _assign_literal(guard, "SCANNER_VERSION") == "skills-guard-v16"

    skills_doc = _SKILLS_DOC.read_text(encoding="utf-8")
    root_doc = _ROOT_DOC.read_text(encoding="utf-8")
    agent_doc = _AGENT_DOC.read_text(encoding="utf-8")
    assert "60 chars" in skills_doc and "ends with a period" in skills_doc
    assert "prompt caching" in root_doc.lower()
    assert "byte-stable" in agent_doc and "user message" in agent_doc

    return {
        "trusted_repos": frozenset(trusted_repos),
        "install_policy": install_policy,
        "verdict_index": verdict_index,
        "seed_summary": seed_summary,
    }


CONTRACT = _verify_python_contract()
TRUSTED_REPOS = CONTRACT["trusted_repos"]
INSTALL_POLICY = CONTRACT["install_policy"]
VERDICT_INDEX = CONTRACT["verdict_index"]
SEED_SUMMARY = CONTRACT["seed_summary"]

HOUR_MS = 3_600_000
DAY_MS = 86_400_000
DEFAULT_STALE_AFTER_DAYS = 14.0
DEFAULT_ARCHIVE_AFTER_DAYS = 30.0
DEFAULT_MIN_IDLE_HOURS = 2.0
DEFAULT_INTERVAL_HOURS = 168.0
MIN_SIMILARITY_MILLI = 500
ESSENTIAL_SKILL = "hermes-agent"

FACT_KEYS = (
    "interval", "usages", "config", "now_ms", "digest", "bundles", "skill_keys", "commands",
    "catalog", "disabled", "hub", "merge_candidates", "cache",
)
INTERVAL_KEYS = ("enabled", "paused", "last_run_ms", "now_ms", "idle_hours")
USAGE_KEYS = ("name", "last_used_ms", "use_count", "source")
DIGEST_ENTRY_KEYS = ("path", "digest")
DIGEST_KEYS = ("entries", "cached_signature")
BUNDLE_MEMBER_KEYS = ("identifier", "canonical_name", "available")
BUNDLE_KEYS = ("name", "slug", "path", "valid", "members")
CATALOG_KEYS = ("name", "tier", "root", "identity", "is_skill_md", "depth", "path", "load_name")
DISABLE_KEYS = ("global", "by_platform", "platform", "essential")
HUB_KEYS = (
    "name", "identifier", "source", "index_trust", "recorded_revision", "current_revision",
    "recorded_hash", "upstream_hash", "install_valid", "orphaned", "adapter_available", "force",
    "scan_verdict", "finding_count",
)
MERGE_KEYS = ("source", "target", "score_milli")
CACHE_KEYS = ("skill_catalog_changed", "force_reload")
VERDICT_KEYS = (
    "interval", "config", "staleness", "curation", "digest", "hub_dedupe", "bundles", "catalog",
    "disabled", "hub", "merge", "cache", "prefix_stable", "system_prompt_cache_invalidated",
    "toolsets_changed", "injection_role",
)
INTERVAL_VERDICT_KEYS = ("eligible", "reason", "seeded", "interval_hours", "min_idle_hours", "elapsed_hours")
CONFIG_KEYS = ("stale_after_days", "archive_after_days", "min_idle_hours", "interval_hours")
STALENESS_KEYS = ("name", "staleness")
CURATION_KEYS = ("name", "kind", "staleness")
DIGEST_VERDICT_KEYS = ("signature", "changed", "count")
HUB_DEDUPE_ROW_KEYS = ("identifier", "trust", "source", "rank")
HUB_DEDUPE_KEYS = ("rows", "identifiers", "duplicates")
RESOLUTION_KEYS = ("command", "resolved_key", "source", "loaded", "disabled", "missing")
BUNDLE_VERDICT_KEYS = ("resolutions", "duplicate_slugs")
CATALOG_ROW_KEYS = ("name", "path", "status", "load_name")
CATALOG_VERDICT_KEYS = ("rows",)
DISABLE_VERDICT_KEYS = ("disabled",)
HUB_UPDATE_KEYS = ("name", "status")
HUB_INSTALL_KEYS = ("name", "trust", "decision", "reason")
HUB_VERDICT_KEYS = ("updates", "installs")
MERGE_ROW_KEYS = ("source", "target", "score_milli")
MERGE_VERDICT_KEYS = ("merges", "umbrellas", "rejected")
CACHE_VERDICT_KEYS = (
    "catalog_refetched", "command_map_refreshed", "system_prompt_cache_invalidated",
    "toolsets_changed", "prefix_stable", "injection_role", "reasons",
)


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_skill_curator.rs
# --------------------------------------------------------------------------- #


def _config_f64(config: dict, key: str, default: float, floor_one: bool) -> float:
    """Port of `agent/curator.py::_config_number` + `_bounded_count` (via the reused Rust core)."""
    raw = config.get(key, default)
    if isinstance(raw, bool):
        value = default
    elif isinstance(raw, (int, float)):
        value = float(raw)
    elif isinstance(raw, str):
        try:
            value = float(raw)
        except ValueError:
            value = default
    else:
        value = default
    import math
    if not math.isfinite(value) or (floor_one and value < 1):
        return default
    return value


def curator_config(config: dict) -> dict:
    parsed = {
        "stale_after_days": _config_f64(config, "stale_after_days", DEFAULT_STALE_AFTER_DAYS, True),
        "archive_after_days": _config_f64(config, "archive_after_days", DEFAULT_ARCHIVE_AFTER_DAYS, True),
        "min_idle_hours": _config_f64(config, "min_idle_hours", DEFAULT_MIN_IDLE_HOURS, False),
        "interval_hours": _config_f64(config, "interval_hours", DEFAULT_INTERVAL_HOURS, True),
    }
    if parsed["archive_after_days"] < parsed["stale_after_days"]:
        parsed["archive_after_days"] = parsed["stale_after_days"]
    return parsed


def classify_staleness(usage: dict, now_ms: int, config: dict) -> str:
    if usage["last_used_ms"] <= 0:
        return "active"
    idle_ms = max(0, now_ms - usage["last_used_ms"])
    if idle_ms < max(0, int(config["min_idle_hours"] * HOUR_MS)):
        return "active"
    idle_days = idle_ms / DAY_MS
    if usage["use_count"] == 0 and idle_days < config["stale_after_days"]:
        return "active"
    if idle_days >= config["archive_after_days"]:
        return "archived"
    if idle_days >= config["stale_after_days"]:
        return "stale"
    return "active"


def plan_curation(usages: list[dict], now_ms: int, config: dict) -> list[dict]:
    resolved = curator_config(config)
    actions = []
    for usage in usages:
        staleness = classify_staleness(usage, now_ms, resolved)
        if usage["source"].strip() != "agent":
            kind = "keep"
        elif staleness == "archived":
            kind = "archive"
        elif staleness == "stale":
            kind = "prune" if usage["use_count"] == 0 else "merge_suggest"
        else:
            kind = "keep"
        actions.append({"name": usage["name"], "kind": kind, "staleness": staleness})
    actions.sort(key=lambda action: (action["name"], action["kind"]))
    return actions


def plan_merge(candidates: list[dict], threshold: int = MIN_SIMILARITY_MILLI) -> dict:
    accepted: dict[tuple[str, str], int] = {}
    rejected: set[str] = set()
    for fact in candidates:
        source, target, score = fact["source"], fact["target"], fact["score_milli"]
        if not source or not target or source == target or score < threshold or score > 1000:
            rejected.add(source)
            continue
        key = (source, target)
        accepted[key] = max(accepted.get(key, 0), score)
    merges = [
        {"source": source, "target": target, "score_milli": score}
        for (source, target), score in accepted.items()
    ]
    merges.sort(key=lambda merge: (merge["target"], merge["source"]))
    return {
        "merges": merges,
        "umbrellas": sorted({merge["target"] for merge in merges}),
        "rejected": sorted(rejected),
    }


def interval_decision(facts: dict, config: dict) -> dict:
    last = facts["last_run_ms"]
    elapsed = max(0.0, float(facts["now_ms"] - last) / HOUR_MS) if last is not None else 0.0
    if not facts["enabled"]:
        eligible, reason = False, "disabled"
    elif facts["paused"]:
        eligible, reason = False, "paused"
    elif last is None:
        eligible, reason = False, "first_sight_seeded"
    elif elapsed < config["interval_hours"]:
        eligible, reason = False, "interval_not_due"
    elif facts["idle_hours"] < config["min_idle_hours"]:
        eligible, reason = False, "idle_not_reached"
    else:
        eligible, reason = True, "due"
    return {
        "eligible": eligible,
        "reason": reason,
        "seeded": last is None,
        "interval_hours": config["interval_hours"],
        "min_idle_hours": config["min_idle_hours"],
        "elapsed_hours": elapsed,
    }


def canonical_signature(entries: list[dict]) -> str:
    pairs = sorted((entry["path"], entry["digest"]) for entry in entries)
    return "\x1e".join(f"{path}\x1f{digest}" for path, digest in pairs)


def digest_decision(facts: dict) -> dict:
    signature = canonical_signature(facts["entries"])
    return {
        "signature": signature,
        "changed": signature != facts["cached_signature"],
        "count": len(facts["entries"]),
    }


def trust_rank(trust: str) -> int:
    return {"builtin": 2, "trusted": 1}.get(trust, 0)


def dedupe_by_trust(results: list[dict]) -> dict:
    kept: list[dict] = []
    duplicates: set[str] = set()
    for result in results:
        match = next((i for i, entry in enumerate(kept)
                      if entry["identifier"] == result["identifier"]), None)
        if match is None:
            kept.append(dict(result))
        else:
            if trust_rank(result["trust"]) > trust_rank(kept[match]["trust"]):
                kept[match] = dict(result)
            duplicates.add(result["identifier"])
    indexed = sorted(enumerate(kept), key=lambda pair: (-trust_rank(pair[1]["trust"]), pair[0]))
    rows = [
        {
            "identifier": entry["identifier"],
            "trust": entry["trust"],
            "source": entry["source"],
            "rank": trust_rank(entry["trust"]),
        }
        for _, entry in indexed
    ]
    return {
        "rows": rows,
        "identifiers": [row["identifier"] for row in rows],
        "duplicates": sorted(duplicates),
    }


def slugify(name: str) -> str:
    collapsed = []
    for character in name.lower():
        if character in (" ", "_"):
            collapsed.append("-")
        elif character.isalnum() or character == "-":
            collapsed.append(character)
    collapsed = "".join(collapsed)
    return re.sub(r"-{2,}", "-", collapsed).strip("-")


def resolve_slash_key(command: str, keys: set[str]) -> str | None:
    if not command:
        return None
    exact = "/" + command.lower()
    if exact in keys:
        return exact
    normalized = "/" + command.replace("_", "-").lower()
    return normalized if normalized in keys else None


def member_disabled(member: dict, disabled: set[str]) -> bool:
    canonical = member["canonical_name"]
    if canonical in disabled or member["identifier"] in disabled:
        return True
    if ":" in canonical and canonical.split(":", 1)[1] in disabled:
        return True
    return False


def bundle_decision(facts: dict, disabled: set[str]) -> dict:
    by_slug: dict[str, dict] = {}
    duplicate_slugs: set[str] = set()
    for bundle in facts["bundles"]:
        if not bundle["valid"]:
            continue
        key = "/" + bundle["slug"]
        if key in by_slug:
            duplicate_slugs.add(bundle["slug"])
            continue
        by_slug[key] = bundle
    keys = set(by_slug) | {"/" + key.lower() for key in facts["skill_keys"]}
    resolutions = []
    for command in facts["commands"]:
        resolved_key = resolve_slash_key(command, keys)
        if resolved_key is None:
            resolutions.append({
                "command": command, "resolved_key": None, "source": "none",
                "loaded": [], "disabled": [], "missing": [],
            })
            continue
        bundle = by_slug.get(resolved_key)
        if bundle is None:
            resolutions.append({
                "command": command, "resolved_key": resolved_key, "source": "skill",
                "loaded": [], "disabled": [], "missing": [],
            })
            continue
        seen: set[str] = set()
        loaded: list[str] = []
        disabled_members: list[str] = []
        missing: list[str] = []
        for member in bundle["members"]:
            if not member["identifier"] or member["identifier"] in seen:
                continue
            seen.add(member["identifier"])
            if not member["available"]:
                missing.append(member["identifier"])
            elif member_disabled(member, disabled):
                disabled_members.append(member["canonical_name"])
            else:
                loaded.append(member["canonical_name"])
        resolutions.append({
            "command": command, "resolved_key": resolved_key, "source": "bundle",
            "loaded": loaded, "disabled": disabled_members, "missing": missing,
        })
    return {"resolutions": resolutions, "duplicate_slugs": sorted(duplicate_slugs)}


def _rank(entry: dict) -> tuple[int, int]:
    return (0 if entry["is_skill_md"] else 1, entry["depth"])


def pick_candidate(indexes: list[int], entries: list[dict]) -> int | None:
    top = min(entries[i]["tier"] for i in indexes)
    contenders = [i for i in indexes if entries[i]["tier"] == top]
    if len(contenders) > 1:
        first = contenders[0]
        same_root = all(entries[i]["root"] == entries[first]["root"] for i in contenders)
        same_identity = all(entries[i]["identity"] == entries[first]["identity"] for i in contenders)
        if same_root and same_identity:
            ranked = sorted(contenders, key=lambda i: _rank(entries[i]))
            if _rank(entries[ranked[0]]) != _rank(entries[ranked[1]]):
                return ranked[0]
        return None
    return contenders[0]


def catalog_decision(entries: list[dict]) -> dict:
    groups: dict[str, list[int]] = {}
    for index, entry in enumerate(entries):
        groups.setdefault(entry["name"], []).append(index)
    winners = {name: pick_candidate(indexes, entries) for name, indexes in groups.items()}
    rows = []
    for index, entry in enumerate(entries):
        group = groups[entry["name"]]
        higher = any(entries[other]["tier"] < entry["tier"] for other in group)
        winner = winners[entry["name"]]
        if higher or (winner is not None and winner != index):
            status, load_name = "shadowed", None
        elif winner == index:
            status, load_name = "unique", entry["name"]
        else:
            status, load_name = "ambiguous", entry["load_name"]
        rows.append({"name": entry["name"], "path": entry["path"], "status": status, "load_name": load_name})
    rows.sort(key=lambda row: (row["name"], row["path"]))
    return {"rows": rows}


def disable_decision(facts: dict) -> dict:
    disabled = set(facts["global"]) | set(facts["by_platform"].get(facts["platform"], []))
    essential = set(facts["essential"]) | {ESSENTIAL_SKILL}
    return {"disabled": sorted(disabled - essential)}


def hub_trust(entry: dict) -> str:
    if entry["source"] in ("github", "skills.sh", "skills-sh"):
        parts = entry["identifier"].split("/", 2)
        if len(parts) >= 2 and f"{parts[0]}/{parts[1]}" in TRUSTED_REPOS:
            return "trusted"
        return "community"
    if entry["source"] == "official":
        trust = entry["index_trust"]
        return trust if trust in ("builtin", "trusted", "community", "agent-created") else "community"
    return "community"


def install_decision(trust: str, verdict: str, force: bool, finding_count: int) -> tuple[str, str]:
    decision = INSTALL_POLICY[trust][VERDICT_INDEX[verdict]]
    hard_block = verdict == "dangerous" and trust in ("community", "trusted")
    if decision == "allow":
        return "allow", f"Allowed ({trust} source, {verdict} verdict)"
    if force and not hard_block:
        return "allow", f"Force-installed despite {verdict} verdict ({finding_count} findings)"
    if decision == "ask":
        return "ask", f"Requires confirmation ({trust} source + {verdict} verdict, {finding_count} findings)"
    reason = f"Blocked ({trust} source + {verdict} verdict, {finding_count} findings). "
    return "block", reason + (
        "--force does not override a dangerous verdict." if hard_block else "Use --force to override."
    )


def hub_decision(entries: list[dict]) -> dict:
    updates: list[dict] = []
    installs: list[dict] = []
    for entry in entries:
        if not entry["install_valid"]:
            status = "invalid_install"
        elif entry["orphaned"]:
            status = "orphaned"
        elif not entry["adapter_available"]:
            status = "unavailable"
        elif entry["recorded_revision"] is not None and entry["recorded_revision"] == entry["current_revision"]:
            status = "up_to_date"
        elif entry["upstream_hash"] is None:
            status = "unavailable"
        elif entry["upstream_hash"] == entry["recorded_hash"]:
            status = "up_to_date"
        else:
            status = "update_available"
        updates.append({"name": entry["name"], "status": status})
        trust = hub_trust(entry)
        decision, reason = install_decision(trust, entry["scan_verdict"], entry["force"], entry["finding_count"])
        installs.append({"name": entry["name"], "trust": trust, "decision": decision, "reason": reason})
    return {"updates": updates, "installs": installs}


def cache_decision(facts: dict, digest: dict, hub: dict) -> dict:
    hub_update = any(row["status"] == "update_available" for row in hub["updates"])
    churn = digest["changed"] or facts["skill_catalog_changed"] or hub_update or facts["force_reload"]
    reasons = []
    if digest["changed"]:
        reasons.append("digest:changed")
    if facts["skill_catalog_changed"]:
        reasons.append("catalog:changed")
    if hub_update:
        reasons.append("hub:update_available")
    if facts["force_reload"]:
        reasons.append("reload:forced")
    return {
        "catalog_refetched": churn,
        "command_map_refreshed": churn,
        "system_prompt_cache_invalidated": False,
        "toolsets_changed": False,
        "prefix_stable": True,
        "injection_role": "user",
        "reasons": reasons,
    }


def mirror(facts: dict) -> dict:
    config = curator_config(facts["config"])
    interval = interval_decision(facts["interval"], config)
    staleness = [
        {"name": usage["name"], "staleness": classify_staleness(usage, facts["now_ms"], config)}
        for usage in facts["usages"]
    ]
    curation = plan_curation(facts["usages"], facts["now_ms"], facts["config"])
    digest = digest_decision(facts["digest"])
    disabled = disable_decision(facts["disabled"])
    disabled_set = set(disabled["disabled"])
    hub_dedupe = dedupe_by_trust([
        {
            "identifier": entry["identifier"],
            "trust": hub_trust(entry),
            "source": entry["source"],
        }
        for entry in facts["hub"]
    ])
    bundles = bundle_decision(facts, disabled_set)
    catalog = catalog_decision(facts["catalog"])
    hub = hub_decision(facts["hub"])
    merge = plan_merge(facts["merge_candidates"])
    cache = cache_decision(facts["cache"], digest, hub)
    return {
        "interval": interval,
        "config": config,
        "staleness": staleness,
        "curation": curation,
        "digest": digest,
        "hub_dedupe": hub_dedupe,
        "bundles": bundles,
        "catalog": catalog,
        "disabled": disabled,
        "hub": hub,
        "merge": merge,
        "cache": cache,
        "prefix_stable": True,
        "system_prompt_cache_invalidated": False,
        "toolsets_changed": False,
        "injection_role": "user",
    }


# --------------------------------------------------------------------------- #
# Case builders
# --------------------------------------------------------------------------- #


def interval(
    enabled: bool = True,
    last_run_ms: int | None = 0,
    now_ms: int = HOUR_MS * 200,
    idle_hours: float = 24.0,
    paused: bool = False,
) -> dict:
    return {
        "enabled": enabled, "paused": paused, "last_run_ms": last_run_ms,
        "now_ms": now_ms, "idle_hours": float(idle_hours),
    }


def usage(name: str, idle_days: float, count: int, source: str = "agent", now_ms: int = HOUR_MS * 24 * 100) -> dict:
    return {
        "name": name,
        "last_used_ms": int(now_ms - idle_days * DAY_MS),
        "use_count": count,
        "source": source,
    }


def digest(entries: list[dict] | None = None, cached: str = "") -> dict:
    return {"entries": entries or [], "cached_signature": cached}


def dent(path: str, value: str) -> dict:
    return {"path": path, "digest": value}


def member(identifier: str, canonical: str = "", available: bool = True) -> dict:
    return {"identifier": identifier, "canonical_name": canonical or identifier, "available": available}


def bundle(name: str, slug: str, members: list[dict] | None = None, path: str = "", valid: bool = True) -> dict:
    return {
        "name": name, "slug": slug, "path": path or f"/bundles/{slug}.yaml",
        "valid": valid, "members": members or [],
    }


def entry(
    name: str,
    tier: int,
    root: str,
    identity: str,
    path: str = "",
    is_skill_md: bool = True,
    depth: int = 1,
    load_name: str | None = None,
) -> dict:
    return {
        "name": name, "tier": tier, "root": root, "identity": identity,
        "is_skill_md": is_skill_md, "depth": depth,
        "path": path or f"{root}/{name}/SKILL.md", "load_name": load_name,
    }


def disable(global_names: list[str] | None = None, platform_names: dict | None = None, platform: str = "win32") -> dict:
    return {
        "global": list(global_names or []),
        "by_platform": {key: list(value) for key, value in (platform_names or {}).items()},
        "platform": platform,
        "essential": [],
    }


def hub_entry(
    name: str,
    source: str = "github",
    identifier: str = "someone/repo/skill",
    index_trust: str = "community",
    scan_verdict: str = "safe",
    recorded_revision: str | None = None,
    current_revision: str | None = None,
    recorded_hash: str = "hash-a",
    upstream_hash: str | None = None,
    install_valid: bool = True,
    orphaned: bool = False,
    adapter_available: bool = True,
    force: bool = False,
    finding_count: int = 0,
) -> dict:
    return {
        "name": name, "identifier": identifier, "source": source, "index_trust": index_trust,
        "recorded_revision": recorded_revision, "current_revision": current_revision,
        "recorded_hash": recorded_hash, "upstream_hash": upstream_hash,
        "install_valid": install_valid, "orphaned": orphaned, "adapter_available": adapter_available,
        "force": force, "scan_verdict": scan_verdict, "finding_count": finding_count,
    }


def cache(skill_catalog_changed: bool = False, force_reload: bool = False) -> dict:
    return {"skill_catalog_changed": skill_catalog_changed, "force_reload": force_reload}


def facts(
    name: str,
    *,
    interval_facts: dict | None = None,
    usages: list[dict] | None = None,
    config: dict | None = None,
    now_ms: int = HOUR_MS * 24 * 100,
    digest_facts: dict | None = None,
    bundles: list[dict] | None = None,
    skill_keys: list[str] | None = None,
    commands: list[str] | None = None,
    catalog: list[dict] | None = None,
    disabled: dict | None = None,
    hub: list[dict] | None = None,
    merge: list[dict] | None = None,
    cache_facts: dict | None = None,
) -> dict:
    result = {
        "interval": interval_facts if interval_facts is not None else interval(),
        "usages": list(usages or []),
        "config": dict(config or {}),
        "now_ms": now_ms,
        "digest": digest_facts if digest_facts is not None else digest(),
        "bundles": list(bundles or []),
        "skill_keys": list(skill_keys or []),
        "commands": list(commands or []),
        "catalog": list(catalog or []),
        "disabled": disabled if disabled is not None else disable(),
        "hub": list(hub or []),
        "merge_candidates": list(merge or []),
        "cache": cache_facts if cache_facts is not None else cache(),
    }
    assert tuple(result) == FACT_KEYS
    return result


def cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, f: dict) -> None:
        expected = mirror(f)
        assert tuple(expected) == VERDICT_KEYS
        assert tuple(expected["interval"]) == INTERVAL_VERDICT_KEYS
        assert tuple(expected["config"]) == CONFIG_KEYS
        assert tuple(expected["digest"]) == DIGEST_VERDICT_KEYS
        assert tuple(expected["hub_dedupe"]) == HUB_DEDUPE_KEYS
        assert tuple(expected["bundles"]) == BUNDLE_VERDICT_KEYS
        assert tuple(expected["catalog"]) == CATALOG_VERDICT_KEYS
        assert tuple(expected["disabled"]) == DISABLE_VERDICT_KEYS
        assert tuple(expected["hub"]) == HUB_VERDICT_KEYS
        assert tuple(expected["merge"]) == MERGE_VERDICT_KEYS
        assert tuple(expected["cache"]) == CACHE_VERDICT_KEYS
        for row in expected["hub_dedupe"]["rows"]:
            assert tuple(row) == HUB_DEDUPE_ROW_KEYS
        for row in expected["bundles"]["resolutions"]:
            assert tuple(row) == RESOLUTION_KEYS
        for row in expected["catalog"]["rows"]:
            assert tuple(row) == CATALOG_ROW_KEYS
        for row in expected["hub"]["updates"]:
            assert tuple(row) == HUB_UPDATE_KEYS
        for row in expected["hub"]["installs"]:
            assert tuple(row) == HUB_INSTALL_KEYS
        for row in expected["merge"]["merges"]:
            assert tuple(row) == MERGE_ROW_KEYS
        assert tuple(f) == FACT_KEYS
        assert tuple(f["interval"]) == INTERVAL_KEYS
        assert tuple(f["digest"]) == DIGEST_KEYS
        assert tuple(f["disabled"]) == DISABLE_KEYS
        assert tuple(f["cache"]) == CACHE_KEYS
        recorded.append({"name": name, "input": f, "expected": expected})

    # --- interval eligibility -------------------------------------------------
    add("interval_enabled_due", facts("interval_enabled_due"))
    add("interval_first_sight_seeded", facts(
        "interval_first_sight_seeded", interval_facts=interval(last_run_ms=None)))
    add("interval_paused", facts("interval_paused", interval_facts=interval(paused=True)))
    add("interval_disabled", facts("interval_disabled", interval_facts=interval(enabled=False)))
    add("interval_not_due", facts(
        "interval_not_due", interval_facts=interval(now_ms=HOUR_MS * 100, last_run_ms=0)))
    add("interval_idle_not_reached", facts(
        "interval_idle_not_reached", interval_facts=interval(idle_hours=1.0)))
    add("interval_custom_threshold", facts(
        "interval_custom_threshold", config={"interval_hours": 6, "min_idle_hours": 1},
        interval_facts=interval(now_ms=HOUR_MS * 7, idle_hours=2.0)))
    add("interval_bad_config_fallback", facts(
        "interval_bad_config_fallback", config={"interval_hours": "bad"},
        interval_facts=interval(now_ms=HOUR_MS * 100, last_run_ms=0)))

    # --- stale / archive thresholds (reused core) -----------------------------
    add("staleness_defaults", facts("staleness_defaults", usages=[
        usage("fresh", 1, 3), usage("stale-used", 20, 4),
        usage("zero-stale", 20, 0), usage("ancient", 45, 2),
        usage("bundled-old", 60, 2, "bundled"),
    ]))
    add("staleness_custom_thresholds", facts("staleness_custom_thresholds",
        config={"stale_after_days": 7, "archive_after_days": 10, "min_idle_hours": 1},
        usages=[usage("mid", 8, 2), usage("old", 12, 2), usage("young-zero", 5, 0)]))
    add("staleness_inverted_clamped", facts("staleness_inverted_clamped",
        config={"stale_after_days": 30, "archive_after_days": 10},
        usages=[usage("mid", 25, 1), usage("old", 35, 1)]))
    add("staleness_unanchored_defers", facts("staleness_unanchored_defers", usages=[
        {"name": "no-anchor", "last_used_ms": 0, "use_count": 0, "source": "agent"},
        {"name": "negative", "last_used_ms": -5, "use_count": 3, "source": "agent"},
    ]))

    # --- digest / dedupe ordering ---------------------------------------------
    add("digest_signature_change", facts("digest_signature_change", digest_facts=digest([
        dent("a.yaml", "1"), dent("b.yaml", "2")], cached="old-signature")))
    add("digest_reorder_is_stable", facts("digest_reorder_is_stable", digest_facts=digest([
        dent("b.yaml", "2"), dent("a.yaml", "1")],
        cached="a.yaml\x1f1\x1eb.yaml\x1f2")))
    add("digest_empty_unchanged", facts("digest_empty_unchanged"))
    add("hub_dedupe_trust_precedence", facts("hub_dedupe_trust_precedence", hub=[
        hub_entry("a", source="clawhub", identifier="x/skill", index_trust="community"),
        hub_entry("b", source="official", identifier="x/skill", index_trust="builtin"),
        hub_entry("c", source="github", identifier="openai/skills/pdf", index_trust="trusted"),
    ]))
    add("hub_dedupe_first_wins_ties", facts("hub_dedupe_first_wins_ties", hub=[
        hub_entry("first", source="official", identifier="official/a", index_trust="trusted"),
        hub_entry("second", source="github", identifier="official/a", index_trust="trusted"),
    ]))
    add("hub_dedupe_stable_rank_sort", facts("hub_dedupe_stable_rank_sort", hub=[
        hub_entry("c1", source="clawhub", identifier="c/1"),
        hub_entry("b1", source="github", identifier="anthropics/skills/a", index_trust="trusted"),
        hub_entry("c2", source="url", identifier="c/2"),
        hub_entry("b2", source="github", identifier="openai/skills/b", index_trust="trusted"),
        hub_entry("a1", source="official", identifier="official/x", index_trust="builtin"),
    ]))

    # --- bundle resolution / shadowing ----------------------------------------
    add("bundle_wins_over_skill", facts("bundle_wins_over_skill",
        bundles=[bundle("Deploy", "deploy", [member("deploy-skill", "deploy-skill")])],
        skill_keys=["deploy"], commands=["deploy"]))
    add("bundle_duplicate_slug_first_wins", facts("bundle_duplicate_slug_first_wins",
        bundles=[
            bundle("First", "alpha", [member("one", "one")], path="/bundles/a.yaml"),
            bundle("Second", "alpha", [member("two", "two")], path="/bundles/b.yaml"),
        ], commands=["alpha"]))
    add("bundle_underscore_alias", facts("bundle_underscore_alias",
        bundles=[bundle("My Bundle", "my-bundle", [member("m", "m")])],
        commands=["my_bundle", "missing"]))
    add("bundle_disabled_and_missing_members", facts("bundle_disabled_and_missing_members",
        bundles=[bundle("Ops", "ops", [
            member("good", "good"),
            member("bad", "bad"),
            member("gone", "gone", available=False),
            member("good", "good"),
            member("ns:tool", "ns:tool"),
        ])],
        commands=["ops"],
        disabled=disable(global_names=["bad", "tool"])))

    # --- skill catalog shadowing ----------------------------------------------
    add("catalog_shadowed_by_higher_tier", facts("catalog_shadowed_by_higher_tier", catalog=[
        entry("alpha", 0, "/project", "id-a", path="/project/.hermes/skills/alpha/SKILL.md"),
        entry("alpha", 1, "/home", "id-b", path="/home/.hermes/skills/alpha/SKILL.md"),
    ]))
    add("catalog_ambiguous_same_tier", facts("catalog_ambiguous_same_tier", catalog=[
        entry("alpha", 1, "/home", "id-a", path="/home/a/alpha/SKILL.md", load_name="alpha"),
        entry("alpha", 1, "/home", "id-b", path="/home/b/alpha/SKILL.md", load_name="alpha"),
    ]))
    add("catalog_identical_copies_best_rank", facts("catalog_identical_copies_best_rank", catalog=[
        entry("alpha", 1, "/home", "same", path="/home/alpha.md", is_skill_md=False, depth=1, load_name="alpha"),
        entry("alpha", 1, "/home", "same", path="/home/alpha/SKILL.md", is_skill_md=True, depth=2, load_name="alpha"),
    ]))

    # --- enable / disable gates across scopes ---------------------------------
    add("disabled_global_platform_union", facts("disabled_global_platform_union",
        disabled=disable(global_names=["global-one", ESSENTIAL_SKILL],
                         platform_names={"win32": ["platform-one"], "linux": ["other"]})))
    add("disabled_entry_matches_alias", facts("disabled_entry_matches_alias",
        bundles=[bundle("Ops", "ops", [member("ns:tool", "ns:tool")])],
        commands=["ops"], disabled=disable(global_names=["tool"])))

    # --- hub install / update trust -------------------------------------------
    add("hub_update_up_to_date_revision", facts("hub_update_up_to_date_revision", hub=[
        hub_entry("pdf", recorded_revision="rev-1", current_revision="rev-1"),
    ]))
    add("hub_update_available", facts("hub_update_available", hub=[
        hub_entry("pdf", recorded_hash="hash-a", upstream_hash="hash-b"),
    ]))
    add("hub_update_orphaned", facts("hub_update_orphaned", hub=[hub_entry("gone", orphaned=True)]))
    add("hub_update_invalid_install", facts("hub_update_invalid_install",
        hub=[hub_entry("bad", install_valid=False)]))
    add("hub_update_unavailable", facts("hub_update_unavailable",
        hub=[hub_entry("missing", adapter_available=False)]))
    add("hub_install_trusted_allowed", facts("hub_install_trusted_allowed", hub=[
        hub_entry("official-skill", source="github", identifier="openai/skills/pdf", scan_verdict="safe"),
    ]))
    add("hub_install_community_dangerous_blocked", facts("hub_install_community_dangerous_blocked", hub=[
        hub_entry("risky", source="clawhub", identifier="someone/risky",
                  scan_verdict="dangerous", finding_count=3),
    ]))
    add("hub_install_force_caution", facts("hub_install_force_caution", hub=[
        hub_entry("risky", source="clawhub", identifier="someone/risky",
                  scan_verdict="caution", finding_count=2, force=True),
    ]))
    add("hub_install_official_builtin", facts("hub_install_official_builtin", hub=[
        hub_entry("builtin-skill", source="official", identifier="official/builtin-skill",
                  index_trust="builtin", scan_verdict="caution"),
    ]))

    # --- merge dedupe (reused core) -------------------------------------------
    add("merge_dedupe_threshold", facts("merge_dedupe_threshold", merge=[
        {"source": "a", "target": "umbrella", "score_milli": 900},
        {"source": "b", "target": "umbrella", "score_milli": 700},
        {"source": "c", "target": "umbrella", "score_milli": 400},
        {"source": "umbrella", "target": "umbrella", "score_milli": 950},
    ]))

    # --- cache-boundary impact -------------------------------------------------
    add("cache_bundle_churn_refetch_only", facts("cache_bundle_churn_refetch_only",
        digest_facts=digest([dent("a.yaml", "1")], cached="stale")))
    add("cache_hub_update_refetch_only", facts("cache_hub_update_refetch_only", hub=[
        hub_entry("pdf", recorded_hash="hash-a", upstream_hash="hash-b"),
    ]))
    add("cache_stable_all", facts("cache_stable_all"))
    add("cache_explicit_reload", facts("cache_explicit_reload", cache_facts=cache(force_reload=True)))

    assert len({case["name"] for case in recorded}) == len(recorded)
    for case in recorded:
        for key in ("usages", "bundles", "catalog", "hub", "merge_candidates"):
            shape = {
                "usages": USAGE_KEYS, "bundles": BUNDLE_KEYS, "catalog": CATALOG_KEYS,
                "hub": HUB_KEYS, "merge_candidates": MERGE_KEYS,
            }[key]
            for item in case["input"][key]:
                assert tuple(item) == shape, (case["name"], key)
        for item in case["input"]["digest"]["entries"]:
            assert tuple(item) == DIGEST_ENTRY_KEYS
        for item in case["input"]["bundles"]:
            for row in item["members"]:
                assert tuple(row) == BUNDLE_MEMBER_KEYS
    return recorded


def build() -> dict:
    return {
        "schema": "hermes-gateway-skill-curator-v1",
        "partial": (
            "Pure decisions only: hashing, file walks, ISO parsing, network and the live "
            "scheduler are injected facts; no filesystem, env, clock, network or secrets."
        ),
        "source": (
            "agent/curator.py + agent/idle_schedule.py + agent/skill_bundles.py + "
            "agent/skill_utils.py + tools/skills_hub_*.py + tools/skills_guard.py; "
            "reuses hermes_core::skill_curator and gateway_skill_guard"
        ),
        "seed_summary": SEED_SUMMARY,
        "fact_keys": list(FACT_KEYS),
        "verdict_keys": list(VERDICT_KEYS),
        "cases": cases(),
    }


def main() -> None:
    fixture = build()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(fixture, ensure_ascii=False, indent=2) + "\n", encoding="utf-8"
    )
    print(f"wrote {OUT} ({len(fixture['cases'])} cases)")


if __name__ == "__main__":
    main()
