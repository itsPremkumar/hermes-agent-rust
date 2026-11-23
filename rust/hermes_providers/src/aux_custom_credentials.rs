//! Pure auxiliary custom-credential decisions (F3).
//!
//! Ports the *decision* layer of `agent/auxiliary_custom_credentials.py`. That
//! module exposes exactly four helpers (verified by grep); one of them,
//! `_normalize_api_key`, is already ported in `aux_key_rotation.rs` and is
//! deliberately **not** duplicated here. The other three are:
//!   * `declared_custom_key_for_base_url` — select the credential declared by
//!     the `providers:` entry owning a URL, rejecting the `no-key-required`
//!     placeholder so it never beats the ambient fallback.
//!   * `declared_custom_credential_identity` — build the client-cache identity
//!     string from an entry's pointers without minting a key_cmd token or
//!     touching pool rotation.
//!   * `fast_catalog_provider` — choose which provider's catalog supplies the
//!     fast model for a `custom` runtime, guarding against a built-in's catalog
//!     being read for a custom entry's URL.
//!
//! Every impure seam is injected as a fact: `custom_entry_for_endpoint`,
//! `entry_declares_credential`, `named_custom_entry`, `_named_custom_api_key`,
//! `_scoped_key_env` and `is_known_auth_provider` (config/env/secret-scope/
//! registry reads) are represented by booleans, strings or JSON values. The
//! Python `try/except ImportError` and `except Exception` branches of the key
//! lookup both collapse to `""` and are injected as `imports_ok`/`lookup_ok`.
//! There are no env/fs/clock/network/secret reads and no real credentials:
//! fixture keys are obvious `sk-` placeholders. Parity is recorded by
//! `migration/gen_aux_custom_credentials_fixtures.py` and replayed in
//! `tests/aux_custom_credentials_parity.rs`.

#![forbid(unsafe_code)]

use serde_json::Value;

fn bool_field(value: &Value, key: &str, default: bool) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn str_field(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn value_field(value: &Value, key: &str) -> Value {
    value.get(key).cloned().unwrap_or(Value::Null)
}

/// Python `str(value)` for the JSON scalar shapes recorded in fixtures.
/// Arrays/objects and other non-scalar shapes map to `""` (documented: the
/// generator never records them, since Python's container `repr` is not a
/// stable wire shape).
fn py_str(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(_) | Value::Object(_) => String::new(),
    }
}

/// Python truthiness of a JSON value ("" / 0 / false / null / empty containers
/// are falsy).
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `str(a or b or "").strip()` — the chained-Python-`or` string normalization
/// used for `api_key`, `key_env`, `key_cmd` and `requested_provider`.
fn py_or_str_strip(primary: &Value, fallback: &Value) -> String {
    if py_truthy(primary) {
        py_str(primary).trim().to_string()
    } else if py_truthy(fallback) {
        py_str(fallback).trim().to_string()
    } else {
        String::new()
    }
}

/// `str(a or "")` with **no** strip (used by `fast_catalog_provider`'s key).
fn py_or_str(primary: &Value) -> String {
    if py_truthy(primary) {
        py_str(primary)
    } else {
        String::new()
    }
}

/// Injected facts for `declared_custom_key_for_base_url`.
#[derive(Debug, Clone, PartialEq)]
pub struct DeclaredKeyFacts {
    /// The two lazy imports resolved (else the `except ImportError` path → "").
    pub imports_ok: bool,
    /// The lookup body did not raise (else the `except Exception` path → "").
    pub lookup_ok: bool,
    /// `custom_entry_for_endpoint(base_url, provider)` returned an entry.
    pub found: bool,
    /// `entry_declares_credential(entry)` verdict.
    pub declares_credential: bool,
    /// `_named_custom_api_key(entry, provider or name, base_url)` outcome.
    pub named_key: Value,
}

impl Default for DeclaredKeyFacts {
    fn default() -> Self {
        Self {
            imports_ok: true,
            lookup_ok: true,
            found: false,
            declares_credential: false,
            named_key: Value::Null,
        }
    }
}

impl DeclaredKeyFacts {
    fn from_value(value: Option<&Value>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        Self {
            imports_ok: bool_field(value, "imports_ok", true),
            lookup_ok: bool_field(value, "lookup_ok", true),
            found: bool_field(value, "found", false),
            declares_credential: bool_field(value, "declares_credential", false),
            named_key: value_field(value, "named_key"),
        }
    }
}

/// Injected facts for `declared_custom_credential_identity`.
#[derive(Debug, Clone, PartialEq)]
pub struct IdentityFacts {
    /// `custom_entry_for_endpoint(base_url, provider)` returned an entry.
    pub found: bool,
    /// `entry_declares_credential(entry)` verdict.
    pub declares_credential: bool,
    /// `entry.get("api_key")` (inline pointer).
    pub api_key: Value,
    /// `entry.get("key_env")` (primary env pointer).
    pub key_env: Value,
    /// `entry.get("api_key_env")` (fallback env pointer).
    pub api_key_env: Value,
    /// `_scoped_key_env(key_env)` outcome (the scoped secret value).
    pub scoped_key_env: String,
    /// `entry.get("key_cmd")` (command pointer).
    pub key_cmd: Value,
}

impl Default for IdentityFacts {
    fn default() -> Self {
        Self {
            found: false,
            declares_credential: false,
            api_key: Value::Null,
            key_env: Value::Null,
            api_key_env: Value::Null,
            scoped_key_env: String::new(),
            key_cmd: Value::Null,
        }
    }
}

impl IdentityFacts {
    fn from_value(value: Option<&Value>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        Self {
            found: bool_field(value, "found", false),
            declares_credential: bool_field(value, "declares_credential", false),
            api_key: value_field(value, "api_key"),
            key_env: value_field(value, "key_env"),
            api_key_env: value_field(value, "api_key_env"),
            scoped_key_env: str_field(value, "scoped_key_env"),
            key_cmd: value_field(value, "key_cmd"),
        }
    }
}

/// Injected facts for `fast_catalog_provider`.
#[derive(Debug, Clone, PartialEq)]
pub struct FastProviderFacts {
    /// Snapshot of the runtime dict (`requested_provider` / `base_url`).
    pub runtime: Value,
    /// The main provider identity from the caller.
    pub main_provider: String,
    /// `named_custom_entry(requested) is not None and endpoint == found`.
    pub owns: bool,
    /// `found[1].get("provider_key")`.
    pub provider_key: Value,
    /// `is_known_auth_provider(key)` verdict.
    pub key_is_known: bool,
}

impl Default for FastProviderFacts {
    fn default() -> Self {
        Self {
            runtime: Value::Null,
            main_provider: String::new(),
            owns: false,
            provider_key: Value::Null,
            key_is_known: false,
        }
    }
}

impl FastProviderFacts {
    fn from_value(value: Option<&Value>) -> Self {
        let Some(value) = value else {
            return Self::default();
        };
        Self {
            runtime: value_field(value, "runtime"),
            main_provider: str_field(value, "main_provider"),
            owns: bool_field(value, "owns", false),
            provider_key: value_field(value, "provider_key"),
            key_is_known: bool_field(value, "key_is_known", false),
        }
    }
}

/// All injected facts for one evaluation. Each sub-object may be omitted in a
/// fixture; missing sub-facts take their neutral default (which yields the
/// Python `""` / main-provider outcome for that helper).
#[derive(Debug, Clone, PartialEq)]
pub struct CustomCredFacts {
    pub declared_key: DeclaredKeyFacts,
    pub identity: IdentityFacts,
    pub fast_provider: FastProviderFacts,
}

impl CustomCredFacts {
    /// Build the facts from a compact JSON fixture object.
    pub fn from_facts(facts: &Value) -> Self {
        Self {
            declared_key: DeclaredKeyFacts::from_value(facts.get("declared_key")),
            identity: IdentityFacts::from_value(facts.get("identity")),
            fast_provider: FastProviderFacts::from_value(facts.get("fast_provider")),
        }
    }
}

/// Combined outcomes of the three ported helpers.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomCredVerdict {
    /// `declared_custom_key_for_base_url`.
    pub declared_key: Value,
    /// `declared_custom_credential_identity`.
    pub credential_identity: String,
    /// `fast_catalog_provider`.
    pub fast_catalog_provider: String,
}

/// Pure `declared_custom_key_for_base_url`: return the credential the owning
/// `providers:` entry declares, or `""` when imports/lookup failed, no entry
/// owns the URL, the entry declares no credential, or the key is the
/// `no-key-required` placeholder. The key is passed through verbatim (this
/// helper does not strip — `_normalize_api_key` does that elsewhere).
pub fn declared_custom_key_for_base_url(facts: &CustomCredFacts) -> Value {
    let f = &facts.declared_key;
    if !f.imports_ok || !f.lookup_ok || !f.found || !f.declares_credential {
        return Value::String(String::new());
    }
    if f.named_key.as_str() == Some("no-key-required") {
        return Value::String(String::new());
    }
    f.named_key.clone()
}

/// Pure `declared_custom_credential_identity`: the NUL-joined client-cache
/// identity `(api_key, scoped_key_env-or-empty, "cmd:" + key_cmd)`. The env
/// pointer is the chained `key_env or api_key_env`, and `_scoped_key_env` is
/// only consulted when that pointer is non-empty after stripping.
pub fn declared_custom_credential_identity(facts: &CustomCredFacts) -> String {
    let f = &facts.identity;
    if !f.found || !f.declares_credential {
        return String::new();
    }
    let api_key = py_or_str_strip(&f.api_key, &Value::Null);
    let key_env = py_or_str_strip(&f.key_env, &f.api_key_env);
    let env_value = if key_env.is_empty() {
        String::new()
    } else {
        f.scoped_key_env.clone()
    };
    let key_cmd = py_or_str_strip(&f.key_cmd, &Value::Null);
    format!("{api_key}\0{env_value}\0cmd:{key_cmd}")
}

/// Pure `fast_catalog_provider`: the main provider is returned unless the
/// runtime is `custom` with a non-empty, non-`custom` requested provider, an
/// entry that owns the URL was found, and its `provider_key` is non-empty and
/// not a known auth provider — in which case that entry key is returned.
pub fn fast_catalog_provider(facts: &CustomCredFacts) -> String {
    let f = &facts.fast_provider;
    let requested = py_or_str_strip(
        f.runtime.get("requested_provider").unwrap_or(&Value::Null),
        &Value::Null,
    );
    if f.main_provider != "custom" || requested.is_empty() || requested == "custom" {
        return f.main_provider.clone();
    }
    let key = if f.owns {
        py_or_str(&f.provider_key)
    } else {
        String::new()
    };
    if !key.is_empty() && !f.key_is_known {
        key
    } else {
        f.main_provider.clone()
    }
}

/// Evaluate all three ported decisions against one injected fact bundle.
pub fn evaluate(facts: &CustomCredFacts) -> CustomCredVerdict {
    CustomCredVerdict {
        declared_key: declared_custom_key_for_base_url(facts),
        credential_identity: declared_custom_credential_identity(facts),
        fast_catalog_provider: fast_catalog_provider(facts),
    }
}
