// Live Matrix sync runtime for the Rust native gateway.
//
// This module is the real, long-poll driver that OWNS a `LiveMatrixClient` and a
// `MatrixAdapter` for the lifetime of one sync loop. Each cycle calls
// `client.sync(since, timeout)`, hands every joined-room timeline event to the
// injected ingress closure through the adapter's `PlatformAdapter::handle`, and
// persists the server-supplied `next_batch` through the injected since-store only
// after the whole batch was handed to ingress. A refused page advances neither
// the in-memory cursor nor the durable one.
//
// All facts are injected: homeserver URL, a profile-bound token provider, a clock,
// a sleep, a stop flag, cursor load/save closures and a bound HTTP seam factory.
// Nothing here reads an env var, a config file, a home directory, a process table
// or a live clock. Errors are the closed `WireError` vocabulary of static
// sentences; no variant carries a token, room id, message body, profile name or
// homeserver URL.
//
// `LiveMatrixClient` and `MatrixAdapter` are `!Send` (they own `Rc`/`Cell`/
// `RefCell` state). Following `wire_platform_clients::spawn_poll_loops`, the
// non-Send client and adapter are constructed INSIDE the spawned worker from
// injected `Send` facts and never leave that thread; the caller only samples
// `WireError` refusals before the spawn and joins the handle afterwards.
//
// E2E seam: the parent declares `pub mod wire_matrix_runtime;` in `src/lib.rs`,
// builds `MatrixRuntimeFacts` inside the owning profile's bound scope and calls
// `start` with the router's ingress seam. Until then this module is inert: no
// branch constructs it, opens a socket or reads ambient state.

#![deny(warnings)]

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use crate::live_matrix_adapter::{MatrixAdapter, MatrixConfig, MatrixError, MatrixTransport};
use crate::live_matrix_client::{
    LiveMatrixClient, LiveMatrixConfig, MatrixHttp, MatrixRequest, MatrixResponse, TokenProvider,
};
use crate::live_platform_router::{AdapterDispatch, AdapterIngress, PlatformAdapter, RoutedReply};
use crate::wire_platform_clients::WireError;

// --------------------------------------------------------------------------- //
// Injected seams. Every closure is `Send + Sync`; the non-Send client and
// adapter are built from these facts on the thread that drives the loop.
// --------------------------------------------------------------------------- //

pub type RuntimeToken = Arc<dyn Fn() -> Option<String> + Send + Sync>;
pub type HttpFactory = Arc<dyn Fn() -> Box<dyn MatrixHttp + Send> + Send + Sync>;
pub type CursorLoad = Arc<dyn Fn() -> Result<String, WireError> + Send + Sync>;
pub type CursorSave = Arc<dyn Fn(&str) -> Result<(), WireError> + Send + Sync>;
pub type ClockSeam = Arc<dyn Fn() -> u64 + Send + Sync>;
pub type SleepSeam = Arc<dyn Fn(u64) + Send + Sync>;

pub struct MatrixRuntimeFacts {
    pub homeserver_url: String,
    pub bound_profile: String,
    pub sync_timeout_ms: u64,
    pub sleep_ms: u64,
    // 0 means unbounded; a positive value is a hard cycle ceiling.
    pub max_cycles: u64,
    pub max_attempts: u8,
    pub retry_statuses: Vec<u16>,
    pub token: RuntimeToken,
    pub http_factory: HttpFactory,
    pub cursor_load: CursorLoad,
    pub cursor_save: CursorSave,
    // The adapter's own binding; a mismatch with `bound_profile` is a refusal.
    pub adapter_config: MatrixConfig,
    pub stop: Arc<AtomicBool>,
    pub clock: ClockSeam,
    pub sleep: SleepSeam,
}

// --------------------------------------------------------------------------- //
// Pure validators (no I/O, no ambient reads; values are compared only)
// --------------------------------------------------------------------------- //

fn valid_token(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

fn valid_cursor(value: &str) -> bool {
    !value.chars().any(|ch| ch.is_control() || ch.is_whitespace())
}

fn valid_homeserver(url: &str) -> bool {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return false;
    }
    let rest = &url[url.find("://").map_or(url.len(), |i| i + 3)..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    !authority.is_empty()
        && !authority.contains('@')
        && !url.contains('?')
        && !url.contains('#')
        && authority
            .chars()
            .all(|ch| !ch.is_control() && !ch.is_whitespace())
}

// --------------------------------------------------------------------------- //
// Boxed seam adapter: the only way a `dyn MatrixHttp` satisfies `LiveMatrixClient`.
// --------------------------------------------------------------------------- //

struct BoxedHttp(Box<dyn MatrixHttp + Send>);

impl MatrixHttp for BoxedHttp {
    fn send(&self, token: &str, request: MatrixRequest) -> Result<MatrixResponse, MatrixError> {
        self.0.send(token, request)
    }
}

// Build the non-Send pair on the calling (worker) thread from Send facts only.
fn build_parts(
    facts: &MatrixRuntimeFacts,
) -> Result<(Rc<LiveMatrixClient<BoxedHttp>>, MatrixAdapter), WireError> {
    let provider: TokenProvider = {
        let token = Arc::clone(&facts.token);
        Rc::new(move || token.as_ref()())
    };
    let http = BoxedHttp((facts.http_factory.as_ref())());
    let mut config = LiveMatrixConfig::default();
    config.homeserver_url = facts.homeserver_url.clone();
    config.max_sync_timeout_ms = facts.sync_timeout_ms;
    config.max_attempts = facts.max_attempts;
    config.retry_statuses = facts.retry_statuses.clone();
    let client = Rc::new(
        LiveMatrixClient::new(config, provider, http).map_err(|_| WireError::TransportRefused)?,
    );
    let mut adapter_config = facts.adapter_config.clone();
    adapter_config.homeserver_url = facts.homeserver_url.clone();
    adapter_config.profile = facts.bound_profile.clone();
    let transport: Rc<dyn MatrixTransport> = Rc::clone(&client);
    let adapter = MatrixAdapter::with_transport(adapter_config, transport);
    Ok((client, adapter))
}

// --------------------------------------------------------------------------- //
// The runtime
// --------------------------------------------------------------------------- //

pub struct MatrixRuntime {
    facts: MatrixRuntimeFacts,
}

impl MatrixRuntime {
    pub fn new(facts: MatrixRuntimeFacts) -> Self {
        Self { facts }
    }

    pub fn facts_mut(&mut self) -> &mut MatrixRuntimeFacts {
        &mut self.facts
    }

    // Validate every fail-closed gate on the caller thread BEFORE a worker or a
    // transport exists, then spawn the loop that owns the client and adapter.
    pub fn start<F>(&self, ingress: F) -> Result<JoinHandle<()>, WireError>
    where
        F: Fn(AdapterIngress) + Send + Sync + 'static,
    {
        let profile = self.facts.bound_profile.trim();
        if profile.is_empty() {
            return Err(WireError::EmptyProfile);
        }
        if self.facts.adapter_config.profile.trim() != profile {
            return Err(WireError::TransportMismatch);
        }
        match self.facts.token.as_ref()() {
            Some(ref value) if valid_token(value) => {}
            _ => return Err(WireError::TokenMissing),
        }
        if !valid_homeserver(&self.facts.homeserver_url) {
            return Err(WireError::TransportRefused);
        }
        let since = (self.facts.cursor_load.as_ref())()?;
        if !valid_cursor(&since) {
            return Err(WireError::TransportRefused);
        }
        if self.facts.sync_timeout_ms == 0 {
            return Err(WireError::TransportRefused);
        }

        let ingress: Arc<dyn Fn(AdapterIngress) + Send + Sync> = Arc::new(ingress);
        let facts = Arc::clone(&self.facts);
        let handle = std::thread::Builder::new()
            .name("hermes-matrix-sync".to_string())
            .spawn(move || {
                let (client, adapter) = match build_parts(facts.as_ref()) {
                    Ok(parts) => parts,
                    Err(_) => return,
                };
                let mut cursor = since;
                let mut cycles = 0u64;
                let cap = facts.max_cycles;
                while !facts.stop.load(Ordering::Relaxed) && (cap == 0 || cycles < cap) {
                    facts.clock.as_ref()();
                    match client.sync(&cursor, facts.sync_timeout_ms) {
                        Ok(batch) => {
                            for room in &batch.joined_rooms {
                                for event in &room.timeline_events {
                                    let verdict = <MatrixAdapter as PlatformAdapter>::handle(
                                        &adapter, event,
                                    );
                                    ingress.as_ref()(verdict);
                                }
                            }
                            // Durably advance only after every event reached ingress.
                            if (facts.cursor_save.as_ref())(&batch.next_batch).is_ok() {
                                cursor = batch.next_batch;
                            }
                        }
                        Err(_) => {
                            // A refused page produces no ingress and no cursor write.
                        }
                    }
                    cycles = cycles.saturating_add(1);
                    facts.sleep.as_ref()(facts.sleep_ms);
                }
            })
            .map_err(|_| WireError::TransportRefused)?;
        Ok(handle)
    }

    // One-shot egress through the adapter's normalized seam. The transport is
    // built from the same injected facts; no socket opens until deliver sends.
    pub fn dispatch_reply(&self, reply: &RoutedReply) -> Result<AdapterDispatch, WireError> {
        let profile = self.facts.bound_profile.trim();
        if profile.is_empty() {
            return Err(WireError::EmptyProfile);
        }
        if reply.profile.trim() != profile || self.facts.adapter_config.profile.trim() != profile {
            return Err(WireError::TransportMismatch);
        }
        match self.facts.token.as_ref()() {
            Some(ref value) if valid_token(value) => {}
            _ => return Err(WireError::TokenMissing),
        }
        if !valid_homeserver(&self.facts.homeserver_url) {
            return Err(WireError::TransportRefused);
        }
        let (_client, adapter) = build_parts(&self.facts)?;
        Ok(<MatrixAdapter as PlatformAdapter>::deliver(&adapter, reply))
    }
}

// --------------------------------------------------------------------------- //
// Tests: a scripted, in-memory HTTP seam. No socket, clock, env, config file or
// profile home is touched.
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    const HS: &str = "https://matrix.example.test";
    const TOKEN: &str = "tok-secret-xyz";
    const PROFILE: &str = "default";
    const ROOM: &str = "!room:example.test";
    const BOT: &str = "@hermes:example.test";
    const ALICE: &str = "@alice:example.test";

    #[derive(Debug, Clone)]
    enum Reply {
        Respond(MatrixResponse),
        Fail,
    }

    #[derive(Debug, Clone)]
    struct Recorded {
        token: String,
        url: String,
        query: Vec<(String, String)>,
    }

    #[derive(Clone)]
    struct FakeHttp {
        calls: Arc<Mutex<Vec<Recorded>>>,
        script: Arc<Mutex<VecDeque<Reply>>>,
        fallback: Reply,
    }

    impl FakeHttp {
        fn new(fallback: Reply) -> Self {
            Self {
                calls: Arc::new(Mutex::new(Vec::new())),
                script: Arc::new(Mutex::new(VecDeque::new())),
                fallback,
            }
        }

        fn push(&self, value: Value) {
            let body = serde_json::to_vec(&value).unwrap_or_default();
            self.script
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push_back(Reply::Respond(MatrixResponse {
                    status: 200,
                    body,
                }));
        }

        fn calls_snapshot(&self) -> Vec<Recorded> {
            self.calls
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .clone()
        }
    }

    impl MatrixHttp for FakeHttp {
        fn send(&self, token: &str, request: MatrixRequest) -> Result<MatrixResponse, MatrixError> {
            self.calls
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(Recorded {
                    token: token.to_string(),
                    url: request.url.clone(),
                    query: request.query.clone(),
                });
            let reply = self
                .script
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .pop_front()
                .unwrap_or_else(|| self.fallback.clone());
            match reply {
                Reply::Respond(response) => Ok(response),
                Reply::Fail => Err(MatrixError::TransportRefused),
            }
        }
    }

    struct Harness {
        runtime: MatrixRuntime,
        fake: FakeHttp,
        saves: Arc<Mutex<Vec<String>>>,
        seen: Arc<Mutex<Vec<AdapterIngress>>>,
        stop: Arc<AtomicBool>,
        factory_calls: Arc<AtomicUsize>,
        cursor_result: Arc<Mutex<Result<String, WireError>>>,
        token_result: Arc<Mutex<Option<String>>>,
    }

    impl Harness {
        fn new() -> Self {
            let fake = FakeHttp::new(Reply::Fail);
            let factory_calls = Arc::new(AtomicUsize::new(0));
            let http_factory: HttpFactory = {
                let http = fake.clone();
                let count = Arc::clone(&factory_calls);
                Arc::new(move || {
                    count.fetch_add(1, Ordering::Relaxed);
                    Box::new(http.clone()) as Box<dyn MatrixHttp + Send>
                })
            };
            let token_result = Arc::new(Mutex::new(Some(TOKEN.to_string())));
            let token: RuntimeToken = {
                let result = Arc::clone(&token_result);
                Arc::new(move || {
                    result
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .clone()
                })
            };
            let cursor_result = Arc::new(Mutex::new(Ok(String::new())));
            let cursor_load: CursorLoad = {
                let result = Arc::clone(&cursor_result);
                Arc::new(move || {
                    result
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .clone()
                })
            };
            let saves = Arc::new(Mutex::new(Vec::new()));
            let cursor_save: CursorSave = {
                let log = Arc::clone(&saves);
                Arc::new(move |cursor: &str| {
                    log.lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .push(cursor.to_string());
                    Ok(())
                })
            };
            let stop = Arc::new(AtomicBool::new(false));
            let seen = Arc::new(Mutex::new(Vec::new()));
            let clock: ClockSeam = Arc::new(|| 1u64);
            let sleep: SleepSeam = Arc::new(|_millis: u64| {});
            let mut adapter_config = MatrixConfig::default();
            adapter_config.homeserver_url = HS.to_string();
            adapter_config.bot_user_id = BOT.to_string();
            adapter_config.profile = PROFILE.to_string();
            adapter_config.served_profiles = vec![PROFILE.to_string()];
            adapter_config.first_party = true;
            adapter_config.known_rooms = vec![ROOM.to_string()];
            adapter_config.allowed_users = vec![ALICE.to_string()];
            adapter_config.allow_all_users = false;
            let facts = MatrixRuntimeFacts {
                homeserver_url: HS.to_string(),
                bound_profile: PROFILE.to_string(),
                sync_timeout_ms: 1000,
                sleep_ms: 0,
                max_cycles: 1,
                max_attempts: 1,
                retry_statuses: vec![503],
                token,
                http_factory,
                cursor_load,
                cursor_save,
                adapter_config,
                stop: Arc::clone(&stop),
                clock,
                sleep,
            };
            Self {
                runtime: MatrixRuntime::new(facts),
                fake,
                saves,
                seen,
                stop,
                factory_calls,
                cursor_result,
                token_result,
            }
        }

        fn start(&self) -> Result<JoinHandle<()>, WireError> {
            let seen = Arc::clone(&self.seen);
            self.runtime.start(move |ingress| {
                seen.lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(ingress);
            })
        }
    }

    fn text_event() -> Value {
        json!({
            "type": "m.room.message",
            "event_id": "$evt1",
            "room_id": ROOM,
            "sender": ALICE,
            "origin_server_ts": 1000,
            "content": {
                "msgtype": "m.text",
                "body": "@hermes:example.test please help",
                "m.mentions": {"user_ids": [BOT]}
            }
        })
    }

    fn query<'a>(request: &'a Recorded, key: &str) -> Option<&'a str> {
        request
            .query
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn one_sync_cycle_persists_cursor_once_and_feeds_ingress() {
        let harness = Harness::new();
        harness.fake.push(json!({
            "next_batch": "s1",
            "rooms": {"join": {ROOM: {"timeline": {"events": [text_event()]}}}}
        }));
        let handle = harness.start().expect("start");
        handle.join().expect("worker completes");
        assert_eq!(
            *harness.saves.lock().unwrap_or_else(|e| e.into_inner()),
            vec!["s1".to_string()]
        );
        let seen = harness.seen.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(seen.len(), 1);
        assert!(matches!(seen[0], AdapterIngress::Admitted { .. }));
        drop(seen);
        let calls = harness.fake.calls_snapshot();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].token, TOKEN);
        assert!(query(&calls[0], "since").is_none());
        assert_eq!(query(&calls[0], "timeout"), Some("1000"));
    }

    #[test]
    fn refused_page_advances_neither_cursor_nor_ingress() {
        let harness = Harness::new();
        let handle = harness.start().expect("start");
        handle.join().expect("worker completes");
        assert!(harness
            .saves
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty());
        assert!(harness
            .seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty());
        assert_eq!(harness.fake.calls_snapshot().len(), 1);
    }

    #[test]
    fn malformed_loaded_cursor_is_refused_before_spawn() {
        let mut harness = Harness::new();
        *harness
            .cursor_result
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Ok("s\u{1}0".to_string());
        assert_eq!(
            harness.runtime.start(|_| {}).err(),
            Some(WireError::TransportRefused)
        );
        assert_eq!(harness.factory_calls.load(Ordering::Relaxed), 0);
        assert!(harness.fake.calls_snapshot().is_empty());
    }

    #[test]
    fn token_missing_is_refused_before_spawn() {
        let mut harness = Harness::new();
        *harness.token_result.lock().unwrap_or_else(|e| e.into_inner()) = None;
        assert_eq!(
            harness.runtime.start(|_| {}).err(),
            Some(WireError::TokenMissing)
        );
        assert_eq!(harness.factory_calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn cross_profile_binding_is_refused_before_spawn() {
        let mut harness = Harness::new();
        harness.runtime.facts_mut().adapter_config.profile = "other".to_string();
        assert_eq!(
            harness.runtime.start(|_| {}).err(),
            Some(WireError::TransportMismatch)
        );
        assert_eq!(harness.factory_calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn stop_flag_prevents_any_sync() {
        let harness = Harness::new();
        harness.stop.store(true, Ordering::Relaxed);
        let handle = harness.start().expect("start");
        handle.join().expect("worker completes");
        assert!(harness.fake.calls_snapshot().is_empty());
        assert!(harness
            .saves
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty());
    }

    #[test]
    fn errors_never_echo_secrets_profiles_or_urls() {
        let mut harness = Harness::new();
        harness.runtime.facts_mut().homeserver_url = format!("https://{TOKEN}.invalid");
        let error = harness
            .runtime
            .start(|_| {})
            .expect_err("an invalid homeserver refuses the start");
        for rendered in [
            error.as_str().to_string(),
            error.message().to_string(),
            error.to_string(),
            format!("{error:?}"),
        ] {
            assert!(!rendered.contains(TOKEN));
            assert!(!rendered.contains(PROFILE));
            assert!(!rendered.contains("https://"));
        }
    }

    #[test]
    fn dispatch_reply_goes_through_the_adapter() {
        let harness = Harness::new();
        harness.fake.push(json!({"event_id": "$e"}));
        let reply = RoutedReply {
            platform: "matrix".to_string(),
            chat_id: ROOM.to_string(),
            thread_id: String::new(),
            reply_to: String::new(),
            text: "hello".to_string(),
            profile: PROFILE.to_string(),
        };
        let result = harness.runtime.dispatch_reply(&reply).expect("dispatch");
        assert!(matches!(result, AdapterDispatch::Sent { sent: 1 }));
        let calls = harness.fake.calls_snapshot();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].token, TOKEN);
        assert!(calls[0].url.contains("/send/m.room.message/"));
    }
}
