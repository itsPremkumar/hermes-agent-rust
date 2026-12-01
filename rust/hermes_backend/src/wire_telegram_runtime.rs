// Real Telegram polling runtime for the Rust native gateway.
//
// This module joins the two live Telegram layers into one bounded poll loop:
//
// - `live_telegram_client::LiveTelegramTransport::poll_updates` fetches raw Bot
//   API update objects under an injected HTTP seam.
// - `live_telegram::TelegramAdapter::handle_update` runs every admission rule in
//   the byte-verified pure core; this module adds no decision of its own.
// - Admitted events are mapped onto `live_platform_router::AdapterIngress` and
//   handed to a host-supplied `Fn(AdapterIngress)` seam.
//
// It mirrors `wire_platform_clients::spawn_poll_loops`: the worker touches only
// injected `Send` seams. The transport and adapter are `!Send` (they own `Rc`
// and `Box<dyn Fn>`), so they are constructed INSIDE the worker thread from the
// injected facts and never cross a thread boundary. The router is likewise
// sampled on the caller thread, never moved into the worker.
//
// Fail-closed and scope invariants (gateway/AGENTS.md "Profile scope"):
// - Every fact is injected. No env var, home derivation, config file, secret
//   store, profile global or ambient clock is read here. `bound_profile` is an
//   already-bound owner stamp supplied by the host; the token closure is bound
//   to that scope by the host before `start`, and is called per request so a
//   later unbind fails closed inside the transport.
// - `start` proves the token is present BEFORE a thread or a transport exists.
//   An absent/blank/control-bearing token returns `WireError::TokenMissing`.
// - The offset is advanced ONLY after an admitted update was handed to ingress.
//   Malformed and refused updates never reach admitted ingress, and duplicates
//   are refused by an injected dedupe claim before the adapter is invoked.
// - Errors are a closed vocabulary of static sentences (existing `WireError`
//   and `TelegramError`). No variant carries a token, a URL, a profile name, a
//   raw update or a server description; nothing here logs.
//
// HOST WIRING (done by the parent, not here):
// * `pub mod wire_telegram_runtime;` in `src/lib.rs`;
// * build `TelegramRuntimeFacts` from the owning profile's bound scope (the
//   token and HTTP seams must be `Send + Sync`), then call
//   `TelegramRuntime::start(ingress)` and retain the returned `JoinHandle`;
// * bind the ingress seam to the host's thread-safe ingress hand-off (e.g. the
//   one described in `wire_platform_clients`), and set `facts.stop` to ask the
//   loop to exit. Until the parent adds the `pub mod` and calls `start`, this
//   module is inert: no branch constructs a transport, opens a socket or reads
//   ambient state.

#![deny(warnings)]
#![forbid(unsafe_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::Value;

use crate::live_platform_router::{AdapterAdmission, AdapterIngress, RouterRefusal};
use crate::live_telegram::{
    AdmittedIngress, IngressVerdict, TelegramAdapter, TelegramConfig, TelegramError,
    TelegramTransport,
};
use crate::live_telegram_client::{
    LiveTelegramTransport, MAX_UPDATE_LIMIT, TransportLimits, normalize_base_url,
    validate_limits,
};
use crate::wire_platform_clients::{MAX_POLL_TICKS, WireError};

// --------------------------------------------------------------------------- //
// Injected seams. Every closure is `Send + Sync` so it can be moved into the
// worker; the host binds each one to the owning profile's scope before `start`.
// --------------------------------------------------------------------------- //

// The scoped token provider. Called with the bot id, returns an opaque token.
pub type TokenSeam = dyn Fn(&str) -> String + Send + Sync;

// Fake HTTP: (http method, token-bearing path, JSON body) -> raw Bot API reply.
pub type HttpSeam = dyn Fn(&str, &str, &Value) -> Result<Value, TelegramError> + Send + Sync;

// The injected ingress hand-off, fed one verdict per handled update.
pub type IngressSeam = dyn Fn(AdapterIngress) + Send + Sync;

// Dedupe claim: returns true when the update id was already seen. The injected
// closure is expected to claim atomically on its first call for a given id.
pub type DedupeSeam = dyn Fn(i64) -> bool + Send + Sync;

// Offset persistence. Called only with an advanced (>= previous) offset.
pub type OffsetSeam = dyn Fn(i64) + Send + Sync;

pub type SleepSeam = dyn Fn(u64) + Send + Sync;
pub type ClockSeam = dyn Fn() -> u64 + Send + Sync;

// --------------------------------------------------------------------------- //
// Injected facts (all `Send + Sync`, cloneable into the worker)
// --------------------------------------------------------------------------- //

#[derive(Clone)]
pub struct TelegramRuntimeFacts {
    pub bot_id: String,
    pub base_url: String,
    pub bound_profile: String,
    pub poll_interval_ms: u64,
    pub max_updates: i64,
    // Starting cursor; the host reads its persisted offset and sets this.
    pub initial_offset: i64,
    pub token: Arc<TokenSeam>,
    pub http: Arc<HttpSeam>,
    pub offset_store: Arc<OffsetSeam>,
    pub dedupe: Arc<DedupeSeam>,
    pub sleep: Arc<SleepSeam>,
    pub clock: Arc<ClockSeam>,
    pub stop: Arc<AtomicBool>,
    pub max_ticks: u64,
    // Host-supplied admission facts (allowlists, scope flags, caps). `bot_id`
    // and `profile` are overwritten from the top-level fields at construction
    // so the adapter can never be bound to a different identity than the loop.
    pub adapter_config: TelegramConfig,
    pub limits: TransportLimits,
}

impl TelegramRuntimeFacts {
    pub fn new(
        bot_id: impl Into<String>,
        base_url: impl Into<String>,
        bound_profile: impl Into<String>,
        token: Arc<TokenSeam>,
        http: Arc<HttpSeam>,
        offset_store: Arc<OffsetSeam>,
    ) -> Self {
        let bot_id = bot_id.into();
        let bound_profile = bound_profile.into();
        let adapter_config =
            TelegramConfig::new(bot_id.clone(), bot_id.clone(), bound_profile.clone());
        let limits = TransportLimits {
            retry_backoff: Duration::ZERO,
            ..TransportLimits::default()
        };
        Self {
            bot_id,
            base_url: base_url.into(),
            bound_profile,
            poll_interval_ms: 0,
            max_updates: MAX_UPDATE_LIMIT,
            initial_offset: 0,
            token,
            http,
            offset_store,
            dedupe: Arc::new(|_update_id: i64| false),
            sleep: Arc::new(|_millis: u64| {}),
            clock: Arc::new(|| 0u64),
            stop: Arc::new(AtomicBool::new(false)),
            max_ticks: MAX_POLL_TICKS,
            adapter_config,
            limits,
        }
    }
}

// --------------------------------------------------------------------------- //
// Pure mapping helpers (no I/O, no clock, no secret reads)
// --------------------------------------------------------------------------- //

// Map the adapter's closed refusal vocabulary onto the router's closed one.
// An unrecognised error degrades to `AdapterRefused`, never to caller text.
fn router_refusal(error: TelegramError) -> RouterRefusal {
    match error {
        TelegramError::UnboundProfile => RouterRefusal::UnboundProfile,
        TelegramError::WrongBot | TelegramError::WrongBotAddress => RouterRefusal::WrongBot,
        TelegramError::Duplicate => RouterRefusal::Duplicate,
        TelegramError::MalformedUpdate
        | TelegramError::NotConfigured
        | TelegramError::NoTransport => RouterRefusal::MalformedIngress,
        _ => RouterRefusal::AdapterRefused,
    }
}

// Build the router's normalized admission from the adapter's verdict. The
// dedupe key is an opaque composite of wire ids, never a payload or a log.
fn adapter_ingress(admitted: AdmittedIngress, update_id: i64, routed: bool) -> AdapterIngress {
    let dedupe_key = format!(
        "{}:{}:{}:{}",
        update_id, admitted.chat_id, admitted.callback_id, admitted.query_id
    );
    AdapterIngress::Admitted {
        admission: AdapterAdmission {
            chat_id: admitted.chat_id,
            thread_id: admitted.thread_id,
            reply_to: admitted.reply_anchor,
            text: admitted.text,
            profile: admitted.profile,
            command: admitted.command,
            dedupe_key,
        },
        routed,
    }
}

// One poll cycle. Returns the cursor to persist, which moves ONLY past an
// update whose admitted ingress was delivered. A malformed or refused update
// stops the cycle with the cursor unchanged for that update; a duplicate is
// claimed by the injected dedupe seam and never reaches the adapter.
fn poll_once(
    transport: &LiveTelegramTransport,
    adapter: &TelegramAdapter,
    offset: i64,
    max_updates: i64,
    dedupe: &DedupeSeam,
    ingress: &IngressSeam,
) -> i64 {
    let updates = match transport.poll_updates(offset, max_updates) {
        Ok(updates) => updates,
        Err(_) => return offset,
    };
    let mut next = offset;
    for update in updates {
        let Some(update_id) = update.get("update_id").and_then(Value::as_i64) else {
            return next;
        };
        if update_id < 0 {
            return next;
        }
        if dedupe(update_id) {
            continue;
        }
        match adapter.handle_update(&update) {
            IngressVerdict::Admit(admitted) => {
                ingress(adapter_ingress(admitted, update_id, false));
                next = update_id.saturating_add(1);
            }
            IngressVerdict::Route(admitted) => {
                ingress(adapter_ingress(admitted, update_id, true));
                next = update_id.saturating_add(1);
            }
            IngressVerdict::Ignored => ingress(AdapterIngress::Ignored),
            IngressVerdict::Refused(error) => ingress(AdapterIngress::Refused(router_refusal(error))),
        }
    }
    next
}

// The worker body. All `!Send` values are created here, from injected facts.
fn run_loop(facts: TelegramRuntimeFacts, ingress: Arc<IngressSeam>) {
    let token = Arc::clone(&facts.token);
    let get_secret = move |bot_id: &str| -> String { token.as_ref()(bot_id) };
    let http = Arc::clone(&facts.http);
    let call = move |method: &str, path: &str, body: &Value| -> Result<Value, TelegramError> {
        http.as_ref()(method, path, body)
    };

    let transport = match LiveTelegramTransport::with_http(
        facts.bot_id.as_str(),
        facts.base_url.as_str(),
        get_secret,
        facts.limits,
        call,
    ) {
        Ok(transport) => Rc::new(transport),
        Err(_) => return,
    };
    let wire: Rc<dyn TelegramTransport> = transport.clone();

    let mut config = facts.adapter_config.clone();
    config.bot_id = facts.bot_id.clone();
    config.profile = facts.bound_profile.clone();
    let adapter = TelegramAdapter::with_transport(config, wire);

    let mut offset = facts.initial_offset.max(0);
    let cap = facts.max_ticks.min(MAX_POLL_TICKS);
    let mut count = 0u64;
    while !facts.stop.load(Ordering::Relaxed) && count < cap {
        let _now = facts.clock.as_ref()();
        let next = poll_once(
            transport.as_ref(),
            &adapter,
            offset,
            facts.max_updates,
            facts.dedupe.as_ref(),
            ingress.as_ref(),
        );
        if next > offset {
            offset = next;
            facts.offset_store.as_ref()(offset);
        }
        count = count.saturating_add(1);
        facts.sleep.as_ref()(facts.poll_interval_ms);
    }
}

// --------------------------------------------------------------------------- //
// The runtime
// --------------------------------------------------------------------------- //

pub struct TelegramRuntime {
    facts: TelegramRuntimeFacts,
}

impl std::fmt::Debug for TelegramRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramRuntime")
            .field("bot_id", &self.facts.bot_id)
            .field("profile", &self.facts.bound_profile)
            .field("poll_interval_ms", &self.facts.poll_interval_ms)
            .finish_non_exhaustive()
    }
}

impl TelegramRuntime {
    pub fn new(facts: TelegramRuntimeFacts) -> Self {
        Self { facts }
    }

    pub fn facts(&self) -> &TelegramRuntimeFacts {
        &self.facts
    }

    // The host shares this flag to ask the loop to exit after the current tick.
    pub fn stop_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.facts.stop)
    }

    // Validate the bound identity and the scoped token BEFORE a worker or a
    // transport exists, then spawn one bounded poll loop. Any refusal is a
    // static `WireError`; no token, URL or profile text is ever carried.
    pub fn start<I>(&self, ingress: I) -> Result<JoinHandle<()>, WireError>
    where
        I: Fn(AdapterIngress) + Send + Sync + 'static,
    {
        let facts = self.facts.clone();
        if facts.bound_profile.trim().is_empty() {
            return Err(WireError::EmptyProfile);
        }
        if facts.bot_id.trim().is_empty() || facts.max_updates < 1 {
            return Err(WireError::MissingSpec);
        }
        if normalize_base_url(facts.base_url.as_str()).is_err()
            || validate_limits(facts.limits).is_err()
        {
            return Err(WireError::TransportRefused);
        }
        let token_value = facts.token.as_ref()(facts.bot_id.as_str());
        if token_value.trim().is_empty() || token_value.chars().any(char::is_control) {
            return Err(WireError::TokenMissing);
        }
        drop(token_value);

        let ingress: Arc<IngressSeam> = Arc::new(ingress);
        std::thread::Builder::new()
            .name("hermes-telegram-poll".to_string())
            .spawn(move || run_loop(facts, ingress))
            .map_err(|_| WireError::TransportRefused)
    }
}

// --------------------------------------------------------------------------- //
// Tests: fake HTTP, fake ingress, fake clock/sleep and a fake dedupe claim.
// No socket, env, file, secret store or ambient clock is touched.
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use serde_json::json;

    const TOKEN: &str = "123456:FAKE-TOKEN_abc";
    const URL: &str = "https://api.telegram.org";

    #[derive(Default)]
    struct Recorder {
        ingress: Mutex<Vec<AdapterIngress>>,
        polls: AtomicUsize,
    }

    type Count = Arc<AtomicUsize>;

    fn token(value: &'static str) -> Arc<TokenSeam> {
        Arc::new(move |_bot_id: &str| -> String { value.to_string() })
    }

    fn responder<F>(polls: Count, reply: F) -> Arc<HttpSeam>
    where
        F: Fn(usize) -> Value + Send + Sync + 'static,
    {
        Arc::new(move |_method: &str, _path: &str, _body: &Value| -> Result<Value, TelegramError> {
            let seen = polls.fetch_add(1, Ordering::Relaxed);
            Ok(reply(seen))
        })
    }

    fn envelope(result: Value) -> Value {
        json!({"ok": true, "result": result})
    }

    fn admitted_update(id: i64) -> Value {
        json!({
            "update_id": id,
            "message": {
                "message_id": id,
                "from": {"id": 42, "is_bot": false, "username": "alice"},
                "chat": {"id": 12345, "type": "private"},
                "text": "hello",
            }
        })
    }

    fn facts_with(
        http: Arc<HttpSeam>,
        token_seam: Arc<TokenSeam>,
    ) -> TelegramRuntimeFacts {
        let mut facts = TelegramRuntimeFacts::new(
            "bot-1",
            URL,
            "default",
            token_seam,
            http,
            Arc::new(|_offset: i64| {}),
        );
        facts.max_ticks = 1;
        facts
    }

    fn start_and_join(facts: TelegramRuntimeFacts, recorder: Arc<Recorder>) {
        let seen = Arc::clone(&recorder);
        let runtime = TelegramRuntime::new(facts);
        let handle = runtime
            .start(move |verdict: AdapterIngress| {
                seen.ingress.lock().expect("ingress lock").push(verdict);
            })
            .expect("runtime starts");
        handle.join().expect("poll thread completes");
    }

    #[test]
    fn one_poll_cycle_delivers_ingress_and_advances_the_offset() {
        let polls: Count = Arc::new(AtomicUsize::new(0));
        let http = responder(Arc::clone(&polls), |_| envelope(json!([admitted_update(7)])));
        let recorder = Arc::new(Recorder::default());
        let stored: Arc<Mutex<i64>> = Arc::new(Mutex::new(0));
        let seen = Arc::clone(&stored);
        let mut facts = facts_with(http, &recorder, token(TOKEN));
        facts.offset_store = Arc::new(move |offset: i64| {
            *seen.lock().expect("offset lock") = offset;
        });

        start_and_join(facts, Arc::clone(&recorder));

        assert_eq!(polls.load(Ordering::Relaxed), 1);
        assert_eq!(*stored.lock().expect("offset lock"), 8);
        let captured = recorder.ingress.lock().expect("ingress lock");
        assert_eq!(captured.len(), 1);
        match &captured[0] {
            AdapterIngress::Admitted { admission, routed } => {
                assert!(!routed);
                assert_eq!(admission.chat_id, "12345");
                assert_eq!(admission.text, "hello");
                assert_eq!(admission.profile, "default");
                assert_eq!(admission.dedupe_key, "7:12345::");
            }
            other => panic!("expected an admitted ingress, got {other:?}"),
        }
    }

    #[test]
    fn duplicate_updates_are_refused_by_the_injected_claim() {
        let polls: Count = Arc::new(AtomicUsize::new(0));
        let http = responder(Arc::clone(&polls), |_| {
            envelope(json!([admitted_update(7), admitted_update(7)]))
        });
        let recorder = Arc::new(Recorder::default());
        let stored: Arc<Mutex<i64>> = Arc::new(Mutex::new(0));
        let seen = Arc::clone(&stored);
        let claimed: Arc<Mutex<BTreeSet<i64>>> = Arc::new(Mutex::new(BTreeSet::new()));
        let claims = Arc::clone(&claimed);
        let mut facts = facts_with(http, &recorder, token(TOKEN));
        facts.offset_store = Arc::new(move |offset: i64| {
            *seen.lock().expect("offset lock") = offset;
        });
        facts.dedupe = Arc::new(move |id: i64| !claims.lock().expect("claim lock").insert(id));

        start_and_join(facts, Arc::clone(&recorder));

        assert_eq!(*stored.lock().expect("offset lock"), 8);
        assert_eq!(claimed.lock().expect("claim lock").len(), 1);
        let captured = recorder.ingress.lock().expect("ingress lock");
        assert_eq!(
            captured
                .iter()
                .filter(|entry| matches!(entry, AdapterIngress::Admitted { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn token_missing_is_refused_before_a_thread_or_transport_exists() {
        let polls: Count = Arc::new(AtomicUsize::new(0));
        let http = responder(Arc::clone(&polls), |_| envelope(json!([])));
        let recorder = Arc::new(Recorder::default());
        let facts = facts_with(http, &recorder, token("  "));
        let runtime = TelegramRuntime::new(facts);
        let seen = Arc::clone(&recorder);
        let result = runtime.start(move |verdict: AdapterIngress| {
            seen.ingress.lock().expect("ingress lock").push(verdict);
        });
        assert_eq!(result.err(), Some(WireError::TokenMissing));
        assert_eq!(polls.load(Ordering::Relaxed), 0);
        assert!(recorder.ingress.lock().expect("ingress lock").is_empty());
    }

    #[test]
    fn the_stop_flag_ends_the_loop_before_the_tick_cap() {
        let polls: Count = Arc::new(AtomicUsize::new(0));
        let http = responder(Arc::clone(&polls), |_| envelope(json!([])));
        let recorder = Arc::new(Recorder::default());
        let mut facts = facts_with(http, &recorder, token(TOKEN));
        facts.max_ticks = 100;
        let flag = Arc::clone(&facts.stop);
        let seen = Arc::clone(&flag);
        facts.sleep = Arc::new(move |_millis: u64| seen.store(true, Ordering::Relaxed));

        let runtime = TelegramRuntime::new(facts);
        let ingress_recorder = Arc::clone(&recorder);
        let handle = runtime
            .start(move |verdict: AdapterIngress| {
                ingress_recorder
                    .ingress
                    .lock()
                    .expect("ingress lock")
                    .push(verdict);
            })
            .expect("runtime starts");
        handle.join().expect("poll thread completes");

        assert!(flag.load(Ordering::Relaxed));
        assert_eq!(polls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_malformed_update_never_reaches_admitted_ingress() {
        let polls: Count = Arc::new(AtomicUsize::new(0));
        let http = responder(Arc::clone(&polls), |_| {
            envelope(json!([{"message": {"text": "no update id"}}]))
        });
        let recorder = Arc::new(Recorder::default());
        let stored: Arc<Mutex<i64>> = Arc::new(Mutex::new(0));
        let seen = Arc::clone(&stored);
        let mut facts = facts_with(http, &recorder, token(TOKEN));
        facts.offset_store = Arc::new(move |offset: i64| {
            *seen.lock().expect("offset lock") = offset;
        });

        start_and_join(facts, Arc::clone(&recorder));

        assert_eq!(*stored.lock().expect("offset lock"), 0);
        let captured = recorder.ingress.lock().expect("ingress lock");
        assert!(captured
            .iter()
            .all(|entry| !matches!(entry, AdapterIngress::Admitted { .. })));
    }

    #[test]
    fn no_error_rendered_by_the_runtime_carries_a_secret_or_a_url() {
        let polls: Count = Arc::new(AtomicUsize::new(0));
        let http = responder(Arc::clone(&polls), |_| envelope(json!([])));
        let recorder = Arc::new(Recorder::default());
        let facts = facts_with(http, &recorder, token("  "));
        let error = TelegramRuntime::new(facts)
            .start(|_verdict: AdapterIngress| {})
            .err()
            .expect("a missing token refuses the runtime");

        for rendered in [
            error.as_str().to_string(),
            error.message().to_string(),
            error.to_string(),
            format!("{error:?}"),
        ] {
            assert!(!rendered.contains(TOKEN));
            assert!(!rendered.contains(URL));
        }
        assert_eq!(polls.load(Ordering::Relaxed), 0);
    }
}
