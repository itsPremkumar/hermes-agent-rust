//! F8-profile-identity — pure, injected-facts ports of the profile identity,
//! config precedence and routing decisions that surround profile isolation.
//!
//! Profiles are independent islands (HX001/HX002). Every value this module
//! needs is supplied by the caller in [`ProfileFacts`]: names, home roots,
//! config layers, control-socket answers, routes and message discriminators are
//! all opaque facts. There is no environment read, no filesystem access, no
//! clock and no network call anywhere in this module — nothing here can
//! accidentally resolve the launch profile's value for a secondary profile.
//!
//! # What is ported, from where
//!
//! * `hermes_cli/profiles.py` — `normalize_profile_name`, `validate_profile_name`,
//!   `_canon_valid` and the path half of `get_profile_dir` (`derive_profile_home`).
//!   The canonical regex is `hermes_constants.PROFILE_ID_RE`, and the reserved
//!   set is `hermes_cli.profiles._RESERVED_NAMES`.
//! * `hermes_cli/cli_config_load.py::_merge_file_config` plus
//!   `hermes_cli/backup_restore.py::_get_config_path_value` — the defaults ← file
//!   config precedence ([`merged_config`], [`resolve_config_value`]).
//! * `hermes_cli/profiles_config.py::_migrate_profile_config_if_outdated` — the
//!   pure "should this copied config be migrated" decision
//!   ([`should_migrate_profile_config`]).
//! * `hermes_cli/profile_identity.py::_control_answer_failure` — which part of
//!   a gateway control-socket answer explains a failed identity settlement
//!   ([`control_answer_failure`]).
//! * `gateway/profile_routing.py` — `ProfileRoute` (`specificity`, `matches`),
//!   `_bot_profile_key`, `_coerce_route_id`, `parse_profile_routes`' ordering and
//!   `match_profile_route` ([`route_for_profile`]).
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * The durable rekey/purge I/O (`migrate_profile_identity`,
//!   `purge_profile_identity`), config file migration itself, `os.environ`
//!   overlays, `Path.resolve()`/`hermes_home_key()` caching, WhatsApp
//!   `lid-mapping-*.json` reads, and Python logger warnings. The machine
//!   reports decisions only; home roots and WhatsApp alias sets are injected.
//! * Python's `$` in the profile-id regex tolerates one trailing newline;
//!   [`validate_profile_name`] preserves that quirk. Its `casefold()` is
//!   approximated with Unicode lowercase for ASCII profile names.

use std::cmp::Reverse;
use std::collections::BTreeMap;

/// A config value carried as an opaque injected fact. `Null` doubles as
/// "missing" exactly like Python's `dict.get` in `_get_config_path_value`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigValue {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    List(Vec<ConfigValue>),
    Map(BTreeMap<String, ConfigValue>),
}

/// Outcome of the strict (already-normalized) profile-name validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileVerdict {
    /// Matches `hermes_constants.PROFILE_ID_RE` and is not reserved.
    Valid,
    /// Python's `validate_profile_name` early-returns for the `default` alias.
    Default,
    /// Empty, malformed, or not strict lowercase id characters.
    InvalidFormat,
    /// Matches the id regex but collides with an install/system name.
    Reserved,
}

impl ProfileVerdict {
    /// Stable wire name used by the parity fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Default => "default",
            Self::InvalidFormat => "invalid_format",
            Self::Reserved => "reserved",
        }
    }

    /// `Default` is an early-return success in Python, not a rejection.
    pub fn is_valid(self) -> bool {
        matches!(self, Self::Valid | Self::Default)
    }
}

/// The pure decision of `_migrate_profile_config_if_outdated`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigMigrationVerdict {
    /// Remote backend migrates in memory; no local config.yaml to touch.
    NoFileTooling,
    /// No copied config.yaml exists for the new profile.
    NoConfigFile,
    /// Schema already current; nothing to migrate.
    Current,
    /// Python would call `migrate_config(interactive=False, quiet=True)`.
    Migrate,
}

impl ConfigMigrationVerdict {
    /// Stable wire name used by the parity fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoFileTooling => "no_file_tooling",
            Self::NoConfigFile => "no_config_file",
            Self::Current => "current",
            Self::Migrate => "migrate",
        }
    }
}

/// A gateway control-socket answer, reduced to the fields
/// `_control_answer_failure` inspects. `repr` is the Python-formatting of a
/// dict with no reason field (or of a non-dict answer), supplied as a fact —
/// reimplementing Python `repr` is not part of this pure decision module.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ControlAnswer {
    #[default]
    Absent,
    Object {
        error: Option<String>,
        message: Option<String>,
        detail: Option<String>,
        repr: String,
    },
    Other(String),
}

/// A route discriminator before `gateway.profile_routing._coerce_route_id`.
/// YAML numbers arrive as `Int`, booleans/other types as the named variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteId {
    Null,
    Str(String),
    Int(i64),
    Bool(bool),
    /// Python `str(value)` of a float/other value, injected verbatim.
    Other(String),
}

/// The inbound event facts a route is matched against.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteMessage {
    pub platform: String,
    pub guild_id: Option<String>,
    pub chat_id: Option<String>,
    pub thread_id: Option<String>,
    pub parent_chat_id: Option<String>,
    /// Profile owning the receiving bot; `None` means the default bot.
    pub adapter_profile: Option<String>,
    pub user_id: Option<String>,
}

/// Pure mirror of `gateway.profile_routing.ProfileRoute`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileRoute {
    pub name: String,
    pub platform: String,
    pub profile: String,
    pub guild_id: Option<String>,
    pub chat_id: Option<String>,
    pub thread_id: Option<String>,
    pub enabled: bool,
    /// Already normalized by [`bot_profile_key`]; `None` = default bot.
    pub bot_profile: Option<String>,
    pub user_id: Option<String>,
}

impl ProfileRoute {
    /// `2*guild + 4*chat + 8*thread + 16*user` (Python `specificity`).
    pub fn specificity(&self) -> i32 {
        2 * i32::from(self.guild_id.is_some())
            + 4 * i32::from(self.chat_id.is_some())
            + 8 * i32::from(self.thread_id.is_some())
            + 16 * i32::from(self.user_id.is_some())
    }

    /// Conjunctive match; every discriminator the route declares must hold.
    pub fn matches(&self, msg: &RouteMessage, alias_groups: &[Vec<String>]) -> bool {
        if !self.enabled || self.platform != msg.platform {
            return false;
        }
        if bot_profile_key(self.bot_profile.as_deref())
            != bot_profile_key(msg.adapter_profile.as_deref())
        {
            return false;
        }
        if let Some(user_id) = &self.user_id {
            if user_id.trim().is_empty() || Some(user_id.as_str()) != msg.user_id.as_deref() {
                return false;
            }
        }
        if let Some(thread_id) = &self.thread_id {
            if !thread_id.is_empty() && Some(thread_id.as_str()) != msg.thread_id.as_deref() {
                return false;
            }
        }
        if let Some(chat_id) = &self.chat_id {
            if !chat_id.is_empty()
                && Some(chat_id.as_str()) != msg.chat_id.as_deref()
                && Some(chat_id.as_str()) != msg.parent_chat_id.as_deref()
                && !whatsapp_user_chat_ids_match(
                    &msg.platform,
                    chat_id,
                    msg.chat_id.as_deref(),
                    alias_groups,
                )
                && !whatsapp_user_chat_ids_match(
                    &msg.platform,
                    chat_id,
                    msg.parent_chat_id.as_deref(),
                    alias_groups,
                )
            {
                return false;
            }
        }
        match &self.guild_id {
            Some(guild_id) if !guild_id.is_empty() => {
                Some(guild_id.as_str()) == msg.guild_id.as_deref()
            }
            _ => true,
        }
    }
}

/// All inputs to an identity/config/routing decision, supplied by the host.
/// Strings are opaque identifiers, never values resolved from the environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProfileFacts {
    /// Raw profile name as received (title-cased labels allowed).
    pub profile_name: String,
    /// Injected default-profile home; only used for the `default` alias.
    pub hermes_home: String,
    /// Injected `profiles/` root; named homes are `<profiles_root>/<id>`.
    pub profiles_root: String,
    /// Config defaults layer (CLI built-ins).
    pub defaults: BTreeMap<String, ConfigValue>,
    /// Config file layer, which wins over defaults.
    pub file_config: BTreeMap<String, ConfigValue>,
    /// Injected `supports_file_tooling()` answer.
    pub supports_file_tooling: bool,
    /// Injected `config_exists(profile_dir / "config.yaml")` answer.
    pub config_file_present: bool,
    /// Injected `check_config_version()` pair.
    pub current_config_version: i64,
    pub latest_config_version: i64,
    /// Injected control-socket settlement answer.
    pub control_answer: ControlAnswer,
    /// Injected `parse_profile_routes` output (ids already coerced, names
    /// already normalized/validated, bot profiles already keyed).
    pub routes: Vec<ProfileRoute>,
    /// Injected WhatsApp phone/JID/LID alias groups (bridge mapping files are
    /// I/O and stay Python-owned).
    pub alias_groups: Vec<Vec<String>>,
    /// The inbound event to route.
    pub message: RouteMessage,
}

/// Strict validation mirroring `hermes_cli.profiles.validate_profile_name`.
/// Input is expected to have been normalized first; mixed case fails here by
/// design, exactly as in Python.
pub fn validate_profile_name(name: &str) -> ProfileVerdict {
    if name == "default" {
        return ProfileVerdict::Default;
    }
    if !matches_profile_id(name) {
        return ProfileVerdict::InvalidFormat;
    }
    if RESERVED_NAMES.contains(&name) {
        return ProfileVerdict::Reserved;
    }
    ProfileVerdict::Valid
}

/// `hermes_cli.profiles.normalize_profile_name`: trim, case-fold `default`,
/// otherwise lowercase. The only failure is an empty/whitespace-only name.
pub fn normalize_profile_name(name: &str) -> Result<String, ProfileVerdict> {
    let stripped = name.trim();
    if stripped.is_empty() {
        return Err(ProfileVerdict::InvalidFormat);
    }
    if stripped.to_lowercase() == "default" {
        return Ok("default".to_string());
    }
    Ok(stripped.to_lowercase())
}

/// `_canon_valid`: normalize then strict-validate, returning the canonical id.
pub fn derive_profile_id(facts: &ProfileFacts) -> Result<String, ProfileVerdict> {
    let canon = normalize_profile_name(&facts.profile_name)?;
    let verdict = validate_profile_name(&canon);
    if verdict.is_valid() {
        Ok(canon)
    } else {
        Err(verdict)
    }
}

/// The path half of `hermes_cli.profiles.get_profile_dir`, using the injected
/// roots. Deliberately differs from [`derive_profile_id`]: `get_profile_dir`
/// checks the regex only, so a pre-reserved `profiles/hermes` dir still resolves
/// and the `default` alias maps to the injected home, not `profiles/default`.
pub fn derive_profile_home(facts: &ProfileFacts) -> Result<String, ProfileVerdict> {
    let canon = normalize_profile_name(&facts.profile_name)?;
    if canon == "default" {
        return Ok(facts.hermes_home.clone());
    }
    if !matches_profile_id(&canon) {
        return Err(ProfileVerdict::InvalidFormat);
    }
    Ok(format!(
        "{}/{}",
        facts.profiles_root.trim_end_matches('/'),
        canon
    ))
}

/// `hermes_cli.cli_config_load._merge_file_config` as a pure value transform:
/// defaults ← file config, with the `model` string/dict promotion and the
/// root-level `max_turns` legacy fallback.
pub fn merged_config(facts: &ProfileFacts) -> BTreeMap<String, ConfigValue> {
    let mut merged = facts.defaults.clone();
    let file = &facts.file_config;

    if let Some(model_fact) = file.get("model") {
        if let Some(ConfigValue::Map(model_defaults)) = merged.get_mut("model") {
            match model_fact {
                ConfigValue::Str(value) => {
                    model_defaults.insert("default".to_string(), ConfigValue::Str(value.clone()));
                }
                ConfigValue::Map(overrides) => {
                    for (key, value) in overrides {
                        model_defaults.insert(key.clone(), value.clone());
                    }
                    if let (Some(ConfigValue::Str(legacy)), None) =
                        (overrides.get("model"), overrides.get("default"))
                    {
                        model_defaults
                            .insert("default".to_string(), ConfigValue::Str(legacy.clone()));
                    }
                }
                _ => {}
            }
        }
    }

    for (key, value) in file {
        if key == "model" {
            continue;
        }
        let deep_merge = matches!(
            (merged.get(key), value),
            (Some(ConfigValue::Map(_)), ConfigValue::Map(_))
        );
        let keep_default = matches!(
            (merged.get(key), value),
            (Some(ConfigValue::Map(_)), ConfigValue::Null)
        );
        if deep_merge {
            if let (Some(ConfigValue::Map(section)), ConfigValue::Map(overrides)) =
                (merged.get_mut(key), value)
            {
                for (nested_key, nested_value) in overrides {
                    section.insert(nested_key.clone(), nested_value.clone());
                }
            }
        } else if !keep_default {
            merged.insert(key.clone(), value.clone());
        }
    }

    if let Some(legacy) = file.get("max_turns") {
        let agent_supplies_max_turns = file.get("agent").is_some_and(|agent| {
            matches!(agent, ConfigValue::Map(section)
                if section.get("max_turns").is_some_and(|v| !matches!(v, ConfigValue::Null)))
        });
        if !agent_supplies_max_turns {
            if let Some(ConfigValue::Map(agent)) = merged.get_mut("agent") {
                agent.insert("max_turns".to_string(), legacy.clone());
            }
        }
    }
    merged
}

/// `hermes_cli.backup_restore._get_config_path_value` over the merged layers;
/// `key` is a dot-separated dotted path (`"agent.max_turns"`). A missing key or
/// a non-dict intermediate yields `ConfigValue::Null`, as in Python.
pub fn resolve_config_value(facts: &ProfileFacts, key: &str) -> ConfigValue {
    let merged = ConfigValue::Map(merged_config(facts));
    let parts: Vec<&str> = key.split('.').filter(|part| !part.is_empty()).collect();
    get_config_path(&merged, &parts)
}

/// The pure decision of `_migrate_profile_config_if_outdated`.
pub fn should_migrate_profile_config(facts: &ProfileFacts) -> ConfigMigrationVerdict {
    if !facts.supports_file_tooling {
        return ConfigMigrationVerdict::NoFileTooling;
    }
    if !facts.config_file_present {
        return ConfigMigrationVerdict::NoConfigFile;
    }
    if facts.current_config_version < facts.latest_config_version {
        ConfigMigrationVerdict::Migrate
    } else {
        ConfigMigrationVerdict::Current
    }
}

/// `hermes_cli.profile_identity._control_answer_failure`: the first truthy
/// reason field wins, else the injected repr, else "no response".
pub fn control_answer_failure(answer: &ControlAnswer) -> String {
    match answer {
        ControlAnswer::Absent => "no response from gateway control socket".to_string(),
        ControlAnswer::Other(repr) => repr.clone(),
        ControlAnswer::Object {
            error,
            message,
            detail,
            repr,
        } => {
            for candidate in [error.as_ref(), message.as_ref(), detail.as_ref()]
                .into_iter()
                .flatten()
            {
                if !candidate.is_empty() {
                    return (*candidate).clone();
                }
            }
            repr.clone()
        }
    }
}

/// `gateway.profile_routing._bot_profile_key`: `None` for the default profile.
/// The comparison is case-sensitive except for empty input, as in Python.
pub fn bot_profile_key(name: Option<&str>) -> Option<String> {
    let name = name.unwrap_or("").trim();
    if name.is_empty() || name == "default" {
        None
    } else {
        Some(name.to_string())
    }
}

/// `gateway.profile_routing._coerce_route_id`. Python's `bool` is an `int`
/// subclass but is never a valid id; its `str()` is injected verbatim here so
/// it can never silently match an inbound string.
pub fn coerce_route_id(value: RouteId) -> Option<String> {
    match value {
        RouteId::Null => None,
        RouteId::Str(string) => Some(string),
        RouteId::Int(number) => Some(number.to_string()),
        RouteId::Bool(flag) => Some(if flag { "True" } else { "False" }.to_string()),
        RouteId::Other(string) => Some(string),
    }
}

/// `gateway.profile_routing._is_whatsapp_non_user_chat`: group/broadcast/
/// newsletter JIDs are chats, not sender identities.
pub fn is_whatsapp_non_user_chat(chat_id: &str) -> bool {
    let lower = chat_id.trim().to_lowercase();
    !lower.is_empty()
        && (lower.ends_with("@g.us")
            || lower.ends_with("@broadcast")
            || lower.ends_with("@newsletter"))
}

/// First most-specific matching route (`parse_profile_routes` sorts descending,
/// `match_profile_route` returns the first hit). Stable sort keeps ties in the
/// injected order, as Python's stable `list.sort` does.
pub fn match_profile_route(facts: &ProfileFacts) -> Option<&ProfileRoute> {
    let mut ordered: Vec<&ProfileRoute> = facts.routes.iter().collect();
    ordered.sort_by_key(|route| Reverse(route.specificity()));
    ordered
        .into_iter()
        .find(|route| route.matches(&facts.message, &facts.alias_groups))
}

/// The profile a routed event runs in, or `None` for the default profile.
pub fn route_for_profile(facts: &ProfileFacts) -> Option<String> {
    match_profile_route(facts).map(|route| route.profile.clone())
}

const RESERVED_NAMES: [&str; 6] = ["default", "hermes", "test", "tmp", "root", "sudo"];

/// `hermes_constants.PROFILE_ID_RE` (`^[a-z0-9][a-z0-9_-]{0,63}$`) without a
/// regex dependency. Python's `$` also matches immediately before one trailing
/// newline, which `normalize_profile_name` would strip anyway; strict
/// `validate_profile_name` callers observe the same quirk.
fn matches_profile_id(name: &str) -> bool {
    let name = name.strip_suffix('\n').unwrap_or(name);
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 || !is_lower_alnum(bytes[0]) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|byte| is_lower_alnum(*byte) || *byte == b'_' || *byte == b'-')
}

fn is_lower_alnum(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit()
}

fn get_config_path(node: &ConfigValue, parts: &[&str]) -> ConfigValue {
    let mut current = node;
    for part in parts {
        match current {
            ConfigValue::Map(map) => match map.get(*part) {
                Some(next) => current = next,
                None => return ConfigValue::Null,
            },
            _ => return ConfigValue::Null,
        }
    }
    current.clone()
}

/// Pure alias equivalence, mirroring `_whatsapp_user_chat_ids_match` with
/// `expand_whatsapp_aliases` replaced by the injected alias groups.
fn whatsapp_user_chat_ids_match(
    platform: &str,
    left: &str,
    right: Option<&str>,
    alias_groups: &[Vec<String>],
) -> bool {
    let right = match right {
        Some(right) => right,
        None => return false,
    };
    if !matches!(
        platform.trim().to_lowercase().as_str(),
        "whatsapp" | "whatsapp_cloud"
    ) || left.is_empty()
        || right.is_empty()
        || is_whatsapp_non_user_chat(left)
        || is_whatsapp_non_user_chat(right)
    {
        return false;
    }
    if left == right {
        return true;
    }
    alias_groups.iter().any(|group| {
        group.iter().any(|alias| alias == left) && group.iter().any(|alias| alias == right)
    })
}
