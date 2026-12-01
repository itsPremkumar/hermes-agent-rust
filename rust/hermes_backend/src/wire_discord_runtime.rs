// Discord runtime: the host-owned thread that makes `live_discord_client` actually
// run. It owns a `LiveDiscordClient` on a dedicated OS thread, drives `run_gateway`
// on a dedicated current-thread tokio runtime, and maps genuine DISPATCH frames
// through `DiscordAdapter`/`PlatformAdapter::handle` into an injected ingress seam.
//
// Invariants inherited from `gateway/AGENTS.md` "Profile scope" and the three
// sibling modules this file bridges:
// - Every fact is injected. No env var, home derivation, config file, secret store,
//   profile global or ambient clock is read here. `bound_profile` is an already-bound
//   owner stamp; the adapter config must carry the same stamp or start is refused.
// - No secret is stored. The token closure is proved reachable once at `start`
//   (the returned String is dropped immediately) and handed to the client, which
//   calls it per IDENTIFY/RESUME/REST write. `WireError` is a closed set of static
//   sentences: no URL, token, profile, event or raw identifier is ever rendered.
// - The client (`Box<dyn Fn>` seams, `Rc`) is neither `Send` nor `Sync`, so it is
//   constructed INSIDE the worker thread from `Send + Sync` Arc seams. The caller
//   only ever holds cloneable, bound closures and a stop flag.
// - No fabricated events. Only a raw frame that `parse_frame` classifies as
//   `GatewayFrame::Dispatch` with a non-empty event name is normalized and handed
//   to the adapter. Malformed, heartbeat, ack, reconnect and all other opcodes are
//   ignored; they never reach ingress.
// - Fail closed. Blank profile, mismatched adapter profile, missing bot id, blank
//   REST base, zero handshake key, non-`ws://` URL or an unbound token refuse
//   `start` before a thread or a runtime exists. A second `start` is refused.
// - Graceful stop is the injected `Arc<AtomicBool>` (also exposed via `stop()`),
//   observed on every loop turn; session id/sequence are persisted through the
//   injected closure when the thread unwinds.
//
// HOST WIRING (done by the parent, not here):
// * declare `pub mod wire_discord_runtime;` in `src/lib.rs`;
// * build `DiscordRuntimeConfig` from bound facts, `DiscordRuntimeFacts` with the
//   scoped token provider, the reqwest-backed HTTP closure, a monotonic clock, a
//   frame source, a `Discord::MESSAGE_CREATE`-to-facts normalizer, a turn/ingress
//   seam bound to `PlatformRouter::ingress` (or `run_turn`), a session-write
//   closure and an `Arc<AtomicBool>` stop flag;
// * `adapter_config` must be the same bound `DiscordConfig` used to register the
//   adapter in `PlatformRouter`;
// * the default `real_gateway_factory()` drives `LiveDiscordClient::run_gateway()`;
//   tests inject a pending factory so no socket is opened.
//
// E2E seam: this build cannot run cargo, so the parent compiles and wires. Until
// a host calls `start`, no branch opens a socket, reads ambient state or produces
// an event.

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::Value;
use tokio::runtime::Handle;

use crate::live_discord_adapter::{DiscordAdapter, DiscordConfig, DiscordError, DiscordTransport};
use crate::live_discord_client::{
    ClockFn, GatewayFrame, HttpFn, HttpRequest, HttpResponse, LiveDiscordClient,
    LiveDiscordConfig, ReconnectFacts, TokenFn, parse_frame,
};
use crate::live_platform_router::{AdapterIngress, PlatformAdapter};
use crate::wire_platform_clients::WireError;

// One frame poll per iteration. Bounded so a stopped worker is prompt and an
// idle worker cannot spin the CPU.
const FRAME_POLL_MS: u64 = 5;

// --------------------------------------------------------------------------- //
// Injected seams. All are Arc so `start(&self)` can clone them into the worker;
// all require Send + Sync because they cross the thread boundary.
// --------------------------------------------------------------------------- //

pub type TokenClosure = Arc<dyn Fn() -> Option<String> + Send + Sync>;
pub type HttpClosure =
    Arc<dyn Fn(&str, HttpRequest) -> Result<HttpResponse, DiscordError> + Send + Sync>;
pub type ClockClosure = Arc<dyn Fn() -> i64 + Send + Sync>;
// A raw Discord gateway payload. Only OP_DISPATCH values are forwarded.
pub type FrameClosure = Arc<dyn Fn() -> Option<Value> + Send + Sync>;
// Maps the `d` of a DISPATCH into the nested fact Value consumed by handle_event.
pub type NormalizeClosure = Arc<dyn Fn(&str, &Value) -> Value + Send + Sync>;
pub type IngressClosure = Arc<dyn Fn(AdapterIngress) + Send + Sync>;
pub type SessionClosure = Arc<dyn Fn(Option<String>, Option<i64>) + Send + Sync>;

// The gateway future is polled on the worker's dedicated runtime. It is
// deliberately not `Send`: the client owns `Box<dyn Fn>` seams and is `Rc`-bound.
pub type GatewayFuture = Pin<Box<dyn Future<Output = ()> + 'static>>;
pub type GatewayFactory = dyn Fn(Rc<LiveDiscordClient>, Handle) -> GatewayFuture + Send + Sync;

// --------------------------------------------------------------------------- //
// Injected config and facts
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordRuntimeConfig {
    pub ws_url: String,
    pub rest_base: String,
    pub intents: u64,
    // Host-supplied 16-byte nonce. Zero is refused, never silently replaced.
    pub handshake_key: [u8; 16],
    pub reconnect: ReconnectFacts,
    pub bound_profile: String,
    pub session_id: Option<String>,
    pub seq: Option<i64>,
}

impl DiscordRuntimeConfig {
    pub fn new(
        ws_url: impl Into<String>,
        rest_base: impl Into<String>,
        bound_profile: impl Into<String>,
    ) -> Self {
        Self {
            ws_url: ws_url.into(),
            rest_base: rest_base.into(),
            intents: 0,
            handshake_key: [0u8; 16],
            reconnect: ReconnectFacts::bounded(),
            bound_profile: bound_profile.into(),
            session_id: None,
            seq: None,
        }
    }
}

// No Default: every seam must be bound explicitly by the host.
pub struct DiscordRuntimeFacts {
    pub adapter_config: DiscordConfig,
    pub token: TokenClosure,
    pub http: HttpClosure,
    pub clock: ClockClosure,
    pub frame: FrameClosure,
    pub normalize: NormalizeClosure,
    pub ingress: IngressClosure,
    pub session: SessionClosure,
    pub stop: Arc<AtomicBool>,
    // None selects `real_gateway_factory()`. Tests inject a never-completing
    // future so the frame path can be exercised without a socket.
    pub gateway: Option<Arc<GatewayFactory>>,
}

// Production driver: run_gateway() on a dedicated tokio handle inside the worker.
// The result is intentionally discarded; session facts are read after the loop.
pub fn real_gateway_factory() -> Arc<GatewayFactory> {
    Arc::new(
        |client: Rc<LiveDiscordClient>, _handle: Handle| -> GatewayFuture {
            Box::pin(async move {
                let _ = client.run_gateway().await;
            })
        },
    )
}

// --------------------------------------------------------------------------- //
// The runtime
// --------------------------------------------------------------------------- //

pub struct DiscordRuntime {
    config: DiscordRuntimeConfig,
    facts: DiscordRuntimeFacts,
    stop: Arc<AtomicBool>,
    started: AtomicBool,
}

impl DiscordRuntime {
    pub fn new(config: DiscordRuntimeConfig, facts: DiscordRuntimeFacts) -> Self {
        let stop = Arc::clone(&facts.stop);
        Self {
            config,
            facts,
            stop,
            started: AtomicBool::new(false),
        }
    }

    pub fn bound_profile(&self) -> &str {
        self.config.bound_profile.trim()
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    // Validate everything that can be checked without I/O, then hand the bound
    // seams to one worker. Refusals carry no token, URL or profile text.
    pub fn start(&self) -> Result<JoinHandle<()>, WireError> {
        let profile = self.config.bound_profile.trim();
        if profile.is_empty() {
            return Err(WireError::EmptyProfile);
        }
        if self.facts.adapter_config.profile.trim() != profile {
            return Err(WireError::TransportMismatch);
        }
        if self.facts.adapter_config.bot_id.trim().is_empty() {
            return Err(WireError::TransportRefused);
        }
        if self.config.rest_base.trim().is_empty() {
            return Err(WireError::TransportRefused);
        }
        if self.config.handshake_key == [0u8; 16] {
            return Err(WireError::TransportRefused);
        }
        if parse_frame_url_is_bad(&self.config.ws_url) {
            return Err(WireError::TransportRefused);
        }
        // Prove the scoped token is reachable once; the owned String is dropped
        // at the end of this expression and never stored or rendered.
        if !matches!(self.facts.token.as_ref()(), Some(value) if !value.trim().is_empty()) {
            return Err(WireError::TokenMissing);
        }
        if self.started.swap(true, Ordering::SeqCst) {
            return Err(WireError::TransportRefused);
        }

        let config = self.config.clone();
        let adapter_config = self.facts.adapter_config.clone();
        let token = Arc::clone(&self.facts.token);
        let http = Arc::clone(&self.facts.http);
        let clock = Arc::clone(&self.facts.clock);
        let frame = Arc::clone(&self.facts.frame);
        let normalize = Arc::clone(&self.facts.normalize);
        let ingress = Arc::clone(&self.facts.ingress);
        let session = Arc::clone(&self.facts.session);
        let stop = Arc::clone(&self.stop);
        let gateway = self
            .facts
            .gateway
            .clone()
            .unwrap_or_else(real_gateway_factory);

        let spawned = std::thread::Builder::new()
            .name("hermes-wire-discord".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(_) => return,
                };
                let dedicated = runtime.handle().clone();

                let token_fn: TokenFn = {
                    let token = Arc::clone(&token);
                    Box::new(move || token.as_ref()())
                };
                let http_fn: HttpFn = {
                    let http = Arc::clone(&http);
                    Box::new(move |value: &str, request: HttpRequest| {
                        http.as_ref()(value, request)
                    })
                };
                let clock_fn: ClockFn = {
                    let clock = Arc::clone(&clock);
                    Box::new(move || clock.as_ref()())
                };

                let live_config = LiveDiscordConfig {
                    ws_url: config.ws_url,
                    rest_base: config.rest_base,
                    intents: config.intents,
                    handshake_key: config.handshake_key,
                    reconnect: config.reconnect,
                };
                let client = Rc::new(LiveDiscordClient::new(
                    live_config,
                    token_fn,
                    http_fn,
                    clock_fn,
                    config.session_id,
                    config.seq,
                ));
                let transport: Rc<dyn DiscordTransport> = Rc::clone(&client);
                let adapter = DiscordAdapter::with_transport(adapter_config, transport);
                let mut gateway_future = gateway.as_ref()(Rc::clone(&client), dedicated.clone());

                dedicated.block_on(async {
                    loop {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        if let Some(raw) = frame.as_ref()() {
                            if let Ok(GatewayFrame::Dispatch { event, .. }) = parse_frame(&raw) {
                                if !event.trim().is_empty() {
                                    let data = raw.get("d").cloned().unwrap_or(Value::Null);
                                    let facts = normalize.as_ref()(&event, &data);
                                    let verdict = adapter.handle(&facts);
                                    ingress.as_ref()(verdict);
                                }
                            }
                        }
                        tokio::select! {
                            _ = &mut gateway_future => break,
                            _ = tokio::time::sleep(Duration::from_millis(FRAME_POLL_MS)) => {}
                        }
                    }
                });

                let (session_id, seq) = client.session_facts();
                session.as_ref()(session_id, seq);
            });

        match spawned {
            Ok(handle) => Ok(handle),
            Err(_) => {
                self.started.store(false, Ordering::SeqCst);
                Err(WireError::TransportRefused)
            }
        }
    }
}

// Pure URL gate; the target is discarded. Kept local so the caller cannot skip
// validation and so no parse error text escapes.
fn parse_frame_url_is_bad(url: &str) -> bool {
    crate::live_discord_client::parse_ws_url(url).is_err()
}

// --------------------------------------------------------------------------- //
// Tests: fake frames, fake HTTP, fake ingress. No socket, env, clock or profile.
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    const SECRET: &str = "sk-discord-runtime-secret-9f4c2a";

    struct Harness {
        facts: DiscordRuntimeFacts,
        ingress: Arc<Mutex<Vec<AdapterIngress>>>,
        normalized: Arc<AtomicUsize>,
        persisted: Arc<Mutex<Vec<(Option<String>, Option<i64>)>>>,
        frames: Arc<Mutex<VecDeque<Value>>>,
        token_ok: Arc<AtomicBool>,
        gateway_starts: Arc<AtomicUsize>,
    }

    impl Harness {
        fn new() -> Self {
            let ingress = Arc::new(Mutex::new(Vec::new()));
            let normalized = Arc::new(AtomicUsize::new(0));
            let persisted = Arc::new(Mutex::new(Vec::new()));
            let frames = Arc::new(Mutex::new(VecDeque::new()));
            let token_ok = Arc::new(AtomicBool::new(true));
            let gateway_starts = Arc::new(AtomicUsize::new(0));

            let seen = Arc::clone(&ingress);
            let ingress_closure: IngressClosure = Arc::new(move |verdict| {
                seen.lock().expect("ingress lock").push(verdict);
            });
            let counter = Arc::clone(&normalized);
            let normalize_closure: NormalizeClosure = Arc::new(move |_event, data| {
                counter.fetch_add(1, Ordering::Relaxed);
                let mut raw = base_event();
                if let Some(content) = data.get("content").and_then(Value::as_str) {
                    raw["content"] = json!(content);
                }
                if let Some(bot) = data.get("bot_id").and_then(Value::as_str) {
                    raw["bot_id"] = json!(bot);
                }
                raw
            });
            let writes = Arc::clone(&persisted);
            let session_closure: SessionClosure = Arc::new(move |session_id, seq| {
                writes
                    .lock()
                    .expect("session lock")
                    .push((session_id, seq));
            });
            let queue = Arc::clone(&frames);
            let frame_closure: FrameClosure = Arc::new(move || {
                queue.lock().expect("frame lock").pop_front()
            });
            let available = Arc::clone(&token_ok);
            let token_closure: TokenClosure = Arc::new(move || {
                if available.load(Ordering::Relaxed) {
                    Some(SECRET.to_string())
                } else {
                    None
                }
            });
            let started = Arc::clone(&gateway_starts);
            let gateway: Arc<GatewayFactory> = Arc::new(move |_client: Rc<LiveDiscordClient>, _| {
                started.fetch_add(1, Ordering::Relaxed);
                let future: GatewayFuture = Box::pin(std::future::pending::<()>());
                future
            });

            let mut adapter_config = DiscordConfig::new("bot-1", "default");
            adapter_config.allowed_guilds = vec!["g1".into()];
            adapter_config.allowed_channels = vec!["c1".into()];
            adapter_config.allowed_users = vec!["u1".into()];

            Self {
                facts: DiscordRuntimeFacts {
                    adapter_config,
                    token: token_closure,
                    http: Arc::new(|_, _| {
                        Ok(HttpResponse {
                            status: 200,
                            body: json!({}),
                        })
                    }),
                    clock: Arc::new(|| 0),
                    frame: frame_closure,
                    normalize: normalize_closure,
                    ingress: ingress_closure,
                    session: session_closure,
                    stop: Arc::new(AtomicBool::new(false)),
                    gateway: Some(gateway),
                },
                ingress,
                normalized,
                persisted,
                frames,
                token_ok,
                gateway_starts,
            }
        }

        fn push(&self, value: Value) {
            self.frames.lock().expect("frame lock").push_back(value);
        }
    }

    fn config() -> DiscordRuntimeConfig {
        let mut config = DiscordRuntimeConfig::new(
            "ws://127.0.0.1:1/gateway",
            "https://discord.invalid/api/v10",
            "default",
        );
        config.handshake_key = [7u8; 16];
        config.intents = 513;
        config.reconnect = ReconnectFacts {
            max_attempts: 1,
            base_delay_ms: 1,
            max_delay_ms: 1,
        };
        config
    }

    // The nested fact shape already admitted by `DiscordAdapter::handle_event`.
    fn base_event() -> Value {
        json!({
            "bot_id": "bot-1",
            "content": "<@bot-1> deploy now",
            "event": {
                "kind": "message", "message_id": "m1", "channel_id": "c1", "guild_id": "g1",
                "message_type": "default", "has_actor": true, "self_authored": false,
                "author_bot": false, "webhook": false, "dedup_seen": false, "emoji": "",
                "mentioned_self": true, "raw_mentioned_self": true, "mentioned_others": false,
                "in_bot_thread": false, "is_thread": false, "is_dm": false
            },
            "command": {
                "name": "", "option_name": "", "option_type": 1, "raw_value": "",
                "required": false, "autocomplete": false, "choice_values": [],
                "choice_labels": [], "channel_types": [], "resolved_channel_type": "",
                "has_min": false, "min_value": 0, "has_max": false, "max_value": 0,
                "has_min_length": false, "min_length": 0, "has_max_length": false,
                "max_length": 0, "authorized": true, "autocomplete_query": "",
                "skill_entries": [], "choice_limit": 25, "text_limit": 100
            },
            "identity": {
                "channel_id": "c1", "guild_id": "g1", "parent_id": "", "is_thread": false,
                "is_dm": false, "is_forum_parent": false, "reply_to_mode": "first",
                "reply_to": "", "reference_message_id": "", "reference_resolved_id": "",
                "metadata_thread_id": "", "auto_thread_enabled": false,
                "auto_thread_created": false, "auto_thread_failed": false,
                "created_thread_id": "", "content": "", "no_thread_channel": false,
                "free_response_channel": false, "free_response_auto_thread": false,
                "voice_linked": false, "is_reply_message": false
            },
            "auth": {
                "kind": "message", "actor_id": "u1", "bot_id": "", "author_bot": false,
                "webhook": false, "self_authored": false, "is_dm": false, "guild_id": "g1",
                "channel_id": "c1", "channel_known": false, "guild_known": false,
                "role_ids": [], "allowed_users": [], "allowed_roles": [],
                "allowed_channels": [], "ignored_channels": [], "channel_keys": [],
                "free_channels": [], "allow_all_users": true, "gateway_allow_all_users": false,
                "allow_bots": "none", "pairing_approved": false,
                "dm_role_auth_guild": false, "guild_member_role_ids": [],
                "require_mention": true, "mentioned_self": true, "raw_mentioned_self": true,
                "mentioned_others": false, "bot_tag_continuation": false, "in_bot_thread": false,
                "bots_require_inline_mention": true, "ignore_no_mention": true,
                "role_authorized": false
            },
            "shape": {
                "content": "", "max_message_length": 4096, "embed_title": "",
                "embed_description": "", "component_label": "", "select_placeholder": "",
                "select_options": [], "button_label_limit": 80, "select_field_limit": 100,
                "select_placeholder_limit": 150, "embed_title_limit": 256, "has_embed": false,
                "has_components": false, "allow_everyone": false, "allow_roles": false,
                "allow_users": false, "allow_replied_user": false
            },
            "media": {
                "content_type": "text/plain", "is_voice_message": false,
                "has_duration_waveform": false, "size_bytes": 128, "max_bytes": 0,
                "has_attachment": false, "voice_active": false, "voice_channel_id": ""
            },
            "dedup": {
                "message_id": "m1", "seen_at_ms": null, "now_ms": 1_000_000,
                "ttl_ms": 300_000, "cache_size": 2000, "order": [], "claim": true,
                "auto_thread_starter_id": ""
            },
            "profile": {
                "chat_id": "c1", "guild_id": "g1", "channel_id": "c1", "is_dm": false,
                "chat_known": false, "guild_known": false, "profile_bound": false,
                "is_secondary": false, "multiplex_active": false, "scope_bound": false,
                "transport_profile": "", "runtime_profile": "", "route_profile": "",
                "served_profiles": [], "bot_owner_profile": "", "delivery_profile_override": "",
                "delivery_adapter_present": false, "allow_all_users": false,
                "allowed_users": [], "allowed_roles": []
            }
        })
    }

    fn wait_for(mut predicate: impl FnMut() -> bool) {
        for _ in 0..400 {
            if predicate() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("condition was not met before the test deadline");
    }

    #[test]
    fn start_stops_gracefully_and_persists_injected_session_facts() {
        let harness = Harness::new();
        let mut config = config();
        config.session_id = Some("sess-9".into());
        config.seq = Some(12);
        let runtime = DiscordRuntime::new(config, harness.facts);

        let handle = runtime.start().expect("runtime starts");
        runtime.stop();
        handle.join().expect("worker thread joins");

        assert_eq!(harness.gateway_starts.load(Ordering::Relaxed), 1);
        assert_eq!(runtime.bound_profile(), "default");
        let writes = harness.persisted.lock().expect("session lock");
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0], (Some("sess-9".to_string()), Some(12)));
    }

    #[test]
    fn dispatch_is_mapped_once_and_other_opcodes_are_ignored() {
        let harness = Harness::new();
        harness.push(json!({
            "op": 0, "s": 1, "t": "MESSAGE_CREATE",
            "d": { "content": "<@bot-1> deploy now", "id": "m1" }
        }));
        harness.push(json!({ "op": 11, "d": null }));
        let runtime = DiscordRuntime::new(config(), harness.facts);

        let handle = runtime.start().expect("runtime starts");
        wait_for(|| harness.ingress.lock().expect("ingress lock").len() >= 1);
        runtime.stop();
        handle.join().expect("worker thread joins");

        let seen = harness.ingress.lock().expect("ingress lock");
        assert_eq!(seen.len(), 1);
        match &seen[0] {
            AdapterIngress::Admitted { admission, routed } => {
                assert_eq!(admission.text, "deploy now");
                assert_eq!(admission.profile, "default");
                assert_eq!(admission.chat_id, "c1");
                assert!(!routed);
            }
            other => panic!("expected admitted ingress, got {other:?}"),
        }
        assert_eq!(harness.normalized.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn token_missing_refuses_before_a_worker_exists() {
        let harness = Harness::new();
        harness.token_ok.store(false, Ordering::Relaxed);
        let runtime = DiscordRuntime::new(config(), harness.facts);

        assert_eq!(runtime.start().err(), Some(WireError::TokenMissing));
        assert_eq!(harness.gateway_starts.load(Ordering::Relaxed), 0);
        assert!(harness.ingress.lock().expect("ingress lock").is_empty());
    }

    #[test]
    fn malformed_config_refuses_closed() {
        let mut bad = config();
        bad.bound_profile = "  ".into();
        let harness = Harness::new();
        assert_eq!(
            DiscordRuntime::new(bad, harness.facts).start().err(),
            Some(WireError::EmptyProfile)
        );

        let mut bad = config();
        bad.ws_url = "wss://gateway.invalid".into();
        let harness = Harness::new();
        assert_eq!(
            DiscordRuntime::new(bad, harness.facts).start().err(),
            Some(WireError::TransportRefused)
        );

        let mut bad = config();
        bad.handshake_key = [0u8; 16];
        let harness = Harness::new();
        assert_eq!(
            DiscordRuntime::new(bad, harness.facts).start().err(),
            Some(WireError::TransportRefused)
        );

        let harness = Harness::new();
        let mut mismatched = harness.facts.adapter_config.clone();
        mismatched.profile = "other".into();
        let mut facts = harness.facts;
        facts.adapter_config = mismatched;
        assert_eq!(
            DiscordRuntime::new(config(), facts).start().err(),
            Some(WireError::TransportMismatch)
        );
    }

    #[test]
    fn secret_never_appears_in_a_refusal() {
        let harness = Harness::new();
        let mut bad = config();
        bad.rest_base = " ".into();
        let runtime = DiscordRuntime::new(bad, harness.facts);
        let error = runtime.start().err().expect("blank REST base refuses");
        for rendered in [
            error.as_str().to_string(),
            error.message().to_string(),
            error.to_string(),
            format!("{error:?}"),
        ] {
            assert!(!rendered.contains(SECRET));
            assert!(!rendered.contains("discord.invalid"));
        }

        let harness = Harness::new();
        harness.push(json!({
            "op": 0, "s": 2, "t": "MESSAGE_CREATE",
            "d": { "content": SECRET, "bot_id": "other-bot" }
        }));
        let runtime = DiscordRuntime::new(config(), harness.facts);
        let handle = runtime.start().expect("runtime starts");
        wait_for(|| harness.ingress.lock().expect("ingress lock").len() >= 1);
        runtime.stop();
        handle.join().expect("worker thread joins");

        let seen = harness.ingress.lock().expect("ingress lock");
        assert_eq!(seen.len(), 1);
        assert!(matches!(seen[0], AdapterIngress::Refused(_)));
        assert!(!format!("{:?}", seen[0]).contains(SECRET));
    }
}
