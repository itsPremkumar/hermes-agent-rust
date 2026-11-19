"""Record pure credential-pool normalization/selection fixtures from Python."""

from __future__ import annotations

import json
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import agent.credential_pool as cp

OUT = Path(__file__).resolve().parent / "fixtures" / "credential_pool.json"


def main() -> None:
    f: dict = {}

    f["auth_type"] = [
        {"provider": p, "token": t, "auth_type": a,
         "expected": cp._normalize_pool_auth_type(p, t, a)}
        for p, t, a in [
            ("anthropic", "sk-ant-oat-abc", None),
            ("anthropic", "sk-ant-api03-abc", None),
            ("anthropic", "sk-ant-oat-abc", "api_key"),
            ("openai", "sk-ant-oat-abc", None),
            ("openai", "sk-proj-abc", "oauth"),
            ("custom", "", None),
        ]
    ]

    f["manual_source"] = [
        {"source": s, "expected": cp._is_manual_source(s)}
        for s in ("manual", " MANUAL ", "manual:device_code", "Manual:X", "env:ANTHROPIC_API_KEY", "", None)
    ]

    f["next_priority"] = [
        {"priorities": ps, "expected": cp._next_priority([SimpleNamespace(priority=p) for p in ps])}
        for ps in ([], [0], [0, 1, 5], [-1, 3], [2, 2, 9])
    ]

    f["custom_name"] = [
        {"name": n, "expected": cp._normalize_custom_pool_name(n)}
        for n in ("My Provider", "  Mixed Case ", "already-ok", "A B C", "")
    ]
    f["norm_url"] = [
        {"url": u, "expected": cp._norm_url(u)}
        for u in ("https://x/", " https://x// ", "", None, 42)
    ]

    f["exhausted_ttl"] = [
        {
            "error_code": code,
            "sole": sole,
            "reason": reason,
            "expected": cp._exhausted_ttl(
                code, sole_credential=sole, failure_reason=reason
            ),
        }
        for code in (None, 401, 402, 403, 429, 500)
        for sole in (False, True)
        for reason in (None, "billing", "billing_unverified")
    ]

    strategies = [
        None,
        {},
        {"credential_pool_strategies": {"openai": "round_robin"}},
        {"credential_pool_strategies": {"openai": "BOGUS"}},
        {"credential_pool_strategies": "not-a-dict"},
    ]
    f["pool_strategy"] = []
    for cfg in strategies:
        with patch.object(cp, "_load_config_safe", lambda c=cfg: c):
            for provider in ("openai", "anthropic"):
                f["pool_strategy"].append(
                    {"config": cfg, "provider": provider, "expected": cp.get_pool_strategy(provider)}
                )

    import hermes_cli.route_identity as ri

    def fake_normalize(url):
        return str(url or "").strip().rstrip("/").lower()

    f["endpoint_serves"] = []
    with patch.object(ri, "normalize_route_base_url", fake_normalize):
        for entry_url, session_url in [
            (None, "https://api.openai.com/v1"),
            ("", "https://api.openai.com/v1"),
            ("https://api.openai.com/v1", "https://api.openai.com/v1/"),
            ("https://api.openai.com/v1", "https://azure.example.com/v1"),
            ("https://API.OPENAI.COM", "https://api.openai.com"),
        ]:
            entry = SimpleNamespace(runtime_base_url=None, base_url=entry_url)
            f["endpoint_serves"].append(
                {"entry_url": entry_url, "session_url": session_url,
                 "expected": cp.credential_pool_entry_serves_endpoint(entry, session_url)}
            )
        f["endpoint_serves"].append(
            {"entry_url": "https://a", "session_url": "https://b", "expected": None,
             "runtime_override": "https://b/"}
        )
        entry = SimpleNamespace(runtime_base_url="https://b/", base_url="https://a")
        f["endpoint_serves"][-1]["expected"] = cp.credential_pool_entry_serves_endpoint(entry, "https://b")

    f["retain_sources"] = [
        {
            "sources": sources,
            "drop": drop,
            "expected": [
                s for s in sources if s not in drop
            ],
        }
        for sources, drop in [
            (["manual", "env:A", "claude_code"], ["env:A"]),
            (["manual", "manual:x"], []),
            (["a", "b", "c"], ["a", "c"]),
        ]
    ]

    # Verify retain against the real function too (records ground truth).
    for case in f["retain_sources"]:
        entries = [SimpleNamespace(source=s) for s in case["sources"]]
        changed = cp._retain_sources_not_in(entries, set(case["drop"]))
        case["changed"] = changed
        case["expected"] = [e.source for e in entries]

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(f, indent=2) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({sum(len(v) for v in f.values())} cases)")


if __name__ == "__main__":
    main()
