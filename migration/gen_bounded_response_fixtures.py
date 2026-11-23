"""Record deterministic bounded-response fixtures from pinned Python (F3).

The Rust port in ``rust/hermes_providers/src/bounded_response.rs`` is pure:
every observation is an injected fact, so each fixture is computed from plain
values. No socket opens, no daemon thread, no wall clock and no ``~/.hermes``
are involved.

Source: ``agent/bounded_response.py::read_streaming_error_body``. That function
is impure by design (it reads a live ``httpx.Response`` on a daemon thread and
enforces a deadline with ``Event.wait``), so there is no standalone Python
helper to call directly. ``_drain_pure`` below copies the *exact* statements of
its ``_drain`` closure plus the final ``b"".join(...).decode(...)``; the two
out-of-band observations (``timed_out``, ``transport_error``) are injected
booleans, and the verdict classification mirrors the wrapper's log/flag flow.
The real module's two constants are imported rather than re-typed.

Run with the pinned test python:
  <test python> migration/gen_bounded_response_fixtures.py
"""

from __future__ import annotations

import json
from pathlib import Path

from agent.bounded_response import (
    DEFAULT_ERROR_BODY_MAX_BYTES,
    DEFAULT_ERROR_BODY_TIMEOUT_S,
)

OUT = Path(__file__).resolve().parent / "fixtures" / "bounded_response.json"

MAX = DEFAULT_ERROR_BODY_MAX_BYTES


def _drain_pure(
    chunks: list[bytes],
    max_bytes: int,
    *,
    timed_out: bool = False,
    transport_error: bool = False,
) -> dict:
    """Verbatim pure core of ``read_streaming_error_body._drain`` + final decode."""
    kept: list[bytes] = []
    total = 0
    truncated = False
    for chunk in chunks:
        if not chunk:
            continue
        remaining = max_bytes - total
        if len(chunk) > remaining:
            if remaining > 0:
                kept.append(chunk[:remaining])
            truncated = True
            break
        kept.append(chunk)
        total += len(chunk)
    body = b"".join(kept)
    if transport_error:
        verdict = "TransportError"
    elif timed_out:
        verdict = "TimedOut"
    elif truncated:
        verdict = "Truncated"
    else:
        verdict = "Complete"
    return {
        "text": body.decode("utf-8", errors="replace"),
        "byte_count": len(body),
        "truncated": truncated,
        "verdict": verdict,
    }


# (name, chunks, max_bytes, timed_out, transport_error)
CASES: list[tuple[str, list[bytes], int, bool, bool]] = [
    ("empty_stream", [], MAX, False, False),
    ("single_small", [b"quota exceeded"], MAX, False, False),
    ("multiple_small", [b'{"error":', b'{"code":429}}'], MAX, False, False),
    ("empty_chunks_skipped", [b"", b"a", b"", b"b", b""], MAX, False, False),
    ("all_empty_chunks", [b"", b"", b""], MAX, False, False),
    ("exact_fit_is_not_truncated", [b"12345"], 5, False, False),
    ("one_byte_over_cap", [b"123456"], 5, False, False),
    ("zero_cap_nonempty_chunk", [b"x"], 0, False, False),
    ("zero_cap_empty_chunk", [b""], 0, False, False),
    ("cap_split_across_chunks", [b"abc", b"defgh"], 5, False, False),
    ("truncate_after_full_chunks", [b"aaa", b"bbb", b"cccc"], 7, False, False),
    ("trailing_large_chunk", [b"ok", b"X" * 100], 4, False, False),
    ("timeout_partial", [b"partial failure detail"], MAX, True, False),
    ("timeout_with_truncation", [b"A" * 10], 4, True, False),
    ("transport_error_partial", [b"oops"], MAX, False, True),
    ("transport_error_with_truncation", [b"A" * 10], 3, False, True),
    ("both_flags_transport_wins", [b"x"], MAX, True, True),
    ("invalid_utf8_single_byte", [b"bad \xff byte"], MAX, False, False),
    ("wellformed_utf8", ["café ☃".encode("utf-8")], MAX, False, False),
    ("cap_cuts_ascii_text", [b"abcdefghij"], 4, False, False),
    ("default_cap_small_body", [b"x" * 10], MAX, False, False),
    ("many_chunks_exact_cap", [b"ab", b"cd", b"ef"], 6, False, False),
]


def main() -> None:
    cases = []
    for name, chunks, max_bytes, timed_out, transport_error in CASES:
        cases.append(
            {
                "name": name,
                "max_bytes": max_bytes,
                "chunks": [chunk.hex() for chunk in chunks],
                "timed_out": timed_out,
                "transport_error": transport_error,
                "expected": _drain_pure(
                    chunks,
                    max_bytes,
                    timed_out=timed_out,
                    transport_error=transport_error,
                ),
            }
        )

    f = {
        "cases": cases,
        "meta": {
            "source": "agent/bounded_response.py",
            "pure_core": (
                "read_streaming_error_body._drain loop + final "
                "b''.join(chunks).decode('utf-8', errors='replace')"
            ),
            "default_error_body_max_bytes": DEFAULT_ERROR_BODY_MAX_BYTES,
            "default_error_body_timeout_s": DEFAULT_ERROR_BODY_TIMEOUT_S,
            "chunks_are_hex_encoded": True,
            "timed_out_and_transport_error_are_injected": True,
            "no_socket_no_clock_no_thread": True,
        },
    }

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    print(f"wrote {OUT} ({len(cases)} cases)")


if __name__ == "__main__":
    main()
