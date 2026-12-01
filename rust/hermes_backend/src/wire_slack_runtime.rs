// Host-owned Slack runtime for the Rust native gateway.
//
// This is the live shell that ties together `LiveSlackClient` (the Web API
// transport), `SlackAdapter` (the pure-core decision shell) and the router's
// `AdapterIngress` / `RoutedReply` seam. It owns no socket, no clock, no env and
// no profile resolution:
//
// - Every fact is injected. `base_url`, the token provider, the bound profile,
//   the adapter config, the event source and the transport factory arrive in
//   `SlackRuntimeConfig`. Nothing here reads a file, an env var or a process
//   global. The host binds the owning profile's secret scope before it builds
//   the token closure and hands it in.
// - Socket Mode is replaced by an injected event-source seam
//   `Fn() -> Result<Vec<Value>, WireError>`. A batch of raw events is the ONLY
//   source of ingress: this module never invents, repairs or replays an event.
// - A worker thread is spawned by `start`. `SlackAdapter` owns an `Rc`
//   transport and is therefore neither `Send` nor `Sync`, so the worker never
//   captures one. It captures only `Send + 'static` seams (source, token,
//   factory, config, stop flag, sleep, clock) and builds its own adapter inside
//   the thread. The caller keeps a separate adapter for `dispatch_reply`.
// - Fail-closed: an unbound profile, a missing/blank/control-bearing token, an
//   invalid base URL, an unknown event and a delivery from the wrong bot all
//   refuse without producing a forged admission. No error, refusal or `Debug`
//   render carries a token, a base URL, a raw event or a config value.
//
// HOST WIRING (done by the parent, not here):
// * `pub mod wire_slack_runtime;` in `src/lib.rs`;
// * build `SlackRuntimeConfig` under the owning profile's bound scope and bind
//   `transport` to `Arc::new(wire_slack_runtime::live_transport_factory)`;
// * call `start` with the ingress sink and `dispatch_reply` with router replies.
// Until then this module is inert: no branch opens a socket or reads ambient state.

#![deny(warnings)]

use std::fmt;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use serde_json::Value;

use crate::live_platform_router::{
    AdapterIngress, DispatchResult, PlatformAdapter, RoutedReply, RouterRefusal,
};
use crate::live_slack_adapter::{
    ADAPTER_NAME, DispatchVerdict, OutboundIntent, OutboundMessage, SlackAdapter, SlackConfig,
    SlackTransport,
};
use crate::live_slack_client::LiveSlackClient;
use crate::wire_platform_clients::WireError;

// --------------------------------------------------------------------------- //
// Injected seams (all Send + Sync where they cross the worker boundary)
// --------------------------------------------------------------------------- //

// The token provider is called at construction, at `start` and at dispatch.
// `None` or a blank/control-bearing value means "unbound" and refuses closed.
// The returned value is consumed by the comparison and never stored or echoed.
pub type SlackTokenSeam = dyn Fn() -> Option<String> + Send + Sync;

// Socket Mode seam: one batch of raw events, or a closed error. No socket is
// opened by this module; the host binds this to a real or a fake source.
pub type SlackEventSource = dyn Fn() -> Result<Vec<Value>, WireError> + Send + Sync;

pub type SlackSleepSeam = dyn Fn(u64) + Send + Sync;
pub type SlackClockSeam = dyn Fn() -> u64 + Send + Sync;

// The host binds this to `live_transport_factory`; tests inject a fake client.
// The returned `Rc` is created and used inside the calling thread, so a !Send
// transport never crosses the thread boundary.
pub type SlackTransportFactory =
    dyn Fn(&str, Rc<dyn Fn() -> Option<String>>) -> Result<Rc<dyn SlackTransport>, WireError>
        + Send
        + Sync;

// Hard ceiling so a host cannot accidentally configure an unbounded loop.
pub const MAX_RUNTIME_TICKS: u64 = 1_000_000;

// Production transport factory. The host supplies a base URL and a token
// provider bound to the owning profile's secret scope; no credential is kept.
pub fn live_transport_factory(
    base_url: &str,
    token: Rc<dyn Fn() -> Option<String>>,
) -> Result<Rc<dyn SlackTransport>, WireError> {
    let client = LiveSlackClient::new(base_url, move || token().unwrap_or_default())
        .map_err(|_| WireError::TransportRefused)?;
    Ok(Rc::new(client))
}

// --------------------------------------------------------------------------- //
// Injected config
// --------------------------------------------------------------------------- //

pub struct SlackRuntimeConfig {
    pub base_url: String,
    pub token: Arc<SlackTokenSeam>,
    pub bound_profile: String,
    pub adapter_config: SlackConfig,
    pub event_source: Arc<SlackEventSource>,
    pub transport: Arc<SlackTransportFactory>,
    pub stop: Arc<AtomicBool>,
    pub sleep: Arc<SlackSleepSeam>,
    pub clock: Arc<SlackClockSeam>,
    pub interval_ms: u64,
    // 0 means "no ticks", a deterministic no-op useful in tests.
    pub max_ticks: u64,
}

// --------------------------------------------------------------------------- //
// Pure helpers
// --------------------------------------------------------------------------- //

fn valid_base_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

// The value is consumed here and dropped; it is never stored or rendered.
fn token_present(token: &Arc<SlackTokenSeam>) -> bool {
    match token.as_ref()() {
        Some(value) => !value.trim().is_empty() && !value.chars().any(char::is_control),
        None => false,
    }
}

fn str_field(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

// Only the Socket Mode authorizing app proves which bot RECEIVED the event.
// An event's own `bot_id` names the sender and is deliberately not consulted.
fn authorizing_bot(raw: &Value) -> String {
    let Some(list) = raw.get("authorizations").and_then(Value::as_array) else {
        return String::new();
    };
    let Some(first) = list.iter().find(|entry| entry.is_object()) else {
        return String::new();
    };
    let user = str_field(first, "user_id");
    if !user.is_empty() {
        return user;
    }
    str_field(first, "bot_id")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventClass {
    Recognized,
    Unknown,
    WrongBot,
}

fn classify(raw: &Value, bot_user_id: &str, bot_ids: &[String]) -> EventClass {
    let envelope = str_field(raw, "type");
    let inner = raw
        .get("event")
        .map(|event| str_field(event, "type"))
        .unwrap_or_default();
    let kind = if envelope == "event_callback" {
        inner.as_str()
    } else {
        envelope.as_str()
    };
    let known = matches!(
        kind,
        "app_mention"
            | "message"
            | "reaction_added"
            | "reaction_removed"
            | "file_shared"
            | "block_actions"
            | "interaction"
            | "slash_command"
    ) || raw.get("command").is_some()
        || raw.get("actions").is_some()
        || raw.get("action_id").is_some();
    if !known {
        return EventClass::Unknown;
    }
    let authorizer = authorizing_bot(raw);
    if !authorizer.is_empty()
        && authorizer != bot_user_id
        && !bot_ids.iter().any(|id| id == &authorizer)
    {
        return EventClass::WrongBot;
    }
    EventClass::Recognized
}

// Events API envelopes wrap the real event under `event`; the adapter reads its
// facts at the top level, so unwrap only that recognized shape.
fn normalize_payload(raw: &Value) -> Value {
    match raw.get("event") {
        Some(inner) if inner.is_object() => inner.clone(),
        _ => raw.clone(),
    }
}

// --------------------------------------------------------------------------- //
// Worker loop: only Send seams, no Rc adapter captured
// --------------------------------------------------------------------------- //

fn run_loop<F>(
    adapter: SlackAdapter,
    source: Arc<SlackEventSource>,
    ingress: F,
    stop: Arc<AtomicBool>,
    sleep: Arc<SlackSleepSeam>,
    clock: Arc<SlackClockSeam>,
    interval_ms: u64,
    max_ticks: u64,
    bot_user_id: String,
    bot_ids: Vec<String>,
) where
    F: Fn(AdapterIngress),
{
    let mut ticks = 0u64;
    while !stop.load(Ordering::Relaxed) && ticks < max_ticks {
        let _now = clock.as_ref()();
        ticks = ticks.saturating_add(1);
        let events = match source.as_ref()() {
            Ok(events) => events,
            Err(_) => {
                sleep.as_ref()(interval_ms);
                continue;
            }
        };
        for raw in events {
            let verdict = match classify(&raw, &bot_user_id, &bot_ids) {
                EventClass::Unknown => AdapterIngress::Refused(RouterRefusal::AdapterRefused),
                EventClass::WrongBot => AdapterIngress::Refused(RouterRefusal::WrongBot),
                EventClass::Recognized => adapter.handle(&normalize_payload(&raw)),
            };
            ingress(verdict);
        }
        sleep.as_ref()(interval_ms);
    }
}

// --------------------------------------------------------------------------- //
// The runtime
// --------------------------------------------------------------------------- //

pub struct SlackRuntime {
    base_url: String,
    token: Arc<SlackTokenSeam>,
    bound_profile: String,
    adapter_config: SlackConfig,
    transport: Arc<SlackTransportFactory>,
    event_source: Arc<SlackEventSource>,
    stop: Arc<AtomicBool>,
    sleep: Arc<SlackSleepSeam>,
    clock: Arc<SlackClockSeam>,
    interval_ms: u64,
    max_ticks: u64,
    adapter: SlackAdapter,
}

impl fmt::Debug for SlackRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlackRuntime")
            .field("profile_bound", &!self.bound_profile.trim().is_empty())
            .field("transport_present", &self.adapter.has_transport())
            .field("stopped", &self.stop.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl SlackRuntime {
    // Fail-closed before any transport exists: an unbound profile, an invalid
    // base URL or an unbound token refuses the whole construction.
    pub fn new(config: SlackRuntimeConfig) -> Result<Self, WireError> {
        let profile = config.bound_profile.trim();
        if profile.is_empty() {
            return Err(WireError::EmptyProfile);
        }
        if !valid_base_url(&config.base_url) {
            return Err(WireError::TransportRefused);
        }
        if !token_present(&config.token) {
            return Err(WireError::TokenMissing);
        }
        let mut adapter_config = config.adapter_config;
        adapter_config.profile = profile.to_string();
        let provider: Rc<dyn Fn() -> Option<String>> = {
            let token = Arc::clone(&config.token);
            Rc::new(move || token())
        };
        let transport = config.transport.as_ref()(config.base_url.as_str(), provider)?;
        let adapter = SlackAdapter::with_transport(adapter_config.clone(), transport);
        Ok(Self {
            base_url: config.base_url,
            token: config.token,
            bound_profile: profile.to_string(),
            adapter_config,
            transport: config.transport,
            event_source: config.event_source,
            stop: config.stop,
            sleep: config.sleep,
            clock: config.clock,
            interval_ms: config.interval_ms,
            max_ticks: config.max_ticks,
            adapter,
        })
    }

    pub fn profile(&self) -> &str {
        &self.bound_profile
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    // Spawn the event-source loop. Re-checks profile and token so a token that
    // was unbound after construction cannot start a worker. Only Send seams are
    // moved into the thread; the worker builds its own adapter in-thread.
    pub fn start<F>(&self, ingress: F) -> Result<JoinHandle<()>, WireError>
    where
        F: Fn(AdapterIngress) + Send + 'static,
    {
        if self.bound_profile.trim().is_empty() {
            return Err(WireError::EmptyProfile);
        }
        if !token_present(&self.token) {
            return Err(WireError::TokenMissing);
        }
        if !valid_base_url(&self.base_url) {
            return Err(WireError::TransportRefused);
        }
        let factory = Arc::clone(&self.transport);
        let token = Arc::clone(&self.token);
        let base = self.base_url.clone();
        let config = self.adapter_config.clone();
        let bot = config.bot_user_id.clone();
        let bot_ids = config.bot_ids.clone();
        let source = Arc::clone(&self.event_source);
        let stop = Arc::clone(&self.stop);
        let sleep = Arc::clone(&self.sleep);
        let clock = Arc::clone(&self.clock);
        let interval = self.interval_ms;
        let cap = self.max_ticks.min(MAX_RUNTIME_TICKS);

        std::thread::Builder::new()
            .name("hermes-slack-runtime".to_string())
            .spawn(move || {
                let provider: Rc<dyn Fn() -> Option<String>> = {
                    let token = Arc::clone(&token);
                    Rc::new(move || token())
                };
                let transport = match factory.as_ref()(base.as_str(), provider) {
                    Ok(transport) => transport,
                    Err(_) => return,
                };
                let adapter = SlackAdapter::with_transport(config, transport);
                run_loop(
                    adapter, source, ingress, stop, sleep, clock, interval, cap, bot, bot_ids,
                );
            })
            .map_err(|_| WireError::TransportRefused)
    }

    // The no-wrong-bot egress gate: a reply is dispatched only through this
    // adapter and only under its bound profile. A foreign profile or platform
    // stamp can never reach another bot's delivery path.
    pub fn dispatch_reply(&self, reply: RoutedReply) -> DispatchResult {
        let refused = |refusal| DispatchResult::Refused(refusal);
        if self.bound_profile.trim().is_empty() {
            return refused(RouterRefusal::UnboundProfile);
        }
        let stamp = reply.profile.trim();
        if stamp.is_empty() {
            return refused(RouterRefusal::UnboundProfile);
        }
        if stamp != self.bound_profile.trim() {
            return refused(RouterRefusal::WrongBot);
        }
        let platform = reply.platform.trim();
        if !platform.is_empty() && platform != ADAPTER_NAME {
            return refused(RouterRefusal::WrongBot);
        }
        if !token_present(&self.token) {
            return refused(RouterRefusal::AdapterRefused);
        }
        let message = OutboundMessage {
            target: reply.chat_id,
            text: reply.text,
            thread_ts: reply.thread_id,
            profile: self.bound_profile.clone(),
            intent: OutboundIntent::Post,
        };
        match self.adapter.dispatch(&message) {
            result if result.verdict == DispatchVerdict::Sent => {
                DispatchResult::Sent { sent: result.sent }
            }
            _ => refused(RouterRefusal::DispatchRefused),
        }
    }
}

// --------------------------------------------------------------------------- //
// Tests: fake event source, fake transport and fake clock; no socket is opened
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_slack_adapter::{FileInfo, MessageRef, SlackError, SlackTransport, WireMessage};
    use serde_json::json;
    use std::cell::RefCell;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    const SECRET: &str = "xoxb-SUPER-SECRET-VALUE";

    struct FakeSlack {
        posts: Rc<RefCell<Vec<WireMessage>>>,
    }

    impl SlackTransport for FakeSlack {
        fn post_message(&self, message: &WireMessage) -> Result<MessageRef, SlackError> {
            self.posts.borrow_mut().push(message.clone());
            Ok(MessageRef {
                ts: "171.000099".into(),
                channel: message.channel.clone(),
            })
        }
        fn update_message(&self, message: &WireMessage) -> Result<MessageRef, SlackError> {
            Ok(MessageRef {
                ts: message.ts.clone(),
                channel: message.channel.clone(),
            })
        }
        fn post_ephemeral(
            &self,
            message: &WireMessage,
            _user_id: &str,
        ) -> Result<MessageRef, SlackError> {
            Ok(MessageRef {
                ts: "171.000100".into(),
                channel: message.channel.clone(),
            })
        }
        fn files_info(&self, _file_id: &str) -> Result<FileInfo, SlackError> {
            Ok(FileInfo {
                id: "f".into(),
                mimetype: "text/plain".into(),
                filename: "f.txt".into(),
                size: 1,
                url: String::new(),
                text_like: true,
            })
        }
        fn add_reaction(&self, _channel: &str, _ts: &str, _emoji: &str) -> Result<(), SlackError> {
            Ok(())
        }
        fn remove_reaction(&self, _channel: &str, _ts: &str, _emoji: &str) -> Result<(), SlackError> {
            Ok(())
        }
    }

    fn adapter_config() -> SlackConfig {
        SlackConfig {
            workspace_id: "T1".into(),
            bot_user_id: "Ubot".into(),
            bot_ids: vec!["Ubot".into()],
            allowed_channels: vec!["C01234567".into()],
            allowed_users: vec!["Ualice".into()],
            allow_all_users: false,
            allow_bots: "none".into(),
            require_mention: true,
            strict_mention: false,
            thread_require_mention: false,
            ignore_other_mentions: false,
            reply_in_thread: true,
            dm_threads_as_sessions: true,
            disable_dms: false,
            reaction_allowlist: Vec::new(),
            reaction_own_only: true,
            profile: "default".into(),
            multiplex_active: false,
            markdown_blocks: false,
            rich_blocks: false,
            feedback_buttons: false,
            max_blocks: 0,
            section_max: 0,
            max_message_length: 0,
            markdown_block_max: 0,
        }
    }

    // Returns the config plus the handles a test needs to observe behaviour.
    fn config_for(
        present: bool,
        events: Vec<Value>,
    ) -> (
        SlackRuntimeConfig,
        Rc<RefCell<Vec<WireMessage>>>,
        Arc<AtomicUsize>,
        Arc<AtomicBool>,
    ) {
        let posts = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&posts);
        let factory: Arc<SlackTransportFactory> = Arc::new(move |_base: &str, _token| {
            Ok(Rc::new(FakeSlack {
                posts: Rc::clone(&sink),
            }))
        });
        let token_on = Arc::new(AtomicBool::new(present));
        let flag = Arc::clone(&token_on);
        let token: Arc<SlackTokenSeam> = Arc::new(move || {
            if flag.load(Ordering::Relaxed) {
                Some(SECRET.to_string())
            } else {
                None
            }
        });
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let source: Arc<SlackEventSource> = Arc::new(move || {
            seen.fetch_add(1, Ordering::Relaxed);
            Ok(events.clone())
        });
        let config = SlackRuntimeConfig {
            base_url: "https://slack.example.invalid".into(),
            token,
            bound_profile: "default".into(),
            adapter_config: adapter_config(),
            event_source: source,
            transport: factory,
            stop: Arc::new(AtomicBool::new(false)),
            sleep: Arc::new(|_ms: u64| {}),
            clock: Arc::new(|| 0u64),
            interval_ms: 0,
            max_ticks: 1,
        };
        (config, posts, calls, token_on)
    }

    struct Fixture {
        runtime: SlackRuntime,
        posts: Rc<RefCell<Vec<WireMessage>>>,
        calls: Arc<AtomicUsize>,
        token_on: Arc<AtomicBool>,
    }

    fn fixture(events: Vec<Value>) -> Fixture {
        let (config, posts, calls, token_on) = config_for(true, events);
        Fixture {
            runtime: SlackRuntime::new(config).expect("runtime builds"),
            posts,
            calls,
            token_on,
        }
    }

    fn mention(authorizer: Option<&str>) -> Value {
        let mut value = json!({
            "type": "event_callback",
            "event": {
                "type": "app_mention",
                "ts": "171.000001",
                "channel": "C01234567",
                "channel_type": "channel",
                "user": "Ualice",
                "text": "<@Ubot> hello there"
            }
        });
        if let Some(id) = authorizer {
            value["authorizations"] = json!([{"user_id": id}]);
        }
        value
    }

    fn reply(profile: &str, platform: &str) -> RoutedReply {
        RoutedReply {
            platform: platform.into(),
            chat_id: "C01234567".into(),
            thread_id: "171.000001".into(),
            reply_to: String::new(),
            text: "pong".into(),
            profile: profile.into(),
        }
    }

    #[test]
    fn event_is_routed_to_ingress() {
        let fx = fixture(vec![mention(Some("Ubot"))]);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let handle = fx
            .runtime
            .start(move |verdict| {
                log.lock().expect("log lock").push(verdict);
            })
            .expect("start succeeds");
        handle.join().expect("worker completes");
        let log = seen.lock().expect("log lock");
        assert_eq!(log.len(), 1);
        match &log[0] {
            AdapterIngress::Admitted { admission, routed } => {
                assert!(!*routed);
                assert_eq!(admission.chat_id, "C01234567");
                assert_eq!(admission.text, "hello there");
                assert_eq!(admission.profile, "default");
            }
            other => panic!("expected admission, got {other:?}"),
        }
        assert_eq!(fx.calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn reply_is_dispatched_via_transport() {
        let fx = fixture(Vec::new());
        let result = fx.runtime.dispatch_reply(reply("default", "slack"));
        assert_eq!(result, DispatchResult::Sent { sent: 1 });
        let posts = fx.posts.borrow();
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].channel, "C01234567");
        assert_eq!(posts[0].text, "pong");
        assert_eq!(posts[0].thread_ts, "171.000001");
    }

    #[test]
    fn token_missing_refuses_construction_and_start() {
        let (config, _, _, _) = config_for(false, Vec::new());
        assert_eq!(
            SlackRuntime::new(config).err(),
            Some(WireError::TokenMissing)
        );
        let fx = fixture(Vec::new());
        fx.token_on.store(false, Ordering::Relaxed);
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let err = fx
            .runtime
            .start(move |_| {
                seen.fetch_add(1, Ordering::Relaxed);
            })
            .err();
        assert_eq!(err, Some(WireError::TokenMissing));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn wrong_bot_is_refused_on_both_paths() {
        let fx = fixture(Vec::new());
        assert_eq!(
            fx.runtime.dispatch_reply(reply("other", "slack")),
            DispatchResult::Refused(RouterRefusal::WrongBot)
        );
        assert_eq!(
            fx.runtime.dispatch_reply(reply("default", "telegram")),
            DispatchResult::Refused(RouterRefusal::WrongBot)
        );
        assert!(fx.posts.borrow().is_empty());

        let fx = fixture(vec![mention(Some("Uother"))]);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let handle = fx
            .runtime
            .start(move |verdict| {
                log.lock().expect("log lock").push(verdict);
            })
            .expect("start succeeds");
        handle.join().expect("worker completes");
        let log = seen.lock().expect("log lock");
        assert_eq!(log.len(), 1);
        assert_eq!(log[0], AdapterIngress::Refused(RouterRefusal::WrongBot));
    }

    #[test]
    fn unknown_event_is_not_admitted() {
        let fx = fixture(vec![json!({"type": "team_join", "user": "Ualice"})]);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let handle = fx
            .runtime
            .start(move |verdict| {
                log.lock().expect("log lock").push(verdict);
            })
            .expect("start succeeds");
        handle.join().expect("worker completes");
        let log = seen.lock().expect("log lock");
        assert_eq!(log.len(), 1);
        assert_eq!(
            log[0],
            AdapterIngress::Refused(RouterRefusal::AdapterRefused)
        );
    }

    #[test]
    fn no_error_or_debug_echoes_the_secret_or_url() {
        let fx = fixture(Vec::new());
        fx.token_on.store(false, Ordering::Relaxed);
        let start_error = fx.runtime.start(|_| {}).err().expect("start refuses");
        let dispatch = fx.runtime.dispatch_reply(reply("default", "slack"));
        for rendered in [
            start_error.as_str().to_string(),
            start_error.message().to_string(),
            start_error.to_string(),
            format!("{start_error:?}"),
            format!("{dispatch:?}"),
            format!("{:?}", fx.runtime),
        ] {
            assert!(!rendered.contains(SECRET));
            assert!(!rendered.contains("https://"));
        }
    }
}
