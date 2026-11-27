"""Record the untrusted-skill-handling / JIT-projection decision contract from pinned Python.

Source of truth (read with :mod:`ast`, never imported — the guard module pulls in heavy
tooling and does filesystem work at import time):
  * `tools/skills_guard.py` — trust resolution, verdict/install policy, doc-note demotion,
    severity ordering, structural limits and the scanner version.
  * `agent/skill_commands.py` — the stable-prefix builder, published scope signature,
    dir-signature freshness check and explicit reload.
  * `session_rules/turns.py` — the exact scaffold markers.
  * `agent/skill_utils.py` / `tests/skills/test_authoring_standards.py` — the description
    hardline and marketing-word regex.
  * `skills/AGENTS.md`, root `AGENTS.md`, `agent/AGENTS.md` — authoring and prompt-cache
    invariants (skills ride USER messages; system prompt and toolsets stay byte-stable).

The native decision core is `rust/hermes_backend/src/gateway_skill_guard.rs`; its byte replay is
`rust/hermes_backend/tests/gateway_skill_guard_parity.rs`; the freshness guard is
`migration/test_gateway_skill_guard_parity.py`.

Run with the pinned test python (stdlib only):
    <test python> migration/gen_gateway_skill_guard_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
_GUARD = _REPO / "tools" / "skills_guard.py"
_COMMANDS = _REPO / "agent" / "skill_commands.py"
_TURNS = _REPO / "session_rules" / "turns.py"
_UTILS = _REPO / "agent" / "skill_utils.py"
_STANDARDS = _REPO / "tests" / "skills" / "test_authoring_standards.py"
_SKILLS_DOC = _REPO / "skills" / "AGENTS.md"
_ROOT_DOC = _REPO / "AGENTS.md"
_AGENT_DOC = _REPO / "agent" / "AGENTS.md"
OUT = _REPO / "migration" / "fixtures" / "gateway_skill_guard.json"


def _module(path: Path) -> ast.Module:
    return ast.parse(path.read_text(encoding="utf-8"), filename=str(path))


def _literal(node: ast.AST) -> Any:
    """ast.literal_eval plus the `frozenset({...})` / `set({...})` wrappers Python uses."""
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name):
        if node.func.id in {"frozenset", "set"} and len(node.args) == 1:
            return _literal(node.args[0])
    if isinstance(node, ast.Set):
        return {ast.literal_eval(element) for element in node.elts}
    return ast.literal_eval(node)


def _assign_literal(tree: ast.Module, name: str) -> Any:
    def pairs(target: ast.AST, value: ast.AST) -> list[tuple[str, ast.AST]]:
        if isinstance(target, ast.Name):
            return [(target.id, value)]
        if isinstance(target, (ast.Tuple, ast.List)) and isinstance(
            value, (ast.Tuple, ast.List)
        ):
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
                        return _literal(value_node)
        if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            if node.target.id == name and node.value is not None:
                return _literal(node.value)
    raise AssertionError(f"missing literal assignment {name}")


def _functions(tree: ast.Module) -> set[str]:
    return {
        node.name
        for node in tree.body
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _contains_string(tree: ast.Module, value: str) -> bool:
    return any(
        isinstance(node, ast.Constant) and node.value == value for node in ast.walk(tree)
    )


def _verify_python_contract() -> dict[str, Any]:
    """Pin every constant/marker the Rust core relies on; drift fails at import time."""
    guard = _module(_GUARD)
    commands = _module(_COMMANDS)
    turns = _module(_TURNS)
    utils = _module(_UTILS)
    standards = _module(_STANDARDS)

    for name in (
        "_resolve_trust_level",
        "_determine_verdict",
        "should_allow_install",
        "_check_structure",
        "scan_skill",
    ):
        assert name in _functions(guard), f"missing guard helper {name}"

    scanner_version = _assign_literal(guard, "SCANNER_VERSION")
    assert scanner_version == "skills-guard-v16", scanner_version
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
    assert verdict_index == {"safe": 0, "caution": 1, "dangerous": 2}, verdict_index
    aliases = _assign_literal(guard, "_SOURCE_PREFIX_ALIASES")
    assert aliases == ("skills-sh/", "skills.sh/", "skils-sh/", "skils.sh/"), aliases
    doc_note_ids = _assign_literal(guard, "_DOC_NOTE_IDS")
    assert doc_note_ids == {"sudo_usage", "bind_all_interfaces"}, doc_note_ids
    severity_order = _assign_literal(guard, "_SEVERITY_ORDER")
    assert severity_order == {"critical": 0, "high": 1, "medium": 2, "low": 3}
    assert _assign_literal(guard, "MAX_FILE_COUNT") == 50
    assert _assign_literal(guard, "MAX_SINGLE_FILE_KB") == 256
    assert _assign_literal(guard, "MAX_TOTAL_SIZE_KB") == 5120

    for name in (
        "append_user_instruction",
        "published_scopes_signature",
        "_skill_dirs_signature",
        "get_skill_commands",
        "reload_skills",
        "build_skill_invocation_message",
        "_build_skill_message",
    ):
        assert name in _functions(commands), f"missing skill command {name}"
    assert any(
        isinstance(node, ast.ImportFrom)
        and node.module == "agent.prompt_cache_boundary"
        and any(alias.name == "register_stable_prefix" for alias in node.names)
        for node in ast.walk(commands)
    ), "stable-prefix registration drifted"
    max_watched = _assign_literal(commands, "_MAX_WATCHED_SCOPES")
    assert max_watched == 32, max_watched

    markers = {
        name: _assign_literal(turns, name)
        for name in (
            "_SKILL_INVOCATION_PREFIX",
            "_SINGLE_SKILL_MARKER",
            "_SINGLE_SKILL_INSTRUCTION",
            "_RUNTIME_NOTE",
            "_BUNDLE_MARKER",
            "_BUNDLE_USER_INSTRUCTION",
        )
    }
    assert markers == {
        "_SKILL_INVOCATION_PREFIX": "[IMPORTANT: The user has invoked the ",
        "_SINGLE_SKILL_MARKER": "The full skill content is loaded below.]",
        "_SINGLE_SKILL_INSTRUCTION": (
            "The user has provided the following instruction alongside the skill invocation: "
        ),
        "_RUNTIME_NOTE": "\n\n[Runtime note:",
        "_BUNDLE_MARKER": " skill bundle,",
        "_BUNDLE_USER_INSTRUCTION": "\nUser instruction: ",
    }, markers

    desc_limit = _assign_literal(utils, "SKILL_PROMPT_DESC_LIMIT")
    assert desc_limit == 60, desc_limit
    marketing_pattern = None
    for node in standards.body:
        if isinstance(node, ast.Assign) and any(
            isinstance(t, ast.Name) and t.id == "MARKETING" for t in node.targets
        ):
            call = node.value
            if isinstance(call, ast.Call) and call.args:
                marketing_pattern = ast.literal_eval(call.args[0])
    assert marketing_pattern == (
        r"\b(powerful|comprehensive|seamless|revolutionary|cutting-edge|state-of-the-art)\b"
    ), marketing_pattern

    skills_doc = _SKILLS_DOC.read_text(encoding="utf-8")
    root_doc = _ROOT_DOC.read_text(encoding="utf-8")
    agent_doc = _AGENT_DOC.read_text(encoding="utf-8")
    assert "60 chars" in skills_doc and "ends with a period" in skills_doc
    assert "prompt caching" in root_doc.lower()
    assert "never the system prompt" in agent_doc
    assert "byte-stable" in agent_doc

    return {
        "scanner_version": scanner_version,
        "trusted_repos": tuple(sorted(trusted_repos)),
        "install_policy": install_policy,
        "verdict_index": verdict_index,
        "aliases": aliases,
        "doc_note_ids": frozenset(doc_note_ids),
        "severity_order": severity_order,
        "max_watched": max_watched,
        "markers": markers,
        "desc_limit": desc_limit,
        "marketing": re.compile(marketing_pattern or "", re.IGNORECASE),
    }


CONTRACT = _verify_python_contract()

SCANNER_VERSION = CONTRACT["scanner_version"]
TRUSTED_REPOS = CONTRACT["trusted_repos"]
INSTALL_POLICY = CONTRACT["install_policy"]
VERDICT_INDEX = CONTRACT["verdict_index"]
SOURCE_PREFIX_ALIASES = CONTRACT["aliases"]
DOC_NOTE_IDS = CONTRACT["doc_note_ids"]
SEVERITY_ORDER = CONTRACT["severity_order"]
MAX_WATCHED_SCOPES = CONTRACT["max_watched"]
INVOCATION_PREFIX = CONTRACT["markers"]["_SKILL_INVOCATION_PREFIX"]
SINGLE_SKILL_MARKER = CONTRACT["markers"]["_SINGLE_SKILL_MARKER"]
INSTRUCTION_MARKER = CONTRACT["markers"]["_SINGLE_SKILL_INSTRUCTION"]
RUNTIME_NOTE_MARKER = CONTRACT["markers"]["_RUNTIME_NOTE"]
DESC_LIMIT = CONTRACT["desc_limit"]
MARKETING = CONTRACT["marketing"]

FACT_KEYS = (
    "name",
    "source",
    "trust_override",
    "force",
    "findings",
    "frontmatter",
    "path",
    "activation",
    "signature",
    "projection",
)
FINDING_KEYS = ("pattern_id", "severity", "category", "file")
FM_KEYS = (
    "has_fence",
    "name",
    "dir_name",
    "description",
    "required_fields_present",
    "has_tags",
    "platforms",
    "environments",
    "requires_apps",
)
PATH_KEYS = ("skill_root", "relative_path", "symlinks", "broken")
ACT_KEYS = ("platform", "env_keys", "available_app")
SCOPE_KEYS = ("home", "project", "dirs_signature")
SIG_KEYS = ("ambient_signature", "scopes", "published", "explicit_reload")
PROJECTION_KEYS = ("skill_name", "scaffold_blocks", "instruction", "runtime_note")
VERDICT_KEYS = (
    "trust",
    "scan_verdict",
    "effective_findings",
    "install",
    "install_reason",
    "frontmatter_reasons",
    "path",
    "path_safe",
    "activation_gates_pass",
    "activated",
    "fail_closed",
    "reasons",
    "signature_rows",
    "prefix_stable",
    "system_prompt_cache_invalidated",
    "toolsets_changed",
    "reload",
    "projection",
)
RELOAD_KEYS = (
    "needed",
    "scopes_to_rescan",
    "explicit",
    "prefix_invalidated",
    "plugin_projection_invalidated",
)
PROJECTION_VERDICT_KEYS = (
    "role",
    "message",
    "stable_prefix",
    "boundary_registered",
    "volatile_tail",
    "system_prompt_mutated",
    "toolsets_changed",
)


# --------------------------------------------------------------------------- #
# Pure Python mirror of gateway_skill_guard.rs
# --------------------------------------------------------------------------- #


def _parse_trust(value: str | None) -> str:
    if value is None:
        return "community"
    return value if value in {"builtin", "trusted", "community", "agent-created"} else "community"


def resolve_trust(source: str) -> str:
    stripped = source
    for alias in SOURCE_PREFIX_ALIASES:
        if source.startswith(alias):
            stripped = source[len(alias) :]
            break
    if stripped == "agent-created":
        return "agent-created"
    if stripped == "official":
        return "builtin"
    if any(
        stripped == repo or stripped.startswith(f"{repo}/") for repo in TRUSTED_REPOS
    ):
        return "trusted"
    return "community"


def effective_findings(trust: str, findings: list[dict]) -> list[dict]:
    result = [dict(finding) for finding in findings]
    if trust == "community":
        for finding in result:
            if (
                finding["severity"] in ("critical", "high")
                and finding["pattern_id"] in DOC_NOTE_IDS
                and finding["file"].lower().endswith(".md")
            ):
                finding["severity"] = "medium"
    result.sort(
        key=lambda f: (
            SEVERITY_ORDER.get(f["severity"], 4),
            f["pattern_id"],
            f["file"],
        )
    )
    return result


def determine_verdict(findings: list[dict]) -> str:
    severities = {f["severity"] for f in findings}
    if "critical" in severities:
        return "dangerous"
    if "high" in severities:
        return "caution"
    return "safe"


def install_decision(
    trust: str, verdict: str, force: bool, finding_count: int
) -> tuple[str, str]:
    decision = INSTALL_POLICY[trust][VERDICT_INDEX[verdict]]
    hard_block = verdict == "dangerous" and trust in ("community", "trusted")
    if decision == "allow":
        return "allow", f"Allowed ({trust} source, {verdict} verdict)"
    if force and not hard_block:
        return (
            "allow",
            f"Force-installed despite {verdict} verdict ({finding_count} findings)",
        )
    if decision == "ask":
        return (
            "ask",
            f"Requires confirmation ({trust} source + {verdict} verdict, {finding_count} findings)",
        )
    reason = f"Blocked ({trust} source + {verdict} verdict, {finding_count} findings). "
    return (
        "block",
        reason
        + (
            "--force does not override a dangerous verdict."
            if hard_block
            else "Use --force to override."
        ),
    )


def validate_frontmatter(fm: dict) -> list[str]:
    reasons: list[str] = []
    if not fm["has_fence"]:
        reasons.append("no_frontmatter_fence")
    if not fm["name"]:
        reasons.append("missing_name")
    elif fm["dir_name"] and fm["name"] != fm["dir_name"]:
        reasons.append("name_mismatch")
    if not fm["required_fields_present"]:
        reasons.append("missing_required_fields")
    if not fm["has_tags"]:
        reasons.append("missing_tags")
    if not fm["description"]:
        reasons.append("missing_description")
    else:
        if len(fm["description"]) > DESC_LIMIT:
            reasons.append("description_too_long")
        if not fm["description"].rstrip().endswith("."):
            reasons.append("description_without_period")
        if MARKETING.search(fm["description"]):
            reasons.append("marketing_description")
    return reasons


def _split_parts(path: str) -> list[str]:
    return [
        part
        for segment in path.split("\\")
        for part in segment.split("/")
        if part and part != "."
    ]


def _absolute(path: str) -> bool:
    return (
        path.startswith("/")
        or path.startswith("\\")
        or (len(path) >= 2 and path[0].isalpha() and path[1] == ":")
    )


def _normalize(base: list[str], extra: list[str]) -> list[str] | None:
    result = list(base)
    for part in extra:
        if part == "..":
            if not result:
                return None
            result.pop()
        else:
            result.append(part)
    return result


def _within(path: list[str], root: list[str]) -> bool:
    return len(path) >= len(root) and path[: len(root)] == root


def resolve_skill_path(f: dict) -> str:
    raw_root = _split_parts(f["skill_root"])
    if not raw_root or not _absolute(f["skill_root"]):
        return "malformed_path"
    root = _normalize([], raw_root)
    if root is None:
        return "malformed_path"
    if _absolute(f["relative_path"]):
        return "traversal_escape"
    candidate = _split_parts(f["relative_path"])
    if not candidate:
        return "malformed_path"
    current = list(root)
    hops = 0
    for component in candidate:
        if component == "..":
            if len(current) <= len(root):
                return "traversal_escape"
            current.pop()
            continue
        probe = current + [component]
        key = "/".join(probe[len(root) :])
        if key in f["broken"]:
            return "broken_symlink"
        if key in f["symlinks"]:
            hops += 1
            target = f["symlinks"][key]
            if hops > 8 or not target:
                return "broken_symlink"
            target_parts = _split_parts(target)
            if _absolute(target):
                resolved = _normalize([], target_parts)
                if resolved is None:
                    return "malformed_path"
                if not _within(resolved, root):
                    return "symlink_escape"
                current = resolved
            else:
                resolved = _normalize(current, target_parts)
                if resolved is None or not _within(resolved, root):
                    return "symlink_escape"
                current = resolved
        else:
            current = probe
    return "inside" if _within(current, root) else "symlink_escape"


def _platform_matches(platforms: list[str], current: str) -> bool:
    if not platforms:
        return True
    mapped = {"macos": "darwin", "linux": "linux", "windows": "win32"}
    for value in platforms:
        normalized = value.strip().lower()
        target = mapped.get(normalized, normalized)
        if current.startswith(target):
            return True
    return False


def activation_gates(fm: dict, facts: dict) -> bool:
    platforms = fm["platforms"]
    environments = fm["environments"]
    apps = fm["requires_apps"]

    if not _platform_matches(platforms, facts["platform"]):
        return False
    if environments:
        env_ok = False
        for tag in environments:
            normalized = tag.strip().lower()
            if not normalized:
                continue
            if normalized in ("kanban", "docker", "s6"):
                if any(
                    key.strip().lower() == normalized for key in facts["env_keys"]
                ):
                    env_ok = True
                    break
            else:
                env_ok = True
                break
        if not env_ok:
            return False
    if apps:
        available = facts["available_app"].strip()
        if not available or not all(
            name.strip() and name.strip() == available for name in apps
        ):
            return False
    return True


def scope_key(home: str, project: str) -> str:
    return home + "\x1f" + project


def scope_signature(facts: dict) -> list[dict]:
    scopes = sorted(
        {(s["home"], s["project"] or "") for s in facts["scopes"] if s["home"]}
    )[:MAX_WATCHED_SCOPES]
    rows: list[dict] = [
        {
            "home": "",
            "project": None,
            "dirs_signature": facts["ambient_signature"],
        }
    ]
    for home, project in scopes:
        found = next(
            (
                s
                for s in facts["scopes"]
                if s["home"] == home and (s["project"] or "") == project
            ),
            None,
        )
        rows.append(
            {
                "home": home,
                "project": project or None,
                "dirs_signature": found["dirs_signature"] if found else None,
            }
        )
    return rows


def reload_decision(facts: dict) -> dict:
    keys = set(facts["published"])
    for scope in facts["scopes"]:
        keys.add(scope_key(scope["home"], scope["project"] or ""))
    rescan: list[str] = []
    for key in sorted(keys):
        if facts["explicit_reload"]:
            rescan.append(key)
            continue
        current = next(
            (
                s["dirs_signature"]
                for s in facts["scopes"]
                if scope_key(s["home"], s["project"] or "") == key
            ),
            None,
        )
        if current is None:
            continue
        if key not in facts["published"] or facts["published"][key] != current:
            rescan.append(key)
    needed = facts["explicit_reload"] or bool(rescan)
    return {
        "needed": needed,
        "scopes_to_rescan": rescan,
        "explicit": facts["explicit_reload"],
        "prefix_invalidated": False,
        "plugin_projection_invalidated": needed,
    }


def activation_note(skill_name: str) -> str:
    return (
        f'{INVOCATION_PREFIX}"{skill_name}" skill, indicating they want you to follow '
        f"its instructions. {SINGLE_SKILL_MARKER}"
    )


def project_skill_message(facts: dict) -> dict:
    parts = list(facts["scaffold_blocks"])
    stable_prefix = ""
    if facts["instruction"]:
        stable_prefix = "\n".join(parts) + "\n" + INSTRUCTION_MARKER
        parts.append(INSTRUCTION_MARKER + facts["instruction"])
    if facts["runtime_note"]:
        parts.append("")
        parts.append(f"[Runtime note: {facts['runtime_note']}]")
    message = "\n".join(parts)
    registered = bool(stable_prefix) and message.startswith(stable_prefix) and len(message) > len(
        stable_prefix
    )
    tail = message[len(stable_prefix) :] if registered else ""
    return {
        "role": "user",
        "message": message,
        "stable_prefix": stable_prefix,
        "boundary_registered": registered,
        "volatile_tail": tail,
        "system_prompt_mutated": False,
        "toolsets_changed": False,
    }


def mirror(facts: dict) -> dict:
    trust = facts["trust_override"] or resolve_trust(facts["source"])
    findings = effective_findings(trust, facts["findings"])
    verdict = determine_verdict(findings)
    install, reason = install_decision(trust, verdict, facts["force"], len(findings))
    fm_reasons = validate_frontmatter(facts["frontmatter"])
    path = resolve_skill_path(facts["path"])
    gates = activation_gates(facts["frontmatter"], facts["activation"])

    reasons: list[str] = []
    if install != "allow":
        reasons.append(f"install:{install}")
    if fm_reasons:
        reasons.append("frontmatter:" + ",".join(fm_reasons))
    if path != "inside":
        reasons.append(f"path:{path}")
    if not gates:
        reasons.append("activation:gates")
    fail_closed = install != "allow" or bool(fm_reasons) or path != "inside"
    activated = not fail_closed and gates

    return {
        "trust": trust,
        "scan_verdict": verdict,
        "effective_findings": findings,
        "install": install,
        "install_reason": reason,
        "frontmatter_reasons": fm_reasons,
        "path": path,
        "path_safe": path == "inside",
        "activation_gates_pass": gates,
        "activated": activated,
        "fail_closed": fail_closed,
        "reasons": reasons,
        "signature_rows": scope_signature(facts["signature"]),
        "prefix_stable": True,
        "system_prompt_cache_invalidated": False,
        "toolsets_changed": False,
        "reload": reload_decision(facts["signature"]),
        "projection": project_skill_message(facts["projection"]),
    }


# --------------------------------------------------------------------------- #
# Case builders
# --------------------------------------------------------------------------- #

_ROOT_DIR = "/home/u/.hermes/skills/demo"


def finding(pid: str, severity: str, category: str, file: str = "SKILL.md") -> dict:
    return {
        "pattern_id": pid,
        "severity": severity,
        "category": category,
        "file": file,
    }


def fm(
    name: str = "demo",
    description: str = "Do one thing.",
    **overrides: Any,
) -> dict:
    result: dict[str, Any] = {
        "has_fence": True,
        "name": name,
        "dir_name": name,
        "description": description,
        "required_fields_present": True,
        "has_tags": True,
        "platforms": [],
        "environments": [],
        "requires_apps": [],
    }
    result.update(overrides)
    assert tuple(result) == FM_KEYS
    return result


def path_facts(
    relative_path: str = "SKILL.md",
    *,
    root: str = _ROOT_DIR,
    symlinks: dict[str, str] | None = None,
    broken: list[str] | None = None,
) -> dict:
    return {
        "skill_root": root,
        "relative_path": relative_path,
        "symlinks": dict(symlinks or {}),
        "broken": list(broken or []),
    }


def activation(
    platform: str = "win32",
    env_keys: list[str] | None = None,
    available_app: str = "",
) -> dict:
    return {
        "platform": platform,
        "env_keys": list(env_keys or []),
        "available_app": available_app,
    }


def scope(home: str, project: str | None, signature: str | None) -> dict:
    return {"home": home, "project": project, "dirs_signature": signature}


def signature(
    ambient: str | None = None,
    scopes: list[dict] | None = None,
    published: dict[str, str] | None = None,
    explicit: bool = False,
) -> dict:
    return {
        "ambient_signature": ambient,
        "scopes": list(scopes or []),
        "published": dict(published or {}),
        "explicit_reload": explicit,
    }


def projection(
    instruction: str = "",
    runtime_note: str = "",
    blocks: list[str] | None = None,
) -> dict:
    return {
        "skill_name": "demo",
        "scaffold_blocks": list(blocks or [activation_note("demo"), "", "Body."]),
        "instruction": instruction,
        "runtime_note": runtime_note,
    }


def facts(
    name: str = "demo",
    source: str = "official",
    *,
    trust_override: str | None = None,
    force: bool = False,
    findings: list[dict] | None = None,
    frontmatter: dict | None = None,
    path: dict | None = None,
    act: dict | None = None,
    sig: dict | None = None,
    proj: dict | None = None,
) -> dict:
    result: dict[str, Any] = {
        "name": name,
        "source": source,
        "trust_override": trust_override,
        "force": force,
        "findings": list(findings or []),
        "frontmatter": frontmatter if frontmatter is not None else fm(),
        "path": path if path is not None else path_facts(),
        "activation": act if act is not None else activation(),
        "signature": sig if sig is not None else signature(),
        "projection": proj if proj is not None else projection(),
    }
    assert tuple(result) == FACT_KEYS
    return result


def cases() -> list[dict]:
    recorded: list[dict] = []

    def add(name: str, f: dict) -> None:
        expected = mirror(f)
        assert tuple(expected) == VERDICT_KEYS
        assert tuple(expected["reload"]) == RELOAD_KEYS
        assert tuple(expected["projection"]) == PROJECTION_VERDICT_KEYS
        for row in expected["signature_rows"]:
            assert tuple(row) == SCOPE_KEYS
        recorded.append({"name": name, "input": f, "expected": expected})

    add("builtin_clean_no_boundary", facts())

    add(
        "builtin_single_skill_boundary",
        facts(proj=projection(instruction="summarise the release")),
    )

    add(
        "instruction_with_runtime_note",
        facts(
            proj=projection(
                instruction="fix ticket 42",
                runtime_note="session resumed",
                blocks=[activation_note("demo"), "", "Body.", "", "[Skill directory: /x]"],
            )
        ),
    )

    add(
        "empty_instruction_no_boundary",
        facts(proj=projection(instruction="", runtime_note="no user text")),
    )

    add(
        "community_critical_blocked",
        facts(
            source="someone/random-skills",
            findings=[finding("prompt_injection_ignore", "critical", "injection")],
        ),
    )

    add(
        "community_caution_force_allows",
        facts(
            source="someone/random-skills",
            force=True,
            findings=[finding("context_exfil", "high", "exfiltration")],
        ),
    )

    add(
        "trusted_dangerous_force_still_blocked",
        facts(
            source="openai/skills",
            force=True,
            findings=[finding("env_exfil_curl", "critical", "exfiltration")],
        ),
    )

    add(
        "agent_created_dangerous_ask",
        facts(
            source="agent-created",
            findings=[finding("destructive_root_rm", "critical", "destructive")],
        ),
    )

    add(
        "agent_created_dangerous_force",
        facts(
            source="agent-created",
            force=True,
            findings=[finding("destructive_root_rm", "critical", "destructive")],
        ),
    )

    add(
        "community_doc_note_demoted",
        facts(
            source="someone/random-skills",
            findings=[finding("sudo_usage", "high", "privilege_escalation")],
        ),
    )

    add("alias_prefix_trusted", facts(source="skills-sh/openai/skills/pdf"))

    add("sibling_prefix_not_trusted", facts(source="openai/skills-extra/skill"))

    add(
        "symlink_escape_blocks",
        facts(path=path_facts(symlinks={"SKILL.md": "../../etc/passwd"})),
    )

    add(
        "symlink_inside_allows",
        facts(
            path=path_facts(
                relative_path="scripts/run.sh",
                symlinks={"scripts/run.sh": "../shared/run.sh"},
            )
        ),
    )

    add(
        "absolute_symlink_escape",
        facts(path=path_facts(symlinks={"SKILL.md": "/etc/passwd"})),
    )

    add("broken_symlink_blocks", facts(path=path_facts(broken=["SKILL.md"])))

    add("traversal_escape", facts(path=path_facts(relative_path="../SKILL.md")))

    add("absolute_candidate_escape", facts(path=path_facts(relative_path="/etc/passwd")))

    add("malformed_frontmatter_no_fence", facts(frontmatter=fm(has_fence=False)))

    add("description_too_long", facts(frontmatter=fm(description="A" * 61 + ".")))

    add("marketing_description", facts(frontmatter=fm(description="A powerful tool.")))

    add(
        "platform_mismatch_no_activation",
        facts(
            frontmatter=fm(platforms=["macos"]),
            act=activation(platform="win32"),
        ),
    )

    add(
        "env_and_app_gates_pass",
        facts(
            frontmatter=fm(environments=["docker"], requires_apps=["terminal"]),
            act=activation(env_keys=["docker"], available_app="terminal"),
        ),
    )

    add(
        "scope_signature_change_rescans",
        facts(
            sig=signature(
                ambient="ambient-1",
                scopes=[scope("home-a", "repo-a", "sig-2")],
                published={scope_key("home-a", "repo-a"): "sig-1"},
            )
        ),
    )

    add(
        "scope_signature_none_keeps_map",
        facts(
            sig=signature(
                scopes=[scope("home-a", "repo-a", None)],
                published={scope_key("home-a", "repo-a"): "sig-1"},
            )
        ),
    )

    add(
        "explicit_reload_no_prefix_invalidation",
        facts(
            sig=signature(
                scopes=[scope("home-a", None, "sig-1")],
                published={scope_key("home-a", ""): "sig-1"},
                explicit=True,
            )
        ),
    )

    add(
        "scope_cap_32",
        facts(
            sig=signature(
                scopes=[scope(f"home-{i:02d}", f"repo-{i:02d}", f"sig-{i}") for i in range(40)]
            )
        ),
    )

    assert len({case["name"] for case in recorded}) == len(recorded)
    for case in recorded:
        assert tuple(case["input"]) == FACT_KEYS
        for item in case["input"]["findings"]:
            assert tuple(item) == FINDING_KEYS
        for key in ("path", "activation", "signature", "projection", "frontmatter"):
            shape = {
                "path": PATH_KEYS,
                "activation": ACT_KEYS,
                "signature": SIG_KEYS,
                "projection": PROJECTION_KEYS,
                "frontmatter": FM_KEYS,
            }[key]
            assert tuple(case["input"][key]) == shape
        for item in case["input"]["signature"]["scopes"]:
            assert tuple(item) == SCOPE_KEYS
    return recorded


def build() -> dict:
    return {
        "schema": "hermes-gateway-skill-guard-v1",
        "partial": (
            "Pure decisions only: the threat scan, file walk, preprocessing and live "
            "gates are injected facts; no filesystem, env, clock, network or secrets."
        ),
        "source": (
            "tools/skills_guard.py::resolve_trust/determine_verdict/INSTALL_POLICY/"
            "should_allow_install/_check_structure + agent/skill_commands.py::"
            "append_user_instruction/published_scopes_signature/reload_skills + "
            "session_rules/turns.py markers + skills/AGENTS.md hardlines"
        ),
        "scanner_version": SCANNER_VERSION,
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
