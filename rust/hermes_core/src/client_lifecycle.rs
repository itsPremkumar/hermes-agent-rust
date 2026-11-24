//! Pure client-lifecycle decisions (F4 / agent core).
//!
//! Port of the CPU-bound init/close/recovery decision layer of
//! `agent/client_lifecycle.py` — the shared primary client and per-request wire-client cache
//! (`ClientLifecycleMixin`). Every read is injected as a literal fact: no filesystem, environment,
//! clock, sleep, config, lock, agent, network or LLM read. Source citations are in each doc comment.
//! This module deliberately does NOT port the side-effecting orchestration of client construction,
//! socket shutdown, `close()`, credential resolvers, header builders or route-verdict resets:
//! their outcomes enter as injected facts exactly as the API-call port injects its registry reads.
//!
//! # What is ported (with source citations)
//!
//! * [`valid_credential_pair`] — the REAL module-level helper `_valid_credential_pair`
//!   (`agent/client_lifecycle.py:62-63`).
//! * [`is_openai_client_closed`] — the REAL staticmethod
//!   `ClientLifecycleMixin._is_openai_client_closed` (:156-184). The SDK/httpx `is_closed` shape
//!   enters as [`LifecycleFacts::is_closed_attr`] / [`LifecycleFacts::inner_http_is_closed`].
//! * [`checkout_request_slot`] — `ClientLifecycleMixin._checkout_request_slot` (:367-380);
//!   [`should_store_request_slot`] — `_store_request_slot` (:382-387);
//!   [`release_request_slot`] — `_release_request_slot` (:389-398);
//!   [`take_request_slot`] — `_take_request_slot` (:400-407). The lock and lazy slot creation are
//!   not ported; the cache fields enter as injected facts and the return shapes are the same
//!   decisions (reuse / stale / skip, stored?, stays cached?, (client, was_in_use)).
//! * [`should_adopt_env_credentials`] — the REAL method
//!   `ClientLifecycleMixin._should_adopt_env_credentials` (:746-761).
//! * [`api_kwargs_have_image_parts`] — the REAL staticmethod
//!   `ClientLifecycleMixin._api_kwargs_have_image_parts` (:332-350).
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! The slot helpers above are real Python methods, but here their cache state and the
//! `_is_openai_client_closed(cached)` result are injected facts rather than a live dict/client, and
//! the `RLock` (which only serialises those reads) is absent. `_reset_slot` (:55-59) is a pure dict
//! mutation folded into the "stale"/"release resets" outcomes rather than exposed as a standalone
//! verdict; no client is actually created, closed, aborted, shut down, persisted or refreshed.

use serde_json::Value;

/// The `is_closed` attribute shape read at `client_lifecycle.py:172-183`.
///
/// * `Absent` — `getattr(client, "is_closed", None)` returned `None` (:172-173).
/// * `BoolFalse` / `BoolTrue` — httpx's bool *property* (:179).
/// * `MethodFalse` / `MethodTrue` — the OpenAI SDK's callable method result (:176-177).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosedAttr {
    Absent,
    BoolFalse,
    BoolTrue,
    MethodFalse,
    MethodTrue,
}

impl ClosedAttr {
    pub fn from_label(value: &str) -> Self {
        match value {
            "bool_false" => Self::BoolFalse,
            "bool_true" => Self::BoolTrue,
            "method_false" => Self::MethodFalse,
            "method_true" => Self::MethodTrue,
            _ => Self::Absent,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::BoolFalse => "bool_false",
            Self::BoolTrue => "bool_true",
            Self::MethodFalse => "method_false",
            Self::MethodTrue => "method_true",
        }
    }
}

/// Outcome of `_checkout_request_slot` (:367-380).
///
/// `Reuse` returns the cached client and marks the slot `in_use`; `Stale` resets the slot and
/// returns the stale client for eviction; `Skip` returns `(None, None)` (no client cached, or a
/// concurrent call already holds the slot).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckoutAction {
    Skip,
    Reuse,
    Stale,
}

impl CheckoutAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::Reuse => "reuse",
            Self::Stale => "stale",
        }
    }
}

/// Outcome of `_take_request_slot` (:400-407): `(client, was_in_use)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakeOutcome {
    pub had_client: bool,
    pub was_in_use: bool,
}

/// Every read the nine decisions make, injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleFacts {
    // `_valid_credential_pair` (:62-63). `None` means "not a str" at the injection site.
    pub credential_api_key: Option<String>,
    pub credential_base_url: Option<String>,

    // `_is_openai_client_closed` (:156-184).
    /// `isinstance(client, Mock)` (:169).
    pub client_is_mock: bool,
    pub is_closed_attr: ClosedAttr,
    /// `getattr(getattr(client, "_client", None), "is_closed", False)` (:181-183); `None` = no
    /// inner httpx client.
    pub inner_http_is_closed: Option<bool>,

    // Per-request single-slot cache (`_request_slot` :360-365).
    /// Whether the slot dict exists at all (only `_take_request_slot` reads `getattr(self, ...)`).
    pub slot_present: bool,
    /// `cache["client"] is not None` (:371).
    pub cache_client_present: bool,
    pub cache_in_use: bool,
    pub cache_poisoned: bool,
    /// `cache["key"] == key` (:374).
    pub cache_key_matches: bool,
    /// `_release_request_slot`: `cache["client"] is client` (:393).
    pub client_is_cached: bool,
    /// The `reason` argument of `_release_request_slot` (:394).
    pub release_reason: String,

    // `_should_adopt_env_credentials` (:746-761).
    /// `_env_creds_seen` — `None` on the first look, else `(base_url, api_key)` (:749, :761).
    pub env_prev_seen: Option<(String, String)>,
    pub env_api_key: String,
    pub env_base_url: String,
    pub env_default_base: String,
    /// Already-normalized `(self.base_url or "").strip().rstrip("/")` (:750).
    pub env_current_base: String,
    pub env_current_api_key: String,
    pub env_has_credential_pool: bool,
    pub env_pool_entry_id_present: bool,

    // `_api_kwargs_have_image_parts` (:332-350) — the outbound request kwargs.
    pub api_kwargs: Value,
}

impl LifecycleFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        let bool_field = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let opt_str_field = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let prev_seen = value
            .get("env_prev_seen")
            .and_then(Value::as_array)
            .and_then(|pair| {
                if pair.len() != 2 {
                    return None;
                }
                match (pair[0].as_str(), pair[1].as_str()) {
                    (Some(base), Some(key)) => Some((base.to_string(), key.to_string())),
                    _ => None,
                }
            });
        Some(Self {
            credential_api_key: opt_str_field("credential_api_key"),
            credential_base_url: opt_str_field("credential_base_url"),
            client_is_mock: bool_field("client_is_mock"),
            is_closed_attr: ClosedAttr::from_label(
                value
                    .get("is_closed_kind")
                    .and_then(Value::as_str)
                    .unwrap_or("absent"),
            ),
            inner_http_is_closed: value.get("inner_http_is_closed").and_then(Value::as_bool),
            slot_present: bool_field("slot_present"),
            cache_client_present: bool_field("cache_client_present"),
            cache_in_use: bool_field("cache_in_use"),
            cache_poisoned: bool_field("cache_poisoned"),
            cache_key_matches: bool_field("cache_key_matches"),
            client_is_cached: bool_field("client_is_cached"),
            release_reason: str_field("release_reason"),
            env_prev_seen: prev_seen,
            env_api_key: str_field("env_api_key"),
            env_base_url: str_field("env_base_url"),
            env_default_base: str_field("env_default_base"),
            env_current_base: str_field("env_current_base"),
            env_current_api_key: str_field("env_current_api_key"),
            env_has_credential_pool: bool_field("env_has_credential_pool"),
            env_pool_entry_id_present: bool_field("env_pool_entry_id_present"),
            api_kwargs: value.get("api_kwargs").cloned().unwrap_or(Value::Null),
        })
    }
}

/// `_valid_credential_pair` (`client_lifecycle.py:62-63`): both values must be non-blank strings.
pub fn valid_credential_pair(facts: &LifecycleFacts) -> bool {
    let key_ok = facts
        .credential_api_key
        .as_ref()
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false);
    let url_ok = facts
        .credential_base_url
        .as_ref()
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false);
    key_ok && url_ok
}

/// `ClientLifecycleMixin._is_openai_client_closed` (`:156-184`). Mock short-circuits to `false`;
/// a truthy property or method returns `true`; otherwise the inner httpx client's `is_closed`
/// decides. The historical bug (a bound method is always truthy) is why the method is *called*.
pub fn is_openai_client_closed(facts: &LifecycleFacts) -> bool {
    if facts.client_is_mock {
        return false;
    }
    let attr_truthy = matches!(
        facts.is_closed_attr,
        ClosedAttr::BoolTrue | ClosedAttr::MethodTrue
    );
    if attr_truthy {
        return true;
    }
    facts.inner_http_is_closed.unwrap_or(false)
}

/// `_checkout_request_slot` (`:367-380`), faithful to its branch order.
pub fn checkout_request_slot(facts: &LifecycleFacts) -> CheckoutAction {
    // :372 — no cached client, or a concurrent call already holds the slot.
    if !facts.cache_client_present || facts.cache_in_use {
        return CheckoutAction::Skip;
    }
    // :374 — key match, unpoisoned and externally-open client is reused.
    if !facts.cache_poisoned && facts.cache_key_matches && !is_openai_client_closed(facts) {
        return CheckoutAction::Reuse;
    }
    // :378-380 — key changed / poisoned / externally closed: reset the slot and evict the stale.
    CheckoutAction::Stale
}

/// `_store_request_slot` (`:382-387`): cache the fresh client only when the slot is free; a
/// concurrent holder gets the client handed out untracked.
pub fn should_store_request_slot(facts: &LifecycleFacts) -> bool {
    !facts.cache_client_present
}

/// `_REQUEST_CLIENT_REUSE_REASONS` (`:358`): only these clean finishes keep the pool warm.
pub fn is_reuse_reason(reason: &str) -> bool {
    reason == "request_complete" || reason == "stream_request_complete"
}

/// `_release_request_slot` (`:389-398`): returns `true` only for a clean, unpoisoned owner release
/// of the cached client (the slot stays cached with `in_use = False`). Every other path resets or
/// leaves the slot alone and returns `false`.
pub fn release_request_slot(facts: &LifecycleFacts) -> bool {
    // Python first checks `cache["client"] is client` — no cached client means the
    // release cannot keep anything cached, regardless of the reason.
    facts.cache_client_present
        && facts.client_is_cached
        && is_reuse_reason(&facts.release_reason)
        && !facts.cache_poisoned
}

/// `_take_request_slot` (`:400-407`): teardown empties the slot and returns `(client, was_in_use)`.
/// With no slot at all it returns `(None, false)`.
pub fn take_request_slot(facts: &LifecycleFacts) -> TakeOutcome {
    if !facts.slot_present {
        return TakeOutcome {
            had_client: false,
            was_in_use: false,
        };
    }
    TakeOutcome {
        had_client: facts.cache_client_present,
        was_in_use: facts.cache_in_use,
    }
}

/// `_should_adopt_env_credentials` (`:746-761`). On the first look only the boot-default case is
/// attributable (and never a pool-rotated key); afterwards adopt only edits made while the session
/// still runs on the registry default or the previously-seen env value. Drift from `self.*` is
/// never adopted.
pub fn should_adopt_env_credentials(facts: &LifecycleFacts) -> bool {
    let unchanged = facts.env_base_url == facts.env_current_base
        && facts.env_api_key == facts.env_current_api_key;
    match &facts.env_prev_seen {
        None => {
            let pool_rotated = facts.env_api_key != facts.env_current_api_key
                && facts.env_has_credential_pool
                && facts.env_pool_entry_id_present;
            facts.env_current_base == facts.env_default_base && !unchanged && !pool_rotated
        }
        Some((prev_base, prev_key)) => {
            let differs = facts.env_base_url != *prev_base || facts.env_api_key != *prev_key;
            let on_known_base = facts.env_current_base == facts.env_default_base
                || facts.env_current_base == *prev_base;
            differs && on_known_base && !unchanged
        }
    }
}

fn contains_image(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            let typed = map
                .get("type")
                .and_then(Value::as_str)
                .map(|kind| kind == "image_url" || kind == "input_image")
                .unwrap_or(false);
            typed || map.values().any(contains_image)
        }
        Value::Array(items) => items.iter().any(contains_image),
        _ => false,
    }
}

/// `_api_kwargs_have_image_parts` (`:332-350`): native image parts in either the Chat `messages`
/// or Responses `input` list route the request to a cache-keyed-apart image client.
pub fn api_kwargs_have_image_parts(facts: &LifecycleFacts) -> bool {
    ["messages", "input"].iter().any(|field| {
        facts
            .api_kwargs
            .get(field)
            .and_then(Value::as_array)
            .map(|items| items.iter().any(contains_image))
            .unwrap_or(false)
    })
}

/// All nine decisions over one injected fact bundle, matching the fixture's `expected` object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientLifecycleVerdict {
    pub valid_credential_pair: bool,
    pub is_openai_client_closed: bool,
    pub checkout: CheckoutAction,
    pub store_stays_cached: bool,
    pub release_stays_cached: bool,
    pub take: TakeOutcome,
    pub adopt_env_credentials: bool,
    pub api_kwargs_have_image_parts: bool,
}

pub fn client_lifecycle_verdict(facts: &LifecycleFacts) -> ClientLifecycleVerdict {
    ClientLifecycleVerdict {
        valid_credential_pair: valid_credential_pair(facts),
        is_openai_client_closed: is_openai_client_closed(facts),
        checkout: checkout_request_slot(facts),
        store_stays_cached: should_store_request_slot(facts),
        release_stays_cached: release_request_slot(facts),
        take: take_request_slot(facts),
        adopt_env_credentials: should_adopt_env_credentials(facts),
        api_kwargs_have_image_parts: api_kwargs_have_image_parts(facts),
    }
}
