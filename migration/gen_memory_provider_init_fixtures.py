"""Record deterministic F4 memory-provider-init PURE decisions from pinned Python.

`agent/agent_init_memory_provider.py` has exactly six real defs (found by grep, no invented
helpers): `_unavailable_warning_key` (:21-26), `_warn_once` (:29-37),
`_warn_memory_provider_unavailable` (:40-54), `resolve_memory_provider` (:57-89),
`_stored_transcript_kwargs` (:92-109) and `_memory_provider_init_kwargs` (:112-156).

`_memory_provider_init_kwargs`'s pure kwargs slice is ALREADY ported in
`rust/hermes_core/src/agent_init_params.rs::memory_provider_kwargs`, so this generator does NOT
re-record it. It drives the OTHER five real defs. Every collaborator that would touch a plugin
import, the filesystem, home/env, config, a session store, a provider's own probe, a logger or a
user sink is patched with a literal stub; the observed verdict is recorded. No real plugin import,
filesystem, clock, environment, network, LLM, secret or user sink read occurs.

There is no Python helper named `warn_once_decision` / `resolve_memory_provider_verdict`: the Rust
names are decision cores of the real functions above, inlined with the same branch order (no
invented rule). The Rust replay is `rust/hermes_core/tests/memory_provider_init_parity.rs`.

Run with the pinned test python:
    <test python> migration/gen_memory_provider_init_fixtures.py
"""

from __future__ import annotations

import json
import sys
from contextlib import contextmanager
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import hermes_constants as hc  # noqa: E402
import hermes_cli.memory_provider_migration as mm  # noqa: E402
import plugins.memory as pm  # noqa: E402
import agent.agent_init_memory_provider as aim  # noqa: E402

OUT = _REPO / "migration" / "fixtures" / "memory_provider_init.json"

_QUIET_LOGGER = SimpleNamespace(warning=lambda *_a, **_kw: None, debug=lambda *_a, **_kw: None)
_INJECTED_HOME = "INJECTED_HOME"  # never read: hermes_home_key is patched to the literal fact


def _sink(bucket: list):
    """A `say` sink that only records the message it is handed."""
    def say(message=None, *_args, **_kwargs):
        bucket.append(message)
    return say


def _default_facts() -> dict:
    return {
        "name": "honcho",
        "kind": "unavailable",
        "home_key": "C:\\home\\profile-a",
        "warned_keys": [],
        "message": "an injected warning",
        "reason": "",
        # _stored_transcript_kwargs collaborators.
        "db_present": False,
        "session_message_count": 0,
        "assistant_row_id": None,
        # resolve_memory_provider collaborators.
        "first_load_available": False,
        "parked_notice": "",
        "provider_dir_before": False,
        "recovered": False,
        "second_load_available": False,
        "provider_dir_after": False,
        "provider_is_available": False,
        "unavailable_reason": "",
        "unavailable_reason_failed": False,
    }


def _case(case_name: str, **overrides) -> dict:
    facts = _default_facts()
    facts.update(overrides)
    return {"name": case_name, "facts": facts}


@contextmanager
def _home_ctx(home_key: str):
    """`_unavailable_warning_key` imports both names at call time from hermes_constants."""
    with patch.object(hc, "get_hermes_home", lambda: _INJECTED_HOME), patch.object(
        hc, "hermes_home_key", lambda _path: home_key
    ):
        yield


def _drive(facts: dict) -> dict:
    """Execute the five real pinned helpers over closed injected facts."""
    name, kind, home_key = facts["name"], facts["kind"], facts["home_key"]
    initial = {tuple(key) for key in facts["warned_keys"]}

    # 1. _unavailable_warning_key (:21-26).
    with _home_ctx(home_key):
        warning_key = list(aim._unavailable_warning_key(name, kind))

    # 2. _warn_once (:29-37) over the initial de-dup set.
    seen = set(initial)
    outbound: list = []
    with (
        patch.object(aim, "_warned_unavailable_providers", seen),
        patch.object(aim, "logger", _QUIET_LOGGER),
        _home_ctx(home_key),
    ):
        aim._warn_once(name, facts["message"], say=_sink(outbound), kind=kind)
    warn_decision = {"emitted": bool(outbound), "key": warning_key}

    # 3. _warn_memory_provider_unavailable (:40-54) message formatting. Empty set so the
    #    message is always emitted and capturable; only the string is recorded here.
    unavailable_out: list = []
    with (
        patch.object(aim, "_warned_unavailable_providers", set()),
        patch.object(aim, "logger", _QUIET_LOGGER),
        _home_ctx(home_key),
    ):
        aim._warn_memory_provider_unavailable(name, facts["reason"], say=_sink(unavailable_out))
    unavailable_message = unavailable_out[0]

    # 4. _stored_transcript_kwargs (:92-109) with agent_interface patched away.
    db = (
        SimpleNamespace(
            get_session_list_row=lambda _sid: {"message_count": facts["session_message_count"]},
            latest_message_row_id=lambda _sid, **_kw: facts["assistant_row_id"],
        )
        if facts["db_present"]
        else None
    )
    agent = SimpleNamespace(_session_db=db, session_id="sid")
    with patch.object(aim, "agent_interface", lambda _agent: None):
        transcript = aim._stored_transcript_kwargs(agent)

    # 5. resolve_memory_provider (:57-89) with stateful load/dir stubs and a fake provider.
    calls = {"load": 0, "dir": 0, "reason": 0, "availability": 0}

    def is_available():
        calls["availability"] += 1
        return facts["provider_is_available"]

    def unavailable_reason():
        calls["reason"] += 1
        if facts["unavailable_reason_failed"]:
            raise RuntimeError("injected unavailable_reason failure")
        return facts["unavailable_reason"]

    provider = SimpleNamespace(is_available=is_available, unavailable_reason=unavailable_reason)

    def fake_load(_name):
        index = calls["load"]
        calls["load"] += 1
        sequence = (facts["first_load_available"], facts["second_load_available"])
        return provider if sequence[min(index, 1)] else None

    def fake_dir(_name):
        index = calls["dir"]
        calls["dir"] += 1
        sequence = (facts["provider_dir_before"], facts["provider_dir_after"])
        return "/fake/provider/dir" if sequence[min(index, 1)] else None

    def fake_parked(_name):
        return facts["parked_notice"]

    def fake_recover(_name, say=None):
        return facts["recovered"]

    resolve_seen = set(initial)
    resolve_out: list = []
    with (
        patch.object(pm, "find_provider_dir", fake_dir),
        patch.object(pm, "load_memory_provider", fake_load),
        patch.object(pm, "parked_provider_notice", fake_parked),
        patch.object(mm, "recover_at_startup", fake_recover),
        patch.object(aim, "_warned_unavailable_providers", resolve_seen),
        patch.object(aim, "logger", _QUIET_LOGGER),
        _home_ctx(home_key),
    ):
        result = aim.resolve_memory_provider(name, say=_sink(resolve_out))

    resolve = {
        "resolved": "provider" if result is not None else "none",
        "emitted_messages": resolve_out,
        "warned_keys_after": [list(key) for key in sorted(resolve_seen)],
        "reason_probed": calls["reason"] > 0,
        "availability_probed": calls["availability"] > 0,
    }

    return {
        "warning_key": warning_key,
        "warn_decision": warn_decision,
        "unavailable_message": unavailable_message,
        "transcript_kwargs": transcript,
        "resolve": resolve,
    }


def _expected(facts: dict) -> dict:
    """Re-run the real functions and cross-check the recorded values independently."""
    observed = _drive(facts)
    initial = {tuple(key) for key in facts["warned_keys"]}
    assert observed["warning_key"] == [facts["home_key"], facts["name"], facts["kind"]]
    assert observed["warn_decision"]["emitted"] == (tuple(observed["warning_key"]) not in initial)
    assert observed["warn_decision"]["key"] == observed["warning_key"]
    expected_count = facts["session_message_count"] if facts["db_present"] else 0
    assert observed["transcript_kwargs"] == {
        "resumed": expected_count > 0 and facts["assistant_row_id"] is not None,
        "message_count": expected_count,
    }
    if facts["reason"]:
        assert observed["unavailable_message"].endswith(" " + facts["reason"])
    else:
        assert not observed["unavailable_message"].endswith(" " + facts["reason"])
    after = {tuple(key) for key in observed["resolve"]["warned_keys_after"]}
    assert after >= initial
    if observed["resolve"]["reason_probed"]:
        assert observed["resolve"]["resolved"] == "none"
        assert tuple([facts["home_key"], facts["name"], "unavailable"]) not in initial
    return observed


CASES = [
    # 1-3. _unavailable_warning_key: default kind, explicit kind, distinct home.
    _case("key_default_kind"),
    _case("key_parked_kind", kind="parked"),
    _case("key_load_kind_distinct_home", kind="load", home_key="D:\\homes\\profile-b"),
    # 4-6. _warn_once: new key emits, already-warned suppressed, non-default kind.
    _case("warn_once_new_key", message="provider went away"),
    _case("warn_once_already_warned", warned_keys=[["C:\\home\\profile-a", "honcho", "unavailable"]]),
    _case("warn_once_load_kind", kind="load", message="failed to load",
          warned_keys=[["C:\\home\\profile-a", "honcho", "unavailable"]]),
    # 7-9. _warn_memory_provider_unavailable message formatting.
    _case("unavailable_msg_no_reason"),
    _case("unavailable_msg_with_reason", reason="missing API key for honcho"),
    _case("unavailable_msg_apostrophe_name", name="mem0's", reason="bad creds"),
    # 10-12. _stored_transcript_kwargs.
    _case("transcript_db_absent"),
    _case("transcript_fresh_count_one", db_present=True, session_message_count=1,
          assistant_row_id=None),
    _case("transcript_resumed", db_present=True, session_message_count=3,
          assistant_row_id=42),
    _case("transcript_zero_count_with_row", db_present=True, session_message_count=0,
          assistant_row_id=7),
    # 13-16. resolve_memory_provider: happy + no-provider paths.
    _case("resolve_available_provider", first_load_available=True, provider_is_available=True),
    _case("resolve_no_provider_no_dir", first_load_available=False),
    _case("resolve_parked_notice", parked_notice="provider turned off by update"),
    _case("resolve_parked_already_warned", parked_notice="provider turned off by update",
          warned_keys=[["C:\\home\\profile-a", "honcho", "parked"]]),
    # 17-19. installed-but-failed-load branch and its suppression.
    _case("resolve_installed_failed_load", provider_dir_before=True, provider_dir_after=True),
    _case("resolve_load_failure_already_warned", provider_dir_before=True, provider_dir_after=True,
          warned_keys=[["C:\\home\\profile-a", "honcho", "load"]]),
    _case("resolve_dir_exists_skips_recovery", provider_dir_before=True, provider_dir_after=True,
          recovered=True, second_load_available=True, provider_is_available=True),
    # 20-24. recovery + unavailable branch.
    _case("resolve_recovered_and_available", recovered=True, second_load_available=True,
          provider_is_available=True),
    _case("resolve_recovered_but_unavailable", recovered=True, second_load_available=True,
          provider_is_available=False, reason="no credentials",
          unavailable_reason="no credentials"),
    _case("resolve_unavailable_already_warned", first_load_available=True,
          provider_is_available=False, reason="no credentials",
          unavailable_reason="no credentials",
          warned_keys=[["C:\\home\\profile-a", "honcho", "unavailable"]]),
    _case("resolve_unavailable_reason_failure", first_load_available=True,
          provider_is_available=False, unavailable_reason_failed=True),
    _case("resolve_unavailable_quote_name_reason", first_load_available=True,
          provider_is_available=False, name="mem0's", reason="bad creds",
          unavailable_reason="bad creds"),
]


def main() -> None:
    cases = [
        {"name": source["name"], "facts": source["facts"], "expected": _expected(source["facts"])}
        for source in CASES
    ]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
