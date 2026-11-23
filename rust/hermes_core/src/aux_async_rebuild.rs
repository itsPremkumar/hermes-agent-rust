//! Pure async-rebuild decisions (F3 auxiliary async rebuild).
//!
//! Side-effect-free port of the two real helpers in
//! `agent/auxiliary_async_rebuild.py`:
//!
//! * `async_api_key` (:20-33) — chooses the credential for the async twin of a
//!   sync OpenAI client: a callable per-request token provider (the SDK parks a
//!   `key_cmd` / Entra provider in `_api_key_provider` and leaves `.api_key`
//!   empty) is wrapped for `await`; otherwise the static `.api_key` is reused.
//! * `configured_default_headers` (:36-42) — recovers the `default_headers` the
//!   sync client was constructed with (SDK `_custom_headers`, a named provider's
//!   `extra_headers`), which a rebuild from the snapshot would otherwise drop.
//!
//! Every external read is injected through [`RebuildFacts`], so there is no
//! Python SDK import, `isinstance` check, thread offload, `key_cmd` shell-out,
//! clock, env, filesystem, network or LLM call here. The two Python `isinstance`
//! guards enter as `is_openai_client` / `custom_headers_is_mapping`; the value a
//! wrapped provider would yield enters as `provider_key` (the Rust port never
//! invokes a provider). The async callable the Python helper returns is a
//! side-effect product and is represented only by the decision it makes.
//! Fixture parity lives in `tests/aux_async_rebuild_parity.rs`.
//!
//! Both helpers are genuine named Python functions; no rule is invented. The
//! `RebuildVerdict` tuple is only the composition of their two decisions.

use serde_json::Value;

/// Which credential the async rebuild carries: a wrapped callable provider or
/// the sync client's static key (`async_api_key` :27-33).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialSource {
    Provider,
    Static,
}

impl CredentialSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::Static => "static",
        }
    }
}

/// All reads the two helpers make, injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct RebuildFacts {
    /// `isinstance(sync_client, OpenAI)` (:26, :41). Injected so no SDK import or
    /// runtime type check is needed in the port.
    pub is_openai_client: bool,
    /// Whether `_api_key_provider` exists and is callable (:27). Only relevant
    /// when `is_openai_client` is true (the Python `getattr` short-circuits).
    pub has_callable_provider: bool,
    /// `sync_client.api_key` (:28) — the static key reused when there is no
    /// callable provider.
    pub static_api_key: String,
    /// `str(await asyncio.to_thread(provider))` (:31) — the value the wrapped
    /// provider would return, injected so the port never runs a `key_cmd`.
    pub provider_key: String,
    /// Whether `_custom_headers` is a `Mapping` (:42). Only relevant when
    /// `is_openai_client` is true.
    pub custom_headers_is_mapping: bool,
    /// `_custom_headers` as ordered `(key, value)` pairs (:42). `dict(mapping)`
    /// preserves insertion order, so the Vec preserves it too.
    pub custom_headers: Vec<(String, String)>,
}

impl RebuildFacts {
    /// Build the facts from a compact JSON fixture object. Missing fields fall
    /// back to Python's falsy / empty defaults; no `unwrap`/`expect` on a
    /// production path.
    pub fn from_value(value: &Value) -> Option<Self> {
        let bool_field = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let headers = value
            .get("custom_headers")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        let pair = entry.as_array()?;
                        let key = pair.first()?.as_str()?.to_string();
                        let val = pair.get(1)?.as_str()?.to_string();
                        Some((key, val))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            is_openai_client: bool_field("is_openai_client"),
            has_callable_provider: bool_field("has_callable_provider"),
            static_api_key: str_field("static_api_key"),
            provider_key: str_field("provider_key"),
            custom_headers_is_mapping: bool_field("custom_headers_is_mapping"),
            custom_headers: headers,
        })
    }
}

/// Combined outcome of the two rebuild helpers over one injected fact bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebuildVerdict {
    pub credential_source: CredentialSource,
    pub api_key: String,
    pub default_headers: Vec<(String, String)>,
}

/// Port of `async_api_key` (`auxiliary_async_rebuild.py:20-33`). A callable
/// provider on a real OpenAI client wins and carries the injected provider
/// value; every other path (non-OpenAI client, absent or non-callable provider)
/// reuses the static key.
pub fn async_api_key(facts: &RebuildFacts) -> (CredentialSource, String) {
    if facts.is_openai_client && facts.has_callable_provider {
        (CredentialSource::Provider, facts.provider_key.clone())
    } else {
        (CredentialSource::Static, facts.static_api_key.clone())
    }
}

/// Port of `configured_default_headers` (`auxiliary_async_rebuild.py:36-42`).
/// The configured headers survive only for an OpenAI client whose
/// `_custom_headers` is a Mapping; the ordered pairs are copied verbatim.
/// (SECURITY note carried from the source: values may carry credentials — never
/// log them.)
pub fn configured_default_headers(facts: &RebuildFacts) -> Vec<(String, String)> {
    if facts.is_openai_client && facts.custom_headers_is_mapping {
        facts.custom_headers.clone()
    } else {
        Vec::new()
    }
}

/// Compose the two helpers into the crate-facing rebuild verdict.
pub fn rebuild_verdict(facts: &RebuildFacts) -> RebuildVerdict {
    let (credential_source, api_key) = async_api_key(facts);
    RebuildVerdict {
        credential_source,
        api_key,
        default_headers: configured_default_headers(facts),
    }
}
