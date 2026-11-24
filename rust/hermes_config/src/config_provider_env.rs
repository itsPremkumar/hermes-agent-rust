//! F1 config-provider-env **pure helpers**: the provider-profile → `OPTIONAL_ENV_VARS`
//! entry mapping and its registration/sync decisions, over injected facts only.
//!
//! Rust port of the real (side-effect-free) decision cores of
//! `hermes_cli/config_provider_env.py`:
//!
//! * [`entries_for`] — `_entries_for(profiles, skip)`: for every `api_key` profile,
//!   emit one descriptive entry per env var (except names in `skip`), with the first
//!   profile declaring a name winning. `*_URL` / `*_BASE_URL` vars are base-URL
//!   overrides (`password: false`, different prompt); every other var is an API key.
//! * [`provider_entries`] — the pure decision of `_provider_entries()` (bundled
//!   profiles minus core-declared names). Its one-shot cache and its `providers`
//!   import are not ported: the profiles and static names are injected.
//! * [`core_declared_env_names`] — the union returned by
//!   `core_declared_env_names()`: core-declared names plus the provider names the
//!   fill callback / sync hook registered. The impure `OPTIONAL_ENV_VARS.get("")`
//!   fill trigger is not ported.
//! * [`plugin_entries`] — the pure decision of `sync_registered_providers()`: only
//!   process-wide registered providers whose source is not `"bundled"`, skipping
//!   core names, already-registered provider names and bundled catalog names.
//! * [`provider_env_verdict`] — composes those decisions over [`ProviderEnvFacts`].
//!
//! No filesystem, process environment, clock, network, threads, real secrets or
//! provider discovery. Fixtures: `migration/fixtures/config_provider_env.json`
//! (generator `migration/gen_config_provider_env_fixtures.py`).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// The `OPTIONAL_ENV_VARS` category all of these entries share.
pub const PROVIDER_CATEGORY: &str = "provider";

/// The five fields the Python helper reads from a provider profile. Real
/// `providers.base.ProviderProfile` objects are replaced by these injected facts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderProfileFacts {
    /// `ProviderProfile.name`, used as the label when `display_name` is empty.
    pub name: String,
    /// `ProviderProfile.display_name` — falsy (empty) falls back to [`Self::name`].
    pub display_name: String,
    /// `ProviderProfile.signup_url` — falsy (empty) becomes JSON `null` in the entry.
    pub signup_url: String,
    /// `ProviderProfile.auth_type`; only `"api_key"` profiles contribute entries.
    pub auth_type: String,
    /// `ProviderProfile.env_vars`, in declaration order (duplicates are suppressed).
    pub env_vars: Vec<String>,
}

/// One process-wide registered provider as seen by `sync_registered_providers`:
/// its registry name, its `providers._SOURCES` value and its profile facts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RegisteredProviderFacts {
    /// Key in `providers._REGISTRY`.
    pub name: String,
    /// `providers._SOURCES.get(name)`; an absent source (`null`) is NOT `"bundled"`.
    pub source: Option<String>,
    /// The registered profile.
    pub profile: ProviderProfileFacts,
}

/// Every external fact the provider-env decisions read. Nothing is derived from
/// process-global state or from provider discovery.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderEnvFacts {
    /// `_STATIC_NAMES`: names declared in core (`config_defaults`), which a
    /// provider entry may never replace.
    pub static_names: BTreeSet<String>,
    /// `bundled_profiles()` output injected by the caller (the `_CATALOG` source).
    pub bundled_profiles: Vec<ProviderProfileFacts>,
    /// `_PROVIDER_NAMES` as it stands: names registered by the fill callback and
    /// by an earlier sync. Core names are not part of this set.
    pub provider_names: BTreeSet<String>,
    /// `providers._REGISTRY` rows plus their `_SOURCES` classification, injected.
    pub registered_profiles: Vec<RegisteredProviderFacts>,
}

/// One `OPTIONAL_ENV_VARS` entry, with fields in the Python dict's insertion order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderEnvEntry {
    /// `f"{label} API key"` or `f"{label} base URL override"`.
    pub description: String,
    /// `f"{label} API key"` or `f"{label} base URL (leave empty for default)"`.
    pub prompt: String,
    /// `pp.signup_url or None`.
    pub url: Option<String>,
    /// `True` for API keys, `False` for base-URL overrides.
    pub password: bool,
    /// Always `"provider"`.
    pub category: String,
    /// Always `true`.
    pub advanced: bool,
}

/// The full verdict of the pure provider-env pipeline over [`ProviderEnvFacts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderEnvVerdict {
    /// `_entries_for(bundled_profiles, static_names)` (the `_CATALOG`).
    pub provider_entries: BTreeMap<String, ProviderEnvEntry>,
    /// `_STATIC_NAMES | _PROVIDER_NAMES` from `core_declared_env_names()`.
    pub core_declared_names: BTreeSet<String>,
    /// `_STATIC_NAMES | _PROVIDER_NAMES | set(_CATALOG or ())` used by the sync hook.
    pub sync_skip_names: BTreeSet<String>,
    /// Entries the sync hook would add for non-bundled registered providers.
    pub plugin_entries: BTreeMap<String, ProviderEnvEntry>,
    /// `_PROVIDER_NAMES` after the sync hook's update.
    pub provider_names_after_sync: BTreeSet<String>,
}

/// Port of `hermes_cli.config_provider_env._entries_for`.
///
/// Python's `str.endswith(("_BASE_URL", "_URL"))` is a two-suffix check, `label`
/// is `display_name or name` and `url` is `signup_url or None` — empty strings are
/// falsy in all three places. A name already emitted (or in `skip`) is ignored.
pub fn entries_for(
    profiles: &[ProviderProfileFacts],
    skip: &BTreeSet<String>,
) -> BTreeMap<String, ProviderEnvEntry> {
    let mut entries = BTreeMap::new();
    for profile in profiles {
        if profile.auth_type != "api_key" {
            continue;
        }
        let label = if profile.display_name.is_empty() {
            &profile.name
        } else {
            &profile.display_name
        };
        for var in &profile.env_vars {
            if skip.contains(var) || entries.contains_key(var) {
                continue;
            }
            let is_key = !var.ends_with("_BASE_URL") && !var.ends_with("_URL");
            let url = if profile.signup_url.is_empty() {
                None
            } else {
                Some(profile.signup_url.clone())
            };
            let (description, prompt) = if is_key {
                (format!("{label} API key"), format!("{label} API key"))
            } else {
                (
                    format!("{label} base URL override"),
                    format!("{label} base URL (leave empty for default)"),
                )
            };
            entries.insert(
                var.clone(),
                ProviderEnvEntry {
                    description,
                    prompt,
                    url,
                    password: is_key,
                    category: PROVIDER_CATEGORY.to_string(),
                    advanced: true,
                },
            );
        }
    }
    entries
}

/// The pure decision of `_provider_entries()`: bundled profiles minus the names
/// declared in core. The one-shot `_CATALOG` cache is deliberately not ported.
pub fn provider_entries(facts: &ProviderEnvFacts) -> BTreeMap<String, ProviderEnvEntry> {
    entries_for(&facts.bundled_profiles, &facts.static_names)
}

/// Port of the pure union in `core_declared_env_names()`: core names plus every
/// provider name registered so far. The impure fill trigger is not ported.
pub fn core_declared_env_names(
    static_names: &BTreeSet<String>,
    provider_names: &BTreeSet<String>,
) -> BTreeSet<String> {
    static_names.union(provider_names).cloned().collect()
}

/// The skip set `sync_registered_providers()` builds before recording plugin
/// providers: core names, already-registered names and the bundled catalog.
pub fn sync_skip_names(
    facts: &ProviderEnvFacts,
    catalog_names: &BTreeSet<String>,
) -> BTreeSet<String> {
    facts
        .static_names
        .union(&facts.provider_names)
        .chain(catalog_names.iter())
        .cloned()
        .collect()
}

/// The pure decision of `sync_registered_providers()`: entries for process-wide
/// providers whose source is not `"bundled"`, over the sync skip set. The two
/// impure writes (`OPTIONAL_ENV_VARS` and `_PROVIDER_NAMES`) are reported by the
/// verdict instead of performed.
pub fn plugin_entries(
    facts: &ProviderEnvFacts,
    skip: &BTreeSet<String>,
) -> BTreeMap<String, ProviderEnvEntry> {
    let profiles: Vec<ProviderProfileFacts> = facts
        .registered_profiles
        .iter()
        .filter(|row| row.source.as_deref() != Some("bundled"))
        .map(|row| row.profile.clone())
        .collect();
    entries_for(&profiles, skip)
}

/// Compose every pure provider-env decision over one injected fact bundle.
pub fn provider_env_verdict(facts: &ProviderEnvFacts) -> ProviderEnvVerdict {
    let catalog = provider_entries(facts);
    let catalog_names: BTreeSet<String> = catalog.keys().cloned().collect();
    let skip = sync_skip_names(facts, &catalog_names);
    let plugin = plugin_entries(facts, &skip);
    let mut after_sync = facts.provider_names.clone();
    after_sync.extend(plugin.keys().cloned());
    ProviderEnvVerdict {
        provider_entries: catalog,
        core_declared_names: core_declared_env_names(&facts.static_names, &facts.provider_names),
        sync_skip_names: skip,
        plugin_entries: plugin,
        provider_names_after_sync: after_sync,
    }
}
