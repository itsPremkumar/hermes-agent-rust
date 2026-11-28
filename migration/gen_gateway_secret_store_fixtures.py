"""Record the pure SECRET STORAGE / VAULT / KEYCHAIN decision core.

This generator is **stdlib-only** and reads the real Python sources with :mod:`ast`:
every constant the mirror uses is *extracted from the live source* (not retyped),
and an assert block pins the literals/branches the Rust core ports. A drift in
``hermes_cli/config_env_routing.py``, ``hermes_cli/config_credential_values.py``,
``hermes_cli/vault.py``, ``hermes_cli/secrets_cli.py``, ``utils/env.py``,
``agent/vault_store.py``, ``agent/vault_keychain.py`` or ``SECURITY.md`` that
changes any of those facts fails generation loudly instead of silently
re-recording a stale model.

On top of the ast-pinned constants, ``python_mirror()`` is a deterministic,
side-effect-free Python re-implementation of the Rust decision core. No project
module is imported: no env, filesystem, clock, store, socket, config or secret
value is read. All "secrets" in the fixture are opaque placeholder strings and
no verdict ever carries a secret value.

Pinned real Python facts (ast-extracted, asserted):

* ``hermes_cli/config_env_routing.py`` — bare ``UPPER_SNAKE`` env shape and the
  dotted-key exclusion; secret names route to ``.env`` only.
* ``hermes_cli/config_credential_values.py`` — the display-mask shapes and the
  ``${VAR}`` reference exception.
* ``hermes_cli/vault.py`` / ``agent/vault_store.py`` — vault kinds, key storage
  targets (``file`` / ``keychain``) and the verified migration seam.
* ``agent/vault_keychain.py`` — OS-keychain-only backends, owned pointers.
* ``hermes_cli/secrets_cli.py`` / ``_secrets_common.py`` — masked prompts and
  verify-before-persist token rotation into ``.env``.
* ``utils/env.py`` — the shared truthy set (env values, never secrets).
* ``hermes_cli/AGENTS.md`` — ``.env = SECRETS ONLY``; no secret in config.yaml.
* ``SECURITY.md`` §2.3/§2.6/§3 — credential scoping, profiles are not tenants,
  credential exfiltration is in scope.

The Rust replay is ``rust/hermes_backend/src/gateway_secret_store.rs`` +
``rust/hermes_backend/tests/gateway_secret_store_parity.rs``; the freshness
guard is ``migration/test_gateway_secret_store_parity.py``. The pure binding,
redaction and mask recognizers are REUSED from ``gateway_auth.rs`` (not
duplicated).

Run with any Python 3.11+:
    python migration/gen_gateway_secret_store_fixtures.py
"""

from __future__ import annotations

import ast
import copy
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_secret_store.json"

SCHEMA = "hermes-gateway-secret-store-v1"
SECRET_PREFIXES = ("sk-", "xox", "ghp_", "Bearer ")
SOURCE = [
    "hermes_cli/config_env_routing.py::is_env_setting_key / save_env_setting",
    "hermes_cli/config_credential_values.py::is_redacted_credential_value / _mask_candidate",
    "hermes_cli/vault.py::_cmd_key / register_cli",
    "hermes_cli/secrets_cli.py::cmd_token / cmd_sync",
    "hermes_cli/_secrets_common.py::rotate_token",
    "hermes_cli/secret_prompt.py::masked_secret_prompt",
    "utils/env.py::is_truthy_value",
    "agent/vault_store.py::configured_key_storage / key_location / migrate_key",
    "agent/vault_keychain.py::os_keyring / new_ref / owns",
    "SECURITY.md::2.3 Credential Scoping / 2.6 Profiles are not tenants / 3.1",
    "rust/hermes_backend/src/gateway_auth.rs (binding_verdict / redact_diagnostic / is_redacted_value; reused, not duplicated)",
]
PARTIAL = (
    "no env/fs/clock/store/socket/network/config/secret reads; secret values are opaque "
    "placeholders; binding, verbatim known-secret redaction and mask recognition are REUSED "
    "from gateway_auth.rs; the full regex pattern redactor, keyring I/O, .env/config writers "
    "and contextvar mechanics stay Python-owned"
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
    return {node.name for node in tree.body if isinstance(node, ast.ClassDef)}


def _all_functions(tree: ast.Module) -> set[str]:
    """Function names anywhere in the module, including class methods."""
    return {
        node.name for node in ast.walk(tree) if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
    }


def _lit(node: ast.AST | None) -> Any:
    """Evaluate a top-level literal, incl. ``frozenset({...})`` and ``re.compile(r"...")``."""
    if node is None:
        return None
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id in {"frozenset", "set"}
        and node.args
    ):
        return _lit(node.args[0])
    if (
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Attribute)
        and node.func.attr == "compile"
        and node.args
    ):
        return _lit(node.args[0])
    try:
        return ast.literal_eval(node)
    except (ValueError, TypeError, SyntaxError):
        return None


_ENV_TREE = _parse("hermes_cli/config_env_routing.py")
_CCV_TREE = _parse("hermes_cli/config_credential_values.py")
_VAULT_TREE = _parse("agent/vault_store.py")
_KC_TREE = _parse("agent/vault_keychain.py")
_SECRETS_TREE = _parse("hermes_cli/secrets_cli.py")
_COMMON_TREE = _parse("hermes_cli/_secrets_common.py")
_PROMPT_TREE = _parse("hermes_cli/secret_prompt.py")
_UTIL_TREE = _parse("utils/env.py")
_ERR_TREE = _parse("agent/credential_pool_errors.py")

_ENV = _assignments(_ENV_TREE)
_CCV = _assignments(_CCV_TREE)
_VAULT = _assignments(_VAULT_TREE)
_KC = _assignments(_KC_TREE)
_SECRETS = _assignments(_SECRETS_TREE)
_UTIL = _assignments(_UTIL_TREE)
_ERR = _assignments(_ERR_TREE)

_GATEWAY_AUTH_TEXT = _text("rust/hermes_backend/src/gateway_auth.rs")
_SECRET_SCOPE_TEXT = _text("rust/hermes_backend/src/secret_scope.rs")
_CLI_AGENTS_TEXT = _text("hermes_cli/AGENTS.md")
_SECURITY_TEXT = _text("SECURITY.md")


def _assert_sources() -> None:
    """Fail loudly if any pinned source fact the mirror/Rust core relies on drifts."""
    # Secret names never go to config.yaml; a bare UPPER_SNAKE key is an env setting.
    assert _lit(_ENV["_ENV_SHAPE_RE"]) == r"^[A-Z][A-Z0-9_]*$"
    assert {"is_env_setting_key", "save_env_setting", "remove_env_setting"} <= _functions(_ENV_TREE)
    assert 'if "." in key:' in _text("hermes_cli/config_env_routing.py")
    assert "never to the top level of config.yaml" in _CLI_AGENTS_TEXT
    assert ".env = SECRETS ONLY" in _CLI_AGENTS_TEXT

    # Display masks are refused at the write edge; a ${VAR} reference is not a mask.
    cv = {name: _lit(node) for name, node in _CCV.items()}
    assert cv["_ELLIPSIS_MASK_RE"] == r"\S{0,8}(?:\.\.\.|…)(?:\S{4})?"
    assert cv["_STARS_RE"] == r"\*{3,}\S{0,4}"
    assert cv["_ENV_REF_RE"] == r"\$\{[^}]+\}"
    assert set(cv["_BARE_MASKS"]) >= {"[redacted]", "<redacted>", "(redacted)", "redacted"}
    assert "is_redacted_credential_value" in _functions(_CCV_TREE)
    assert "refuse_redacted_env_value" in _functions(_CCV_TREE)

    # Vault kinds and key storage targets; migration proves the destination first.
    assert tuple(_lit(_VAULT["VAULT_KINDS"])) == ("login", "payment", "address")
    assert tuple(_lit(_VAULT["LOGIN_IDENTIFIER_TYPES"])) == ("email", "phone", "username")
    assert {"configured_key_storage", "key_location", "migrate_key"} <= _all_functions(_VAULT_TREE)
    assert "key storage must be 'file' or 'keychain'" in _text("agent/vault_store.py")
    assert "key_storage" in _text("hermes_cli/vault.py")
    assert {"_cmd_key", "_cmd_rm", "_cmd_list"} <= _functions(_parse("hermes_cli/vault.py"))

    # OS keychain only: fail/null/alt backends are refused; pointers are per-vault.
    assert _lit(_KC["SERVICE"]) == "Hermes Agent vault key"
    assert tuple(_lit(_KC["_NOT_A_KEYCHAIN"])) == (
        "keyring.backends.fail",
        "keyring.backends.null",
        "keyrings.alt",
    )
    assert {"os_keyring", "new_ref", "owns", "load_key", "store_key", "delete_key"} <= _all_functions(_KC_TREE)
    assert "KeychainUnavailable" in _classes(_KC_TREE)
    assert "vault-" in _text("agent/vault_keychain.py")

    # Token rotation: verify before persist, masked prompt, into .env.
    assert _lit(_SECRETS["_DEFAULT_TOKEN_ENV"]) == "BWS_ACCESS_TOKEN"
    assert {"cmd_token", "cmd_sync", "cmd_status"} <= _functions(_SECRETS_TREE)
    assert "masked_secret_prompt" in _text("hermes_cli/secrets_cli.py")
    common = _text("hermes_cli/_secrets_common.py")
    assert "if verify is not None and not verify(token):" in common
    assert "save(token_env, token)" in common
    assert "_collect_masked_input" in _functions(_PROMPT_TREE)
    assert "masked_secret_prompt" in _functions(_PROMPT_TREE)
    assert set(_lit(_UTIL["TRUTHY_STRINGS"])) >= {"1", "true", "yes", "on"}

    # The verbatim redaction boundary comes from the same real source gateway_auth uses.
    assert _lit(_ERR["_MIN_KNOWN_SECRET_LEN"]) == 8

    # Reuse, not duplication: the pure cores are already in gateway_auth.rs.
    for symbol in ("pub fn binding_verdict", "pub fn redact_diagnostic", "pub fn is_redacted_value"):
        assert symbol in _GATEWAY_AUTH_TEXT
    assert "pub fn resolve_key" in _SECRET_SCOPE_TEXT
    for prefix in SECRET_PREFIXES:
        assert f'"{prefix}"' in _GATEWAY_AUTH_TEXT

    # SECURITY.md boundaries this core enforces.
    assert "Credential Scoping" in _SECURITY_TEXT
    assert "Profiles are not tenants" in _SECURITY_TEXT
    assert "Credential exfiltration" in _SECURITY_TEXT


_assert_sources()

# Constants are read from the live source, not retyped here.
ENV_SHAPE_RE = re.compile(_lit(_ENV["_ENV_SHAPE_RE"]))
VAULT_KINDS: list[str] = list(_lit(_VAULT["VAULT_KINDS"]))
LOGIN_IDENTIFIER_TYPES: list[str] = list(_lit(_VAULT["LOGIN_IDENTIFIER_TYPES"]))
KEY_STORAGE_TARGETS = ("file", "keychain")  # pinned by the migrate_key assert above
MIN_SECRET_LEN: int = _lit(_ERR["_MIN_KNOWN_SECRET_LEN"])
BARE_MASKS = frozenset(_lit(_CCV["_BARE_MASKS"]))
ELLIPSIS_RE = re.compile(_lit(_CCV["_ELLIPSIS_MASK_RE"]))
STARS_RE = re.compile(_lit(_CCV["_STARS_RE"]))
VAULT_KEY_SERVICE: str = str(_lit(_KC["SERVICE"]))
NOT_A_KEYCHAIN: list[str] = list(_lit(_KC["_NOT_A_KEYCHAIN"]))
DEFAULT_TOKEN_ENV: str = str(_lit(_SECRETS["_DEFAULT_TOKEN_ENV"]))


# ---------------------------------------------------------------------------
# deterministic Python mirror of the Rust decision core
# ---------------------------------------------------------------------------


def is_env_shape(key: str) -> bool:
    return bool(ENV_SHAPE_RE.fullmatch(key))


def is_env_setting(key: str, registered: bool) -> bool:
    """`config_env_routing.is_env_setting_key`, with the registry injected as a fact."""
    return "." not in key and (is_env_shape(key) or registered)


def is_redacted_value(value: str) -> bool:
    """Reused deterministic subset of `config_credential_values.is_redacted_credential_value`,
    matching `gateway_auth.rs::is_redacted_value` (fenced markers stay host-side)."""
    candidate = value.strip().strip("\"'")
    lowered = candidate.lower()
    if lowered in BARE_MASKS or lowered.startswith(("«redacted", "[redacted")):
        return True
    if STARS_RE.fullmatch(candidate):
        return True
    if ELLIPSIS_RE.fullmatch(candidate):
        return True
    return False


def shape_of(repr_value: str) -> str:
    lowered = repr_value.lower()
    if "redacted" in lowered:
        return "marker"
    if "..." in repr_value or "…" in repr_value:
        return "ellipsis"
    return "stars"


def name_decision(f: dict) -> dict:
    name = f["name"].strip()
    if not name:
        return {"verdict": "refused_empty", "env_name": None}
    if f["is_secret"]:
        given = (f.get("env_name") or "").strip() or None
        derived = given or (name if is_env_shape(name) else None)
        if derived:
            return {"verdict": "valid_secret", "env_name": derived}
        return {"verdict": "refused_unknown_secret", "env_name": None}
    if is_env_setting(name, f["registered"]):
        return {"verdict": "valid_setting", "env_name": name.upper()}
    return {"verdict": "valid_setting", "env_name": None}


def value_decision(f: dict) -> dict:
    repr_value = f["repr"].strip()
    if not repr_value:
        return {"verdict": "refused_empty", "mask_shape": "none"}
    if f["env_reference"]:
        return {"verdict": "accepted_env_reference", "mask_shape": "env_reference"}
    if f["fenced_marker"] or is_redacted_value(f["repr"]):
        return {"verdict": "refused_mask", "mask_shape": shape_of(repr_value)}
    if f["non_ascii"]:
        return {"verdict": "accepted_sanitized", "mask_shape": "stars"}
    return {"verdict": "accepted", "mask_shape": "stars"}


def route_decision(name: dict) -> dict:
    verdict = name["verdict"]
    if verdict == "refused_empty":
        return {"destination": "refused", "reason": "empty_name"}
    if verdict == "refused_unknown_secret":
        return {"destination": "refused", "reason": "missing_env_name"}
    if verdict == "valid_secret":
        return {"destination": "dotenv", "reason": "secret_only"}
    if name["env_name"] is not None:
        return {"destination": "dotenv", "reason": "env_setting_shape"}
    return {"destination": "config_yaml", "reason": "config_setting"}


def key_storage_decision(f: dict, availability: dict) -> dict:
    """Vault-key location: keychain (OS credential store), key file (0600) or fail-closed."""
    if not f["is_vault_key"]:
        return {"backend": "not_applicable", "reason": "not_applicable"}
    if availability["keyref_foreign"]:
        return {"backend": "refused", "reason": "foreign_pointer"}
    storage = availability["key_storage"]
    if storage == "keychain":
        if availability["keychain_available"]:
            return {"backend": "keychain", "reason": "keychain_storage"}
        return {"backend": "refused", "reason": "keychain_unavailable"}
    if storage == "file":
        return {"backend": "key_file", "reason": "file_storage"}
    return {"backend": "refused", "reason": "unknown_storage"}


def binding(owner: str, scope: dict) -> str:
    """Reused from gateway_auth: a launch-profile credential never serves a routed secondary."""
    served, launch = scope["served_profile"], scope["launch_profile"]
    if not owner or not served:
        return "unscoped"
    if owner == served:
        return "own"
    if owner in scope["inherited_profiles"]:
        return "inherited"
    if scope["routed"] and owner == launch:
        return "launch_profile_leak"
    return "cross_profile"


def operation_decision(facts: dict, name: dict, value: dict, key: dict, scope_binding: str) -> str:
    if name["verdict"] in ("refused_empty", "refused_unknown_secret"):
        return "denied_unknown_name"
    if scope_binding not in ("own", "inherited"):
        return "denied_cross_profile"
    if key["reason"] == "foreign_pointer":
        return "denied_foreign_pointer"
    if key["backend"] == "refused" and facts["name"]["is_vault_key"]:
        return "denied_keychain_unavailable"
    if facts["operation"] in ("write", "rotate") and value["verdict"] in ("refused_empty", "refused_mask"):
        return "denied_invalid_value"
    if facts["operation"] == "read" and facts["name"]["name"] not in facts["scope"]["available_keys"]:
        return "denied_unknown_key"
    return "allowed"


def persistence_decision(facts: dict, operation: str, key: dict) -> dict:
    if facts["operation"] != "rotate" or operation != "allowed":
        return {"verdict": "not_applicable", "remove_source": False}
    availability = facts["availability"]
    if facts["name"]["is_vault_key"]:
        if not availability["has_key"]:
            return {"verdict": "refused_no_key", "remove_source": False}
        if key["backend"] == "keychain":
            if not availability["destination_proven"]:
                return {"verdict": "write_then_prove", "remove_source": False}
            return {"verdict": "persisted", "remove_source": True}
        return {"verdict": "persisted", "remove_source": False}
    if not availability["verified"]:
        return {"verdict": "refused_unverified", "remove_source": False}
    return {"verdict": "persisted", "remove_source": False}


def redact(f: dict) -> dict:
    """Reused verbatim known-secret pass of `gateway_auth::redact_diagnostic`."""
    secrets = sorted(
        {s.strip() for s in f["known_secrets"] if isinstance(s, str) and len(s.strip()) >= MIN_SECRET_LEN},
        key=lambda s: (-len(s), s),
    )
    text = f["diagnostic"]
    count = 0
    for secret in secrets:
        found = text.count(secret)
        if found:
            text = text.replace(secret, "***")
            count += found
    if count:
        verdict = "redacted"
    elif any(prefix in f["diagnostic"] for prefix in SECRET_PREFIXES):
        verdict = "pattern_pass_required"
    else:
        verdict = "clean"
    return {"verdict": verdict, "redacted_diagnostic": text, "replaced_count": count}


def decide(facts: dict) -> dict:
    """Composed typed verdict; field order matches Rust `SecretStoreVerdict`."""
    name = name_decision(facts["name"])
    value = value_decision(facts["value"])
    route = route_decision(name)
    key_storage = key_storage_decision(facts["name"], facts["availability"])
    scope_binding = binding(facts["scope"]["owner_profile"], facts["scope"])
    operation = operation_decision(facts, name, value, key_storage, scope_binding)
    return {
        "name": name,
        "value": value,
        "route": route,
        "key_storage": key_storage,
        "binding": scope_binding,
        "operation": operation,
        "persistence": persistence_decision(facts, operation, key_storage),
        "redaction": redact(facts["diagnostic"]),
    }


# ---------------------------------------------------------------------------
# deterministic cases
# ---------------------------------------------------------------------------


def name_fact(name: str = "display.skin", is_secret: bool = False, registered: bool = False,
              env_name: str | None = None, is_vault_key: bool = False) -> dict:
    return {
        "name": name,
        "is_secret": is_secret,
        "registered": registered,
        "env_name": env_name,
        "is_vault_key": is_vault_key,
    }


def value_fact(repr_value: str = "", env_reference: bool = False, non_ascii: bool = False,
               fenced_marker: bool = False) -> dict:
    return {
        "repr": repr_value,
        "env_reference": env_reference,
        "non_ascii": non_ascii,
        "fenced_marker": fenced_marker,
    }


def scope_fact(owner: str = "default", served: str = "default", launch: str = "default",
               routed: bool = False, inherited: list[str] | None = None,
               available_keys: list[str] | None = None) -> dict:
    return {
        "owner_profile": owner,
        "served_profile": served,
        "launch_profile": launch,
        "routed": routed,
        "inherited_profiles": list(inherited or []),
        "available_keys": list(available_keys or []),
    }


def availability_fact(keychain_available: bool = False, key_storage: str = "file",
                      keyref_foreign: bool = False, has_key: bool = False,
                      destination_proven: bool = False, verified: bool = False) -> dict:
    return {
        "keychain_available": keychain_available,
        "key_storage": key_storage,
        "keyref_foreign": keyref_foreign,
        "has_key": has_key,
        "destination_proven": destination_proven,
        "verified": verified,
    }


def diagnostic_fact(diagnostic: str = "request failed for model m",
                    known_secrets: list[str] | None = None) -> dict:
    return {"diagnostic": diagnostic, "known_secrets": list(known_secrets or [])}


DEFAULT_FACTS: dict[str, Any] = {
    "name": name_fact(),
    "value": value_fact(),
    "scope": scope_fact(),
    "availability": availability_fact(),
    "diagnostic": diagnostic_fact(),
    "operation": "read",
}


def case(cid: str, **overrides: Any) -> dict:
    facts = copy.deepcopy(DEFAULT_FACTS)
    facts.update(overrides)
    return {"id": cid, "facts": facts, "expected": decide(facts)}


def build_cases() -> list[dict]:
    secret_env = name_fact("client_secret", is_secret=True, env_name="ANTHROPIC_CLIENT_SECRET")
    secret_shape = name_fact("OPENAI_API_KEY", is_secret=True)
    vault_key = name_fact("vault.key", is_vault_key=True)
    return [
        case("empty_fail_closed", name=name_fact(""), scope=scope_fact(owner="", served="")),
        case("non_secret_setting_to_config", operation="write", value=value_fact("default")),
        case("non_secret_upper_snake_to_dotenv", name=name_fact("HERMES_TIMEZONE")),
        case("registered_lowercase_setting", name=name_fact("discord_home_channel", registered=True)),
        case("secret_with_explicit_env_name", name=secret_env),
        case("secret_shape_uses_key_as_env_name", name=secret_shape),
        case("secret_without_env_name_refused", name=name_fact("client_secret", is_secret=True)),
        case("vault_key_to_keychain", name=vault_key, operation="write", value=value_fact("opaque-key"),
             availability=availability_fact(keychain_available=True, key_storage="keychain")),
        case("vault_key_keychain_unavailable", name=vault_key, operation="write",
             value=value_fact("opaque-key"), availability=availability_fact(key_storage="keychain")),
        case("vault_key_to_keyfile", name=vault_key, operation="write", value=value_fact("opaque-key")),
        case("vault_key_unknown_storage", name=vault_key, operation="write",
             value=value_fact("opaque-key"), availability=availability_fact(key_storage="cloud")),
        case("foreign_keychain_pointer_refused", name=vault_key, operation="write",
             value=value_fact("opaque-key"),
             availability=availability_fact(keychain_available=True, key_storage="keychain",
                                            keyref_foreign=True)),
        case("secret_read_in_scope", name=secret_shape, scope=scope_fact(available_keys=["OPENAI_API_KEY"])),
        case("secret_read_unknown_key", name=secret_shape),
        case("cross_profile_read_denied", name=secret_shape,
             scope=scope_fact(owner="beta", served="alpha", available_keys=["OPENAI_API_KEY"])),
        case("launch_profile_leak_denied", name=secret_shape,
             scope=scope_fact(served="alpha", routed=True, available_keys=["OPENAI_API_KEY"])),
        case("inherited_child_read", name=secret_shape,
             scope=scope_fact(owner="parent", served="child", launch="default", routed=True,
                              inherited=["parent"], available_keys=["OPENAI_API_KEY"])),
        case("unscoped_read_denied", name=secret_shape,
             scope=scope_fact(owner="", served="default", available_keys=["OPENAI_API_KEY"])),
        case("write_mask_value_refused", name=secret_env, operation="write", value=value_fact("sk-pro...WXYZ")),
        case("write_stars_mask_refused", name=secret_env, operation="write", value=value_fact("****WXYZ")),
        case("write_bare_marker_refused", name=secret_env, operation="write", value=value_fact("[redacted]")),
        case("write_fenced_marker_refused", name=secret_env, operation="write",
             value=value_fact("****redacted****", fenced_marker=True)),
        case("write_env_reference_accepted", name=secret_env, operation="write",
             value=value_fact("${ANTHROPIC_CLIENT_SECRET}", env_reference=True)),
        case("write_non_ascii_sanitized", name=secret_env, operation="write",
             value=value_fact("sk-ant-OPAQUEé1234", non_ascii=True)),
        case("write_real_secret_accepted", name=secret_env, operation="write",
             value=value_fact("sk-prod-real-key-1234")),
        case("rotate_env_token_verified", name=name_fact(DEFAULT_TOKEN_ENV, is_secret=True),
             operation="rotate", value=value_fact("0.opaque-token"),
             availability=availability_fact(has_key=True, verified=True)),
        case("rotate_env_token_unverified", name=name_fact(DEFAULT_TOKEN_ENV, is_secret=True),
             operation="rotate", value=value_fact("0.opaque-token"),
             availability=availability_fact(has_key=True)),
        case("rotate_vault_key_write_then_prove", name=vault_key, operation="rotate",
             value=value_fact("opaque-key"),
             availability=availability_fact(keychain_available=True, key_storage="keychain", has_key=True)),
        case("rotate_vault_key_proven", name=vault_key, operation="rotate",
             value=value_fact("opaque-key"),
             availability=availability_fact(keychain_available=True, key_storage="keychain",
                                            has_key=True, destination_proven=True)),
        case("rotate_vault_key_no_key", name=vault_key, operation="rotate",
             value=value_fact("opaque-key"),
             availability=availability_fact(keychain_available=True, key_storage="keychain")),
        case("redacts_known_secret",
             diagnostic=diagnostic_fact("Invalid API key sk-ant-OPAQUE12345", ["sk-ant-OPAQUE12345"])),
        case("pattern_prefix_without_known_secret",
             diagnostic=diagnostic_fact("Bearer abcdabcdabcd")),
        case("clean_diagnostic"),
        case("short_secret_not_replaced", diagnostic=diagnostic_fact("retry the request", ["short"])),
        case("multi_secret_sorted_redaction",
             diagnostic=diagnostic_fact("key AAAA1111 and BBBB22223333",
                                        ["AAAA1111", "BBBB22223333"])),
    ]


def build_fixture() -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "constants": {
            "env_shape": ENV_SHAPE_RE.pattern,
            "vault_kinds": VAULT_KINDS,
            "login_identifier_types": LOGIN_IDENTIFIER_TYPES,
            "key_storage_targets": list(KEY_STORAGE_TARGETS),
            "min_known_secret_len": MIN_SECRET_LEN,
            "not_a_keychain": NOT_A_KEYCHAIN,
            "secret_prefixes": list(SECRET_PREFIXES),
            "default_token_env": DEFAULT_TOKEN_ENV,
            "vault_key_service": VAULT_KEY_SERVICE,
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
