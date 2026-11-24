"""Record deterministic init-time compression-notice decisions from the pinned Python.

F4-Context ports the pure compression-*notice* layer of
``agent/agent_init_compression_notice.py`` (init-time banner + the once-per-profile
Codex gpt-5.x autoraise notice). The real defs (found by grep, none invented) are:

* ``_build_codex_gpt5_autoraise_notice`` (:11-33) — notice text, model/cap/pct formatting.
* ``_codex_gpt55_autoraise_notice_state`` (:41-50) — the notice identity key.
* ``_codex_gpt55_autoraise_notice_seen`` (:53-61) — marker comparison (fs read).
* ``_record_codex_gpt55_autoraise_notice`` (:64-69) — marker write (fs write).
* ``_emit_compression_summary`` (:72-113) — the emit gate, the ``📊`` summary line
  and the stash/record/print decisions.

Every expected value below is produced by *executing those real helpers* on injected
facts. ``get_hermes_home``/marker I/O is redirected to a fresh ``TemporaryDirectory``
(monkeypatched ``_codex_gpt55_autoraise_notice_marker``); ``agent``/``cs`` are
``SimpleNamespace`` stand-ins whose attributes are the injected facts, ``print`` is
captured with ``redirect_stdout`` and ``_safe_print``/``_record`` are recorded by
wrappers. No real home, config, clock, network, credential or LLM is read.

PARTIAL by design: Rust replays the *decision cores* over injected facts. It does not
create/read marker files, print, mutate agent state, or call ``get_hermes_home``.
Non-numeric/missing ``from``/``to`` values would raise in Python; Rust suppresses the
notice instead (documented fail-safe difference, no case records a crash). Python's
``round()`` is half-to-even and is reproduced explicitly in Rust.

Run with the pinned test python:
  <test python> migration/gen_compression_notice_fixtures.py
"""

from __future__ import annotations

import contextlib
import io
import json
import sys
import tempfile
from pathlib import Path
from types import SimpleNamespace

_REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(_REPO))

import agent.agent_init_compression_notice as notice  # noqa: E402
from agent.agent_init_compression_notice import (  # noqa: E402
    _build_codex_gpt5_autoraise_notice,
    _codex_gpt55_autoraise_notice_seen,
    _codex_gpt55_autoraise_notice_state,
    _emit_compression_summary,
)

OUT = _REPO / "migration" / "fixtures" / "compression_notice.json"

# ---- injected-fact cases -----------------------------------------------------

BASE = {
    "autoraise_present": True,
    "autoraise_model": "gpt-5.5",
    "autoraise_from": 0.5,
    "autoraise_to": 0.7,
    "context_length": 272_000,
    "marker_contents": None,
    "cs_enabled": True,
    "autoraise_notice_enabled": True,
    "quiet_mode": False,
    "threshold_percent": None,
    "cs_threshold": 0.5,
    "threshold_tokens": 136_000,
    "threshold_tokens_cap": None,
    "effective_threshold_cap": None,
}


def case(name: str, **overrides):
    facts = dict(BASE)
    facts.update(overrides)
    return {"name": name, "facts": facts}


CASES = [
    case("no_autoraise_summary_only", autoraise_present=False),
    case("basic_autoraise_notice"),
    case(
        "marker_matches_state",
        marker_contents="gpt-5.5:50:70\n",
    ),
    case(
        "marker_differs_state",
        marker_contents="gpt-5.5:50:60",
    ),
    case(
        "marker_spaces_around_state",
        marker_contents="  gpt-5.5:50:70  \n",
    ),
    case(
        "marker_whitespace_only",
        marker_contents="   \n\t",
    ),
    case(
        "cs_disabled_disables_notice_and_summary",
        cs_enabled=False,
    ),
    case(
        "config_display_gate_disables_notice",
        autoraise_notice_enabled=False,
    ),
    case(
        "quiet_mode_stashes_but_hides_notice",
        quiet_mode=True,
    ),
    case(
        "quiet_mode_and_cs_disabled",
        quiet_mode=True,
        cs_enabled=False,
    ),
    case(
        "quiet_mode_with_marker_match",
        quiet_mode=True,
        marker_contents="gpt-5.5:50:70",
    ),
    case(
        "model_with_provider_prefix",
        autoraise_model="openai/gpt-5.5",
        autoraise_to=0.6,
    ),
    case(
        "model_whitespace_and_case",
        autoraise_model="  OpenAI/GPT-5.5  ",
    ),
    case(
        "empty_model_uses_default",
        autoraise_model="",
        context_length=128_000,
    ),
    case(
        "missing_model_uses_default",
        autoraise_model=None,
    ),
    case(
        "spark_static_cap",
        autoraise_model="gpt-5.3-codex-spark",
        context_length=0,
    ),
    case(
        "non_spark_static_cap",
        autoraise_model="gpt-5.4",
        context_length=-1,
    ),
    case(
        "bankers_rounding_cap_even",
        context_length=272_500,
    ),
    case(
        "bankers_rounding_cap_odd",
        context_length=273_500,
    ),
    case(
        "fractional_thresholds_half_even",
        autoraise_from=0.505,
        autoraise_to=0.715,
    ),
    case(
        "threshold_percent_override",
        threshold_percent=0.625,
        cs_threshold=0.5,
    ),
    case(
        "cap_binds_note",
        threshold_tokens_cap=136_000,
        effective_threshold_cap=136_000,
    ),
    case(
        "cap_not_binds_when_effective_cap_missing",
        threshold_tokens_cap=272_000,
        effective_threshold_cap=None,
    ),
    case(
        "cap_not_binds_when_values_differ",
        threshold_tokens_cap=136_000,
        effective_threshold_cap=120_000,
    ),
]


# ---- execute the real helpers over injected facts ---------------------------


def _autoraise_of(facts):
    """The ``agent._compression_threshold_autoraised or {}`` value (:75)."""
    if not facts["autoraise_present"]:
        return None
    value = {}
    if facts["autoraise_model"] is not None:
        value["model"] = facts["autoraise_model"]
    if facts["autoraise_from"] is not None:
        value["from"] = facts["autoraise_from"]
    if facts["autoraise_to"] is not None:
        value["to"] = facts["autoraise_to"]
    return value


def _try(fn):
    """Python's real helpers raise on malformed autoraise; record that as null."""
    try:
        return fn()
    except (OSError, KeyError, TypeError, ValueError):
        return None


def _compressor_of(facts):
    cc = SimpleNamespace(context_length=facts["context_length"])
    if facts["threshold_percent"] is not None:
        cc.threshold_percent = facts["threshold_percent"]
    if facts["threshold_tokens_cap"] is not None:
        cc.threshold_tokens_cap = facts["threshold_tokens_cap"]
    cc.threshold_tokens = facts["threshold_tokens"]
    cc._effective_threshold_cap = lambda _ctx: facts["effective_threshold_cap"]
    return cc


def expected_for(entry):
    facts = entry["facts"]
    autoraise = _autoraise_of(facts)
    effective = autoraise or {}

    with tempfile.TemporaryDirectory(prefix="compression_notice_fixture_") as tmp:
        marker = Path(tmp) / ".codex_gpt55_autoraise_notice"
        if facts["marker_contents"] is not None:
            marker.write_text(facts["marker_contents"], encoding="utf-8")

        original_marker = notice._codex_gpt55_autoraise_notice_marker
        original_record = notice._record_codex_gpt55_autoraise_notice
        recorded = []
        notice._codex_gpt55_autoraise_notice_marker = lambda: marker
        notice._record_codex_gpt55_autoraise_notice = recorded.append
        try:
            state = _try(lambda: _codex_gpt55_autoraise_notice_state(effective))
            text = _try(
                lambda: _build_codex_gpt5_autoraise_notice(
                    effective, context_length=facts["context_length"]
                )
            )
            seen = _try(lambda: _codex_gpt55_autoraise_notice_seen(effective))
            if seen is None:
                seen = False

            cs = SimpleNamespace(
                enabled=facts["cs_enabled"],
                autoraise_notice_enabled=facts["autoraise_notice_enabled"],
                threshold=facts["cs_threshold"],
            )
            safe_printed = []
            agent = SimpleNamespace(
                _compression_threshold_autoraised=autoraise,
                quiet_mode=facts["quiet_mode"],
                context_compressor=_compressor_of(facts),
                _safe_print=lambda value, diagnostic=False: safe_printed.append(value),
            )
            stdout = io.StringIO()
            try:
                with contextlib.redirect_stdout(stdout):
                    _emit_compression_summary(agent, cs)
            except (OSError, KeyError, TypeError, ValueError):
                # Malformed autoraise would crash the real emitter; Rust degrades to
                # suppressed outputs. No fixture case exercises that path.
                emitted = None
                line = None
            else:
                emitted = agent._compression_warning
                out = stdout.getvalue()
                line = out[:-1] if out.endswith("\n") else (out or None)
        finally:
            notice._codex_gpt55_autoraise_notice_marker = original_marker
            notice._record_codex_gpt55_autoraise_notice = original_record

    verdict = {
        "notice_state": state,
        "seen": bool(seen),
        "notice_text": text,
        "autoraise_notice": emitted,
        "summary_line": line,
        "record_notice": bool(recorded),
        "autoraise_displayed": bool(safe_printed),
    }
    return verdict


def make_case(entry):
    expected = expected_for(entry)
    return {
        "name": entry["name"],
        "facts": entry["facts"],
        "expected": expected,
    }


def main():
    cases = [make_case(entry) for entry in CASES]
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(
        json.dumps(cases, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
