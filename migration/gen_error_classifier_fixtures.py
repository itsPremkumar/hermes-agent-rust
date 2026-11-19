"""Record API-error classification fixtures from the pinned Python."""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path
from unittest.mock import patch

import agent.error_classifier as ec
from agent.errors import InvalidProviderResponseError
from hermes_cli.anon_auth import route_is_welcome_host, welcome_route_refusal
from hermes_cli.route_identity import provider_owns_route
from utils import base_url_hostname

OUT = Path(__file__).resolve().parent / "fixtures" / "error_classifier.json"

WELCOME_URL = "https://welcome-api.nousresearch.com/v1"


class FakeError(Exception):
    def __init__(self, message: str, status_code=None, body=None, name: str = "APIError"):
        super().__init__(message)
        self.status_code = status_code
        self.body = body if isinstance(body, dict) else None
        self.__class__.__name__ = name


@dataclass(frozen=True)
class Case:
    id: str
    message: str
    status: int | None
    body: dict | None
    provider: str
    model: str
    base_url: str = ""
    api_key: str = "test-key"
    error: Exception | None = None  # real class when the verdict keys off exception type

    def exc(self) -> Exception:
        return self.error if self.error is not None else FakeError(self.message, self.status, self.body)


# The original 45 cases: inputs unchanged, so every recorded verdict stays byte-equal.
CASES = [Case(*row) for row in [
    # status-only cases
    ("unauthorized", "invalid api key", 401, None, "openai", "gpt-4o"),
    ("forbidden", "forbidden", 403, None, "openai", "gpt-4o"),
    ("payment", "payment required", 402, None, "openai", "gpt-4o"),
    ("ratelimit", "rate limit exceeded", 429, None, "openai", "gpt-4o"),
    ("notfound", "model not found", 404, None, "openai", "gpt-x"),
    ("server", "internal error", 500, None, "openai", "gpt-4o"),
    ("badgateway", "bad gateway", 502, None, "openai", "gpt-4o"),
    ("overloaded", "overloaded", 503, None, "openai", "gpt-4o"),
    ("overloaded529", "overloaded", 529, None, "openai", "gpt-4o"),
    ("badrequest", "bad request", 400, None, "openai", "gpt-4o"),
    ("statusless timeout", "Read timed out", None, None, "openai", "gpt-4o"),
    ("statusless conn", "connection reset by peer", None, None, "openai", "gpt-4o"),
    # message patterns on status 400/403/429
    ("billing credits", "insufficient credits", 400, None, "openai", "gpt-4o"),
    ("billing quota", "You exceeded your current quota", 429, None, "openai", "gpt-4o"),
    ("free tier", "model_not_supported_on_free_tier", 403, None, "nous", "hermes"),
    ("spending limit", "personal-team-blocked:spending-limit", 403, None, "xai", "grok"),
    ("upstream rate", "upstream model rate limit exceeded", 429, None, "openrouter", "x/y"),
    ("context length", "maximum context length is 128000 tokens", 400, None, "openai", "gpt-4o"),
    ("payload large", "request payload too large", 413, None, "openai", "gpt-4o"),
    ("content policy", "Your content violated our safety policy", 400, None, "openai", "gpt-4o"),
    ("role alternation", "conversation roles must alternate", 400, None, "openai", "gpt-4o"),
    ("thinking signature", "invalid thinking block signature", 400, None, "anthropic", "claude"),
    ("ssl", "certificate verify failed", None, None, "openai", "gpt-4o"),
    ("json decode", "Expecting value: line 1 column 1", None, None, "openai", "gpt-4o"),
    ("empty stream", "provider_stream_empty_frame", None, None, "openai", "gpt-4o"),
    ("nonjson stream", "provider_stream_non_json_data", None, None, "openai", "gpt-4o"),
    # structured body cases
    ("structured billing", "API error", 400, {"error": {"code": "insufficient_quota", "message": "quota"}}, "openai", "gpt-4o"),
    ("structured 402 usage", "API error", 402, {"error": {"code": "usage_window_and_credits_exhausted", "message": "spent"}}, "nous", "hermes"),
    ("structured 429 upstream", "API error", 429, {"error": {"code": "upstream_rate_limit", "message": "upstream"}}, "openrouter", "x/y"),
    ("statusless body 429", "API error", None, {"error": {"status_code": 429, "message": "body status"}}, "openai", "gpt-4o"),
    ("gemini block", "API error", 400, {"error": {"code": 400, "status": "UNAVAILABLE", "message": "blocked"}}, "gemini", "gemini-2"),
    ("multimodal tool", "invalid content type in tool message", 400, None, "openai", "xiaomi/mimo"),
    # F3.5 full-catalog extension: pure pattern-table verdicts beyond the original subset.
    ("content policy", "Responses cannot be generated due to safety settings", 400, None, "openai", "gpt-4o"),
    ("guardrail", "Request blocked: prompt injection patterns detected", 403, None, "openrouter", "x/y"),
    ("model entitlement", "model is not supported when using codex with a chatgpt account", 400, None, "openai-codex", "gpt-5"),
    ("image too large", "image exceeds the maximum allowed size", 400, None, "gemini", "gemini-2"),
    ("image corrupt", "invalid png image", 400, None, "xai", "grok"),
    ("encrypted replay", "invalid_encrypted_content in previous response item", 400, None, "openai", "gpt-5"),
    ("reasoning mandatory", "reasoning is mandatory for this model", 400, None, "kimi", "kimi-k2"),
    ("upstream blocked", "Request blocked by WAF", 403, None, "openrouter", "x/y"),
    ("upstream rate", "upstream model rate limit", 429, None, "openrouter", "x/y"),
    ("auth permanent", "refresh token revoked", 401, None, "openai-codex", "gpt-5"),
    ("long context tier", "this model requires the extra usage tier", 400, None, "anthropic", "claude"),
    ("llama grammar", "regex pattern is not supported by grammar", 400, None, "lmstudio", "local"),
    ("multimodal list", "invalid content type in tool message", 400, None, "xiaomi", "mimo"),
]]

# F3.5b: the 9 remaining reasons, each with inputs that actually trigger it in the
# pinned Python (verified before recording). `api_key="anon-jwt"` drives the patched
# is_anonymous_request; `error=` carries a real exception class where one is required.
NEW_CASES = [
    Case("auth permanent welcome 403", "Forbidden", 403, None, "nous", "nous/welcome",
         base_url=WELCOME_URL, api_key="anon-jwt"),
    Case("auth permanent welcome 402", "Payment required", 402, None, "nous", "nous/welcome",
         base_url=WELCOME_URL, api_key="anon-jwt"),
    Case("upstream rate limit wrapper", "Provider returned error", 429,
         {"error": {"message": "Provider returned error", "metadata": {"provider_name": "anthropic"}}},
         "openrouter", "x/y"),
    Case("long context tier gate", "extra usage required for long context", 429, None,
         "anthropic", "claude"),
    Case("oauth long context beta", "Long context beta is not yet available for this account", 400, None,
         "anthropic", "claude"),
    Case("llama cpp grammar", "Error parsing grammar: unsupported regex", 400, None,
         "lmstudio", "local"),
    Case("llama cpp grammar lookaround", "Invalid JSON schema: regex lookaround is not supported", 400, None,
         "lmstudio", "local"),
    Case("multimodal tool content", "Tool message content must be a string", 400, None,
         "xiaomi", "mimo"),
    Case("incomplete response", "No usable choices in response", None, None,
         "openai", "gpt-4o", error=InvalidProviderResponseError("No usable choices in response")),
    Case("provider policy block", "Account blocked for a previous policy violation", None, None,
         "openrouter", "x/y"),
    Case("provider policy block 404", "No endpoints available matching your data policy", 404, None,
         "openrouter", "x/y"),
    Case("data policy denied", "API error", 400,
         {"error": {"code": "data_policy_denied", "message": "connector result needs no-training model"}},
         "openrouter", "x/y"),
]


def _is_openrouter_upstream(body: dict | None, provider: str) -> bool:
    """Mirror ec._is_openrouter_upstream_error on the recorded body."""
    if not isinstance(body, dict):
        return False
    err = body.get("error") if isinstance(body.get("error"), dict) else {}
    if str(err.get("message") or "").strip().lower() != "provider returned error":
        return False
    if (provider or "").strip().lower() == "openrouter":
        return True
    metadata = err.get("metadata")
    return isinstance(metadata, dict) and ("raw" in metadata or "provider_name" in metadata)


def _off_route_host(provider: str, base_url: str) -> str:
    """Mirror ec._off_route_host: host only when a non-owned route was contacted."""
    host = base_url_hostname(base_url)
    if not host or provider_owns_route(provider, base_url) is True:
        return ""
    return host


def _injected_fields(case: Case, exc: Exception, anonymous: bool) -> dict:
    msg = str(exc).lower()
    welcome_host = route_is_welcome_host(case.base_url)
    kind = welcome_route_refusal(case.status, msg, case.base_url) if anonymous and case.status in (400, 403) else None
    return {
        "base_url": case.base_url,
        "error_class": type(exc).__name__,
        "off_route_host": _off_route_host(case.provider, case.base_url),
        "welcome_route_kind": kind or "",
        "ctx_flags": {
            "anonymous": anonymous,
            "welcome_host": welcome_host,
            "openrouter_upstream": _is_openrouter_upstream(case.body, case.provider),
        },
    }


def main() -> None:
    rows = []
    with patch("hermes_cli.anon_auth.is_anonymous_request",
               lambda provider, api_key: provider == "nous" and api_key == "anon-jwt"):
        for case in [*CASES, *NEW_CASES]:
            exc = case.exc()
            anonymous = case.provider == "nous" and case.api_key == "anon-jwt"
            result = ec.classify_api_error(
                exc, provider=case.provider, model=case.model, approx_tokens=1000,
                context_length=200000, num_messages=3, base_url=case.base_url, api_key=case.api_key,
            )
            rows.append({
                "id": case.id,
                "message": case.message,
                "status": case.status,
                "body": case.body,
                "provider": case.provider,
                "model": case.model,
                **_injected_fields(case, exc, anonymous),
                "expected": {
                    "reason": result.reason.value,
                    "status_code": result.status_code,
                    "retryable": result.retryable,
                    "should_compress": result.should_compress,
                    "should_rotate_credential": result.should_rotate_credential,
                    "should_fallback": result.should_fallback,
                    "message": result.message,
                },
            })
    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text(json.dumps(rows, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {OUT} ({len(rows)} cases)")
    for case in NEW_CASES:
        row = next(r for r in rows if r["id"] == case.id)
        print(f"  {case.id}: {row['expected']['reason']}")


if __name__ == "__main__":
    main()
