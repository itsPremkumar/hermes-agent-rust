"""Record the pure PROVIDER AUTH / CREDENTIAL ROTATION / SECRET SCOPE decision core.

This generator is **stdlib-only** and reads the real Python sources with :mod:`ast`:
every constant the mirror uses is *extracted from the live source* (not retyped),
and an assert block pins the literals/branches the Rust core ports. A drift in
`agent/credential_pool.py`, `agent/credential_pool_errors.py`,
`hermes_cli/config_env_routing.py`, `hermes_cli/config_credential_values.py` or
`agent/secret_scope.py` that changes any of those facts fails generation loudly
instead of silently re-recording a stale model.

On top of the ast-pinned constants, `python_mirror()` is a deterministic,
side-effect-free Python re-implementation of the Rust decision core. No project
module is imported: no env, filesystem, clock, store, socket, config or secret
value is read. All "secrets" in the fixture are opaque placeholder strings, and
no verdict ever carries a token value.

Pinned real Python facts (ast-extracted, asserted):

* `agent/credential_pool.py` — auth types, strategies, TTL ladder, terminal
  reasons, `credential_persist_failed`, `redact_error_text`'s `***` boundary.
* `agent/credential_pool_errors.py` — `_MIN_KNOWN_SECRET_LEN`.
* `hermes_cli/config_env_routing.py` — the bare `UPPER_SNAKE` env-shape rule.
* `hermes_cli/config_credential_values.py` — the display-mask shapes.
* `agent/secret_scope.py` — the fail-closed secret read / routed-profile predicate.
* `hermes_cli/AGENTS.md` — `.env = SECRETS ONLY`.

The Rust replay is `rust/hermes_backend/src/gateway_auth.rs` +
`rust/hermes_backend/tests/gateway_auth_parity.rs`; the freshness guard is
`migration/test_gateway_auth_parity.py`.

Run with any Python 3.11+:
    python migration/gen_gateway_auth_fixtures.py
"""

from __future__ import annotations

import ast
import json
import re
from pathlib import Path
from typing import Any

_REPO = Path(__file__).resolve().parents[1]
OUT = _REPO / "migration" / "fixtures" / "gateway_auth.json"

SCHEMA = "hermes-gateway-auth-v1"
SOURCE = [
    "agent/credential_pool.py::_normalize_pool_auth_type / _exhausted_ttl / get_pool_strategy",
    "agent/credential_pool_errors.py::redact_error_text",
    "hermes_cli/config_env_routing.py::is_env_setting_key",
    "hermes_cli/config_credential_values.py::is_redacted_credential_value",
    "agent/secret_scope.py::get_secret / serves_routed_profile",
    "rust/hermes_providers/src/credentials.rs (existing pure core; reused, not duplicated)",
]
PARTIAL = (
    "no env/fs/clock/store/socket/network/config/secret reads; secret values are opaque "
    "placeholders; the full regex pattern redactor and the _GLOBAL_ENV_*/home-pinning layers "
    "stay Python-owned; random selection is driven by an injected index, no RNG in Rust"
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


def _lit(node: ast.AST | None) -> Any:
    """Evaluate a top-level literal, incl. `frozenset({...})` and `re.compile(r"...")`."""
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
    # Small integer arithmetic (`5 * 60`, `24 * 60 * 60`) in constant declarations.
    if isinstance(node, ast.BinOp):
        left, right = _lit(node.left), _lit(node.right)
        if isinstance(left, (int, float)) and isinstance(right, (int, float)):
            if isinstance(node.op, ast.Mult):
                return left * right
            if isinstance(node.op, ast.Add):
                return left + right
            if isinstance(node.op, ast.Sub):
                return left - right
            if isinstance(node.op, ast.Div):
                return left / right
    try:
        return ast.literal_eval(node)
    except (ValueError, TypeError, SyntaxError):
        return None


_CP = _assignments(_parse("agent/credential_pool.py"))
_CERR = _assignments(_parse("agent/credential_pool_errors.py"))
_CCV = _assignments(_parse("hermes_cli/config_credential_values.py"))
_CENV = _assignments(_parse("hermes_cli/config_env_routing.py"))
_CP_TREE = _parse("agent/credential_pool.py")
_ERR_TREE = _parse("agent/credential_pool_errors.py")
_ENV_TREE = _parse("hermes_cli/config_env_routing.py")
_CCV_TREE = _parse("hermes_cli/config_credential_values.py")
_SS_TREE = _parse("agent/secret_scope.py")


def _assert_sources() -> None:
    """Fail loudly if any pinned source fact the mirror/Rust core relies on drifts."""
    cp = {name: _lit(node) for name, node in _CP.items()}
    assert cp["AUTH_TYPE_OAUTH"] == "oauth"
    assert cp["AUTH_TYPE_API_KEY"] == "api_key"
    assert cp["STATUS_OK"] == "ok"
    assert cp["STATUS_EXHAUSTED"] == "exhausted"
    assert cp["STATUS_DEAD"] == "dead"
    assert cp["STRATEGY_FILL_FIRST"] == "fill_first"
    assert cp["STRATEGY_ROUND_ROBIN"] == "round_robin"
    assert cp["STRATEGY_RANDOM"] == "random"
    assert cp["STRATEGY_LEAST_USED"] == "least_used"
    # The source set is built from named constants, not string literals.
    assert {cp[n.id] for n in _CP["SUPPORTED_POOL_STRATEGIES"].elts if isinstance(n, ast.Name)} == {
        "fill_first",
        "round_robin",
        "random",
        "least_used",
    }
    assert cp["EXHAUSTED_TTL_401_SECONDS"] == 300
    assert cp["EXHAUSTED_TTL_429_SECONDS"] == 3600
    assert cp["EXHAUSTED_TTL_DEFAULT_SECONDS"] == 3600
    assert cp["EXHAUSTED_TTL_SOLE_CREDENTIAL_SECONDS"] == 60
    assert cp["FAILURE_REASON_BILLING"] == "billing"
    assert cp["FAILURE_REASON_BILLING_UNVERIFIED"] == "billing_unverified"
    assert cp["CREDENTIAL_PERSIST_FAILED_REASON"] == "credential_persist_failed"
    assert {
        "token_invalidated",
        "token_revoked",
        "invalid_token",
        "invalid_grant",
        "unauthorized_client",
        "refresh_token_reused",
    } <= cp["_TERMINAL_AUTH_REASONS"]
    assert "sk-ant-oat" in _text("agent/credential_pool.py")

    assert _lit(_CERR["_MIN_KNOWN_SECRET_LEN"]) == 8
    assert "redact_error_text" in _functions(_ERR_TREE)
    assert '"***"' in _text("agent/credential_pool_errors.py")

    assert _lit(_CENV["_ENV_SHAPE_RE"]) == r"^[A-Z][A-Z0-9_]*$"
    assert "is_env_setting_key" in _functions(_ENV_TREE)

    cv = {name: _lit(node) for name, node in _CCV.items()}
    assert cv["_BARE_MASKS"] >= {"[redacted]", "<redacted>", "(redacted)", "redacted"}
    assert cv["_ELLIPSIS_MASK_RE"] == r"\S{0,8}(?:\.\.\.|…)(?:\S{4})?"
    assert cv["_STARS_RE"] == r"\*{3,}\S{0,4}"
    assert "is_redacted_credential_value" in _functions(_CCV_TREE)

    ss_funcs = _functions(_SS_TREE)
    assert {"get_secret", "serves_routed_profile", "set_secret_scope"} <= ss_funcs
    assert "UnscopedSecretError" in _classes(_SS_TREE)

    assert ".env = SECRETS ONLY" in _text("hermes_cli/AGENTS.md")

    creds = _text("rust/hermes_providers/src/credentials.rs")
    assert "pub fn normalize_pool_auth_type" in creds
    assert "pub fn pool_strategy" in creds
    assert "pub fn exhausted_ttl" in creds


_assert_sources()

# Constants are read from the live source, not retyped here.
AUTH_OAUTH: str = _lit(_CP["AUTH_TYPE_OAUTH"])
AUTH_API_KEY: str = _lit(_CP["AUTH_TYPE_API_KEY"])
STATUS_DEAD: str = _lit(_CP["STATUS_DEAD"])
STATUS_EXHAUSTED: str = _lit(_CP["STATUS_EXHAUSTED"])
STRATEGIES: set[str] = {
    _lit(_CP[n.id]) for n in _CP["SUPPORTED_POOL_STRATEGIES"].elts if isinstance(n, ast.Name)
}
FILL_FIRST: str = _lit(_CP["STRATEGY_FILL_FIRST"])
TTL_401: int = _lit(_CP["EXHAUSTED_TTL_401_SECONDS"])
TTL_429: int = _lit(_CP["EXHAUSTED_TTL_429_SECONDS"])
TTL_DEFAULT: int = _lit(_CP["EXHAUSTED_TTL_DEFAULT_SECONDS"])
TTL_SOLE: int = _lit(_CP["EXHAUSTED_TTL_SOLE_CREDENTIAL_SECONDS"])
BILLING: str = _lit(_CP["FAILURE_REASON_BILLING"])
BILLING_UNVERIFIED: str = _lit(_CP["FAILURE_REASON_BILLING_UNVERIFIED"])
PERSIST_FAILED: str = _lit(_CP["CREDENTIAL_PERSIST_FAILED_REASON"])
TERMINAL: set[str] = set(_lit(_CP["_TERMINAL_AUTH_REASONS"])) | {PERSIST_FAILED}
MIN_SECRET_LEN: int = _lit(_CERR["_MIN_KNOWN_SECRET_LEN"])
ENV_SHAPE_RE = re.compile(_lit(_CENV["_ENV_SHAPE_RE"]))

OAT_PREFIX = "sk-ant-oat"  # asserted present in the real normalize function's source
SECRET_PREFIXES = ("sk-", "xox", "ghp_", "Bearer ")
BARE_MASKS = frozenset(_lit(_CCV["_BARE_MASKS"]))
ELLIPSIS_RE = re.compile(_lit(_CCV["_ELLIPSIS_MASK_RE"]))
STARS_RE = re.compile(_lit(_CCV["_STARS_RE"]))


# ---------------------------------------------------------------------------
# deterministic Python mirror of the Rust decision core
# ---------------------------------------------------------------------------


def normalize_auth_type(provider: str, token_prefix: str, explicit: str | None) -> str:
    """`_normalize_pool_auth_type` (delegated to `credentials.rs::normalize_pool_auth_type`)."""
    if provider == "anthropic" and token_prefix.startswith(OAT_PREFIX):
        return AUTH_OAUTH
    return explicit or AUTH_API_KEY


def pool_strategy(config: Any, provider: str) -> str:
    """Pure mirror of `get_pool_strategy` (config injected, no `_load_config_safe`)."""
    strategies = config.get("credential_pool_strategies") if isinstance(config, dict) else None
    raw = strategies.get(provider, "") if isinstance(strategies, dict) else ""
    strategy = str(raw or "").strip().lower()
    return strategy if strategy in STRATEGIES else FILL_FIRST


def exhausted_ttl(error_code: int | None, sole: bool, reason: str | None) -> int:
    """`_exhausted_ttl` / `credentials.rs::exhausted_ttl`."""
    if error_code == 401:
        return TTL_401
    base = TTL_429 if error_code == 429 else TTL_DEFAULT
    if reason == BILLING_UNVERIFIED and error_code != 402:
        return min(base, TTL_SOLE)
    is_billing = error_code == 402 or reason == BILLING
    return min(base, TTL_SOLE) if sole and not is_billing else base


def rotation(fact: dict | None, facts: dict) -> tuple[dict, bool]:
    """Return `(RotationDecision, selectable)`; selectable excludes expired/invalid secrets."""
    if fact is None:
        return {"verdict": "absent", "eligible": False, "ttl_seconds": 0}, False
    ttl = exhausted_ttl(fact.get("error_code"), facts["sole_credential"], fact.get("failure_reason"))
    reason = fact.get("failure_reason")
    if not fact["valid"]:
        verdict = "invalid"
    elif fact["status"] == STATUS_DEAD or reason in TERMINAL:
        verdict = "dead_terminal"
    elif fact["status"] == STATUS_EXHAUSTED and (fact.get("exhausted_until") or 0) > facts["now_seconds"]:
        verdict = "cooling_down"
    elif fact.get("expires_at") is not None and fact["expires_at"] <= facts["now_seconds"]:
        verdict = "expired"
    elif fact["stale"]:
        verdict = "refresh_due"
    elif fact["status"] == STATUS_EXHAUSTED:
        verdict = "expired"
    else:
        verdict = "healthy"
    decision = {
        "verdict": verdict,
        "eligible": verdict in ("expired", "refresh_due"),
        "ttl_seconds": ttl,
    }
    return decision, verdict in ("healthy", "refresh_due")


def binding(owner: str, scope: dict) -> str:
    """Profile-scope binding; a launch-profile credential never serves a routed secondary."""
    served = scope["served_profile"]
    launch = scope["launch_profile"]
    if not owner or not served:
        return "unscoped"
    if owner == served:
        return "own"
    if owner in scope["inherited_profiles"]:
        return "inherited"
    if scope["routed"] and owner == launch:
        return "launch_profile_leak"
    return "cross_profile"


def env_route(fact: dict) -> dict:
    """Secret names go to `.env` only; non-secret dotted settings go to config.yaml."""
    key = fact["key"]
    is_secret = fact["is_secret"]
    name = fact.get("env_name") or (key if ENV_SHAPE_RE.fullmatch(key) else None)
    if is_secret:
        if name is None:
            return {"destination": "refused", "reason": "missing_env_name", "env_name": None}
        return {"destination": "dotenv", "reason": "secret_only", "env_name": name}
    if ENV_SHAPE_RE.fullmatch(key):
        # Real `config_env_routing.is_env_setting_key`: a bare UPPER_SNAKE setting is an
        # env-var setting. It is NOT a secret — `.env = SECRETS ONLY` is enforced in the
        # other direction: a secret is never written into config.yaml.
        return {"destination": "dotenv", "reason": "env_setting_shape", "env_name": key}
    return {"destination": "config_yaml", "reason": "config_setting", "env_name": None}


def redact(fact: dict) -> dict:
    """Deterministic known-secret pass of `redact_error_text` (pattern pass stays host-side)."""
    secrets = sorted(
        {s.strip() for s in fact["known_secrets"] if isinstance(s, str) and len(s.strip()) >= MIN_SECRET_LEN},
        key=lambda s: (-len(s), s),
    )
    text = fact["diagnostic"]
    count = 0
    for secret in secrets:
        found = text.count(secret)
        if found:
            text = text.replace(secret, "***")
            count += found
    if count:
        verdict = "redacted"
    elif any(prefix in fact["diagnostic"] for prefix in SECRET_PREFIXES):
        verdict = "pattern_pass_required"
    else:
        verdict = "clean"
    return {"verdict": verdict, "redacted_diagnostic": text, "replaced_count": count}


def is_redacted_value(value: str) -> bool:
    """Mirror of the deterministic subset of `is_redacted_credential_value`."""
    candidate = value.strip().strip("\"'")
    lowered = candidate.lower()
    if lowered in BARE_MASKS or lowered.startswith(("«redacted", "[redacted")):
        return True
    if STARS_RE.fullmatch(candidate):
        return True
    if ELLIPSIS_RE.fullmatch(candidate):
        return True
    return False


def select(facts: dict) -> dict:
    """Strategy pick over selectable, in-scope candidates; fail closed otherwise."""
    strategy = pool_strategy(facts["strategy_config"], facts["provider"])
    considered: list[dict] = []
    denied: list[str] = []
    invalid: list[str] = []
    for candidate in sorted(facts["candidates"], key=lambda c: (c["priority"], c["id"])):
        rotation_decision, selectable = rotation(candidate, facts)
        del rotation_decision
        if candidate["valid"] and selectable:
            if binding(candidate["owner_profile"], facts["scope"]) in ("own", "inherited"):
                considered.append(candidate)
            else:
                denied.append(candidate["id"])
        elif not candidate["valid"]:
            invalid.append(candidate["id"])

    if considered:
        if strategy == "least_used":
            chosen = min(considered, key=lambda c: (c["request_count"], c["priority"], c["id"]))
        elif strategy == "random":
            index = facts["random_pick_index"] or 0
            chosen = considered[index % len(considered)]
        else:  # fill_first / round_robin: `_strategy_pick` returns `available[0]`
            chosen = considered[0]
        return {
            "verdict": "selected",
            "selected_id": chosen["id"],
            "auth_type": normalize_auth_type(
                chosen["provider"], chosen["token_prefix"], chosen["auth_type"]
            ),
            "strategy": strategy,
            "considered": sorted(c["id"] for c in considered),
            "denied": sorted(denied),
        }

    verdict = "no_usable_credential"
    if denied:
        verdict = "scope_denied"
    elif invalid:
        verdict = "invalid_credential"
    return {
        "verdict": verdict,
        "selected_id": None,
        "auth_type": "",
        "strategy": strategy,
        "considered": [],
        "denied": sorted(denied),
    }


def decide(facts: dict) -> dict:
    """Composed typed verdict; field order matches Rust `GatewayAuthVerdict`."""
    selection = select(facts)
    rotation_decision, _ = rotation(facts["target"], facts)
    return {
        "selection": selection,
        "rotation": rotation_decision,
        "binding": binding(
            facts["target"]["owner_profile"] if facts["target"] else "", facts["scope"]
        ),
        "env_route": env_route(facts["env"]),
        "redaction": redact(facts["diagnostic"]),
    }


# ---------------------------------------------------------------------------
# deterministic cases
# ---------------------------------------------------------------------------


def cred(cid: str, **overrides: Any) -> dict:
    row = {
        "id": cid,
        "provider": "openai",
        "token_prefix": "",
        "auth_type": None,
        "priority": 0,
        "request_count": 0,
        "status": "ok",
        "error_code": None,
        "failure_reason": None,
        "exhausted_until": None,
        "expires_at": None,
        "owner_profile": "default",
        "valid": True,
        "stale": False,
    }
    row.update(overrides)
    return row


def scope(served: str = "default", launch: str = "default", routed: bool = False,
          inherited: list[str] | None = None) -> dict:
    return {
        "served_profile": served,
        "launch_profile": launch,
        "routed": routed,
        "inherited_profiles": list(inherited or []),
    }


DEFAULT_FACTS: dict[str, Any] = {
    "provider": "openai",
    "strategy_config": None,
    "candidates": [],
    "scope": scope(),
    "now_seconds": 1_800_000_000,
    "random_pick_index": None,
    "sole_credential": False,
    "target": None,
    "env": {"key": "display.skin", "is_secret": False, "env_name": None},
    "diagnostic": {"diagnostic": "request failed for model m", "known_secrets": []},
}


def case(cid: str, **overrides: Any) -> dict:
    facts = dict(DEFAULT_FACTS)
    facts.update(overrides)
    return {"id": cid, "facts": facts, "expected": decide(facts)}


def build_cases() -> list[dict]:
    two = [cred("a", priority=0), cred("b", priority=5)]
    routed_scope = scope(served="alpha", launch="default", routed=True)
    return [
        case("empty_fail_closed"),
        case("fill_first_two_valid", candidates=two, target=two[0]),
        case(
            "round_robin_uses_priority_order",
            strategy_config={"credential_pool_strategies": {"openai": "round_robin"}},
            candidates=two,
            target=two[0],
        ),
        case(
            "least_used_pick",
            strategy_config={"credential_pool_strategies": {"openai": "least_used"}},
            candidates=[cred("a", priority=0, request_count=9), cred("b", priority=5, request_count=1)],
            target=cred("b", request_count=1),
        ),
        case(
            "random_index_pick",
            strategy_config={"credential_pool_strategies": {"openai": "random"}},
            candidates=two,
            random_pick_index=1,
            target=two[1],
        ),
        case(
            "unknown_strategy_falls_back",
            strategy_config={"credential_pool_strategies": {"openai": "BOGUS"}},
            candidates=two,
            target=two[0],
        ),
        case(
            "anthropic_oat_is_oauth",
            candidates=[cred("oat", provider="anthropic", token_prefix=OAT_PREFIX)],
            target=cred("oat", provider="anthropic", token_prefix=OAT_PREFIX),
        ),
        case(
            "explicit_auth_type_kept",
            candidates=[cred("oauth-row", auth_type="oauth-device")],
            target=cred("oauth-row", auth_type="oauth-device"),
        ),
        case(
            "cooling_down_excluded",
            candidates=[cred("bench", status=STATUS_EXHAUSTED, error_code=429,
                             exhausted_until=1_800_000_600)],
            target=cred("bench", status=STATUS_EXHAUSTED, error_code=429,
                        exhausted_until=1_800_000_600),
        ),
        case(
            "cooldown_elapsed_selectable",
            candidates=[cred("back", status=STATUS_EXHAUSTED, error_code=401,
                             exhausted_until=1_799_999_999)],
            target=cred("back", status=STATUS_EXHAUSTED, error_code=401,
                        exhausted_until=1_799_999_999),
        ),
        case(
            "expired_token_not_selected",
            candidates=[cred("stale-jwt", expires_at=1_799_999_999)],
            target=cred("stale-jwt", expires_at=1_799_999_999),
        ),
        case(
            "stale_refresh_due_selectable",
            candidates=[cred("stale", stale=True)],
            target=cred("stale", stale=True),
        ),
        case(
            "dead_and_terminal_filtered",
            candidates=[
                cred("dead", status=STATUS_DEAD),
                cred("revoked", failure_reason="token_revoked"),
            ],
            target=cred("dead", status=STATUS_DEAD),
        ),
        case(
            "invalid_only_fail_closed",
            candidates=[cred("bad", valid=False)],
            target=cred("bad", valid=False),
        ),
        case(
            "launch_profile_leak_denied",
            scope=routed_scope,
            candidates=[cred("launch", owner_profile="default")],
            target=cred("launch", owner_profile="default"),
        ),
        case(
            "routed_secondary_own_credential",
            scope=routed_scope,
            candidates=[cred("own", owner_profile="alpha")],
            target=cred("own", owner_profile="alpha"),
        ),
        case(
            "inherited_child_selected",
            scope=scope(served="child", launch="default", routed=True, inherited=["parent"]),
            candidates=[cred("inherited", owner_profile="parent")],
            target=cred("inherited", owner_profile="parent"),
        ),
        case(
            "cross_profile_denied",
            scope=scope(served="alpha", launch="default"),
            candidates=[cred("foreign", owner_profile="beta")],
            target=cred("foreign", owner_profile="beta"),
        ),
        case(
            "unscoped_empty_owner",
            candidates=[cred("nobody", owner_profile="")],
            target=cred("nobody", owner_profile=""),
        ),
        case(
            "terminal_reason_rotation",
            target=cred("revoked", failure_reason="token_revoked"),
        ),
        case(
            "persist_failed_rotation",
            target=cred("spent", failure_reason=PERSIST_FAILED),
        ),
        case("healthy_rotation", target=cred("good")),
        case(
            "billing_ttl_full_bench",
            sole_credential=True,
            target=cred("billed", error_code=402, failure_reason=BILLING),
        ),
        case(
            "secret_with_explicit_env_name",
            env={"key": "client_secret", "is_secret": True,
                 "env_name": "ANTHROPIC_CLIENT_SECRET"},
        ),
        case(
            "secret_without_env_name_refused",
            env={"key": "client_secret", "is_secret": True, "env_name": None},
        ),
        case(
            "secret_shape_uses_key_as_env_name",
            env={"key": "OPENAI_API_KEY", "is_secret": True, "env_name": None},
        ),
        case("non_secret_upper_snake", env={"key": "HERMES_TIMEZONE", "is_secret": False, "env_name": None}),
        case("non_secret_dotted", env={"key": "display.skin", "is_secret": False, "env_name": None}),
        case(
            "redacts_known_secret",
            diagnostic={"diagnostic": "Invalid API key sk-ant-OPAQUE12345", "known_secrets": ["sk-ant-OPAQUE12345"]},
        ),
        case(
            "pattern_prefix_without_known_secret",
            diagnostic={"diagnostic": "Bearer abcdabcdabcd", "known_secrets": []},
        ),
        case("clean_diagnostic", diagnostic={"diagnostic": "retry the request", "known_secrets": []}),
        case(
            "short_secret_not_replaced",
            diagnostic={"diagnostic": "retry the request", "known_secrets": ["short"]},
        ),
    ]


def build_fixture() -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "partial": PARTIAL,
        "source": SOURCE,
        "constants": {
            "auth_oauth": AUTH_OAUTH,
            "auth_api_key": AUTH_API_KEY,
            "status_dead": STATUS_DEAD,
            "status_exhausted": STATUS_EXHAUSTED,
            "strategies": sorted(STRATEGIES),
            "ttl_401": TTL_401,
            "ttl_429": TTL_429,
            "ttl_default": TTL_DEFAULT,
            "ttl_sole": TTL_SOLE,
            "terminal_reasons": sorted(TERMINAL),
            "min_known_secret_len": MIN_SECRET_LEN,
            "env_shape": ENV_SHAPE_RE.pattern,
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
