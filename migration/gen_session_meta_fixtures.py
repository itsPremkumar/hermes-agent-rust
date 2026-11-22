"""Record pure session-metadata helper results from the pinned Python source.

Regenerate with:
  <test python> migration/gen_session_meta_fixtures.py

Writes migration/fixtures/session_meta.json. The Rust port in
`hermes_backend::session_meta` replays these byte-for-byte in
`rust/hermes_backend/tests/session_meta_parity.rs`.

Source of truth (all pure, no clock/FS/env writes):
  - session_rules/session_ids.py::new_session_id — ``YYYYMMDD_HHMMSS_<hex>``;
    ``now`` and the uuid4 hex are injected via an explicit datetime and a patched
    ``uuid.uuid4``. ``SESSION_ID_PATTERN`` + ``DEFAULT_HEX_LEN`` fix the shape.
  - agent/title_generator.py::derive_title — the instant, deterministic title:
    first meaningful line, whitespace collapse, word-boundary truncation at
    ``MAX_DERIVED_TITLE_CHARS`` with a trailing ellipsis. ``max_chars`` is injected
    by patching that module constant.
  - session_rescue.py::divert_session_transcript_jsonl — the pure file name
    ``f"{sid.strip()}.jsonl"`` (the write/no-write decision stays with the caller).
  - hermes_cli/profiles.py::get_profile_dir + hermes_constants.PROFILE_ID_RE —
    the pure sessions-dir derivation (default -> home/sessions, named ->
    home/profiles/<id>/sessions) with the home/root injected by patching the two
    path-root helpers; ``validate_profile_name`` is the name guard.

Known PARTIAL (documented, never faked in Rust):
  - Python has no single canonical session-id *validator*: the exact canonical
    shape below is derived from new_session_id's mint contract
    (SESSION_ID_PATTERN + lowercase uuid4().hex[:DEFAULT_HEX_LEN]). The broader
    salvage recognizers (cron_/bg_/room_/api_/uuid ids) are intentionally NOT
    accepted by the canonical validator.
  - derive_title's control-wrapper stripping, machine-prefix / attachment-only
    guards, @-reference footer handling, skill-invocation summarisation, paste
    preview, config reads and the auxiliary LLM title upgrade are out of scope.
    The 1000-char build_title_input cap is likewise not in the pure core; all
    fixture texts stay far below it and use plain prose only.
  - get_profile_dir's case-normalisation is a caller (ingress) concern: the
    fixture records canonical lowercase names and ``default`` only. Rust's
    pure derivation joins the name verbatim, as Config::sessions_dir does.
"""

from __future__ import annotations

import json
import re
from datetime import datetime
from pathlib import Path, PurePosixPath
from types import SimpleNamespace
from unittest import mock

import agent.title_generator as title_gen
import hermes_cli.profiles as profiles
import session_rules.session_ids as sids

OUT = Path(__file__).resolve().parent / "fixtures" / "session_meta.json"

# Derived from the mint contract: stamp prefix (pinned regex) + lowercase uuid4 hex slice.
_CANONICAL_ID = re.compile(rf"^\d{{8}}_\d{{6}}_[0-9a-f]{{{sids.DEFAULT_HEX_LEN}}}$")
assert _CANONICAL_ID.pattern.startswith(sids.SESSION_ID_PATTERN.pattern[:-1])


def _mint(y, mo, d, h, mi, s, hex_fact, hex_len):
    """Call pinned new_session_id with an injected clock and injected uuid4 hex."""
    stub = SimpleNamespace(hex=hex_fact)
    with mock.patch.object(sids.uuid, "uuid4", return_value=stub):
        return sids.new_session_id(datetime(y, mo, d, h, mi, s), hex_len=hex_len)


def _canonical_valid(value: str) -> bool:
    return _CANONICAL_ID.match(value) is not None


def _file_name(session_id) -> str:
    """Pure name half of session_rescue.divert_session_transcript_jsonl (lines 13, 17)."""
    sid = str(session_id or "").strip()
    return f"{sid}.jsonl"


def _title(text: str, max_chars: int):
    """Call pinned derive_title with an injected derived-title character budget."""
    with mock.patch.object(title_gen, "MAX_DERIVED_TITLE_CHARS", max_chars):
        return title_gen.derive_title(text)


def _sessions_dir(home: str, name: str) -> str:
    """Call pinned get_profile_dir with injected home roots, then append /sessions."""
    root = PurePosixPath(home)
    with (
        mock.patch.object(profiles, "_get_default_hermes_home", return_value=root),
        mock.patch.object(profiles, "_get_profiles_root", return_value=root / "profiles"),
    ):
        return (profiles.get_profile_dir(name) / "sessions").as_posix()


def _profile_name_valid(name: str) -> bool:
    try:
        profiles.validate_profile_name(name)
    except ValueError:
        return False
    return True


# (id, now parts, injected hex, hex_len)
ID_CASES = [
    ("midnight-default", (2026, 1, 2, 0, 0, 0), "a1b2c3d4e5f60718293a4b5c6d7e8f90", 6),
    ("afternoon", (2026, 11, 22, 13, 45, 7), "0123456789abcdef0123456789abcdef", 6),
    ("wide-hex-8", (2025, 7, 9, 8, 6, 4), "deadbeefcafebabe", 8),
]

# (id, value)
VALIDATE_CASES = [
    ("canonical", _mint(2026, 1, 2, 3, 4, 5, "abcdef0123456789", 6)),
    ("uppercase-hex", "20260102_030405_ABCDEF"),
    ("cron-derived", "cron_ab12cd34ef56_20260102_030405"),
]

# (id, raw session id)
FILE_CASES = [
    ("canonical", "20260102_030405_a1b2c3"),
    ("padded", "  spaced-id  "),
]

# (id, opening message, injected max_chars)
TITLE_CASES = [
    ("whitespace-collapse", "  Fix   the\n\nlogin   button  ", 48),
    ("long-word-boundary", "Please investigate and fix the broken login button on the mobile app", 48),
    ("long-no-space", "x" * 60, 20),
    ("punctuation-trim", "Hello world, this is a test; here is more text after it", 30),
    ("empty", "   \n\t ", 48),
]

# (id, home, profile)
DIR_CASES = [
    ("default", "/home/u/.hermes", "default"),
    ("named", "/home/u/.hermes", "work"),
]

# (id, raw name)
PROFILE_NAME_CASES = [
    ("default", "default"),
    ("simple", "work"),
    ("mixed-case", "Work"),
    ("reserved", "hermes"),
    ("empty", ""),
]


def collect() -> dict:
    ids = []
    for case_id, now, hex_fact, hex_len in ID_CASES:
        ids.append({
            "id": case_id,
            "now": list(now),
            "hex": hex_fact,
            "hex_len": hex_len,
            "expected": _mint(*now, hex_fact, hex_len),
        })
    titles = []
    for case_id, text, max_chars in TITLE_CASES:
        titles.append({
            "id": case_id,
            "text": text,
            "max_chars": max_chars,
            "expected": _title(text, max_chars),
        })
    return {
        "scope_notes": (
            "pure session-metadata helpers with injected facts; no clock, FS, env "
            "or user state. Session-id validation shape is derived from the mint "
            "contract (Python has no canonical validator); title cases are plain "
            "prose so derive_title's LLM/attachment guards are not exercised."
        ),
        "constants": {
            "hex_len": sids.DEFAULT_HEX_LEN,
            "stamp_pattern": sids.SESSION_ID_PATTERN.pattern,
            "derived_title_chars": title_gen.MAX_DERIVED_TITLE_CHARS,
            "transcript_suffix": ".jsonl",
        },
        "session_ids": ids,
        "validate_ids": [
            {"id": case_id, "value": value, "expected": _canonical_valid(value)}
            for case_id, value in VALIDATE_CASES
        ],
        "file_names": [
            {"id": case_id, "session_id": raw, "expected": _file_name(raw)}
            for case_id, raw in FILE_CASES
        ],
        "titles": titles,
        "dirs": [
            {
                "id": case_id,
                "home": home,
                "profile": name,
                "expected": _sessions_dir(home, name),
            }
            for case_id, home, name in DIR_CASES
        ],
        "profile_names": [
            {"id": case_id, "name": name, "expected": _profile_name_valid(name)}
            for case_id, name in PROFILE_NAME_CASES
        ],
    }


def main() -> None:
    data = collect()
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    total = sum(len(data[key]) for key in (
        "session_ids", "validate_ids", "file_names", "titles", "dirs", "profile_names"
    ))
    print(f"wrote {OUT} ({total} cases)")


if __name__ == "__main__":
    main()
