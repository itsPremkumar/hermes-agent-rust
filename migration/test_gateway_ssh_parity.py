"""Freshness guard for the native SSH REMOTE-BACKEND fixture.

Re-derives every case from the pinned Python / TS / doc / AGENTS sources through
the generator and compares it byte-for-byte with the committed fixture. The Rust
replay is ``rust/hermes_backend/tests/gateway_ssh_parity.rs``.

The generator reads the sources with :mod:`ast` (Python) and literal source
assertions (TS / Markdown), never imports them, and inlines the pure decisions
over injected facts: target normalization, auth mode, spawn command with the
profile's remote HERMES_HOME, remote-failure classification, credential
fingerprint reuse and reconnect/recovery gates. This guard fails until the
fixture is regenerated if any of those sources change.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_REPO = _HERE.parent
sys.path.insert(0, str(_HERE))
sys.path.insert(0, str(_REPO))

import gen_gateway_ssh_fixtures as gen  # noqa: E402

FIXTURE = _HERE / "fixtures" / "gateway_ssh.json"


def _committed() -> dict:
    return json.loads(FIXTURE.read_text(encoding="utf-8"))


def _cases(data: dict) -> dict[str, dict]:
    return {case["id"]: case for case in data["cases"]}


def _verdict(case: dict) -> dict:
    return case["expected"][case["kind"]]


def test_fixture_matches_pinned_sources() -> None:
    assert _committed() == gen.build_fixture()


def test_case_budget_and_unique_names() -> None:
    data = _committed()
    cases = data["cases"]
    assert 60 <= len(cases) <= 90
    assert len({case["id"] for case in cases}) == len(cases)
    assert {case["kind"] for case in cases} == {
        "target", "auth", "command", "failure", "fingerprint", "recovery",
    }
    assert data["case_kinds"] == [
        "target", "auth", "command", "failure", "fingerprint", "recovery",
    ]
    assert data["schema"] == "hermes-gateway-ssh-v1"
    assert len(data["sources"]) == 14
    consts = data["constants"]
    assert consts["default_ssh_port"] == 22
    assert consts["discover_timeout"] == gen.DISCOVER_TIMEOUT
    assert consts["connect_attempts"] == gen.CONNECT_ATTEMPTS
    assert consts["nofile_soft_limit"] == gen.REMOTE_NOFILE_SOFT_LIMIT
    assert data["failure_kinds"] == list(gen.FAILURE_KINDS)
    assert all({"id", "kind", "facts", "expected"} <= case.keys() for case in cases)
    assert all(set(case["expected"]) == {
        "target", "auth", "command", "failure", "fingerprint", "recovery",
    } for case in cases)


def test_target_normalization_and_injection_refusals() -> None:
    cases = _cases(_committed())
    valid = _verdict(cases["target_valid_user"])
    assert (valid["target"], valid["port"], valid["valid"]) == ("deploy@build.example", 2222, True)
    assert valid["host_args"] == ["-p", "2222", "-i", "~/.ssh/id_ed25519"]
    assert valid["batch_mode"] is True
    assert valid["host_key_policy"] == "accept-new"
    assert valid["forward_bind"] == "127.0.0.1"
    assert _verdict(cases["target_default_port"])["port"] == 22
    assert _verdict(cases["target_port_string"])["port"] == 2222
    assert _verdict(cases["target_valid_ipv6"])["valid"] is True
    assert _verdict(cases["target_ipv6_zoned"])["valid"] is True
    expected_reasons = {
        "target_leading_dash": "host-leading-dash",
        "target_control_char": "host-control-chars",
        "target_whitespace": "host-whitespace",
        "target_comma": "host-comma",
        "target_single_colon": "host-colon",
        "target_bad_port": "port-invalid",
        "target_user_at": "user-whitespace-or-at",
        "target_key_dash": "key-leading-dash",
        "target_empty_host": "host-required",
    }
    for name, reason in expected_reasons.items():
        verdict = _verdict(cases[name])
        assert verdict["valid"] is False and verdict["reason"] == reason, name
    assert _verdict(cases["target_leading_dash"])["host_args"] == []


def test_auth_modes_never_permit_a_password_or_interactive_prompt() -> None:
    cases = _cases(_committed())
    for name in ("auth_ssh_key", "auth_ssh_agent", "auth_cloud_oauth", "auth_remote_token",
                 "auth_remote_explicit_oauth", "auth_remote_status_oauth",
                 "auth_remote_inherit_oauth", "auth_service_session", "auth_unknown_kind"):
        verdict = _verdict(cases[name])
        assert verdict["password_allowed"] is False and verdict["interactive_allowed"] is False, name
    assert _verdict(cases["auth_ssh_key"])["credential"] == "key"
    assert _verdict(cases["auth_ssh_agent"])["credential"] == "agent"
    assert _verdict(cases["auth_cloud_oauth"])["resolved_auth_mode"] == "oauth"
    assert _verdict(cases["auth_remote_token"])["resolved_auth_mode"] == "token"
    assert _verdict(cases["auth_remote_status_oauth"])["resolved_auth_mode"] == "oauth"
    assert _verdict(cases["auth_remote_inherit_oauth"])["resolved_auth_mode"] == "oauth"
    oauth = _verdict(cases["auth_cloud_oauth"])
    assert oauth["fresh_ticket_each_dial"] is True
    assert oauth["reauth_on_confirmed_401_403"] is True
    assert _verdict(cases["auth_service_session"])["start_allowed"] is False
    assert _verdict(cases["auth_unknown_kind"])["credential"] == "none"


def test_command_uses_profile_hermes_home_and_loopback() -> None:
    cases = _cases(_committed())
    verdict = _verdict(cases["command_named_profile"])
    assert verdict["args"] == [
        "--profile", "research", "serve", "--isolated", "--host", "127.0.0.1",
        "--port", "0", "--ssh-session-token-file",
        "~/.hermes/desktop-ssh/0123456789abcdef0123456789abcdef/0011223344556677.token",
        "--ssh-owner-nonce", "0011223344556677",
    ]
    assert verdict["profile_before_serve"] is True
    assert verdict["port_zero"] is True and verdict["isolated"] is True
    assert verdict["update_mutex"] is True
    assert verdict["dev_server_cleared"] is True and verdict["dev_server_forwarded"] is False
    assert verdict["nofile_soft_limit"] == gen.REMOTE_NOFILE_SOFT_LIMIT
    assert verdict["home_expansion"] == '"$HOME"\'/.hermes\''
    normalized = _verdict(cases["command_profile_normalized"])
    assert normalized["profile_arg"] == "research"
    profile_home = _verdict(cases["command_profile_home"])
    assert profile_home["install_root"] == "/home/deploy/.hermes"
    for name, reason in (("command_unsafe_home", "unsafe-remote-home"),
                         ("command_invalid_nonce", "invalid-nonce"),
                         ("command_invalid_ownership", "invalid-ownership-id")):
        verdict = _verdict(cases[name])
        assert verdict["reason"] == reason and verdict["args"] == [], name


def test_remote_failures_are_remote_only_and_ordered() -> None:
    cases = _cases(_committed())
    for case in cases.values():
        if case["kind"] != "failure":
            continue
        verdict = _verdict(case)
        assert verdict["local_spawn_allowed"] is False, case["id"]
        assert verdict["remote_only"] is True, case["id"]
        assert verdict["remedy"] == gen.REMEDIES[verdict["kind"]], case["id"]
        assert verdict["retryable"] == (verdict["kind"] in gen.RETRYABLE), case["id"]
    assert _verdict(cases["failure_host_key_before_auth"])["kind"] == "host-key-changed"
    assert _verdict(cases["failure_signal_death"])["kind"] == "unknown"
    assert _verdict(cases["failure_profile_missing"])["kind"] == "spawn-failed"
    assert _verdict(cases["failure_skew"])["remedy"] == "delete-foreign-record"
    assert _verdict(cases["failure_unknown"])["kind"] == "unknown"


def test_fingerprint_changes_drive_reuse_and_reauth() -> None:
    cases = _cases(_committed())
    ok = _verdict(cases["fp_reuse_ok"])
    assert ok["reuse_allowed"] is True and ok["reuse_proof"] == "authenticated-ok"
    assert ok["fingerprint_changed"] is False
    changed = _verdict(cases["fp_token_changed"])
    assert changed["fingerprint_changed"] is True and changed["reuse_allowed"] is False
    assert changed["reason"] == "token-fingerprint-changed"
    assert _verdict(cases["fp_instance_replaced"])["attach_again"] is True
    oauth = _verdict(cases["fp_oauth_401"])
    assert oauth["reauth_required"] is True and oauth["attach_again"] is False
    assert oauth["reason"] == "auth-expired"
    token = _verdict(cases["fp_token_401"])
    assert token["reauth_required"] is False and token["attach_again"] is True
    assert _verdict(cases["fp_protocol_mismatch"])["reuse_proof"] == "authenticated-stale"
    assert _verdict(cases["fp_runtime_intact_unknown"])["reuse_proof"] == "authenticated-ok"
    assert _verdict(cases["fp_dev_server_set"])["lock_serves_connect"] is False


def test_reconnect_gates_never_start_a_local_backend() -> None:
    cases = _cases(_committed())
    for case in cases.values():
        if case["kind"] != "recovery":
            continue
        verdict = _verdict(case)
        assert verdict["local_spawn_allowed"] is False, case["id"]
        assert verdict["action"] in gen.RECOVERY_ACTIONS, case["id"]
        assert verdict["retries_remaining"] >= 0, case["id"]
    assert _verdict(cases["recovery_probe_first"])["action"] == "use-previous-path"
    assert _verdict(cases["recovery_path_mixed"])["reason"] == "one-path-per-connection"
    assert _verdict(cases["recovery_service_session_start"])["action"] == "attach-only"
    assert _verdict(cases["recovery_service_session_absent"])["action"] == "refuse-start"
    assert all(_verdict(cases[name])["start_allowed"] is False for name in (
        "recovery_service_session_start", "recovery_service_session_absent"))
    assert _verdict(cases["recovery_live"])["action"] == "reuse"
    assert _verdict(cases["recovery_fingerprint_changed"])["action"] == "teardown-and-respawn"
    assert _verdict(cases["recovery_forward_collision"])["retries_remaining"] == 2
    assert _verdict(cases["recovery_probe_indeterminate"])["action"] == "retry-probe"
    assert _verdict(cases["recovery_update_in_progress"])["action"] == "wait-for-update"
    assert _verdict(cases["recovery_foreign_owner"])["action"] == "reap-and-spawn"
    assert _verdict(cases["recovery_exhausted"])["action"] == "fail-closed"


def test_no_case_emits_a_secret() -> None:
    data = _committed()
    # The token value is never a fixture field; only its computed fingerprint may appear.
    raw = json.dumps(data)
    assert "supersecret" not in raw
    assert "Bearer " not in raw
    for case in data["cases"]:
        expected = json.dumps(case["expected"])
        assert "<ticket>" not in expected
        assert "hermes-gateway-ticket." not in expected


if __name__ == "__main__":
    import pytest

    raise SystemExit(pytest.main([__file__, "-v"]))
