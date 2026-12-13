//! Minimal live gateway listener (Phase 1).
//!
//! Wraps the pure `gateway_transport` decisions in a real tokio TCP server:
//! HTTP upgrade on `/api/ws`, then RFC 6455 text frames carrying JSON-RPC.
//! Only the read-only boot methods are served; unknown methods fail closed
//! with `MethodNotFound`. No TLS, origin check, ticket redemption, events,
//! fragmentation or streaming Ã¢â‚¬â€ see `website/docs/developer-guide/rust-gateway-wiring.md`.

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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
        self.send_frame(bytes.to_vec())
    }

    // The turn's EventSink is synchronous, so it publishes frames with this non-blocking send
    // into the very same channel the dedicated socket-writing task drains. No second writer.
    fn send_frame(&self, bytes: Vec<u8>) -> io::Result<()> {
        self.0
            .send(bytes)
            .map_err(|_| io::Error::other("socket writer closed"))
    }

    async fn shutdown(&mut self) -> io::Result<()> {
        Ok(())
    }
}

type Writer = ChannelWriter;

use crate::agent_loop::{EventSink, StreamOptions};
use crate::config_write_service::{ConfigWriteService, EnvWriteRequest};
use crate::gateway_api_server::{
    ApiServerFacts, ApiServerVerdict, AuthFacts, ChatFacts, ModelFacts, RequestFacts,
    ResponsesFacts, ResultFacts, ToolFacts, decide as api_server_decide,
};
use crate::gateway_approval::ApprovalHub;
use crate::gateway_boot::SessionCreateVerdict;
use crate::gateway_boot::{BootFacts, boot_method_names, dispatch as boot_dispatch};
use crate::gateway_compaction::{DEFAULT_PROTECT_LAST_N, ThresholdFacts};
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
    ClientFrame, GatewayFacts, GatewayRpcRequest, GatewayRpcResponse, JSONRPC_INVALID_PARAMS,
    ServePlan, UpgradeDecision, dispatch, error_envelope, method_not_found_envelope,
    parse_client_frame, parse_rpc_request, parse_upgrade_request, rejection_response,
    reply_to_client_frame, server_text_frame, success_envelope, switching_protocols_response,
    upgrade_decision,
};
use crate::gateway_turn::{METHOD_PROMPT_SUBMIT, canonical_result};
use crate::live_compaction::{
    CompactionLlm, CompactionRequest, LlmCompaction, Thresholds, TokenCounter,
};
use crate::live_config_writer::{
    ApplyOutcome, ConfigReadSeam, ConfigWriterFacts, EnvSetSeam, SecretPredicate, YamlWriteSeam,
    apply_patch as config_apply_patch,
};
use crate::live_dashboard_rest::DashboardRest;
use crate::live_delivery_ledger::{DeliveryFacts, DeliveryLedger, Obligation};
use crate::live_profile_scope::ProfileScope;
use crate::live_session_authority::{
    AuthorityFacts, AuthorityView, CheckVerdict, SessionAuthority, SessionAuthorityError,
};
use crate::live_skill_injector::{SkillInjector, TurnFacts as SkillTurnFacts};
use crate::live_slash_runtime::{SlashFacts, SlashResult, SlashRuntime};
use crate::live_ticket_gate::TicketGate;
use crate::live_token_stream::{StreamBridge, StreamConfig};
use crate::llm::{system_prompt, user_message};
use crate::rpc_handlers_a::{METHOD_NAMES_A, ProfileRowA, RpcFactsA, SessionRowA, dispatch_a};
use crate::rpc_handlers_b::{
    ApprovalAnswerStatus, ApprovalRefusal, ApprovalView, METHOD_NAMES_B, RpcFactsB, dispatch_b,
};
use crate::rpc_handlers_c::{METHOD_NAMES_C, RpcFactsC, dispatch_c};
use crate::rpc_handlers_d::AgentStatusFactsD;
use crate::rpc_handlers_d::{
    DelegatesD, DiagnosticsFactsD, METHOD_NAMES_D, RpcFactsD, SystemFactsD, dispatch_d,
};
use crate::rpc_handlers_e::{HistoryRowE, RpcFactsE, SessionFactsE, SessionStatusE};
use crate::wire_gateway_bindings::{
    WireRefusal, admit_upgrade, apply_turn_injection, command_dispatch, maybe_execute,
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

// ---------------------------------------------------------------------------
// Host-injected live turn seams. Nothing here reads an env var, home directory, config or clock:
// every closure and number is supplied by the host in `main.rs`. `None` keeps the existing
// non-streaming path byte-for-byte and every compaction decision fail-closed.
// ---------------------------------------------------------------------------

pub type SharedCompactionLlm =
    Arc<dyn Fn(CompactionRequest) -> std::result::Result<String, String> + Send + Sync>;
pub type SharedTokenCounter = Arc<dyn Fn(&[Value]) -> usize + Send + Sync>;
pub type SharedSeqSource = Arc<dyn Fn(&str) -> u64 + Send + Sync>;

/// Optional facts for the Tier 1 streaming + real-compaction turn path. All fields default to
/// `None`: a binding alone selects streaming, while an absent summarizer leaves the engine inert.
#[derive(Clone, Default)]
pub struct LiveTurnBinding {
    /// Summarizer closure for the real compaction engine. No summary is ever fabricated here.
    pub compaction_llm: Option<SharedCompactionLlm>,
    /// Token counter closure paired with the summarizer.
    pub token_counter: Option<SharedTokenCounter>,
    /// All injected thresholds. `None` yields an inert (zero-threshold) engine.
    pub thresholds: Option<Thresholds>,
    /// Replay epoch stamped on the turn's canonical events.
    pub replay_epoch: Option<String>,
    /// Host-owned "last emitted seq for this session" source; `None` starts at one.
    pub seq_source: Option<SharedSeqSource>,
    /// Hard byte cap on emitted delta text; `None` means no cap (the host may bound it).
    pub byte_cap: Option<usize>,
}

/// Streaming is only safe when a seam is bound *and* the connection owns a profile: the live
/// stream bridge refuses unbound profiles, so an unbound connection keeps the classic turn.
fn streaming_turn_enabled(binding: Option<&LiveTurnBinding>, bound_profile: &str) -> bool {
    binding.is_some() && !bound_profile.trim().is_empty()
}

fn inert_thresholds() -> Thresholds {
    Thresholds::new(
        ThresholdFacts {
            model: String::new(),
            provider: String::new(),
            model_thresholds: Vec::new(),
            default_threshold_percent: 0.0,
            context_length: 0,
            max_tokens: None,
            threshold_tokens_cap: None,
        },
        DEFAULT_PROTECT_LAST_N,
        0,
    )
}

/// Build the real compaction engine from the host-injected seams. `llm_compaction_or_default`
/// returns its fail-closed inert engine when either seam is absent, so no summary is fabricated
/// and a turn with no summarizer keeps the old no-compaction behaviour.
fn build_compaction_engine(binding: &LiveTurnBinding) -> LlmCompaction {
    let llm: Option<CompactionLlm> = binding.compaction_llm.as_ref().map(|shared| {
        let shared = shared.clone();
        Box::new(move |request: CompactionRequest| shared(request)) as CompactionLlm
    });
    let counter: Option<TokenCounter> = binding.token_counter.as_ref().map(|shared| {
        let shared = shared.clone();
        Box::new(move |messages: &[Value]| shared(messages)) as TokenCounter
    });
    let thresholds = binding.thresholds.clone().unwrap_or_else(inert_thresholds);
    crate::agent_loop::llm_compaction_or_default(llm, counter, thresholds)
}

/// EventSink adapter for one streaming turn. `run_with_stream` forwards each provider delta to
/// `message_delta` and emits exactly one `message_complete` on success; this adapter routes both
/// into the live `StreamBridge`, which owns the canonical frames and the terminal frame guard.
/// Phase chatter from the recovery phases reaches `event` and is deliberately dropped: it is not
/// a client protocol frame.
struct BridgeSink<'a, S, C, E>
where
    S: FnMut(Value) -> std::result::Result<(), E> + Send,
    C: Fn() -> u128 + Send,
{
    bridge: &'a mut StreamBridge<S, C, E>,
}

impl<S, C, E> EventSink for BridgeSink<'_, S, C, E>
where
    S: FnMut(Value) -> std::result::Result<(), E> + Send,
    C: Fn() -> u128 + Send,
{
    fn message_delta(&mut self, _ctx: &EventContext, text: &str) {
        // Empty deltas are coalesced by the bridge (no seq consumed, no frame emitted).
        let _ = self.bridge.on_delta(text);
    }

    fn message_complete(&mut self, _ctx: &EventContext, text: &str) {
        // The bridge refuses a second or post-error completion; the wire never sees a fake one.
        let _ = self.bridge.finish(text);
    }
}

/// The separate `on_delta` seam is a real observation sink: it keeps the exact text the provider
/// produced so the handler can use it if the assembled transcript has no final assistant row.
/// It does not write frames — `run_with_stream` already forwards every delta to `BridgeSink`.
struct TranscriptSink {
    text: String,
}

impl EventSink for TranscriptSink {
    fn message_delta(&mut self, _ctx: &EventContext, text: &str) {
        self.text.push_str(text);
    }
}

/// Clears the shared in-flight flag when a turn returns by any path, including a typed refusal.
struct RunningGuard(Arc<AtomicBool>);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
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
    authority: Option<Arc<SessionAuthority>>,
    ledger: Option<Arc<DeliveryLedger>>,
    delivery: Option<DeliveryBinding>,
    config_writer: Option<LiveConfigWriterBinding>,
    profile_scope: Option<ProfileScope>,
    // Host-bound streaming/compaction seam; `None` keeps the classic non-streaming turn.
    turn_stream: Option<LiveTurnBinding>,
    // Host-bound wire seams. `None` on any of them keeps the corresponding legacy path
    // byte-for-byte; non-Clone surfaces are shared with each connection through an `Arc`.
    ticket_gate: Option<Arc<TicketGate>>,
    dashboard_rest: Option<Arc<DashboardRest>>,
    skill_injector: Option<SkillInjector>,
    slash_runtime: Option<SlashRuntime>,
    now_ms: i64,
}

// The per-connection facts the replay/turn fences and the delivery obligation need. Bundled so
// the existing handlers stay within the project's arity cap.
struct LiveFences {
    authority: Option<Arc<SessionAuthority>>,
    ledger: Option<Arc<DeliveryLedger>>,
    delivery: Option<DeliveryBinding>,
    bound_profile: String,
    // Host-bound streaming/compaction seam and the real in-flight-turn flag for `agent.status`.
    turn_stream: Option<LiveTurnBinding>,
    // Host-bound turn seams: the injector is mutable because one turn id injects at most once;
    // the slash runtime is immutable because its executor is already shared internally.
    skill_injector: Option<SkillInjector>,
    slash_runtime: Option<SlashRuntime>,
    agent_running: Arc<AtomicBool>,
    now_ms: i64,
}

// ---------------------------------------------------------------------------
// Host-injected bindings for the live authority / ledger / scope / config seam.
// Every path, clock reading and write closure below comes from the host. Nothing in this file
// derives a home, reads an environment variable or reads a wall clock; an absent binding keeps
// the corresponding operation fail-closed.
// ---------------------------------------------------------------------------

/// Boot spec for the durable session authority. The host supplies the db path, the profile whose
/// rows are seeded at boot, the session ids to seed and one clock reading. `serve` opens the
/// authority exactly once; a failed open leaves it unbound so every fence refuses.
#[derive(Clone)]
pub struct AuthoritySpec {
    pub path: PathBuf,
    pub profile: String,
    pub sessions: Vec<String>,
    pub now_ms: i64,
}

/// Static description of the send egress an obligation will be recorded against. The host binds
/// these facts; an empty platform/chat pair records nothing (no fabricated obligation).
#[derive(Clone, Default)]
pub struct DeliveryBinding {
    pub platform: String,
    pub chat_id: String,
    pub thread_id: Option<String>,
}

/// Boot spec for the crash-safe delivery ledger. The host supplies the db path, the recovery
/// facts (including its own scope/owner/platform facts) and the egress description. `serve`
/// calls `DeliveryLedger::open_with_recovery` exactly once at boot.
#[derive(Clone)]
pub struct DeliverySpec {
    pub path: PathBuf,
    pub facts: DeliveryFacts,
    pub binding: DeliveryBinding,
}

type SharedConfigRead = Arc<dyn Fn(&Path) -> Result<String, String> + Send + Sync>;
type SharedYamlWrite = Arc<dyn Fn(&Path, &[u8]) -> Result<(), String> + Send + Sync>;
type SharedEnvSet = Arc<dyn Fn(&str, &str, &str) -> Result<(), String> + Send + Sync>;
type SharedSecretPredicate = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Host-owned seams for `live_config_writer::apply_patch`. Arcs make the binding cloneable across
/// connections; `facts` rebuilds the Box<dyn Fn> seam shapes the pure writer expects.
#[derive(Clone)]
pub struct LiveConfigWriterBinding {
    pub root: PathBuf,
    pub allowed_keys: Vec<String>,
    pub now_ms: i64,
    pub config_read: SharedConfigRead,
    pub yaml_write: SharedYamlWrite,
    pub env_set: SharedEnvSet,
    pub secret_predicate: Option<SharedSecretPredicate>,
}

impl LiveConfigWriterBinding {
    // Rebuild one per-call facts bundle. `current_config` is Null: the injected `config_read`
    // seam is the single authority for the current document, so no stale snapshot is fabricated.
    fn facts(&self, bound_profile: &str) -> ConfigWriterFacts {
        let read = self.config_read.clone();
        let config_read: ConfigReadSeam = Box::new(move |path| read(path));
        let write = self.yaml_write.clone();
        let yaml_write: YamlWriteSeam = Box::new(move |path, bytes| write(path, bytes));
        let env = self.env_set.clone();
        let env_set: EnvSetSeam = Box::new(move |name, value, profile| env(name, value, profile));
        let predicate: SharedSecretPredicate = match &self.secret_predicate {
            Some(predicate) => predicate.clone(),
            None => Arc::new(crate::gateway_config_writes::is_secret_config_key),
        };
        let secret_predicate: SecretPredicate = Box::new(move |key| predicate(key));
        ConfigWriterFacts {
            root: self.root.clone(),
            bound_profile: bound_profile.to_string(),
            allowed_keys: self.allowed_keys.clone(),
            secret_predicate,
            current_config: Value::Null,
            config_read,
            env_set,
            yaml_write,
            clock_ms: self.now_ms,
        }
    }
}

/// Live resources shared by every connection. Bundled to keep `serve` within the arity cap.
pub struct ServeExtras {
    pub turn: Option<TurnRuntime>,
    pub store: Arc<SessionStore>,
    pub approval: ApprovalHub,
    pub config_write: ConfigWriteService,
    // The host binds this to one profile's runtime; `None` is the fail-closed default.
    pub cron: Option<Arc<CronRuntime>>,
    // Durable session authority: opened once at boot from `authority`.
    pub authority: Option<AuthoritySpec>,
    // Durable delivery ledger: opened with recovery once at boot from `delivery`.
    pub delivery: Option<DeliverySpec>,
    // Single-writer config seams; `None` makes `config.set` fail closed.
    pub config_writer: Option<LiveConfigWriterBinding>,
    // Resolves `?profile=` into a bound home; `None` makes an explicit profile fail closed.
    pub profile_scope: Option<ProfileScope>,
    // Host-injected streaming/compaction seams; `None` keeps the classic non-streaming turn.
    pub turn_stream: Option<LiveTurnBinding>,
    // Host-bound wire helpers. Each `None` leaves its legacy path byte-for-byte unchanged.
    // The parent constructs all four in `main.rs` from the live host facts.
    pub ticket_gate: Option<TicketGate>,
    pub dashboard_rest: Option<DashboardRest>,
    pub skill_injector: Option<SkillInjector>,
    pub slash_runtime: Option<SlashRuntime>,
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
        authority: authority_spec,
        delivery: delivery_spec,
        config_writer,
        profile_scope,
        turn_stream,
        ticket_gate,
        dashboard_rest,
        skill_injector,
        slash_runtime,
    } = extras;

    // TicketGate and DashboardRest own boxed seams and are not `Clone`; share them across
    // connections rather than duplicating an authority. The two turn seams clone cheaply.
    let ticket_gate = ticket_gate.map(Arc::new);
    let dashboard_rest = dashboard_rest.map(Arc::new);

    // Open the authority exactly once. A missing path (or a failed open) leaves it unbound so
    // replay and turn fences refuse rather than inventing a generation.
    let authority = authority_spec.and_then(|spec| {
        let facts = AuthorityFacts {
            now_ms: spec.now_ms,
        };
        match SessionAuthority::open(&spec.path, &facts) {
            Ok(authority) => {
                if !spec.profile.trim().is_empty() {
                    for session_id in &spec.sessions {
                        if let Err(error) = authority.register(session_id, &spec.profile, &facts) {
                            tracing::debug!(%error, "session authority seed refused");
                        }
                    }
                }
                Some(Arc::new(authority))
            }
            Err(error) => {
                tracing::debug!(%error, "session authority unavailable; fences fail closed");
                None
            }
        }
    });

    // Open the ledger with a boot recovery sweep exactly once. An absent path skips obligations
    // silently; a failed open leaves the ledger unbound rather than fabricating a delivery.
    let (ledger, delivery_binding, now_ms) = match delivery_spec {
        Some(spec) => {
            let now = spec.facts.now_ms;
            match DeliveryLedger::open_with_recovery(&spec.path, &spec.facts) {
                Ok((ledger, report)) => {
                    tracing::debug!(
                        requeued = report.requeued,
                        adopted = report.adopted,
                        abandoned = report.abandoned,
                        left = report.left,
                        "delivery ledger recovered",
                    );
                    (Some(Arc::new(ledger)), Some(spec.binding), now)
                }
                Err(error) => {
                    tracing::debug!(%error, "delivery ledger unavailable; obligations skipped");
                    (None, None, now)
                }
            }
        }
        None => (None, None, 0),
    };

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
            authority: authority.clone(),
            ledger: ledger.clone(),
            delivery: delivery_binding.clone(),
            config_writer: config_writer.clone(),
            profile_scope: profile_scope.clone(),
            turn_stream: turn_stream.clone(),
            ticket_gate: ticket_gate.clone(),
            dashboard_rest: dashboard_rest.clone(),
            skill_injector: skill_injector.clone(),
            slash_runtime: slash_runtime.clone(),
            now_ms,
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

// The one replay + serialization path shared by the normal event writer and the streaming sink.
// Only event *params* are replayed; owner stamps and payload order are whatever the pure wire
// core built, never a second locally rendered shape.
fn record_replay_params(ring: &ReplayRing, wire: &Value) {
    if let Some(params) = wire.get("params") {
        if let Some(session_id) = params
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|sid| !sid.is_empty())
        {
            record_replay_event(ring, session_id, params.clone());
        }
    }
}

fn event_wire_text(wire: &Value) -> String {
    serde_json::to_string(wire)
        .unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"method\":\"event\",\"params\":{}}".to_string())
}

async fn write_event(
    socket: &mut Writer,
    event: crate::gateway_events::GatewayEvent,
    ring: &ReplayRing,
) -> io::Result<()> {
    let wire = event.to_wire();
    record_replay_params(ring, &wire);
    socket
        .write_all(&server_text_frame(&event_wire_text(&wire)))
        .await
}

// Synchronous sibling of `write_event` for the turn's EventSink: the canonical frame is already
// built by `gateway_events` (via `StreamBridge`), so it shares replay recording, text rendering,
// `server_text_frame` and the connection's single writer channel.
fn write_event_sync(socket: &Writer, wire: &Value, ring: &ReplayRing) -> io::Result<()> {
    record_replay_params(ring, wire);
    socket.send_frame(server_text_frame(&event_wire_text(wire)))
}

async fn write_rpc(socket: &mut Writer, id: &Value, result: Value) -> io::Result<()> {
    let wire = serde_json::to_string(&success_envelope(id, result))
        .unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"serialization failed\"}}".to_string());
    socket.write_all(&server_text_frame(&wire)).await
}

// The single REST response writer, shared by the legacy paths and the host-bound dashboard
// surface. It renders exactly the head and body the inline writer used to emit. Both call
// sites are the plain-HTTP branch of `handle`, where the socket is still a `TcpStream`.
async fn write_http_response(socket: &mut TcpStream, status: u16, body: &Value) -> io::Result<()> {
    let body = serde_json::to_string(body)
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
    socket.shutdown().await
}

/// `session.create` / `session.list` backed by the real JSON session store.
async fn handle_session_method(
    socket: &mut Writer,
    request: &GatewayRpcRequest,
    store: &SessionStore,
    fences: &LiveFences,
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
            ensure_authority_row(
                fences.authority.as_deref(),
                &id,
                &fences.bound_profile,
                fences.now_ms,
            );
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
            ensure_authority_row(
                fences.authority.as_deref(),
                &session_id,
                &fences.bound_profile,
                fences.now_ms,
            );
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
// Returns `true` when the method was handled.
// ---------------------------------------------------------------------------
// Authority fences. Every refusal uses a fixed code and a static message; neither a session id,
// a generation, a store error nor a profile name is ever echoed to the wire.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FenceRefusal {
    code: i32,
    message: &'static str,
}

const AUTHORITY_UNAVAILABLE: FenceRefusal = FenceRefusal {
    code: -32020,
    message: "session authority unavailable",
};
const AUTHORITY_STALE: FenceRefusal = FenceRefusal {
    code: -32021,
    message: "session generation or revision is stale",
};
const AUTHORITY_UNKNOWN: FenceRefusal = FenceRefusal {
    code: -32022,
    message: "session is unknown to this authority",
};
const AUTHORITY_FOREIGN: FenceRefusal = FenceRefusal {
    code: -32023,
    message: "session belongs to another profile",
};
const AUTHORITY_STORE: FenceRefusal = FenceRefusal {
    code: -32024,
    message: "session authority store refused the operation",
};
const AUTHORITY_UNBOUND: FenceRefusal = FenceRefusal {
    code: -32025,
    message: "no bound profile for this connection",
};

fn authority_error_refusal(error: &SessionAuthorityError) -> FenceRefusal {
    match error {
        SessionAuthorityError::CorruptStore
        | SessionAuthorityError::StoreRejected
        | SessionAuthorityError::ClockSkew => AUTHORITY_STORE,
        SessionAuthorityError::StaleGeneration
        | SessionAuthorityError::StaleRevision
        | SessionAuthorityError::InactiveSession => AUTHORITY_STALE,
        SessionAuthorityError::UnknownSession => AUTHORITY_UNKNOWN,
        SessionAuthorityError::ForeignProfile => AUTHORITY_FOREIGN,
    }
}

// Materialize a durable row for a session this listener just created or resumed. A foreign
// profile cannot take over an existing row; a failed registration leaves later fences refused.
fn ensure_authority_row(
    authority: Option<&SessionAuthority>,
    session_id: &str,
    profile: &str,
    now_ms: i64,
) {
    let Some(authority) = authority else {
        return;
    };
    if profile.trim().is_empty() {
        return;
    }
    let facts = AuthorityFacts { now_ms };
    if let Err(error) = authority.register(session_id, profile, &facts) {
        tracing::debug!(%error, "session authority row not registered");
    }
}

// A reconnect is admitted only by the durable row; absent backing is a typed refusal.
fn check_replay_fence(
    authority: Option<&SessionAuthority>,
    session_id: &str,
    generation: i64,
    revision: i64,
    profile: &str,
) -> Result<CheckVerdict, FenceRefusal> {
    if profile.trim().is_empty() {
        return Err(AUTHORITY_UNBOUND);
    }
    let Some(authority) = authority else {
        return Err(AUTHORITY_UNAVAILABLE);
    };
    authority
        .check(session_id, generation, revision, profile)
        .map_err(|error| authority_error_refusal(&error))
}

// Commit one turn boundary under the presented generation/revision. `settle_next` refuses a
// stale fence without a blind increment; a second commit with the same stamps is also refused.
fn commit_turn_fence(
    authority: Option<&SessionAuthority>,
    session_id: &str,
    generation: i64,
    revision: i64,
    profile: &str,
) -> Result<AuthorityView, FenceRefusal> {
    if profile.trim().is_empty() {
        return Err(AUTHORITY_UNBOUND);
    }
    let Some(authority) = authority else {
        return Err(AUTHORITY_UNAVAILABLE);
    };
    authority
        .settle_next(session_id, generation, revision, profile)
        .map_err(|error| authority_error_refusal(&error))
}

fn refusal_for_verdict(verdict: CheckVerdict) -> FenceRefusal {
    match verdict {
        CheckVerdict::Admitted(_) => AUTHORITY_UNAVAILABLE,
        CheckVerdict::Stale => AUTHORITY_STALE,
        CheckVerdict::Unknown => AUTHORITY_UNKNOWN,
        CheckVerdict::Foreign => AUTHORITY_FOREIGN,
    }
}

async fn write_fence_refusal(
    socket: &mut Writer,
    id: &Value,
    refusal: FenceRefusal,
) -> io::Result<()> {
    let error = error_envelope(id, refusal.code, refusal.message);
    let wire = serde_json::to_string(&error).unwrap_or_else(|_| {
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"serialization failed\"}}".to_string()
    });
    socket.write_all(&server_text_frame(&wire)).await
}

// Record one delivery obligation for a finalized reply. Recording is idempotent by the
// deterministic id, so a re-finalized reply cannot create a second row. With no ledger or no
// injected egress facts this is a silent no-op, never a fabricated obligation.
fn record_final_obligation(
    ledger: Option<&DeliveryLedger>,
    binding: Option<&DeliveryBinding>,
    session_id: &str,
    admission_id: &str,
    answer: &str,
    profile: &str,
    now_ms: i64,
) -> Result<Option<String>, &'static str> {
    let (ledger, binding) = match (ledger, binding) {
        (Some(ledger), Some(binding)) => (ledger, binding),
        _ => return Ok(None),
    };
    if binding.platform.trim().is_empty() || binding.chat_id.trim().is_empty() {
        return Ok(None);
    }
    let obligation = Obligation::new(
        session_id.to_string(),
        admission_id.to_string(),
        answer.to_string(),
        json!({ "kind": "message.complete", "status": "complete" }),
        binding.platform.clone(),
        binding.chat_id.clone(),
        binding.thread_id.clone(),
        profile.to_string(),
        now_ms,
    );
    ledger
        .record(&obligation)
        .map(Some)
        .map_err(|_| "delivery obligation was refused")
}

// Translate the batch-A `{"key": ..., "value": ...}` write body into the patch map the single
// writer consumes. Unsets have no representation there and fail closed. No value is ever copied
// into an error string.
fn apply_config_set(
    binding: &LiveConfigWriterBinding,
    body: &Value,
    profile: &str,
) -> Result<Value, String> {
    let key = body
        .get("key")
        .or_else(|| body.get("path"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if key.is_empty() {
        return Err("config write requires a non-empty key".to_string());
    }
    if body.get("remove").and_then(Value::as_bool) == Some(true)
        || body.get("unset").and_then(Value::as_bool) == Some(true)
    {
        return Err("config unset is not supported by the single writer".to_string());
    }
    let Some(value) = body.get("value").filter(|value| !value.is_null()) else {
        return Err("config write requires a value".to_string());
    };
    let mut patch_map = Map::new();
    let _ = patch_map.insert(key.to_string(), value.clone());
    let patch = Value::Object(patch_map);
    let outcome = config_apply_patch(&patch, &binding.facts(profile));
    match &outcome {
        ApplyOutcome::Applied { .. } | ApplyOutcome::NoOp { .. } => Ok(outcome.to_value()),
        ApplyOutcome::Refused(refusal) => Err(refusal.reason().to_string()),
        ApplyOutcome::Failed(failure) => Err(failure.reason().to_string()),
    }
}

async fn handle_events_since(
    socket: &mut Writer,
    request: &GatewayRpcRequest,
    ring: &ReplayRing,
    fences: &LiveFences,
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
    let generation = request
        .params
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let revision = request
        .params
        .get("revision")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    // An explicit name in the request may never widen the connection's bound scope.
    if let Some(requested) = request.params.get("profile").and_then(Value::as_str) {
        if !requested.trim().is_empty() && requested.trim() != fences.bound_profile.trim() {
            write_fence_refusal(socket, &request.id, AUTHORITY_FOREIGN).await?;
            return Ok(true);
        }
    }
    let verdict = match check_replay_fence(
        fences.authority.as_deref(),
        &session_id,
        generation,
        revision,
        &fences.bound_profile,
    ) {
        Ok(verdict) => verdict,
        Err(refusal) => {
            write_fence_refusal(socket, &request.id, refusal).await?;
            return Ok(true);
        }
    };
    if !matches!(&verdict, CheckVerdict::Admitted(_)) {
        write_fence_refusal(socket, &request.id, refusal_for_verdict(verdict)).await?;
        return Ok(true);
    }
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

// Build the turn's message vector. A bound skill injector appends exactly one canonical user
// row for this admission id before the turn starts; with no injector the original vector is
// returned byte-for-byte. Prior rows are never rewritten, so the cached prefix stays stable.
fn turn_messages(
    text: &str,
    injector: Option<&mut SkillInjector>,
    turn_id: &str,
    now_ms: i64,
) -> Vec<Message> {
    let messages = vec![
        Message::text("system", &system_prompt()),
        user_message(text),
    ];
    match injector {
        Some(injector) => apply_turn_injection(
            injector,
            messages,
            &SkillTurnFacts {
                turn_id: turn_id.to_string(),
                now_ms,
            },
        ),
        None => messages,
    }
}

// A slash executor's value is the only source of a slash answer. A string is used verbatim;
// any other non-null value is serialized. Empty/null output is not an answer, so the turn
// falls through to the LLM instead of fabricating one.
fn slash_output_text(output: &Value) -> Option<String> {
    match output {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::String(_) | Value::Null => None,
        other => serde_json::to_string(other).ok(),
    }
}

/// `command.dispatch` `{name,arg}` method name (also catalogued in `hermes_contracts`).
/// Mutating slash dispatch served here in `hermes_backend`, NOT in the deterministic
/// `hermes_contracts::rpc_dispatch` (`write_methods_remain_unimplemented`).
pub const METHOD_COMMAND_DISPATCH: &str = "command.dispatch";

/// Server-error code for `command.dispatch` with no backing slash runtime. Honest
/// no-backing refusal; `executed` is never claimed without a real `SlashRuntime::execute`.
const RPC_COMMAND_DISPATCH_NO_BACKING: i32 = -32000;

// `command.dispatch` `{name,arg}` -> bound `SlashRuntime`.
//
// Research-verified dispatch site: NOT `handle_session_method`. The live RPC loop
// dispatches on `rpc_batch_owner(&request.method)` -> `dispatch_d`/`dispatch_a`/
// `dispatch_b`/`dispatch_c`/`dispatch_e` -> `boot_dispatch`/`desktop_dispatch`/
// `dispatch_cron` -> `dispatch(&facts,&request)`. `command.dispatch` is in none of
// those tables, so this own-name arm runs first; `commands.catalog` is the separate
// read-only arm served by `gateway_boot` + `rpc_handlers_d::METHOD_COMMANDS_CATALOG`.
// `SlashRuntime` access: `fences.slash_runtime` (`Option<SlashRuntime>`, immutable,
// executor shared internally); bound profile: `fences.bound_profile`. `SlashFacts`
// is built from the bound profile (actor == bound profile; capabilities empty).
// Response shape: `success_envelope` `result(...)` / `error_envelope`.
//
// JSON-RPC param shape validation is local; no secret echo; no request `profile`
// is trusted (profile authority is `fences.bound_profile` vs `SlashRuntime::profile`).
fn command_dispatch_response(
    request: &GatewayRpcRequest,
    fences: &LiveFences,
) -> GatewayRpcResponse {
    let id = &request.id;
    let invalid_params = || error_envelope(id, JSONRPC_INVALID_PARAMS, "invalid_params");
    let Some(params) = request.params.as_object() else {
        return invalid_params();
    };
    let name = match params.get("name") {
        Some(Value::String(name)) => name.clone(),
        _ => return invalid_params(),
    };
    let arg = match params.get("arg") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(arg)) => arg.clone(),
        Some(_) => return invalid_params(),
    };
    // Honest no-backing refusal: `command.dispatch` never fabricates execution.
    let Some(runtime) = fences.slash_runtime.as_ref() else {
        return error_envelope(
            id,
            RPC_COMMAND_DISPATCH_NO_BACKING,
            "command.dispatch has no backing slash runtime",
        );
    };
    let facts = SlashFacts {
        capabilities: BTreeSet::new(),
        actor_profile: (!fences.bound_profile.trim().is_empty())
            .then(|| fences.bound_profile.clone()),
    };
    command_dispatch(runtime, id, &name, &arg, &facts)
}

// A bound slash runtime may answer a slash line itself. The parser/gate/executor are the wire
// helper's decision; this listener only recognises the leading slash and accepts an executed
// output. Refusals, failures and non-slash text never produce an answer here.
fn slash_turn_answer(runtime: Option<&SlashRuntime>, text: &str, profile: &str) -> Option<String> {
    if !text.trim_start().starts_with('/') {
        return None;
    }
    let runtime = runtime?;
    let facts = SlashFacts {
        actor_profile: (!profile.trim().is_empty()).then(|| profile.to_string()),
        ..SlashFacts::default()
    };
    match maybe_execute(runtime, text, &facts) {
        SlashResult::Executed { output } => slash_output_text(&output),
        _ => None,
    }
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
    fences: &mut LiveFences,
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
    let generation = request
        .params
        .get("generation")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let revision = request
        .params
        .get("revision")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if let Some(requested) = request.params.get("profile").and_then(Value::as_str) {
        if !requested.trim().is_empty() && requested.trim() != fences.bound_profile.trim() {
            write_fence_refusal(socket, &request.id, AUTHORITY_FOREIGN).await?;
            return Ok(true);
        }
    }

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

    // The shared flag is real in-flight data for `agent.status`; the guard clears it on every
    // exit path (typed refusal, turn error, successful completion).
    fences.agent_running.store(true, Ordering::Relaxed);
    let _running = RunningGuard(fences.agent_running.clone());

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
        "authority_epoch": generation,
        "execution_generation": generation,
        "revision": revision,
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

    // A bound slash runtime answers a slash line itself. A refusal or an executor failure
    // yields no answer, so the normal (LLM) turn still runs and nothing is fabricated.
    let slash_answer =
        slash_turn_answer(fences.slash_runtime.as_ref(), &text, &fences.bound_profile);

    // Bind the session for any synchronous tool sink that asks the viewer for consent during
    // this turn. The dedicated reader task keeps servicing the answer frame while we wait.
    approval.set_current_session(&session_id);

    // Tier 1 path. A host-bound seam selects live streaming with the real compaction engine;
    // with no seam (or no bound profile) the classic `run_turn` path below is byte-for-byte
    // unchanged. The fence is checked before any frame so a refused turn cannot stream a partial
    // answer to a client that will then be told the turn was stale.
    // A slash answer skips the LLM entirely, including the streaming path: the client still
    // receives the canonical events, but no model call and no invented delta is involved.
    let stream = if slash_answer.is_none()
        && streaming_turn_enabled(fences.turn_stream.as_ref(), &fences.bound_profile)
    {
        fences.turn_stream.as_ref()
    } else {
        None
    };
    if let Some(binding) = stream {
        let fence = match check_replay_fence(
            fences.authority.as_deref(),
            &session_id,
            generation,
            revision,
            &fences.bound_profile,
        ) {
            Ok(CheckVerdict::Admitted(_)) => None,
            Ok(verdict) => Some(refusal_for_verdict(verdict)),
            Err(refusal) => Some(refusal),
        };
        if let Some(refusal) = fence {
            write_fence_refusal(socket, &request.id, refusal).await?;
            return Ok(true);
        }

        // Every stamp comes from the injected binding or this request. No env/home/clock read.
        let mut ctx = EventContext {
            session_id: Some(session_id.clone()),
            seq: None,
            replay_epoch: binding
                .replay_epoch
                .clone()
                .or_else(|| Some("rust-gateway".to_string())),
            authority_epoch: Some(generation),
            execution_generation: None,
            admission_id: Some(admission_id.clone()),
        };
        if let Some(source) = binding.seq_source.as_ref() {
            ctx.seq = Some(source(&session_id));
        }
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

        let client = LlmClient::with_mode(&runtime.base_url, &runtime.api_key, runtime.api_mode)
            .map_err(|error| io::Error::other(format!("llm client: {error}")))?;
        let mut messages = turn_messages(
            &text,
            fences.skill_injector.as_mut(),
            &admission_id,
            fences.now_ms,
        );
        let first_seq = ctx.seq.map(|seq| seq.saturating_add(1)).unwrap_or(1);
        let config = StreamConfig {
            session_id: Some(session_id.clone()),
            profile: Some(fences.bound_profile.clone()),
            first_seq,
            byte_cap: binding.byte_cap.unwrap_or(usize::MAX),
            turn_id: None,
            replay_epoch: ctx.replay_epoch.clone(),
            admission_id: Some(admission_id.clone()),
        };
        // The bridge renders canonical frames; the sender publishes them through the existing
        // replay + writer path. `run_with_stream` owns deltas and the single terminal frame.
        // Reborrow the socket immutably so it is free again once the bridge is dropped.
        let writer: &Writer = &*socket;
        let sender =
            move |frame: Value| -> io::Result<()> { write_event_sync(writer, &frame, ring) };
        let mut bridge = StreamBridge::new(sender, || 0u128, config);
        let mut sink = BridgeSink {
            bridge: &mut bridge,
        };
        let mut transcript = TranscriptSink {
            text: String::new(),
        };
        let mut on_delta = |delta: &str| {
            let delta_ctx = EventContext::default();
            transcript.message_delta(&delta_ctx, delta);
        };
        // `run_with_stream`'s `ChatClient::complete_stream` RPITIT seam carries no `+ Send`, so
        // its future cannot be held across an `.await` in this spawned connection task. Re-enter
        // the multi-thread runtime on this worker with `block_in_place`: the dedicated reader and
        // writer tasks keep running on other workers, so approval answers and live frames still
        // flow while the model streams. No blocking proof or fabricated state is involved.
        let outcome = tokio::task::block_in_place(|| {
            // The engine owns non-Send boxed `dyn Fn` seams. Building it inside this
            // synchronous scope drops it before the fence-refusal `.await` below, so the
            // spawned connection future stays Send. `block_in_place` is safe here: the
            // gateway runs on a multi-thread runtime and already relies on it for the
            // stream call itself.
            let engine = build_compaction_engine(binding);
            tokio::runtime::Handle::current().block_on(crate::agent_loop::run_with_stream(
                &client,
                &runtime.model,
                &runtime.registry,
                &mut messages,
                runtime.max_turns,
                &engine,
                &mut sink,
                StreamOptions {
                    first_seq,
                    context: ctx.clone(),
                },
                &mut on_delta,
            ))
        })
        .map_err(|error| io::Error::other(format!("turn failed: {error}")))?;
        drop(on_delta);
        let refusal_seen = bridge.last_error();
        drop(bridge);
        if refusal_seen.is_some() {
            tracing::debug!(
                ?refusal_seen,
                "a stream frame was refused; no terminal frame fabricated"
            );
        }

        let answer = final_answer(&messages)
            .map(str::to_string)
            .unwrap_or(transcript.text);
        if valid_session_id(&session_id) {
            if let Err(error) = store.save(&session_id, &messages) {
                tracing::debug!(%error, "session transcript not persisted");
            }
        }
        if let Err(refusal) = commit_turn_fence(
            fences.authority.as_deref(),
            &session_id,
            generation,
            revision,
            &fences.bound_profile,
        ) {
            write_fence_refusal(socket, &request.id, refusal).await?;
            return Ok(true);
        }
        if let Err(reason) = record_final_obligation(
            fences.ledger.as_deref(),
            fences.delivery.as_ref(),
            &session_id,
            &admission_id,
            &answer,
            &fences.bound_profile,
            fences.now_ms,
        ) {
            tracing::debug!(%reason, "delivery obligation not recorded");
        }
        tracing::debug!(finish = ?outcome.finish_reason, "rust gateway streaming turn completed");
        return Ok(true);
    }

    // Run the real native turn, unless a bound slash runtime already answered the line. The
    // messages are still built (and any bound injector still applied once) before that choice.
    let mut messages = turn_messages(
        &text,
        fences.skill_injector.as_mut(),
        &admission_id,
        fences.now_ms,
    );
    let outcome = match slash_answer.as_ref() {
        Some(_) => None,
        None => {
            let client =
                LlmClient::with_mode(&runtime.base_url, &runtime.api_key, runtime.api_mode)
                    .map_err(|error| io::Error::other(format!("llm client: {error}")))?;
            Some(
                run_turn(
                    &client,
                    &runtime.model,
                    &runtime.registry,
                    &mut messages,
                    runtime.max_turns,
                )
                .await
                .map_err(|error| io::Error::other(format!("turn failed: {error}")))?,
            )
        }
    };
    let answer = slash_answer.unwrap_or_else(|| final_answer(&messages).unwrap_or("").to_string());
    if valid_session_id(&session_id) {
        if let Err(error) = store.save(&session_id, &messages) {
            tracing::debug!(%error, "session transcript not persisted");
        }
    }

    // The turn commits one durable boundary under the presented generation/revision. A stale or
    // foreign fence refuses here, before any final event or delivery obligation is emitted.
    if let Err(refusal) = commit_turn_fence(
        fences.authority.as_deref(),
        &session_id,
        generation,
        revision,
        &fences.bound_profile,
    ) {
        write_fence_refusal(socket, &request.id, refusal).await?;
        return Ok(true);
    }

    // Event sequence: session.info -> message.start -> message.delta -> message.complete.
    let mut ctx = EventContext {
        session_id: Some(session_id.clone()),
        seq: None,
        replay_epoch: Some("rust-gateway".to_string()),
        authority_epoch: Some(generation),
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
                text: Value::String(answer.clone()),
                status: Some(crate::gateway_events::TurnStatus::Complete),
                ..MessageCompletePayload::default()
            },
            None,
        ),
        ring,
    )
    .await?;

    // Finalization: record the delivery obligation once. Absent backing is a silent no-op.
    if let Err(reason) = record_final_obligation(
        fences.ledger.as_deref(),
        fences.delivery.as_ref(),
        &session_id,
        &admission_id,
        &answer,
        &fences.bound_profile,
        fences.now_ms,
    ) {
        tracing::debug!(%reason, "delivery obligation not recorded");
    }
    tracing::debug!(finish = ?outcome.as_ref().map(|outcome| &outcome.finish_reason), "rust gateway turn completed");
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
    } else if crate::rpc_handlers_e::METHOD_NAMES_E.contains(&method) {
        Some("e")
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
    agent: Option<AgentStatusFactsD>,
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
        // agent.status is backed by the real configured runtime and in-flight flag below. This
        // listener has no separate completion probe, so completion.status stays fail-closed.
        agent_status: agent,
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

// Redeem one upgrade through the host-bound ticket gate. With no gate bound this is a typed
// no-op, so the existing (unbound) upgrade path is untouched -- no ticket is inspected and no
// refusal is possible. `raw_subprotocol` is the whole Sec-WebSocket-Protocol header value;
// only the wire helper parses ticket tokens out of it.
fn admit_upgrade_gate(
    gate: Option<&TicketGate>,
    raw_subprotocol: Option<&str>,
    query_ticket: Option<&str>,
    profile: Option<&str>,
) -> Result<Option<String>, WireRefusal> {
    match gate {
        Some(gate) => admit_upgrade(gate, raw_subprotocol, query_ticket, profile).map(Some),
        None => Ok(None),
    }
}

// The host-bound dashboard REST surface answers exactly the write routes in its catalog.
// Reads and unlisted paths stay on the listener's existing REST decisions.
fn dashboard_rest_handles(method: &str, path: &str) -> bool {
    DashboardRest::route_defs()
        .iter()
        .any(|route| route.method == method && route.path == path)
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
        authority,
        ledger,
        delivery,
        config_writer,
        profile_scope,
        turn_stream,
        ticket_gate,
        dashboard_rest,
        skill_injector,
        slash_runtime,
        now_ms,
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

            // A bound dashboard REST surface owns every catalogued write route: its injected
            // auth decision and write seams decide the status/body. Reads and unlisted paths
            // keep the existing listener paths below, byte-for-byte when no surface is bound.
            if dashboard_rest_handles(&http_method, path) {
                if let Some(rest) = dashboard_rest.as_ref() {
                    let outcome =
                        rest.dispatch(&http_method, path, &parsed_body, &Value::Object(query_obj));
                    return write_http_response(&mut socket, outcome.status, &outcome.body).await;
                }
            }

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

        return write_http_response(&mut socket, status, &response_body).await;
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

    // Ticket admission belongs to the host-bound gate when one is present. The whole
    // Sec-WebSocket-Protocol value is passed through (the parsed request keeps only its first
    // token); the gate never lets a ticket value into a refusal or a log. With no gate bound
    // this is a typed no-op and the upgrade below is byte-for-byte unchanged.
    let raw = http_header(&head, "sec-websocket-protocol");
    let raw_subprotocol = (!raw.is_empty()).then_some(raw);
    let gate_profile = match admit_upgrade_gate(
        ticket_gate.as_deref(),
        raw_subprotocol,
        request.query.ticket.as_deref(),
        request.query.profile.as_deref(),
    ) {
        Ok(profile) => profile,
        Err(refusal) => {
            socket
                .write_all(rejection_response(&refusal.upgrade_reject()).as_bytes())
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

    // Resolve the already-parsed `?profile=` through the injected live scope. An explicit but
    // invalid, unknown or unscoped name is never downgraded to the launch profile: it stays
    // unbound, so every profile-scoped batch and both fences refuse. No scope bound at all means
    // an explicit name cannot be honoured, so it also stays unbound.
    let (bound_profile, bound_home) = match profile_scope.as_ref() {
        Some(scope) => {
            // A gate-admitted identity is authoritative for this connection. Resolve its home
            // through the same scope instead of silently borrowing the launch profile's home;
            // with no gate this is exactly the query-profile resolution above.
            let explicit = gate_profile
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .or_else(|| {
                    request
                        .query
                        .profile
                        .as_deref()
                        .filter(|name| !name.trim().is_empty())
                });
            match scope.resolve(explicit) {
                Ok(bound) => (
                    gate_profile
                        .clone()
                        .unwrap_or_else(|| bound.profile_id().to_string()),
                    Some(bound),
                ),
                Err(_) => (gate_profile.clone().unwrap_or_default(), None),
            }
        }
        None => (gate_profile.clone().unwrap_or_default(), None),
    };
    let mut fences = LiveFences {
        authority: authority.clone(),
        ledger: ledger.clone(),
        delivery: delivery.clone(),
        bound_profile: bound_profile.clone(),
        turn_stream,
        skill_injector,
        slash_runtime,
        agent_running: Arc::new(AtomicBool::new(false)),
        now_ms,
    };

    // Batch A reads the live config writer and the live session store. The store exposes ids
    // only, so display fields come from a matching injected REST row when one exists and use the
    // row's honest defaults otherwise. No session/profile write seam is wired here, so those
    // mutating methods fail closed.
    let config_writer_for_a = config_writer.clone();
    let config_for_a = bound_home.as_ref().and_then(|bound| {
        let binding = config_writer.as_ref()?;
        let text = (binding.config_read)(&bound.config_path()).ok()?;
        let node = hermes_config::yaml_scan::scan(&text).ok()?;
        Some(node.data.to_json())
    });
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
        config: config_for_a,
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
            let Some(binding) = config_writer_for_a.as_ref() else {
                return Err("config writer unavailable".to_string());
            };
            apply_config_set(binding, body, profile)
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
                    // A serverâ†'client request answer has no `method`, so it never parses as a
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
                    if handle_session_method(&mut socket, &request, store.as_ref(), &fences).await?
                    {
                        continue;
                    }
                    if handle_prompt_submit(
                        &mut socket,
                        &request,
                        turn.as_ref(),
                        store.as_ref(),
                        &replay,
                        &approval,
                        &mut fences,
                    )
                    .await?
                    {
                        continue;
                    }
                    if handle_events_since(&mut socket, &request, &replay, &fences).await? {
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
                    let response = if request.method == METHOD_COMMAND_DISPATCH {
                        // `command.dispatch` `{name,arg}` -> bound slash runtime; not a
                        // `rpc_batch_owner` member and not served in contracts.
                        command_dispatch_response(&request, &fences)
                    } else if batch == Some("d") {
                        // Build and drop D inside this await-free arm: its delegate trait objects
                        // are not Send, so the value must not live across a later `.await`.
                        let agent = Some(AgentStatusFactsD {
                            running: fences.agent_running.load(Ordering::Relaxed),
                            profile: bound_profile.clone(),
                            session_id: approval.current_session(),
                            state: if turn.is_some() {
                                "ready".to_string()
                            } else {
                                "unavailable".to_string()
                            },
                        });
                        let facts_d = build_facts_d(
                            &facts,
                            &boot_facts,
                            &desktop_facts,
                            &rest_facts,
                            &bound_profile,
                            agent,
                        );
                        dispatch_d(&facts_d, &request)
                    } else if batch == Some("a") {
                        dispatch_a(&facts_a, &request)
                    } else if batch == Some("b") {
                        dispatch_b(&facts_b, &request)
                    } else if batch == Some("c") {
                        dispatch_c(&facts_c, &request)
                    } else if batch == Some("e") {
                        // session.status / session.history / session.active are backed by the real
                        // session store and the in-flight flag. There is no title store, so the
                        // title stays an honest empty value; all write seams stay absent.
                        let requested = request
                            .params
                            .get("session_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let session = if valid_session_id(requested) {
                            requested.to_string()
                        } else {
                            approval.current_session()
                        };
                        let history = if session.is_empty() {
                            None
                        } else {
                            store.load(&session).ok().map(|messages| {
                                messages
                                    .iter()
                                    .enumerate()
                                    .map(|(index, message)| HistoryRowE {
                                        seq: index.saturating_add(1) as u64,
                                        role: message.role.clone(),
                                        text: message.text_content().to_string(),
                                    })
                                    .collect::<Vec<HistoryRowE>>()
                            })
                        };
                        let facts_e = RpcFactsE {
                            bound_profile: Some(bound_profile.clone()),
                            sessions: Some(SessionFactsE {
                                session_id: session.clone(),
                                history,
                                status: Some(SessionStatusE {
                                    session_id: session,
                                    state: if fences.agent_running.load(Ordering::Relaxed) {
                                        "running".to_string()
                                    } else {
                                        "idle".to_string()
                                    },
                                    title: String::new(),
                                }),
                                active: store.list().ok(),
                                ..SessionFactsE::default()
                            }),
                            ..RpcFactsE::default()
                        };
                        crate::rpc_handlers_e::dispatch_e(&facts_e, &request)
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
    use crate::agent_loop::CompactionEngine;
    use crate::gateway_cron_api::{
        CRON_DISABLED_CODE, CRON_PROFILE_REFUSED_CODE, CronRuntimeConfig,
    };
    use crate::gateway_delivery::ObligationState;
    use crate::gateway_tickets::TicketScope;
    use crate::gateway_transport::JSONRPC_METHOD_NOT_FOUND;
    use crate::live_control_socket::TicketStore;
    use crate::live_cron::CronStore;
    use crate::live_dashboard_rest::{AuthDecision, WriteSeam};
    use crate::live_skill_injector::ProfileScope as SkillProfileScope;
    use crate::live_slash_runtime::{CommandSpec, SlashError};
    use crate::live_ticket_gate::{TicketRefusal, mint_request};
    use crate::wire_gateway_bindings::{WireUpgradeRefusal, build_slash_runtime};
    use hermes_core::cron_store::{CronStorePaths, JobStore};
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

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
        assert_eq!(rpc_batch_owner("setup.status"), Some("e"));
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

    static NEXT_DB: AtomicU64 = AtomicU64::new(0);

    fn temp_db(tag: &str) -> PathBuf {
        let n = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "hermes-gateway-taskc-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("taskc.db")
    }

    fn cleanup(path: &Path) {
        if let Some(dir) = path.parent() {
            std::fs::remove_dir_all(dir).ok();
        }
    }

    fn seeded_authority(db: &Path, profile: &str) -> SessionAuthority {
        let facts = AuthorityFacts { now_ms: 1_000 };
        let authority = SessionAuthority::open(db, &facts).expect("open authority");
        authority
            .register("s1", profile, &facts)
            .expect("register session");
        authority
            .activate("s1", profile, &facts)
            .expect("activate session");
        authority
    }

    #[test]
    fn stale_generation_and_revision_are_refused_by_both_fences() {
        let db = temp_db("stale");
        let authority = seeded_authority(&db, "alice");
        assert_eq!(
            check_replay_fence(Some(&authority), "s1", 0, 0, "alice").expect("check"),
            CheckVerdict::Stale
        );
        assert_eq!(
            check_replay_fence(Some(&authority), "s1", 1, 1, "alice").expect("check"),
            CheckVerdict::Stale
        );
        assert_eq!(
            commit_turn_fence(Some(&authority), "s1", 0, 0, "alice")
                .unwrap_err()
                .code,
            AUTHORITY_STALE.code
        );
        assert_eq!(
            commit_turn_fence(Some(&authority), "s1", 1, 1, "alice")
                .unwrap_err()
                .code,
            AUTHORITY_STALE.code
        );
        assert_eq!(
            check_replay_fence(None, "s1", 1, 0, "alice")
                .unwrap_err()
                .code,
            AUTHORITY_UNAVAILABLE.code
        );
        assert_eq!(
            check_replay_fence(Some(&authority), "missing", 1, 0, "alice").expect("check"),
            CheckVerdict::Unknown
        );
        // A valid commit advances the revision exactly once; replaying the old stamp is stale.
        commit_turn_fence(Some(&authority), "s1", 1, 0, "alice").expect("commit");
        assert_eq!(
            check_replay_fence(Some(&authority), "s1", 1, 0, "alice").expect("check"),
            CheckVerdict::Stale
        );
        assert!(matches!(
            check_replay_fence(Some(&authority), "s1", 1, 1, "alice").expect("check"),
            CheckVerdict::Admitted(view) if view.generation == 1 && view.revision == 1
        ));
        cleanup(&db);
    }

    #[test]
    fn foreign_profile_is_refused_by_both_fences() {
        let db = temp_db("foreign");
        let authority = seeded_authority(&db, "alice");
        assert_eq!(
            check_replay_fence(Some(&authority), "s1", 1, 0, "bob").expect("check"),
            CheckVerdict::Foreign
        );
        assert_eq!(
            commit_turn_fence(Some(&authority), "s1", 1, 0, "bob")
                .unwrap_err()
                .code,
            AUTHORITY_FOREIGN.code
        );
        cleanup(&db);
    }

    #[test]
    fn obligation_is_recorded_once_and_absent_backing_records_nothing() {
        let db = temp_db("obligation");
        let ledger = DeliveryLedger::open(&db).expect("open ledger");
        let binding = DeliveryBinding {
            platform: "telegram".to_string(),
            chat_id: "c1".to_string(),
            thread_id: None,
        };
        let first = record_final_obligation(
            Some(&ledger),
            Some(&binding),
            "s1",
            "adm-1",
            "hello",
            "alice",
            1_000,
        )
        .expect("record")
        .expect("id");
        let second = record_final_obligation(
            Some(&ledger),
            Some(&binding),
            "s1",
            "adm-1",
            "hello",
            "alice",
            1_000,
        )
        .expect("re-record")
        .expect("id");
        assert_eq!(first, second);
        assert_eq!(
            ledger
                .obligation(&first, "alice")
                .expect("lookup")
                .expect("row")
                .state,
            ObligationState::Pending
        );
        let count = hermes_persistence::bridge::read_sql(
            &db,
            "SELECT COUNT(*) AS n FROM live_delivery_obligations",
        )
        .expect("count");
        assert_eq!(count[0]["n"].as_i64(), Some(1));
        assert!(
            record_final_obligation(Some(&ledger), None, "s1", "adm-2", "hello", "alice", 1_000,)
                .expect("no ledger binding")
                .is_none()
        );
        cleanup(&db);
    }

    fn config_binding(
        env_calls: Arc<Mutex<Vec<(String, String, String)>>>,
        yaml_calls: Arc<Mutex<usize>>,
        env_error: Option<String>,
    ) -> LiveConfigWriterBinding {
        LiveConfigWriterBinding {
            root: PathBuf::from("injected-home"),
            allowed_keys: vec!["MY_TOKEN".to_string()],
            now_ms: 42,
            config_read: Arc::new(|_| Ok("# keep me\nmodel: old\n".to_string())),
            yaml_write: Arc::new(move |_, _| {
                *yaml_calls.lock().expect("yaml lock") += 1;
                Ok(())
            }),
            env_set: Arc::new(move |name, value, profile| {
                env_calls.lock().expect("env lock").push((
                    name.to_string(),
                    value.to_string(),
                    profile.to_string(),
                ));
                match &env_error {
                    Some(error) => Err(error.clone()),
                    None => Ok(()),
                }
            }),
            secret_predicate: None,
        }
    }

    #[test]
    fn config_secret_routes_to_env_never_to_yaml() {
        let secret = "sk-OPAQUE-DO-NOT-ECHO-7731";
        let env_calls: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let yaml_calls = Arc::new(Mutex::new(0usize));
        let binding = config_binding(env_calls.clone(), yaml_calls.clone(), None);

        let result = apply_config_set(
            &binding,
            &json!({"key": "MY_TOKEN", "value": secret}),
            "alice",
        )
        .expect("secret write");
        assert_eq!(*yaml_calls.lock().expect("yaml"), 0);
        assert_eq!(
            env_calls.lock().expect("env").clone(),
            vec![(
                "MY_TOKEN".to_string(),
                secret.to_string(),
                "alice".to_string()
            )]
        );
        assert!(
            !serde_json::to_string(&result)
                .expect("json")
                .contains(secret)
        );
        // An unset has no single-writer representation and fails closed before any seam.
        assert!(
            apply_config_set(
                &binding,
                &json!({"key": "MY_TOKEN", "remove": true}),
                "alice",
            )
            .is_err()
        );
    }

    #[test]
    fn config_write_errors_never_echo_the_submitted_secret() {
        let secret = "sk-OPAQUE-DO-NOT-ECHO-7731";
        let env_calls: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let yaml_calls = Arc::new(Mutex::new(0usize));
        let binding = config_binding(
            env_calls,
            yaml_calls,
            Some(format!("failed to write {secret}")),
        );
        let error = apply_config_set(
            &binding,
            &json!({"key": "MY_TOKEN", "value": secret}),
            "alice",
        )
        .expect_err("env seam fails");
        assert!(!error.contains(secret), "error leaked a value: {error}");
        assert_eq!(error, "config write failed: secret .env write failed");
    }

    fn stream_config(first_seq: u64) -> StreamConfig {
        StreamConfig {
            session_id: Some("s1".to_string()),
            profile: Some("alice".to_string()),
            first_seq,
            byte_cap: 1024,
            turn_id: None,
            replay_epoch: Some("rust-gateway".to_string()),
            admission_id: Some("adm-1".to_string()),
        }
    }

    fn stream_thresholds() -> Thresholds {
        Thresholds::new(
            ThresholdFacts {
                model: "m".to_string(),
                provider: "openai".to_string(),
                model_thresholds: Vec::new(),
                default_threshold_percent: 0.5,
                context_length: 200_000,
                max_tokens: None,
                threshold_tokens_cap: None,
            },
            DEFAULT_PROTECT_LAST_N,
            2_000,
        )
    }

    #[test]
    fn streaming_path_is_selected_only_with_a_seam_and_a_bound_profile() {
        assert!(!streaming_turn_enabled(None, "alice"));
        assert!(!streaming_turn_enabled(
            Some(&LiveTurnBinding::default()),
            ""
        ));
        assert!(!streaming_turn_enabled(
            Some(&LiveTurnBinding::default()),
            "   "
        ));
        assert!(streaming_turn_enabled(
            Some(&LiveTurnBinding::default()),
            "alice"
        ));
    }

    #[test]
    fn bridge_sink_emits_ordered_deltas_and_exactly_one_complete() {
        let frames = Arc::new(Mutex::new(Vec::new()));
        let captured = frames.clone();
        let sender = move |frame: Value| -> io::Result<()> {
            captured.lock().expect("frames").push(frame);
            Ok(())
        };
        let mut bridge = StreamBridge::new(sender, || 0u128, stream_config(3));
        {
            let mut sink = BridgeSink {
                bridge: &mut bridge,
            };
            let ctx = EventContext::new("s1");
            sink.message_delta(&ctx, "Hel");
            sink.message_delta(&ctx, "lo");
            sink.message_delta(&ctx, "");
            sink.message_complete(&ctx, "Hello");
            sink.message_complete(&ctx, "again");
        }
        let frames = frames.lock().expect("frames");
        let kinds: Vec<&str> = frames
            .iter()
            .map(|frame| frame["params"]["type"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(
            kinds,
            vec!["message.delta", "message.delta", "message.complete"]
        );
        let seqs: Vec<u64> = frames
            .iter()
            .map(|frame| frame["params"]["seq"].as_u64().unwrap_or(0))
            .collect();
        assert_eq!(seqs, vec![3, 4, 5]);
        assert_eq!(frames[2]["params"]["payload"]["text"], "Hello");
        assert!(
            frames
                .iter()
                .all(|frame| frame["params"]["session_id"] == "s1")
        );
        assert!(bridge.is_finished());
    }

    #[test]
    fn bridge_sink_never_fabricates_a_complete_after_a_send_failure() {
        let mut bridge = StreamBridge::new(
            |_frame: Value| -> io::Result<()> { Err(io::Error::other("closed")) },
            || 0u128,
            stream_config(1),
        );
        {
            let mut sink = BridgeSink {
                bridge: &mut bridge,
            };
            let ctx = EventContext::new("s1");
            sink.message_delta(&ctx, "partial");
            sink.message_complete(&ctx, "partial");
        }
        assert!(!bridge.is_finished());
        assert!(bridge.last_error().is_some());
    }

    #[test]
    fn default_turn_path_keeps_the_fail_closed_engine() {
        let engine = build_compaction_engine(&LiveTurnBinding::default());
        // The inert default has no summarizer, but the pure trigger core floors the
        // threshold at the documented MINIMUM_CONTEXT_LENGTH (64k).
        assert_eq!(engine.threshold_tokens(), 64_000);
        assert!(!engine.should_compress(1_000_000));
        let messages = vec![
            json!({"role": "system", "content": "SYS"}),
            json!({"role": "user", "content": "hi"}),
        ];
        assert!(engine.compress(messages, "auto", 1_000_000, None).is_none());
    }

    #[test]
    fn real_engine_selection_without_an_llm_stays_fail_closed() {
        let no_llm = LiveTurnBinding {
            token_counter: Some(Arc::new(|messages: &[Value]| messages.len())),
            thresholds: Some(stream_thresholds()),
            ..LiveTurnBinding::default()
        };
        let engine = build_compaction_engine(&no_llm);
        assert!(!engine.should_compress(1_000_000));

        let with_llm = LiveTurnBinding {
            compaction_llm: Some(Arc::new(|_| Ok("summary".to_string()))),
            token_counter: Some(Arc::new(|messages: &[Value]| messages.len())),
            thresholds: Some(stream_thresholds()),
            ..LiveTurnBinding::default()
        };
        let engine = build_compaction_engine(&with_llm);
        assert!(engine.should_compress(1_000_000));
        assert!(!engine.should_compress(1_000));
    }

    // --- Wire-helper call sites -------------------------------------------

    fn ticket_gate_facts() -> crate::gateway_control::ControlFacts {
        crate::gateway_control::ControlFacts {
            ticket_served_profiles: vec!["default".to_string()],
            ticket_profile_id: "default".to_string(),
            ticket_purpose: "interactive".to_string(),
            ticket_subject: "uid:501".to_string(),
            ticket_scope: "host".to_string(),
            ticket_scope_present: true,
            ticket_capacity_available: true,
            ..crate::gateway_control::ControlFacts::default()
        }
    }

    fn bound_gate(ticket: &str) -> TicketGate {
        let store = Arc::new(TicketStore::new(8));
        mint_request(&store, ticket, &ticket_gate_facts(), 1000.0).expect("mint");
        crate::wire_gateway_bindings::build_ticket_gate(
            store,
            vec!["default".to_string()],
            TicketScope::Host,
            "interactive",
            1001.0,
        )
    }

    #[test]
    fn upgrade_gate_bound_vs_unbound() {
        const TICKET: &str = "hgt-server-1-use";
        let protocol = format!("hermes-gateway-v1, hermes-gateway-ticket.{TICKET}");
        // Unbound: no ticket is inspected, no refusal possible.
        assert_eq!(
            admit_upgrade_gate(None, Some(&protocol), None, None).expect("unbound no-op"),
            None
        );
        let gate = bound_gate(TICKET);
        // Bound: the gate returns the admitted profile (never the ticket).
        assert_eq!(
            admit_upgrade_gate(Some(&gate), Some(&protocol), None, None)
                .expect("admitted")
                .as_deref(),
            Some("default")
        );
        // The grant is one-use: the replay refuses.
        assert!(admit_upgrade_gate(Some(&gate), Some(&protocol), None, None).is_err());
    }

    #[test]
    fn ticket_refusal_shape_is_payload_free() {
        const SECRET: &str = "sk-SERVER-TICKET-DO-NOT-ECHO";
        let gate = bound_gate("hgt-server-shape");
        let refusal = admit_upgrade_gate(Some(&gate), None, Some(SECRET), None)
            .expect_err("unknown ticket refused");
        assert_eq!(refusal.ticket_refusal(), Some(TicketRefusal::Unknown));
        let reject = refusal.upgrade_reject();
        // The mapper stays credential-free: the closed class is an invalid protocol header.
        assert_eq!(
            reject,
            crate::gateway_transport::UpgradeReject::InvalidHeader("sec-websocket-protocol")
        );
        let _ = WireUpgradeRefusal::InvalidHeader.as_str();
        let rendered = format!(
            "{:?} {} {} {} {}",
            refusal,
            refusal,
            refusal.as_str(),
            refusal.message(),
            rejection_response(&reject)
        );
        assert!(
            !rendered.contains(SECRET),
            "refusal leaked a ticket: {rendered}"
        );
    }

    #[test]
    fn dashboard_route_delegates_only_catalog_writes() {
        let allow: AuthDecision = Box::new(|_| true);
        let seam: WriteSeam = Box::new(|body: &Value, profile: &str| {
            Ok(json!({"ok": true, "profile": profile, "model": body["config"]["model"]}))
        });
        let rest = Arc::new(crate::wire_gateway_bindings::build_dashboard_rest(
            allow,
            "default",
            Some(seam),
            None,
            None,
            None,
        ));

        // Delegated write: the seam's value is returned verbatim (minus secret masking).
        assert!(dashboard_rest_handles("PUT", "/api/config"));
        let outcome = rest.dispatch(
            "PUT",
            "/api/config",
            &json!({"config": {"model": "gpt"}}),
            &json!({}),
        );
        assert_eq!(outcome.status, 200);
        assert_eq!(outcome.body["model"], json!("gpt"));
        // A read route is not owned by the dashboard surface.
        assert!(!dashboard_rest_handles("GET", "/api/config"));
        assert!(!dashboard_rest_handles("PUT", "/api/unknown"));
    }

    #[test]
    fn skill_injection_is_applied_once_via_the_turn_builder() {
        let catalog = json!([{
            "name": "deploy",
            "source": "official",
            "body": "DEPLOY BODY SERVER",
            "home": "/homes/server",
            "keywords": ["deploy"],
            "frontmatter": {
                "has_fence": true,
                "name": "deploy",
                "dir_name": "deploy",
                "description": "Do one useful thing.",
                "required_fields_present": true,
                "has_tags": true
            },
            "path": {"skill_root": "/homes/server/skills/deploy", "relative_path": "SKILL.md"},
            "activation": {"platform": "win32"}
        }]);
        let mut injector = crate::wire_gateway_bindings::build_skill_injector(
            catalog,
            SkillProfileScope {
                profile: "default".to_string(),
                home: "/homes/server".to_string(),
                project: String::new(),
            },
            Vec::new(),
        );
        let first = turn_messages(
            "please deploy now",
            Some(&mut injector),
            "adm-server-1",
            100,
        );
        assert_eq!(first.len(), 3);
        assert!(first[2].text_content().contains("DEPLOY BODY SERVER"));
        // A replay with the same turn id appends nothing: the injected count stays at one.
        let replay = turn_messages(
            "please deploy now",
            Some(&mut injector),
            "adm-server-1",
            100,
        );
        // On a replay with the same turn id `apply` appends nothing: replay equals the base.
        assert_eq!(replay.len(), 2);
        assert_eq!(injector.injected_count(), 1);
        // Unbound builder leaves the original vector untouched.
        let plain = turn_messages("hello", None, "adm-server-2", 100);
        assert_eq!(plain.len(), 2);
    }

    #[test]
    fn slash_answer_skips_the_llm_only_on_executor_success() {
        let mut registry = std::collections::BTreeMap::new();
        registry.insert("echo".to_string(), CommandSpec::any());
        let runtime = build_slash_runtime("default", registry, |name, _args, _profile| {
            if name == "echo" {
                Ok(json!({"ok": true}))
            } else {
                Err(SlashError::ExecutorFailed)
            }
        });
        // Executed -> verbatim string/JSON answer, so the caller may skip the model.
        assert_eq!(
            slash_turn_answer(Some(&runtime), "/echo hi", "default"),
            Some(json!({"ok": true}).to_string())
        );
        // Refusal (unknown) / failure yield no answer, so the LLM turn still runs.
        assert_eq!(
            slash_turn_answer(Some(&runtime), "/missing", "default"),
            None
        );
        // An unbound runtime and a non-slash line are ignored.
        assert_eq!(slash_turn_answer(None, "/echo hi", "default"), None);
        assert_eq!(
            slash_turn_answer(Some(&runtime), "plain text", "default"),
            None
        );
    }

    #[test]
    fn wire_errors_never_echo_secrets() {
        const SECRET: &str = "sk-SERVER-DASH-SECRET";
        let allow: AuthDecision = Box::new(|_| true);
        let rest = crate::wire_gateway_bindings::build_dashboard_rest(
            allow, "default", None, None, None, None,
        );
        let outcome = rest.dispatch(
            "PUT",
            "/api/config",
            &json!({"config": {"api_key": SECRET}}),
            &json!({}),
        );
        assert_eq!(outcome.status, 403);
        let text = serde_json::to_string(&outcome.body).unwrap_or_default();
        assert!(
            !text.contains(SECRET),
            "dashboard error leaked a secret: {text}"
        );
    }
}
