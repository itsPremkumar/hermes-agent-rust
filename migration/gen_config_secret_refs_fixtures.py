"""Record deterministic F1 config-secret-refs PURE-helper cases from pinned Python.

Source of truth (every expected value below comes from a real call into
``hermes_cli/config_secret_refs.py``, plus the two pure helpers it imports from
``hermes_cli/config.py``):

* ``_env_slug`` / ``aux_api_key_env`` / ``_canonical_endpoint`` /
  ``endpoint_identity`` / ``endpoint_api_key_env`` / ``provider_name_key_env`` /
  ``dashboard_endpoint_key_env`` — deterministic name derivation. ``_digest`` is
  SHA-256 of UTF-8 bytes, truncated to 8 upper hex chars; no dependency is added
  on the Rust side (a self-contained SHA-256, already used by sibling crates, is
  ported alongside).
* ``is_env_reference`` / ``_credential_blocks`` / ``_block_base_url`` /
  ``env_reference_owners`` — raw-config reference detection over injected config.
* ``_greedy_literal_match`` / ``_literal_path`` / ``_config_block`` /
  ``_custom_provider_entry_key_env`` / ``config_path_api_key_env`` — the
  path → ``.env`` name classification used by ``hermes config set``.
* ``secret_ref_for`` — its pure gate/result, with the two impure seams
  (``refs_supported`` and ``store_secret``) replaced by in-memory fakes. No file,
  process env, clock, network or real secret is touched.

Deliberately out of scope (all read/write ``.env`` or ``config.yaml``):
``store_secret``, ``config_set_secret_value``, ``secret_key_env_for``,
``env_still_referenced``, ``other_endpoint_reads``, ``_refuse_cross_endpoint_overwrite``,
``known_endpoint_key_env``, ``shared_endpoint_key_envs``, ``repoint_endpoint_key_env``,
``masked_display_value``. Fixture values are obvious placeholders, never credentials.
"""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import patch

import hermes_cli.config_secret_refs as csr

OUT = Path(__file__).resolve().parent / "fixtures" / "config_secret_refs.json"

# Placeholder only — these strings are not, and never were, secrets.
FAKE = "FAKE-KEY-DO-NOT-USE"


def case(kind: str, expected, **fields) -> dict:
    return {"kind": kind, **fields, "expected": expected}


def fake_store(env_name: str, value: str, base_url: str = "", own_provider=None) -> str:
    return f"${{{env_name}}}"


def verdict_case(parts: list[str], cfg: dict, value, env_name: str, refs_supported: bool = True) -> dict:
    with (
        patch.object(csr, "refs_supported", lambda: refs_supported),
        patch.object(csr, "store_secret", fake_store),
    ):
        stored = csr.secret_ref_for(env_name, value, csr._block_base_url(csr._config_block(parts, cfg)))
    block = csr._config_block(parts, cfg)
    base = csr._block_base_url(block)
    expected = {
        "path_env_name": csr.config_path_api_key_env(parts, cfg),
        "value_is_env_reference": csr.is_env_reference(value),
        "owner_count": len(csr.env_reference_owners(cfg, env_name)),
        "block_base_url": base,
        "canonical_endpoint": csr._canonical_endpoint(base),
        "stored_value": stored,
        "would_store_reference": stored != value,
    }
    return case(
        "secret_ref_verdict",
        expected,
        key_path=list(parts),
        value=value,
        config=cfg,
        env_name=env_name,
        refs_supported=refs_supported,
    )


def main() -> None:
    cases: list[dict] = []

    # Name derivation (`_env_slug` is exercised transitively by the provider-name cases).
    cases.append(case("aux_api_key_env", csr.aux_api_key_env("delegation"), task="delegation"))
    cases.append(case("aux_api_key_env", csr.aux_api_key_env("vision"), task="vision"))
    cases.append(case("aux_api_key_env", csr.aux_api_key_env("My_Task"), task="My_Task"))

    # Endpoint identity — the hash keeps "my-host.com" / "my.host.com" apart.
    cases.append(case("endpoint_identity", csr.endpoint_identity("https://my-host.com/v1"), base_url="https://my-host.com/v1"))
    cases.append(case("endpoint_identity", csr.endpoint_identity("http://a.com:8443/"), base_url="http://a.com:8443/"))
    cases.append(case("endpoint_api_key_env", csr.endpoint_api_key_env("https://my-host.com/v1"), base_url="https://my-host.com/v1"))
    cases.append(case("endpoint_api_key_env", csr.endpoint_api_key_env(""), base_url=""))

    # Provider names and the dashboard's keep-existing-Hermes-name rule.
    cases.append(case("provider_name_key_env", csr.provider_name_key_env("my.host"), name="my.host"))
    cases.append(case("dashboard_endpoint_key_env", csr.dashboard_endpoint_key_env({"key_env": "OPENAI_API_KEY"}, "my.host"), entry={"key_env": "OPENAI_API_KEY"}, endpoint_id="my.host"))

    # Reference detection — includes a non-string and a whitespace-padded ref.
    cases.append(case("is_env_reference", csr.is_env_reference("${HERMES_MODEL_API_KEY}"), value="${HERMES_MODEL_API_KEY}"))
    cases.append(case("is_env_reference", csr.is_env_reference("  ${X}  "), value="  ${X}  "))
    cases.append(case("is_env_reference", csr.is_env_reference(FAKE), value=FAKE))
    cases.append(case("is_env_reference", csr.is_env_reference(42), value=42))

    # Path → .env-name classification (the pure seam of `hermes config set`).
    model_cfg = {"model": {"base_url": "https://api.example.com/v1", "api_key": "${HERMES_MODEL_API_KEY}"}}
    delegation_cfg = {"delegation": {"api_key": "${HERMES_DELEGATION_API_KEY}"}}
    aux_cfg = {"auxiliary": {"vision": {"api_key": "${AUXILIARY_VISION_API_KEY}"}}}
    providers_cfg = {"providers": {"lab.example": {"base_url": "https://lab.example/v1/", "api_key": "${HERMES_PROVIDER_LAB_EXAMPLE_API_KEY}"}}}
    custom_cfg = {"custom_providers": [
        {"name": "first", "base_url": "https://my-host.com/v1", "api_key": "${HERMES_CUSTOM_MY_HOST_API_KEY}"},
        {"name": "second", "api_key": "${HERMES_PROVIDER_SECOND_API_KEY}"},
    ]}

    path_cases = [
        (["model", "api_key"], model_cfg),
        (["delegation", "api_key"], delegation_cfg),
        (["auxiliary", "vision", "api_key"], aux_cfg),
        (["providers", "lab.example", "api_key"], providers_cfg),
        (["custom_providers", "0", "api_key"], custom_cfg),
        (["custom_providers", "1", "api_key"], custom_cfg),
        (["unknown", "api_key"], model_cfg),
    ]
    for parts, cfg in path_cases:
        cases.append(
            case(
                "config_path_api_key_env",
                csr.config_path_api_key_env(parts, cfg),
                key_path=list(parts),
                config=cfg,
            )
        )

    # Owners of a raw env name: `api_key: ${NAME}`, `key_env` and `api_key_env`.
    owners_cfg = {
        "model": {"api_key": "${HERMES_MODEL_API_KEY}"},
        "providers": {"openai": {"base_url": "https://api.example.com/v1", "key_env": "HERMES_MODEL_API_KEY"}},
        "custom_providers": [{"api_key_env": "HERMES_MODEL_API_KEY"}],
    }
    cases.append(case("env_reference_owners", len(csr.env_reference_owners(owners_cfg, "HERMES_MODEL_API_KEY")), config=owners_cfg, env_name="HERMES_MODEL_API_KEY"))
    cases.append(case("env_reference_owners", len(csr.env_reference_owners(owners_cfg, "UNUSED_API_KEY")), config=owners_cfg, env_name="UNUSED_API_KEY"))

    # Composed verdicts: literal → `${NAME}`, existing ref and unsupported backend.
    cases.append(verdict_case(["model", "api_key"], model_cfg, FAKE, csr.model_api_key_env()))
    cases.append(verdict_case(["providers", "lab.example", "api_key"], providers_cfg, "${HERMES_PROVIDER_LAB_EXAMPLE_API_KEY}", csr.provider_name_key_env("lab.example")))
    cases.append(verdict_case(["model", "api_key"], model_cfg, FAKE, csr.model_api_key_env(), refs_supported=False))

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps({"cases": cases}, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
