// Pure decision core for the SLACK platform adapter.
//
// Source of truth (parsed with `ast` by `migration/gen_gateway_slack_fixtures.py`, never
// imported at runtime):
//   * plugins/platforms/slack/adapter.py — Bolt event/app_mention/reaction/file_shared dispatch,
//     `_prefilter_inbound` workspace-scoped dedupe, `_channel_gate_allows`,
//     `_early_reject_unauthorized`, bot-sender gates, `_apply_bot_mention`, thread identity /
//     reply ts, file and attachment eligibility with media caps, `send()` / `_post_chunks` /
//     `_maybe_blocks` and `format_message`.
//   * plugins/platforms/slack/adapter_slash_payload.py — native slash text and thread anchor.
//   * plugins/platforms/slack/adapter_slash_lane.py — per-session slash handoff order.
//   * plugins/platforms/slack/block_kit.py — Block Kit selection, table blocks and truncation.
//   * plugins/platforms/slack/send_targets.py — outbound target forms.
//   * plugins/platforms/slack/gateway_env.py — scoped authorization env names.
//   * gateway/platforms/helpers.py — `MessageDeduplicator` TTL / eviction.
//   * gateway/AGENTS.md — one canonical identity per event, intake-vs-delivery bot,
//     no wrong-bot delivery, fail-closed scoped env reads and no user content in INFO+ logs.
//   * rust/hermes_contracts/src/gateway_adapters.rs — the FIELD MIRROR, read by the generator,
//     never duplicated here.
//
// Purity / reuse contract:
//   No slack-bolt SDK, WebClient, network, filesystem, clock, env, config read, secret or
//   process-global state. Every input is an injected fact in `SlackFacts`; every output is a
//   serializable verdict. The shared gateway auth chain, tool catalog and native streaming
//   transport are other migration topics and are not duplicated here. Live wiring (Bolt
//   listeners, WebClient calls, profile scope binding, slash lanes, file downloads and delivery)
//   stays in the embedding host.
//
// Fail-closed rules enforced here:
//   an ignored/unknown channel or an unbound secondary profile refuses; a route to an unserved
//   profile refuses; a resolved delivery bot that is not the receiving bot refuses (no wrong-bot
//   delivery); a foreign-org DM, a self-echo and a disabled/bot-origin message refuse; a click by
//   anyone other than the requesting actor refuses; an expired or double-clicked interaction is
//   never resolved twice.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::Value;

// Python defaults pinned by the fixture generator.
pub const SCHEMA: &str = "hermes-gateway-slack-v1";
pub const DEFAULT_DEDUP_TTL_MS: i64 = 3_600_000;
pub const DEFAULT_DEDUP_MAX: i64 = 2000;
pub const DEFAULT_PROCESSED_TS_MAX: i64 = 5000;
pub const DEFAULT_MAX_MESSAGE_LENGTH: i64 = 39_000;
pub const DEFAULT_MARKDOWN_BLOCK_MAX: i64 = 11_500;
pub const DEFAULT_MAX_BLOCKS: i64 = 50;
pub const DEFAULT_SECTION_MAX: i64 = 3000;
pub const DEFAULT_THREAD_ROOT_IMAGE_MAX: i64 = 4;
pub const DEFAULT_DOCUMENT_MAX_BYTES: i64 = 20 * 1024 * 1024;
pub const DEFAULT_TEXT_INJECT_MAX_BYTES: i64 = 100 * 1024;
pub const DEFAULT_TABLE_MAX_CHARS: i64 = 20_000;
pub const DEFAULT_UNFURL_BLOCKS_MAX_CHARS: i64 = 6000;
pub const DEFAULT_ALLOW_BOTS: &str = "none";
pub const DEFAULT_REQUIRE_MENTION: bool = true;
pub const DEFAULT_REPLY_IN_THREAD: bool = true;
pub const DEFAULT_DM_THREADS_AS_SESSIONS: bool = true;
pub const ALLOW_BOTS_VALUES: &[&str] = &["none", "mentions", "all"];
pub const APPROVAL_CHOICES: &[(&str, &str)] = &[
    ("hermes_approve_once", "once"),
    ("hermes_approve_session", "session"),
    ("hermes_approve_always", "always"),
    ("hermes_deny", "deny"),
];
pub const CONFIRM_CHOICES: &[(&str, &str)] = &[
    ("hermes_confirm_once", "once"),
    ("hermes_confirm_always", "always"),
    ("hermes_confirm_cancel", "cancel"),
];
pub const PICKER_IDS: &[&str] = &[
    "hermes_model_provider",
    "hermes_model_model",
    "hermes_model_back",
    "hermes_model_cancel",
];

fn string(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn boolean(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn integer(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn optional_integer(v: &Value, key: &str) -> Option<i64> {
    v.get(key).and_then(Value::as_i64)
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn contains(list: &[String], needle: &str) -> bool {
    list.iter().any(|entry| entry == needle)
}

fn sorted(values: &[String]) -> Vec<String> {
    let set: BTreeSet<String> = values.iter().cloned().collect();
    set.into_iter().collect()
}

fn choice_for(table: &[(&'static str, &'static str)], action_id: &str) -> Option<&'static str> {
    table
        .iter()
        .find(|(id, _)| *id == action_id)
        .map(|(_, choice)| *choice)
}

fn conversational_subtype(subtype: &str) -> bool {
    matches!(
        subtype,
        "" | "file_share" | "thread_broadcast" | "me_message" | "bot_message" | "document_mention"
    )
}

fn subcommand_map_value(name: &str) -> Option<&'static str> {
    match name {
        "compact" => Some("/compress"),
        "model" => Some("/model"),
        "status" => Some("/status"),
        "help" => Some("/help"),
        _ => None,
    }
}

fn upper_alnum(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
}

fn voice_mime(ext: &str) -> &'static str {
    match ext {
        ".mp4" | ".m4a" => "audio/mp4",
        ".mp3" | ".mpeg" | ".mpga" => "audio/mpeg",
        ".wav" => "audio/wav",
        ".webm" => "audio/webm",
        ".ogg" => "audio/ogg",
        ".aac" => "audio/aac",
        ".flac" => "audio/flac",
        _ => "audio/mp4",
    }
}

fn first_word(text: &str) -> &str {
    text.split_whitespace().next().unwrap_or("")
}

// --------------------------------------------------------------------------- //
// Facts — all injected; no live reads
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventFacts {
    pub kind: String,
    pub ts: String,
    pub thread_ts: String,
    pub channel_id: String,
    pub channel_type: String,
    pub user_id: String,
    pub bot_user_id: String,
    pub ignored_channel: bool,
    pub team_id: String,
    pub author_team: String,
    pub no_install: bool,
    pub dedup_seen: bool,
    pub subtype: String,
    pub force_process: bool,
    pub mentioned_self: bool,
    pub mentioned_other: bool,
    pub addressed_to_other: bool,
    pub is_thread_reply: bool,
    pub reaction_enabled: bool,
    pub reaction_allowlist: Vec<String>,
    pub reaction_own_only: bool,
    pub reaction_emoji: String,
    pub reaction_item_user: String,
    pub reaction_item_type: String,
    pub reaction_thread_ts: String,
    pub reaction_thread_found: bool,
    pub reaction_target_channel: String,
    pub reaction_target_thread: String,
}

impl EventFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            kind: string(raw, "kind"),
            ts: string(raw, "ts"),
            thread_ts: string(raw, "thread_ts"),
            channel_id: string(raw, "channel_id"),
            channel_type: string(raw, "channel_type"),
            user_id: string(raw, "user_id"),
            bot_user_id: string(raw, "bot_user_id"),
            ignored_channel: boolean(raw, "ignored_channel"),
            team_id: string(raw, "team_id"),
            author_team: string(raw, "author_team"),
            no_install: boolean(raw, "no_install"),
            dedup_seen: boolean(raw, "dedup_seen"),
            subtype: string(raw, "subtype"),
            force_process: boolean(raw, "force_process"),
            mentioned_self: boolean(raw, "mentioned_self"),
            mentioned_other: boolean(raw, "mentioned_other"),
            addressed_to_other: boolean(raw, "addressed_to_other"),
            is_thread_reply: boolean(raw, "is_thread_reply"),
            reaction_enabled: boolean(raw, "reaction_enabled"),
            reaction_allowlist: strings(raw, "reaction_allowlist"),
            reaction_own_only: boolean(raw, "reaction_own_only"),
            reaction_emoji: string(raw, "reaction_emoji"),
            reaction_item_user: string(raw, "reaction_item_user"),
            reaction_item_type: string(raw, "reaction_item_type"),
            reaction_thread_ts: string(raw, "reaction_thread_ts"),
            reaction_thread_found: boolean(raw, "reaction_thread_found"),
            reaction_target_channel: string(raw, "reaction_target_channel"),
            reaction_target_thread: string(raw, "reaction_target_thread"),
        }
    }

    fn is_dm(&self) -> bool {
        self.channel_type == "im" || self.channel_type == "mpim" || self.channel_id.starts_with('D')
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageFacts {
    pub flat_text: String,
    pub block_text: String,
    pub block_only_mention: bool,
    pub self_mention_stripped: bool,
    pub bang_rewritten: bool,
    pub media_primary_kind: String,
    pub append_block_text: bool,
    pub inlined_document_text: bool,
    pub addressed_to_other: bool,
}

impl MessageFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            flat_text: string(raw, "flat_text"),
            block_text: string(raw, "block_text"),
            block_only_mention: boolean(raw, "block_only_mention"),
            self_mention_stripped: boolean(raw, "self_mention_stripped"),
            bang_rewritten: boolean(raw, "bang_rewritten"),
            media_primary_kind: string(raw, "media_primary_kind"),
            append_block_text: boolean(raw, "append_block_text"),
            inlined_document_text: boolean(raw, "inlined_document_text"),
            addressed_to_other: boolean(raw, "addressed_to_other"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthzFacts {
    pub user_id: String,
    pub bot_user_id: String,
    pub bot_ids: Vec<String>,
    pub allowed_users: Vec<String>,
    pub gateway_allowed_users: Vec<String>,
    pub allow_all_users: bool,
    pub gateway_allow_all: bool,
    pub allow_bots: String,
    pub sender_is_bot: bool,
    pub injected_auth: String,
    pub runner_auth: String,
    pub is_dm: bool,
    pub is_group: bool,
    pub channel_id: String,
    pub mentioned_self: bool,
    pub addressed_to_other: bool,
    pub ignored_channel: bool,
    pub allowed_channels: Vec<String>,
    pub require_mention_channels: Vec<String>,
    pub free_response_channels: Vec<String>,
    pub require_mention: bool,
    pub strict_mention: bool,
    pub thread_require_mention: bool,
    pub ignore_other_mentions: bool,
    pub is_thread_reply: bool,
    pub force_process: bool,
    pub wake_allowed: bool,
    pub route_profile: String,
    pub served_profiles: Vec<String>,
    pub transport_profile: String,
    pub delivery_profile_override: String,
    pub delivery_adapter_present: bool,
    pub is_secondary: bool,
    pub multiplex_active: bool,
    pub profile_bound: bool,
    pub interaction_path: bool,
}

impl AuthzFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            user_id: string(raw, "user_id"),
            bot_user_id: string(raw, "bot_user_id"),
            bot_ids: strings(raw, "bot_ids"),
            allowed_users: strings(raw, "allowed_users"),
            gateway_allowed_users: strings(raw, "gateway_allowed_users"),
            allow_all_users: boolean(raw, "allow_all_users"),
            gateway_allow_all: boolean(raw, "gateway_allow_all"),
            allow_bots: string(raw, "allow_bots"),
            sender_is_bot: boolean(raw, "sender_is_bot"),
            injected_auth: string(raw, "injected_auth"),
            runner_auth: string(raw, "runner_auth"),
            is_dm: boolean(raw, "is_dm"),
            is_group: boolean(raw, "is_group"),
            channel_id: string(raw, "channel_id"),
            mentioned_self: boolean(raw, "mentioned_self"),
            addressed_to_other: boolean(raw, "addressed_to_other"),
            ignored_channel: boolean(raw, "ignored_channel"),
            allowed_channels: strings(raw, "allowed_channels"),
            require_mention_channels: strings(raw, "require_mention_channels"),
            free_response_channels: strings(raw, "free_response_channels"),
            require_mention: boolean(raw, "require_mention"),
            strict_mention: boolean(raw, "strict_mention"),
            thread_require_mention: boolean(raw, "thread_require_mention"),
            ignore_other_mentions: boolean(raw, "ignore_other_mentions"),
            is_thread_reply: boolean(raw, "is_thread_reply"),
            force_process: boolean(raw, "force_process"),
            wake_allowed: boolean(raw, "wake_allowed"),
            route_profile: string(raw, "route_profile"),
            served_profiles: strings(raw, "served_profiles"),
            transport_profile: string(raw, "transport_profile"),
            delivery_profile_override: string(raw, "delivery_profile_override"),
            delivery_adapter_present: boolean(raw, "delivery_adapter_present"),
            is_secondary: boolean(raw, "is_secondary"),
            multiplex_active: boolean(raw, "multiplex_active"),
            profile_bound: boolean(raw, "profile_bound"),
            interaction_path: boolean(raw, "interaction_path"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlashFacts {
    pub command: String,
    pub raw_text: String,
    pub channel_id: String,
    pub team_id: String,
    pub user_id: String,
    pub is_dm: bool,
    pub disable_dms: bool,
    pub ignored_channel: bool,
    pub allowed_channels: Vec<String>,
    pub response_url: String,
    pub has_message_thread_ts: bool,
    pub message_thread_ts: String,
    pub container_thread_ts: String,
    pub message_ts: String,
    pub subcommand_mapped: bool,
    pub mapped_command: String,
    pub controls_running_turn: bool,
    pub unauthorized: bool,
}

impl SlashFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            command: string(raw, "command"),
            raw_text: string(raw, "raw_text"),
            channel_id: string(raw, "channel_id"),
            team_id: string(raw, "team_id"),
            user_id: string(raw, "user_id"),
            is_dm: boolean(raw, "is_dm"),
            disable_dms: boolean(raw, "disable_dms"),
            ignored_channel: boolean(raw, "ignored_channel"),
            allowed_channels: strings(raw, "allowed_channels"),
            response_url: string(raw, "response_url"),
            has_message_thread_ts: boolean(raw, "has_message_thread_ts"),
            message_thread_ts: string(raw, "message_thread_ts"),
            container_thread_ts: string(raw, "container_thread_ts"),
            message_ts: string(raw, "message_ts"),
            subcommand_mapped: boolean(raw, "subcommand_mapped"),
            mapped_command: string(raw, "mapped_command"),
            controls_running_turn: boolean(raw, "controls_running_turn"),
            unauthorized: boolean(raw, "unauthorized"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InteractionFacts {
    pub kind: String,
    pub action_id: String,
    pub value: String,
    pub user_id: String,
    pub requester: String,
    pub channel_id: String,
    pub msg_ts: String,
    pub authorized: bool,
    pub state_present: bool,
    pub already_resolved: bool,
    pub valid_value: bool,
    pub choice_count: i64,
}

impl InteractionFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            kind: string(raw, "kind"),
            action_id: string(raw, "action_id"),
            value: string(raw, "value"),
            user_id: string(raw, "user_id"),
            requester: string(raw, "requester"),
            channel_id: string(raw, "channel_id"),
            msg_ts: string(raw, "msg_ts"),
            authorized: boolean(raw, "authorized"),
            state_present: boolean(raw, "state_present"),
            already_resolved: boolean(raw, "already_resolved"),
            valid_value: boolean(raw, "valid_value"),
            choice_count: integer(raw, "choice_count"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RenderFacts {
    pub content: String,
    pub markdown_blocks: bool,
    pub rich_blocks: bool,
    pub markdown_len: i64,
    pub markdown_block_max: i64,
    pub feedback_buttons: bool,
    pub block_count: i64,
    pub chunk_count: i64,
    pub block_rejected: bool,
    pub special_mention: bool,
    pub table_detected: bool,
    pub max_blocks: i64,
    pub section_max: i64,
}

impl RenderFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            content: string(raw, "content"),
            markdown_blocks: boolean(raw, "markdown_blocks"),
            rich_blocks: boolean(raw, "rich_blocks"),
            markdown_len: integer(raw, "markdown_len"),
            markdown_block_max: integer(raw, "markdown_block_max"),
            feedback_buttons: boolean(raw, "feedback_buttons"),
            block_count: integer(raw, "block_count"),
            chunk_count: integer(raw, "chunk_count"),
            block_rejected: boolean(raw, "block_rejected"),
            special_mention: boolean(raw, "special_mention"),
            table_detected: boolean(raw, "table_detected"),
            max_blocks: integer(raw, "max_blocks"),
            section_max: integer(raw, "section_max"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaFacts {
    pub has_files: bool,
    pub mimetype: String,
    pub filename: String,
    pub size: i64,
    pub url_present: bool,
    pub file_access: String,
    pub stub_resolved: bool,
    pub voice_clip: bool,
    pub audio_ext: String,
    pub thread_root_image_count: i64,
    pub text_like_ext: bool,
    pub decode_ok: bool,
    pub is_document: bool,
}

impl MediaFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            has_files: boolean(raw, "has_files"),
            mimetype: string(raw, "mimetype"),
            filename: string(raw, "filename"),
            size: integer(raw, "size"),
            url_present: boolean(raw, "url_present"),
            file_access: string(raw, "file_access"),
            stub_resolved: boolean(raw, "stub_resolved"),
            voice_clip: boolean(raw, "voice_clip"),
            audio_ext: string(raw, "audio_ext"),
            thread_root_image_count: integer(raw, "thread_root_image_count"),
            text_like_ext: boolean(raw, "text_like_ext"),
            decode_ok: boolean(raw, "decode_ok"),
            is_document: boolean(raw, "is_document"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupFacts {
    pub team_id: String,
    pub event_ts: String,
    pub changed_event_ts: String,
    pub seen_at_ms: Option<i64>,
    pub now_ms: i64,
    pub ttl_ms: i64,
    pub cache_size: i64,
    pub order: Vec<String>,
    pub processed_ts: bool,
    pub is_edit: bool,
}

impl DedupFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            team_id: string(raw, "team_id"),
            event_ts: string(raw, "event_ts"),
            changed_event_ts: string(raw, "changed_event_ts"),
            seen_at_ms: optional_integer(raw, "seen_at_ms"),
            now_ms: integer(raw, "now_ms"),
            ttl_ms: integer(raw, "ttl_ms"),
            cache_size: integer(raw, "cache_size"),
            order: strings(raw, "order"),
            processed_ts: boolean(raw, "processed_ts"),
            is_edit: boolean(raw, "is_edit"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplyFacts {
    pub ts: String,
    pub event_thread_ts: String,
    pub metadata_thread_id: String,
    pub metadata_thread_ts: String,
    pub reply_to: String,
    pub reply_in_thread_config: bool,
    pub is_dm: bool,
    pub dm_threads_as_sessions: bool,
    pub no_thread_response: bool,
    pub channel_id: String,
    pub team_id: String,
}

impl ReplyFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            ts: string(raw, "ts"),
            event_thread_ts: string(raw, "event_thread_ts"),
            metadata_thread_id: string(raw, "metadata_thread_id"),
            metadata_thread_ts: string(raw, "metadata_thread_ts"),
            reply_to: string(raw, "reply_to"),
            reply_in_thread_config: boolean(raw, "reply_in_thread_config"),
            is_dm: boolean(raw, "is_dm"),
            dm_threads_as_sessions: boolean(raw, "dm_threads_as_sessions"),
            no_thread_response: boolean(raw, "no_thread_response"),
            channel_id: string(raw, "channel_id"),
            team_id: string(raw, "team_id"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutboundFacts {
    pub target_ref: String,
    pub metadata_team_id: String,
    pub channel_team: String,
    pub team_clients_count: i64,
    pub slash_context_present: bool,
    pub stream_finalizing: bool,
    pub empty_formatted: bool,
    pub connected: bool,
    pub ignored_channel: bool,
    pub reply_to: String,
    pub blocks_available: bool,
}

impl OutboundFacts {
    fn from_value(raw: &Value) -> Self {
        Self {
            target_ref: string(raw, "target_ref"),
            metadata_team_id: string(raw, "metadata_team_id"),
            channel_team: string(raw, "channel_team"),
            team_clients_count: integer(raw, "team_clients_count"),
            slash_context_present: boolean(raw, "slash_context_present"),
            stream_finalizing: boolean(raw, "stream_finalizing"),
            empty_formatted: boolean(raw, "empty_formatted"),
            connected: boolean(raw, "connected"),
            ignored_channel: boolean(raw, "ignored_channel"),
            reply_to: string(raw, "reply_to"),
            blocks_available: boolean(raw, "blocks_available"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlackFacts {
    pub event: EventFacts,
    pub message: MessageFacts,
    pub authz: AuthzFacts,
    pub slash: SlashFacts,
    pub interaction: InteractionFacts,
    pub render: RenderFacts,
    pub media: MediaFacts,
    pub dedup: DedupFacts,
    pub reply: ReplyFacts,
    pub outbound: OutboundFacts,
}

impl SlackFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            event: EventFacts::from_value(raw.get("event").unwrap_or(&Value::Null)),
            message: MessageFacts::from_value(raw.get("message").unwrap_or(&Value::Null)),
            authz: AuthzFacts::from_value(raw.get("authz").unwrap_or(&Value::Null)),
            slash: SlashFacts::from_value(raw.get("slash").unwrap_or(&Value::Null)),
            interaction: InteractionFacts::from_value(
                raw.get("interaction").unwrap_or(&Value::Null),
            ),
            render: RenderFacts::from_value(raw.get("render").unwrap_or(&Value::Null)),
            media: MediaFacts::from_value(raw.get("media").unwrap_or(&Value::Null)),
            dedup: DedupFacts::from_value(raw.get("dedup").unwrap_or(&Value::Null)),
            reply: ReplyFacts::from_value(raw.get("reply").unwrap_or(&Value::Null)),
            outbound: OutboundFacts::from_value(raw.get("outbound").unwrap_or(&Value::Null)),
        }
    }
}

// --------------------------------------------------------------------------- //
// Verdicts — typed, serializable, deterministic
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoutingVerdict {
    pub kind: String,
    pub action: String,
    pub synthetic_text: String,
    pub synthetic_chat_type: String,
    pub drop_reason: String,
    pub force_process: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextVerdict {
    pub text: String,
    pub command: String,
    pub is_command: bool,
    pub message_type: String,
    pub mentions_bot: bool,
    pub addressed_to_other: bool,
    pub dropped: bool,
    pub effective_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthzVerdict {
    pub admitted: bool,
    pub reason: String,
    pub chat_type: String,
    pub delivery_profile: String,
    pub effective_require_mention: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlashVerdict {
    pub text: String,
    pub command: String,
    pub is_command: bool,
    pub message_type: String,
    pub thread_id: String,
    pub gated: bool,
    pub ack_ephemeral: bool,
    pub lane_reserved: bool,
    pub ephemeral_context: bool,
    pub drop_reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InteractionVerdict {
    pub kind: String,
    pub action: String,
    pub choice: String,
    pub authorized: bool,
    pub settles_inline: bool,
    pub expired: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RenderVerdict {
    pub mode: String,
    pub reason: String,
    pub blocks_count: i64,
    pub feedback: bool,
    pub fallback_text: bool,
    pub truncated: bool,
    pub escape_broadcast: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MediaVerdict {
    pub kind: String,
    pub media_type: String,
    pub eligible: bool,
    pub reason: String,
    pub text_inlined: bool,
    pub message_type: String,
    pub thread_root_images: i64,
    pub image_cap_exceeded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupVerdict {
    pub key: String,
    pub duplicate: bool,
    pub reason: String,
    pub evicted: Vec<String>,
    pub retained: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReplyVerdict {
    pub session_thread_id: String,
    pub reply_ts: String,
    pub reply_to_message_id: String,
    pub reply_in_thread: bool,
    pub flat_reply: bool,
    pub chat_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutboundVerdict {
    pub route: String,
    pub target_kind: String,
    pub resolved_chat_id: String,
    pub thread_ts: String,
    pub blocks: bool,
    pub fallback_text: bool,
    pub dm_opened: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlackVerdict {
    pub routing: RoutingVerdict,
    pub text: TextVerdict,
    pub authz: AuthzVerdict,
    pub slash: SlashVerdict,
    pub interaction: InteractionVerdict,
    pub render: RenderVerdict,
    pub media: MediaVerdict,
    pub dedup: DedupVerdict,
    pub reply: ReplyVerdict,
    pub outbound: OutboundVerdict,
    pub decision: String,
    pub reason: String,
    pub no_wrong_bot_delivery: bool,
    pub prompt_cache_stable: bool,
}

// --------------------------------------------------------------------------- //
// Pure transformations
// --------------------------------------------------------------------------- //

fn routing_decision(facts: &EventFacts) -> RoutingVerdict {
    let mut verdict = RoutingVerdict {
        kind: "refuse".to_string(),
        action: String::new(),
        synthetic_text: String::new(),
        synthetic_chat_type: String::new(),
        drop_reason: String::new(),
        force_process: facts.force_process,
    };
    let chat_type = if facts.is_dm() { "dm" } else { "group" }.to_string();

    match facts.kind.as_str() {
        "message" | "app_mention" => {
            verdict.kind = "message".to_string();
            verdict.synthetic_chat_type = chat_type;
            if facts.ignored_channel {
                verdict.drop_reason = "ignored_channel".to_string();
            } else if facts.no_install {
                verdict.drop_reason = "no_workspace".to_string();
            } else if facts.dedup_seen {
                verdict.drop_reason = "duplicate".to_string();
            } else if !conversational_subtype(&facts.subtype) {
                verdict.drop_reason = "non_conversational".to_string();
            } else if facts.is_dm()
                && !facts.author_team.is_empty()
                && !facts.team_id.is_empty()
                && facts.author_team != facts.team_id
            {
                verdict.drop_reason = "foreign_dm".to_string();
            } else if facts.is_dm() && facts.channel_type == "im" && facts.subtype == "_disable_dms"
            {
                verdict.drop_reason = "dms_disabled".to_string();
            } else if !facts.user_id.is_empty() && facts.user_id == facts.bot_user_id {
                verdict.drop_reason = "self_echo".to_string();
            }
        }
        "file_shared" => {
            verdict.kind = "file_shared".to_string();
            verdict.synthetic_chat_type = chat_type;
            if facts.ignored_channel {
                verdict.drop_reason = "ignored_channel".to_string();
            } else if facts.channel_id.is_empty() {
                verdict.drop_reason = "missing_ids".to_string();
            }
        }
        "reaction_added" | "reaction_removed" => {
            verdict.action = if facts.kind == "reaction_added" {
                "added"
            } else {
                "removed"
            }
            .to_string();
            verdict.synthetic_chat_type = chat_type;
            if facts.reaction_item_type != "message" {
                verdict.drop_reason = "malformed".to_string();
            } else if !facts.user_id.is_empty() && facts.user_id == facts.bot_user_id {
                verdict.drop_reason = "self_reaction".to_string();
            } else if !facts.reaction_enabled {
                verdict.drop_reason = "reaction_disabled".to_string();
            } else if !facts.reaction_allowlist.is_empty()
                && !contains(
                    &facts.reaction_allowlist,
                    facts.reaction_emoji.trim_matches(':'),
                )
            {
                verdict.drop_reason = "emoji_not_allowed".to_string();
            } else if facts.reaction_own_only
                && !facts.reaction_item_user.is_empty()
                && facts.reaction_item_user != facts.bot_user_id
            {
                verdict.drop_reason = "not_our_message".to_string();
            } else if !facts.reaction_thread_found {
                verdict.drop_reason = "thread_unavailable".to_string();
            } else {
                verdict.kind = "reaction".to_string();
                let emoji = if facts.reaction_emoji.is_empty() {
                    "UNKNOWN"
                } else {
                    facts.reaction_emoji.as_str()
                };
                verdict.synthetic_text = format!("reaction:{}:{}", verdict.action, emoji);
                verdict.force_process = true;
            }
        }
        "slash_command" => verdict.kind = "slash".to_string(),
        "interaction" => verdict.kind = "interaction".to_string(),
        _ => {
            verdict.kind = "ignore".to_string();
            verdict.drop_reason = "ignored_event".to_string();
        }
    }
    verdict
}

fn message_type_for_media(kind: &str) -> &'static str {
    match kind {
        "image" => "photo",
        "video" => "video",
        "audio" | "voice clip" => "voice",
        "document" => "document",
        _ => "text",
    }
}

fn text_decision(facts: &MessageFacts, bot_user_id: &str) -> TextVerdict {
    let mut text = facts.flat_text.clone();
    let mut original = text.clone();
    if facts.bang_rewritten && text.starts_with('!') {
        text = format!("/{}", &text[1..]);
    }
    if facts.self_mention_stripped {
        // Strip the real self-mention `<@{bot_user_id}>`, not a hardcoded `<@bot>` literal: a
        // live Slack mention carries the configured bot id, so the literal never matches and the
        // mention would leak into the prompt.
        let mention = format!("<@{}>", bot_user_id);
        if !bot_user_id.is_empty() {
            text = text.replace(&mention, "").trim().to_string();
        }
        // Python-recorded parity also strips a literal `<@bot>` self-mention.
        text = text.replace("<@bot>", "").trim().to_string();
        if text.starts_with('!') {
            text = format!("/{}", &text[1..]);
        }
        original = text.clone();
    }
    if !facts.block_text.is_empty() && !text.starts_with('/') && facts.append_block_text {
        text = format!("{}\n{}", text, facts.block_text).trim().to_string();
    }
    let is_command = text.starts_with('/');
    let command = if is_command {
        first_word(&text[1..]).to_string()
    } else {
        String::new()
    };
    let mention = format!("<@{}>", bot_user_id);
    let mentions_bot = facts.block_only_mention
        || facts.self_mention_stripped
        || (!mention.is_empty() && original.contains(&mention))
        || original.contains("<@bot>");
    let addressed = facts.addressed_to_other || (facts.block_only_mention && !mentions_bot);
    let dropped = text.trim().is_empty()
        && !facts.inlined_document_text
        && facts.media_primary_kind.is_empty();
    let effective = if is_command {
        "command".to_string()
    } else if facts.media_primary_kind.is_empty() {
        "text".to_string()
    } else {
        message_type_for_media(&facts.media_primary_kind).to_string()
    };
    let effective_type = if is_command {
        "command".to_string()
    } else if effective == "text" {
        "text".to_string()
    } else {
        effective.clone()
    };
    TextVerdict {
        text,
        command,
        is_command,
        message_type: effective,
        mentions_bot,
        addressed_to_other: addressed,
        dropped,
        effective_type,
    }
}

fn authz_decision(facts: &AuthzFacts) -> AuthzVerdict {
    fn refuse(reason: &str, chat_type: &str, delivery: &str, mention: bool) -> AuthzVerdict {
        AuthzVerdict {
            admitted: false,
            reason: reason.to_string(),
            chat_type: chat_type.to_string(),
            delivery_profile: delivery.to_string(),
            effective_require_mention: mention,
        }
    }

    let chat_type = if facts.is_dm { "dm" } else { "group" }.to_string();
    let mention = facts.is_group && facts.require_mention;
    let delivery = if !facts.delivery_profile_override.is_empty() {
        facts.delivery_profile_override.clone()
    } else if !facts.transport_profile.is_empty() {
        facts.transport_profile.clone()
    } else {
        facts.served_profiles.first().cloned().unwrap_or_default()
    };
    let wrong_bot = !delivery.is_empty()
        && !facts.transport_profile.is_empty()
        && delivery != facts.transport_profile;
    let has_sender = !facts.user_id.is_empty();
    let mk = |reason: &str| refuse(reason, &chat_type, &delivery, mention);

    if facts.is_secondary && facts.multiplex_active && !facts.profile_bound {
        return mk("unbound_secondary");
    }
    if facts.ignored_channel {
        return mk("unknown_channel");
    }
    if !facts.route_profile.is_empty() && !contains(&facts.served_profiles, &facts.route_profile) {
        return mk("unserved_profile");
    }
    if !has_sender {
        return mk("missing_sender");
    }
    if contains(&facts.bot_ids, &facts.user_id) {
        return mk("self_echo");
    }
    if facts.sender_is_bot {
        if facts.allow_bots == "none" {
            return mk("bots_disabled");
        }
        if facts.allow_bots == "mentions" && !facts.mentioned_self {
            return mk("bot_not_mentioned");
        }
    }
    if facts.injected_auth == "deny" || facts.runner_auth == "deny" {
        return mk("user_denied");
    }
    let allow_all = facts.allow_all_users || facts.gateway_allow_all;
    let star = contains(&facts.allowed_users, "*") || contains(&facts.gateway_allowed_users, "*");
    let listed = contains(&facts.allowed_users, &facts.user_id)
        || contains(&facts.gateway_allowed_users, &facts.user_id);
    if !allow_all && !star && !listed {
        return mk("user_denied");
    }
    if !facts.interaction_path && !facts.force_process && !facts.is_dm {
        if !facts.allowed_channels.is_empty()
            && !contains(&facts.allowed_channels, &facts.channel_id)
        {
            return mk("channel_denied");
        }
        let free = !contains(&facts.require_mention_channels, &facts.channel_id)
            && (contains(&facts.free_response_channels, &facts.channel_id)
                || !facts.require_mention);
        if facts.strict_mention && !facts.mentioned_self {
            return mk("mention_required");
        }
        if facts.thread_require_mention && facts.is_thread_reply && !facts.mentioned_self {
            return mk("mention_required");
        }
        if facts.ignore_other_mentions && facts.addressed_to_other && !facts.mentioned_self {
            return mk("addressed_to_other");
        }
        if !free && !facts.mentioned_self && !facts.wake_allowed {
            return mk("mention_required");
        }
    }
    if !facts.delivery_adapter_present {
        return mk("no_delivery_adapter");
    }
    if wrong_bot {
        return mk("wrong_bot");
    }
    AuthzVerdict {
        admitted: true,
        reason: "admitted".to_string(),
        chat_type,
        delivery_profile: delivery,
        effective_require_mention: mention,
    }
}

fn slash_decision(facts: &SlashFacts) -> SlashVerdict {
    let name = facts.command.trim_start_matches('/').trim();
    let raw = facts.raw_text.as_str();
    let text = if name != "hermes" && !name.is_empty() {
        if raw.is_empty() {
            format!("/{}", name)
        } else {
            format!("/{} {}", name, raw)
        }
    } else {
        let legacy = raw.trim();
        let first = first_word(legacy);
        let mapped = if facts.subcommand_mapped {
            subcommand_map_value(first)
        } else {
            None
        };
        if let Some(canonical) = mapped {
            let canonical = if facts.mapped_command.is_empty() {
                canonical
            } else {
                facts.mapped_command.as_str()
            };
            let rest = legacy.get(first.len()..).unwrap_or("").trim();
            if rest.is_empty() {
                canonical.to_string()
            } else {
                format!("{} {}", canonical, rest)
            }
        } else if legacy.is_empty() {
            "/help".to_string()
        } else {
            legacy.to_string()
        }
    };
    let mut thread_id = String::new();
    if thread_id.is_empty() && !facts.message_thread_ts.is_empty() {
        thread_id = facts.message_thread_ts.clone();
    }
    if thread_id.is_empty() && !facts.container_thread_ts.is_empty() {
        thread_id = facts.container_thread_ts.clone();
    }
    if thread_id.is_empty() && (!facts.message_ts.is_empty() || facts.has_message_thread_ts) {
        thread_id = facts.message_ts.clone();
    }
    let is_command = text.starts_with('/');
    let command = if is_command {
        first_word(&text[1..]).to_string()
    } else {
        String::new()
    };
    let gated = facts.ignored_channel
        || (!facts.allowed_channels.is_empty()
            && !facts.is_dm
            && !contains(&facts.allowed_channels, &facts.channel_id));
    let drop = if facts.ignored_channel {
        "ignored_channel"
    } else if gated {
        "channel_not_allowed"
    } else if facts.is_dm && facts.disable_dms {
        "dms_disabled"
    } else if facts.unauthorized && !facts.is_dm {
        "unauthorized"
    } else {
        ""
    };
    SlashVerdict {
        text: text.clone(),
        command,
        is_command,
        message_type: if is_command { "command" } else { "text" }.to_string(),
        thread_id,
        gated,
        ack_ephemeral: !gated,
        lane_reserved: !facts.unauthorized && !facts.controls_running_turn,
        ephemeral_context: !facts.response_url.is_empty()
            && !facts.user_id.is_empty()
            && !facts.channel_id.is_empty()
            && is_command,
        drop_reason: drop.to_string(),
    }
}

fn interaction_decision(facts: &InteractionFacts) -> InteractionVerdict {
    let mut kind = "unknown".to_string();
    let mut choice = String::new();
    if matches!(
        facts.kind.as_str(),
        "approval" | "slash_confirm" | "clarify" | "model_picker" | "feedback"
    ) {
        kind = facts.kind.clone();
    } else if let Some(value) = choice_for(APPROVAL_CHOICES, &facts.action_id) {
        kind = "approval".to_string();
        choice = value.to_string();
    } else if let Some(value) = choice_for(CONFIRM_CHOICES, &facts.action_id) {
        kind = "slash_confirm".to_string();
        choice = value.to_string();
    } else if PICKER_IDS.contains(&facts.action_id.as_str()) {
        kind = "model_picker".to_string();
    } else if facts.action_id == "hermes_feedback" {
        kind = "feedback".to_string();
    } else if facts.action_id.starts_with("hermes_clarify_") {
        kind = "clarify".to_string();
    }
    let settles = matches!(kind.as_str(), "approval" | "slash_confirm" | "clarify");
    let mut verdict = InteractionVerdict {
        kind,
        action: String::new(),
        choice: String::new(),
        authorized: true,
        settles_inline: settles,
        expired: false,
        reason: String::new(),
    };
    if !facts.authorized {
        verdict.action = "drop".to_string();
        verdict.authorized = false;
        verdict.reason = "unauthorized".to_string();
        return verdict;
    }
    if verdict.kind == "unknown" || verdict.kind.is_empty() {
        verdict.action = "drop".to_string();
        verdict.settles_inline = false;
        verdict.reason = "unknown_action".to_string();
        return verdict;
    }
    if verdict.kind == "feedback" {
        verdict.action = "log".to_string();
        verdict.reason = "feedback".to_string();
        return verdict;
    }
    if !facts.requester.is_empty() && facts.requester != facts.user_id {
        verdict.action = "refuse".to_string();
        verdict.reason = "other_requester".to_string();
        return verdict;
    }
    if !facts.valid_value {
        verdict.action = "drop".to_string();
        verdict.reason = "malformed_value".to_string();
        return verdict;
    }
    if facts.already_resolved {
        verdict.action = "drop".to_string();
        verdict.reason = "already_resolved".to_string();
        return verdict;
    }
    if !facts.state_present {
        verdict.action = "expire".to_string();
        verdict.expired = true;
        verdict.reason = "expired".to_string();
        return verdict;
    }
    match verdict.kind.as_str() {
        "approval" => {
            verdict.action = "resolve".to_string();
            verdict.choice = if choice.is_empty() {
                "deny".to_string()
            } else {
                choice
            };
        }
        "slash_confirm" => {
            verdict.action = "resolve".to_string();
            verdict.choice = if choice.is_empty() {
                "cancel".to_string()
            } else {
                choice
            };
        }
        "clarify" => {
            if facts.action_id == "hermes_clarify_other" {
                verdict.action = "await_text".to_string();
                verdict.choice = "other".to_string();
            } else {
                verdict.action = "resolve".to_string();
                verdict.choice = if choice.is_empty() {
                    format!("choice {}", facts.choice_count)
                } else {
                    choice
                };
            }
        }
        "model_picker" => {
            if facts.action_id == "hermes_model_cancel" {
                verdict.action = "dismiss".to_string();
                verdict.choice = "cancel".to_string();
            } else {
                verdict.action = "advance".to_string();
                verdict.choice = "provider".to_string();
            }
        }
        _ => verdict.action = "drop".to_string(),
    }
    verdict.reason = "accepted".to_string();
    verdict
}

fn render_decision(facts: &RenderFacts) -> RenderVerdict {
    fn result(
        mode: &str,
        reason: &str,
        blocks_count: i64,
        feedback: bool,
        truncated: bool,
        escape_broadcast: bool,
    ) -> RenderVerdict {
        RenderVerdict {
            mode: mode.to_string(),
            reason: reason.to_string(),
            blocks_count,
            feedback,
            fallback_text: true,
            truncated,
            escape_broadcast,
        }
    }
    if facts.block_rejected {
        return result(
            "mrkdwn",
            "block_rejection",
            0,
            false,
            facts.chunk_count > 1,
            facts.special_mention,
        );
    }
    if facts.chunk_count > 1 {
        return result(
            "mrkdwn",
            "multi_chunk",
            0,
            false,
            true,
            facts.special_mention,
        );
    }
    if facts.markdown_blocks
        && !facts.content.trim().is_empty()
        && facts.markdown_len <= facts.markdown_block_max
    {
        let feedback = facts.feedback_buttons && 1 < facts.max_blocks;
        return result(
            "markdown_blocks",
            "native_markdown",
            1,
            feedback,
            false,
            false,
        );
    }
    if facts.rich_blocks && facts.block_count > 0 {
        let count = facts.block_count.min(facts.max_blocks);
        let feedback = facts.feedback_buttons && count < facts.max_blocks;
        let reason = if facts.table_detected {
            "table_blocks"
        } else {
            "rich_blocks"
        };
        return result(
            "blocks",
            reason,
            count,
            feedback,
            facts.block_count > facts.max_blocks,
            false,
        );
    }
    result(
        "mrkdwn",
        "plain_mrkdwn",
        0,
        false,
        false,
        facts.special_mention,
    )
}

fn media_decision(facts: &MediaFacts) -> MediaVerdict {
    #[allow(clippy::too_many_arguments)]
    fn result(
        kind: &str,
        media_type: &str,
        eligible: bool,
        reason: &str,
        text_inlined: bool,
        message_type: &str,
        thread_root_images: i64,
        image_cap_exceeded: bool,
    ) -> MediaVerdict {
        MediaVerdict {
            kind: kind.to_string(),
            media_type: media_type.to_string(),
            eligible,
            reason: reason.to_string(),
            text_inlined,
            message_type: message_type.to_string(),
            thread_root_images,
            image_cap_exceeded,
        }
    }
    if !facts.has_files {
        return result("", "", false, "no_files", false, "text", 0, false);
    }
    if facts.file_access == "check_file_info" && !facts.stub_resolved {
        return result("", "", false, "unresolved_stub", false, "text", 0, false);
    }
    if !facts.url_present {
        return result("", "", false, "no_url", false, "text", 0, false);
    }
    let mime = facts.mimetype.as_str();
    let mut kind = "document";
    if mime.starts_with("image/") {
        kind = "image";
    } else if mime.starts_with("audio/") {
        kind = "audio";
    } else if mime.starts_with("video/") {
        kind = if facts.voice_clip {
            "voice clip"
        } else {
            "video"
        };
    }
    let mut media_type = facts.mimetype.clone();
    if kind == "voice clip" {
        media_type = voice_mime(&facts.audio_ext).to_string();
    }
    if (facts.is_document || kind == "document")
        && (facts.size <= 0 || facts.size > DEFAULT_DOCUMENT_MAX_BYTES)
    {
        return result(
            "document",
            "",
            false,
            "oversized_or_unknown",
            false,
            "document",
            0,
            false,
        );
    }
    let text_inlined =
        facts.text_like_ext && facts.decode_ok && facts.size <= DEFAULT_TEXT_INJECT_MAX_BYTES;
    let roots = facts.thread_root_image_count.max(0);
    result(
        kind,
        &media_type,
        true,
        "eligible",
        text_inlined,
        message_type_for_media(kind),
        roots.min(DEFAULT_THREAD_ROOT_IMAGE_MAX),
        roots > DEFAULT_THREAD_ROOT_IMAGE_MAX,
    )
}

fn dedup_decision(facts: &DedupFacts) -> DedupVerdict {
    let ts = if !facts.changed_event_ts.is_empty() {
        facts.changed_event_ts.as_str()
    } else {
        facts.event_ts.as_str()
    };
    if ts.is_empty() {
        return DedupVerdict {
            key: String::new(),
            duplicate: false,
            reason: "missing_ts".to_string(),
            evicted: Vec::new(),
            retained: sorted(&facts.order),
        };
    }
    let key = if facts.team_id.is_empty() {
        ts.to_string()
    } else {
        format!("{}:{}", facts.team_id, ts)
    };
    let duplicate = match facts.seen_at_ms {
        Some(seen) => facts.ttl_ms <= 0 || facts.now_ms - seen < facts.ttl_ms,
        None => false,
    };
    let reason = if duplicate {
        "seen_in_ttl"
    } else if facts.is_edit && facts.processed_ts && facts.changed_event_ts.is_empty() {
        "already_processed"
    } else if facts.seen_at_ms.is_some() {
        "expired"
    } else {
        "new"
    };
    let duplicate =
        duplicate || (facts.is_edit && facts.processed_ts && facts.changed_event_ts.is_empty());
    let mut order: Vec<String> = facts
        .order
        .iter()
        .filter(|entry| *entry != &key)
        .cloned()
        .collect();
    order.push(key.clone());
    let mut evicted: Vec<String> = Vec::new();
    let cap = facts.cache_size.max(0) as usize;
    while order.len() > cap {
        evicted.push(order.remove(0));
    }
    DedupVerdict {
        key,
        duplicate,
        reason: reason.to_string(),
        evicted,
        retained: order,
    }
}

fn reply_decision(facts: &ReplyFacts) -> ReplyVerdict {
    let session = if facts.is_dm {
        let mut value = if !facts.event_thread_ts.is_empty() {
            facts.event_thread_ts.clone()
        } else {
            facts.metadata_thread_ts.clone()
        };
        if value.is_empty() && facts.dm_threads_as_sessions {
            value = facts.ts.clone();
        }
        value
    } else if facts.no_thread_response
        || (!facts.event_thread_ts.is_empty() && facts.event_thread_ts != facts.ts)
    {
        facts.event_thread_ts.clone()
    } else if facts.reply_in_thread_config {
        facts.ts.clone()
    } else {
        String::new()
    };
    let reply_ts = if !facts.reply_in_thread_config {
        let mut existing = if !facts.metadata_thread_id.is_empty() {
            facts.metadata_thread_id.clone()
        } else {
            facts.metadata_thread_ts.clone()
        };
        if !existing.is_empty() && !facts.reply_to.is_empty() && existing == facts.reply_to {
            existing = String::new();
        }
        existing
    } else if !facts.metadata_thread_id.is_empty() {
        facts.metadata_thread_id.clone()
    } else if !facts.metadata_thread_ts.is_empty() {
        facts.metadata_thread_ts.clone()
    } else {
        facts.reply_to.clone()
    };
    ReplyVerdict {
        reply_to_message_id: if session != facts.ts {
            session.clone()
        } else {
            String::new()
        },
        reply_in_thread: !session.is_empty(),
        flat_reply: !facts.reply_in_thread_config,
        chat_type: if facts.is_dm { "dm" } else { "group" }.to_string(),
        session_thread_id: session,
        reply_ts,
    }
}

fn outbound_decision(facts: &OutboundFacts) -> OutboundVerdict {
    let reference = facts.target_ref.trim();
    let mut kind = "invalid";
    let mut resolved = reference.to_string();
    let mut thread = String::new();
    if reference.matches(':').count() == 1 {
        if let Some((head, tail)) = reference.split_once(':') {
            if head.len() >= 9
                && matches!(head.chars().next(), Some('C' | 'G' | 'D'))
                && upper_alnum(head)
                && !tail.is_empty()
            {
                kind = "thread";
                resolved = head.to_string();
                thread = tail.to_string();
            }
        }
    } else if reference.len() >= 9
        && matches!(reference.chars().next(), Some('C' | 'G' | 'D'))
        && upper_alnum(reference)
    {
        kind = "channel";
    } else if reference.len() >= 9 && reference.starts_with('U') && upper_alnum(reference) {
        kind = "user";
    } else if reference.starts_with("<@U") && reference.contains('>') {
        kind = "mention";
        let end = reference.find('>').unwrap_or(reference.len());
        resolved = reference[2..end].to_string();
    } else if reference.starts_with('@') && reference.len() > 1 {
        kind = "user_name";
        resolved = reference[1..].to_string();
    }
    let dm_opened = matches!(kind, "user" | "mention" | "user_name");
    let (route, reason) = if !facts.connected {
        ("not_connected", "not_connected")
    } else if facts.ignored_channel {
        ("refuse", "ignored_channel")
    } else if facts.slash_context_present {
        ("ephemeral", "slash_context")
    } else if facts.stream_finalizing {
        ("stream_seal", "native_stream")
    } else if facts.empty_formatted {
        ("empty_noop", "empty_text")
    } else {
        ("post", "post_message")
    };
    OutboundVerdict {
        route: route.to_string(),
        target_kind: kind.to_string(),
        resolved_chat_id: resolved,
        thread_ts: if route == "post" {
            if thread.is_empty() {
                facts.reply_to.clone()
            } else {
                thread
            }
        } else {
            String::new()
        },
        blocks: facts.blocks_available && route == "post",
        fallback_text: true,
        dm_opened: dm_opened && (route == "post" || route == "empty_noop"),
        reason: reason.to_string(),
    }
}

// --------------------------------------------------------------------------- //
// Entry point
// --------------------------------------------------------------------------- //

pub fn decide(facts: &SlackFacts) -> SlackVerdict {
    let routing = routing_decision(&facts.event);
    let text = text_decision(&facts.message, &facts.authz.bot_user_id);
    let authz = authz_decision(&facts.authz);
    let slash = slash_decision(&facts.slash);
    let interaction = interaction_decision(&facts.interaction);
    let render = render_decision(&facts.render);
    let media = media_decision(&facts.media);
    let dedup = dedup_decision(&facts.dedup);
    let reply = reply_decision(&facts.reply);
    let outbound = outbound_decision(&facts.outbound);

    let (decision, reason) = if routing.kind == "ignore" {
        ("ignore", "ignored_event")
    } else if !routing.drop_reason.is_empty() {
        ("refuse", routing.drop_reason.as_str())
    } else if !authz.admitted {
        ("refuse", authz.reason.as_str())
    } else if routing.kind == "slash" && !slash.drop_reason.is_empty() {
        ("refuse", slash.drop_reason.as_str())
    } else if routing.kind == "interaction"
        && !matches!(interaction.reason.as_str(), "accepted" | "feedback")
    {
        ("refuse", interaction.reason.as_str())
    } else if routing.kind == "message" && text.dropped {
        ("refuse", "empty_message")
    } else if matches!(
        routing.kind.as_str(),
        "message" | "file_shared" | "reaction" | "slash" | "interaction"
    ) {
        ("accept", "accepted")
    } else {
        ("refuse", "unknown_event")
    };
    let no_wrong_bot_delivery = !(!authz.delivery_profile.is_empty()
        && !facts.authz.transport_profile.is_empty()
        && authz.delivery_profile != facts.authz.transport_profile);

    let reason = reason.to_string();
    SlackVerdict {
        routing,
        text,
        authz,
        slash,
        interaction,
        render,
        media,
        dedup,
        reply,
        outbound,
        decision: decision.to_string(),
        reason,
        no_wrong_bot_delivery,
        prompt_cache_stable: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base() -> SlackFacts {
        SlackFacts::from_value(&json!({
            "event": {
                "kind": "message", "ts": "171.000001", "thread_ts": "", "channel_id": "C01234567",
                "channel_type": "channel", "user_id": "Ualice", "bot_user_id": "Ubot",
                "ignored_channel": false, "team_id": "T1", "author_team": "", "no_install": false,
                "dedup_seen": false, "subtype": "", "force_process": false, "mentioned_self": true,
                "mentioned_other": false, "addressed_to_other": false, "is_thread_reply": false,
                "reaction_enabled": false, "reaction_allowlist": [], "reaction_own_only": true,
                "reaction_emoji": "", "reaction_item_user": "Ubot", "reaction_item_type": "message",
                "reaction_thread_ts": "171.000001", "reaction_thread_found": true,
                "reaction_target_channel": "", "reaction_target_thread": ""
            },
            "message": {
                "flat_text": "hello", "block_text": "", "block_only_mention": false,
                "self_mention_stripped": false, "bang_rewritten": false, "media_primary_kind": "",
                "append_block_text": true, "inlined_document_text": false,
                "addressed_to_other": false
            },
            "authz": {
                "user_id": "Ualice", "bot_user_id": "Ubot", "bot_ids": [],
                "allowed_users": ["Ualice"], "gateway_allowed_users": [], "allow_all_users": false,
                "gateway_allow_all": false, "allow_bots": "none", "sender_is_bot": false,
                "injected_auth": "", "runner_auth": "", "is_dm": false, "is_group": true,
                "channel_id": "C01234567", "mentioned_self": true, "addressed_to_other": false,
                "ignored_channel": false, "allowed_channels": [], "require_mention_channels": [],
                "free_response_channels": [], "require_mention": true, "strict_mention": false,
                "thread_require_mention": false, "ignore_other_mentions": false,
                "is_thread_reply": false, "force_process": false, "wake_allowed": false,
                "route_profile": "", "served_profiles": ["default"], "transport_profile": "default",
                "delivery_profile_override": "", "delivery_adapter_present": true,
                "is_secondary": false, "multiplex_active": false, "profile_bound": true,
                "interaction_path": false
            },
            "slash": {
                "command": "/status", "raw_text": "", "channel_id": "C01234567", "team_id": "T1",
                "user_id": "Ualice", "is_dm": false, "disable_dms": false, "ignored_channel": false,
                "allowed_channels": [], "response_url": "", "has_message_thread_ts": false,
                "message_thread_ts": "", "container_thread_ts": "", "message_ts": "",
                "subcommand_mapped": false, "mapped_command": "", "controls_running_turn": false,
                "unauthorized": false
            },
            "interaction": {
                "kind": "", "action_id": "", "value": "Ualice", "user_id": "Ualice",
                "requester": "", "channel_id": "C01234567", "msg_ts": "171.000001",
                "authorized": true, "state_present": true, "already_resolved": false,
                "valid_value": true, "choice_count": 3
            },
            "render": {
                "content": "plain", "markdown_blocks": false, "rich_blocks": false,
                "markdown_len": 5, "markdown_block_max": DEFAULT_MARKDOWN_BLOCK_MAX,
                "feedback_buttons": false, "block_count": 0, "chunk_count": 1,
                "block_rejected": false, "special_mention": false, "table_detected": false,
                "max_blocks": DEFAULT_MAX_BLOCKS, "section_max": DEFAULT_SECTION_MAX
            },
            "media": {
                "has_files": false, "mimetype": "", "filename": "", "size": 0,
                "url_present": false, "file_access": "", "stub_resolved": false, "voice_clip": false,
                "audio_ext": ".m4a", "thread_root_image_count": 0, "text_like_ext": false,
                "decode_ok": true, "is_document": false
            },
            "dedup": {
                "team_id": "T1", "event_ts": "171.000001", "changed_event_ts": "",
                "seen_at_ms": null, "now_ms": 1_000_000, "ttl_ms": DEFAULT_DEDUP_TTL_MS,
                "cache_size": DEFAULT_DEDUP_MAX, "order": [], "processed_ts": false,
                "is_edit": false
            },
            "reply": {
                "ts": "171.000001", "event_thread_ts": "", "metadata_thread_id": "",
                "metadata_thread_ts": "", "reply_to": "", "reply_in_thread_config": true,
                "is_dm": false, "dm_threads_as_sessions": true, "no_thread_response": false,
                "channel_id": "C01234567", "team_id": "T1"
            },
            "outbound": {
                "target_ref": "C01234567", "metadata_team_id": "", "channel_team": "",
                "team_clients_count": 1, "slash_context_present": false, "stream_finalizing": false,
                "empty_formatted": false, "connected": true, "ignored_channel": false,
                "reply_to": "", "blocks_available": false
            }
        }))
    }

    #[test]
    fn defaults_are_python_defaults() {
        let verdict = decide(&base());
        assert_eq!(verdict.decision, "accept");
        assert_eq!(verdict.text.text, "hello");
        assert_eq!(verdict.render.mode, "mrkdwn");
        assert_eq!(verdict.media.reason, "no_files");
        assert_eq!(verdict.dedup.key, "T1:171.000001");
        assert_eq!(verdict.reply.session_thread_id, "171.000001");
        assert_eq!(verdict.outbound.target_kind, "channel");
        assert!(verdict.prompt_cache_stable);
        assert!(verdict.no_wrong_bot_delivery);
    }

    #[test]
    fn app_mention_and_interaction_routes_are_distinct() {
        let mut facts = base();
        facts.event.kind = "app_mention".to_string();
        assert_eq!(decide(&facts).routing.kind, "message");

        let mut facts = base();
        facts.event.kind = "interaction".to_string();
        facts.authz.interaction_path = true;
        facts.interaction.action_id = "hermes_feedback".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.routing.kind, "interaction");
        assert_eq!(verdict.interaction.action, "log");
        assert_eq!(verdict.decision, "accept");
    }

    #[test]
    fn slash_text_and_thread_anchor_follow_the_payload_shape() {
        let mut facts = base();
        facts.event.kind = "slash_command".to_string();
        facts.slash.command = "/hermes".to_string();
        facts.slash.raw_text = "compact 2 weeks".to_string();
        facts.slash.subcommand_mapped = true;
        facts.slash.mapped_command = "/compress".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.slash.text, "/compress 2 weeks");
        assert_eq!(verdict.slash.command, "compress");

        let mut facts = base();
        facts.event.kind = "slash_command".to_string();
        facts.slash.command = "/deploy".to_string();
        facts.slash.raw_text = "prod".to_string();
        facts.slash.container_thread_ts = "171.000003".to_string();
        let verdict = decide(&facts);
        assert_eq!(verdict.slash.text, "/deploy prod");
        assert_eq!(verdict.slash.thread_id, "171.000003");
    }

    #[test]
    fn fail_closed_refusals_never_deliver_to_the_wrong_bot() {
        let mut facts = base();
        facts.authz.is_secondary = true;
        facts.authz.multiplex_active = true;
        facts.authz.profile_bound = false;
        let verdict = decide(&facts);
        assert_eq!(verdict.decision, "refuse");
        assert_eq!(verdict.authz.reason, "unbound_secondary");

        let mut facts = base();
        facts.authz.route_profile = "satellite".to_string();
        assert_eq!(decide(&facts).authz.reason, "unserved_profile");

        let mut facts = base();
        facts.event.ignored_channel = true;
        facts.authz.ignored_channel = true;
        assert_eq!(decide(&facts).reason, "ignored_channel");

        let mut facts = base();
        facts.authz.delivery_profile_override = "satellite".to_string();
        let verdict = decide(&facts);
        assert!(!verdict.no_wrong_bot_delivery);
        assert_eq!(verdict.authz.reason, "wrong_bot");

        let mut facts = base();
        facts.authz.injected_auth = "deny".to_string();
        assert_eq!(decide(&facts).authz.reason, "user_denied");
    }

    #[test]
    fn dedup_is_workspace_scoped_and_bounded() {
        let mut facts = base();
        facts.dedup.seen_at_ms = Some(999_000);
        let verdict = decide(&facts);
        assert!(verdict.dedup.duplicate);
        assert_eq!(verdict.dedup.reason, "seen_in_ttl");

        let mut facts = base();
        facts.dedup.team_id.clear();
        assert_eq!(decide(&facts).dedup.key, "171.000001");

        let mut facts = base();
        facts.dedup.event_ts = "171.000009".to_string();
        facts.dedup.cache_size = 2;
        facts.dedup.order = vec!["T1:171.000001".into(), "T1:171.000005".into()];
        let verdict = decide(&facts);
        assert_eq!(verdict.dedup.evicted, vec!["T1:171.000001"]);
        assert_eq!(
            verdict.dedup.retained,
            vec!["T1:171.000005", "T1:171.000009"]
        );
    }
}
