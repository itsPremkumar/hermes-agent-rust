//! `hermes_backend` — the native Rust backend core.
//!
//! This crate owns the backend vertical slice: configuration, LLM transport,
//! tool registry/dispatch, the agent turn loop, and session persistence.
//! It is additive: the Python backend remains the default until explicitly
//! replaced, and the SQLite `state.db` format is untouched.

#![forbid(unsafe_code)]
#![deny(warnings)]
#![recursion_limit = "256"]

pub mod acp_runtime;
pub mod agent_loop;
pub mod agent_runtime_helpers;
pub mod approval_policy;
pub mod aux_unavailable;
pub mod battery;
pub mod bot_chain;
pub mod cli;
pub mod config;
pub mod config_write_service;
pub mod credential_timestamps;
pub mod cron_runtime;
pub mod cron_timezone;
pub mod delegation_runtime;
pub mod dispatch;
pub mod error;
pub mod gateway_acp;
pub mod gateway_adapters;
pub mod gateway_api_server;
pub mod gateway_approval;
pub mod gateway_approval_flow;
pub mod gateway_attach;
pub mod gateway_auth;
pub mod gateway_auxiliary;
pub mod gateway_backup;
pub mod gateway_boot;
pub mod gateway_browser;
pub mod gateway_command_errors;
pub mod gateway_compaction;
pub mod gateway_config_writes;
pub mod gateway_connectors;
pub mod gateway_control;
pub mod gateway_cron_api;
pub mod gateway_cron_lifecycle;
pub mod gateway_dashboard;
pub mod gateway_delegation;
pub mod gateway_delivery;
pub mod gateway_desktop;
pub mod gateway_dingtalk;
pub mod gateway_discord;
pub mod gateway_events;
pub mod gateway_feishu;
pub mod gateway_files;
pub mod gateway_google_chat;
pub mod gateway_i18n;
pub mod gateway_kanban;
pub mod gateway_lifecycle;
pub mod gateway_line;
pub mod gateway_matrix;
pub mod gateway_mattermost;
pub mod gateway_mcp;
pub mod gateway_media;
pub mod gateway_memory;
pub mod gateway_multiplex;
pub mod gateway_observability;
pub mod gateway_plugin_host;
pub mod gateway_presentation;
pub mod gateway_profile_scope;
pub mod gateway_progress;
pub mod gateway_provider_routes;
pub mod gateway_qqbot;
pub mod gateway_relay;
pub mod gateway_replay;
pub mod gateway_rest;
pub mod gateway_rooms;
pub mod gateway_runtime;
pub mod gateway_secret_store;
pub mod gateway_security;
pub mod gateway_server;
pub mod gateway_server_requests;
pub mod gateway_signal;
pub mod gateway_skill_curator;
pub mod gateway_skill_guard;
pub mod gateway_slack;
pub mod gateway_slash_exec;
pub mod gateway_ssh;
pub mod gateway_state;
pub mod gateway_state_writes;
pub mod gateway_stream;
pub mod gateway_teams;
pub mod gateway_telegram;
pub mod gateway_tickets;
pub mod gateway_tool_catalog;
pub mod gateway_tool_exec;
pub mod gateway_transcript;
pub mod gateway_transport;
pub mod gateway_turn;
pub mod gateway_turn_phases;
pub mod gateway_updater;
pub mod gateway_voice;
pub mod gateway_wecom_whatsapp;
pub mod gateway_whatsapp_cloud;
pub mod handoff_policy;
pub mod kanban_policy;
pub mod lineage_adoption;
pub mod live_browser_runner;
pub mod live_compaction;
pub mod live_config_writer;
pub mod live_control_socket;
pub mod live_control_spawn;
pub mod live_cron;
pub mod live_dashboard_rest;
pub mod live_delegation;
pub mod live_delivery_ledger;
pub mod live_discord_adapter;
pub mod live_discord_client;
pub mod live_email;
pub mod live_env_writer;
pub mod live_feishu_adapter;
pub mod live_google_chat_adapter;
pub mod live_irc;
pub mod live_matrix_adapter;
pub mod live_matrix_client;
pub mod live_mcp_client;
pub mod live_persistence_guards;
pub mod live_platform_router;
pub mod live_plugin_runner;
pub mod live_profile_scope;
pub mod live_qqbot_adapter;
pub mod live_session_authority;
pub mod live_signal_adapter;
pub mod live_skill_injector;
pub mod live_slack_adapter;
pub mod live_slack_client;
pub mod live_slash_runtime;
pub mod live_ssh_adapter;
pub mod live_teams_adapter;
pub mod live_telegram;
pub mod live_telegram_client;
pub mod live_ticket_gate;
pub mod live_token_stream;
pub mod live_web_tools;
pub mod live_wecom_adapter;
pub mod live_whatsapp_cloud_adapter;
pub mod llm;
pub mod mcp_security;
pub mod mcp_tool_bridge;
pub mod mcp_transport;
pub mod native_exec;
pub mod plugin_host;
pub mod profile_distribution;
pub mod profile_identity;
pub mod quota_hold;
pub mod rpc_handlers_a;
pub mod rpc_handlers_b;
pub mod rpc_handlers_c;
pub mod rpc_handlers_d;
pub mod rpc_handlers_e;
pub mod runtime_cwd;
pub mod runtime_scope;
pub mod runtime_self_protection;
pub mod runtime_session_child;
pub mod runtime_session_compression;
pub mod runtime_session_store;
pub mod safe_worker_policy;
pub mod scheduler_delivery;
pub mod scheduler_policy;
pub mod scheduler_prompt;
pub mod secret_scope;
pub mod session;
pub mod session_lifecycle;
pub mod session_meta;
pub mod session_retention;
pub mod structured_output;
pub mod time;
pub mod tools;
pub mod tools_config_mcp;
pub mod turn_lease;
pub mod voice_route;
pub mod wire_cron_runtime;
pub mod wire_dashboard_seams;
pub mod wire_gateway_bindings;
pub mod wire_platform_clients;
pub mod wire_plugin_runtime;
pub mod wire_recovery_ladders;
pub mod wire_skill_slash;
pub mod wire_tool_session;

pub use acp_runtime::{
    ACP_JSONRPC_VERSION, ACP_LIST_SESSIONS_PAGE_SIZE, ACP_METHOD_NOT_FOUND,
    ACP_METHOD_NOT_FOUND_MESSAGE, ACP_PROTOCOL_VERSION, AcpCommand, AcpDispatchError,
    AcpDispatchOutcome, AcpErrorObject, AcpMode, AcpRequest, AcpResponse, AcpSession,
    AcpSessionInfo, acp_method_names, dispatch_acp,
};
pub use agent_loop::{ChatClient, TurnOutcome, final_answer, run as run_turn};
pub use agent_runtime_helpers::{
    HELPER_NAMES, RuntimeHelperFacts, RuntimeHelperVerdict, cache_ttl_means_disabled,
    duration_string_seconds, flatten_content_text, has_litellm_token, intent_ack_continuation_mode,
    is_litellm_route, looks_like_degenerate_final, merge_user_content, resolve_runtime_helpers,
    tool_results_this_turn, trailing_continue_intent, trajectory_gpt_prefix, with_think_block,
};
pub use approval_policy::{
    ApprovalCall, ApprovalMode, BinaryApproval, CallFacts, Decision, DecisionAction, PolicyFacts,
    PolicyProposal, ProposalKind, SuggestRecord, Verdict, batch_is_eligible, classify_call,
    derive_glob, group_approval_batch, guard_key, has_allowlist_shell_operator, is_unsafe_class,
    normalize_mode, normalize_mode_bool, parse_binary_mode, parse_mode, suggest_policy,
    unsafe_root_binary, verdict_from_exit_code,
};
pub use aux_unavailable::{
    NousFact, PoolEntryFact, RegistryFact, UnavailableDecision, UnavailableFacts,
    UnavailableVerdict, missing_provider_credentials_message, nous_credential_present,
    nous_failure_detail, nous_log_level, pool_billing_message, pool_cooldown_message, resolve,
    sentence,
};
pub use battery::{
    BatteryFacts, BatteryStatus, BatteryVerdict, CACHE_TTL_SECONDS, CATEGORY_BAD,
    CATEGORY_CRITICAL, CATEGORY_DIM, CATEGORY_GOOD, CATEGORY_WARN, CacheEntry, CacheFacts,
    GLYPH_CHARGING, GLYPH_DISCHARGING, RawPercent, RawReading, battery_category, battery_glyph,
    battery_status_from_value, clear_cache_decision, format_battery, from_raw_reading,
    raw_reading_from_value, read_battery_decision, read_battery_status,
};
pub use bot_chain::{
    AgentFact, AskFact, AuthorFact, BotChainFacts, BotChainSettings, BotChainVerdict, ChainFact,
    ChainMap, DUPLICATE_REFUSAL, Envelope, NO_REPLY_MARKER, NO_REPLY_REFUSAL, RecipientRefusal,
    ReleaseFact, ReleaseOutcome, SendOutcome, TurnStartOutcome, admit_send, carry_chain,
    chain_map_from_value, chains_value, envelope, hops, max_hops_refusal, new_state, release,
    turn_start,
};
pub use cli::{CliContext, CliError, CommandOutcome, OutcomeKind};
pub use config::Config;
pub use credential_timestamps::{
    EXHAUSTED_TTL_401_SECONDS, EXHAUSTED_TTL_429_SECONDS, EXHAUSTED_TTL_DEFAULT_SECONDS,
    EXHAUSTED_TTL_SOLE_CREDENTIAL_SECONDS, ExpiryDecision, FAILURE_REASON_BILLING,
    FAILURE_REASON_BILLING_UNVERIFIED, STATUS_EXHAUSTED, TimestampFacts, TimestampValue,
    TimestampVerdict, exhausted_ttl, expiry_verdict, parse_absolute_timestamp, rotation_due,
    rotation_verdict,
};
pub use cron_timezone::{
    DstTransition, MisfireClass, TzOffset, advance_past_dst, classify_misfire, local_to_utc_ms,
    utc_to_local_ms,
};
pub use delegation_runtime::{
    CompletionUnit, HEARTBEAT_MIN_MS, HeartbeatState, HeartbeatTick, SlotAllocator, SlotDecision,
    StopChild, StopFanout, TaskFact, heartbeat_tick, stop_fanout, units_of,
};
pub use dispatch::{coerce_args, resolve_alias, tool_error};
pub use error::{BackendError, Result};
pub use gateway_attach::{
    AttachFacts, AttachTarget, AttachVerdict, CLIENT_LAUNCH_ENV, DISCOVER_TIMEOUT,
    GATEWAY_WS_PROTOCOL, GATEWAY_WS_TICKET_PREFIX, RESTART_WAIT_REASON, ReceiptFacts, RuntimeState,
    SERVICE_SESSION_START_WARNING, StartAction, attach_message, attach_target, attach_verdict,
    attachable, failure_message, final_receipt, reattach_allowed, service_session_warning,
    start_action, state_verdict,
};
pub use gateway_boot::{
    BootError, BootFacts, BootVerdict, CommandsCatalogFacts, CommandsCatalogVerdict,
    ConfigFullFacts, ConfigFullVerdict, RuntimeDescribeFacts, RuntimeDescribeVerdict,
    SessionCreateFacts, SessionCreateVerdict, SetupStatusFacts, SetupStatusVerdict, WakeStartFacts,
    WakeStartVerdict, boot_method_names as gateway_boot_method_names, decide as boot_decide,
    dispatch as boot_dispatch,
};
pub use gateway_command_errors::{
    CmdErrFacts, CmdErrKind, CmdErrVerdict, CommandArg, JOURNAL_HINT,
    SYSTEMCTL_UNAVAILABLE_MESSAGE, explain_service_failure, verb_for, verdict,
};
pub use gateway_desktop::{
    CanonicalProviderFact, ConfigShowFacts, ConfigShowSectionVerdict, ConfigShowVerdict,
    DesktopFacts, DesktopVerdict, FreeTierStatusFacts, FreeTierStatusVerdict, ModelOptionsFacts,
    ModelOptionsVerdict, PluginRowFact, PluginRowVerdict, PluginToolsetFact, PluginToolsetVerdict,
    PluginsListFacts, PluginsListVerdict, ProfileRowFact, ProfilesListFacts, ProfilesListVerdict,
    ProviderRowFact, RuntimeCheckFacts, RuntimeCheckVerdict, decide as desktop_decide,
    desktop_method_names, dispatch as desktop_dispatch,
};
pub use gateway_events::{
    AuthorityFacts, EventContext, EventFrame, GATEWAY_READY, GatewayEvent, GatewayReadyFacts,
    GatewayReadyPayload, GatewayReadyVerdict, MESSAGE_COMPLETE, MESSAGE_DELTA, MESSAGE_START,
    MessageCompletePayload, MessageDeltaPayload, MessageRef, MessageStartPayload, SESSION_CREATED,
    SESSION_UPDATED, SessionReceipt, SkinPayload, TurnStatus, frame_seq, gateway_ready,
    gateway_ready_verdict, message_complete, message_delta, message_start, notification,
    session_authority_enabled, session_created, session_updated,
};
pub use gateway_multiplex::{
    MultiplexFacts, MultiplexVerdict, cross_profile_allowed, host_serves_named_profile,
    profile_for_route, route_root, route_verdict, settled_explicit_flag,
};
pub use gateway_progress::{
    LEAD_S, MAX_ADAPTIVE_TIMEOUT, MIN_CPU_PER_WINDOW_S, PROGRESS_WINDOW_S, ProgressCheck,
    ProgressFacts, ProgressVerdict, ProgressWindow, SAMPLE_EVERY_S, progress_copy,
    progress_verdict, should_report,
};
pub use gateway_runtime::{
    Adapter, ContractAdapter, DeliverySink, FailClosedSink, GatewayError, NormalizedInbound,
    NormalizedOutbound, RecordingSink, Router, TransportKind, is_delivery_allowed,
};
pub use gateway_stream::{
    ADMISSION_STATUSES as STREAM_ADMISSION_STATUSES, COMPLETE_PAYLOAD_FIELDS,
    COMPLETION_STATUSES as STREAM_COMPLETION_STATUSES, DELTA_PAYLOAD_FIELDS, Delta,
    EVENT_MESSAGE_COMPLETE as STREAM_EVENT_MESSAGE_COMPLETE,
    EVENT_MESSAGE_DELTA as STREAM_EVENT_MESSAGE_DELTA, EVENT_METHOD as STREAM_EVENT_METHOD,
    JSONRPC_VERSION as STREAM_JSONRPC_VERSION,
    METHOD_PROMPT_RECEIPT as STREAM_METHOD_PROMPT_RECEIPT, RECEIPT_PARAM_FIELDS, ReceiptSkipReason,
    ReceiptVerdict, STREAM_FACT_KEYS, StreamFacts, StreamFrame, StreamFrameKind, StreamPlan,
    StreamRefusalReason, StreamVerdict, TERMINAL_RECEIPT_STATUSES, chunk_stream,
    message_complete_payload, prompt_receipt_verdict, stream_plan,
};
pub use gateway_tickets::{
    DiscoveryCheck, MAX_REQUEST_LINE_BYTES, MAX_TICKET_CHARS, MintOutcome, PROFILE_NOT_SERVED,
    ProfileHomeResolution, TICKET_PURPOSES, TICKET_TTL_SECONDS, TICKETS_PROTOCOL, TicketFacts,
    TicketMatchKind, TicketRequestId, TicketRequestShape, TicketScope, TicketVerdict,
    discovery_verdict, ticket_matches, ticket_verdict,
};
pub use gateway_transport::{
    AcceptedUpgrade, ClientFrame, ConfigGetFact, DispatchError, DispatchOutcome, FrameError,
    GatewayFacts, GatewayQuery, GatewayRpcError, GatewayRpcRequest, GatewayRpcResponse,
    JSONRPC_INVALID_PARAMS, JSONRPC_METHOD_NOT_FOUND, JSONRPC_METHOD_NOT_FOUND_MESSAGE,
    JSONRPC_VERSION, RpcRequestError, ServePlan, ServePlanFacts, ServeRefusal, SessionFact,
    ToolsetFact, UPGRADE_PATH, UpgradeDecision, UpgradeReject, UpgradeRequest,
    WEBSOCKET_MAGIC_GUID, WEBSOCKET_VERSION, base64_decode, base64_encode, boot_method_names,
    build_serve_plan, close_frame, dispatch, encode_server_frame, error_envelope, is_loopback_host,
    method_not_found_envelope, parse_client_frame, parse_query, parse_rpc_request,
    parse_upgrade_request, pong_frame, rejection_response, reply_to_client_frame,
    sec_websocket_accept, server_text_frame, sha1, success_envelope, switching_protocols_response,
    ticket_subprotocol, upgrade_decision, upgrade_for_plan,
};
pub use gateway_turn::{
    ADMITTED_STATUSES, AdmissionChecks, AdmissionFacts, AdmissionReceipt, AdmissionRefusalReason,
    AdmissionStatusKind, AdmissionVerdict, COMPLETION_STATUSES, DestinationFacts, FRAME_SEQUENCE,
    FrameChannel, METHOD_PROMPT_RECEIPT, METHOD_PROMPT_SUBMIT, REWRITE_METHODS, SessionRefView,
    SettlementRefusalReason, SettlementVerdict, TurnFacts, TurnFrame, TurnFrameKind, TurnPlan,
    TurnRefusalReason, TurnVerdict, canonical_request, canonical_result, plan_turn,
    project_admission, settle_admission_reply, submit_params_with_capability,
};
pub use handoff_policy::{
    ClaimOutcome, ClaimVerdict, HandoffEligibility, HandoffFacts, HandoffTarget,
    HandoffTargetSelection, HandoffVerdict, build_handoff_payload, claim_due, classify_claim,
    handoff_eligible, normalize_fail_reason, normalize_platform, select_handoff_target,
};
pub use kanban_policy::{
    BoardArgVerdict, BoardSwitchVerdict, DEFAULT_CLAIM_HEARTBEAT_MAX_STALE_SECONDS, KanbanFacts,
    KanbanVerdict, ReclaimVerdict, ResumeAllowReason, ResumeVerdict, SlugVerdict,
    UNVERIFIED_WORKER_FINGERPRINT, board_arg_rc, board_arg_verdict, board_switch_rc,
    board_switch_verdict, bound_interpreter_gone, dispatcher_owned_run, managed_run_exit_code,
    normalize_board_slug, owner_attempt_note, owner_attempt_provably_over, owner_process_gone,
    owner_reclaim_blocked, owner_reclaim_blocked_after_kill, owner_reclaim_paused, pid_recycled,
    reclaim_error, resume_refusal_message, resume_verdict, worker_alive,
};
pub use lineage_adoption::{
    DEFAULT_RETIRE_DONOR, END_REASON_ADOPTED, ImportResultView, LineageFacts, LineageVerdict,
    SegmentFacts, adoption_complete, adoption_verdict, donor_is_ahead, import_entry, result_dict,
    retire_segment_allowed,
};
pub use llm::{LlmClient, Message, ToolSpec};
pub use mcp_security::{
    EnvPolicy, McpFacts, McpVerdict, command_allowed, env_var_policy, trust_verdict,
};
pub use plugin_host::{
    InstallState, PluginCatalogEntry, build_catalog, find_plugin, plugins_by_kind,
    resolve_install_state,
};
pub use profile_distribution::{
    CRON_STORE_REL, DEFAULT_DIST_OWNED, DistributionFacts, DistributionVerdict,
    ENV_EXAMPLE_FILENAME, ENV_TEMPLATE_FILENAME, EnvRequirementFact, MANIFEST_FILENAME, VersionOp,
    env_template, hermes_requires_verdict, is_installer_owned_path, looks_like_git_url,
    merges_per_root, owned_entry_included, parse_semver,
};
pub use profile_identity::{
    ConfigMigrationVerdict, ConfigValue, ControlAnswer, ProfileFacts, ProfileRoute, ProfileVerdict,
    RouteId, RouteMessage, bot_profile_key, coerce_route_id, control_answer_failure,
    derive_profile_home, derive_profile_id, is_whatsapp_non_user_chat, match_profile_route,
    merged_config, normalize_profile_name, resolve_config_value, route_for_profile,
    should_migrate_profile_config, validate_profile_name,
};
pub use quota_hold::{
    HOLD_SLACK_SECONDS, QuotaDecision, QuotaFacts, QuotaScheduleKind, QuotaVerdict, hold_eligible,
    is_recovery_fire, plan_hold, release_verdict, window_end_ms,
};
pub use runtime_cwd::{
    CwdFacts, CwdVerdict, agent_cwd_path, agent_cwd_verdict, configured_cwd_path,
    configured_cwd_verdict, context_cwd_path, context_cwd_verdict, declared_session_cwd,
    install_tree_verdict, is_install_tree, resolve_configured_cwd_verdict, scoped_terminal_cwd,
};
pub use runtime_self_protection::{
    MAX_CANDIDATE_CWDS, ProtectedEntry, ProtectionFacts, ProtectionKind, ProtectionVerdict, cap,
    is_directory_change, is_protected_path, overlaps, segment_deletes_runtime, strip_prefixes,
    uv_uninstall_target, version_spec_matches,
};
pub use safe_worker_policy::{
    BindKind, ConfigShape, FlagValue, RUNTIME_IMPORTS, WorkerFacts, WorkerVerdict, bind_verdict,
    current_policy_verdict, has_config_snapshot, safe_worker_enabled,
};
pub use scheduler_delivery::{
    DeliverValue, DeliveryFacts, DeliveryOrigin, DeliveryTarget, DeliveryVerdict, FailureCopy,
    FailureCopyKind, HomeTarget, SendResultFacts, confirm_adapter_delivery,
    cron_mirror_delivery_enabled, delivery_lane, delivery_target, delivery_targets,
    delivery_targets_for, delivery_verdict, failure_copy, inchannel_seed_allowed,
    normalize_deliver_value, notify_enabled, parse_bot_chat_deliver_token, resolve_origin,
    should_wrap_cron_response, target_matches_origin, target_mirror_eligible, transient_reason,
    unresolved_delivery_outcome,
};
pub use scheduler_policy::{
    AuthorityVerdict, LivenessClass, OwnershipVerdict, PauseIdentity, PreflightCheck,
    PreflightVerdict, RecoveryStatus, SchedulerFacts, authority_verdict, claim_owner_is_dead,
    liveness_classify, may_lift_pause, ownership_verdict, preflight_verdict, record_serves_profile,
};
pub use scheduler_prompt::{
    CRON_HINT, ContextBlock, ContextSource, MAX_CONTEXT_CHARS, PromptBuild, PromptFacts,
    PromptVerdict, SELF_CONTEXT_INTRO, SINGLE_SKILL_INSTRUCTION, ScriptResult, SkillsValue,
    UPSTREAM_CONTEXT_INTRO, append_user_instruction, archive_answer, build_prompt,
    clip_to_context_budget, context_lines, job_doc_header, prepend_context_block, prompt_verdict,
    skill_names, wake_gate,
};
pub use secret_scope::{
    ScopeFacts, ScopeVerdict, bind_profile, child_scope, resolve_key, resolve_scope, scope_has_key,
    set_multiplex_active,
};
pub use session::{SessionStore, new_session_id, valid_session_id};
pub use session_lifecycle::{
    LifecycleFacts, LifecycleVerdict, ScopeBinding, lifecycle_verdict, memory_flush_allowed,
    release_scope_for, title_result_ok, title_source_valid, transcript_caught_up,
};
pub use session_meta::{
    DEFAULT_HEX_LEN, MAX_DERIVED_TITLE_CHARS, STAMP_LEN, SessionId, is_valid_profile_name,
    profile_sessions_dir, session_file_name, session_id_from_facts, session_stamp,
    title_from_first_message, validate_session_id,
};
pub use session_retention::{
    ArchiveCriteria, IdInput, RetentionFacts, RetentionVerdict, VacuumDecision, archive_criteria,
    archive_throttle_elapsed, normalize_deleted_ids, payload_primary, prune_verdict, seconds_since,
};
pub use structured_output::{
    OutputValidation, StripResult, StructuredFacts, StructuredVerdict, strip_format,
    structure_verdict, validate_output,
};
pub use tools::{Registry, ToolContext};
pub use tools_config_mcp::{
    ChangeResult, ChecklistResult, McpChangeAction, McpConfigFacts, McpConfigVerdict,
    McpTargetSplit, apply_mcp_change, apply_mcp_checklist, classify_targets, decide,
    matches_name_filter, mcp_preselected, successful_targets,
};
pub use turn_lease::{
    LEASE_TTL_SECONDS, LEASE_WAIT_SECONDS, LeaseConfigFacts, LeaseFacts, LeaseOperation,
    LeaseVerdict, REFRESH_EXPIRY_MARGIN_S, REFRESH_WRITE_PATIENCE_S, TTL_FLOOR_S,
    TURN_LEASE_SWEEP_GRACE_SECONDS, is_lease_expired, lease_timeout_ms, lease_verdict,
};
pub use voice_route::{
    REASON_CONTEXT_TOO_LARGE, REASON_PROVIDER_NOT_CONFIGURED, REASONING_FLOOR_EFFORT,
    ReasoningConfig, TASK, VoiceDecision, VoiceFacts, VoiceRouteTarget, VoiceVerdict,
    decide_voice_route, fits, lowest_effort, reasoning_config_from_value, reasoning_config_value,
    route_target, session_own_fields, voice_reasoning,
};
