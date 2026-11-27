//! Pure decision core for gateway PROFILE SCOPE and secret/identity resolution.
//!
//! Ported from the real Python sources, with every observable value injected:
//!
//! * `hermes_cli/profiles.py::profiles_to_serve` (~1091) and
//!   `_iter_named_profile_dirs` (~484) — default plus every live named profile
//!   dir; live means a valid id, a real dir, an identity marker, and no
//!   tombstone. Standalone/parked secondaries are opt-in for enumerators.
//! * `hermes_constants.py::_PROFILE_IDENTITY_MARKERS` / `named_profile_has_identity`
//!   (~411-420) — a dangling symlinked marker is still an identity claim; a
//!   regular directory named `config.yaml` is not. `PROFILE_ID_RE` and
//!   `_DELETED_PROFILES_DIR` are pinned below.
//! * `tui_gateway/AGENTS.md` § Profile scope — "default" means the LAUNCH home,
//!   never `~/.hermes`. An unscoped read of a secondary profile leaks launch
//!   credentials, so it is refused outright here. Scope is bound per profile
//!   *activity*, not per turn.
//! * `hermes_cli/profile_channels.py::ChannelKeyIndex.platform_for` (~309-336) —
//!   ownership-based channel-key stripping: declared keys win, longest prefix
//!   wins, and a prefix shared with tools is stripped only when the SOURCE ran
//!   that adapter (policy keys are always channel keys).
//! * `hermes_cli/gateway_migrate_guards.py::_AUTO_MIGRATION_GUARDS` (~154-170) —
//!   the auto-path-only refusals, in order, deduplicated like `dict.fromkeys`.
//!
//! # Purity
//!
//! No environment, clock, filesystem, config, store or socket read. Every fact
//! (marker states, home strings, uids, uids' presence, key names) is supplied by
//! the caller. Nothing here can resolve a launch-profile value for a secondary.
//!
//! # Deliberate hardening vs. Python
//!
//! `profiles_to_serve(multiplex=False)` in Python returns the active profile's
//! dir without checking liveness. The pure core refuses an unknown, invalid or
//! tombstoned active profile instead (reports it in `skipped`, with no entry).
//! Findings are structured decisions, not composed prose; the host renders them.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;

/// Python's `"default"` alias: the launch home, not `<root>/.hermes`.
pub const DEFAULT_PROFILE: &str = "default";
/// `hermes_constants._DELETED_PROFILES_DIR`.
pub const TOMBSTONE_DIR: &str = ".deleted";
/// `hermes_constants.PROFILE_ID_RE.pattern` (validated without a regex dep).
pub const PROFILE_ID_PATTERN: &str = r"^[a-z0-9][a-z0-9_-]{0,63}$";
/// `hermes_cli.profile_channels.GATEWAY_POLICY_ID`.
pub const GATEWAY_POLICY_ID: &str = "gateway";

/// `hermes_constants._PROFILE_IDENTITY_MARKERS`, in Python order.
pub const IDENTITY_MARKERS: [&str; 6] = [
    "config.yaml",
    ".env",
    "SOUL.md",
    "profile.yaml",
    "auth.json",
    "state.db",
];
/// `hermes_cli.profile_channels._GATEWAY_POLICY_KEYS`.
pub const GATEWAY_POLICY_KEYS: [&str; 2] = ["GATEWAY_ALLOW_ALL_USERS", "GATEWAY_ALLOWED_USERS"];
/// `hermes_cli.profile_channels._PLATFORM_ENV_PREFIX_ALIASES`.
pub const PLATFORM_PREFIX_ALIASES: [(&str, &str); 4] = [
    ("email", "EMAIL_"),
    ("qqbot", "QQ_"),
    ("relay", "GATEWAY_RELAY_"),
    ("sms", "TWILIO_"),
];
/// `hermes_cli.profile_channels._SHARED_WITH_TOOLS`.
pub const SHARED_WITH_TOOLS: [(&str, &str); 2] = [("sms", "TWILIO_"), ("email", "EMAIL_")];
/// `hermes_cli.profile_channels._POLICY_MARKERS`.
pub const POLICY_MARKERS: [&str; 5] = [
    "_ALLOWED_USERS",
    "_ALLOW_ALL_USERS",
    "_ALLOWED_CHATS",
    "_HOME_CHANNEL",
    "_HOME_ADDRESS",
];
/// `hermes_cli.profile_channels._GATEWAY_OWNER_KEYS`.
pub const GATEWAY_OWNER_KEYS: [&str; 2] = ["multiplex_profiles", "profile_routes"];
/// `hermes_cli.gateway_migrate_guards._AUTO_MIGRATION_GUARDS`, in Python order.
pub const AUTO_MIGRATION_GUARD_ORDER: [&str; 3] = [
    "_guard_service_domain",
    "_guard_unix_user",
    "_guard_home_tree",
];

/// Observable state of one identity marker. Both booleans are injected: a
/// dangling symlink has `is_file = false, is_symlink = true` and still counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct MarkerFact {
    pub is_file: bool,
    pub is_symlink: bool,
}

/// One `<launch_home>/profiles/<name>` directory as observed by the host.
/// Unknown marker names in `markers` are ignored (fail closed).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ProfileDirFact {
    pub name: String,
    pub is_dir: bool,
    /// Only keys in [`IDENTITY_MARKERS`] are read.
    pub markers: BTreeMap<String, MarkerFact>,
    /// `profiles/.deleted/<name>` exists.
    pub tombstoned: bool,
    /// `gateway.standalone: true` in the profile's own config.
    pub standalone: bool,
    /// `gateway.parked` marker exists.
    pub parked: bool,
}

impl ProfileDirFact {
    /// Retain only the pinned identity markers; a caller cannot smuggle in a
    /// new marker name through the wire shape.
    pub fn from_value(raw: &Value) -> Self {
        let mut markers = BTreeMap::new();
        if let Some(obj) = raw.get("markers").and_then(Value::as_object) {
            for (name, fact) in obj {
                if IDENTITY_MARKERS.contains(&name.as_str()) {
                    markers.insert(
                        name.to_string(),
                        MarkerFact {
                            is_file: fact
                                .get("is_file")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                            is_symlink: fact
                                .get("is_symlink")
                                .and_then(Value::as_bool)
                                .unwrap_or(false),
                        },
                    );
                }
            }
        }
        Self {
            name: string_field(raw, "name"),
            is_dir: bool_field(raw, "is_dir"),
            markers,
            tombstoned: bool_field(raw, "tombstoned"),
            standalone: bool_field(raw, "standalone"),
            parked: bool_field(raw, "parked"),
        }
    }
}

/// `hermes_constants.named_profile_has_identity`: any pinned marker that is a
/// file OR a symlink is an identity claim. Dangling links count.
pub fn named_profile_has_identity(dir: &ProfileDirFact) -> bool {
    IDENTITY_MARKERS.iter().any(|marker| {
        dir.markers
            .get(*marker)
            .is_some_and(|fact| fact.is_file || fact.is_symlink)
    })
}

/// `hermes_cli.profiles.normalize_profile_name`: trim, case-fold `default`,
/// otherwise lowercase. `None` is the one failure (empty / whitespace only).
pub fn normalize_profile_name(name: &str) -> Option<String> {
    let stripped = name.trim();
    if stripped.is_empty() {
        return None;
    }
    let canon = stripped.to_lowercase();
    if canon == DEFAULT_PROFILE {
        Some(DEFAULT_PROFILE.to_string())
    } else {
        Some(canon)
    }
}

/// `hermes_constants.PROFILE_ID_RE` without a regex dependency. Python's `$`
/// tolerates one trailing newline; that quirk is preserved here.
pub fn valid_profile_id(name: &str) -> bool {
    let name = name.strip_suffix('\n').unwrap_or(name);
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 || !is_lower_alnum(bytes[0]) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| is_lower_alnum(*b) || *b == b'_' || *b == b'-')
}

fn is_lower_alnum(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit()
}

fn named_home(launch_home: &str, name: &str) -> String {
    format!("{}/profiles/{name}", launch_home.trim_end_matches('/'))
}

/// Is this dir a live, resolvable named profile (the shared `profile_exists`
/// predicate)? parked is a *serving* decision, not a liveness one.
fn is_live_named(dir: &ProfileDirFact) -> bool {
    dir.is_dir && named_profile_has_identity(dir) && !dir.tombstoned
}

fn find_dir<'a>(dirs: &'a [ProfileDirFact], name: &str) -> Option<&'a ProfileDirFact> {
    dirs.iter().find(|dir| dir.name == name)
}

// --------------------------------------------------------------------------- #
// Family 1 — profiles_to_serve
// --------------------------------------------------------------------------- #

/// Inputs to the served-set decision. All directory facts are injected; the
/// host never reaches into the filesystem from this module.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct GatewayServeFacts {
    pub multiplex: bool,
    /// Injected `get_active_profile_name() or "default"`.
    pub active_profile: String,
    /// The launch home; `"default"` ALWAYS resolves here.
    pub launch_home: String,
    pub include_standalone: bool,
    pub include_parked: bool,
    /// Injected unsorted contents of `<launch_home>/profiles`.
    pub named_dirs: Vec<ProfileDirFact>,
}

impl GatewayServeFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            multiplex: bool_field(raw, "multiplex"),
            active_profile: string_field(raw, "active_profile"),
            launch_home: string_field(raw, "launch_home"),
            include_standalone: bool_field(raw, "include_standalone"),
            include_parked: bool_field(raw, "include_parked"),
            named_dirs: value_vec(raw, "named_dirs")
                .iter()
                .map(|dir| ProfileDirFact::from_value(dir))
                .collect(),
        }
    }
}

/// One `(profile_name, hermes_home)` pair plus which home it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatewayServeEntry {
    pub name: String,
    pub home: String,
    /// `"launch"` for default, `"named"` for a profile dir.
    pub kind: &'static str,
}

/// A dir observed but deliberately not served, with the first failing gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatewaySkippedDir {
    pub name: String,
    /// `not_a_directory | reserved_name | invalid_name | no_identity |
    /// tombstoned | standalone | parked | unknown_profile`
    pub reason: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatewayServeVerdict {
    pub entries: Vec<GatewayServeEntry>,
    pub skipped: Vec<GatewaySkippedDir>,
    pub count: usize,
}

/// `profiles_to_serve` as a pure decision. Deterministic: named entries are
/// sorted by id (Python `sorted(profiles_root.iterdir())`), skipped entries too.
pub fn profiles_to_serve(facts: &GatewayServeFacts) -> GatewayServeVerdict {
    let mut entries = Vec::new();
    let mut skipped = Vec::new();

    if !facts.multiplex {
        let raw = facts.active_profile.clone();
        match normalize_profile_name(&raw) {
            None => skipped.push(GatewaySkippedDir {
                name: raw,
                reason: "invalid_name",
            }),
            Some(canon) if canon == DEFAULT_PROFILE => entries.push(GatewayServeEntry {
                name: DEFAULT_PROFILE.to_string(),
                home: facts.launch_home.clone(),
                kind: "launch",
            }),
            Some(canon) => {
                if !valid_profile_id(&canon) {
                    skipped.push(GatewaySkippedDir {
                        name: canon,
                        reason: "invalid_name",
                    });
                } else {
                    match find_dir(&facts.named_dirs, &canon) {
                        Some(dir) if dir.tombstoned => skipped.push(GatewaySkippedDir {
                            name: canon,
                            reason: "tombstoned",
                        }),
                        Some(dir) if is_live_named(dir) => {
                            let home = named_home(&facts.launch_home, &canon);
                            entries.push(GatewayServeEntry {
                                name: canon,
                                home,
                                kind: "named",
                            });
                        }
                        _ => skipped.push(GatewaySkippedDir {
                            name: canon,
                            reason: "unknown_profile",
                        }),
                    }
                }
            }
        }
    } else {
        entries.push(GatewayServeEntry {
            name: DEFAULT_PROFILE.to_string(),
            home: facts.launch_home.clone(),
            kind: "launch",
        });
        let mut dirs: Vec<&ProfileDirFact> = facts.named_dirs.iter().collect();
        dirs.sort_by(|a, b| a.name.cmp(&b.name));
        for dir in dirs {
            let reason = if !dir.is_dir {
                Some("not_a_directory")
            } else if dir.name == DEFAULT_PROFILE {
                Some("reserved_name")
            } else if !valid_profile_id(&dir.name) {
                Some("invalid_name")
            } else if !named_profile_has_identity(dir) {
                Some("no_identity")
            } else if dir.tombstoned {
                Some("tombstoned")
            } else if !facts.include_standalone && dir.standalone {
                Some("standalone")
            } else if !facts.include_parked && dir.parked {
                Some("parked")
            } else {
                None
            };
            match reason {
                Some(reason) => skipped.push(GatewaySkippedDir {
                    name: dir.name.clone(),
                    reason,
                }),
                None => entries.push(GatewayServeEntry {
                    name: dir.name.clone(),
                    home: named_home(&facts.launch_home, &dir.name),
                    kind: "named",
                }),
            }
        }
    }

    let count = entries.len();
    GatewayServeVerdict {
        entries,
        skipped,
        count,
    }
}

// --------------------------------------------------------------------------- #
// Family 2 — resolve_profile / scope binding
// --------------------------------------------------------------------------- #

/// Inputs to one "which home and which scope does this read run in" decision.
/// `bound_scope_profile` / `caller_profile` are opaque profile-id stamps, never
/// home paths or secret values.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct GatewayResolveFacts {
    pub multiplex_active: bool,
    /// Raw requested name (`"default"` alias allowed).
    pub requested_profile: String,
    pub launch_home: String,
    pub named_dirs: Vec<ProfileDirFact>,
    /// Installed secret scope owner; `None` means no scope installed.
    pub bound_scope_profile: Option<String>,
    /// Stamp of the task doing the read; `None` means "the bound owner".
    pub caller_profile: Option<String>,
    /// Caller stamps whose inherited scope may be read (copy_context children).
    pub inherited_profiles: Vec<String>,
    /// The read is performed with no profile scope bound at all.
    pub unscoped: bool,
    /// Opaque env key name; no value is ever carried.
    pub requested_key: String,
    /// Injected answer "the owning home's scope can satisfy this key".
    pub key_in_scope: bool,
}

impl GatewayResolveFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            multiplex_active: bool_field(raw, "multiplex_active"),
            requested_profile: string_field(raw, "requested_profile"),
            launch_home: string_field(raw, "launch_home"),
            named_dirs: value_vec(raw, "named_dirs")
                .iter()
                .map(|dir| ProfileDirFact::from_value(dir))
                .collect(),
            bound_scope_profile: opt_string_field(raw, "bound_scope_profile"),
            caller_profile: opt_string_field(raw, "caller_profile"),
            inherited_profiles: string_vec(raw, "inherited_profiles"),
            unscoped: bool_field(raw, "unscoped"),
            requested_key: string_field(raw, "requested_key"),
            key_in_scope: bool_field(raw, "key_in_scope"),
        }
    }
}

/// The scope-binding half of the decision, separate so a host can bind a scope
/// before doing any work. Never returns a foreign home on a refusal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatewayBindingDecision {
    /// `bind_named | bind_launch | deny_unscoped | deny_cross_profile |
    /// refuse_unknown | refuse_tombstoned | refuse_parked | deny_invalid`
    pub action: &'static str,
    /// Empty on every refusal: a denied read must not be able to use a home.
    pub home: String,
    /// `named | launch | none`.
    pub kind: &'static str,
}

/// Pure scope-binding decision.
///
/// Order is fail-closed: name validity, liveness, unscoped guard, then
/// cross-profile authorization. The unscoped guard is checked BEFORE any
/// credential lookup: under multiplexing an unscoped read would resolve from
/// `os.environ`, which holds the launch profile's values.
pub fn scope_binding(facts: &GatewayResolveFacts) -> GatewayBindingDecision {
    let deny = |action: &'static str| GatewayBindingDecision {
        action,
        home: String::new(),
        kind: "none",
    };

    let Some(canon) = normalize_profile_name(&facts.requested_profile) else {
        return deny("deny_invalid");
    };

    if canon == DEFAULT_PROFILE {
        // The launch profile is itself a profile; its own env IS its value.
        return GatewayBindingDecision {
            action: "bind_launch",
            home: facts.launch_home.clone(),
            kind: "launch",
        };
    }
    if !valid_profile_id(&canon) {
        return deny("deny_invalid");
    }

    let Some(dir) = find_dir(&facts.named_dirs, &canon) else {
        return deny("refuse_unknown");
    };
    if dir.tombstoned {
        return deny("refuse_tombstoned");
    }
    if !is_live_named(dir) {
        return deny("refuse_unknown");
    }
    if dir.parked {
        return deny("refuse_parked");
    }

    if facts.multiplex_active && facts.unscoped {
        // Never borrow launch credentials for a served secondary.
        return deny("deny_unscoped");
    }

    let authorized = match &facts.bound_scope_profile {
        Some(bound) => {
            bound == &canon
                && (match &facts.caller_profile {
                    None => true,
                    Some(caller) => {
                        caller == bound || facts.inherited_profiles.iter().any(|p| p == caller)
                    }
                })
        }
        // No scope installed is legal only in single-profile mode, where the
        // process env is the served profile's own value.
        None => !facts.multiplex_active,
    };
    if !authorized {
        return deny("deny_cross_profile");
    }

    GatewayBindingDecision {
        action: "bind_named",
        home: named_home(&facts.launch_home, &canon),
        kind: "named",
    }
}

/// The full verdict of [`scope_binding`] plus whether the requested key may be
/// read. `key_available` is false on every refusal, so a caller cannot treat a
/// denied home as a source of key material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatewayProfileVerdict {
    /// Stable wire name: `served | launch_home | invalid_name | unknown_profile
    /// | tombstoned | parked | unscoped_denied | cross_profile_denied`
    pub verdict: &'static str,
    pub home: String,
    pub kind: &'static str,
    pub scope: &'static str,
    pub key_available: bool,
}

impl GatewayProfileVerdict {
    pub fn as_str(&self) -> &'static str {
        self.verdict
    }

    /// True only when a home and its scope were both granted.
    pub fn is_served(&self) -> bool {
        matches!(self.verdict, "served" | "launch_home")
    }
}

/// Pure `resolve_profile`: which home this read runs in and whether the key may
/// be resolved there. No env/fs/store read; only the injected facts decide.
pub fn resolve_profile(facts: &GatewayResolveFacts) -> GatewayProfileVerdict {
    let binding = scope_binding(facts);
    let verdict = match binding.action {
        "bind_named" => "served",
        "bind_launch" => "launch_home",
        "deny_unscoped" => "unscoped_denied",
        "deny_cross_profile" => "cross_profile_denied",
        "refuse_unknown" => "unknown_profile",
        "refuse_tombstoned" => "tombstoned",
        "refuse_parked" => "parked",
        _ => "invalid_name",
    };
    let granted = binding.action == "bind_named" || binding.action == "bind_launch";
    GatewayProfileVerdict {
        verdict,
        home: binding.home,
        kind: binding.kind,
        scope: binding.action,
        key_available: granted && facts.key_in_scope,
    }
}

// --------------------------------------------------------------------------- #
// Family 3 — channel key ownership / clone stripping
// --------------------------------------------------------------------------- #

/// Injected inventory of the SOURCE profile, evaluated in its plugin scope.
/// Key names are opaque; no `.env` value is ever carried.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct GatewayChannelFacts {
    /// `source_dir is not None`. With no source, all shared prefixes are active
    /// (Python's historical strip behaviour).
    pub source_present: bool,
    /// `ChannelKeyIndex.platforms`, already sorted by the host.
    pub platforms: Vec<String>,
    /// `declared_channel_env_keys`: exact key -> owning platform.
    pub declared_keys: BTreeMap<String, String>,
    /// `_policy_env_keys` for this source scope.
    pub policy_keys: BTreeSet<String>,
    /// `_shared_with_tools` (tool prefixes + left-core + plugin prefixes).
    pub shared_prefixes: BTreeMap<String, Vec<String>>,
    /// `platforms.<pid>.enabled` as stated by the source config: Some(bool) or
    /// None when the key is absent.
    pub explicit_enabled: BTreeMap<String, Option<bool>>,
    /// Keys with a non-empty value in the source `.env`.
    pub env_present_keys: BTreeSet<String>,
    /// `credential_sets[pid]`: all must be present to auto-enable that adapter.
    pub credential_sets: BTreeMap<String, Vec<String>>,
    /// Keys to judge, in file order.
    pub env_keys: Vec<String>,
}

impl GatewayChannelFacts {
    pub fn from_value(raw: &Value) -> Self {
        let mut declared_keys = BTreeMap::new();
        if let Some(obj) = raw.get("declared_keys").and_then(Value::as_object) {
            for (key, pid) in obj {
                declared_keys.insert(key.to_string(), string_field_on(pid));
            }
        }
        let mut explicit_enabled = BTreeMap::new();
        if let Some(obj) = raw.get("explicit_enabled").and_then(Value::as_object) {
            for (pid, flag) in obj {
                explicit_enabled.insert(pid.to_string(), flag.as_bool());
            }
        }
        let mut shared_prefixes = BTreeMap::new();
        if let Some(obj) = raw.get("shared_prefixes").and_then(Value::as_object) {
            for (pid, prefixes) in obj {
                shared_prefixes.insert(
                    pid.to_string(),
                    prefixes
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                );
            }
        }
        let mut credential_sets = BTreeMap::new();
        if let Some(obj) = raw.get("credential_sets").and_then(Value::as_object) {
            for (pid, keys) in obj {
                credential_sets.insert(
                    pid.to_string(),
                    keys.as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default(),
                );
            }
        }
        Self {
            source_present: bool_field(raw, "source_present"),
            platforms: string_vec(raw, "platforms"),
            declared_keys,
            policy_keys: string_vec(raw, "policy_keys").into_iter().collect(),
            shared_prefixes,
            explicit_enabled,
            env_present_keys: string_vec(raw, "env_present_keys").into_iter().collect(),
            credential_sets,
            env_keys: string_vec(raw, "env_keys"),
        }
    }
}

/// `ChannelKeyIndex._shared_adapters_active`: shared prefixes belong to the
/// channel only while the source explicitly enabled the adapter, or a complete
/// credential set auto-enabled it and it was not explicitly disabled.
pub fn shared_adapters_active(facts: &GatewayChannelFacts) -> BTreeSet<String> {
    let mut active = BTreeSet::new();
    if !facts.source_present {
        for pid in facts.shared_prefixes.keys() {
            active.insert(pid.to_string());
        }
        return active;
    }
    for pid in facts.shared_prefixes.keys() {
        match facts.explicit_enabled.get(pid) {
            Some(Some(true)) => {
                active.insert(pid.to_string());
            }
            Some(Some(false)) => {}
            _ => {
                if let Some(creds) = facts.credential_sets.get(pid) {
                    if !creds.is_empty()
                        && creds.iter().all(|key| facts.env_present_keys.contains(key))
                    {
                        active.insert(pid.to_string());
                    }
                }
            }
        }
    }
    active
}

/// One canonical prefix and its historical aliases.
pub fn platform_env_prefixes(platform_id: &str) -> Vec<String> {
    let mut prefixes = vec![format!("{}_", platform_id.to_uppercase().replace('-', "_"))];
    for (pid, alias) in PLATFORM_PREFIX_ALIASES {
        if pid == platform_id {
            prefixes.push(alias.to_string());
        }
    }
    prefixes
}

/// `(prefix, platform)` pairs in Python's generation order, stably sorted by
/// descending prefix length so `WECOM_CALLBACK_` beats `WECOM_`.
pub fn channel_prefix_index(facts: &GatewayChannelFacts) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for pid in &facts.platforms {
        let mut prefixes = platform_env_prefixes(pid);
        if let Some(extra) = facts.shared_prefixes.get(pid) {
            for prefix in extra {
                if !prefixes.contains(prefix) {
                    prefixes.push(prefix.to_string());
                }
            }
        }
        for prefix in prefixes {
            pairs.push((prefix, pid.to_string()));
        }
    }
    pairs.sort_by_key(|pair| std::cmp::Reverse(pair.0.len()));
    pairs
}

fn is_policy_key(key: &str, facts: &GatewayChannelFacts) -> bool {
    facts.policy_keys.contains(key) || POLICY_MARKERS.iter().any(|marker| key.contains(marker))
}

/// Pure mirror of `ChannelKeyIndex.platform_for`. `None` = not a channel key;
/// a tool credential whose adapter was not active is deliberately `None`.
pub fn platform_for(
    key: &str,
    index: &[(String, String)],
    facts: &GatewayChannelFacts,
    active: &BTreeSet<String>,
) -> Option<String> {
    // Python uses `declared.get(key) or next(...)`: an empty declared value is
    // falsy and falls through to prefix matching.
    if let Some(pid) = facts.declared_keys.get(key).filter(|pid| !pid.is_empty()) {
        return Some(pid.to_string());
    }
    let (_, pid) = index
        .iter()
        .find(|(prefix, _)| key.starts_with(prefix.as_str()))?;
    if let Some(shared) = facts.shared_prefixes.get(pid) {
        if shared.iter().any(|prefix| key.starts_with(prefix.as_str()))
            && !active.contains(pid)
            && !is_policy_key(key, facts)
        {
            return None;
        }
    }
    Some(pid.to_string())
}

/// One key removed from a cloned `.env`, attributed to its owning platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatewayRemovedKey {
    pub key: String,
    pub platform: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GatewayChannelStrip {
    /// Keys that survive the clone (model/provider/tool keys, inactive shared
    /// credentials, non-channel keys). Input order preserved.
    pub kept: Vec<String>,
    /// Channel keys dropped, in input order.
    pub removed: Vec<GatewayRemovedKey>,
    /// Non-gateway platforms seen in `removed`, sorted (mirrors
    /// `channel_platforms_configured`).
    pub platforms_configured: Vec<String>,
    pub stripped: bool,
}

/// Pure clone strip decision: `strip_channel_env_file` + the ownership rule of
/// `ChannelKeyIndex`. Judge every key; never invent a platform for an unknown
/// prefix, and never strip an inactive shared tool credential.
pub fn strip_shared_channel_keys(facts: &GatewayChannelFacts) -> GatewayChannelStrip {
    let active = shared_adapters_active(facts);
    let index = channel_prefix_index(facts);
    let mut kept = Vec::new();
    let mut removed = Vec::new();
    let mut configured = BTreeSet::new();
    for key in &facts.env_keys {
        match platform_for(key, &index, facts, &active) {
            None => kept.push(key.to_string()),
            Some(platform) => {
                if platform != GATEWAY_POLICY_ID {
                    configured.insert(platform.clone());
                }
                removed.push(GatewayRemovedKey {
                    key: key.to_string(),
                    platform,
                });
            }
        }
    }
    let stripped = !removed.is_empty();
    GatewayChannelStrip {
        kept,
        removed,
        platforms_configured: configured.into_iter().collect(),
        stripped,
    }
}

// --------------------------------------------------------------------------- #
// Family 4 — auto multiplex-migration guards
// --------------------------------------------------------------------------- #

/// One standalone secondary as the auto-migration hook observes it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct GatewayMigrationProfile {
    pub name: String,
    /// Installed service kinds (systemd/launchd/windows-task/...).
    pub services: Vec<String>,
    /// Resolved process owner uid, `None` when unknown.
    pub uid: Option<i64>,
    pub has_system_unit: bool,
    /// HERMES_HOME pinned by the installed unit, if any.
    pub runtime_home: Option<String>,
    pub home: String,
}

impl GatewayMigrationProfile {
    fn from_value(raw: &Value) -> Self {
        Self {
            name: string_field(raw, "name"),
            services: string_vec(raw, "services"),
            uid: raw.get("uid").and_then(Value::as_i64),
            has_system_unit: bool_field(raw, "has_system_unit"),
            runtime_home: opt_string_field(raw, "runtime_home"),
            home: string_field(raw, "home"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct GatewayMigrationFacts {
    pub default_home: String,
    pub target_service_kind: Option<String>,
    pub default_services: Vec<String>,
    pub default_uid: Option<i64>,
    pub default_has_system_unit: bool,
    pub standalones: Vec<GatewayMigrationProfile>,
}

impl GatewayMigrationFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            default_home: string_field(raw, "default_home"),
            target_service_kind: opt_string_field(raw, "target_service_kind"),
            default_services: string_vec(raw, "default_services"),
            default_uid: raw.get("default_uid").and_then(Value::as_i64),
            default_has_system_unit: bool_field(raw, "default_has_system_unit"),
            standalones: value_vec(raw, "standalones")
                .iter()
                .map(|profile| GatewayMigrationProfile::from_value(profile))
                .collect(),
        }
    }
}

/// A structured auto-path refusal. The host composes the human notice; this
/// module only decides which guard fired, for which profile, with which facts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GatewayFinding {
    pub profile: String,
    /// `ambiguous_service | service_domain | unresolved_principal |
    /// default_unresolved_principal | privilege_boundary | home_tree`
    pub kind: &'static str,
    pub services: Vec<String>,
    pub reference: Vec<String>,
    pub uid: Option<i64>,
    pub default_uid: Option<i64>,
    pub home: String,
    pub runtime_home: String,
}

fn base_finding(profile: &GatewayMigrationProfile) -> GatewayFinding {
    GatewayFinding {
        profile: profile.name.clone(),
        kind: "",
        services: Vec::new(),
        reference: Vec::new(),
        uid: None,
        default_uid: None,
        home: String::new(),
        runtime_home: String::new(),
    }
}

fn same_service_set(left: &[String], right: &[String]) -> bool {
    let left: BTreeSet<&str> = left.iter().map(String::as_str).collect();
    let right: BTreeSet<&str> = right.iter().map(String::as_str).collect();
    left == right
}

/// Pure `pathlib.Path.is_relative_to` for already-resolved injected paths.
/// Both separators are accepted; `.` components are ignored. Case folding and
/// `..` resolution belong to the host that produced the fact strings.
fn is_relative_to(path: &str, root: &str) -> bool {
    fn parts(path: &str) -> Vec<&str> {
        path.split(['/', '\\'])
            .filter(|seg| !seg.is_empty() && *seg != ".")
            .collect()
    }
    let path = parts(path);
    let root = parts(root);
    path.len() >= root.len() && path.iter().zip(root.iter()).all(|(a, b)| a == b)
}

fn guard_service_domain(
    facts: &GatewayMigrationFacts,
    profile: &GatewayMigrationProfile,
) -> Option<GatewayFinding> {
    let mut finding = base_finding(profile);
    if profile.services.len() > 1 {
        finding.kind = "ambiguous_service";
        finding.services = profile.services.clone();
        return Some(finding);
    }
    let target: Vec<String> = facts
        .target_service_kind
        .as_deref()
        .map(|kind| vec![kind.to_string()])
        .unwrap_or_default();
    let reference = if facts.default_services.is_empty() {
        target
    } else {
        facts.default_services.clone()
    };
    if same_service_set(&profile.services, &reference) {
        return None;
    }
    finding.kind = "service_domain";
    finding.services = profile.services.clone();
    finding.reference = reference;
    Some(finding)
}

fn guard_unix_user(
    facts: &GatewayMigrationFacts,
    profile: &GatewayMigrationProfile,
) -> Option<GatewayFinding> {
    let mut finding = base_finding(profile);
    finding.uid = profile.uid;
    finding.default_uid = facts.default_uid;
    if facts.default_uid.is_none() && facts.default_has_system_unit {
        finding.kind = "default_unresolved_principal";
        return Some(finding);
    }
    if profile.uid.is_none() && profile.has_system_unit {
        finding.kind = "unresolved_principal";
        return Some(finding);
    }
    match (profile.uid, facts.default_uid) {
        (Some(uid), Some(default_uid)) if uid != default_uid => {
            finding.kind = "privilege_boundary";
            Some(finding)
        }
        _ => None,
    }
}

fn guard_home_tree(
    facts: &GatewayMigrationFacts,
    profile: &GatewayMigrationProfile,
) -> Option<GatewayFinding> {
    let profiles_root = format!("{}/profiles", facts.default_home.trim_end_matches('/'));
    let runtime = profile.runtime_home.as_deref().unwrap_or(&profile.home);
    if is_relative_to(runtime, &profiles_root) {
        return None;
    }
    let mut finding = base_finding(profile);
    finding.kind = "home_tree";
    finding.home = profile.home.clone();
    finding.runtime_home = runtime.to_string();
    Some(finding)
}

/// `auto_migration_blockers`: every guard in `_AUTO_MIGRATION_GUARDS` order for
/// every standalone, deduplicated by first occurrence like `dict.fromkeys`.
pub fn auto_migration_blockers(facts: &GatewayMigrationFacts) -> Vec<GatewayFinding> {
    let mut findings: Vec<GatewayFinding> = Vec::new();
    for profile in &facts.standalones {
        type Guard = fn(&GatewayMigrationFacts, &GatewayMigrationProfile) -> Option<GatewayFinding>;
        for guard in [
            guard_service_domain as Guard,
            guard_unix_user as Guard,
            guard_home_tree as Guard,
        ] {
            if let Some(finding) = guard(facts, profile) {
                if !findings.contains(&finding) {
                    findings.push(finding);
                }
            }
        }
    }
    findings
}

// --------------------------------------------------------------------------- #
// Wire helpers + unit tests
// --------------------------------------------------------------------------- #

fn string_field(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Used for a JSON string map's values, where the value is itself the string.
fn string_field_on(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn opt_string_field(raw: &Value, key: &str) -> Option<String> {
    raw.get(key).and_then(Value::as_str).map(str::to_string)
}

fn bool_field(raw: &Value, key: &str) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn string_vec(raw: &Value, key: &str) -> Vec<String> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn value_vec<'a>(raw: &'a Value, key: &str) -> Vec<&'a Value> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn marker(is_file: bool, is_symlink: bool) -> MarkerFact {
        MarkerFact {
            is_file,
            is_symlink,
        }
    }

    fn dir(name: &str, marker_name: &str, fact: MarkerFact) -> ProfileDirFact {
        let mut markers = BTreeMap::new();
        markers.insert(marker_name.to_string(), fact);
        ProfileDirFact {
            name: name.to_string(),
            is_dir: true,
            markers,
            ..ProfileDirFact::default()
        }
    }

    #[test]
    fn dangling_symlink_is_an_identity_claim() {
        assert!(named_profile_has_identity(&dir(
            "a",
            ".env",
            marker(false, true)
        )));
        assert!(named_profile_has_identity(&dir(
            "a",
            "SOUL.md",
            marker(true, false)
        )));
        assert!(!named_profile_has_identity(&dir(
            "a",
            ".env",
            marker(false, false)
        )));
        // An unpinnted marker name never counts, even when present.
        let mut unknown = dir("a", "notes.txt", marker(true, true));
        unknown
            .markers
            .insert("auth.json".to_string(), marker(false, false));
        assert!(!named_profile_has_identity(&unknown));
    }

    #[test]
    fn multiplex_serves_only_live_named_dirs() {
        let facts = GatewayServeFacts {
            multiplex: true,
            launch_home: "/home/launch".to_string(),
            named_dirs: vec![
                dir("zoe", "config.yaml", marker(true, false)),
                dir("bob", ".env", marker(false, true)),
                dir("ghost", ".env", marker(false, false)),
                {
                    let mut d = dir("dead", "auth.json", marker(true, false));
                    d.tombstoned = true;
                    d
                },
                dir("default", "state.db", marker(true, false)),
                dir("UPPER", "config.yaml", marker(true, false)),
                dir("hermes", "config.yaml", marker(true, false)),
            ],
            ..GatewayServeFacts::default()
        };
        let verdict = profiles_to_serve(&facts);
        assert_eq!(verdict.count, 4);
        assert_eq!(verdict.entries[0].name, "default");
        assert_eq!(verdict.entries[0].home, "/home/launch");
        assert_eq!(verdict.entries[0].kind, "launch");
        assert_eq!(verdict.entries[1].name, "bob");
        assert_eq!(verdict.entries[1].home, "/home/launch/profiles/bob");
        // `hermes` is a pre-reserved *name*, not a dir filter: a real dir with
        // identity is served, exactly like Python's `_iter_named_profile_dirs`.
        assert_eq!(verdict.entries[2].name, "hermes");
        assert_eq!(verdict.entries[3].name, "zoe");
        assert_eq!(verdict.skipped.len(), 4);
    }

    #[test]
    fn unscoped_secondary_read_is_denied() {
        let facts = GatewayResolveFacts {
            multiplex_active: true,
            requested_profile: "alice".to_string(),
            launch_home: "/home/launch".to_string(),
            named_dirs: vec![dir("alice", ".env", marker(true, false))],
            unscoped: true,
            key_in_scope: true,
            ..GatewayResolveFacts::default()
        };
        let verdict = resolve_profile(&facts);
        assert_eq!(verdict.as_str(), "unscoped_denied");
        assert!(!verdict.is_served());
        assert!(!verdict.key_available);
        assert!(verdict.home.is_empty());
    }

    #[test]
    fn default_alias_resolves_to_the_launch_home() {
        let facts = GatewayResolveFacts {
            multiplex_active: true,
            requested_profile: " Default ".to_string(),
            launch_home: "/home/launch".to_string(),
            unscoped: true,
            key_in_scope: true,
            ..GatewayResolveFacts::default()
        };
        let verdict = resolve_profile(&facts);
        assert_eq!(verdict.as_str(), "launch_home");
        assert_eq!(verdict.home, "/home/launch");
        assert!(verdict.key_available);
    }

    #[test]
    fn foreign_scope_is_denied() {
        let facts = GatewayResolveFacts {
            multiplex_active: true,
            requested_profile: "alice".to_string(),
            launch_home: "/home/launch".to_string(),
            named_dirs: vec![dir("alice", ".env", marker(true, false))],
            bound_scope_profile: Some("bob".to_string()),
            key_in_scope: true,
            ..GatewayResolveFacts::default()
        };
        assert_eq!(resolve_profile(&facts).as_str(), "cross_profile_denied");
    }

    #[test]
    fn shared_tool_prefix_only_strips_when_source_ran_the_adapter() {
        let mut facts = GatewayChannelFacts {
            source_present: true,
            platforms: vec!["sms".to_string(), "telegram".to_string()],
            env_keys: vec![
                "TWILIO_ACCOUNT_SID".to_string(),
                "TELEGRAM_BOT_TOKEN".to_string(),
                "OPENAI_API_KEY".to_string(),
            ],
            shared_prefixes: [("sms".to_string(), vec!["TWILIO_".to_string()])]
                .into_iter()
                .collect(),
            credential_sets: [(
                "sms".to_string(),
                vec![
                    "TWILIO_ACCOUNT_SID".to_string(),
                    "TWILIO_AUTH_TOKEN".to_string(),
                ],
            )]
            .into_iter()
            .collect(),
            ..GatewayChannelFacts::default()
        };
        let inactive = strip_shared_channel_keys(&facts);
        assert_eq!(inactive.kept, vec!["TWILIO_ACCOUNT_SID", "OPENAI_API_KEY"]);
        assert_eq!(inactive.removed.len(), 1);
        assert_eq!(inactive.removed[0].key, "TELEGRAM_BOT_TOKEN");

        facts.explicit_enabled.insert("sms".to_string(), Some(true));
        let active = strip_shared_channel_keys(&facts);
        assert_eq!(active.kept, vec!["OPENAI_API_KEY"]);
        assert_eq!(active.removed.len(), 2);
        assert!(active.platforms_configured.contains(&"sms".to_string()));
    }

    #[test]
    fn migration_blocks_foreign_uid_and_home_tree() {
        let facts = GatewayMigrationFacts {
            default_home: "/home/launch".to_string(),
            default_services: vec!["systemd".to_string()],
            default_uid: Some(0),
            standalones: vec![GatewayMigrationProfile {
                name: "alice".to_string(),
                services: vec!["systemd".to_string()],
                uid: Some(1000),
                has_system_unit: false,
                runtime_home: Some("/srv/other".to_string()),
                home: "/home/launch/profiles/alice".to_string(),
            }],
            ..GatewayMigrationFacts::default()
        };
        let findings = auto_migration_blockers(&facts);
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].kind, "privilege_boundary");
        assert_eq!(findings[1].kind, "home_tree");
    }

    #[test]
    fn wire_helpers_ignore_unpinned_marker_names() {
        let raw = json!({"name": "alice", "is_dir": true, "markers": {
            "auth.json": {"is_file": true, "is_symlink": false},
            "bogus": {"is_file": true, "is_symlink": true}
        }, "tombstoned": false, "standalone": false, "parked": false});
        let dir = ProfileDirFact::from_value(&raw);
        assert_eq!(dir.markers.len(), 1);
        assert!(named_profile_has_identity(&dir));
    }
}
