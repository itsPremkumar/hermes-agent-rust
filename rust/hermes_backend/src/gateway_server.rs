//! Minimal live gateway listener (Phase 1).
//!
//! Wraps the pure `gateway_transport` decisions in a real tokio TCP server:
//! HTTP upgrade on `/api/ws`, then RFC 6455 text frames carrying JSON-RPC.
//! Only the read-only boot methods are served; unknown methods fail closed
//! with `MethodNotFound`. No TLS, origin check, ticket redemption, events,
//! fragmentation or streaming Ã¢â‚¬â€ see `website/docs/developer-guide/rust-gateway-wiring.md`.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};

use hermes_providers::ApiMode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// A writer handle that queues whole frames for a dedicated socket-writing task. The turn loop may
/// block on a synchronous tool sink while this channel keeps both normal replies and
/// server-initiated approval requests flowing to the client.
struct ChannelWriter(tokio::sync::mpsc::UnboundedSender<Vec<u8>>);

impl ChannelWriter {
    async fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0
            .send(bytes.to_vec())
            .map_err(|_| io::Error::other("socket writer closed"))
    }

    async fn shutdown(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Writer = ChannelWriter;

use crate::config_write_service::{ConfigWriteService, EnvWriteRequest};
use crate::gateway_api_server::{
    ApiServerFacts, ApiServerVerdict, AuthFacts, ChatFacts, ModelFacts, RequestFacts,
    ResponsesFacts, ResultFacts, ToolFacts, decide as api_server_decide,
};
use crate::gateway_approval::ApprovalHub;
use crate::gateway_boot::SessionCreateVerdict;
use crate::gateway_boot::{BootFacts, boot_method_names, dispatch as boot_dispatch};
use crate::gateway_cron_api::{CronRuntime, cron_method_names, dispatch as cron_dispatch};
use crate::gateway_dashboard::{
    WriteAuthFacts, WriteFacts, WriteProfileFacts, WriteRequest, WriteTargetFacts,
    dispatch as dashboard_dispatch,
};
use crate::gateway_desktop::{DesktopFacts, desktop_method_names, dispatch as desktop_dispatch};
use crate::gateway_events::{
    EventContext, GatewayReadyFacts, MessageCompletePayload, MessageDeltaPayload,
    MessageStartPayload, ReadyTransport, gateway_ready, message_complete, message_delta,
    message_start, notification,
};
use crate::gateway_replay::{
    METHOD_EVENTS_SINCE, ReplayFacts, replay as replay_decide, retain_ring as replay_retain,
};
use crate::gateway_rest::{RestFacts, RestRequest, dispatch as rest_dispatch};
use crate::gateway_transport::{
    ClientFrame, GatewayFacts, GatewayRpcRequest, GatewayRpcResponse, ServePlan, UpgradeDecision,
    dispatch, error_envelope, method_not_found_envelope, parse_client_frame, parse_rpc_request,
    parse_upgrade_request, rejection_response, reply_to_client_frame, server_text_frame,
    success_envelope, switching_protocols_response, upgrade_decision,
};
use crate::gateway_turn::{METHOD_PROMPT_SUBMIT, canonical_result};
use crate::llm::{system_prompt, user_message};
use crate::rpc_handlers_a::{METHOD_NAMES_A, ProfileRowA, RpcFactsA, SessionRowA, dispatch_a};
use crate::rpc_handlers_b::{
    ApprovalAnswerStatus, ApprovalRefusal, ApprovalView, METHOD_NAMES_B, RpcFactsB, dispatch_b,
};
use crate::rpc_handlers_c::{METHOD_NAMES_C, RpcFactsC, dispatch_c};
use crate::rpc_handlers_d::{
    DelegatesD, DiagnosticsFactsD, METHOD_NAMES_D, RpcFactsD, SystemFactsD, dispatch_d,
};
use crate::{
    LlmClient, Message, Registry, SessionStore, final_answer, new_session_id, run_turn,
    valid_session_id,
};

/// Everything a live turn needs. No credentials means `prompt.submit` fails
/// closed with a typed error Ã¢â‚¬â€ never a fabricated assistant answer.
#[derive(Clone)]
pub struct TurnRuntime {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub api_mode: ApiMode,
    pub max_turns: usize,
    pub registry: Arc<Registry>,
}

impl TurnRuntime {
    pub fn has_credentials(&self) -> bool {
        !self.api_key.trim().is_empty()
    }
}

/// Desktop boot facts and REST facts travel together to keep the per-connection handler at seven
/// arguments (the project caps function arity).
#[derive(Clone)]
struct BootExtras {
    desktop: DesktopFacts,
    rest: RestFacts,
    replay: ReplayRing,
    approval: ApprovalHub,
    config_write: ConfigWriteService,
    // Host-bound cron runtime. `None` keeps every `cron.*` method fail-closed.
    cron: Option<Arc<CronRuntime>>,
}

/// Live resources shared by every connection. Bundled to keep `serve` within the arity cap.
pub struct ServeExtras {
    pub turn: Option<TurnRuntime>,
    pub store: Arc<SessionStore>,
    pub approval: ApprovalHub,
    pub config_write: ConfigWriteService,
    // The host binds this to one profile's runtime; `None` is the fail-closed default.
    pub cron: Option<Arc<CronRuntime>>,
}

/// Serve forever on the plan's bind address. Each connection is independent.
pub async fn serve(
    plan: ServePlan,
    facts: GatewayFacts,
    boot_facts: BootFacts,
    desktop_facts: DesktopFacts,
    rest_facts: RestFacts,
    extras: ServeExtras,
) -> io::Result<()> {
    let ServeExtras {
        turn,
        store,
        approval: hub,
        config_write,
        cron,
    } = extras;
    let listener = TcpListener::bind(&plan.bind_addr).await?;
    let replay: ReplayRing = Arc::new(Mutex::new(HashMap::new()));
    tracing::info!(bind = %plan.bind_addr, "rust gateway listening");
    loop {
        let (socket, peer) = listener.accept().await?;
        let plan = plan.clone();
        let facts = facts.clone();
        let boot_facts = boot_facts.clone();
        let extras = BootExtras {
            desktop: desktop_facts.clone(),
            rest: rest_facts.clone(),
            replay: replay.clone(),
            approval: hub.clone(),
            config_write: config_write.clone(),
            cron: cron.clone(),
        };
        let turn = turn.clone();
        let store = store.clone();
        tokio::spawn(async move {
            if let Err(error) = handle(socket, plan, facts, boot_facts, extras, turn, store).await {
                tracing::debug!(%peer, ?error, "gateway connection ended");
            }
        });
    }
}

/// Shared per-session replay rings. One process serves many connections; a reconnecting
/// client must see the frames emitted on its earlier socket for the same session id.
pub type ReplayRing = Arc<Mutex<HashMap<String, (Vec<Value>, u64)>>>;

/// Record the event `params` (not the envelope) into a session's ring, keeping the eviction
/// watermark so a gap is reported instead of silently replaying a partial turn.
fn record_replay_event(ring: &ReplayRing, session_id: &str, frame: Value) {
    if session_id.is_empty() {
        return;
    }
    let Ok(mut map) = ring.lock() else { return };
    let entry = map.entry(session_id.to_string()).or_default();
    let (events, evicted_through) = entry;
    let evicted = replay_retain(events, 0);
    if evicted > *evicted_through {
        *evicted_through = evicted;
    }
    events.push(frame);
}

async fn write_event(
    socket: &mut Writer,
    event: crate::gateway_events::GatewayEvent,
    ring: &ReplayRing,
) -> io::Result<()> {
    let wire = event.to_wire();
    if let Some(params) = wire.get("params") {
        if let Some(session_id) = params
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|sid| !sid.is_empty())
        {
            record_replay_event(ring, session_id, params.clone());
        }
    }
    let text = serde_json::to_string(&wire)
        .unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"method\":\"event\",\"params\":{}}".to_string());
    socket.write_all(&server_text_frame(&text)).await
}

async fn write_rpc(socket: &mut Writer, id: &Value, result: Value) -> io::Result<()> {
    let wire = serde_json::to_string(&success_envelope(id, result))
        .unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"serialization failed\"}}".to_string());
    socket.write_all(&server_text_frame(&wire)).await
}

/// `session.create` / `session.list` backed by the real JSON session store.
async fn handle_session_method(
    socket: &mut Writer,
    request: &GatewayRpcRequest,
    store: &SessionStore,
) -> io::Result<bool> {
    match request.method.as_str() {
        "session.create" => {
            let requested = request
                .params
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let id = if valid_session_id(&requested) {
                requested
            } else {
                new_session_id()
            };
            store
                .save(&id, &[])
                .map_err(|error| io::Error::other(format!("session save: {error}")))?;
            let verdict = SessionCreateVerdict {
                session_id: id.clone(),
                stored_session_id: id,
                message_count: 0,
                messages: Vec::new(),
                info: serde_json::json!({ "status": "active" }),
            };
            let result = serde_json::to_value(verdict).unwrap_or_else(|_| serde_json::json!({}));
            write_rpc(socket, &request.id, result).await?;
            Ok(true)
        }
        "session.resume" => {
            let session_id = request
                .params
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let messages = store.load(&session_id).unwrap_or_default();
            let result = serde_json::json!({
                "session_id": session_id,
                "stored_session_id": session_id,
                "messages": messages,
                "message_count": 0,
                "info": { "status": "active" },
            });
            write_rpc(socket, &request.id, result).await?;
            Ok(true)
        }
        "session.list" => {
            let ids = store
                .list()
                .map_err(|error| io::Error::other(format!("session list: {error}")))?;
            let rows: Vec<Value> = ids
                .into_iter()
                .map(|id| {
                    serde_json::json!({
                        "id": id,
                        "resolved_id": Value::Null,
                        "title": "",
                        "preview": "",
                        "started_at": 0.0,
                        "message_count": 0,
                        "live_message_count": Value::Null,
                        "source": "cli",
                        "_lineage_root_id": Value::Null,
                    })
                })
                .collect();
            write_rpc(socket, &request.id, serde_json::json!({ "sessions": rows })).await?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Replay the frames a reconnecting client missed. Only event **params** are replayed Ã¢â‚¬â€ the
/// client re-wraps them in its own envelope, matching `tui_gateway/event_replay.py:189`.
/// Returns `true` when the method was handled.
async fn handle_events_since(
    socket: &mut Writer,
    request: &GatewayRpcRequest,
    ring: &ReplayRing,
) -> io::Result<bool> {
    if request.method != METHOD_EVENTS_SINCE {
        return Ok(false);
    }
    let session_id = request
        .params
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let last_seen = request
        .params
        .get("last_seen")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let (events, evicted_through) = {
        let Ok(map) = ring.lock() else {
            return Ok(true);
        };
        map.get(&session_id).cloned().unwrap_or_default()
    };
    let facts = ReplayFacts {
        events,
        last_seen,
        evicted_through,
        epoch: "rust-gateway".to_string(),
        ..ReplayFacts::default()
    };
    let verdict = replay_decide(&facts).expect("replay decisions are total");
    write_rpc(socket, &request.id, serde_json::to_value(verdict).unwrap()).await?;
    Ok(true)
}

/// One `prompt.submit`: typed receipt, real turn through `run_turn`, then events.
/// Returns `true` when the method was handled (including typed refusals).
async fn handle_prompt_submit(
    socket: &mut Writer,
    request: &GatewayRpcRequest,
    turn: Option<&TurnRuntime>,
    store: &SessionStore,
    ring: &ReplayRing,
    approval: &ApprovalHub,
) -> io::Result<bool> {
    if request.method != METHOD_PROMPT_SUBMIT {
        return Ok(false);
    }
    let text = request
        .params
        .get("text")
        .and_then(Value::as_str)
        .or_else(|| request.params.get("prompt").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let session_id = request
        .params
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let refusal = match turn {
        None => Some("Rust gateway has no LLM runtime configured"),
        Some(runtime) if !runtime.has_credentials() => {
            Some("no LLM credentials: OPENAI_API_KEY is unset")
        }
        Some(_) if text.trim().is_empty() => Some("empty prompt"),
        _ => None,
    };
    if let Some(reason) = refusal {
        let error = error_envelope(&request.id, -32000, reason);
        let wire = serde_json::to_string(&error)
            .unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"serialization failed\"}}".to_string());
        socket.write_all(&server_text_frame(&wire)).await?;
        return Ok(true);
    }
    let runtime = turn.expect("refusal checked");

    // Admission receipt with canonical reply translation (never a fabricated acceptance).
    let admission_id = request
        .params
        .get("admission_id")
        .and_then(Value::as_str)
        .unwrap_or("adm-rust-gateway")
        .to_string();
    let receipt = serde_json::json!({
        "admission_id": admission_id,
        "ref": { "profile_id": "", "session_id": session_id },
        "sequence": 1,
        "status": "queued",
        "outcome": Value::Null,
        "authority_epoch": 0,
        "execution_generation": Value::Null,
        "input_id": request.params.get("input_id").cloned().unwrap_or(Value::Null),
        "target_profile_home": "",
        "target_session_id": session_id,
    });
    let translated = canonical_result(
        &request.method,
        &receipt,
        &serde_json::to_value(request).unwrap_or(Value::Null),
    );
    let reply = success_envelope(&request.id, translated);
    let wire = serde_json::to_string(&reply)
        .unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"serialization failed\"}}".to_string());
    socket.write_all(&server_text_frame(&wire)).await?;

    // Bind the session for any synchronous tool sink that asks the viewer for consent during
    // this turn. The dedicated reader task keeps servicing the answer frame while we wait.
    approval.set_current_session(&session_id);

    // Run the real native turn.
    let client = LlmClient::with_mode(&runtime.base_url, &runtime.api_key, runtime.api_mode)
        .map_err(|error| io::Error::other(format!("llm client: {error}")))?;
    let mut messages: Vec<Message> = vec![
        Message::text("system", &system_prompt()),
        user_message(&text),
    ];
    let outcome = run_turn(
        &client,
        &runtime.model,
        &runtime.registry,
        &mut messages,
        runtime.max_turns,
    )
    .await
    .map_err(|error| io::Error::other(format!("turn failed: {error}")))?;
    let answer = final_answer(&messages).unwrap_or("").to_string();
    if valid_session_id(&session_id) {
        if let Err(error) = store.save(&session_id, &messages) {
            tracing::debug!(%error, "session transcript not persisted");
        }
    }

    // Event sequence: session.info -> message.start -> message.delta -> message.complete.
    let mut ctx = EventContext {
        session_id: Some(session_id.clone()),
        seq: None,
        replay_epoch: Some("rust-gateway".to_string()),
        authority_epoch: Some(0),
        execution_generation: None,
        admission_id: Some(admission_id.clone()),
    };
    ctx.seq = ctx.next_seq();
    write_event(
        socket,
        notification(
            "session.info",
            &ctx,
            serde_json::json!({ "status": "started", "model": runtime.model }),
        ),
        ring,
    )
    .await?;
    ctx.seq = ctx.next_seq();
    write_event(
        socket,
        message_start(&ctx, &MessageStartPayload::default(), None),
        ring,
    )
    .await?;
    // Stream the answer as canonical delta frames (UTF-16-aware chunking).
    let fragments: Vec<Option<String>> = answer
        .as_bytes()
        .chunks(24)
        .map(|chunk| Some(String::from_utf8_lossy(chunk).into_owned()))
        .collect();
    let stream_facts = crate::gateway_stream::StreamFacts {
        fragments,
        session_id: session_id.clone(),
        admission_id: admission_id.clone(),
        next_seq: ctx.seq.unwrap_or(0) + 1,
        ..crate::gateway_stream::StreamFacts::default()
    };
    // `chunk_stream` owns text segmentation, not the wire seq: the event context is the single
    // authority for seq, and two frames sharing one seq are dropped by the canonical client.
    let (deltas, _accumulated, _last_seq) = crate::gateway_stream::chunk_stream(&stream_facts);
    for delta in deltas {
        ctx.seq = ctx.next_seq();
        write_event(
            socket,
            message_delta(
                &ctx,
                &MessageDeltaPayload {
                    text: delta.text,
                    ..MessageDeltaPayload::default()
                },
                None,
            ),
            ring,
        )
        .await?;
    }
    ctx.seq = ctx.next_seq();
    write_event(
        socket,
        message_complete(
            &ctx,
            &MessageCompletePayload {
                text: Value::String(answer),
                status: Some(crate::gateway_events::TurnStatus::Complete),
                ..MessageCompletePayload::default()
            },
            None,
        ),
        ring,
    )
    .await?;
    tracing::debug!(finish = ?outcome.finish_reason, "rust gateway turn completed");
    Ok(true)
}

/// Total byte length of the first complete client frame, if one is present.
fn frame_len(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 2 {
        return None;
    }
    let mut length = (bytes[1] & 0x7F) as usize;
    let mut header = 2usize;
    if length == 126 {
        if bytes.len() < 4 {
            return None;
        }
        length = u16::from_be_bytes([bytes[2], bytes[3]]) as usize;
        header = 4;
    } else if length == 127 {
        if bytes.len() < 10 {
            return None;
        }
        length = u64::from_be_bytes([
            bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9],
        ]) as usize;
        header = 10;
    }
    // Client frames are always masked: 4 mask bytes follow the length header.
    bytes
        .len()
        .checked_sub(header + 4 + length)
        .map(|_| header + 4 + length)
}

fn head_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

// The single ownership predicate for the four new batches. The live dispatch chain below gates
// every branch on this helper, so the table-completeness tests exercise the exact call-site rule,
// not a parallel copy that could drift. Order is significant: D delegates the six canonical names
// it shares with the older tables, and A owns the config/session/profile spellings that used to
// fall through to boot/desktop/transport.
fn rpc_batch_owner(method: &str) -> Option<&'static str> {
    if METHOD_NAMES_D.contains(&method) {
        Some("d")
    } else if METHOD_NAMES_A.contains(&method) {
        Some("a")
    } else if METHOD_NAMES_B.contains(&method) {
        Some("b")
    } else if METHOD_NAMES_C.contains(&method) {
        Some("c")
    } else {
        None
    }
}

// Build batch D's facts from the listener's existing fact bundles. Kept in a helper so the
// resulting value can be built, used and dropped inside one await-free branch: `DelegatesD` holds
// plain `Box<dyn Fn>` (no Send bound), so a live `RpcFactsD` must never cross an `.await` in the
// spawned connection task. The six canonical names delegate to the same dispatchers the older
// branches call, so their wire shapes are unchanged. The side-effecting verbs have no live
// backing here and stay fail-closed.
fn build_facts_d(
    facts: &GatewayFacts,
    boot_facts: &BootFacts,
    desktop_facts: &DesktopFacts,
    rest_facts: &RestFacts,
    bound_profile: &str,
) -> RpcFactsD {
    let transport_for_ping = facts.clone();
    let transport_for_caps = facts.clone();
    let boot_for_describe = boot_facts.clone();
    let boot_for_catalog = boot_facts.clone();
    let desktop_for_check = desktop_facts.clone();
    let desktop_for_options = desktop_facts.clone();
    RpcFactsD {
        transport: facts.clone(),
        boot: boot_facts.clone(),
        desktop: desktop_facts.clone(),
        system: SystemFactsD {
            version: rest_facts.status.version.clone(),
            display_version: rest_facts.health.display_version.clone(),
            commit: rest_facts.health.commit.clone(),
            profile: bound_profile.to_string(),
        },
        diagnostics: Some(DiagnosticsFactsD {
            ok: rest_facts.status.gateway_running,
            version: rest_facts.status.version.clone(),
            commit: rest_facts.health.commit.clone(),
            profile: bound_profile.to_string(),
            gateway_state: rest_facts.status.gateway_state.clone(),
            issues: Vec::new(),
        }),
        // This listener has no live turn-state or completion probe. Leaving both absent makes
        // agent.status and completion.status refuse rather than guess a state.
        agent_status: None,
        completion_status: None,
        delegates: DelegatesD {
            gateway_ping: Some(Box::new(move |req| {
                dispatch(&transport_for_ping, req).response
            })),
            runtime_describe: Some(Box::new(move |req| {
                boot_dispatch(&boot_for_describe, req).response
            })),
            setup_runtime_check: Some(Box::new(move |req| {
                desktop_dispatch(&desktop_for_check, req).response
            })),
            model_options: Some(Box::new(move |req| {
                desktop_dispatch(&desktop_for_options, req).response
            })),
            commands_catalog: Some(Box::new(move |req| {
                boot_dispatch(&boot_for_catalog, req).response
            })),
            client_capabilities: Some(Box::new(move |req| {
                dispatch(&transport_for_caps, req).response
            })),
        },
        logs_tail: None,
        update_check: None,
        agent_stop: None,
    }
}

// Decide a gated `cron.*` method. With no host-bound runtime, refuse with the same typed
// method-not-found envelope the core dispatcher would produce — never a fabricated result.
fn dispatch_cron(runtime: Option<&CronRuntime>, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    match runtime {
        Some(runtime) => cron_dispatch(runtime, request).response,
        None => method_not_found_envelope(&request.id, &request.method),
    }
}

/// Read-only `/api/*` routes this listener can answer from a live store. The names are the
/// ones the pure `gateway_api_server` route table decides; an admitted route without a live
/// backing store stays a typed 501 rather than becoming an invented empty record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApiReadSource {
    Session,
    SessionMessages,
    CronJobs,
}

/// Recognise one live-backed read route. Session ids use the store's own validator so a path
/// that is not a session id can never be mistaken for a session record.
fn api_read_source(method: &str, path: &str) -> Option<(ApiReadSource, String)> {
    if method != "GET" {
        return None;
    }
    let segments: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    match segments.as_slice() {
        ["api", "sessions", id] if valid_session_id(id) => {
            Some((ApiReadSource::Session, (*id).to_string()))
        }
        ["api", "sessions", id, "messages"] if valid_session_id(id) => {
            Some((ApiReadSource::SessionMessages, (*id).to_string()))
        }
        ["api", "jobs"] => Some((ApiReadSource::CronJobs, String::new())),
        _ => None,
    }
}

/// One HTTP header, or "". Used only for the new API-server gate; the preserved routes keep
/// their existing parsing byte-for-byte.
fn http_header<'a>(head: &'a str, name: &str) -> &'a str {
    head.lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
        })
        .unwrap_or("")
}

/// Build the pure core's injected facts from live listener data only. No env, home, config or
/// clock read happens here: the profile roster comes from `RestFacts`, the credential gate
/// from the serve plan and the presented token from the already-parsed query string.
fn api_server_facts(
    method: &str,
    path: &str,
    origin: &str,
    token: &str,
    require_ticket: bool,
    rest: &RestFacts,
) -> ApiServerFacts {
    let profiles = &rest.profiles.profiles;
    ApiServerFacts {
        request: RequestFacts {
            method: method.to_string(),
            path: path.to_string(),
            multiplex_profiles: profiles.len() > 1,
            served_profiles: profiles.iter().map(|row| row.name.clone()).collect(),
            prefix_matches_home: false,
            default_matches_home: profiles.iter().any(|row| row.is_default),
            handle_is_free: !profiles.iter().any(|row| row.name == "hermes"),
            prefix_names_launch: false,
            origin: origin.to_string(),
            cors_origins: Vec::new(),
            content_length: Value::Null,
            response_id: String::new(),
        },
        auth: AuthFacts {
            expected_key_present: require_ticket,
            bearer_match: require_ticket && !token.is_empty(),
            platform_verifier_ok: false,
            platform_verifier_code: String::new(),
        },
        model: ModelFacts::default(),
        chat: ChatFacts::default(),
        responses: ResponsesFacts::default(),
        result: ResultFacts::default(),
        tool: ToolFacts::default(),
    }
}

/// REST-shaped body for a refusal produced by the pure core. The message is the core's real
/// decision output; the fallbacks are stable status phrases, never invented records.
fn api_server_refusal_body(verdict: &ApiServerVerdict) -> Value {
    let message = verdict.error.message.trim();
    let detail = if message.is_empty() {
        match verdict.status {
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            413 => "Request body too large",
            _ => "Request refused",
        }
    } else {
        message
    };
    json!({"detail": detail})
}

/// Serve one admitted read from a live store. A missing or disabled store is a typed 501,
/// never an empty fabricated list, and a foreign `?profile=` is a fail-closed 403.
fn api_read_response(
    source: ApiReadSource,
    key: &str,
    query: &Map<String, Value>,
    cron: Option<&CronRuntime>,
    store: &SessionStore,
) -> (u16, Value) {
    match source {
        ApiReadSource::Session => match store.load(key) {
            Ok(messages) => (
                200,
                json!({
                    "session_id": key,
                    "messages": messages,
                    "message_count": messages.len(),
                }),
            ),
            Err(error) => (500, json!({"detail": format!("session read: {error}")})),
        },
        ApiReadSource::SessionMessages => match store.load(key) {
            Ok(messages) => (200, json!({"session_id": key, "messages": messages})),
            Err(error) => (500, json!({"detail": format!("session read: {error}")})),
        },
        ApiReadSource::CronJobs => {
            let Some(runtime) = cron else {
                return (
                    501,
                    json!({"detail": "cron read route not implemented by the Rust slice"}),
                );
            };
            // The runtime owns one profile scope; never read a job list for another profile.
            let bound = runtime.bound_profile();
            let requested = query
                .get("profile")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !requested.is_empty() && requested != bound {
                return (
                    403,
                    json!({"detail": "profile mismatch: cron jobs are bound to one profile"}),
                );
            }
            match runtime.list_jobs(bound) {
                Ok(jobs) => (
                    200,
                    serde_json::to_value(jobs)
                        .map(|jobs| json!({"jobs": jobs}))
                        .unwrap_or_else(|_| json!({"detail": "serialization failed"})),
                ),
                Err(error) => (501, json!({"detail": error.message()})),
            }
        }
    }
}

async fn handle(
    mut socket: TcpStream,
    plan: ServePlan,
    facts: GatewayFacts,
    boot_facts: BootFacts,
    extras: BootExtras,
    turn: Option<TurnRuntime>,
    store: Arc<SessionStore>,
) -> io::Result<()> {
    let BootExtras {
        desktop: desktop_facts,
        rest: rest_facts,
        replay,
        approval,
        config_write,
        cron,
    } = extras;
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];

    // 1. Read the HTTP upgrade head bytes.
    let head_len = loop {
        if let Some(end) = head_end(&pending) {
            break end;
        }
        let read = socket.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        pending.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&pending[..head_len]).into_owned();
    let rest = pending.split_off(head_len);

    // Plain HTTP /api/* traffic. GET uses the read-only core; write methods are authorized and
    // validated by the dashboard core, then the config slice performs a real YAML write.
    let first_line = head.split("\r\n").next().unwrap_or_default();
    let mut words = first_line.split_whitespace();
    let http_method = words.next().unwrap_or("").to_ascii_uppercase();
    let target = words.next().unwrap_or("").to_string();
    let is_api = target.starts_with("/api/");
    let is_write = matches!(http_method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE");
    if (http_method == "GET" || is_write)
        && is_api
        && !head.to_ascii_lowercase().contains("upgrade: websocket")
    {
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        let mut query_obj = serde_json::Map::new();
        let mut token = String::new();
        for pair in query.split('&') {
            if let Some((key, value)) = pair.split_once('=') {
                if key == "token" {
                    token = value.to_string();
                }
                query_obj.insert(key.to_string(), Value::String(value.to_string()));
            }
        }

        let response_body: Value;
        let status: u16;
        if !is_write {
            if let Some((source, key)) = api_read_source(&http_method, path) {
                // The read-only API-server routes are decided by the pure core first: unknown,
                // wrong-method, cross-origin and unauthenticated requests are all refused there.
                // REST uses `?token=` and the websocket gate uses `?ticket=`; both are already
                // parsed from this query, and only their presence is asserted here.
                let presented = if token.is_empty() {
                    query_obj
                        .get("ticket")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                } else {
                    token.as_str()
                };
                let verdict = api_server_decide(&api_server_facts(
                    &http_method,
                    path,
                    http_header(&head, "origin"),
                    presented,
                    plan.require_ticket,
                    &rest_facts,
                ));
                if verdict.gate != "admitted" {
                    status = verdict.status as u16;
                    response_body = api_server_refusal_body(&verdict);
                } else {
                    let (read_status, read_body) = api_read_response(
                        source,
                        &key,
                        &query_obj,
                        cron.as_deref(),
                        store.as_ref(),
                    );
                    status = read_status;
                    response_body = read_body;
                }
            } else {
                let rest_request = RestRequest {
                    method: http_method.clone(),
                    path: path.to_string(),
                    query: Value::Object(query_obj),
                };
                let mut live_rest_facts = rest_facts.clone();
                if path == "/api/config" {
                    if let Ok(config) = config_write.read_config() {
                        live_rest_facts.config.config = config;
                    }
                }
                let response = rest_dispatch(&live_rest_facts, &rest_request);
                status = response.status;
                response_body = response.body;
            }
        } else {
            // Read the declared request body (the head read may have stopped mid-body).
            let content_length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    if name.trim().eq_ignore_ascii_case("content-length") {
                        value.trim().parse::<usize>().ok()
                    } else {
                        None
                    }
                })
                .unwrap_or(0)
                .min(1024 * 1024);
            let mut body_bytes = rest;
            while body_bytes.len() < content_length {
                let mut chunk = [0u8; 4096];
                let read = socket.read(&mut chunk).await?;
                if read == 0 {
                    break;
                }
                body_bytes.extend_from_slice(&chunk[..read]);
            }
            body_bytes.truncate(content_length);
            let parsed_body: Value = serde_json::from_slice(&body_bytes).unwrap_or(Value::Null);
            let write_request = WriteRequest::new(&http_method, path, parsed_body.clone());
            let profile = parsed_body
                .get("profile")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let write_facts = WriteFacts {
                auth: WriteAuthFacts {
                    native_principal: !token.is_empty(),
                    surface_enabled: true,
                    ..WriteAuthFacts::default()
                },
                profile: WriteProfileFacts {
                    query: query_obj
                        .get("profile")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    body: profile.clone(),
                    multiplex: false,
                    known: vec!["default".to_string()],
                },
                target: WriteTargetFacts {
                    exists: config_write.config_path().exists(),
                    ..WriteTargetFacts::default()
                },
            };
            let authorized = dashboard_dispatch(&write_facts, &write_request);
            if authorized.status != 200 {
                status = authorized.status;
                response_body = authorized.body;
            } else if path != "/api/config" {
                status = 501;
                response_body = json!({"detail": "write route not implemented by the Rust slice"});
            } else {
                // The dashboard validated `{"config": {...}}`; apply each top-level key as a
                // real comment-preserving write. Secrets and unsets fail closed in the writer.
                let entries = parsed_body
                    .get("config")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let mut applied = Vec::new();
                let mut failure = None;
                for (key, value) in entries {
                    let mut write_body = serde_json::Map::new();
                    let _ = write_body.insert("key".to_string(), Value::String(key.clone()));
                    let _ = write_body.insert("value".to_string(), value);
                    let request = EnvWriteRequest::new(Value::Object(write_body), profile.clone());
                    match config_write.apply_with_env(&request) {
                        Ok(result) => applied.push(result),
                        Err(reason) => {
                            failure = Some(reason.to_string());
                            break;
                        }
                    }
                }
                if let Some(reason) = failure {
                    status = 400;
                    response_body = json!({"detail": reason});
                } else {
                    status = 200;
                    response_body = json!({"ok": true, "applied": applied});
                }
            }
        }

        let body = serde_json::to_string(&response_body)
            .unwrap_or_else(|_| "{\"detail\":\"serialization failed\"}".to_string());
        let status_text = match status {
            200 => "OK",
            201 => "Created",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            413 => "Request body too large",
            501 => "Not Implemented",
            _ => "Internal Server Error",
        };
        let head_response = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            status,
            status_text,
            body.len()
        );
        socket.write_all(head_response.as_bytes()).await?;
        socket.write_all(body.as_bytes()).await?;
        return socket.shutdown().await;
    }

    let request = match parse_upgrade_request(&head) {
        Ok(request) => request,
        Err(reject) => {
            socket
                .write_all(rejection_response(&reject).as_bytes())
                .await?;
            return socket.shutdown().await;
        }
    };
    match upgrade_decision(&request, &plan) {
        UpgradeDecision::Reject(reject) => {
            socket
                .write_all(rejection_response(&reject).as_bytes())
                .await?;
            return socket.shutdown().await;
        }
        UpgradeDecision::Accept(accepted) => {
            socket
                .write_all(switching_protocols_response(&accepted).as_bytes())
                .await?;
        }
    }
    tracing::debug!(path = %request.path, "gateway client upgraded");

    // The connection's profile comes from the already-parsed `?profile=` upgrade query. An absent
    // query stays unbound: every profile-scoped batch refuses instead of silently inheriting this
    // process's launch profile (one process serves many profiles).
    let bound_profile = request.query.profile.clone().unwrap_or_default();

    // Batch A reads the live config writer and the live session store. The store exposes ids
    // only, so display fields come from a matching injected REST row when one exists and use the
    // row's honest defaults otherwise. No session/profile write seam is wired here, so those
    // mutating methods fail closed.
    let writer_for_a = config_write.clone();
    let sessions_for_a = match store.list() {
        Ok(ids) => {
            let roster = &rest_facts.sessions.rows;
            Some(
                ids.into_iter()
                    .map(|id| {
                        roster
                            .iter()
                            .find(|row| row.id == id)
                            .map(|row| SessionRowA {
                                id: row.id.clone(),
                                title: row.title.clone(),
                                preview: row.preview.clone(),
                                message_count: row.message_count,
                                hidden: row.hidden,
                            })
                            .unwrap_or_else(|| SessionRowA {
                                id,
                                ..SessionRowA::default()
                            })
                    })
                    .collect(),
            )
        }
        Err(_) => None,
    };
    let facts_a = RpcFactsA {
        config: config_write.read_config().ok(),
        profiles: Some(
            rest_facts
                .profiles
                .profiles
                .iter()
                .map(|row| ProfileRowA {
                    name: row.name.clone(),
                    display_name: row.display_name.clone(),
                    is_default: row.is_default,
                    model: row.model.as_str().map(str::to_string),
                })
                .collect(),
        ),
        sessions: sessions_for_a,
        config_write: Some(Box::new(move |body: &Value, profile: &str| {
            let write_request = EnvWriteRequest::new(body.clone(), profile.to_string());
            writer_for_a
                .apply_with_env(&write_request)
                .map_err(|error| error.to_string())
        })),
        session_write: None,
        profile_write: None,
        bound_profile: bound_profile.clone(),
    };

    // Batch C serves tool names from the injected toolset inventory and the plugin roster from
    // the injected desktop facts. No live skill catalog, skill activator or tool executor exists
    // here, so those seams stay absent and their methods refuse. cron.list/status delegate to
    // the existing host-bound runtime through the same helper the older cron branch uses.
    let cron_for_c = cron.clone();
    let tool_names_for_c: Vec<String> = facts
        .toolsets
        .iter()
        .filter_map(|toolset| toolset.tools.as_ref())
        .flat_map(|tools| tools.iter().cloned())
        .collect();
    let plugin_rows_for_c: Vec<Value> = desktop_facts
        .plugins
        .plugins
        .iter()
        .map(|row| {
            json!({
                "name": row.name.clone(),
                "key": row.key.clone(),
                "version": row.version.clone(),
                "enabled": row.enabled,
            })
        })
        .collect();
    let facts_c = RpcFactsC {
        bound_profile: Some(bound_profile.clone()),
        tool_names: if tool_names_for_c.is_empty() {
            None
        } else {
            Some(tool_names_for_c)
        },
        plugin_catalog: Some(Value::Array(plugin_rows_for_c)),
        cron_dispatch: Some(Box::new(move |req| {
            dispatch_cron(cron_for_c.as_deref(), req)
        })),
        ..RpcFactsC::default()
    };

    // The load-bearing first server frame: canonical wire with session authority.
    let ready = gateway_ready(&GatewayReadyFacts {
        transport: ReadyTransport::WebSocket,
        authority_connection: true,
        change_events: true,
        heartbeat_capable: true,
        skin_name: "default".to_string(),
        replay_epoch: "phase2".to_string(),
    });
    let ready_wire = serde_json::to_string(&ready.to_wire())
        .unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"method\":\"event\",\"params\":{}}".to_string());
    let (mut reader, mut raw_writer) = socket.into_split();
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let mut socket = ChannelWriter(frame_tx.clone());
    {
        let approval_for_writer = approval.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_millis(25));
            loop {
                tokio::select! {
                    bytes = frame_rx.recv() => match bytes {
                        Some(bytes) => {
                            if raw_writer.write_all(&bytes).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    },
                    _ = tick.tick() => {
                        let frames = approval_for_writer.drain_outbox();
                        for frame in frames {
                            let wire = serde_json::to_string(&frame).unwrap_or_default();
                            if raw_writer.write_all(&server_text_frame(&wire)).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        });
    }
    socket.write_all(&server_text_frame(&ready_wire)).await?;

    // 2. Frame loop. A dedicated reader task keeps servicing client frames â€” including srq
    // answers â€” while a turn executes on this task; otherwise a blocking approval request would
    // deadlock the only thread that can read the answer.
    pending = rest;
    let (reader_tx, mut reader_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let approval_for_reader = approval.clone();
    tokio::spawn(async move {
        let mut buffer = [0u8; 4096];
        let mut incoming: Vec<u8> = Vec::new();
        loop {
            match reader.read(&mut buffer).await {
                Ok(0) => {
                    let _ = reader_tx.send(Vec::new());
                    break;
                }
                Ok(count) => incoming.extend_from_slice(&buffer[..count]),
                Err(_) => {
                    let _ = reader_tx.send(Vec::new());
                    break;
                }
            }
            // Complete frames only: a TCP read may split or coalesce JSON-RPC messages.
            while let Some(length) = frame_len(&incoming) {
                let bytes = incoming.drain(..length).collect::<Vec<_>>();
                if let Ok(ClientFrame::Text(text)) = parse_client_frame(&bytes) {
                    if let Ok(value) = serde_json::from_str::<Value>(&text) {
                        let is_answer = value.get("method").is_none()
                            && value
                                .get("id")
                                .and_then(Value::as_str)
                                .is_some_and(|id| id.starts_with("srq-"))
                            && (value.get("result").is_some() || value.get("error").is_some());
                        if is_answer {
                            approval_for_reader.answer(&value);
                            continue;
                        }
                    }
                }
                if reader_tx.send(bytes).is_err() {
                    return;
                }
            }
        }
    });
    let mut approval_tick = tokio::time::interval(Duration::from_millis(25));
    loop {
        while let Some(length) = frame_len(&pending) {
            let frame_bytes = pending.drain(..length).collect::<Vec<_>>();
            let frame = match parse_client_frame(&frame_bytes) {
                Ok(frame) => frame,
                Err(error) => {
                    tracing::debug!(?error, "invalid client frame");
                    return socket.shutdown().await;
                }
            };
            match frame {
                ClientFrame::Text(text) => {
                    // A serverâ†’client request answer has no `method`, so it never parses as a
                    // client RPC. Route it to the approval hub before the normal dispatcher.
                    if let Ok(value) = serde_json::from_str::<Value>(&text) {
                        let is_answer = value.get("method").is_none()
                            && value
                                .get("id")
                                .and_then(Value::as_str)
                                .is_some_and(|id| id.starts_with("srq-"))
                            && (value.get("result").is_some() || value.get("error").is_some());
                        if is_answer {
                            approval.answer(&value);
                            continue;
                        }
                    }
                    let request = match parse_rpc_request(&text) {
                        Ok(request) => request,
                        Err(error) => {
                            tracing::debug!(?error, "invalid rpc request");
                            continue;
                        }
                    };
                    if request.method == "client.capabilities"
                        && request
                            .params
                            .get("server_requests")
                            .and_then(Value::as_bool)
                            == Some(true)
                    {
                        approval.set_client_capable(true);
                    }
                    if handle_session_method(&mut socket, &request, store.as_ref()).await? {
                        continue;
                    }
                    if handle_prompt_submit(
                        &mut socket,
                        &request,
                        turn.as_ref(),
                        store.as_ref(),
                        &replay,
                        &approval,
                    )
                    .await?
                    {
                        continue;
                    }
                    if handle_events_since(&mut socket, &request, &replay).await? {
                        continue;
                    }
                    // Batch B binds the session the approval hub is currently serving; with no
                    // turn in flight the id is empty and session-scoped methods refuse. There is
                    // no generation/revision counter in this listener, so both stamps are 0 and
                    // any caller-supplied fence is stale before any backing closure is touched.
                    // approvals.list/answer are projected from the hub; control, wake and prompt
                    // seams stay absent (prompt.submit is already handled above).
                    let hub_for_answer = approval.clone();
                    let hub_for_list = approval.clone();
                    let facts_b = RpcFactsB {
                        current_session_id: approval.current_session(),
                        current_generation: 0,
                        current_revision: 0,
                        bound_profile_id: bound_profile.clone(),
                        control: None,
                        prompt_submit: None,
                        wake: None,
                        approval_answer: Some(Box::new(
                            move |sid: &str, id: &str, answer: &Value| -> ApprovalAnswerStatus {
                                let was_open = hub_for_answer
                                    .open_requests(sid)
                                    .iter()
                                    .any(|row| row.get("id").and_then(Value::as_str) == Some(id));
                                if !was_open {
                                    return ApprovalAnswerStatus::Unknown;
                                }
                                let frame = json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": answer.clone(),
                                });
                                hub_for_answer.answer_on("", &frame);
                                if hub_for_answer
                                    .open_requests(sid)
                                    .iter()
                                    .any(|row| row.get("id").and_then(Value::as_str) == Some(id))
                                {
                                    ApprovalAnswerStatus::Refused(ApprovalRefusal::Unavailable)
                                } else {
                                    ApprovalAnswerStatus::Settled
                                }
                            },
                        )),
                        approval_list: Some(Box::new(move |sid: &str| -> Vec<ApprovalView> {
                            hub_for_list
                                .open_requests(sid)
                                .into_iter()
                                .map(|row| ApprovalView {
                                    id: row
                                        .get("id")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                    method: row
                                        .get("method")
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .to_string(),
                                    status: "open".to_string(),
                                })
                                .collect()
                        })),
                    };

                    // Four new batches first (D, A, B, C), then the original tables as final
                    // fallbacks. `rpc_batch_owner` is the one predicate used by every new branch.
                    let batch = rpc_batch_owner(&request.method);
                    let response = if batch == Some("d") {
                        // Build and drop D inside this await-free arm: its delegate trait objects
                        // are not Send, so the value must not live across a later `.await`.
                        let facts_d = build_facts_d(
                            &facts,
                            &boot_facts,
                            &desktop_facts,
                            &rest_facts,
                            &bound_profile,
                        );
                        dispatch_d(&facts_d, &request)
                    } else if batch == Some("a") {
                        dispatch_a(&facts_a, &request)
                    } else if batch == Some("b") {
                        dispatch_b(&facts_b, &request)
                    } else if batch == Some("c") {
                        dispatch_c(&facts_c, &request)
                    } else if boot_method_names().contains(&request.method.as_str()) {
                        boot_dispatch(&boot_facts, &request).response
                    } else if desktop_method_names().contains(&request.method.as_str()) {
                        desktop_dispatch(&desktop_facts, &request).response
                    } else if cron_method_names().contains(&request.method.as_str()) {
                        dispatch_cron(cron.as_deref(), &request)
                    } else {
                        dispatch(&facts, &request).response
                    };
                    let wire = serde_json::to_string(&response).unwrap_or_else(|_| {
                        "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"serialization failed\"}}".to_string()
                    });
                    socket.write_all(&server_text_frame(&wire)).await?;
                }
                ClientFrame::Ping(_) | ClientFrame::Close { .. } => {
                    if let Some(reply) = reply_to_client_frame(&frame) {
                        socket.write_all(&reply).await?;
                    }
                    if matches!(frame, ClientFrame::Close { .. }) {
                        return socket.shutdown().await;
                    }
                }
            }
        }

        // The tick keeps server-initiated approval frames flowing while a turn is in flight.
        let received = tokio::select! {
            chunk = reader_rx.recv() => chunk,
            _ = approval_tick.tick() => {
                        continue;
            }
        };
        match received {
            Some(chunk) if !chunk.is_empty() => pending.extend_from_slice(&chunk),
            _ => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway_cron_api::{
        CRON_DISABLED_CODE, CRON_PROFILE_REFUSED_CODE, CronRuntimeConfig,
    };
    use crate::gateway_transport::JSONRPC_METHOD_NOT_FOUND;
    use crate::live_cron::CronStore;
    use hermes_core::cron_store::{CronStorePaths, JobStore};
    use std::path::Path;

    fn request(method: &str, params: Value) -> GatewayRpcRequest {
        GatewayRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Value::from(1),
            method: method.to_string(),
            params,
        }
    }

    // A store handle whose path never needs to exist: every dispatch below refuses in the pure
    // guard (or the method table) before the store is touched. No ticker and no wall-clock wait.
    fn runtime(bound_profile: &str, config: CronRuntimeConfig) -> CronRuntime {
        let paths = CronStorePaths::for_home(Path::new("hermes-cron-dispatch-test-home"));
        CronRuntime::new(
            bound_profile,
            Arc::new(CronStore::new(JobStore::new(paths))),
            config,
        )
    }

    #[test]
    fn cron_methods_are_recognised_by_the_gate() {
        assert!(cron_method_names().contains(&"cron.status"));
        assert!(cron_method_names().contains(&"cron.list"));
        assert!(!cron_method_names().contains(&"client.capabilities"));
    }

    #[test]
    fn no_runtime_refuses_cron_methods_with_typed_method_not_found() {
        let response = dispatch_cron(None, &request("cron.status", json!({"profile":"alice"})));
        assert_eq!(response.result, None);
        assert_eq!(
            response.error.expect("typed error").code,
            JSONRPC_METHOD_NOT_FOUND
        );
    }

    #[test]
    fn disabled_runtime_is_not_bypassed_by_the_dispatch_branch() {
        let runtime = runtime("alice", CronRuntimeConfig::default());
        let response = dispatch_cron(
            Some(&runtime),
            &request("cron.status", json!({"profile":"alice"})),
        );
        assert_eq!(response.result, None);
        assert_eq!(
            response.error.expect("typed error").code,
            CRON_DISABLED_CODE
        );
    }

    #[test]
    fn unbound_profile_is_refused_by_the_dispatch_branch() {
        let runtime = runtime("", CronRuntimeConfig::enabled_for_home("unused-home"));
        let response = dispatch_cron(
            Some(&runtime),
            &request("cron.list", json!({"profile":"alice"})),
        );
        assert_eq!(response.result, None);
        assert_eq!(
            response.error.expect("typed error").code,
            CRON_PROFILE_REFUSED_CODE
        );
    }

    #[test]
    fn unknown_cron_method_still_fails_closed_with_a_runtime() {
        let runtime = runtime("alice", CronRuntimeConfig::enabled_for_home("unused-home"));
        let response = dispatch_cron(
            Some(&runtime),
            &request("cron.nope", json!({"profile":"alice"})),
        );
        assert_eq!(response.result, None);
        assert_eq!(
            response.error.expect("typed error").code,
            JSONRPC_METHOD_NOT_FOUND
        );
    }

    #[test]
    fn api_read_routes_are_recognised_only_for_backed_gets() {
        assert_eq!(
            api_read_source("GET", "/api/jobs"),
            Some((ApiReadSource::CronJobs, String::new()))
        );
        assert_eq!(
            api_read_source("GET", "/api/sessions/s-1"),
            Some((ApiReadSource::Session, "s-1".to_string()))
        );
        assert_eq!(
            api_read_source("GET", "/api/sessions/s-1/messages"),
            Some((ApiReadSource::SessionMessages, "s-1".to_string()))
        );
        assert_eq!(api_read_source("POST", "/api/jobs"), None);
        assert_eq!(api_read_source("GET", "/api/nope"), None);
        // Encoded separators are never accepted as a session id by the store validator.
        assert_eq!(api_read_source("GET", "/api/sessions/a%2Fb"), None);
    }

    #[test]
    fn api_server_core_fails_closed_on_unknown_wrong_method_and_cross_origin() {
        let unknown = api_server_decide(&api_server_facts(
            "GET",
            "/api/nope",
            "",
            "",
            false,
            &RestFacts::default(),
        ));
        assert_eq!(unknown.status, 404);
        // `/api/sessions/{id}/messages` is GET-only in the core's route table.
        let wrong_method = api_server_decide(&api_server_facts(
            "POST",
            "/api/sessions/s-1/messages",
            "",
            "",
            false,
            &RestFacts::default(),
        ));
        assert_eq!(wrong_method.status, 405);
        let cross_origin = api_server_decide(&api_server_facts(
            "GET",
            "/api/jobs",
            "https://example.invalid",
            "",
            false,
            &RestFacts::default(),
        ));
        assert_eq!(cross_origin.status, 403);
    }

    #[test]
    fn api_server_core_requires_a_credential_when_the_listener_requires_a_ticket() {
        let refused = api_server_decide(&api_server_facts(
            "GET",
            "/api/jobs",
            "",
            "",
            true,
            &RestFacts::default(),
        ));
        assert_eq!(refused.gate, "refused");
        assert_eq!(refused.status, 401);
        assert!(api_server_refusal_body(&refused).get("detail").is_some());
        let admitted = api_server_decide(&api_server_facts(
            "GET",
            "/api/jobs",
            "",
            "t-1",
            true,
            &RestFacts::default(),
        ));
        assert_eq!(admitted.gate, "admitted");
        assert_eq!(admitted.route.name, "list_jobs");
    }

    #[test]
    fn rpc_batch_owner_recognises_every_new_method() {
        for method in METHOD_NAMES_D {
            assert_eq!(rpc_batch_owner(method), Some("d"), "{method}");
        }
        for method in METHOD_NAMES_A {
            assert_eq!(rpc_batch_owner(method), Some("a"), "{method}");
        }
        for method in METHOD_NAMES_B {
            assert_eq!(rpc_batch_owner(method), Some("b"), "{method}");
        }
        for method in METHOD_NAMES_C {
            assert_eq!(rpc_batch_owner(method), Some("c"), "{method}");
        }
        assert_eq!(rpc_batch_owner("not.a.batch.method"), None);
    }

    #[test]
    fn rpc_batch_owner_priority_matches_the_live_branch_order() {
        // D's six canonical names must win over the older tables it delegates to.
        assert_eq!(rpc_batch_owner("gateway.ping"), Some("d"));
        assert_eq!(rpc_batch_owner("client.capabilities"), Some("d"));
        assert_eq!(rpc_batch_owner("runtime.describe"), Some("d"));
        assert_eq!(rpc_batch_owner("commands.catalog"), Some("d"));
        assert_eq!(rpc_batch_owner("setup.runtime_check"), Some("d"));
        assert_eq!(rpc_batch_owner("model.options"), Some("d"));
        // A wins the overlapping read spellings; C wins plugins/cron; B wins wake.
        assert_eq!(rpc_batch_owner("config.get"), Some("a"));
        assert_eq!(rpc_batch_owner("config.show"), Some("a"));
        assert_eq!(rpc_batch_owner("profiles.list"), Some("a"));
        assert_eq!(rpc_batch_owner("sessions.list"), Some("a"));
        assert_eq!(rpc_batch_owner("wake.start"), Some("b"));
        assert_eq!(rpc_batch_owner("plugins.list"), Some("c"));
        assert_eq!(rpc_batch_owner("cron.list"), Some("c"));
        // Names owned only by the original tables must still fall through to them.
        assert_eq!(rpc_batch_owner("setup.status"), None);
        assert_eq!(rpc_batch_owner("free_tier.status"), None);
        assert_eq!(rpc_batch_owner("gateway.capabilities"), None);
        assert_eq!(rpc_batch_owner("ping"), None);
    }

    #[test]
    fn unowned_method_still_falls_through_to_method_not_found() {
        let request = request("not.a.batch.method", json!({}));
        assert_eq!(rpc_batch_owner(&request.method), None);
        let response = dispatch(&GatewayFacts::default(), &request).response;
        assert_eq!(response.result, None);
        assert_eq!(
            response.error.expect("typed error").code,
            JSONRPC_METHOD_NOT_FOUND
        );
    }
}
