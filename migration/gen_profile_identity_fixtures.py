"""Record profile identity/config/routing pure-helper fixtures from pinned Python.

This generator calls the REAL helpers in:

  * ``hermes_cli/profiles.py`` — ``normalize_profile_name``,
    ``validate_profile_name``, ``_canon_valid``, ``get_profile_dir`` (with the
    home-root seams patched to injected opaque paths);
  * ``hermes_cli/cli_config_load.py::_merge_file_config`` and
    ``hermes_cli/backup_restore.py::_get_config_path_value`` — config precedence;
  * ``hermes_cli/profiles_config.py::_migrate_profile_config_if_outdated`` —
    the copied-config migration decision (its config seams are patched);
  * ``hermes_cli/profile_identity.py::_control_answer_failure`` — control-socket
    settlement diagnostics;
  * ``gateway/profile_routing.py`` — ``parse_profile_routes``,
    ``match_profile_route``, ``ProfileRoute.specificity``, ``_bot_profile_key``,
    ``_coerce_route_id`` and ``_whatsapp_user_chat_ids_match`` (the WhatsApp
    mapping-file reader is patched with injected alias groups).

Every fact is injected: no config file, env var, real home, control socket or
WhatsApp lid-mapping file is read. Writes ``migration/fixtures/profile_identity.json``.
The Rust replay is ``rust/hermes_backend/tests/profile_identity_parity.rs``;
the freshness guard is ``migration/test_profile_identity_parity.py``.

Run with the pinned test python:
  <test python> migration/gen_profile_identity_fixtures.py
"""

from __future__ import annotations

import json
import sys
from copy import deepcopy
from pathlib import Path
from typing import Any
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
if str(_REPO) not in sys.path:
    sys.path.insert(0, str(_REPO))

import gateway.profile_routing as routing
from gateway import whatsapp_identity
from hermes_cli import config as config_mod
from hermes_cli import profile_identity as identity
from hermes_cli import profiles
from hermes_cli import profiles_config
from hermes_cli.backup_restore import _get_config_path_value
from hermes_cli.cli_config_load import _merge_file_config

OUT = _REPO / "migration" / "fixtures" / "profile_identity.json"
SCHEMA = "hermes-profile-identity-v1"
SOURCE = (
    "hermes_cli/profiles.py::normalize_profile_name|validate_profile_name|_canon_valid|get_profile_dir; "
    "hermes_cli/cli_config_load.py::_merge_file_config; "
    "hermes_cli/backup_restore.py::_get_config_path_value; "
    "hermes_cli/profiles_config.py::_migrate_profile_config_if_outdated; "
    "hermes_cli/profile_identity.py::_control_answer_failure; "
    "gateway/profile_routing.py::parse_profile_routes|match_profile_route|ProfileRoute"
)
PARTIAL = (
    "pure decisions only; no env reads, no config/home/fs I/O, no control socket, no real secrets. "
    "home roots, config layers, control answers and WhatsApp alias groups are injected facts"
)

HERMES_HOME = "/opaque/home"
PROFILES_ROOT = "/opaque/home/profiles"
BASE_DEFAULTS: dict[str, Any] = {
    "model": {"default": "base-model", "base_url": "opaque://base"},
    "agent": {"max_turns": 10, "keep": "yes"},
    "display": {"skin": "default"},
}


def _path_fact(path: Path) -> str:
    """Normalize an injected path to forward slashes for cross-platform replay."""
    return str(path).replace("\\", "/")


def tagged(value: Any) -> dict[str, Any]:
    """Encode a Python config value as a tagged fact the Rust port can rebuild."""
    if value is None:
        return {"t": "null"}
    if isinstance(value, bool):
        return {"t": "bool", "v": value}
    if isinstance(value, int):
        return {"t": "int", "v": value}
    if isinstance(value, str):
        return {"t": "str", "v": value}
    if isinstance(value, list):
        return {"t": "list", "v": [tagged(item) for item in value]}
    if isinstance(value, dict):
        return {"t": "map", "v": {key: tagged(item) for key, item in value.items()}}
    raise TypeError(f"unsupported injected config value type: {type(value).__name__}")


def facts(
    *,
    profile_name: str = "my-work",
    hermes_home: str = HERMES_HOME,
    profiles_root: str = PROFILES_ROOT,
    defaults: dict[str, Any] | None = None,
    file_config: dict[str, Any] | None = None,
    supports_file_tooling: bool = True,
    config_file_present: bool = True,
    current_config_version: int = 3,
    latest_config_version: int = 3,
    control_answer: dict[str, Any] | None = None,
    routes: list[dict[str, Any]] | None = None,
    alias_groups: list[list[str]] | None = None,
    message: dict[str, Any] | None = None,
) -> dict[str, Any]:
    return {
        "profile_name": profile_name,
        "hermes_home": hermes_home,
        "profiles_root": profiles_root,
        "defaults": tagged(defaults if defaults is not None else BASE_DEFAULTS),
        "file_config": tagged(file_config if file_config is not None else {}),
        "supports_file_tooling": supports_file_tooling,
        "config_file_present": config_file_present,
        "current_config_version": current_config_version,
        "latest_config_version": latest_config_version,
        "control_answer": control_answer or {"kind": "absent"},
        "routes": routes or [],
        "alias_groups": alias_groups or [],
        "message": message
        or {
            "platform": "discord",
            "guild_id": None,
            "chat_id": None,
            "thread_id": None,
            "parent_chat_id": None,
            "adapter_profile": None,
            "user_id": None,
        },
    }


def _case(
    case_id: str,
    op: str,
    case_facts: dict[str, Any],
    expected: dict[str, Any],
    **extra: Any,
) -> dict[str, Any]:
    case: dict[str, Any] = {"id": case_id, "op": op, "facts": case_facts}
    case.update(extra)
    case["expected"] = expected
    return case


def _verdict_for(name: str) -> str:
    """Observe the real validate/normalize pipeline, classify its outcome."""
    try:
        profiles.validate_profile_name(name)
    except ValueError as exc:
        return "reserved" if "reserved" in str(exc).lower() else "invalid_format"
    return "default" if name == "default" else "valid"


def _validate_case(case_id: str, name: str) -> dict[str, Any]:
    return _case(
        case_id,
        "validate",
        facts(profile_name=name),
        {"verdict": _verdict_for(name)},
        name=name,
    )


def _derive_case(case_id: str, name: str) -> dict[str, Any]:
    """Record both `_canon_valid` and the regex-only `get_profile_dir` answer."""
    case_facts = facts(profile_name=name)
    with (
        patch.object(profiles, "_get_profiles_root", return_value=Path(PROFILES_ROOT)),
        patch.object(
            profiles, "_get_default_hermes_home", return_value=Path(HERMES_HOME)
        ),
    ):
        try:
            canon = profiles._canon_valid(name)
            id_verdict = _verdict_for(profiles.normalize_profile_name(name))
        except ValueError as exc:
            canon = None
            id_verdict = (
                "reserved" if "reserved" in str(exc).lower() else "invalid_format"
            )
        try:
            home = _path_fact(profiles.get_profile_dir(name))
            home_verdict = "valid"
        except ValueError as exc:
            home = None
            home_verdict = (
                "invalid_format" if "valid profile name" in str(exc) else "reserved"
            )
    return _case(
        case_id,
        "derive",
        case_facts,
        {
            "canonical": canon,
            "home": home,
            "id_verdict": id_verdict,
            "home_verdict": home_verdict,
        },
    )


def _config_case(case_id: str, key: str, file_config: dict[str, Any]) -> dict[str, Any]:
    defaults = deepcopy(BASE_DEFAULTS)
    _merge_file_config(defaults, deepcopy(file_config))
    value = _get_config_path_value(defaults, tuple(key.split(".")))
    return _case(
        case_id,
        "config",
        facts(file_config=file_config),
        {"value": tagged(value)},
        key=key,
    )


def _config_decision_case(
    case_id: str, tooling: bool, config_exists: bool, current: int, latest: int
) -> dict[str, Any]:
    migrated: list[dict[str, Any]] = []
    with (
        patch.object(profiles_config, "supports_file_tooling", return_value=tooling),
        patch.object(profiles_config, "config_exists", return_value=config_exists),
        patch.object(
            config_mod, "check_config_version", return_value=(current, latest)
        ),
        patch.object(
            config_mod,
            "migrate_config",
            side_effect=lambda **kwargs: migrated.append(kwargs),
        ),
    ):
        profiles_config._migrate_profile_config_if_outdated(
            Path("/opaque/profile/config.yaml")
        )
    if migrated:
        verdict = "migrate"
    elif not tooling:
        verdict = "no_file_tooling"
    elif not config_exists:
        verdict = "no_config_file"
    else:
        verdict = "current"
    return _case(
        case_id,
        "config_decision",
        facts(
            supports_file_tooling=tooling,
            config_file_present=config_exists,
            current_config_version=current,
            latest_config_version=latest,
        ),
        {"verdict": verdict, "migrate_calls": len(migrated)},
    )


def _control_fact(answer: Any) -> dict[str, Any]:
    if answer is None:
        return {"kind": "absent"}
    if isinstance(answer, dict):
        return {
            "kind": "object",
            "error": str(answer.get("error")) if answer.get("error") else None,
            "message": str(answer.get("message")) if answer.get("message") else None,
            "detail": str(answer.get("detail")) if answer.get("detail") else None,
            "repr": repr(answer),
        }
    return {"kind": "other", "repr": repr(answer)}


def _control_case(case_id: str, answer: Any) -> dict[str, Any]:
    reason = identity._control_answer_failure(answer)
    return _case(
        case_id,
        "control_answer",
        facts(control_answer=_control_fact(answer)),
        {"reason": reason},
    )


def _route_fact(route: routing.ProfileRoute) -> dict[str, Any]:
    return {
        "name": route.name,
        "platform": route.platform,
        "profile": route.profile,
        "guild_id": route.guild_id,
        "chat_id": route.chat_id,
        "thread_id": route.thread_id,
        "enabled": route.enabled,
        "bot_profile": route.bot_profile,
        "user_id": route.user_id,
    }


def _route_case(
    case_id: str,
    raw_routes: list[dict[str, Any]],
    message: dict[str, Any],
    alias_groups: list[list[str]] | None = None,
) -> dict[str, Any]:
    groups = alias_groups or []
    alias_lookup: dict[str, set[str]] = {}
    for group in groups:
        for identifier in group:
            alias_lookup[identifier] = set(group)

    def expand(identifier: str) -> set[str]:
        return set(alias_lookup.get(identifier, {identifier}))

    with (
        patch.object(routing.logger, "warning"),
        patch.object(routing.logger, "debug"),
        patch.object(whatsapp_identity, "expand_whatsapp_aliases", side_effect=expand),
    ):
        parsed = routing.parse_profile_routes(deepcopy(raw_routes))
        message_facts = {key: value for key, value in message.items()}
        platform = message_facts.pop("platform")
        chosen = routing.match_profile_route(parsed, platform, **message_facts)
    expected = {
        "chosen": chosen.profile if chosen else None,
        "specificity": chosen.specificity if chosen else 0,
    }
    return _case(
        case_id,
        "route",
        facts(
            routes=[_route_fact(route) for route in parsed],
            alias_groups=groups,
            message=message,
        ),
        expected,
    )


def collect() -> dict[str, Any]:
    """Re-record every deterministic case from the pinned Python helpers."""
    cases = [
        _validate_case("validate-valid", "my-work"),
        _validate_case("validate-default-alias", "default"),
        _validate_case("validate-uppercase-strict", "UPPER"),
        _validate_case("validate-reserved-name", "hermes"),
        _derive_case("derive-named-profile", "My-Work"),
        _derive_case("derive-default-profile", "Default"),
        _derive_case("derive-reserved-home", "hermes"),
        _config_case("config-default-value", "display.skin", {}),
        _config_case("config-file-model-override", "model.default", {"model": "fast"}),
        _config_case(
            "config-legacy-model-promotion",
            "model.default",
            {"model": {"model": "legacy"}},
        ),
        _config_case("config-null-keeps-section", "agent.max_turns", {"agent": None}),
        _config_case("config-legacy-max-turns", "agent.max_turns", {"max_turns": 99}),
        _config_case("config-missing-key", "nope.deep", {}),
        _config_decision_case("config-decision-no-tooling", False, True, 1, 5),
        _config_decision_case("config-decision-migrate", True, True, 3, 4),
        _control_case(
            "control-answer-error-wins", {"error": "boom", "message": "ignored"}
        ),
        _control_case("control-answer-absent", None),
        _route_case(
            "route-user-id-specificity",
            [{"name": "u", "platform": "discord", "profile": "beta", "user_id": 123}],
            {"platform": "discord", "user_id": "123"},
        ),
        _route_case(
            "route-chat-matches-thread-parent",
            [
                {
                    "name": "c",
                    "platform": "discord",
                    "profile": "gamma",
                    "chat_id": "chan",
                }
            ],
            {"platform": "discord", "thread_id": "t1", "parent_chat_id": "chan"},
        ),
        _route_case(
            "route-bot-profile-gate",
            [
                {
                    "name": "b",
                    "platform": "telegram",
                    "profile": "alpha",
                    "bot_profile": "beta",
                }
            ],
            {"platform": "telegram", "adapter_profile": "beta", "chat_id": "c"},
        ),
        _route_case(
            "route-no-match-default",
            [
                {
                    "name": "b",
                    "platform": "telegram",
                    "profile": "alpha",
                    "bot_profile": "beta",
                }
            ],
            {"platform": "telegram", "chat_id": "c"},
        ),
        _route_case(
            "route-disabled-ignored",
            [
                {
                    "name": "off",
                    "platform": "discord",
                    "profile": "gamma",
                    "enabled": False,
                }
            ],
            {"platform": "discord"},
        ),
        _route_case(
            "route-invalid-profile-name-skipped",
            [
                {"name": "bad", "platform": "discord", "profile": "Bad Name"},
                {
                    "name": "ok",
                    "platform": "discord",
                    "profile": "delta",
                    "chat_id": "c",
                },
            ],
            {"platform": "discord", "chat_id": "c"},
        ),
        _route_case(
            "route-whatsapp-alias",
            [
                {
                    "name": "wa",
                    "platform": "whatsapp",
                    "profile": "wa-profile",
                    "chat_id": "111",
                }
            ],
            {"platform": "whatsapp", "chat_id": "L1"},
            alias_groups=[["111", "111@s.whatsapp.net", "L1"]],
        ),
    ]
    return {
        "schema": SCHEMA,
        "source": SOURCE,
        "partial": PARTIAL,
        "cases": cases,
    }


def main() -> None:
    document = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(document, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
    )
    print(f"wrote {OUT} ({len(document['cases'])} cases)")


if __name__ == "__main__":
    main()
