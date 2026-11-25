//! `hermes_providers` — provider stream codec layer (F3 core).
//!
//! Ports the pure, parity-testable half of `agent/chat_completion_helpers.py`:
//! SSE event parsing, provider error normalization, and streamed-error
//! detection. These are the functions the fallback chain classifies every
//! streamed byte with; parity here is what makes failover decisions identical.
//!
//! The transport (HTTP client, retries, failover loop) composes on top and is
//! exercised through `hermes_backend::llm` until the F3 transport wave.

#![forbid(unsafe_code)]
#![deny(warnings)]

pub mod anthropic;
pub mod anthropic_adapter;
pub mod anthropic_credentials;
pub mod anthropic_message_convert;
pub mod anthropic_thinking_policy;
pub mod anthropic_thinking_replay;
pub mod auth;
pub mod auth_flow;
pub mod aux_call_outcome;
pub mod aux_codex_response;
pub mod aux_custom_credentials;
pub mod aux_error_policy;
pub mod aux_fallback_recovery;
pub mod aux_hooks;
pub mod aux_key_rotation;
pub mod aux_plugin_oauth;
pub mod aux_profile_gates;
pub mod auxiliary;
pub mod auxiliary_health;
pub mod auxiliary_wire;
pub mod azure_identity;
pub mod azure_identity_adapter;
pub mod bedrock;
pub mod bedrock_adapter;
pub mod billing_usage;
pub mod billing_view;
pub mod bounded_response;
pub mod classifier;
pub mod codex;
pub mod codex_adapter;
pub mod credential_auth_recovery;
pub mod credentials;
pub mod device_flow;
pub mod empty_response_guard;
pub mod endpoint_resolve;
pub mod fallback_cooldown;
pub mod gemini;
pub mod media;
pub mod model_meta;
pub mod nous_rate_guard;
pub mod policy;
pub mod profile_helpers;
pub mod prompt_cache_ttl;
pub mod provider_projection;
pub mod reasoning_effort;
pub mod reasoning_floor;
pub mod relay;
pub mod request_headers;
pub mod rotation;
pub mod runtime_paths;
pub mod transport;
pub mod usage_gauges;
pub mod usage_ledger;

pub use anthropic::{
    BuildOptions, ThinkingRoute, build_kwargs as build_anthropic_kwargs,
    cache_stats as anthropic_cache_stats, convert_messages as convert_messages_to_anthropic,
    convert_tools as convert_tools_to_anthropic, map_finish_reason, normalize_model_name,
    normalize_response as normalize_anthropic_response, py_json_dumps, sanitize_tool_id,
    validate_response as validate_anthropic_response,
};
pub use bedrock::{
    BedrockNormalized as BedrockNormalizedResponse, build_request as build_bedrock_request,
    convert_messages as convert_messages_to_bedrock, convert_tools as convert_tools_to_bedrock,
    guardrail_intervened as bedrock_guardrail_intervened,
    map_finish_reason as map_bedrock_finish_reason,
    normalize_model_id as normalize_bedrock_model_id,
    normalize_response as normalize_bedrock_response,
    region_prefix_for as bedrock_region_prefix_for,
};
pub use bounded_response::{
    BoundedFacts, BoundedResult, BoundedVerdict, DEFAULT_ERROR_BODY_MAX_BYTES,
    DEFAULT_ERROR_BODY_TIMEOUT_S, classify_verdict, decode_replaced, drain_bounded,
    remaining_budget,
};
pub use codex::{
    NormalizedResponse as CodexNormalizedResponse, build_request as build_codex_request,
    convert_messages as convert_messages_to_codex, convert_tools as convert_tools_to_codex,
    map_finish_reason as map_codex_finish_reason, normalize_response as normalize_codex_response,
};
pub use codex_adapter::{
    AdapterFacts, AdapterVerdict, RouteFlags, canonical_issuer_kind, classify_responses_issuer,
    classify_responses_route, coerce_arguments, coerce_tool_name, drops_replay_item_ids,
    format_responses_error, is_openai_api_issuer, issuer_for_route, model_can_read_blob,
    neutralize_harmony_structure, neutralize_harmony_tokens, normalize_route_base_url,
    openai_reasoning_family, preflight_function_call, preflight_function_call_output,
    preflight_tool, strip_unverified_reasoning_items, summarize_user_message_for_log,
    wire_model_identity,
};
pub use gemini::{
    GeminiNormalized, GeminiStreamState, StreamDelta as GeminiStreamDelta,
    build_request as build_gemini_request, convert_messages as convert_messages_to_gemini,
    convert_tools as convert_tools_to_gemini, map_finish_reason as map_gemini_finish_reason,
    normalize_response as normalize_gemini_response,
    prompt_feedback_blocked as gemini_prompt_feedback_blocked,
    translate_stream_event as translate_gemini_stream_event,
};
pub use stream_lifetime::{
    ConfigValue, LifetimeVerdict, StreamLifetimeFacts, StreamLifetimeState, exceeded,
    resolve_stream_max_lifetime,
};

pub use transport::{ApiMode, RetryAction, Transport, TransportError, decide_retry};

pub use billing_usage::{
    BillingUsageFacts, BillingUsageVerdict, UsageBar, billing_usage_verdict, finite, fmt_usd,
    format_renews, usage_model_from_wire, usage_model_wire,
};
pub use billing_view::{
    AmountValidation, AutoReload, AutoReloadCard, BillingFacts, BillingState, BillingVerdict,
    CardInfo, Money, MonthlyCap, PaymentMethodInfo, billing_state_from_payload, billing_verdict,
    format_money, parse_auto_reload, parse_auto_reload_card, parse_card,
    parse_keep_going_on_credits, parse_money, parse_monthly_cap, parse_org_fields,
    parse_payment_method, validate_charge_amount,
};

pub use auxiliary::{
    AuxCompletion, AuxResponse, AuxRoute, AuxTask, AuxTransport, NoAuxTransport, RouteSource,
    SinkAuxTransport, build_aux_request, parse_aux_completion, resolve_aux_route,
};

pub use auxiliary_wire::{
    ClientKind, RelayOutcome, WireFacts, WireOutcome, WireVerdict, coerce_base_url, has_messages,
    is_chat_completions_client, prepare_chat_messages, relay_chat_metadata,
};

pub use auxiliary_health::{
    HealthFacts, HealthKey, HealthVerdict, TRANSIENT_CANDIDATE_QUARANTINE_SECONDS,
    custom_health_base_url, fallback_candidate_quarantine_ttl, normalize_chain_label,
    unhealthy_cache_key,
};

pub use aux_call_outcome::{
    OutcomeFacts, OutcomeResult, OutcomeVerdict, PROVIDER_ERROR_ATTR, embedded_provider_error,
    error_class, is_cancellation, outcome_for,
};

pub use aux_custom_credentials::{
    CustomCredFacts, CustomCredVerdict, DeclaredKeyFacts, FastProviderFacts, IdentityFacts,
    declared_custom_credential_identity, declared_custom_key_for_base_url,
    evaluate as custom_cred_evaluate, fast_catalog_provider,
};

pub use aux_plugin_oauth::{
    ApiKeySource, OAuthFacts, OAuthVerdict, client_resolved, configured_endpoint,
    effective_api_key_source, evaluate as oauth_evaluate,
    normalize_api_key as oauth_normalize_api_key, resolve_base_url, selected_model,
};

pub use aux_codex_response::{
    AuxCodexFacts, AuxCodexOutcome, AuxCodexVerdict, AuxNormalized, AuxUsage,
    finish_reason_for_aux, lower_or_none, parse_codex_final_response, prepare_output, text_parts,
    usage_for_aux,
};

// `resend_cannot_help`, `benches_provider`, `fallback_label` and `ladder_accepts`
// already exist on the crate root from `aux_fallback_recovery` (same Python
// helpers, ported there for the parameter ladder). The dedicated error-policy
// module re-exports them with a `policy_` prefix so both surfaces stay addressable.
pub use aux_error_policy::{
    AuxErrorDecision, AuxErrorFacts, AuxErrorVerdict, auth_refresh as policy_auth_refresh,
    benches_provider as policy_benches_provider, fallback_label as policy_fallback_label,
    ladder_accepts as policy_ladder_accepts, policy_verdict,
    resend_cannot_help as policy_resend_cannot_help, same_key_retry as policy_same_key_retry,
    same_provider_retry as policy_same_provider_retry,
    stream_negotiation_reraises as policy_stream_negotiation_reraises,
};

pub use aux_fallback_recovery::{
    AuxRecoveryFacts, AuxRecoveryOutcome, AuxRecoveryVerdict, FailureFacts, PARAMETER_RUNGS,
    REASONING_FLOOR_EFFORT, Repair, SendFacts, benches_provider, fallback_label, ladder_accepts,
    param_rung_accepts, reapply_repairs, resend_cannot_help, select_rung,
    send_with_parameter_rungs, with_reasoning_floor, without_max_tokens, without_reasoning_fields,
    without_structured_output_format, without_temperature,
};

pub use aux_hooks::{
    AuxBase, AuxBaseFacts, AuxHookFacts, AuxHookVerdict, FireOutcome, POST_AUXILIARY_CALL,
    PRE_AUXILIARY_CALL, PostFacts, PostOutcome, PostShape, PreMetrics, build_base, close_loop_aux,
    dispatch, field, first_choice_message, loop_aux_decision, main_loop_api_request_allowed,
    message_count, post_decision, post_payload, post_shape, pre_decision, pre_metrics,
    start_decision, system_prompt,
};

// Pure Anthropic thinking-signature replay decisions (agent/anthropic_thinking_replay.py).
pub use anthropic_thinking_replay::{
    Binding, CarryDecision, MODEL_CONFIG_KEY, PersistDecision, RejectedState, RememberResult,
    ReplayFacts, ReplayVerdict, StripResult, apply_rejected_thinking_suppression, bind,
    carry_rejected_thinking_to_session, evaluate as thinking_replay_evaluate, fingerprint,
    mirrored_readable_thinking, persist as thinking_replay_persist, rejected,
    rejected_thinking_fingerprints, remember_rejected_thinking, session_rejected_thinking,
    strip_rejected_thinking, tracks_rejected_thinking,
};
// Pure Bedrock adapter decisions (agent/bedrock_adapter.py), distinct from the
// Converse wire codec in `bedrock`.
pub use bedrock_adapter::{
    BedrockAdapterFacts, BedrockAdapterVerdict, aws_auth_source, bearer_token, cache_point_allowed,
    cache_point_placement, cache_point_retry, evaluate as bedrock_adapter_evaluate,
    guardrail_config, guardrail_headers, is_anthropic_bedrock_model, is_bedrock_openai_base_url,
    mantle_url_parts, merge_openai_model_ids, model_entry, model_supports_prompt_cache,
    model_supports_tool_use, nova_reasoning, openai_base_url, openai_region_from_base_url,
    parse_bedrock_openai_model_id, provider_from_arn, redacted_retry, resolved_region,
    runtime_url_region, stale_connection_error, streaming_access_denied, strip_cache_points,
    strip_redacted_reasoning,
};
// Pure Anthropic message-conversion decisions over injected facts
// (agent/anthropic_message_convert.py); the wire codec is `crate::anthropic`.
pub use anthropic_message_convert::{
    MsgConvertFacts, MsgConvertVerdict, evaluate as anthropic_message_convert_evaluate,
    evict_old_screenshots, image_block_from_openai_url, image_source_data,
    safe_text as anthropic_safe_text, screenshot_carrier_indices, text_block_with_citations,
};
// Pure Anthropic adapter decisions (agent/anthropic_adapter.py). Names that
// already exist on this crate root are aliased; the module path stays unaliased.
pub use anthropic_adapter::{
    AnthropicAdapterFacts, AnthropicAdapterVerdict, ClaudeVersionFact, SdkHeaderDecision,
    TimeoutDecision, accepts_thinking_disable, apply_oauth_prose_aliases, apply_slug_alias,
    attribution_headers as anthropic_adapter_attribution_headers, auth_style, base_client_kwargs,
    beta_header as anthropic_adapter_beta_header, buffered_kwargs, claimed_wire_names,
    claude_code_identity, client_timeout, common_betas, evaluate as anthropic_adapter_evaluate,
    forbids_sampling_params, is_claude_model, is_pre_thinking_haiku, max_output, model_matches,
    normalize_to_mcp_wire, oauth_wire_name, positive_max_tokens, resolve_messages_max_tokens,
    sanitize_kwargs, sdk_header_decision, stream_unavailable, supports_adaptive_thinking,
    supports_fast_mode, supports_xhigh_effort, thinking_kwargs,
};
// Pure Anthropic credential/auth decision cores (agent/anthropic_credentials.py).
pub use anthropic_credentials::{
    AnthropicCredFacts, AnthropicCredVerdict, CLAUDE_CODE_KEYCHAIN_SERVICE, OAUTH_CLIENT_ID,
    OAUTH_GRANT_DEAD_CODES, OAuthErrorState, OAuthTokenState, SPENT_ROTATION_MAX_TRACKED,
    available_token, decode_keychain_attr, evaluate as anthropic_credentials_evaluate,
    keychain_mirror_command, merge_credentials_payload, merge_keychain_credential_payload,
    mirror_parts, native_fallback_token, oauth_http_error, oauth_token_state,
    prefer_refreshable_token, resolve_claude_code_token_decision, select_claude_code_credentials,
    spent_fingerprints_from, spent_rotation_payload,
};
// Pure Anthropic thinking-retention policy (agent/anthropic_thinking_policy.py).
pub use anthropic_thinking_policy::{
    ClaudeVersion, SIGNED_REPLAY_ROUTES, ThinkingPolicyFacts, ThinkingPolicyVerdict,
    anthropic_thinking_route, claude_family_version, evaluate as thinking_policy_evaluate,
    is_off_anthropic, model_preserves_prior_thinking, native_anthropic_preserves_prior_thinking,
    route_replays_prior_thinking,
};
pub use aux_profile_gates::{
    AuxProfileFacts, AuxProfileVerdict, PROFILE_REASONING_KEYS, contains_profile_reasoning_fields,
    evaluate, is_profile_reasoning_key, profile_forwards_max_tokens,
};

pub use classifier::{ClassifiedError, ErrorInput, FailoverReason, classify_api_error};
pub mod registry;
pub mod sse;
pub mod stream_lifetime;

pub use auth_flow::{
    AuthMode, CredentialEntry, CredentialSource, DEVICE_CODE_GRANT_TYPE, DeviceCodeFlow,
    DeviceCodeState, NoTokenEndpoint, PkceFlow, PkceState, SinkTokenEndpoint, TokenEndpoint,
    TokenOutcome, TokenRequest, TokenResponse, build_authorize_url, credential_precedence,
    is_device_code_expired, parse_token_response, pkce_challenge, refresh_needed,
};

pub use fallback_cooldown::{
    CODEX_ACCOUNT_MODEL_ENTITLEMENT_MARKER, CooldownDecision, CooldownFacts, CooldownSource,
    EligibilityFacts, FallbackNotice, NoticeCooldown, NoticeFacts, RejectionFacts, RejectionMarker,
    ResetAtFacts, ResetAtValue, RetryDecision, RetryErrorFacts, RetryLabel, RetryPolicyFacts,
    StashedTrigger, SurfaceDecision, adaptive_delay, arm_cooldown, cooldown_allows,
    cooldown_remaining_seconds, failover_reason_from_str, fallback_notice, fallback_reason_text,
    fallback_trigger_text, is_entitlement_rejected, is_machinery_display_kind,
    is_rate_limit_reason, is_zai_coding_overload_error, mark_entitlement_rejected,
    parse_absolute_timestamp, provider_reset_delay, retry_allowed, retry_decision,
    surface_hidden_fallback, zai_coding_overload_retry_ceiling,
};

pub use credentials::{
    endpoint_serves, exhausted_ttl, is_manual_source, next_priority, norm_url,
    normalize_custom_pool_name, normalize_pool_auth_type, pool_strategy, retain_sources,
};

// Pure auth-failure recovery decisions. No name collides with the crate-root
// surface above, so the module's own names are re-exported unchanged.
pub use credential_auth_recovery::{
    ACTIVITY_TOUCH_S, AuthRecoveryFacts, AuthRecoveryVerdict, BackoffDecision, EPISODE_IDLE_S,
    EntitlementFacts, EpisodeState, MAX_AUTH_REFRESH_ATTEMPTS, PoolEntryFacts, RecoveryPath,
    RefreshCounts, RefreshOutcome, TRANSIENT_AUTH_BACKOFF_S, advance_episode, backoff_decision,
    entry_for, episode_is_stale, is_entitlement_403, nous_pool_refreshed_this_turn,
    recover_auth_failure,
};

// `DeviceCodeState` would collide with the auth_flow re-export above; the crate-root
// alias keeps both state models addressable (module path stays unaliased).
pub use device_flow::{
    DeviceCodeFacts, DeviceCodeState as DeviceFlowState, DeviceTokenEndpoint, DeviceTokenRequest,
    DeviceTokenResponse, INFERENCE_INVOKE_SCOPE, NoDeviceTokenEndpoint, POLL_INTERVAL_CAP_MS,
    PollDecision, SLOW_DOWN_INTERVAL_CAP_MS, SLOW_DOWN_STEP_MS, SinkDeviceTokenEndpoint,
    build_exchange_request, classify_poll, device_code_state_from_facts, refresh_decision,
    slow_down_interval,
};

pub use empty_response_guard::{
    CanonicalUsage, DEFAULT_COST_THRESHOLD_TEXT, DEFAULT_EMPTY_RETRY_BUDGET, DEFAULT_GUARD_ENABLED,
    EmptyAttempt, GuardFacts, GuardSettings, GuardVerdict, REDUCED_EMPTY_RETRY_BUDGET,
    UsageEvidence, Usd, cost_threshold, deterministic_empty, empty_retry_budget, guard_enabled,
    record_attempt, resolve_guard_settings, retry_verdict, streak_cost_usd, zero_output,
};

pub use rotation::{
    CREDENTIAL_PERSIST_FAILED_REASON, CredentialSink, Failure, NoCredentialSink, PoolEntry,
    ReplayCredentialSink, STATUS_DEAD, STATUS_EXHAUSTED, STATUS_OK, SeedPlan, Status, Strategy,
    commit, mark_exhausted, plan_seeding, reclaim, rotate_state, select_credential,
};

pub use media::{
    MAX_SAVE_URL_REDIRECTS, MediaFetchRequest, MediaFetchResponse, MediaSave, MediaTransport,
    NoMediaTransport, REDIRECT_STATUS_CODES, RedirectDecision, RedirectPolicy, SinkMediaTransport,
    SizeLimitError, cache_path, classify_redirect, content_type_extension,
    extension_from_url_suffix, is_redirect_status, normalize_content_type, resolve_extension,
    size_limit_check,
};

pub use model_meta::{
    ModelFamily, context_length_for, estimate_tokens_rough, is_fast_mode_model, model_family,
    reasoning_capable, vision_capable,
};

// `evaluate` already names the auxiliary profile-gate decision on this crate
// root, so the composed Nous verdict is aliased; the module path stays unaliased.
pub use nous_rate_guard::{
    BUCKET_TAGS, BucketFacts, MIN_RESET_FOR_BREAKER_SECONDS, NousGuardFacts, NousGuardVerdict,
    ObjectBucketFacts, RateLimitStateFacts, WELCOME_LONG_WAIT_SECONDS, WelcomeReason,
    WelcomeRefusalFacts, WelcomeRefusalVerdict, evaluate as nous_guard_evaluate, format_remaining,
    has_exhausted_bucket, has_exhausted_bucket_in_object, has_rate_limit_headers, is_exhausted,
    is_genuine_nous_rate_limit, is_long_welcome_rate_limit, lower_headers,
    parse_buckets_from_headers, parse_reset_seconds, parse_retry_after_seconds, safe_float,
    safe_float_or_none, safe_int, welcome_refusal_from_headers,
};

// Pure reasoning-effort helpers for provider request assembly. The name `normalize_effort`
// here is distinct from `hermes_core::cron_store::normalize_reasoning_effort` (CRON job specs).
pub use reasoning_effort::{
    ACTUAL_RELAY_EFFORTS, ASTRA_MODEL_IDS, CODEX_ASTRA_EFFORTS, CODEX_GPT56_EFFORTS,
    CODEX_LEGACY_EFFORTS, DASHSCOPE_PRESERVE_MODELS, DAYBREAK_MODEL_IDS, DEEPSEEK_V4_EFFORTS,
    DEEPSEEK_V4_OVERRIDES, EFFORT_LADDER, GEMINI4_THINKING_LEVELS, GLM52_EFFORTS, GLM52_OVERRIDES,
    GLM53_EFFORTS, GLM53_OVERRIDES, GPT6_TIER_PREFIXES, GPT62_MODEL_IDS, KIMI_K2_EFFORTS,
    KIMI_K3_EFFORTS, KIMI_K3_OVERRIDES, META_AI_EFFORTS, NEBIUS_EFFORTS, NO_DISABLE_TIER_PREFIXES,
    OLLAMA_CLOUD_EFFORTS, OLLAMA_CLOUD_OVERRIDES, OPENAI_COMPAT_WIRE_EFFORTS, OX_ALPHA_EFFORTS,
    OX_ALPHA_OVERRIDES, ReasoningFacts, SOLAR_EFFORTS, TOKENHUB_EFFORTS, XAI_GROK46_EFFORTS,
    XAI_LEGACY_EFFORTS, chat_endpoint_efforts, clamp_effort, clamp_reasoning_config,
    codex_supported_efforts, dashscope_preserve_thinking_extras, effort_for_model,
    generic_nested_reasoning, is_astra_model, kimi_supported_efforts, normalize_effort,
    ox_alpha_reasoning_extras, requested_effort, supports_effort, thinking_toggle_extras,
    tokenhub_effort,
};

pub use reasoning_floor::{
    FloorVerdict, ReasoningFloorFacts, catalog_marks_mandatory, floor_pair_key,
    floor_reasoning_config, is_disabled, is_disabled_effort, known_reasoning_floor, route_key,
};

pub use registry::{ProviderProfile, Registry};

pub use policy::{
    bedrock_floor, bound_codex_stale_timeout, cap_to_run_budget, codex_stale_timeout_floor,
    reasoning_floor, record_interrupted_provider_wait, scale_stale_timeout_for_context,
    stale_giveup_message,
};

pub use prompt_cache_ttl::{
    CacheClockVerdict, CacheEvent, CacheWindow, ClockFacts, Confidence, CoverageFold, Ctx,
    IN_MEMORY_MAX_SECONDS, InvalidReason, OPENAI_MAX_RETENTION_SECONDS, OPENAI_READ_FLOOR,
    RouteClass, RouteKey, STORAGE_UNAVAILABLE, Verdict, cache_certainly_cold, cache_certainly_warm,
    classify_route, confidence, duration, ends, fold_coverage, invalid_reason, is_gpt_56_plus,
    refresh_openai, refresh_restart, rule_anthropic_gateway, rule_anthropic_native, rule_implicit,
    rule_openai_retention, rule_openai_ttl, rule_openrouter_claude, rule_route_ceiling,
    saved_route_changed, ttl_seconds, verdict_for, written_tiers,
};

pub use provider_projection::{
    ProjectionFacts, ProjectionVerdict, normalize_iterations, project, projected_row_count,
    projected_rows,
};

pub use profile_helpers::{
    GenericRules, ProfileFacts, api_mode_for_model, build_extra_body, effective_api_mode,
    generic_model_id, normalize_model_id, normalized_model_id, reasoning_payload, request_headers,
    supports_health_check, supports_model_listing, supports_prompt_cache_key, supports_streaming,
    supports_vision,
};

pub use request_headers::{
    HeaderFacts, SECRET_HEADER_NAME_LIST, attribution_headers, bearer_auth_headers, beta_header,
    is_secret_header_name, merge_extra_headers, normalize_extra_headers, redact_header_credentials,
    set_extra_header,
};

pub use sse::{
    EMPTY_FRAME_ERROR_CODE, ERROR_FINISH_REASONS, NON_JSON_ERROR_CODE, ProviderStreamError,
    SSE_FIELDS, STREAM_ERROR_TEXT_LIMIT, SseEvent, json_object_from_text,
    parse_provider_sse_events, payload_has_error_shape, provider_error_body,
    provider_stream_error_from_text, provider_stream_text_may_be_sse, status_code_from_payload,
    status_code_from_value,
};

pub mod stream_monitor;

pub use stream_monitor::{
    HEARTBEAT_NOTICE_SECS, KillState, LOCAL_LOAD_MISS_LIMIT, LOCAL_LOAD_QUIET_GATE_SECS,
    LoadNoticeState, MonitorFacts, MonitorVerdict, NEAR_DEADLINE_SECS,
    PROMPT_PROGRESS_MAX_AGE_SECS, PROMPT_PROGRESS_POLL_GATE_SECS, PromptProgressFacts,
    STALE_ABANDON_KILLS, WaitNoticeFacts, WaitPhase, claims_liveness, heartbeat, is_stream_stale,
    near_deadline, note_attempt_kill, poll_local_load_notice, prompt_progress_percent,
    show_prompt_progress, skip_sleep, stale_elapsed_secs, stale_verdict, wait_notice_should_emit,
};

pub use usage_ledger::{
    Amount, AnchorDecision, PriceTable, PricedCall, Rate, TurnTotals, UsageAnchor, UsageFacts,
    aggregate_turn, anchor_decision, anchor_matches, capture_usage_anchor, format_cost_label,
    message_fingerprint, normalize_usage, normalize_usage_for, price_call,
};

pub use usage_gauges::{
    BP_FULL, GaugeFacts, PAYMENT_PAUSE_REASONS, RESET_MAX_AHEAD_MS, SCOPE_ALL, SCOPE_TOP_TIER,
    WindowGauge, all_scope, binding_gauge, gauge_limit_name, gauge_short, gauge_title,
    parse_gauges, paused_for_payment, plausible_reset_ms, top_tier_gauge,
};

pub use endpoint_resolve::{
    EndpointFacts, base_url_host_matches, base_url_hostname, base_url_needs_context_1m_beta,
    is_azure_anthropic_endpoint, is_bedrock_runtime_endpoint, is_claude_platform_endpoint,
    is_deepseek_anthropic_endpoint, is_kimi_coding_endpoint, is_kimi_family_endpoint,
    is_minimax_anthropic_endpoint, is_nous_portal_endpoint, is_opencode_endpoint,
    is_third_party_anthropic_endpoint, is_vertex_ai_endpoint, model_name_is_deepseek_thinking,
    model_name_is_kimi_family, normalize_base_url_text, normalized_lower, requires_bearer_auth,
};

pub use runtime_paths::{
    PathFacts, PathVerdict, Platform, activation_inputs_dir, dependency_home_root, hermes_root_of,
    install_state_dir, installs_root, platform_default_hermes_home, resolve_paths,
    runtime_facts_path, site_packages, venv_bin_dir, venv_python,
};
