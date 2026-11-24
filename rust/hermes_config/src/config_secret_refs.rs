//! F1 config-secret-refs **pure helpers**: secret-reference detection and the
//! path → `.env`-name decisions of the credential writers, over injected facts only.
//!
//! Rust port of the decision cores of `hermes_cli/config_secret_refs.py` and the
//! two pure helpers it imports from `hermes_cli/config.py`:
//!
//! * [`aux_api_key_env`], [`endpoint_identity`], [`endpoint_api_key_env`],
//!   [`provider_name_key_env`], [`dashboard_endpoint_key_env`] — deterministic
//!   `.env` name derivation. The 8-hex suffix of the Python `_digest` is SHA-256
//!   of the UTF-8 bytes; a self-contained SHA-256 (the same one sibling crates
//!   use to stay dependency-free) is included below.
//! * [`is_env_reference`], [`credential_blocks`], [`block_base_url`],
//!   [`env_reference_owners`] — detection of `${NAME}` / `key_env` references in
//!   a RAW (unexpanded) config.
//! * [`greedy_literal_match`], [`literal_path`], [`config_block`],
//!   [`custom_provider_entry_key_env`], [`config_path_api_key_env`] — the
//!   classification a `hermes config set` credential path goes through.
//! * [`secret_ref_value`] — the pure gate of `secret_ref_for` (backend support
//!   and the `store_secret` write are injected, not performed).
//!
//! Everything impure in the Python module stays OUT: `store_secret`,
//! `config_set_secret_value`, `secret_key_env_for`, `env_still_referenced`,
//! `other_endpoint_reads`, `_refuse_cross_endpoint_overwrite`,
//! `known_endpoint_key_env`, `shared_endpoint_key_envs`,
//! `repoint_endpoint_key_env` and `masked_display_value` read/write `.env` or
//! `config.yaml`. This module reads no filesystem, process environment, clock,
//! network or real secret. Fixtures: `migration/fixtures/config_secret_refs.json`
//! (generator `migration/gen_config_secret_refs_fixtures.py`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Every external fact the decisions read: the raw config, the credential path
/// being written, the value being stored, the env name whose owners are counted
/// and the injected result of `refs_supported()`. Values in fixtures are
/// placeholders, never credentials.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretRefFacts {
    /// Dot-split path of the config key being written (list indices are digits).
    pub key_path: Vec<String>,
    /// Value offered for the credential field (literal placeholder or `${REF}`).
    pub value: Value,
    /// Injected RAW (unexpanded) `config.yaml` document, names only.
    pub config: Value,
    /// Env name passed to `env_reference_owners` / `secret_ref_for`.
    pub env_name: String,
    /// Injected `refs_supported()` decision (file-backed config shares `.env`).
    pub refs_supported: bool,
}

/// The composed verdict of the pure secret-reference pipeline over [`SecretRefFacts`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecretRefVerdict {
    /// `config_path_api_key_env(key_path, config)` — `None` for non-credential paths.
    pub path_env_name: Option<String>,
    /// `is_env_reference(value)` — an existing `${VAR}` is never re-stored.
    pub value_is_env_reference: bool,
    /// Number of raw config blocks that read `env_name`.
    pub owner_count: usize,
    /// `_block_base_url` of the addressed block (empty when no block exists).
    pub block_base_url: String,
    /// Canonical `scheme://host:port/path` of that base URL.
    pub canonical_endpoint: String,
    /// What `secret_ref_for` returns with the injected seams (a `${NAME}` ref or
    /// the value unchanged).
    pub stored_value: Value,
    /// True when a new reference would be written (the pure gate passed).
    pub would_store_reference: bool,
}

/// A minimal `urllib.parse.urlparse` view: lowercase scheme/host, optional port,
/// path (query and fragment dropped). Enough for the HTTP(S) endpoint spellings
/// the Python helpers handle; no URL crate is added to the workspace.
struct ParsedUrl {
    scheme: String,
    host: String,
    port: Option<u16>,
    path: String,
}

fn parse_url(raw: &str) -> ParsedUrl {
    let text = raw.trim();
    let mut rest = text;
    let mut scheme = String::new();
    if let Some(colon) = rest.find(':') {
        let candidate = &rest[..colon];
        if candidate
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
            && candidate
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            scheme = candidate.to_ascii_lowercase();
            rest = &rest[colon + 1..];
        }
    }

    let mut host = String::new();
    let mut port = None;
    let mut path: &str;
    if let Some(after) = rest.strip_prefix("//") {
        let end = after.find(['/', '?', '#']).unwrap_or(after.len());
        let authority = &after[..end];
        path = &after[end..];
        // urlparse.hostname drops userinfo before '@' and lowercases the host.
        let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        if let Some(inner) = hostport.strip_prefix('[') {
            if let Some(close) = inner.find(']') {
                host = inner[..close].to_ascii_lowercase();
                if let Some(p) = inner[close + 1..].strip_prefix(':') {
                    port = p.parse::<u16>().ok();
                }
            } else {
                host = hostport.to_ascii_lowercase();
            }
        } else if let Some((h, p)) = hostport.rsplit_once(':') {
            host = h.to_ascii_lowercase();
            port = p.parse::<u16>().ok();
        } else {
            host = hostport.to_ascii_lowercase();
        }
    } else {
        path = rest;
    }
    if let Some(cut) = path.find(['?', '#']) {
        path = &path[..cut];
    }
    ParsedUrl {
        scheme,
        host,
        port,
        path: path.to_string(),
    }
}

/// Python truthiness of the string-ish values used by the `or` chains: an empty
/// string, `None`, `False`, `0`, `{}` and `[]` are skipped; a `True` becomes the
/// string `"True"` exactly like `str(True)`.
fn truthy_str(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Bool(true) => Some("True".to_string()),
        Value::Number(n) if n.as_f64().is_some_and(|x| x != 0.0) => Some(n.to_string()),
        _ => None,
    }
}

// SHA-256 round constants (FIPS 180-4). Hand-rolled so the crate gains no
// dependency; byte-identical to `hashlib.sha256(...).hexdigest()` for UTF-8.
const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

fn sha256_hex(data: &[u8]) -> String {
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for (i, &wi) in w.iter().enumerate() {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

/// Port of `_digest`: first 8 hex chars of SHA-256, uppercased.
pub fn digest(text: &str) -> String {
    let hex = sha256_hex(text.as_bytes());
    hex.get(..8).unwrap_or("").to_ascii_uppercase()
}

/// Port of `_env_slug`: uppercase, collapse every run of non `[A-Z0-9]` into a
/// single `_`, then strip the leading/trailing underscores.
pub fn env_slug(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending = false;
    for ch in text.to_uppercase().chars() {
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
            if pending && !out.is_empty() {
                out.push('_');
            }
            pending = false;
            out.push(ch);
        } else {
            pending = true;
        }
    }
    out
}

/// Port of `model_api_key_env`.
pub fn model_api_key_env() -> String {
    "HERMES_MODEL_API_KEY".to_string()
}

/// Port of `aux_api_key_env`: `delegation` keeps its top-level name, plain
/// lowercase task keys keep the legacy `AUXILIARY_<TASK>_API_KEY` spelling, and
/// every other key carries a digest so two keys cannot fold onto one variable.
pub fn aux_api_key_env(task: &str) -> String {
    if task == "delegation" {
        return "HERMES_DELEGATION_API_KEY".to_string();
    }
    let plain = !task.is_empty()
        && task
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    let mut slug = String::with_capacity(task.len());
    let mut pending = false;
    for ch in task.to_uppercase().chars() {
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_' {
            if pending {
                slug.push('_');
                pending = false;
            }
            slug.push(ch);
        } else {
            pending = true;
        }
    }
    if pending {
        slug.push('_');
    }
    if !plain {
        slug.push('_');
        slug.push_str(&digest(task));
    }
    format!("AUXILIARY_{slug}_API_KEY")
}

/// Port of `_canonical_endpoint`: `scheme://host:port/path` with a lowercased
/// host, default port filled in for http/https and trailing slashes dropped.
pub fn canonical_endpoint(base_url: &str) -> String {
    let parsed = parse_url(base_url);
    let port = match parsed.port {
        Some(port) => port.to_string(),
        None => match parsed.scheme.as_str() {
            "http" => "80".to_string(),
            "https" => "443".to_string(),
            _ => String::new(),
        },
    };
    format!(
        "{}://{}:{}{}",
        parsed.scheme,
        parsed.host,
        port,
        parsed.path.trim_end_matches('/')
    )
}

/// Port of `endpoint_identity`: `host[_port][_path]_<digest(canonical)>`. An
/// empty host means no usable endpoint, so the identity is empty.
pub fn endpoint_identity(base_url: &str) -> String {
    let parsed = parse_url(base_url);
    if parsed.host.is_empty() {
        return String::new();
    }
    let mut identity = parsed.host;
    if let Some(port) = parsed.port {
        identity.push('_');
        identity.push_str(&port.to_string());
    }
    let path = parsed.path.trim_matches('/');
    if !path.is_empty() && !path.eq_ignore_ascii_case("v1") {
        identity.push('_');
        identity.push_str(path);
    }
    identity.push('_');
    identity.push_str(&digest(&canonical_endpoint(base_url)));
    identity
}

/// Port of `hermes_cli.config.custom_endpoint_key_env` — the prefix keeps the
/// name POSIX-valid when a slug starts with a digit.
pub fn custom_endpoint_key_env(identity: &str) -> String {
    let slug = env_slug(identity);
    if slug.is_empty() {
        "HERMES_CUSTOM_API_KEY".to_string()
    } else {
        format!("HERMES_CUSTOM_{slug}_API_KEY")
    }
}

/// Port of `endpoint_api_key_env`: a hostless URL falls back to the model key.
pub fn endpoint_api_key_env(base_url: &str) -> String {
    let identity = endpoint_identity(base_url);
    if identity.is_empty() {
        model_api_key_env()
    } else {
        custom_endpoint_key_env(&identity)
    }
}

/// Port of `provider_name_key_env`: its own prefix plus a digest of the exact
/// name keeps `my.host` and `my-host` apart.
pub fn provider_name_key_env(name: &str) -> String {
    let slug = env_slug(name);
    let slug = if slug.is_empty() {
        "CUSTOM".to_string()
    } else {
        slug
    };
    format!("HERMES_PROVIDER_{}_{}_API_KEY", slug, digest(name))
}

/// Port of `dashboard_endpoint_key_env`: keep a Hermes-written `key_env`, never
/// overwrite a user-chosen one; otherwise derive from the endpoint id.
pub fn dashboard_endpoint_key_env(entry: &Value, endpoint_id: &str) -> String {
    let current = truthy_str(entry.get("key_env")).unwrap_or_default();
    if current.starts_with("HERMES_CUSTOM_") || current.starts_with("HERMES_PROVIDER_") {
        current
    } else {
        provider_name_key_env(endpoint_id)
    }
}

/// Port of `_credential_blocks`, in the Python order: `model`, `delegation`,
/// each `auxiliary`/`providers` value, then `custom_providers`,
/// `fallback_providers` and `fallback_model` rows. Only mappings count.
pub fn credential_blocks(config: &Value) -> Vec<&Value> {
    let mut blocks: Vec<&Value> = Vec::new();
    let Some(object) = config.as_object() else {
        return blocks;
    };
    if let Some(value) = object.get("model") {
        blocks.push(value);
    }
    if let Some(value) = object.get("delegation") {
        blocks.push(value);
    }
    for section in ["auxiliary", "providers"] {
        if let Some(values) = object.get(section).and_then(Value::as_object) {
            blocks.extend(values.values());
        }
    }
    for section in ["custom_providers", "fallback_providers", "fallback_model"] {
        match object.get(section) {
            Some(Value::Array(rows)) => blocks.extend(rows.iter()),
            Some(value) => blocks.push(value),
            None => {}
        }
    }
    blocks
        .into_iter()
        .filter(|block| block.is_object())
        .collect()
}

/// Port of `_block_base_url`: the first non-empty `base_url`, `url` or `api`.
pub fn block_base_url(block: &Value) -> String {
    for key in ["base_url", "url", "api"] {
        if let Some(value) = truthy_str(block.get(key)) {
            return value.trim().to_string();
        }
    }
    String::new()
}

/// Port of `_ENV_REF_ONLY_RE` + `is_env_reference`: a stripped string of exactly
/// `${...}` with at least one character and no inner `}`.
pub fn is_env_reference(value: &Value) -> bool {
    let Some(text) = value.as_str() else {
        return false;
    };
    let text = text.trim();
    if text.len() <= "${}".len() || !text.starts_with("${") || !text.ends_with('}') {
        return false;
    }
    !text
        .get(2..text.len() - 1)
        .is_some_and(|inner| inner.contains('}'))
}

/// Port of `env_reference_owners`: blocks whose `api_key` is exactly `${NAME}`
/// or whose `key_env` / `api_key_env` is `env_name`.
pub fn env_reference_owners<'a>(config: &'a Value, env_name: &str) -> Vec<&'a Value> {
    let reference = format!("${{{env_name}}}");
    credential_blocks(config)
        .into_iter()
        .filter(|block| {
            truthy_str(block.get("api_key")).unwrap_or_default().trim() == reference.as_str()
                || block.get("key_env").and_then(Value::as_str) == Some(env_name)
                || block.get("api_key_env").and_then(Value::as_str) == Some(env_name)
        })
        .collect()
}

/// Port of `hermes_cli.config._greedy_literal_match`: the longest dotted literal
/// key of `container` that prefixes `parts` (so `lab.example` stays one segment).
pub fn greedy_literal_match(container: &Value, parts: &[String]) -> Option<(String, usize)> {
    if !container.is_object() || parts.is_empty() {
        return None;
    }
    for count in (1..=parts.len()).rev() {
        let key = parts[..count].join(".");
        if container.get(&key).is_some() {
            return Some((key, count));
        }
    }
    None
}

fn digit_index(part: &str) -> Option<usize> {
    if !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()) {
        part.parse::<usize>().ok()
    } else {
        None
    }
}

/// Port of `_literal_path`: regroup dot-split parts the way `_set_nested` walks
/// them, preferring existing literal dotted keys over blind splitting.
pub fn literal_path(parts: &[String], config: &Value) -> Vec<String> {
    let mut out = Vec::with_capacity(parts.len());
    let mut node: Option<&Value> = Some(config);
    let mut index = 0usize;
    while index < parts.len() {
        let matched = node.and_then(|value| greedy_literal_match(value, &parts[index..]));
        match matched {
            Some((key, consumed)) => {
                out.push(key.clone());
                node = node.and_then(|value| value.get(&key));
                index += consumed;
            }
            None => {
                let part = &parts[index];
                out.push(part.clone());
                node = node.and_then(|value| match value {
                    Value::Array(rows) => digit_index(part).and_then(|at| rows.get(at)),
                    _ => None,
                });
                index += 1;
            }
        }
    }
    out
}

/// Port of `_config_block`: the mapping holding the leaf of `parts`. `None`
/// stands for the Python `{}` returned when the path does not exist yet.
pub fn config_block<'a>(parts: &[String], config: &'a Value) -> Option<&'a Value> {
    let mut node: Option<&Value> = Some(config);
    if let Some((_, head)) = parts.split_last() {
        for part in head {
            node = node.and_then(|value| match value {
                Value::Array(rows) => digit_index(part).and_then(|at| rows.get(at)),
                Value::Object(_) => value.get(part),
                _ => None,
            });
        }
    }
    node.filter(|value| value.is_object())
}

/// Port of `_custom_provider_entry_key_env`: name by the row's endpoint, or by
/// its `name` (falling back to `custom_providers_<index>`) when no endpoint is
/// registered.
pub fn custom_provider_entry_key_env(entry: &Value, index: &str) -> String {
    let base_url = block_base_url(entry);
    if !endpoint_identity(&base_url).is_empty() {
        return endpoint_api_key_env(&base_url);
    }
    let name = truthy_str(entry.get("name")).unwrap_or_default();
    let name = name.trim();
    if name.is_empty() {
        provider_name_key_env(&format!("custom_providers_{index}"))
    } else {
        provider_name_key_env(name)
    }
}

/// Port of `config_path_api_key_env`: the `.env` name for a credential path,
/// or `None` when the writer keeps the supplied value as-is.
pub fn config_path_api_key_env(parts: &[String], config: &Value) -> Option<String> {
    if parts.last().map(String::as_str) != Some("api_key") {
        return None;
    }
    let parts = literal_path(parts, config);
    let head = &parts[..parts.len() - 1];
    let names: Vec<&str> = head.iter().map(String::as_str).collect();
    match names.as_slice() {
        ["model"] => Some(model_api_key_env()),
        ["delegation"] => Some(aux_api_key_env("delegation")),
        ["auxiliary", task] => Some(aux_api_key_env(task)),
        ["providers", name] => Some(provider_name_key_env(name)),
        ["custom_providers", index] => {
            let empty = Value::Null;
            let entry = config_block(&parts, config).unwrap_or(&empty);
            Some(custom_provider_entry_key_env(entry, index))
        }
        _ => None,
    }
}

/// The pure gate of `secret_ref_for`: a non-empty literal string on a supported
/// backend becomes `${env_name}`; an existing reference or non-string is left
/// unchanged. The actual `.env` write (`store_secret`) is NOT performed.
pub fn secret_ref_value(env_name: &str, value: &Value, refs_supported: bool) -> Value {
    let Some(text) = value.as_str() else {
        return value.clone();
    };
    if text.trim().is_empty() || is_env_reference(value) || !refs_supported {
        return value.clone();
    }
    Value::String(format!("${{{env_name}}}"))
}

/// Compose the full pure secret-reference verdict over [`SecretRefFacts`].
pub fn secret_ref_verdict(facts: &SecretRefFacts) -> SecretRefVerdict {
    let path_env_name = config_path_api_key_env(&facts.key_path, &facts.config);
    let value_is_env_reference = is_env_reference(&facts.value);
    let owner_count = env_reference_owners(&facts.config, &facts.env_name).len();
    let block_base_url = config_block(&facts.key_path, &facts.config)
        .map(block_base_url)
        .unwrap_or_default();
    let canonical = canonical_endpoint(&block_base_url);
    let stored_value = match &path_env_name {
        Some(name) => secret_ref_value(name, &facts.value, facts.refs_supported),
        None => facts.value.clone(),
    };
    let would_store_reference = stored_value != facts.value;
    SecretRefVerdict {
        path_env_name,
        value_is_env_reference,
        owner_count,
        block_base_url,
        canonical_endpoint: canonical,
        stored_value,
        would_store_reference,
    }
}
