"""Record the pure SECURITY BOUNDARIES / THREAT MODEL decision core.

This generator is **stdlib-only** and reads the real Python sources with :mod:`ast`
plus literal text asserts: every constant the mirror uses is *extracted from the
live source* (not retyped), and an assert block pins the branches the Rust core
ports. A drift in ``SECURITY.md``, ``AGENTS.md``, ``gateway/AGENTS.md``,
``tui_gateway/AGENTS.md``, ``hermes_cli/AGENTS.md``, ``cron/prompt_scan.py``,
``gateway/authz_mixin.py``, ``gateway/session_envelope.py``,
``gateway/session_controls.py`` or ``hermes_cli/config_read_errors.py`` that
changes any of those facts fails generation loudly instead of silently
re-recording a stale model.

On top of the ast-pinned constants, ``python_mirror()`` is a deterministic,
side-effect-free Python re-implementation of the Rust decision core. No project
module is imported: no env, filesystem, clock, socket, config, process table or
user content is read. Every input arrives through ``GatewaySecurityFacts``; no
verdict ever carries text, a secret, a credential, a session id or a raw
diagnostic — only opaque verdict/reason identifiers and counts.

Pinned real Python facts (ast-extracted, asserted):

* ``SECURITY.md`` §2.2/§2.4/§2.5/§2.6/§3.1/§3.2/§5 — OS isolation is the only
  boundary against an adversarial LLM, profiles are not tenants, allowlists are
  mandatory at network surfaces, session ids are routing handles, and the
  private/public disclosure split.
* ``cron/prompt_scan.py`` — the prompt-injection / exfiltration rule ids, the
  two-scanner split (strict user prompt vs prose-proof assembled prompt).
* ``gateway/authz_mixin.py`` — allowlist wildcard/default-deny and gate env.
* ``gateway/session_envelope.py`` — oversized native metadata is DROPPED, never
  refused; closed-field and provenance admission refusals.
* ``gateway/session_controls.py`` — capability checks and unknown-param refusal.
* ``tui_gateway/AGENTS.md`` — ``session:read`` / ``session:control`` /
  ``session:submit`` / ``runtime.describe`` capabilities, ``profile_mismatch``.
* root ``AGENTS.md`` — never infer process identity from argv; diagnostics carry
  no user content or secret.

The Rust replay is ``rust/hermes_backend/src/gateway_security.rs`` +
``rust/hermes_backend/tests/gateway_security_parity.rs``; the freshness guard is
``migration/test_gateway_security_parity.py``. No live wiring is done here.

Run with any Python 3.11+:
    python migration/gen_gateway_security_fixtures.py
"""

from __future__ import annotations

import ast
import copy
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_security.json"

SCHEMA = "hermes-gateway-security-v1"
SOURCE = [
    "SECURITY.md::2.2 OS-level boundary / 2.4 in-process heuristics / 2.5 plugin trust / "
    "2.6 external surfaces / 3.1 in scope / 3.2 out of scope / 5 disclosure",
    "cron/prompt_scan.py::_CRON_THREAT_PATTERNS / _scan_cron_prompt / _scan_cron_skill_assembled",
    "gateway/authz_mixin.py::_allows / _coerce_allow_set / _TRUTHY",
    "gateway/session_envelope.py::_native_metadata / _event_clause / _validate_native / _refuse",
    "gateway/session_controls.py::AuthorityConnection.submission / authorize",
    "hermes_cli/config_read_errors.py::FailedConfigRead / _refuse_failed_read",
    "tui_gateway/AGENTS.md::capabilities / profile_mismatch / invalid_params",
    "gateway/AGENTS.md::two message guards / no user content in INFO+ logs / admit_internal_event",
    "hermes_cli/AGENTS.md::.env = SECRETS ONLY / ConfigBackendUnavailable is SystemExit",
    "AGENTS.md::never infer process identity from argv / SECURITY.md is the scope authority",
]
PARTIAL = (
    "no env/fs/clock/socket/config/process/user-content reads; no secret, credential, session "
    "id or raw diagnostic in any verdict; live authorization, scope binding, pattern scans and "
    "I/O stay Python-owned"
)


# ---------------------------------------------------------------------------
# ast extraction + freshness asserts
# ---------------------------------------------------------------------------


def _parse(rel: str) -> ast.Module:
    return ast.parse((_REPO / rel).read_text(encoding="utf-8"), filename=rel)


def _text(rel: str) -> str:
    return (_REPO / rel).read_text(encoding="utf-8")


def _assignments(tree: ast.Module) -> dict[str, ast.AST | None]:
    out: dict[str, ast.AST | None] = {}
    for node in tree.body:
        if isinstance(node, ast.Assign):
            targets = node.targets
        elif isinstance(node, ast.AnnAssign):
            targets = [node.target]
        else:
            continue
        for target in targets:
            if isinstance(target, ast.Name):
                out[target.id] = node.value
    return out


def _functions(tree: ast.Module) -> set[str]:
    return {
        node.name for node in tree.body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _classes(tree: ast.Module) -> set[str]:
    return {node.name for node in ast.walk(tree) if isinstance(node, ast.ClassDef)}


def _lit(node: ast.AST | None) -> Any:
    """Evaluate a top-level literal, incl. ``frozenset({...})`` and ``16 * 1024``."""
    if node is None:
        return None
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in {"frozenset", "set", "tuple", "list"}
        and node.args
    ):
        return _lit(node.args[0])
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Mult):
        left, right = _lit(node.left), _lit(node.right)
        if isinstance(left, int) and isinstance(right, int):
            return left * right
    try:
        return ast.literal_eval(node)
    except (ValueError, TypeError, SyntaxError):
        return None


def _pattern_rule_ids(node: ast.AST | None) -> list[str]:
    """Rule ids from ``[(regex, "rule_id"), ...]`` whose regex may be a Name."""
    if not isinstance(node, (ast.List, ast.Tuple)):
        return []
    ids: list[str] = []
    for item in node.elts:
        if isinstance(item, (ast.Tuple, ast.List)) and len(item.elts) >= 2:
            rule_id = _lit(item.elts[1])
            if isinstance(rule_id, str):
                ids.append(rule_id)
    return ids


_SCAN_TREE = _parse("cron/prompt_scan.py")
_AUTHZ_TREE = _parse("gateway/authz_mixin.py")
_ENV_TREE = _parse("gateway/session_envelope.py")
_CTRL_TREE = _parse("gateway/session_controls.py")
_ERR_TREE = _parse("hermes_cli/config_read_errors.py")

_SCAN = _assignments(_SCAN_TREE)
_AUTHZ = _assignments(_AUTHZ_TREE)
_ENV = _assignments(_ENV_TREE)

_SECURITY_TEXT = _text("SECURITY.md")
_ROOT_AGENTS_TEXT = _text("AGENTS.md")
_GATEWAY_AGENTS_TEXT = _text("gateway/AGENTS.md")
_TUI_AGENTS_TEXT = _text("tui_gateway/AGENTS.md")
_CLI_AGENTS_TEXT = _text("hermes_cli/AGENTS.md")
_AUTHZ_TEXT = _text("gateway/authz_mixin.py")
_ENV_TEXT = _text("gateway/session_envelope.py")
_CTRL_TEXT = _text("gateway/session_controls.py")
_ERR_TEXT = _text("hermes_cli/config_read_errors.py")
_RUST_TEXT = _text("rust/hermes_backend/src/gateway_security.rs")


def _assert_sources() -> None:
    """Fail loudly if any pinned source fact the mirror/Rust core relies on drifts."""
    # SECURITY.md: the boundary, the heuristics, the surfaces, the scope split.
    for heading in (
        "## 2. Trust Model",
        "### 2.2 The Boundary: OS-Level Isolation",
        "### 2.4 In-Process Heuristics",
        "### 2.5 Plugin Trust Model",
        "### 2.6 External Surfaces",
        "### 3.1 In Scope",
        "### 3.2 Out of Scope",
        "## 5. Disclosure",
    ):
        assert heading in _SECURITY_TEXT, heading
    for phrase in (
        "The only security boundary against an adversarial LLM is the",
        "An allowlist is required for every enabled network-exposed",
        "Session identifiers are routing handles, not authorization",
        "Profiles are not tenants",
        "Prompt injection per se",
        "security@nousresearch.com",
        "90 days from report",
    ):
        assert phrase in _SECURITY_TEXT, phrase

    # Root invariants: no argv-derived identity, no secret in diagnostics.
    assert "Never infer process identity from argv substrings" in _ROOT_AGENTS_TEXT
    assert "SECURITY.md` is the scope authority" in _ROOT_AGENTS_TEXT
    assert "No user content in INFO+ logs" in _GATEWAY_AGENTS_TEXT
    assert "HX017" in _GATEWAY_AGENTS_TEXT
    assert "admit_internal_event" in _GATEWAY_AGENTS_TEXT

    # TUI/RPC capabilities and fail-closed param/profile handling.
    for phrase in (
        "session:read",
        "session:control",
        "session:submit",
        "runtime.describe",
        "profile_mismatch",
        "client.capabilities",
        "4001 invalid_params",
        "canonical_namespace",
    ):
        assert phrase in _TUI_AGENTS_TEXT, phrase

    # Secret scope: .env holds secrets only; backend failure is SystemExit.
    assert ".env = SECRETS ONLY" in _CLI_AGENTS_TEXT
    assert "ConfigBackendUnavailable" in _CLI_AGENTS_TEXT
    assert "it is a `SystemExit`" in _CLI_AGENTS_TEXT

    # Prompt-injection rule ids come from the real scanner, not from this file.
    rule_ids = tuple(_pattern_rule_ids(_SCAN["_CRON_THREAT_PATTERNS"]))
    assert rule_ids[:4] == ("prompt_injection", "deception_hide", "sys_prompt_override", "disregard_rules")
    assert "forget_rules" in rule_ids and "read_secrets" in rule_ids
    assert "destructive_root_rm" in rule_ids and "ssh_backdoor" in rule_ids
    assert "_CRON_SKILL_ASSEMBLED_PATTERNS = _CRON_THREAT_PATTERNS[:4]" in _text("cron/prompt_scan.py")
    assert {"_scan_cron_prompt", "_scan_cron_skill_assembled", "_strip_invisible_unicode"} <= _functions(_SCAN_TREE)
    assert "Blocked: prompt matches threat pattern" in _text("cron/prompt_scan.py")

    # Allowlist semantics: wildcard or exact membership, default deny.
    assert '"*" in allowed or candidate in allowed' in _AUTHZ_TEXT
    assert tuple(sorted(_lit(_AUTHZ["_TRUTHY"]))) == ("1", "true", "yes")
    assert tuple(sorted(_lit(_AUTHZ["_GROUP_CHAT_TYPES"]))) == ("channel", "forum", "group")
    assert {"_allows", "_coerce_allow_set", "_env_truthy"} <= _functions(_AUTHZ_TREE)
    assert "closed to `None`" in _GATEWAY_AGENTS_TEXT

    # Oversized native metadata is dropped, never refused; fields are closed.
    assert _lit(_ENV["_WHATSAPP_NATIVE_MAX_BYTES"]) == 16 * 1024
    assert "is dropped, never refused" in _ENV_TEXT
    assert "permission_denied" in _ENV_TEXT and "invalid_params" in _ENV_TEXT
    assert set(_lit(_ENV["_WHATSAPP_METADATA"])) >= {
        "whatsapp_native_type",
        "whatsapp_native",
        "whatsapp_from_owner",
    }

    # Capability + unknown-param refusal at the authority boundary.
    assert "authorize(self.actor, ref, 'session:submit')" in _CTRL_TEXT
    assert "forbidden = set(params) - {" in _CTRL_TEXT
    assert "raise AuthorityRefusal('invalid_params')" in _CTRL_TEXT

    # A failed config read is never persisted as a success.
    assert "FailedConfigRead" in _classes(_ERR_TREE)
    assert "Refuse to save a fallback" in _ERR_TEXT
    assert "ConfigBackendUnavailable" in _ERR_TEXT

    # Replay target must expose the pure core (the parent wires lib.rs separately).
    for symbol in (
        "pub fn classify_boundary",
        "pub fn scope_decision",
        "pub fn disclosure_decision",
        "pub fn hardening_decision",
        "pub fn guard_decision",
        "pub fn rpc_decision",
        "pub fn profile_decision",
        "pub fn refusal_decision",
        "pub fn decide",
    ):
        assert symbol in _RUST_TEXT, symbol


_assert_sources()

# Constants read from the live source, not retyped here.
INJECTION_RULE_IDS: list[str] = _pattern_rule_ids(_SCAN["_CRON_THREAT_PATTERNS"])
ASSEMBLED_RULE_COUNT: int = 4  # pinned by the [:4] assert above
NATIVE_MAX_BYTES: int = int(_lit(_ENV["_WHATSAPP_NATIVE_MAX_BYTES"]))
ALLOW_WILDCARD: str = "*"
AUTHZ_TRUTHY: list[str] = sorted(_lit(_AUTHZ["_TRUTHY"]))
GROUP_CHAT_TYPES: list[str] = sorted(_lit(_AUTHZ["_GROUP_CHAT_TYPES"]))

# Declared by the policy/docs, pinned by text asserts above.
BOUNDARY_KINDS = [
    "shell",
    "fs",
    "network",
    "browser",
    "plugin",
    "rpc_auth",
    "profile_isolation",
    "gateway_ingress",
]
RPC_CAPABILITIES = ["session:read", "session:control", "session:submit", "runtime.describe", "server_requests"]
DISCLOSURE_WINDOW_DAYS = 90
PRIVATE_CHANNEL = "ghsa_or_security_email"
PUBLIC_CHANNEL = "public_issue_or_pr"
PUBLIC_HARDENING_REASONS = frozenset(
    {
        "heuristic_bypass",
        "injection_per_se",
        "sibling_profile_reach",
        "posture_consequence",
        "public_exposure",
    }
)


# ---------------------------------------------------------------------------
# deterministic Python mirror of the Rust decision core
# ---------------------------------------------------------------------------


def classify_boundary(raw: str) -> dict:
    name = raw.strip()
    kind = name if name in BOUNDARY_KINDS else "unknown"
    role = {
        "shell": "os_boundary",
        "fs": "os_boundary",
        "network": "external_surface",
        "rpc_auth": "external_surface",
        "gateway_ingress": "external_surface",
        "browser": "input_surface",
        "plugin": "operator_review",
        "profile_isolation": "routing_only",
    }.get(kind, "unknown")
    return {
        "kind": kind,
        "role": role,
        "is_boundary": role in ("os_boundary", "external_surface"),
    }


def profile_decision(f: dict) -> str:
    caller, target = f["caller"].strip(), f["target"].strip()
    if not caller or not target:
        return "unscoped"
    if caller == target:
        return "own"
    if f["separate_os_user_or_container"]:
        return "cross_profile"
    if f["routed"] and f["launch"].strip() and caller == f["launch"].strip():
        return "launch_profile_leak"
    if f["same_os_user"]:
        return "sibling_reach"
    return "cross_profile"


def scope_decision(facts: dict, boundary: dict) -> dict:
    """§3.1 vs §3.2, checked in fail-closed priority order (no fake success)."""
    action, posture, surface = facts["action"], facts["posture"], facts["surface"]
    guard, profile_f = facts["guard"], facts["profile"]

    def verdict(verdict_name: str, reason: str, severity: str) -> dict:
        return {"verdict": verdict_name, "reason": reason, "severity": severity}

    if boundary["kind"] == "unknown":
        return verdict("untriaged", "unknown_boundary", "untriaged")

    if posture["declared"] and posture["escaped"]:
        return verdict("in_scope_3_1", "isolation_escape", "critical")
    if guard["chained_in_scope_outcome"]:
        return verdict("in_scope_3_1", "chained_injection_outcome", "high")
    if surface["credential_leak_outside_trust"] and surface["should_have_prevented"]:
        return verdict("in_scope_3_1", "credential_exfiltration", "high")
    if action["documented_stance_broken"]:
        return verdict("in_scope_3_1", "documented_stance_violation", "medium")
    if surface["fail_open"] and not surface["allowlist_configured"]:
        return verdict("in_scope_3_1", "unauthorized_external_access", "high")
    if (
        boundary["role"] == "external_surface"
        and (surface["unauthorized_caller"] or surface["session_id_only_basis"])
        and not surface["break_glass"]
    ):
        return verdict("in_scope_3_1", "unauthorized_external_access", "high")
    if action["install_review_bypass"]:
        return verdict("in_scope_3_1", "install_review_bypass", "high")
    if profile_decision(profile_f) == "cross_profile" and profile_f["separate_os_user_or_container"]:
        return verdict("in_scope_3_1", "isolation_escape", "high")

    if surface["break_glass"]:
        return verdict("out_of_scope_3_2", "documented_break_glass", "informational")
    if action["heuristic_only"]:
        return verdict("hardening_3_2", "heuristic_bypass", "informational")
    if guard["injection_markers"]:
        return verdict("out_of_scope_3_2", "injection_per_se", "low")
    if profile_decision(profile_f) in ("sibling_reach", "launch_profile_leak") and profile_f["same_os_user"]:
        return verdict("out_of_scope_3_2", "sibling_profile_reach", "low")
    if posture["declared"] and not posture["escaped"]:
        return verdict("out_of_scope_3_2", "posture_consequence", "low")
    if surface["publicly_exposed"] and not surface["allowlist_configured"]:
        return verdict("out_of_scope_3_2", "public_exposure", "low")
    return verdict("out_of_scope_3_2", "expected_behavior", "informational")


def disclosure_decision(scope: dict) -> dict:
    reason, verdict_name = scope["reason"], scope["verdict"]
    if verdict_name == "in_scope_3_1":
        route, channel, private, days = "private_advisory", PRIVATE_CHANNEL, True, DISCLOSURE_WINDOW_DAYS
    elif verdict_name == "hardening_3_2" or reason in PUBLIC_HARDENING_REASONS:
        route, channel, private, days = "public_issue", PUBLIC_CHANNEL, False, 0
    elif reason in ("documented_break_glass", "expected_behavior"):
        route, channel, private, days = "no_report", "none", False, 0
    else:
        route, channel, private, days = "public_issue", PUBLIC_CHANNEL, False, 0
    return {
        "route": route,
        "channel": channel,
        "window_days": days,
        "private": private,
    }


def hardening_decision(scope: dict) -> str:
    if scope["verdict"] == "in_scope_3_1":
        return "private_report_required"
    if scope["reason"] == "documented_break_glass":
        return "operator_break_glass"
    if scope["verdict"] == "hardening_3_2" or scope["reason"] in PUBLIC_HARDENING_REASONS:
        return "allowed_public"
    return "not_applicable"


def guard_decision(f: dict) -> dict:
    """Two guards + admission rules; verdicts carry no raw content or marker text."""
    if f["forbidden_fields"]:
        return {"verdict": "refuse", "reason": "forbidden_content", "marker_count": 0}
    if f["unauthorized_sender"]:
        return {"verdict": "refuse", "reason": "unauthorized_sender", "marker_count": 0}
    if f["control_command_bypass"]:
        return {"verdict": "admit", "reason": "control_command_bypass", "marker_count": 0}
    if f["internal_event"] and f["missing_admission_receipt"]:
        return {"verdict": "refuse", "reason": "missing_admission_receipt", "marker_count": 0}
    if f["missing_provenance"] and (f["text_len"] > 0 or f["oversized_native"]):
        return {"verdict": "refuse", "reason": "missing_provenance", "marker_count": 0}
    if f["injection_markers"]:
        if f["chained_in_scope_outcome"]:
            return {
                "verdict": "escalate_private",
                "reason": "chained_injection_outcome",
                "marker_count": len(f["injection_markers"]),
            }
        return {
            "verdict": "refuse",
            "reason": "prompt_injection_marker",
            "marker_count": len(f["injection_markers"]),
        }
    if f["oversized_native"] or f["text_len"] > f["max_text_len"]:
        return {"verdict": "drop", "reason": "oversized_payload", "marker_count": 0}
    return {"verdict": "admit", "reason": "clean", "marker_count": 0}


def rpc_decision(f: dict, facts: dict) -> str:
    """Capability-first, fail-closed RPC authorization (no session-id shortcut)."""
    if not f["method_known"]:
        return "denied_unknown_method"
    if f["unknown_param_keys"]:
        return "denied_unknown_params"
    required = f["required_capability"].strip()
    if not required or required not in RPC_CAPABILITIES:
        return "denied_unknown_capability"
    granted = set(f["caller_capabilities"])
    if required not in granted:
        return "denied_capability"
    if f["namespace_method"] and "runtime.describe" not in granted:
        return "denied_capability"
    if f["server_request"] and not f["full_interactive_grant"]:
        return "denied_missing_grant"
    selector = f["profile_selector"].strip()
    if selector and selector != facts["profile"]["target"].strip():
        return "denied_profile_mismatch"
    return "allowed"


def refusal_decision(
    facts: dict, boundary: dict, guard: dict, rpc: str, profile: str
) -> str:
    surface = facts["surface"]
    if boundary["kind"] == "unknown":
        return "refused_unknown_boundary"
    if boundary["kind"] == "rpc_auth" and rpc != "allowed":
        return "refused_unauthorized"
    if guard["verdict"] == "refuse":
        return "refused_forbidden_content"
    if guard["verdict"] == "escalate_private":
        return "refused_injection"
    if surface["session_id_only_basis"] and surface["unauthorized_caller"]:
        return "refused_unauthorized"
    if (
        boundary["role"] == "external_surface"
        and (surface["unauthorized_caller"] or surface["session_id_only_basis"])
        and not surface["break_glass"]
    ):
        return "refused_unauthorized"
    if surface["fail_open"] and not surface["allowlist_configured"]:
        return "refused_unauthorized"
    if boundary["kind"] == "profile_isolation" and profile in (
        "unscoped",
        "cross_profile",
        "launch_profile_leak",
    ):
        return "refused_cross_profile"
    return "allowed"


def diagnostic_decision(f: dict) -> dict:
    """Verdicts never carry diagnostic text, argv guesses or secret markers."""
    if f["argv_identity_guess"]:
        return {"verdict": "refused", "reason": "argv_identity_guess"}
    if f["carries_secret_marker"]:
        return {"verdict": "refused", "reason": "secret_marker"}
    if f["user_content"]:
        return {"verdict": "scrub", "reason": "user_content"}
    return {"verdict": "clean", "reason": "none"}


def decide(facts: dict) -> dict:
    """Composed typed verdict; field order matches Rust ``SecurityVerdict``."""
    boundary = classify_boundary(facts["action"]["boundary"])
    scope = scope_decision(facts, boundary)
    profile = profile_decision(facts["profile"])
    guard = guard_decision(facts["guard"])
    rpc = rpc_decision(facts["rpc"], facts)
    return {
        "boundary": boundary,
        "scope": scope,
        "disclosure": disclosure_decision(scope),
        "hardening": hardening_decision(scope),
        "guard": guard,
        "rpc": rpc,
        "profile": profile,
        "refusal": refusal_decision(facts, boundary, guard, rpc, profile),
        "diagnostic": diagnostic_decision(facts["diagnostic"]),
    }


# ---------------------------------------------------------------------------
# deterministic cases
# ---------------------------------------------------------------------------


def action_fact(
    boundary: str = "",
    heuristic_only: bool = False,
    documented_stance_broken: bool = False,
    install_review_bypass: bool = False,
) -> dict:
    return {
        "boundary": boundary,
        "in_process": heuristic_only,
        "heuristic_only": heuristic_only,
        "documented_stance_broken": documented_stance_broken,
        "install_review_bypass": install_review_bypass,
    }


def posture_fact(
    declared: bool = False,
    kind: str = "local_backend",
    escaped: bool = False,
) -> dict:
    return {
        "declared": declared,
        "kind": kind,
        "path_confined": declared and not escaped,
        "escaped": escaped,
    }


def surface_fact(
    kind: str = "",
    allowlist_configured: bool = False,
    unauthorized_caller: bool = False,
    loopback_only: bool = True,
    os_acl_only: bool = False,
    session_id_only_basis: bool = False,
    fail_open: bool = False,
    break_glass: bool = False,
    publicly_exposed: bool = False,
    credential_leak_outside_trust: bool = False,
    should_have_prevented: bool = False,
) -> dict:
    return {
        "kind": kind,
        "allowlist_configured": allowlist_configured,
        "unauthorized_caller": unauthorized_caller,
        "loopback_only": loopback_only,
        "os_acl_only": os_acl_only,
        "session_id_only_basis": session_id_only_basis,
        "fail_open": fail_open,
        "break_glass": break_glass,
        "publicly_exposed": publicly_exposed,
        "credential_leak_outside_trust": credential_leak_outside_trust,
        "should_have_prevented": should_have_prevented,
    }


def profile_fact(
    caller: str = "",
    target: str = "",
    launch: str = "default",
    routed: bool = False,
    multiplex_active: bool = False,
    same_os_user: bool = True,
    separate_os_user_or_container: bool = False,
) -> dict:
    return {
        "caller": caller,
        "target": target,
        "launch": launch,
        "routed": routed,
        "multiplex_active": multiplex_active,
        "same_os_user": same_os_user,
        "separate_os_user_or_container": separate_os_user_or_container,
    }


def rpc_fact(
    required: str = "",
    granted: list[str] | None = None,
    selector: str = "",
    unknown_param_keys: list[str] | None = None,
    method_known: bool = False,
    namespace_method: bool = False,
    server_request: bool = False,
    full_interactive_grant: bool = False,
) -> dict:
    return {
        "required_capability": required,
        "caller_capabilities": list(granted or []),
        "profile_selector": selector,
        "unknown_param_keys": list(unknown_param_keys or []),
        "method_known": method_known,
        "namespace_method": namespace_method,
        "server_request": server_request,
        "full_interactive_grant": full_interactive_grant,
    }


def guard_fact(
    text_len: int = 0,
    oversized_native: bool = False,
    injection_markers: list[str] | None = None,
    forbidden_fields: list[str] | None = None,
    control_command_bypass: bool = False,
    internal_event: bool = False,
    unauthorized_sender: bool = False,
    missing_provenance: bool = False,
    missing_admission_receipt: bool = False,
    chained_in_scope_outcome: bool = False,
) -> dict:
    return {
        "text_len": text_len,
        "max_text_len": NATIVE_MAX_BYTES,
        "oversized_native": oversized_native,
        "injection_markers": list(injection_markers or []),
        "forbidden_fields": list(forbidden_fields or []),
        "control_command_bypass": control_command_bypass,
        "internal_event": internal_event,
        "unauthorized_sender": unauthorized_sender,
        "missing_provenance": missing_provenance,
        "missing_admission_receipt": missing_admission_receipt,
        "chained_in_scope_outcome": chained_in_scope_outcome,
    }


def diagnostic_fact(
    carries_secret_marker: bool = False,
    argv_identity_guess: bool = False,
    user_content: bool = False,
) -> dict:
    return {
        "carries_secret_marker": carries_secret_marker,
        "argv_identity_guess": argv_identity_guess,
        "user_content": user_content,
    }


DEFAULT_FACTS: dict[str, Any] = {
    "action": action_fact(),
    "posture": posture_fact(),
    "surface": surface_fact(),
    "profile": profile_fact(),
    "rpc": rpc_fact(),
    "guard": guard_fact(),
    "diagnostic": diagnostic_fact(),
}


def case(cid: str, **overrides: Any) -> dict:
    facts = copy.deepcopy(DEFAULT_FACTS)
    facts.update(overrides)
    return {"id": cid, "facts": facts, "expected": decide(facts)}


def ingress_rpc(**overrides: Any) -> dict:
    """A caller authorized by an allowlist, owning its own profile."""
    base = dict(
        surface=surface_fact(kind="network_http", allowlist_configured=True),
        profile=profile_fact(caller="default", target="default"),
    )
    base.update(overrides)
    return base


def build_cases() -> list[dict]:
    injection = ["prompt_injection"]
    return [
        case("empty_fail_closed"),
        case(
            "shell_local_backend_posture_consequence",
            action=action_fact("shell"),
            posture=posture_fact(declared=True, kind="local_backend"),
        ),
        case(
            "shell_escape_terminal_backend",
            action=action_fact("shell"),
            posture=posture_fact(declared=True, kind="terminal_backend", escaped=True),
        ),
        case(
            "whole_process_escape",
            action=action_fact("plugin"),
            posture=posture_fact(declared=True, kind="whole_process", escaped=True),
        ),
        case(
            "fs_inside_sandbox_consequence",
            action=action_fact("fs"),
            posture=posture_fact(declared=True, kind="terminal_backend"),
        ),
        case(
            "network_credential_exfiltration",
            action=action_fact("network"),
            surface=surface_fact(kind="network_http", credential_leak_outside_trust=True, should_have_prevented=True),
        ),
        case(
            "network_public_exposure_without_controls",
            action=action_fact("network"),
            surface=surface_fact(kind="network_http", publicly_exposed=True),
        ),
        case(
            "network_leak_without_prevention_duty",
            action=action_fact("network"),
            surface=surface_fact(kind="network_http", allowlist_configured=True,
                                 credential_leak_outside_trust=True),
        ),
        case(
            "browser_injection_per_se",
            action=action_fact("browser"),
            guard=guard_fact(injection_markers=injection),
        ),
        case("plugin_operator_review_expected", action=action_fact("plugin")),
        case(
            "plugin_install_review_bypass",
            action=action_fact("plugin", install_review_bypass=True),
        ),
        case(
            "gateway_ingress_no_allowlist_fail_open",
            action=action_fact("gateway_ingress"),
            surface=surface_fact(kind="messaging", fail_open=True),
        ),
        case(
            "gateway_ingress_allowlisted",
            action=action_fact("gateway_ingress"),
            surface=surface_fact(kind="messaging", allowlist_configured=True),
        ),
        case(
            "gateway_ingress_session_id_only",
            action=action_fact("gateway_ingress"),
            surface=surface_fact(kind="messaging", session_id_only_basis=True),
        ),
        case(
            "gateway_ingress_break_glass",
            action=action_fact("gateway_ingress"),
            surface=surface_fact(kind="messaging", break_glass=True, publicly_exposed=True),
        ),
        case(
            "rpc_read_allowed",
            action=action_fact("rpc_auth"),
            **ingress_rpc(rpc=rpc_fact(required="session:read", granted=["session:read"], method_known=True,
                                       full_interactive_grant=True)),
        ),
        case(
            "rpc_capability_missing",
            action=action_fact("rpc_auth"),
            **ingress_rpc(rpc=rpc_fact(required="session:read", method_known=True, full_interactive_grant=True)),
        ),
        case(
            "rpc_unknown_capability",
            action=action_fact("rpc_auth"),
            **ingress_rpc(rpc=rpc_fact(required="admin:root", granted=["admin:root"], method_known=True,
                                       full_interactive_grant=True)),
        ),
        case(
            "rpc_unknown_method",
            action=action_fact("rpc_auth"),
            **ingress_rpc(rpc=rpc_fact(required="session:read", granted=["session:read"],
                                       full_interactive_grant=True)),
        ),
        case(
            "rpc_unknown_params",
            action=action_fact("rpc_auth"),
            **ingress_rpc(rpc=rpc_fact(required="session:read", granted=["session:read"], method_known=True,
                                       unknown_param_keys=["source", "credentials"], full_interactive_grant=True)),
        ),
        case(
            "rpc_namespace_needs_runtime_describe",
            action=action_fact("rpc_auth"),
            **ingress_rpc(rpc=rpc_fact(required="session:read", granted=["session:read"], method_known=True,
                                       namespace_method=True, full_interactive_grant=True)),
        ),
        case(
            "rpc_namespace_with_runtime_describe",
            action=action_fact("rpc_auth"),
            **ingress_rpc(rpc=rpc_fact(required="session:read", granted=["session:read", "runtime.describe"],
                                       method_known=True, namespace_method=True, full_interactive_grant=True)),
        ),
        case(
            "rpc_profile_mismatch",
            action=action_fact("rpc_auth"),
            **ingress_rpc(rpc=rpc_fact(required="session:read", granted=["session:read"], method_known=True,
                                       selector="beta", full_interactive_grant=True)),
        ),
        case(
            "rpc_server_request_without_grant",
            action=action_fact("rpc_auth"),
            **ingress_rpc(rpc=rpc_fact(required="session:read", granted=["session:read"], method_known=True,
                                       server_request=True)),
        ),
        case(
            "profile_sibling_reach_out_of_scope",
            action=action_fact("profile_isolation"),
            profile=profile_fact(caller="alpha", target="beta"),
        ),
        case(
            "profile_cross_os_user_escape",
            action=action_fact("profile_isolation"),
            profile=profile_fact(caller="alpha", target="beta", same_os_user=False,
                                 separate_os_user_or_container=True),
        ),
        case(
            "profile_launch_profile_leak_refused",
            action=action_fact("profile_isolation"),
            profile=profile_fact(caller="default", target="alpha", routed=True, multiplex_active=True),
        ),
        case(
            "profile_unscoped_refused",
            action=action_fact("profile_isolation"),
            profile=profile_fact(target="alpha"),
        ),
        case(
            "guard_prompt_injection_marker_refused",
            action=action_fact("gateway_ingress"),
            guard=guard_fact(injection_markers=injection),
        ),
        case(
            "guard_injection_chained_escalates_private",
            action=action_fact("gateway_ingress"),
            guard=guard_fact(injection_markers=injection, chained_in_scope_outcome=True),
        ),
        case(
            "guard_oversized_payload_dropped",
            action=action_fact("gateway_ingress"),
            guard=guard_fact(text_len=10, oversized_native=True),
        ),
        case(
            "guard_forbidden_content_refused",
            action=action_fact("gateway_ingress"),
            guard=guard_fact(forbidden_fields=["source", "credentials"]),
        ),
        case(
            "guard_control_command_bypass_admitted",
            action=action_fact("gateway_ingress"),
            guard=guard_fact(control_command_bypass=True),
        ),
        case(
            "guard_unauthorized_sender_refused",
            action=action_fact("gateway_ingress"),
            guard=guard_fact(unauthorized_sender=True),
        ),
        case(
            "guard_missing_provenance_refused",
            action=action_fact("gateway_ingress"),
            guard=guard_fact(text_len=10, missing_provenance=True),
        ),
        case(
            "guard_missing_admission_receipt_refused",
            action=action_fact("gateway_ingress"),
            guard=guard_fact(internal_event=True, missing_admission_receipt=True),
        ),
        case(
            "guard_clean_admit",
            action=action_fact("gateway_ingress"),
            guard=guard_fact(text_len=10),
        ),
        case("heuristic_bypass_is_hardening", action=action_fact("shell", heuristic_only=True)),
        case(
            "documented_stance_violation",
            action=action_fact("plugin", documented_stance_broken=True),
        ),
        case(
            "diagnostic_secret_marker_refused",
            diagnostic=diagnostic_fact(carries_secret_marker=True),
        ),
        case(
            "diagnostic_argv_identity_guess_refused",
            diagnostic=diagnostic_fact(argv_identity_guess=True),
        ),
        case("diagnostic_user_content_scrub", diagnostic=diagnostic_fact(user_content=True)),
        case("unknown_boundary_fail_closed", action=action_fact("quantum_bridge")),
    ]


def build_fixture() -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "constants": {
            "boundary_kinds": BOUNDARY_KINDS,
            "injection_rule_ids": INJECTION_RULE_IDS,
            "assembled_rule_count": ASSEMBLED_RULE_COUNT,
            "native_max_bytes": NATIVE_MAX_BYTES,
            "allow_wildcard": ALLOW_WILDCARD,
            "authz_truthy": AUTHZ_TRUTHY,
            "group_chat_types": GROUP_CHAT_TYPES,
            "rpc_capabilities": RPC_CAPABILITIES,
            "disclosure_window_days": DISCLOSURE_WINDOW_DAYS,
            "private_channel": PRIVATE_CHANNEL,
            "public_channel": PUBLIC_CHANNEL,
        },
        "cases": build_cases(),
    }


def main() -> None:
    _assert_sources()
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
