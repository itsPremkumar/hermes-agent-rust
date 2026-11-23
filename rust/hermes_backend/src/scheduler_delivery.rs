//! Pure cron delivery target selection, confirmation verdicts and failure copy over injected facts.
//!
//! Rust port of the *decision cores* of `cron/scheduler_delivery.py` and
//! `cron/scheduler_failure_copy.py`:
//!
//! * [`delivery_target`] / [`delivery_targets`] — `_resolve_delivery_target` /
//!   `_resolve_delivery_targets`: normalize the deliver lane, split/expand routing tokens, resolve
//!   one target per token (origin, origin-less home fallback, user-written bare-platform home,
//!   explicit `platform:chat_id` with origin-thread adoption, bot-chat, `all` broadcast), then
//!   dedup by `(platform, chat_id, thread_id)` keeping the strongest mirror provenance.
//! * [`delivery_verdict`] — `_confirm_adapter_delivery` (confirmed / unverified / rejected) when a
//!   send was attempted, else `_unresolved_delivery_outcome` (no target is not a failure for
//!   `local` / `origin`, an error for anything else).
//! * [`failure_copy`] — `provider_failure_notice`, `generic_failure_notice`,
//!   `script_timeout_notice`, `inactivity_notice`, `blocked_config_notice` plus
//!   `_TRANSIENT_REASONS`.
//!
//! Small real helpers are also exported directly: [`normalize_deliver_value`],
//! [`parse_bot_chat_deliver_token`], [`resolve_origin`], [`target_matches_origin`],
//! [`target_mirror_eligible`], [`inchannel_seed_allowed`], [`should_wrap_cron_response`],
//! [`notify_enabled`], [`cron_mirror_delivery_enabled`], [`unresolved_delivery_outcome`],
//! [`confirm_adapter_delivery`] and [`transient_reason`].
//!
//! This module is deliberately a **pure decision layer**: no clock, environment, filesystem,
//! network, threads, sleeps, database or sends. Home channels, plugin platform inventory, the
//! send-directory result, the adapter's `SendResult`, the `failure_cause_gloss` and the
//! profile-aware output directory are all injected facts. A real Rust scheduler must bind the
//! owning profile scope before collecting those facts (see `gateway/AGENTS.md` § Profile scope).
//! Room-token delivery lives in `scheduler_delivery_room.py`, outside the two files in scope.
//!
//! Fixtures: `migration/fixtures/scheduler_delivery.json` (generator
//! `migration/gen_scheduler_delivery_fixtures.py`).

/// Raw `deliver` value, mirroring `_normalize_deliver_value`'s accepted shapes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DeliverValue {
    /// `None` or `""`; Python normalizes this to `"local"`.
    #[default]
    Local,
    /// A string such as `"origin"`, `"telegram:123"` or `"slack,telegram"`.
    Text(String),
    /// A list/tuple (MCP clients, hand-edited `jobs.json`) flattened into a comma string.
    Parts(Vec<String>),
}

impl DeliverValue {
    /// Port of `_normalize_deliver_value`: flatten lists, strip parts, `"local"` when empty.
    pub fn normalized(&self) -> String {
        normalize_deliver_value(self)
    }
}

/// A job's captured origin (`origin.platform` / `chat_id` / `thread_id`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliveryOrigin {
    pub platform: String,
    pub chat_id: String,
    pub thread_id: Option<String>,
}

/// A configured home channel: the injected result of `_get_home_target_chat_id` and
/// `_get_home_target_thread_id` for one platform, in `_iter_home_target_platforms` order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HomeTarget {
    pub platform: String,
    pub chat_id: String,
    pub thread_id: Option<String>,
}

/// The adapter's `SendResult`-like object, injected for `_confirm_adapter_delivery`.
///
/// `success: None` means the object has no `success` key/attribute (or is `None` itself); a
/// `delivered` of `Some(false)` rejects even a truthy `success`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SendResultFacts {
    pub success: Option<bool>,
    pub delivered: Option<bool>,
    pub message_id: Option<String>,
    pub raw_response: Option<String>,
}

/// Every external fact the delivery decisions read. No field is derived from the environment.
#[derive(Debug, Clone, Default)]
pub struct DeliveryFacts {
    // --- lane / routing (cron/scheduler_delivery.py) ------------------------------------------
    /// The job's raw `deliver` value.
    pub deliver: DeliverValue,
    /// Resolve the failure lane instead (`_delivery_lane_value(for_failure=True)`).
    pub for_failure: bool,
    /// The job's `failure_deliver` override; used only when `for_failure` and non-empty.
    pub failure_deliver: Option<String>,
    /// Raw `job["origin"]`; `None` for an API/script job. The non-push filter is applied by
    /// [`resolve_origin`].
    pub origin: Option<DeliveryOrigin>,
    /// Home channels that exist, in `_iter_home_target_platforms` priority order.
    pub home_targets: Vec<HomeTarget>,
    /// Platforms with a cron delivery env var (injected `_is_known_delivery_platform` answer).
    pub known_platforms: Vec<String>,
    /// Local profiles that exist, already canonicalized by `normalize_profile_name`.
    pub bot_profiles: Vec<String>,
    /// Injected `resolve_send_target(platform, rest)` triple for an explicit `platform:chat_id`.
    pub explicit_chat: Option<String>,
    pub explicit_thread: Option<String>,
    pub explicit_error: Option<String>,
    /// Injected Slack home chat / home thread used by `_origin_thread_is_stale`.
    pub slack_home_chat: Option<String>,
    pub slack_home_thread: Option<String>,

    // --- confirmation / outcome --------------------------------------------------------------
    /// Whether a send was attempted. When false, `_unresolved_delivery_outcome` decides the
    /// verdict; when true, `_confirm_adapter_delivery` does.
    pub send_attempted: bool,
    /// Injected adapter `SendResult`; `None` means the adapter returned no result at all.
    pub send_result: Option<SendResultFacts>,

    // --- gates -------------------------------------------------------------------------------
    /// `cron.delivery.notify` is false only when explicitly set to false.
    pub notify_false: bool,
    /// Global `cron.mirror_delivery`.
    pub mirror_enabled: bool,
    /// Per-job `attach_to_session` (beats the global mirror flag).
    pub attach_to_session: Option<bool>,
    /// Whether the target chat is a DM (DM session keys omit `user_id`).
    pub is_dm: bool,
    /// The real replying user id (group session keys are user-isolated).
    pub reply_user_id: Option<String>,
    /// Per-job `wrap_response` override.
    pub job_wrap_response: Option<bool>,
    /// Global `cron.wrap_response`.
    pub config_wrap_response: bool,

    // --- failure / retry copy (cron/scheduler_failure_copy.py) --------------------------------
    pub failure_kind: FailureCopyKind,
    /// A `FailoverReason` value (e.g. `"auth"`, `"rate_limit"`, `"unknown"`).
    pub failure_reason: String,
    /// Injected `_provider_failure_cause(reason)`; `None` means "not provider-shaped".
    pub provider_cause: Option<String>,
    /// The scheduler's backup-provider phrase for transient reasons.
    pub backup_provider_phrase: String,
    /// Injected `relogin_command_hint(provider)` (only the auth template uses it).
    pub relogin_hint: String,
    pub job_name: String,
    pub job_id: String,
    pub cleaned_error: String,
    pub reason_text: String,
    /// Injected `cron_output_dir_display(job_id)` — no path/env read occurs here.
    pub output_dir: String,
}

/// A resolved delivery target, mirroring the dict returned by `_resolve_delivery_target`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliveryTarget {
    pub platform: String,
    pub chat_id: String,
    pub thread_id: Option<String>,
    /// `_resolved_from` provenance: `origin`, `origin_fallback`, `home`, `explicit`, or empty.
    pub resolved_from: String,
}

/// The real outcome vocabulary of `_confirm_adapter_delivery` / `_unresolved_delivery_outcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryVerdict {
    /// `_confirm_adapter_delivery` true with a `message_id` or `raw_response`.
    Confirmed,
    /// True but with no delivery evidence — logged as delivered but UNVERIFIED.
    Unverified,
    /// False: no `success`, a `delivered: false`, or the adapter returned no result.
    Rejected,
    /// No target resolved and `_unresolved_delivery_outcome` returned `None` (`local`/`origin`).
    NoTarget,
    /// `_unresolved_delivery_outcome` returned an error string.
    Unresolved,
}

impl DeliveryVerdict {
    /// Stable machine-readable verdict string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Unverified => "unverified",
            Self::Rejected => "rejected",
            Self::NoTarget => "no_target",
            Self::Unresolved => "unresolved",
        }
    }
}

/// Which real notice builder produces a failure copy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FailureCopyKind {
    Provider,
    #[default]
    Generic,
    ScriptTimeout,
    Inactivity,
    BlockedConfig,
}

impl FailureCopyKind {
    /// Stable machine-readable kind string, matching the fixture vocabulary.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Provider => "provider",
            Self::Generic => "generic",
            Self::ScriptTimeout => "script_timeout",
            Self::Inactivity => "inactivity",
            Self::BlockedConfig => "blocked_config",
        }
    }
}

/// The result of [`failure_copy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailureCopy {
    pub kind: FailureCopyKind,
    /// The notice text; `None` when `provider_failure_notice` says the reason is not provider-shaped.
    pub text: Option<String>,
    /// Whether the reason is in `_TRANSIENT_REASONS` and gets the backup-provider clause.
    pub transient: bool,
}

/// Port of `_normalize_deliver_value`.
pub fn normalize_deliver_value(value: &DeliverValue) -> String {
    match value {
        DeliverValue::Local => "local".to_string(),
        DeliverValue::Text(text) => {
            if text.is_empty() {
                "local".to_string()
            } else {
                text.clone()
            }
        }
        DeliverValue::Parts(parts) => {
            let cleaned: Vec<&str> = parts
                .iter()
                .map(|part| part.trim())
                .filter(|part| !part.is_empty())
                .collect();
            if cleaned.is_empty() {
                "local".to_string()
            } else {
                cleaned.join(",")
            }
        }
    }
}

/// Port of `_delivery_lane_value`: the failure override when requested and non-empty.
fn job_deliver_value(facts: &DeliveryFacts) -> DeliverValue {
    if facts.for_failure {
        let override_value = facts.failure_deliver.as_deref().unwrap_or("");
        if !override_value.trim().is_empty() {
            return DeliverValue::Text(override_value.to_string());
        }
    }
    facts.deliver.clone()
}

/// The normalized lane the delivery decision reads.
pub fn delivery_lane(facts: &DeliveryFacts) -> String {
    normalize_deliver_value(&job_deliver_value(facts))
}

/// Port of `parse_bot_chat_deliver_token`: `bot-chat` → own profile, `bot-chat:<name>` → name.
pub fn parse_bot_chat_deliver_token(part: &str) -> Option<String> {
    const PLATFORM: &str = "bot-chat";
    let raw = part.trim();
    let lowered = raw.to_ascii_lowercase();
    if lowered == PLATFORM {
        return Some(String::new());
    }
    let prefix = "bot-chat:";
    if lowered.starts_with(prefix) {
        return Some(raw[prefix.len()..].trim().to_string());
    }
    None
}

/// Port of `_resolve_origin`: non-dict / incomplete / non-push origins are treated as missing.
pub fn resolve_origin(facts: &DeliveryFacts) -> Option<DeliveryOrigin> {
    let origin = facts.origin.as_ref()?;
    if origin.platform.is_empty() || origin.chat_id.is_empty() {
        return None;
    }
    if origin.platform.eq_ignore_ascii_case("api_server") {
        return None;
    }
    Some(origin.clone())
}

/// Port of `_target_matches_origin`, including the pinned-origin-thread rule.
pub fn target_matches_origin(
    origin: Option<&DeliveryOrigin>,
    platform: &str,
    chat_id: &str,
    thread_id: Option<&str>,
) -> bool {
    let Some(origin) = origin else {
        return false;
    };
    if !origin.platform.eq_ignore_ascii_case(platform) || origin.chat_id != chat_id {
        return false;
    }
    match &origin.thread_id {
        None => true,
        Some(pinned) => pinned == thread_id.unwrap_or(""),
    }
}

/// Port of `_cron_mirror_delivery_enabled`: per-job bool beats the global flag.
pub fn cron_mirror_delivery_enabled(facts: &DeliveryFacts) -> bool {
    facts.attach_to_session.unwrap_or(facts.mirror_enabled)
}

/// Port of `_target_mirror_eligible`. `origin_match` may be precomputed by the caller.
pub fn target_mirror_eligible(
    facts: &DeliveryFacts,
    target: &DeliveryTarget,
    origin_match: Option<bool>,
) -> bool {
    let matched = origin_match.unwrap_or_else(|| {
        target_matches_origin(
            resolve_origin(facts).as_ref(),
            &target.platform,
            &target.chat_id,
            target.thread_id.as_deref(),
        )
    });
    if matched {
        return true;
    }
    match target.resolved_from.as_str() {
        "origin_fallback" | "home" => cron_mirror_delivery_enabled(facts),
        "explicit" => facts.attach_to_session == Some(true),
        _ => false,
    }
}

/// Port of `_inchannel_seed_allowed`: group seeds need a real user id; DMs never do.
pub fn inchannel_seed_allowed(is_dm: bool, user_id: Option<&str>) -> bool {
    is_dm || user_id.is_some_and(|id| !id.is_empty())
}

/// Port of `_should_wrap_cron_response`.
pub fn should_wrap_cron_response(job_override: Option<bool>, global: bool) -> bool {
    job_override.unwrap_or(global)
}

/// Port of `_cron_delivery_notify_enabled` (only an explicit false disables).
pub fn notify_enabled(facts: &DeliveryFacts) -> bool {
    !facts.notify_false
}

/// Port of `_unresolved_delivery_outcome`: `local` and `origin` are not errors.
pub fn unresolved_delivery_outcome(facts: &DeliveryFacts) -> Option<String> {
    let value = delivery_lane(facts);
    if value == "local" || value == "origin" {
        return None;
    }
    Some(format!("no delivery target resolved for deliver={value}"))
}

/// Port of `_confirm_adapter_delivery` with its silent "UNVERIFIED" third arm made explicit.
pub fn confirm_adapter_delivery(result: Option<&SendResultFacts>) -> DeliveryVerdict {
    let Some(result) = result else {
        return DeliveryVerdict::Rejected;
    };
    let Some(success) = result.success else {
        return DeliveryVerdict::Rejected;
    };
    if !success || result.delivered == Some(false) {
        return DeliveryVerdict::Rejected;
    }
    let has_evidence = result.message_id.is_some()
        || result
            .raw_response
            .as_deref()
            .is_some_and(|raw| !raw.is_empty());
    if has_evidence {
        DeliveryVerdict::Confirmed
    } else {
        DeliveryVerdict::Unverified
    }
}

/// Final outcome verdict over the injected facts.
pub fn delivery_verdict(facts: &DeliveryFacts) -> DeliveryVerdict {
    if !facts.send_attempted {
        if unresolved_delivery_outcome(facts).is_some() {
            return DeliveryVerdict::Unresolved;
        }
        return DeliveryVerdict::NoTarget;
    }
    confirm_adapter_delivery(facts.send_result.as_ref())
}

fn home_for<'a>(facts: &'a DeliveryFacts, platform: &str) -> Option<&'a HomeTarget> {
    facts
        .home_targets
        .iter()
        .find(|home| home.platform.eq_ignore_ascii_case(platform))
}

fn origin_thread(facts: &DeliveryFacts, origin: &DeliveryOrigin) -> Option<String> {
    // `_origin_thread_is_stale` + `_origin_delivery_thread`: a Slack thread equal to the Slack
    // home chat is a creation-turn artifact; use the home topic instead.
    if origin.platform.eq_ignore_ascii_case("slack")
        && origin.thread_id.is_some()
        && facts
            .slack_home_chat
            .as_deref()
            .is_some_and(|home| home == origin.chat_id.as_str())
    {
        return facts.slack_home_thread.clone();
    }
    origin.thread_id.clone()
}

fn home_target(home: &HomeTarget, provenance: &str) -> DeliveryTarget {
    DeliveryTarget {
        platform: home.platform.clone(),
        chat_id: home.chat_id.clone(),
        thread_id: home.thread_id.clone(),
        resolved_from: provenance.to_string(),
    }
}

fn bot_chat_target(facts: &DeliveryFacts, profile_arg: &str) -> Option<DeliveryTarget> {
    if profile_arg.is_empty() {
        return Some(DeliveryTarget {
            platform: "bot-chat".to_string(),
            chat_id: String::new(),
            thread_id: None,
            resolved_from: String::new(),
        });
    }
    // `normalize_profile_name`: strip, `default` case-insensitively, otherwise lowercase.
    let stripped = profile_arg.trim();
    if stripped.is_empty() {
        return None;
    }
    let canonical = if stripped.eq_ignore_ascii_case("default") {
        "default".to_string()
    } else {
        stripped.to_ascii_lowercase()
    };
    if !facts.bot_profiles.iter().any(|p| p == &canonical) {
        return None;
    }
    Some(DeliveryTarget {
        platform: "bot-chat".to_string(),
        chat_id: canonical,
        thread_id: None,
        resolved_from: String::new(),
    })
}

/// Port of `_resolve_single_delivery_target` for one (already expanded) token.
fn resolve_single(
    facts: &DeliveryFacts,
    value: &str,
    from_broadcast: bool,
) -> Option<DeliveryTarget> {
    if value == "local" {
        return None;
    }
    if let Some(profile) = parse_bot_chat_deliver_token(value) {
        return bot_chat_target(facts, &profile);
    }
    let origin = resolve_origin(facts);
    if value == "origin" {
        if let Some(origin) = &origin {
            return Some(DeliveryTarget {
                platform: origin.platform.clone(),
                chat_id: origin.chat_id.clone(),
                thread_id: origin_thread(facts, origin),
                resolved_from: "origin".to_string(),
            });
        }
        return facts
            .home_targets
            .first()
            .map(|home| home_target(home, "origin_fallback"));
    }
    if let Some((platform_name, _rest)) = value.split_once(':') {
        if facts
            .explicit_error
            .as_deref()
            .is_some_and(|err| !err.is_empty())
        {
            return None;
        }
        let mut thread_id = facts.explicit_thread.clone();
        let chat_id = facts.explicit_chat.clone()?;
        let matches_origin = origin.as_ref().is_some_and(|o| {
            o.platform.eq_ignore_ascii_case(platform_name)
                && o.chat_id == chat_id
                && o.thread_id.is_some()
        });
        let adopts_thread = matches_origin
            && (platform_name.eq_ignore_ascii_case("telegram")
                || platform_name.eq_ignore_ascii_case("slack"));
        let stale = origin
            .as_ref()
            .is_some_and(|o| origin_thread(facts, o) != o.thread_id);
        if thread_id.is_none() && adopts_thread && !stale {
            thread_id = origin.and_then(|o| o.thread_id);
        }
        return Some(DeliveryTarget {
            platform: platform_name.to_string(),
            chat_id,
            thread_id,
            resolved_from: "explicit".to_string(),
        });
    }
    let provenance = if from_broadcast { "" } else { "home" };
    if let Some(origin) = &origin {
        if origin.platform == value {
            if let Some(home) = home_for(facts, value) {
                return Some(home_target(home, provenance));
            }
            return Some(DeliveryTarget {
                platform: value.to_string(),
                chat_id: origin.chat_id.clone(),
                thread_id: origin.thread_id.clone(),
                resolved_from: String::new(),
            });
        }
    }
    let known = facts
        .known_platforms
        .iter()
        .any(|name| name.eq_ignore_ascii_case(value));
    if !known {
        return None;
    }
    home_for(facts, value).map(|home| home_target(home, provenance))
}

/// Port of `_resolve_delivery_targets`: dedup by `(platform, chat_id, thread_id)` with the
/// `_MIRROR_PROVENANCE_RANK` OR-merge. `for_failure` mirrors the helper's keyword argument;
/// [`delivery_targets`] always uses the normal lane like `_resolve_delivery_target` does.
pub fn delivery_targets_for(facts: &DeliveryFacts, for_failure: bool) -> Vec<DeliveryTarget> {
    let scoped = DeliveryFacts {
        for_failure,
        ..facts.clone()
    };
    let lane = delivery_lane(&scoped);
    if lane == "local" {
        return Vec::new();
    }
    let mut targets: Vec<DeliveryTarget> = Vec::new();
    for raw in lane.split(',') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let from_broadcast = token.eq_ignore_ascii_case("all");
        let parts: Vec<&str> = if from_broadcast {
            facts
                .home_targets
                .iter()
                .map(|home| home.platform.as_str())
                .collect()
        } else {
            vec![token]
        };
        for part in parts {
            let Some(target) = resolve_single(&scoped, part, from_broadcast) else {
                continue;
            };
            let key = (
                target.platform.to_ascii_lowercase(),
                target.chat_id.clone(),
                target.thread_id.clone(),
            );
            if let Some(kept) = targets.iter_mut().find(|kept| {
                (
                    kept.platform.to_ascii_lowercase(),
                    kept.chat_id.clone(),
                    kept.thread_id.clone(),
                ) == key
            }) {
                if provenance_rank(&target.resolved_from) > provenance_rank(&kept.resolved_from) {
                    kept.resolved_from = target.resolved_from.clone();
                }
            } else {
                targets.push(target);
            }
        }
    }
    targets
}

/// `_MIRROR_PROVENANCE_RANK`: origin 3, origin_fallback/home 2, explicit 1, untagged 0.
fn provenance_rank(resolved_from: &str) -> u8 {
    match resolved_from {
        "origin" => 3,
        "origin_fallback" | "home" => 2,
        "explicit" => 1,
        _ => 0,
    }
}

/// Port of `_resolve_delivery_targets` with the default (normal) lane.
pub fn delivery_targets(facts: &DeliveryFacts) -> Vec<DeliveryTarget> {
    delivery_targets_for(facts, false)
}

/// Port of `_resolve_delivery_target`: the first resolved target, if any.
pub fn delivery_target(facts: &DeliveryFacts) -> Option<DeliveryTarget> {
    delivery_targets(facts).into_iter().next()
}

/// `_TRANSIENT_REASONS`: transient reasons get the scheduler's backup-provider clause.
pub fn transient_reason(reason: &str) -> bool {
    matches!(
        reason,
        "timeout" | "rate_limit" | "upstream_rate_limit" | "overloaded" | "server_error"
    )
}

/// The reason → action table of `scheduler_failure_copy._PROVIDER_FAILURE_ACTION`.
fn provider_action(reason: &str) -> &'static str {
    match reason {
        "billing" | "billing_unverified" => {
            "Top up or wait for the limit to reset, or pin another provider with `hermes cron edit {job_id} --provider <name>`."
        }
        "auth" | "auth_permanent" => {
            "Sign in again with /login (or `{relogin}` in a terminal), or pin a working provider with `hermes cron edit {job_id} --provider <name>`, then `hermes cron run {job_id}` to retry."
        }
        "model_not_found" => "Pick another model with `hermes cron edit {job_id} --model <name>`.",
        "upstream_blocked" => {
            "A firewall in front of the provider blocked the request (not your key): set a User-Agent via `extra_headers` on the provider's custom_providers entry, or pin another provider with `hermes cron edit {job_id} --provider <name>`."
        }
        "context_overflow" | "payload_too_large" => {
            "Shorten the job's prompt with `hermes cron edit {job_id} --prompt <text>`."
        }
        "content_policy_blocked" => {
            "Reword the job's prompt with `hermes cron edit {job_id} --prompt <text>`, or pick another model with `hermes cron edit {job_id} --model <name>`."
        }
        "provider_policy_blocked" => {
            "Retrying won't help: check the account's status and data/privacy settings with the provider, or pin another model with `hermes cron edit {job_id} --model <name>`."
        }
        "guardrail_blocked" => {
            "The provider's prompt-injection guardrail blocked the request (not your key; tool output is scanned too): set it to Redact or Flag in the provider's settings (OpenRouter: Workspaces → Guardrails), or pin another provider with `hermes cron edit {job_id} --provider <name>`."
        }
        _ => {
            "Run it again with `hermes cron run {job_id}`, or edit it with `hermes cron edit {job_id}`."
        }
    }
}

fn provider_notice(facts: &DeliveryFacts) -> Option<String> {
    let cause = facts.provider_cause.as_deref()?;
    let action = if transient_reason(&facts.failure_reason) {
        format!(
            "{} It will run again at its next scheduled time; `hermes cron run {}` tries now.",
            facts.backup_provider_phrase, facts.job_id
        )
    } else {
        provider_action(&facts.failure_reason)
            .replace("{job_id}", &facts.job_id)
            .replace("{relogin}", &facts.relogin_hint)
    };
    Some(format!(
        "⚠️ Cron '{}' failed: {}. {} Run log: `hermes cron runs {}`.",
        facts.job_name, cause, action, facts.job_id
    ))
}

fn blocked_config_notice(facts: &DeliveryFacts) -> String {
    let reason = facts.reason_text.trim_end();
    let reason = if !reason.is_empty()
        && !reason.ends_with('.')
        && !reason.ends_with('!')
        && !reason.ends_with('?')
    {
        format!("{reason}.")
    } else {
        reason.to_string()
    };
    format!(
        "⛔ Cron '{}' did not run: {} Nothing was charged. Hermes will try again at the next scheduled time and will not repeat this alert; check with `hermes cron doctor`.",
        facts.job_name, reason
    )
}

/// Port of the five real notice builders plus `_TRANSIENT_REASONS`.
pub fn failure_copy(facts: &DeliveryFacts) -> FailureCopy {
    let transient = transient_reason(&facts.failure_reason);
    let text = match facts.failure_kind {
        FailureCopyKind::Provider => provider_notice(facts),
        FailureCopyKind::Generic => Some(format!(
            "⚠️ Cron '{}' failed: {}. See the full run with `hermes cron runs {}` (output saved under {}); run it again with `hermes cron run {}`, edit it with `hermes cron edit {}`, or pause it with `hermes cron pause {}`.",
            facts.job_name,
            facts.cleaned_error,
            facts.job_id,
            facts.output_dir,
            facts.job_id,
            facts.job_id,
            facts.job_id
        )),
        FailureCopyKind::ScriptTimeout => Some(format!(
            "⚠️ Cron '{}' failed: its script timed out. No model was invoked. Check the script's output under {} or `hermes cron runs {}`, then run it again with `hermes cron run {}`.",
            facts.job_name, facts.output_dir, facts.job_id, facts.job_id
        )),
        FailureCopyKind::Inactivity => Some(format!(
            "⚠️ Cron '{}' failed: the job stalled — it stopped doing anything for too long and was cut off. Check what it was doing in the saved output under {} (`hermes cron runs {}`), then run it again with `hermes cron run {}`.",
            facts.job_name, facts.output_dir, facts.job_id, facts.job_id
        )),
        FailureCopyKind::BlockedConfig => Some(blocked_config_notice(facts)),
    };
    FailureCopy {
        kind: facts.failure_kind,
        text,
        transient,
    }
}
