//! `hermes_core` — pure Rust port of Hermes' CPU-bound backend helpers.
//!
//! Compile-time safety is enforced at crate level:
//!   * `forbid(unsafe_code)` — no unsafe blocks anywhere.
//!   * `deny(warnings)` — every warning is a build failure (mirrors `clippy -D warnings`).
//!
//! This crate has NO Python dependency. The PyO3 bridge lives in the separate
//! `hermes_py` crate, so the core can be tested and benchmarked standalone.

#![forbid(unsafe_code)]
#![deny(warnings)]

pub mod account_usage;
pub mod account_usage_cache;
pub mod account_usage_nous;
pub mod acp_client;
pub mod acp_openai_bridge;
pub mod activity_tracking;
pub mod agent_init_fallback;
pub mod agent_init_ollama;
pub mod agent_init_params;
pub mod agent_init_session;
pub mod api_call;
pub mod api_error_recovery;
pub mod api_error_summary;
pub mod api_request;
pub mod api_request_hooks;
pub mod async_utils;
pub mod autorecover_ladder;
pub mod aux_accounting;
pub mod aux_async_rebuild;
pub mod aux_call_outcome;
pub mod aux_client_registry;
pub mod aux_error_policy;
pub mod aux_fallback_recovery;
pub mod aux_hooks;
pub mod aux_managed_local;
pub mod aux_rate_limit_backoff;
pub mod aux_reasoning_floor;
pub mod aux_stream_watchdog;
pub mod aux_structured_output;
pub mod aux_task_config;
pub mod backend_identity;
pub mod background_review;
pub mod client_lifecycle;
pub mod codex_runtime_history_seed;
pub mod compression;
pub mod compression_notice;
pub mod compression_plan;
pub mod context_compaction;
pub mod context_file_sources;
pub mod cron_model;
pub mod cron_store;
pub mod dead_connections;
pub mod final_response;
pub mod hooks_rules;
pub mod inline_tool_policy;
pub mod iteration_budget;
pub mod memory_model;
pub mod memory_provider_init;
pub mod message_alternation;
pub mod plan_limits;
pub mod primary_runtime_snapshot;
pub mod prompt_assembly;
pub mod prompt_cache_boundary;
pub mod query_safety;
pub mod response_check;
pub mod response_intake;
pub mod retry_state;
pub mod scripted_prelude;
pub mod search_policy;
pub mod skill_catalog;
pub mod skill_curator;
pub mod skill_frontmatter;
pub mod stop_gates;
pub mod tokens;
pub mod tool_result_classification;
pub mod tool_search;
pub mod tool_search_validation;
pub mod turn_liveness;
pub mod turn_preflight;
pub mod turn_summary;
pub mod turn_usage;

pub use account_usage::{
    AccountUsageFacts, AccountUsageVerdict, RenderWindowFact, ResetResultFact, SnapshotFact,
    WindowFact, account_usage_verdict, anthropic_details, anthropic_windows, codex_backend_urls,
    codex_banked_resets, codex_details, codex_headers, codex_snapshot_identity,
    codex_window_labels, format_percent_used, format_reset, format_utc_stamp, is_num,
    openrouter_decision, parse_dt, plural, py_round, redeemed, render_account_lines, render_bar,
    render_usage_window_lines, reset_guard, reset_outcome, reset_phrase, snapshot_available,
    title_case_slug, unavailable, usage_windows,
};
pub use account_usage_cache::{
    CachedVerdict, REFRESH_AFTER_S, RefreshClaimVerdict, RefreshEntriesVerdict,
    RefreshProvidersVerdict, RefreshRequestFact, ReleaseVerdict, RememberVerdict,
    SNAPSHOT_STALE_AFTER_S, SlotKey, UsageCacheFacts, UsageCacheVerdict, cached_lookup,
    claim_refresh_decision, has_account_usage_decision, identity_id_for, refresh_due_entries,
    refresh_due_providers, release_refresh, remember_decision, slot_key,
    snapshot_is_stale_decision, usage_cache_verdict,
};
pub use account_usage_nous::{
    AccessFact, AccountInfoFact, BpWindowFact, CreditsStateFact, CreditsUsageFieldsFact,
    CreditsViewFact, HeaderOverlayFact, NousGaugeFact, NousSnapshotFact, NousUsageFacts,
    NousUsageVerdict, NousWindowFact, PortalWindowFact, SubscriptionFact, TopTierFact,
    UsageRowsFact, apply_header_gauge, bp_window, build_credits_view, build_nous_credits_snapshot,
    credits_usage_fields, fmt_usd, header_gauge_percent, is_finite_num, nous_snapshot,
    nous_usage_lines, nous_usage_verdict, nous_usage_view_lines, snapshot_from_credits_state,
    usage_window_rows, window_top_tier_line,
};
pub use acp_client::{
    AcpClientFacts, AcpClientVerdict, acp_supported, build_subprocess_env, effective_timeout,
    enabled_id_list, ensure_path_within_cwd, format_messages_as_prompt, fs_read_text_file,
    fs_write_text_file, jsonrpc_error, jsonrpc_result, legacy_session_model_ids,
    model_config_option, model_selection_request, never_disabled, render_message_content,
    resolve_home_dir, session_model_ids,
};
pub use acp_openai_bridge::{
    AcpBridgeFacts, AcpBridgeVerdict, BuildCallFact, ChunkChoice, ChunkFact, CompletionFact,
    ExtractResult, FunctionDelta, FunctionInput, MessageInput, NamedFunctionResult, OpenAiToolCall,
    StreamChunksVerdict, StreamDelta, TOOL_CALL_CONTRACT, ToolCallDelta, ToolCallFunction,
    ToolCallInput, ToolSpecFact, build_openai_tool_call, completion_to_stream_chunks,
    extract_tool_calls_from_text, named_function, parse_tool_call, py_json_dumps_utf8,
    render_tool_bridge_sections, tool_specs_from_openai_tools,
};
pub use activity_tracking::{
    ACTIVITY_DESCRIPTION_MAX, ActivityFacts, ActivityLabels, ActivityProvenance, ActivityVerdict,
    SESSION_ACTIVITY_HEARTBEAT_MIN_INTERVAL_SECONDS, TouchOutcome, activity_verdict,
    bound_activity_description, build_activity_snapshot, is_terminal_compression_provenance,
    labels_after_turn, normalize_activity_provenance, persist_activity_due, touch_activity,
};
pub use agent_init_fallback::{
    ApiModeDecision, InitFallbackFacts, InitFallbackVerdict, chain_notice, fallback_entries,
    init_fallback_verdict, recompute_api_mode,
};
pub use agent_init_ollama::{
    ClampDecision, NumCtxDecision, NumCtxSource, OllamaFacts, OllamaVerdict,
    clamp_compressor_to_ollama_num_ctx, configure_ollama_num_ctx, ollama_verdict,
};
pub use agent_init_params::{
    CALLBACK_PARAMS, GATEWAY_IDENTITY_PARAMS, InitParamsFacts, InitParamsVerdict,
    PASSTHROUGH_PARAMS, callback_attrs, effective_param, gateway_identity_attrs,
    init_params_verdict, memory_provider_kwargs, passthrough_attrs,
};
pub use agent_init_session::{
    PublishRoute, SessionInitFacts, SessionInitVerdict, agent_interface, publish_route,
    session_init_verdict, stand_in_interface, writer_interface,
};
pub use api_call::{
    ApiCallFacts, ApiCallVerdict, CallDecision, CallRole, InterruptDecision, NousRateDecision,
    call_role, handle_api_interrupt_decision, nous_rate_guard_decision, perform_api_call_decision,
    should_stream,
};
pub use api_request::{
    ApiRequestAction, ApiRequestFacts, ApiRequestVerdict, apply_extra_header,
    build_request_decision,
};
pub use api_request_hooks::{
    ErrorHookFacts, HookFacts, HookSkipReason, HookVerdict, JsonInput,
    ResponseFacts as HookResponseFacts, UsageSummaryFacts, clamp_payload_limit, error_hook_verdict,
    hook_jsonable, is_sensitive_hook_key, py_json_dumps as hook_py_json_dumps, request_payload,
    response_payload, sanitize_payload, usage_summary,
};
pub use async_utils::{
    AsyncFacts, AsyncVerdict, ConsumeOutcome, LogCall, ScheduleOutcome, ScheduleVerdict,
    async_verdict, consume_detached_task_decision, safe_schedule_decision,
};
// `RecoveryVerdict` is already re-exported from autorecover_ladder; alias this module's action
// enum at the crate root (same pattern as BudgetFacts / AlternationMessageFact).
pub use api_error_recovery::{
    ApiErrorFacts, ApiErrorKind, RecoveryOutcome, RecoveryVerdict as ApiErrorRecoveryVerdict,
    attempts_made, fallback_eligible, is_client_error, is_local_validation_error,
    retryable_client_reason, settle_action, settle_retry_count,
};
pub use api_error_summary::{
    ErrorSummaryFacts, ErrorSummaryKind, ErrorSummaryVerdict, PROVIDER_STREAM_PARSE_MARKERS,
    error_summary_verdict, http_prefix, is_provider_stream_parse_error, is_xai_entitlement_text,
};
pub use autorecover_ladder::{
    AutoRecoveryDecision, LADDER_BASE_DELAY_S, LADDER_CAP_S, LadderWait, RETRY_AFTER_CAP_S,
    RecoveryFacts, RecoveryVerdict, WaitSource, auto_recover_decision, auto_recovery_cycles,
    is_transient_reason, ladder_base_delay, ladder_eligible, ladder_exhausted, ladder_notice,
    ladder_wait_seconds,
};
pub use aux_accounting::{
    AuxAccountingFacts, AuxAccountingVerdict, ContextDecision, EXCLUDED_TASKS, RecordOutcome,
    RecordingPath, ResetDecision, TokenCountsFact, aux_accounting_verdict, has_token_usage,
    is_excluded_task, model_name, noop_reason, record_aux_decision, recording_path,
    reset_accounting_decision, set_accounting_decision,
};
pub use aux_async_rebuild::{
    CredentialSource, RebuildFacts, RebuildVerdict, async_api_key, configured_default_headers,
    rebuild_verdict,
};
pub use aux_call_outcome::{
    CallOutcomeFacts, CallOutcomeResult, CallOutcomeVerdict, PROVIDER_ERROR_ATTR,
    embedded_provider_error, error_class, is_cancellation, outcome_for,
};
pub use aux_client_registry::{
    ArmOutcome, AuxRegistryFacts, AuxRegistryVerdict, REGISTRY_AUTHTYPE_ARMS, RegistryArm,
    RouteDecision, aux_client_registry_verdict, build_and_route, credentials_complete, log_once,
    model_candidate, normalized_base_url, probe_credentials_ready, registry_arm_for,
};
pub use aux_error_policy::{
    AUTH_ERROR, AuxErrorLabel, AuxErrorPolicyFacts, AuxErrorPolicyVerdict, AuxFailoverReason,
    CONNECTION_ERROR, INVALID_PROVIDER_RESPONSE, LONG_CONTEXT_TIER, MODEL_INCOMPATIBLE,
    MODEL_NOT_FOUND, PAYMENT_ERROR, PROVIDER_OVERLOADED, RATE_LIMIT, REQUEST_TIMED_OUT,
    SERVER_ERROR, STRUCTURED_PROVIDER_ERROR, UNKNOWN_REASON, auth_refresh, benches_provider,
    fallback_label, ladder_accepts, policy_verdict, resend_cannot_help, same_key_retry,
    same_provider_retry, stream_negotiation_reraises,
};
pub use aux_fallback_recovery::{
    AuxFallbackFacts, AuxFallbackVerdict, FailureFacts, PARAMETER_RUNGS, RecoveryKind, Repair,
    SendFacts, aux_fallback_verdict, benches_provider as aux_recovery_benches_provider,
    fallback_label as aux_recovery_fallback_label, ladder_accepts as aux_recovery_ladder_accepts,
    param_rung_accepts, reapply_repairs, resend_cannot_help as aux_recovery_resend_cannot_help,
    select_rung, with_reasoning_floor as aux_recovery_with_reasoning_floor, without_max_tokens,
    without_reasoning_fields,
    without_structured_output_format as aux_recovery_without_structured_output_format,
    without_temperature,
};
pub use aux_hooks::{
    AuxBase, AuxHookFacts, AuxHookVerdict, DispatchOutcome, POST_AUXILIARY_CALL,
    PRE_AUXILIARY_CALL, PostOutcome, PostShape, PreMetrics, aux_hook_verdict, build_base,
    close_loop_aux, dispatch, events_for, field, first_choice_message,
    main_loop_api_request_allowed, message_count, post_payload, post_shape, pre_messages,
    pre_metrics, system_prompt,
};
pub use aux_managed_local::{
    MANAGED_LOCAL_STATE_TTL_S, ManagedLocalFacts, ManagedLocalVerdict, cache_fresh,
    is_managed_local_endpoint, managed_local_netloc, managed_local_verdict, netloc_of,
    parse_state_netloc,
};
pub use aux_rate_limit_backoff::{
    LadderStep, RATE_LIMIT_BACKOFF_BASE, RATE_LIMIT_BACKOFF_CAP, RATE_LIMIT_RETRIES,
    RATE_LIMIT_RETRY_AFTER_CAP, RateLimitFacts, RateLimitVerdict, RungsDecision, RungsOutcome,
    backoff_base, rate_limit_retry_after, rate_limit_rungs_decision, rate_limit_verdict,
    rate_limit_wait, rate_limit_wait_for, route_label,
};
pub use aux_reasoning_floor::{
    REASONING_FLOOR_EFFORT, ReasoningFloorFacts, ReasoningFloorVerdict, catalog_marks_mandatory,
    floor_pair_key, floor_reasoning_config, is_disabled, is_disabled_effort, known_reasoning_floor,
    reasoning_floor_verdict, remember_pair, route_key as reasoning_floor_route_key,
    with_reasoning_floor,
};
pub use aux_structured_output::{
    StructuredOutputFacts, StructuredOutputVerdict, is_capability_rejection, remember_rejection,
    response_format_type, route_key, structured_output_verdict, without_structured_output_format,
    without_unsupported_response_format,
};
pub use aux_task_config::{
    AUX_ROUTE_KEYS, INHERITED_ROUTE_KEYS, PluginEntryFacts, TaskConfigFacts, TaskConfigVerdict,
    authoritative_auxiliary_task, auxiliary_task_config, core_rooted, holds_task_override,
    layer_over_inherited, route_is_pinned,
};
pub use backend_identity::{
    BackendIdentity, FailureScope, IdentityFacts, IdentityVerdict, both_first_class,
    identity_verdict, norm, same_credential_surface, same_deployment, same_endpoint,
    should_skip_candidate,
};
pub use background_review::{
    BACKGROUND_REVIEW_CANCEL_TIMEOUT_SECONDS, BACKGROUND_WORK_POLL_SECONDS,
    BACKGROUND_WORK_WAIT_SECONDS, BackgroundReviewFacts, BackgroundReviewVerdict, CallDetails,
    FROZEN_TOOL_SNAPSHOT_GENERATION, MetadataFacts, ParentFacts, PriorKeys,
    REVIEW_INPUT_CONTEXT_FRACTION, REVIEW_MAX_INPUT_TOKENS_CAP, REVIEW_MAX_INPUT_TOKENS_FALLBACK,
    REVIEW_MAX_ITERATIONS, RoutingVerdict, ScopeFacts as BackgroundReviewScopeFacts, SettingsGate,
    Translations, WhitelistVerdict, action_lines, auto_deny, background_review_verdict,
    build_memory_write_metadata, classify_review_result, collect_review_call_details,
    context_derived_review_input_budget, digest_history, focus_suffix, fork_init_kwargs,
    memory_op_line, msg_text, parent_can_emit_tool_calls, preview, prior_tool_keys, prompt_name,
    publish_summary, resolve_review_runtime, review_input_token_budget, review_task_config,
    routed_reasoning_config, skip_secret, spawn_skip, summarize, task_block, tool_messages,
    verbose_memory_lines, verbose_skill_line,
};
pub use client_lifecycle::{
    CheckoutAction, ClientLifecycleVerdict, ClosedAttr, LifecycleFacts, TakeOutcome,
    api_kwargs_have_image_parts, checkout_request_slot, client_lifecycle_verdict,
    is_openai_client_closed, is_reuse_reason, release_request_slot, should_adopt_env_credentials,
    should_store_request_slot, take_request_slot, valid_credential_pair,
};
pub use codex_runtime_history_seed::{
    HistorySeedFacts, HistorySeedVerdict, MAX_HISTORY_SEED_CHARS, render_history_seed, render_row,
    text_of,
};
pub use compression::{
    bullets, dedupe_append, extract_pruned_skill_names, failure_suffix, is_summary_refusal,
    last_assistant_index, last_index_with_role, payload_failure_suffix,
    reasoning_details_text_chars, result_failure_suffix, serialized_length_for_budget,
    short_error_text, skill_pruned_marker, synthetic_user_row,
};
pub use compression_notice::{
    NoticeFacts, NoticeVerdict, compression_notice_verdict, notice_seen, notice_state, notice_text,
    summary_line,
};
pub use compression_plan::{
    CompressionMessage, MAX_TAIL_MESSAGE_FLOOR, MessageRole, PRUNE_MIN_CHARS, PrunePolicy,
    prune_old_tool_results, select_compression_boundary, tail_protection_span,
};
pub use context_compaction::{
    BlockedCompressFacts, CompactionFacts, CompactionVerdict, IdleCompactionFacts,
    OverflowContentFact, OverflowWarnDecision, OverflowWarnFacts, PassProgressFacts,
    PreflightEstimateFacts, blocked_compress_reason, codex_native_auto_compaction,
    compression_made_progress, compression_warrants_another_preflight_pass, pass_progress_verdict,
    preflight_verdict, rearm_uncompressed_overflow_warn, refund_api_call, should_idle_compact,
    should_run_preflight_estimate,
};
pub use context_file_sources::{
    DiscoveredSourceFact, SoulSourceFact, SourceFacts, SourceStatus, SourceVerdict, parse_status,
    render_context_file_lines, source_verdict,
};
pub use dead_connections::{
    ClientLabel, DeadConnFacts, DeadConnVerdict, ProbeResult, SocketOutcome,
    cleanup_dead_connections, count_dead_pool_sockets, socket_is_dead,
};
pub use final_response::{
    AckMode, ContinuationKind, EPHEMERAL_SCAFFOLDING_FLAGS, FinalFacts, FinalVerdict,
    MARKER_REPLY_EXIT_REASON, MAX_ACK_CONTINUATIONS, MAX_DROPPED_TOOLCALL_RETRIES,
    STOP_PATH_MIN_CHARS, bare_marker_after_reply, continuation_kind,
    dropped_toolcall_reprompt_needed, extract_final_response, finish_verdict,
    pop_ephemeral_scaffolding, runaway_repetition_stop,
};
pub use hooks_rules::{
    HookAction, HookDecision, HookEvent, HookRule, evaluate_hooks, merge_hook_results,
    merge_reasons,
};
pub use inline_tool_policy::{
    DECLARED_DEADLINE_GRACE_MS, DeadlineVerdict, EMPTY_TOOL_NAME_ERROR, FINISH_REASON_LENGTH,
    INLINE_TOOL_NAMES, InlineToolKind, InvokeToolRoute, SchemaFacts, ToolCallFacts,
    ValidationAction, ValidationReason, ValidationVerdict, batch_deadline, deadline_verdict,
    deadline_with_floor, declared_deadline_floor, inline_tool_for, invalid_tool_name_error_content,
    invoke_tool_route, is_inline_tool, is_invoke_tool_pre_memory_manager, preview_name,
    validate_tool_call,
};
pub use memory_provider_init::{
    DEFAULT_KIND, MemProviderFacts, MemProviderVerdict, ResolvedProvider, TranscriptKwargs,
    WarnDecision, mem_provider_verdict, resolve_memory_provider, stored_transcript_kwargs,
    unavailable_warning_key, unavailable_warning_message, warn_once_decision,
};
pub use turn_usage::{
    BillingRouteVerdict, CanonicalUsageFacts, MoaOutcome, ONESHOT_SOURCE, QueueUsageVerdict,
    SUBSCRIPTION_INCLUDED, TokenCountsVerdict, UsageBuckets, UsageFacts, UsageVerdict,
    aggregator_cost_identity, cache_clock_column, cache_line, cache_vprint_line, cost_delta,
    fold_moa_usage, queue_usage_decision, record_response_usage_decision, response_ident,
    response_reasoning_tokens, session_source_from, should_rearm_compression_budget, usage_buckets,
};
// `BudgetFacts` is already re-exported from prompt_cache_boundary; alias this module's
// injected-fact bundle at the crate root (same pattern as AlternationMessageFact).
pub use iteration_budget::{
    BudgetFacts as IterationBudgetFacts, BudgetVerdict, ExhaustionReason,
    ITERATION_BUDGET_WARNING_TEMPLATE, KANBAN_FALLBACK_RATIO, KANBAN_WARNING_SUFFIX,
    PY_SYS_MAXSIZE, arm_grace_call, budget_verdict, budget_warning_needed, consume,
    effective_warning_ratio, exhaustion_reason, loop_continues, normalize_budget_warning_ratio,
    refund, remaining, warning_notice,
};
pub use memory_model::{
    ENTRY_DELIMITER, FlushDecision, MEMORY_CHAR_LIMIT, MemoryEntry, MemoryOp, MergeError,
    MergeOutcome, USER_CHAR_LIMIT, classify_flush, format_injection, merge_entries, parse_sections,
    parse_sections_in,
};
// `MessageFact` / `MessageRole` are already re-exported from prompt_cache_boundary /
// compression_plan; alias this module's injected-fact types at the crate root.
pub use message_alternation::{
    MessageFact as AlternationMessageFact, MessageRole as AlternationRole, PERSISTENCE_ONLY_FIELDS,
    SanitizedMetadata, ToolPairing, Violation, ViolationCode, coerce_tool_name,
    is_legal_steer_injection, normalize_finish_reason, pair_tool_results, sanitize_metadata,
    validate_alternation,
};
pub use plan_limits::{
    ADD_CREDITS, ADD_CREDITS_AND_KEEP_GOING, CreditsOption, GaugeFact, LimitHitFact,
    ModelSuggestionFact, NOTE_FREE, NOTE_INCLUDED, PROVIDER, PlanLimitFacts, PlanLimitVerdict,
    SCOPE_ALL, SCOPE_TOP_TIER, USE_CREDITS, blocking_gauge, credits_action, credits_option,
    is_blocked, is_free, limit_next_steps_from_payload, limit_verdict, model_label,
    next_steps_text, portal_wording, suggestion_phrase,
};
pub use primary_runtime_snapshot::{
    CompressorFacts, SNAPSHOT_OWNER_KEY, SnapshotFacts, SnapshotVerdict,
    build_primary_runtime_snapshot, snapshot_primary_runtime,
};
pub use prompt_assembly::{
    CONTEXT_FILE_MAX_CHARS, ContextFile, HINT_LABEL, MAX_HINT_CHARS, MergedToolResult,
    PROJECT_CONTEXT_HEADER, apply_context_cap, compose_system_sections,
    dynamic_context_file_max_chars, effective_context_cap, is_context_path_allowed,
    merge_hint_into_tool_result,
};
pub use prompt_cache_boundary::{
    BoundsFacts, BudgetFacts, CacheBoundary, CacheFacts, DECLARED_SCOPE_PREFIX,
    FORK_SCOPE_SEPARATOR, GROK_AGGREGATOR_MODEL_PREFIXES, InvalidationCause, MAX_PREFIX_CHARS,
    MAX_PREFIX_ENTRIES, MessageFact, SIBLING_SCOPE_PREFIX, ScopeFacts, apply_fork_tag,
    base_url_hostname, bound_from_budget, bound_prefixes, cache_boundary, cache_scope_key,
    classify_cache_invalidation, declared_conversation_scope, evict_key_for, expired_keys,
    find_stable_prefix, is_fork_cache_scope, is_sibling_cache_scope, is_slot_keyed_cache_route,
    lru_evicted, sibling_cache_scope,
};
pub use query_safety::{
    LikeQuery, compile_like_boolean_query, contains_cjk, count_cjk, escape_like,
    has_short_cjk_token, is_cjk, like_params, non_operator_tokens, or_relaxed_query,
    quote_fts_tokens, sanitize_fts5_query, search_message_fields, strip_cjk_wildcards,
    trigram_eligible_tokens,
};
pub use response_check::{
    ApiMode, ChoicesState, CodexFinishReason, CodexSoftError, EXIT_REASON_FAILURES, ExitFailure,
    INVALID_RESPONSE_CODES, InvalidResponseFacts, MACHINERY_DISPLAY_KINDS, RefusalFacts,
    ResponseFacts, ResponseVerdict, ShapeVerdict, codex_finish_reason, codex_soft_failure_error,
    derive_finish_reason, exit_reason_failure, failure_hint_for,
    handle_content_policy_refusal_action, invalid_response_failure_reason, is_machinery_turn,
    latest_user_display_kind, response_action, retry_invalid_response_action,
    validate_response_shape,
};
pub use response_intake::{
    CodexContinuation, IntakeFacts, IntakeVerdict, coerce_content_text, has_incomplete_scratchpad,
    reasoning_preview, reasoning_tags_stripped, response_intake_verdict, thinking_first_line,
};
pub use retry_state::{
    RetryRestartOutcome, RetryStateFacts, RetryStateVerdict, apply_retry_restarts,
    boosted_output_cap, interrupted_during_api_call_reason, one_shot_visit_spent,
    rearmed_route_visit, restart_budget_exceeded, route_visit,
};
pub use scripted_prelude::{
    FINISH_REASON_TOOL_CALLS, PreludeFacts, PreludeMessage, PreludeOutcome, PreludeVerdict,
    ToolCall, build_prelude_message, build_tool_call, deterministic_call_id, play_prelude,
    prelude_call_id, prompt_shape, py_json_dumps, should_break_loop, tool_result_from_tail,
};
pub use search_policy::{
    SEARCH_PRUNE_DIR_NAMES, SearchPolicyFacts, SearchPolicyKind, SearchPolicyVerdict,
    compact_unreadable_paths, evaluate_search_policy, extract_unreadable_paths, find_exit_verdict,
    find_literal_path_expressions, hidden_prune_expr, is_line_oriented_newline_error,
    is_permission_only_error, is_pruned_dir_name, macos_protected_search_exclusions,
    omitted_diagnostic_count, pattern_has_regex_newline, posix_roots, prune_glob_args,
    skipped_unreadable_warning, split_find_output, split_tool_diagnostics,
};
pub use skill_catalog::{
    SkillIndexEntry, build_index, filter_by_category, find_skill, is_valid_namespace,
    list_categories,
};
pub use skill_curator::{
    CuratorAction, CuratorActionKind, CuratorConfig, DeduplicationPlan, MIN_SIMILARITY_MILLI,
    MergeSuggestion, SimilarityFact, SkillUsage, Staleness, UsageSource, classify_staleness,
    curator_config, plan_curation, plan_merge, plan_merge_with_threshold,
};
pub use stop_gates::{
    MAX_LSP_TURN_END_NOTES, StopGateFacts, StopGateVerdict, StopVerdict, apply_stop_gates,
    lsp_gate_open, pre_verify_gate_open, stop_verdict,
};
pub use tokens::{
    CHARS_PER_TOKEN, estimate_tokens_from_json, listing_token_budget, should_activate,
};
pub use tool_result_classification::{
    FAILED_STATUSES, FILE_MUTATING_TOOL_NAMES, GUARDRAIL_REFUSAL_KEY, NO_EFFECT_TOOL_NAMES,
    RETRY_AFTER_KEYS, ToolResultClass, ToolResultFacts, classify_tool_result,
    file_mutation_result_landed, has_failure_marker, is_guardrail_refusal, is_rate_limited,
    shape_failure_error, tool_may_have_side_effect,
};
pub use tool_search::{
    CatalogEntry, CorpusStats, bm25_score, corpus_stats, gate_token, required_term_coverage,
    search, search_with_scores, tokenize,
};
// `ValidationVerdict` is already re-exported from inline_tool_policy; this module's verdict is
// named `SearchValidationVerdict` so no crate-root alias is needed.
pub use tool_search_validation::{
    BRIDGE_TOOL_NAMES, NormalizedCalls, SearchValidationVerdict, VALIDATION_HINT, ValidationFacts,
    local_batch_error, normalize_tool_call_entries, py_json_load_error,
    schema_for_local_validation, schema_has_external_ref, unavailable_in_session_reason,
    validate_deferred_args_facts, validation_error, validation_path,
};
pub use turn_liveness::{
    ActivitySnapshot, CONFIG_POLL_KEY, CONFIG_TIMEOUT_KEY, DEFAULT_TURN_LIVENESS_POLL_S,
    DEFAULT_TURN_LIVENESS_TIMEOUT_S, LivenessFacts, LivenessSettings, LivenessVerdict,
    MIN_TURN_LIVENESS_POLL_S, awake_idle_seconds, effective_poll_s, liveness_verdict,
    resolve_finite_seconds, resolve_turn_liveness_settings, sample_activity, should_surface_stall,
};
pub use turn_preflight::{
    PostToolVerdict, PreflightAction, PreflightFacts, PreflightVerdict,
    blocked_compress_reason_for_post_tool, blocked_compress_reason_for_preflight,
    compress_after_tool_results_decision, compression_gate_open, insufficient_progress_block,
    post_tool_real_tokens, proactive_prune_commits, provider_overflow_preflight,
    run_preflight_gate_decision,
};
pub use turn_summary::{
    EDIT_VERB, MAX_SEGMENTS, MIN_TOOLLESS_SECONDS, SUMMARY_PREFIX, SummaryFacts, SummaryVerdict,
    TurnTally, VERB_PRIORITY, build_segments, extract_line_deltas, format_elapsed,
    format_token_flow, format_turn_summary, pluralize, record_tool, tool_group,
};
