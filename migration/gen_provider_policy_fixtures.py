"""Record provider stale/timeout policy fixtures from the pinned Python.

Regenerate with:
  <test python> migration/gen_provider_policy_fixtures.py
"""

from __future__ import annotations

import json
from pathlib import Path

import agent.chat_completion_helpers as h
from agent.reasoning_timeouts import get_reasoning_stale_timeout_floor

OUT = Path(__file__).resolve().parent / "fixtures" / "provider_policy.json"


class FakeAgent:
    def __init__(self, streak: int = 0, run_budget=None, started=None):
        self._consecutive_stale_streams = streak
        self.run_budget_seconds = run_budget
        self._run_budget_started_at = started


class FakeTime:
    def __init__(self, now: float):
        self.now = now

    def time(self) -> float:
        return self.now

    def monotonic(self) -> float:
        return self.now

    def sleep(self, _seconds: float) -> None:
        return None


def main() -> None:
    fixtures: dict[str, list] = {}

    models = [
        "o3-mini", "o3", "o1", "o1-preview", "gpt-4o", "gpt-5.5", "gpt-5.6-sol",
        "some-other-qwen3", "qwen3-235b", "openrouter/qwen3-235b:free",
        "llama-4-70b-o1-preview", "claude-opus-4-6", "claude-sonnet-5",
        "deepseek-v4.1-flash", "grok-4.5", "grok-3", "", "   ", None, 123,
    ]
    fixtures["reasoning_floor"] = [
        {"model": m, "expected": get_reasoning_stale_timeout_floor(m)} for m in models
    ]

    model_ids = [
        "us.anthropic.claude-opus-4-6-v1:0",
        "global.anthropic.claude-sonnet-4-5-v2:0",
        "eu.deepseek-r1-v1:0",
        "deepseek-r1-v1:0",
        "deepseek-r1-v1.0",
        "meta.llama3-1-405b-instruct-v1:0",
        "",
        None,
        42,
    ]
    fixtures["bedrock_floor"] = [
        {"model_id": m, "expected": h._bedrock_reasoning_stale_floor(m)} for m in model_ids
    ]

    fixtures["scale_context"] = [
        {"base": base, "est_tokens": tokens, "expected": h._scale_stale_timeout_for_context(base, tokens)}
        for base in (90.0, 180.0)
        for tokens in (0, 1, 10_000, 50_000, 50_001, 100_000, 100_001, 200_000)
    ]

    fixtures["codex_floor"] = [
        {"est_tokens": tokens, "expected": h.openai_codex_stale_timeout_floor(tokens)}
        for tokens in (0, 1, 10_000, 10_001, 50_000, 50_001, 100_000, 100_001)
    ]

    original_env = h.env_float
    h.env_float = lambda _name, default: 1500.0
    try:
        fixtures["codex_bound"] = [
            {
                "stale_timeout": stale,
                "est_tokens": tokens,
                "expected": h._bound_openai_codex_stale_timeout(stale, tokens),
            }
            for stale in (30.0, 120.0, 700.0, 2000.0)
            for tokens in (1_000, 20_000, 120_000)
        ]
    finally:
        h.env_float = original_env

    original_time = h.time
    h.time = FakeTime(1000.0)
    try:
        fixtures["cap_run_budget"] = [
            {
                "timeout": timeout,
                "run_budget": budget,
                "started": 1000.0 - elapsed,
                "expected": h.cap_to_run_budget(
                    FakeAgent(run_budget=budget, started=1000.0 - elapsed), timeout
                ),
            }
            for timeout in (90.0, 180.0, 900.0)
            for budget in (0, 100.0, 1000.0)
            for elapsed in (0.0, 300.0, 900.0)
        ]
    finally:
        h.time = original_time

    original_giveup = h.stale_giveup
    try:
        giveup_cases = []
        for giveup in (0, 3, 5):
            h.stale_giveup = lambda g=giveup: g
            for streak in (0, 2, 3, 4, 5, 7):
                agent = FakeAgent(streak=streak)
                message = None
                try:
                    h._check_stale_giveup(agent)
                except RuntimeError as exc:
                    message = str(exc)
                giveup_cases.append(
                    {"giveup": giveup, "streak": streak, "expected_message": message}
                )
        fixtures["stale_giveup"] = giveup_cases
    finally:
        h.stale_giveup = original_giveup

    interrupted = []
    for elapsed in (5.0, 29.9, 30.0, 120.0):
        for started in (False, True):
            agent = FakeAgent(streak=2)
            flagged = h._record_interrupted_provider_wait(
                agent, elapsed, response_started=started
            )
            interrupted.append(
                {
                    "elapsed": elapsed,
                    "response_started": started,
                    "start_streak": 2,
                    "flagged": flagged,
                    "end_streak": agent._consecutive_stale_streams,
                }
            )
    fixtures["interrupted_wait"] = interrupted

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(fixtures, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({sum(len(v) for v in fixtures.values())} cases)")


if __name__ == "__main__":
    main()
