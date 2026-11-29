"""Record the pure UPDATER / DISTRIBUTION decision core (F9).

This generator is **stdlib-only** and reads the real Python sources with :mod:`ast`:
every constant the mirror uses is *extracted from the live source* (not retyped),
and an assert block pins the branch shapes the Rust core ports. A drift in
``hermes_cli/update_cmd*.py``, ``update_channel.py``, ``update_contract.py``,
``update_receipt.py``, ``update_completion.py``, ``update_finish.py``,
``update_fleet_scope.py``, ``update_inventory.py``, ``update_handoff.py``,
``update_serve_obligations.py``, ``tests/compat/old_updater_surface.json`` or
``hermes_cli/AGENTS.md`` fails generation loudly instead of silently recording a
stale model.

On top of the ast-pinned constants, ``python_mirror()`` is a deterministic,
side-effect-free re-implementation of the Rust decision core. No project module
is imported: no env, filesystem, clock, catalog, socket, config or secret value
is read. Every observation arrives through ``UpdaterFacts``.

Complement, not duplicate: ``rust/hermes_backend/src/gateway_lifecycle.rs`` owns
the one-shot ``update_gate_verdict`` (git-failed/zip-fallback/snapshot/rollback/
verify gate) and the per-platform service-manager command selection. This core
decides the ADJACENT orchestration questions: installer strategy, frozen-surface
compatibility, stage progression, restart obligations per kind, and the
post-commit exit/receipt settlement. The generator asserts the lifecycle slice
still exists so no decision is silently copied there.

The Rust replay is ``rust/hermes_backend/src/gateway_updater.rs`` +
``rust/hermes_backend/tests/gateway_updater_parity.rs``; the freshness guard is
``migration/test_gateway_updater_parity.py``.

Run with any Python 3.11+:
    python migration/gen_gateway_updater_fixtures.py
"""

from __future__ import annotations

import ast
import json
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_updater.json"

SCHEMA = "hermes-gateway-updater-v1"
SOURCE = [
    "hermes_cli/update_cmd.py::_record_snapshot_stage / _record_pre_update_backup_outcome / _should_zip_fallback_on_update_error / _cmd_update_impl",
    "hermes_cli/update_cmd.py::_begin_update_receipt_and_plan / _apply_pulled_update / _pause_gateways_for_update",
    "hermes_cli/update_cmd_zip.py::_zip_overlay_block_reason / _abort_zip_update_if_dirty_tree / _update_via_zip",
    "hermes_cli/update_channel.py::CHANNEL_* / _package_channel / default_channel / resolve_update_channel",
    "hermes_cli/update_contract.py::_STEWARD_UPDATE_METHODS / _steward_refusal / evaluate_update_admission",
    "hermes_cli/update_owning_install.py::owning_install_root / retarget_to_owning_install",
    "hermes_cli/update_receipt.py::TAIL_FOLLOWUPS / BUILD_FOLLOWUPS / UpdateReceipt / finalize_pending_update_receipt / finalize_interrupted_update_receipt",
    "hermes_cli/update_completion.py::_exit_status / _settle_after_commit / _finish restart stage",
    "hermes_cli/update_finish.py::finish_update (post-commit obligations stay owed)",
    "hermes_cli/update_fleet_scope.py::home_in_update_scope / describe_skipped_runtime",
    "hermes_cli/update_cmd_fleet.py::_SUPERVISOR_OWNED_SERVE_BACKENDS",
    "hermes_cli/update_serve_obligations.py::defer_manual_serve / defer_unit_serve / is_reminder_row",
    "hermes_cli/update_inventory.py::RuntimeRecord / UpdatePlan (plan is the worklist)",
    "hermes_cli/update_handoff.py + update_serve_obligations.py::FROZEN compat surface",
    "tests/compat/old_updater_surface.json::bare names (the frozen baseline)",
    "hermes_cli/AGENTS.md::Update pipeline (plan -> snapshot -> apply -> restart-per-kind -> verify -> report)",
    "rust/hermes_backend/src/gateway_lifecycle.rs::update_gate_verdict (read; NOT duplicated here)",
]
PARTIAL = (
    "no env/fs/clock/catalog/store/socket/network/config/secret reads; every observation is an "
    "injected fact; the one-shot update gate and service-manager command selection stay in "
    "gateway_lifecycle; the real git/zip/dependency subprocesses, process scans, receipts and "
    "hand-off interpreter stay host-side"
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


def _lit(node: ast.AST | None) -> Any:
    """Evaluate a top-level literal, including a ``frozenset({...})`` wrapper."""
    if node is None:
        return None
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in {"frozenset", "set"}
        and node.args
    ):
        return _lit(node.args[0])
    try:
        return ast.literal_eval(node)
    except (ValueError, TypeError, SyntaxError):
        return None


def _dict_with_names(node: ast.AST | None, symbols: dict[str, Any]) -> dict[str, Any]:
    """Evaluate a dict literal whose keys are module-level name references."""
    if not isinstance(node, ast.Dict):
        raise AssertionError("expected a dict literal")
    out: dict[str, Any] = {}
    for key, value in zip(node.keys, node.values):
        name = key.id if isinstance(key, ast.Name) else _lit(key)
        out[str(symbols.get(name, name))] = _lit(value)
    return out


def _recorded_stages(tree: ast.Module) -> set[str]:
    """Every literal stage name passed to a ``record_stage(...)`` call in a module."""
    names: set[str] = set()
    for node in ast.walk(tree):
        if not isinstance(node, ast.Call):
            continue
        func = node.func
        is_stage_call = (isinstance(func, ast.Attribute) and func.attr == "record_stage") or (
            isinstance(func, ast.Name) and func.id == "record_stage"
        )
        if is_stage_call and node.args and isinstance(node.args[0], ast.Constant):
            if isinstance(node.args[0].value, str):
                names.add(node.args[0].value)
    return names


def _kw_default(tree: ast.Module, fname: str, kwname: str) -> Any:
    """Read one keyword-only default from a module-level function."""
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == fname:
            for arg, default in zip(node.args.kwonlyargs, node.args.kw_defaults):
                if arg.arg == kwname:
                    return _lit(default)
    raise AssertionError(f"no keyword default {fname}.{kwname}")


_STEWARD_TREE = _parse("hermes_cli/steward.py")
STEWARD_SYMBOLS = {
    key: _lit(value)
    for key, value in _assignments(_STEWARD_TREE).items()
    if key.startswith("STEWARD_")
}

_CMD_TREE = _parse("hermes_cli/update_cmd.py")
_ZIP_TREE = _parse("hermes_cli/update_cmd_zip.py")
_CH_TREE = _parse("hermes_cli/update_channel.py")
_CT_TREE = _parse("hermes_cli/update_contract.py")
_RCP_TREE = _parse("hermes_cli/update_receipt.py")
_CMP_TREE = _parse("hermes_cli/update_completion.py")
_FLEET_TREE = _parse("hermes_cli/update_cmd_fleet.py")
_HANDOFF_TREE = _parse("hermes_cli/update_handoff.py")
_OBLIG_TREE = _parse("hermes_cli/update_serve_obligations.py")
_INV_TREE = _parse("hermes_cli/update_inventory.py")
_CFG_TREE = _parse("hermes_cli/config.py")
_CMD = _assignments(_CMD_TREE)
_ZIP = _assignments(_ZIP_TREE)
_CH = _assignments(_CH_TREE)
_CT = _assignments(_CT_TREE)
_RCP = _assignments(_RCP_TREE)
_FLEET = _assignments(_FLEET_TREE)
_CFG = _assignments(_CFG_TREE)


def _assert_sources() -> None:
    """Fail loudly if any pinned source fact the mirror/Rust core relies on drifts."""
    # Update pipeline: the stage END marks and the zip-fallback preconditions.
    cmd_src = _text("hermes_cli/update_cmd.py")
    for hook in (
        "_record_snapshot_stage", "_record_pre_update_backup_outcome", "_should_zip_fallback_on_update_error",
        "_begin_update_receipt_and_plan", "_apply_pulled_update", "_pause_gateways_for_update",
        "_verify_head_after_pull", "_complete_source_update",
    ):
        assert hook in _functions(_CMD_TREE), hook
    assert _recorded_stages(_CMD_TREE) >= {"plan", "snapshot", "apply"}
    assert _recorded_stages(_CMP_TREE) >= {"deps", "restart"}
    assert _recorded_stages(_RCP_TREE) >= {"build"}
    assert "_called_process_error_is_git(exc)" in cmd_src
    assert "_commit.run_checkout_untouched(_m().PROJECT_ROOT)" in cmd_src
    assert "_is_python_dep_install" in cmd_src
    assert 'record_stage("snapshot", "success" if snapshot_id else "skipped" if skipped else "failed")' in cmd_src

    # ZIP fallback: dirty-tree refusal, git-only trigger, preserved graft set, branch pin.
    zip_src = _text("hermes_cli/update_cmd_zip.py")
    for hook in ("_zip_overlay_block_reason", "_abort_zip_update_if_dirty_tree", "_update_via_zip"):
        assert hook in _functions(_ZIP_TREE), hook
    assert "could not check the working tree" in zip_src
    assert "the working tree has uncommitted changes or untracked files" in zip_src
    assert 'if branch != "main"' in zip_src
    assert "_ZIP_PRESERVED_NESTED.get(item, ())" in zip_src
    assert _lit(_ZIP["_ZIP_PRESERVED_TOP_LEVEL"]) == {"venv", ".venv", "node_modules", ".git", ".env"}
    assert _lit(_ZIP["_ZIP_PRESERVED_NESTED"]) == {
        "apps": ("desktop/release", "desktop/dist", "desktop/dist-webapp", "desktop/build"),
        "hermes_cli": ("web_dist",),
        "scripts": ("whatsapp-bridge/node_modules",),
        "ui-tui": ("dist", "packages/hermes-ink/dist"),
    }

    # Channels: source stable/main default, package identity from the baked stamp, canary shape.
    assert _lit(_CH["CHANNEL_MAIN"]) == "main"
    assert _lit(_CH["CHANNEL_STABLE"]) == "stable"
    assert _lit(_CH["CHANNEL_CANARY"]) == "canary"
    ch_src = _text("hermes_cli/update_channel.py")
    assert 'stamp.get("payload") in ("bundled", "light", "runtime")' in ch_src
    assert 'stamp.get("updateMechanism") in (' in ch_src
    assert '"electron-updater", "app-installer", "microsoft-store"' in ch_src
    assert "return CHANNEL_STABLE if _tracks_official_origin(root) else CHANNEL_MAIN" in ch_src
    assert "return CHANNEL_CANARY if is_canary_tag(stamp.get(\"tag\")) else CHANNEL_STABLE" in ch_src
    assert "if configured is not None:" in ch_src and "validate_name(configured)" in ch_src
    assert r"\CANARY" not in ch_src  # the regex is a source pin, never re-implemented with a literal escape
    assert r"\+canary\.20\d{6}T\d{6}Z$" in ch_src

    # Sealed trees: steward owns updates; a commit build never gets one.
    assert _dict_with_names(_CT["_STEWARD_UPDATE_METHODS"], STEWARD_SYMBOLS) == {
        "docker": "docker", "nix": "nix", "apt-termux": "apt"
    }
    assert STEWARD_SYMBOLS["STEWARD_DESKTOP"] == "desktop-app"
    ct_src = _text("hermes_cli/update_contract.py")
    assert 'UpdateRefusal("commit-build", COMMIT_BUILD_UPDATE_MESSAGE, "")' in ct_src
    assert '"Manage updates from within the desktop app"' in ct_src
    assert 'else f"update via {steward}"' in ct_src
    for symbol in ("STEWARD_DOCKER", "STEWARD_NIX", "STEWARD_APT_TERMUX", "STEWARD_DESKTOP"):
        assert symbol in ct_src, symbol

    # Owning install: a redirected interpreter must hand the update back.
    own_src = _text("hermes_cli/update_owning_install.py")
    assert "def owning_install_root(project_root: Path) -> Path | None:" in own_src
    assert "def retarget_to_owning_install(project_root: Path) -> None:" in own_src
    assert "if venv.name not in (\"venv\", \".venv\"):" in own_src

    # Receipt vocabulary, follow-up sets and post-commit exit mapping.
    assert _lit(_RCP["TAIL_FOLLOWUPS"]) == frozenset({
        "dependencies", "launchers", "build", "maintenance", "profile_sync",
        "config_migration", "completion",
    })
    assert _lit(_RCP["BUILD_FOLLOWUPS"]) == frozenset({"launchers", "build", "completion"})
    assert _kw_default(_RCP_TREE, "finalize_interrupted_update_receipt", "exit_code") == 130
    rcp_src = _text("hermes_cli/update_receipt.py")
    assert '"outcome": "running",  # running | success | partial | failed' in rcp_src
    assert '"refused" if exit_code == 2' in rcp_src
    assert '"partial" if current.data.get("user_action") else "failed"' in rcp_src
    assert 'finalize_update_receipt("interrupted", stop_reason=stop_reason)' in rcp_src
    assert "logs" in rcp_src and "update_receipts" in rcp_src
    assert "record_stage(\"build\", \"failed\" if any(step in BUILD_FOLLOWUPS" in rcp_src
    assert 'finalize_pending_update_receipt(0, f"{step} owed after the code was updated")' in _text(
        "hermes_cli/update_completion.py"
    )
    assert "raise SystemExit(1)" in _text("hermes_cli/update_cmd_stash.py")

    # Restart obligations: per-kind, drain-first, fleet-scoped by home/checkout.
    assert _lit(_FLEET["_SUPERVISED_SERVE_BACKENDS"]) - {"manual-serve"} == frozenset({
        "desktop", "desktop-ssh", "systemd", "launchd", "windows-service", "service"
    })
    assert "_supervisor_classifier" in _functions(_INV_TREE)
    assert "class RuntimeRecord" in _text("hermes_cli/update_inventory.py")
    fleet_src = _text("hermes_cli/update_fleet_scope.py")
    assert "home_in_update_scope" in _functions(_parse("hermes_cli/update_fleet_scope.py"))
    assert "another Hermes checkout" in fleet_src and "left alone (not restarted)" in fleet_src
    obl_src = _text("hermes_cli/update_serve_obligations.py")
    for hook in ("defer_manual_serve", "defer_unit_serve", "is_reminder_row", "retain_receipt_manual_serves"):
        assert hook in _functions(_OBLIG_TREE), hook
    assert "manual-serve" in obl_src and "systemd_unit" in obl_src

    # Frozen compat surface: the fixture is authoritative; both live modules must still export it.
    baseline = json.loads(_text("tests/compat/old_updater_surface.json"))
    bare = baseline["bare"]
    handoff_required = sorted(
        name.split("::", 1)[1] for name in bare if name.startswith("hermes_cli.update_handoff::")
    )
    oblig_required = sorted(
        name.split("::", 1)[1] for name in bare if name.startswith("hermes_cli.update_serve_obligations::")
    )
    assert handoff_required == [
        "POST_SWAP_ENV", "continue_update_in_fresh_interpreter", "is_post_swap_child",
        "post_swap_child_env", "post_swap_command", "post_swap_python", "read_handoff", "write_handoff",
    ]
    assert oblig_required == [
        "defer_manual_serve", "retain_receipt_manual_serves", "warn_pending_manual_serves",
    ]
    live_handoff = _functions(_HANDOFF_TREE) | set(_assignments(_HANDOFF_TREE))
    live_oblig = _functions(_OBLIG_TREE) | set(_assignments(_OBLIG_TREE))
    assert set(handoff_required) <= live_handoff, set(handoff_required) - live_handoff
    assert set(oblig_required) <= live_oblig, set(oblig_required) - live_oblig
    assert _lit(_assignments(_HANDOFF_TREE)["POST_SWAP_ENV"]) == "HERMES_UPDATE_POST_SWAP"

    # Package-manager command vocabulary read from the live config table.
    assert _lit(_CFG["_UPDATE_COMMAND_BY_METHOD"]) == {
        "docker": "docker pull nousresearch/hermes-agent:latest",
        "apt": "pkg upgrade hermes-agent",
    }
    assert "nix profile upgrade" in _text("hermes_cli/config.py")

    # AGENTS.md contract and the non-duplication seam.
    agents = _text("hermes_cli/AGENTS.md")
    for phrase in (
        "plan → snapshot → apply → restart-per-kind → verify → report",
        "FROZEN compat surface",
        "exit 0 (stash left 1, Ctrl-C 130)",
        "receipts in ROOT `logs/update_receipts/`",
        "Windows ZIP fallback fires only when git itself failed",
        "Restarts are fleet-wide and drain-first",
    ):
        assert phrase in agents, phrase
    lifecycle = _text("rust/hermes_backend/src/gateway_lifecycle.rs")
    assert "pub fn update_gate_verdict" in lifecycle
    assert "pub struct UpdateGateFacts" in lifecycle


_assert_sources()

# Constants read from the live source, not retyped here.
CHANNELS: tuple[str, ...] = (
    str(_lit(_CH["CHANNEL_MAIN"])),
    str(_lit(_CH["CHANNEL_STABLE"])),
    str(_lit(_CH["CHANNEL_CANARY"])),
)
PACKAGE_PAYLOADS: tuple[str, ...] = ("bundled", "light", "runtime")
PACKAGE_MECHANISMS: tuple[str, ...] = ("electron-updater", "app-installer", "microsoft-store")
NIX_SYSTEMS: frozenset[str] = frozenset(_lit(_CFG["_NIX_MANAGED_SYSTEMS"]))
STEWARD_METHODS: dict[str, str] = _dict_with_names(_CT["_STEWARD_UPDATE_METHODS"], STEWARD_SYMBOLS)
UPDATE_COMMANDS: dict[str, str] = dict(_lit(_CFG["_UPDATE_COMMAND_BY_METHOD"]))
NIX_UPDATE_MSG: str = str(_lit(_CFG["_NIX_UPDATE_MSG"]))
DESKTOP_UPDATE_COMMAND: str = "Manage updates from within the desktop app"
PIPELINE_STAGES: tuple[str, ...] = (
    "plan", "snapshot", "apply", "deps", "build", "restart", "verify", "report"
)
TAIL_FOLLOWUPS: frozenset[str] = frozenset(_lit(_RCP["TAIL_FOLLOWUPS"]))
BUILD_FOLLOWUPS: frozenset[str] = frozenset(_lit(_RCP["BUILD_FOLLOWUPS"]))
EXIT_INTERRUPTED: int = int(_kw_default(_RCP_TREE, "finalize_interrupted_update_receipt", "exit_code"))
ZIP_PRESERVED_TOP_LEVEL: tuple[str, ...] = tuple(sorted(_lit(_ZIP["_ZIP_PRESERVED_TOP_LEVEL"])))
ZIP_PRESERVED_NESTED: dict[str, tuple[str, ...]] = {
    key: tuple(values) for key, values in _lit(_ZIP["_ZIP_PRESERVED_NESTED"]).items()
}
ZIP_BRANCH: str = "main"
SUPERVISOR_OWNED_SERVE_BACKENDS: frozenset[str] = (
    frozenset(_lit(_FLEET["_SUPERVISED_SERVE_BACKENDS"])) - {"manual-serve"}
)
BASELINE = json.loads(_text("tests/compat/old_updater_surface.json"))["bare"]
FROZEN_HANDOFF: tuple[str, ...] = tuple(sorted(
    name.split("::", 1)[1] for name in BASELINE if name.startswith("hermes_cli.update_handoff::")
))
FROZEN_OBLIGATIONS: tuple[str, ...] = tuple(sorted(
    name.split("::", 1)[1] for name in BASELINE if name.startswith("hermes_cli.update_serve_obligations::")
))
FROZEN_ENV: str = str(_lit(_assignments(_HANDOFF_TREE)["POST_SWAP_ENV"]))
RECEIPT_DIRECTORY: str = "logs/update_receipts"


# ---------------------------------------------------------------------------
# deterministic Python mirror of the Rust decision core
# ---------------------------------------------------------------------------


def _sorted_unique(values: list[str]) -> list[str]:
    return sorted(set(values))


def resolve_channel(install: dict) -> tuple[str, str]:
    """Port of `update_channel.resolve_update_channel` / `default_channel`."""
    configured = str(install["channel"] or "").strip()
    if install["package_channel"]:
        if str(install["stamp_channel"] or "").strip():
            channel = str(install["stamp_channel"]).strip()
        elif is_canary_tag(str(install["stamp_tag"] or "")):
            channel = CHANNELS[2]
        else:
            channel = CHANNELS[1]
    elif configured:
        channel = configured
    else:
        channel = CHANNELS[1] if install["official_origin"] else CHANNELS[0]
    if channel not in CHANNELS:
        return channel, "channel_invalid"
    return channel, ""


def is_canary_tag(tag: str) -> bool:
    """Pure shape check for `update_channel._CANARY_TAG_RE` (regex stays host-side)."""
    value = tag.strip()
    if not value.startswith("v") or "+canary." not in value:
        return False
    core, _, stamp = value[1:].partition("+canary.")
    if not core or not core[0].isdigit() or not core.replace(".", "").isdigit() or core.count(".") != 2:
        return False
    if len(stamp) != 16 or not stamp[:8].isdigit() or stamp[8] != "T" or not stamp[9:15].isdigit() or stamp[15:] != "Z":
        return False
    return stamp[:8].startswith("20")


def installer_decision(install: dict) -> dict:
    """Installer strategy: admission -> git/zip/steward, never a blob of side effects."""
    channel, channel_error = resolve_channel(install)
    mode = "refused"
    command = ""
    reason = channel_error

    def result(new_mode: str, new_command: str, new_reason: str) -> dict:
        return {"mode": new_mode, "command": new_command, "channel": channel, "reason": new_reason}

    if reason:
        return result(mode, command, reason)
    if install["commit_build"]:
        return result(mode, command, "commit_build")
    steward = str(install["sealed_steward"] or "").strip()
    if steward:
        if steward in STEWARD_METHODS:
            method = STEWARD_METHODS[steward]
            cmd = NIX_UPDATE_MSG if method == "nix" else UPDATE_COMMANDS.get(method, "hermes update")
        elif steward == "desktop-app":
            cmd = DESKTOP_UPDATE_COMMAND
        else:
            cmd = f"update via {steward}"
        return result("steward", cmd, "steward_owns_updates")
    if install["owning_install_redirect"]:
        return result(mode, command, "owning_install_redirect")
    # Fail closed before any file I/O: unknown dirtiness is not a license to clobber the tree.
    if install["dirty_tree"]:
        return result(mode, command, "local_changes_blocked")
    if install["tree_unreadable"]:
        return result(mode, command, "tree_unreadable")
    if install["git_failed"] or install["dep_install_failed"]:
        eligible = (
            install["git_failed"]
            and install["platform"] == "win32"
            and install["checkout_untouched"]
            and install["zip_available"]
            and not install["dep_install_failed"]
        )
        if not eligible:
            return result(mode, command, "zip_preconditions_unmet")
        explicit = str(install["explicit_branch"] or "").strip()
        if explicit and explicit != ZIP_BRANCH:
            return result(mode, command, "zip_branch_unsupported")
        return result("zip", "zip", "windows_git_file_io_broken")
    if install["dep_install_failed"]:
        return result(mode, command, "dependency_install_failed")
    return result("git", "git", "")


def compat_decision(compat: dict) -> dict:
    """FROZEN compat surface: a mid-update hand-off must find every historical name."""
    required = [*FROZEN_HANDOFF, *FROZEN_OBLIGATIONS]
    present = set(compat["handoff_present"]) | set(compat["obligations_present"])
    missing = _sorted_unique([name for name in required if name not in present])
    return {"ok": not missing, "missing": missing, "reason": "frozen_surface_incomplete" if missing else ""}


def stage_gate_decision(stages: list[dict], install: dict) -> dict:
    """Pipeline progression: monotone stage marks, all-or-nothing snapshot, fail-closed."""
    recorded: list[str] = []
    for stage in stages:
        name = str(stage["name"])
        outcome = str(stage["outcome"])
        if name not in PIPELINE_STAGES:
            return {"next_stage": "", "allowed": False, "blocked_stage": name, "reason": "unknown_stage"}
        if name in recorded or (recorded and PIPELINE_STAGES.index(name) <= PIPELINE_STAGES.index(recorded[-1])):
            return {"next_stage": "", "allowed": False, "blocked_stage": name, "reason": "stage_out_of_order"}
        if outcome == "failed":
            return {"next_stage": "", "allowed": False, "blocked_stage": name, "reason": "stage_failed"}
        recorded.append(name)
    if "plan" not in recorded:
        return {"next_stage": "", "allowed": False, "blocked_stage": "plan", "reason": "plan_missing"}
    if "snapshot" not in recorded:
        return {"next_stage": "", "allowed": False, "blocked_stage": "snapshot", "reason": "snapshot_missing"}
    snapshot_outcome = next(stage["outcome"] for stage in stages if stage["name"] == "snapshot")
    if snapshot_outcome == "skipped":
        if not install["backup_mode_off"]:
            return {"next_stage": "", "allowed": False, "blocked_stage": "snapshot", "reason": "snapshot_skipped_without_optout"}
    else:
        if not install["snapshot_id_present"]:
            return {"next_stage": "", "allowed": False, "blocked_stage": "snapshot", "reason": "missing_snapshot"}
        if int(install["profiles_snapshotted"]) != int(install["profiles_total"]):
            return {"next_stage": "", "allowed": False, "blocked_stage": "snapshot", "reason": "partial_snapshot"}
    for stage in PIPELINE_STAGES:
        if stage not in recorded:
            return {"next_stage": stage, "allowed": True, "blocked_stage": "", "reason": ""}
    return {"next_stage": "", "allowed": True, "blocked_stage": "", "reason": "complete"}


def restart_plan_decision(runtimes: list[dict]) -> dict:
    """Fleet-wide, drain-first, home/checkout-bound restart obligations per kind."""
    restart: list[str] = []
    deferred: list[str] = []
    left_alone: list[str] = []
    for row in runtimes:
        kind = str(row["kind"])
        if kind not in ("gateway", "serve", "dashboard"):
            continue
        token = f"{kind}:{row['profile']}"
        ownership = str(row["ownership"])
        if ownership != "owned":
            left_alone.append(f"{token}:{ownership}")
            continue
        if kind in ("serve", "dashboard"):
            supervisor = str(row["supervisor"])
            if supervisor == "manual-serve":
                deferred.append(f"{token}:{'durable_reminder' if row['deferred'] else 'reminder_owed'}")
            elif supervisor in SUPERVISOR_OWNED_SERVE_BACKENDS:
                continue  # the supervisor restarts it; no updater bookkeeping
            else:
                deferred.append(f"{token}:unclassified")
            continue
        if str(row["supervisor"]) == "external-supervised":
            if row["restart_pending"]:
                deferred.append(f"{token}:sigusr1_pending")
            continue
        if not row["live"]:
            continue  # the incarnation is gone; the obligation is discharged
        if row["restart_pending"] and not row["drain_complete"]:
            deferred.append(f"{token}:drain_first")
        else:
            restart.append(token)
    restart = _sorted_unique(restart)
    deferred = _sorted_unique(deferred)
    left_alone = _sorted_unique(left_alone)
    drain_required = any(value.endswith(":drain_first") for value in deferred)
    fleet_wide = any(value.startswith("gateway:") for value in (*restart, *deferred))
    return {
        "restart": restart,
        "deferred": deferred,
        "left_alone": left_alone,
        "drain_required": drain_required,
        "fleet_wide": fleet_wide,
        "reason": "drain_first" if drain_required else "",
    }


def settle_decision(settle: dict) -> dict:
    """Post-commit settlement: failures are owed, never a failed update."""
    followups = _sorted_unique([str(step) for step in settle["post_commit_failures"]])
    if settle["restart_incomplete"]:
        followups = _sorted_unique([*followups, "gateway_restart"])
    if not settle["verify_ok"]:
        followups = _sorted_unique([*followups, "verify"])
    tail_owed = any(step in TAIL_FOLLOWUPS for step in followups)
    build_failed = any(step in BUILD_FOLLOWUPS for step in followups)
    if settle["interrupted"]:
        outcome, exit_code, reason = "interrupted", EXIT_INTERRUPTED, "interrupted_after_commit"
    elif settle["user_action"]:
        outcome, exit_code, reason = "partial", 1, "user_action_owed"
    else:
        outcome = "success"
        exit_code = 0
        reason = "post_commit_followup_owed" if followups else "verified"
    return {
        "outcome": outcome,
        "exit_code": exit_code,
        "followups": followups,
        "tail_owed": tail_owed,
        "build_failed": build_failed,
        "stage_names": list(PIPELINE_STAGES),
        "directory": RECEIPT_DIRECTORY,
        "reason": reason,
    }


def decide(facts: dict) -> dict:
    installer = installer_decision(facts["install"])
    compat = compat_decision(facts["compat"])
    gate = stage_gate_decision(facts["stages"], facts["install"])
    restart = restart_plan_decision(facts["runtimes"])
    receipt = settle_decision(facts["settle"])

    if installer["mode"] == "refused":
        admission = installer["reason"] in {
            "commit_build", "steward_owns_updates", "owning_install_redirect", "channel_invalid"
        }
        verdict, stage, reason = "refused", "admission" if admission else "apply", installer["reason"]
    elif not compat["ok"]:
        verdict, stage, reason = "refused", "handoff", compat["reason"]
    elif not gate["allowed"]:
        verdict, stage, reason = "blocked", gate["blocked_stage"], gate["reason"]
    elif receipt["outcome"] in ("interrupted", "partial") or receipt["followups"]:
        verdict, stage, reason = "owed", "report", receipt["reason"]
    else:
        verdict, stage, reason = "proceed", gate["next_stage"] or "report", "ready"
    return {
        "verdict": verdict,
        "stage": stage,
        "reason": reason,
        "fail_closed": verdict in ("refused", "blocked"),
        "installer": installer,
        "stage_gate": gate,
        "compat": compat,
        "restart": restart,
        "receipt": receipt,
    }


# ---------------------------------------------------------------------------
# deterministic cases
# ---------------------------------------------------------------------------

FACT_KEYS = {"install", "compat", "stages", "runtimes", "settle"}
INSTALL_KEYS = {
    "platform", "install_method", "sealed_steward", "commit_build", "owning_install_redirect",
    "explicit_branch", "channel", "official_origin", "package_channel", "stamp_channel", "stamp_tag",
    "git_failed", "dep_install_failed", "dirty_tree", "tree_unreadable", "checkout_untouched",
    "zip_available", "snapshot_id_present", "backup_mode_off", "profiles_total", "profiles_snapshotted",
}
COMPAT_KEYS = {"handoff_present", "obligations_present"}
STAGE_KEYS = {"name", "outcome"}
RUNTIME_KEYS = {"kind", "profile", "supervisor", "ownership", "live", "drain_complete", "restart_pending", "deferred"}
SETTLE_KEYS = {"post_commit_failures", "user_action", "interrupted", "restart_incomplete", "verify_ok"}
EXPECTED_KEYS = {"verdict", "stage", "reason", "fail_closed", "installer", "stage_gate", "compat", "restart", "receipt"}
INSTALLER_KEYS = {"mode", "command", "channel", "reason"}
GATE_KEYS = {"next_stage", "allowed", "blocked_stage", "reason"}
COMPAT_VERDICT_KEYS = {"ok", "missing", "reason"}
RESTART_KEYS = {"restart", "deferred", "left_alone", "drain_required", "fleet_wide", "reason"}
RECEIPT_KEYS = {"outcome", "exit_code", "followups", "tail_owed", "build_failed", "stage_names", "directory", "reason"}


def _install(**overrides: Any) -> dict:
    row = {
        "platform": "linux", "install_method": "git", "sealed_steward": "", "commit_build": False,
        "owning_install_redirect": False, "explicit_branch": "", "channel": "", "official_origin": True,
        "package_channel": False, "stamp_channel": "", "stamp_tag": "", "git_failed": False,
        "dep_install_failed": False, "dirty_tree": False, "tree_unreadable": False,
        "checkout_untouched": True, "zip_available": False, "snapshot_id_present": True,
        "backup_mode_off": False, "profiles_total": 1, "profiles_snapshotted": 1,
    }
    row.update(overrides)
    return row


def _compat(**overrides: Any) -> dict:
    row = {"handoff_present": list(FROZEN_HANDOFF), "obligations_present": list(FROZEN_OBLIGATIONS)}
    row.update(overrides)
    return row


def _stage(name: str, outcome: str = "success") -> dict:
    return {"name": name, "outcome": outcome}


def _runtime(kind: str, profile: str, **overrides: Any) -> dict:
    row = {
        "kind": kind, "profile": profile, "supervisor": "systemd", "ownership": "owned",
        "live": True, "drain_complete": True, "restart_pending": False, "deferred": False,
    }
    row.update(overrides)
    return row


def _settle(**overrides: Any) -> dict:
    row = {
        "post_commit_failures": [], "user_action": False, "interrupted": False,
        "restart_incomplete": False, "verify_ok": True,
    }
    row.update(overrides)
    return row


DEFAULT_FACTS: dict[str, Any] = {
    "install": _install(),
    "compat": _compat(),
    "stages": [_stage("plan"), _stage("snapshot")],
    "runtimes": [],
    "settle": _settle(),
}


def case(cid: str, **overrides: Any) -> dict:
    facts = {key: (value() if callable(value) else value) for key, value in DEFAULT_FACTS.items()}
    facts.update(overrides)
    expected = decide(facts)
    assert set(facts) == FACT_KEYS, cid
    assert set(facts["install"]) == INSTALL_KEYS, cid
    assert set(facts["compat"]) == COMPAT_KEYS, cid
    assert set(facts["settle"]) == SETTLE_KEYS, cid
    for stage in facts["stages"]:
        assert set(stage) == STAGE_KEYS, cid
    for row in facts["runtimes"]:
        assert set(row) == RUNTIME_KEYS, cid
    assert set(expected) == EXPECTED_KEYS, cid
    assert set(expected["installer"]) == INSTALLER_KEYS, cid
    assert set(expected["stage_gate"]) == GATE_KEYS, cid
    assert set(expected["compat"]) == COMPAT_VERDICT_KEYS, cid
    assert set(expected["restart"]) == RESTART_KEYS, cid
    assert set(expected["receipt"]) == RECEIPT_KEYS, cid
    return {"id": cid, "facts": facts, "expected": expected}


def build_cases() -> list[dict]:
    return [
        # Installer selection / admission.
        case("install_git_default"),
        case("install_commit_build_refused", install=_install(commit_build=True)),
        case("install_steward_docker", install=_install(sealed_steward="docker", install_method="docker")),
        case("install_steward_nix", install=_install(sealed_steward="nix", install_method="nix")),
        case("install_steward_apt_termux", install=_install(sealed_steward="apt-termux", install_method="apt")),
        case("install_steward_desktop", install=_install(sealed_steward="desktop-app", install_method="desktop-app")),
        case("install_steward_unknown", install=_install(sealed_steward="custom-pkg")),
        case("install_owning_redirect_refused", install=_install(owning_install_redirect=True)),
        case("channel_stable_official"),
        case("channel_main_fork", install=_install(official_origin=False)),
        case("channel_configured_canary", install=_install(channel="canary")),
        case("channel_stamp_canary", install=_install(package_channel=True, stamp_tag="v1.2.3+canary.20261129T123000Z")),
        case("channel_stamp_stable", install=_install(package_channel=True, stamp_tag="v1.2.3")),
        case("channel_build_baked", install=_install(package_channel=True, stamp_channel="canary")),
        case("channel_invalid_refused", install=_install(channel="mystery")),
        case("channel_canary_tag_malformed", install=_install(package_channel=True, stamp_tag="v2026.7.20+canary.x")),

        # Windows ZIP fallback only on git failure from a clean tree.
        case("zip_windows_git_failure", install=_install(platform="win32", git_failed=True, zip_available=True)),
        case("zip_dep_failure_not_git", install=_install(platform="win32", dep_install_failed=True, zip_available=True)),
        case("zip_both_failures_refused", install=_install(platform="win32", git_failed=True, dep_install_failed=True, zip_available=True)),
        case("zip_dirty_tree_refused", install=_install(platform="win32", git_failed=True, zip_available=True, dirty_tree=True)),
        case("zip_unreadable_tree_refused", install=_install(platform="win32", git_failed=True, zip_available=True, tree_unreadable=True)),
        case("zip_partially_moved_tree_refused", install=_install(platform="win32", git_failed=True, zip_available=True, checkout_untouched=False)),
        case("zip_no_archive_refused", install=_install(platform="win32", git_failed=True)),
        case("zip_non_windows_refused", install=_install(git_failed=True, zip_available=True)),
        case("zip_custom_branch_refused", install=_install(platform="win32", git_failed=True, zip_available=True, explicit_branch="preview")),
        case("zip_default_branch_ok", install=_install(platform="win32", git_failed=True, zip_available=True, explicit_branch="main")),
        case("dirty_tree_refused_before_git", install=_install(dirty_tree=True, git_failed=True)),

        # Stage gates.
        case("stage_next_apply"),
        case("stage_plan_missing", stages=[]),
        case("stage_snapshot_missing", stages=[_stage("plan")]),
        case("stage_missing_snapshot_id", install=_install(snapshot_id_present=False)),
        case("stage_partial_snapshot", install=_install(profiles_total=3, profiles_snapshotted=2)),
        case("stage_backup_off_skipped", install=_install(backup_mode_off=True, snapshot_id_present=False, profiles_snapshotted=0, profiles_total=3),
             stages=[_stage("plan"), _stage("snapshot", "skipped")]),
        case("stage_skipped_without_optout", stages=[_stage("plan"), _stage("snapshot", "skipped")]),
        case("stage_failed_apply", stages=[_stage("plan"), _stage("snapshot"), _stage("apply", "failed")]),
        case("stage_unknown", stages=[_stage("plan"), _stage("mystery")]),
        case("stage_out_of_order", stages=[_stage("snapshot"), _stage("plan")]),
        case("stage_duplicate", stages=[_stage("plan"), _stage("snapshot"), _stage("plan")]),
        case("stage_deps_skipped_allowed", stages=[_stage("plan"), _stage("snapshot"), _stage("apply"), _stage("deps", "skipped")]),
        case("stage_all_complete", stages=[_stage(name) for name in PIPELINE_STAGES]),

        # Frozen compat surface.
        case("compat_complete"),
        case("compat_missing_handoff", compat=_compat(handoff_present=[n for n in FROZEN_HANDOFF if n != "write_handoff"])),
        case("compat_missing_obligation", compat=_compat(obligations_present=[n for n in FROZEN_OBLIGATIONS if n != "defer_manual_serve"])),
        case("compat_missing_sorted", compat=_compat(handoff_present=[], obligations_present=[])),
        case("compat_extra_names_ignored", compat=_compat(handoff_present=[*FROZEN_HANDOFF, "future_name"])),

        # Restart obligations per kind.
        case("restart_owned_gateway", runtimes=[_runtime("gateway", "default")]),
        case("restart_fleet_many", runtimes=[_runtime("gateway", "beta"), _runtime("gateway", "alpha")]),
        case("restart_foreign_home_left_alone", runtimes=[_runtime("gateway", "other", ownership="foreign_home")]),
        case("restart_foreign_checkout_left_alone", runtimes=[_runtime("gateway", "scratch", ownership="foreign_checkout")]),
        case("restart_unknown_home_left_alone", runtimes=[_runtime("gateway", "lost", ownership="unknown")]),
        case("restart_drain_first", runtimes=[_runtime("gateway", "default", restart_pending=True, drain_complete=False)]),
        case("restart_supervised_sigusr1_pending", runtimes=[_runtime("gateway", "srv", supervisor="external-supervised", restart_pending=True)]),
        case("restart_supervised_no_pending", runtimes=[_runtime("gateway", "srv", supervisor="external-supervised")]),
        case("restart_dead_gateway_discharged", runtimes=[_runtime("gateway", "gone", live=False)]),
        case("restart_manual_serve_deferred", runtimes=[_runtime("serve", "default", supervisor="manual-serve", deferred=True)]),
        case("restart_manual_serve_owed", runtimes=[_runtime("dashboard", "default", supervisor="manual-serve", deferred=False)]),
        case("restart_systemd_serve_supervisor_owned", runtimes=[_runtime("serve", "web", supervisor="systemd")]),
        case("restart_unclassified_serve_deferred", runtimes=[_runtime("serve", "odd", supervisor="manual")]),
        case("restart_non_matrix_kind_ignored", runtimes=[_runtime("cron", "default")]),
        case("restart_dedupe_and_sort", runtimes=[
            _runtime("gateway", "b"), _runtime("gateway", "a"), _runtime("gateway", "a"),
        ]),

        # Post-commit settlement / receipt shape.
        case("settle_clean_success"),
        case("settle_build_followup_exit_zero", settle=_settle(post_commit_failures=["build"])),
        case("settle_tail_followup", settle=_settle(post_commit_failures=["dependencies", "launchers"])),
        case("settle_gateway_restart_followup", settle=_settle(restart_incomplete=True)),
        case("settle_verify_failure_followup", settle=_settle(verify_ok=False)),
        case("settle_followups_sorted", settle=_settle(post_commit_failures=["maintenance", "build", "completion"])),
        case("settle_user_action_partial", settle=_settle(user_action=True)),
        case("settle_interrupted_130", settle=_settle(interrupted=True, user_action=True)),
        case("settle_interrupted_with_followup", settle=_settle(interrupted=True, post_commit_failures=["build"])),

        # Overall precedence.
        case("precedence_admission_beats_compat", install=_install(commit_build=True), compat=_compat(handoff_present=[])),
        case("precedence_compat_beats_stage", compat=_compat(handoff_present=[]), stages=[_stage("plan")]),
        case("precedence_stage_beats_settle", stages=[_stage("plan")], settle=_settle(post_commit_failures=["build"])),
        case("precedence_owed_after_gate", stages=[_stage("plan"), _stage("snapshot"), _stage("apply")],
             settle=_settle(post_commit_failures=["build"])),
    ]


def build_fixture() -> dict[str, Any]:
    cases = build_cases()
    assert len(cases) == len({case["id"] for case in cases})
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "constants": {
            "pipeline_stages": list(PIPELINE_STAGES),
            "channels": list(CHANNELS),
            "tail_followups": sorted(TAIL_FOLLOWUPS),
            "build_followups": sorted(BUILD_FOLLOWUPS),
            "exit_interrupted": EXIT_INTERRUPTED,
            "frozen_handoff": list(FROZEN_HANDOFF),
            "frozen_obligations": list(FROZEN_OBLIGATIONS),
            "frozen_env": FROZEN_ENV,
            "steward_methods": STEWARD_METHODS,
            "update_commands": UPDATE_COMMANDS,
            "nix_update_message": NIX_UPDATE_MSG,
            "desktop_update_command": DESKTOP_UPDATE_COMMAND,
            "zip_preserved_top_level": list(ZIP_PRESERVED_TOP_LEVEL),
            "zip_preserved_nested": {key: list(values) for key, values in ZIP_PRESERVED_NESTED.items()},
            "zip_branch": ZIP_BRANCH,
            "supervisor_owned_serve_backends": sorted(SUPERVISOR_OWNED_SERVE_BACKENDS),
            "receipt_directory": RECEIPT_DIRECTORY,
        },
        "cases": cases,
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
