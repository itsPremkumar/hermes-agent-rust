// Host-owned bootstrap that turns injected platform client facts into a runnable
// `PlatformRouter`. This is the single place where the live client transports
// (`live_telegram_client`, `live_discord_client`, `live_slack_client`,
// `live_matrix_client`) are handed to the live adapter shells and registered.
//
// Invariants, all inherited from gateway/AGENTS.md "Profile scope":
// - Every fact is injected. No env var, home derivation, config file, secret store,
//   profile global or clock read happens here. `bound_profile` is an already-bound
//   owner stamp supplied by the host; this module never resolves one.
// - Secrets are never stored. `PlatformClientSpec` holds a token PROVIDER closure
//   and a base URL, never a token value. The provider is called once at bootstrap
//   to prove reachability; an unbound (`None`, blank or control-bearing) provider
//   refuses the whole bootstrap before any transport is constructed. The same
//   provider is handed to the real client, which calls it per request so rotation
//   is observed and a later unbind fails closed inside the client.
// - The client constructor is an injected `TransportFactory`. The host binds it to
//   `LiveTelegramTransport::with_http`, `LiveSlackClient::new`,
//   `LiveDiscordClient::new` or `LiveMatrixClient::new` (with their own injected
//   HTTP/clock seams); tests bind it to offline fakes. The bootstrap still owns
//   adapter construction, profile binding and router registration.
// - Errors are a closed vocabulary of static sentences. No variant carries a URL,
//   a token, a profile name, a raw event or a server description; nothing here logs.
//
// `spawn_poll_loops` turns the polling transports (`poll_updates` / `sync`) into
// bounded OS threads. `PlatformRouter` is `!Send + !Sync` (it owns `Rc` adapters
// and a `RefCell` claim set), so the router is sampled on the CALLER thread to
// select which loops start and is never moved into a worker. Workers drive only
// injected `Send` seams: a `FnMut(u64) -> Result<usize, WireError>` tick (the host
// binds this to `poll_updates`/`sync` and to a thread-safe ingress hand-off), an
// injected clock and an injected `Fn(u64)` sleep. Tests make the sleep a no-op.
//
// E2E seam: the parent declares `pub mod wire_platform_clients;` in `src/lib.rs`
// and calls `bootstrap` from `main.rs` inside the owning profile's bound scope.
// Until then this module is inert: no branch constructs a client, opens a socket
// or reads ambient state.

#![deny(warnings)]

use std::fmt;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use crate::live_discord_adapter::{DiscordAdapter, DiscordConfig, DiscordTransport};
use crate::live_matrix_adapter::{MatrixAdapter, MatrixConfig, MatrixTransport};
use crate::live_platform_router::{PlatformRouter, TurnSeam};
use crate::live_slack_adapter::{SlackAdapter, SlackConfig, SlackTransport};
use crate::live_telegram::{TelegramAdapter, TelegramConfig, TelegramTransport};

// --------------------------------------------------------------------------- //
// Closed error vocabulary (static sentences only; no URL or secret is ever kept)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    InvalidPlatform,
    UnknownPlatform,
    DuplicatePlatform,
    MissingSpec,
    EmptyProfile,
    TokenMissing,
    TransportMismatch,
    TransportRefused,
    RegistrationRefused,
}

impl WireError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InvalidPlatform => "invalid_platform",
            Self::UnknownPlatform => "unknown_platform",
            Self::DuplicatePlatform => "duplicate_platform",
            Self::MissingSpec => "missing_client_spec",
            Self::EmptyProfile => "empty_profile",
            Self::TokenMissing => "token_missing",
            Self::TransportMismatch => "transport_mismatch",
            Self::TransportRefused => "transport_refused",
            Self::RegistrationRefused => "registration_refused",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::InvalidPlatform => "refused: platform id is empty",
            Self::UnknownPlatform => "refused: platform is not supported by this bootstrap",
            Self::DuplicatePlatform => "refused: platform was configured more than once",
            Self::MissingSpec => "refused: platform has no client spec",
            Self::EmptyProfile => "refused: no bound profile was injected",
            Self::TokenMissing => "refused: the scoped token provider is unbound",
            Self::TransportMismatch => "refused: transport kind does not match the platform",
            Self::TransportRefused => "refused: client transport construction was refused",
            Self::RegistrationRefused => "refused: platform router refused the adapter",
        }
    }
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for WireError {}

// --------------------------------------------------------------------------- //
// Injected client facts and the type-erased transport handle
// --------------------------------------------------------------------------- //

// The provider is called per request by the real client. An unbound scope returns
// `None`, which the client fails closed on. It is never a stored credential.
pub type TokenProvider = Rc<dyn Fn() -> Option<String>>;

// The host binds this to the real client constructors; tests bind it to fakes.
// It receives the injected base URL and a clone of the token provider.
pub type TransportFactory =
    Rc<dyn Fn(&str, TokenProvider) -> Result<PlatformWireTransport, WireError>>;

// One closed handle per adapter seam. Keeping the four transport traits behind one
// enum lets every platform share a single `PlatformClientSpec` shape.
pub enum PlatformWireTransport {
    Telegram(Rc<dyn TelegramTransport>),
    Discord(Rc<dyn DiscordTransport>),
    Slack(Rc<dyn SlackTransport>),
    Matrix(Rc<dyn MatrixTransport>),
}

impl Clone for PlatformWireTransport {
    fn clone(&self) -> Self {
        match self {
            Self::Telegram(transport) => Self::Telegram(Rc::clone(transport)),
            Self::Discord(transport) => Self::Discord(Rc::clone(transport)),
            Self::Slack(transport) => Self::Slack(Rc::clone(transport)),
            Self::Matrix(transport) => Self::Matrix(Rc::clone(transport)),
        }
    }
}

// No `Debug` derive: a base URL can embed a token path segment and must never be
// rendered into a trace. Identity is a bot/user id, not a secret.
pub struct PlatformClientSpec {
    pub base_url: String,
    pub identity: String,
    pub token: TokenProvider,
    pub transport: TransportFactory,
}

impl PlatformClientSpec {
    pub fn new(
        base_url: impl Into<String>,
        identity: impl Into<String>,
        token: TokenProvider,
        transport: TransportFactory,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            identity: identity.into(),
            token,
            transport,
        }
    }
}

#[derive(Default)]
pub struct PlatformBootstrapFacts {
    pub bound_profile: String,
    pub allowed_platforms: Vec<String>,
    pub telegram: Option<PlatformClientSpec>,
    pub discord: Option<PlatformClientSpec>,
    pub slack: Option<PlatformClientSpec>,
    pub matrix: Option<PlatformClientSpec>,
    pub turn_seam: Option<Rc<TurnSeam>>,
}

// --------------------------------------------------------------------------- //
// Pure helpers
// --------------------------------------------------------------------------- //

fn platform_key(platform: &str) -> Result<String, WireError> {
    let key = platform.trim().to_ascii_lowercase();
    if key.is_empty() {
        Err(WireError::InvalidPlatform)
    } else {
        Ok(key)
    }
}

// The value is consumed and dropped here; it is never stored or echoed.
fn token_present(token: &TokenProvider) -> bool {
    match token.as_ref()() {
        Some(value) => !value.trim().is_empty() && !value.chars().any(char::is_control),
        None => false,
    }
}

// --------------------------------------------------------------------------- //
// The bootstrap
// --------------------------------------------------------------------------- //

pub fn bootstrap(facts: PlatformBootstrapFacts) -> Result<PlatformRouter, WireError> {
    let profile = facts.bound_profile.trim();
    if profile.is_empty() {
        return Err(WireError::EmptyProfile);
    }
    let profile = profile.to_string();

    // Sort and dedupe first: construction (and therefore token reads) happens in
    // a deterministic order regardless of how the host listed the platforms.
    let mut platforms = facts
        .allowed_platforms
        .iter()
        .map(|platform| platform_key(platform))
        .collect::<Result<Vec<String>, WireError>>()?;
    platforms.sort();
    if platforms.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(WireError::DuplicatePlatform);
    }

    let mut router = PlatformRouter::new();
    for key in platforms {
        let spec = match key.as_str() {
            "telegram" => facts.telegram.as_ref(),
            "discord" => facts.discord.as_ref(),
            "slack" => facts.slack.as_ref(),
            "matrix" => facts.matrix.as_ref(),
            _ => return Err(WireError::UnknownPlatform),
        };
        let spec = spec.ok_or(WireError::MissingSpec)?;

        // Fail closed BEFORE a transport exists: an unbound token provider must
        // stop the whole bootstrap, not leave half the platforms registered.
        if !token_present(&spec.token) {
            return Err(WireError::TokenMissing);
        }
        let wire = spec.transport.as_ref()(spec.base_url.as_str(), Rc::clone(&spec.token))?;

        match (key.as_str(), wire) {
            ("telegram", PlatformWireTransport::Telegram(transport)) => {
                let config = TelegramConfig::new(
                    spec.identity.as_str(),
                    spec.identity.as_str(),
                    profile.as_str(),
                );
                let adapter = TelegramAdapter::with_transport(config, transport);
                router
                    .register(key.as_str(), Rc::new(adapter))
                    .map_err(|_| WireError::RegistrationRefused)?;
            }
            ("discord", PlatformWireTransport::Discord(transport)) => {
                let config = DiscordConfig::new(spec.identity.as_str(), profile.as_str());
                let adapter = DiscordAdapter::with_transport(config, transport);
                router
                    .register(key.as_str(), Rc::new(adapter))
                    .map_err(|_| WireError::RegistrationRefused)?;
            }
            ("slack", PlatformWireTransport::Slack(transport)) => {
                let config = SlackConfig {
                    workspace_id: spec.identity.clone(),
                    bot_user_id: spec.identity.clone(),
                    bot_ids: vec![spec.identity.clone()],
                    allowed_channels: Vec::new(),
                    allowed_users: Vec::new(),
                    allow_all_users: false,
                    allow_bots: "none".to_string(),
                    require_mention: true,
                    strict_mention: false,
                    thread_require_mention: false,
                    ignore_other_mentions: false,
                    reply_in_thread: false,
                    dm_threads_as_sessions: false,
                    disable_dms: false,
                    reaction_allowlist: Vec::new(),
                    reaction_own_only: true,
                    profile: profile.clone(),
                    multiplex_active: false,
                    markdown_blocks: false,
                    rich_blocks: false,
                    feedback_buttons: false,
                    max_blocks: 0,
                    section_max: 0,
                    max_message_length: 0,
                    markdown_block_max: 0,
                };
                let adapter = SlackAdapter::with_transport(config, transport);
                router
                    .register(key.as_str(), Rc::new(adapter))
                    .map_err(|_| WireError::RegistrationRefused)?;
            }
            ("matrix", PlatformWireTransport::Matrix(transport)) => {
                let config = MatrixConfig {
                    homeserver_url: spec.base_url.clone(),
                    bot_user_id: spec.identity.clone(),
                    profile: profile.clone(),
                    served_profiles: vec![profile.clone()],
                    first_party: true,
                    ..MatrixConfig::default()
                };
                let adapter = MatrixAdapter::with_transport(config, transport);
                router
                    .register(key.as_str(), Rc::new(adapter))
                    .map_err(|_| WireError::RegistrationRefused)?;
            }
            // A factory handed back the wrong transport for the platform is a
            // host wiring bug; never bind it to an adapter that would misroute.
            _ => return Err(WireError::TransportMismatch),
        }
    }

    if let Some(turn) = facts.turn_seam.as_ref() {
        let seam = Rc::clone(turn);
        router.set_turn(move |ingress| seam.as_ref()(ingress));
    }
    Ok(router)
}

// --------------------------------------------------------------------------- //
// Bounded polling loops (`poll_updates` / `sync`)
// --------------------------------------------------------------------------- //

// One tick of a polling transport. The u64 is the injected clock stamp; the
// usize is the number of raw events the host handed to its ingress queue.
pub type PollTick = dyn FnMut(u64) -> Result<usize, WireError> + Send;
pub type SleepSeam = dyn Fn(u64) + Send + Sync;
pub type ClockSeam = dyn Fn() -> u64 + Send + Sync;

// Hard ceiling so a host cannot accidentally configure an unbounded loop.
pub const MAX_POLL_TICKS: u64 = 1_000_000;

pub struct PollLoopSpec {
    pub platform: String,
    pub interval_ms: u64,
    pub tick: Box<PollTick>,
}

pub struct PollLoopFacts {
    pub specs: Vec<PollLoopSpec>,
    pub stop: Arc<AtomicBool>,
    pub sleep: Arc<SleepSeam>,
    pub clock: Arc<ClockSeam>,
    // 0 means "no ticks", which is a deterministic no-op (useful in tests).
    pub max_ticks: u64,
}

// The router is sampled here, on the caller thread, only to decide which loops
// are allowed to start. It is deliberately NOT captured by the worker closures:
// `PlatformRouter` owns `Rc` adapters and a `RefCell` claim set and is therefore
// neither `Send` nor `Sync`. The workers touch only the injected `Send` seams.
pub fn spawn_poll_loops(router: &PlatformRouter, facts: PollLoopFacts) -> Vec<JoinHandle<()>> {
    let registered = router.platforms();

    let stop = facts.stop;
    let sleep = facts.sleep;
    let clock = facts.clock;
    let cap = facts.max_ticks.min(MAX_POLL_TICKS);

    let mut handles = Vec::new();
    for spec in facts.specs {
        let key = match platform_key(&spec.platform) {
            Ok(key) => key,
            Err(_) => continue,
        };
        if !registered.iter().any(|platform| platform == &key) {
            continue;
        }
        let thread_stop = Arc::clone(&stop);
        let thread_sleep = Arc::clone(&sleep);
        let thread_clock = Arc::clone(&clock);
        let mut tick = spec.tick;
        let interval = spec.interval_ms;
        let spawned = std::thread::Builder::new()
            .name(format!("hermes-poll-{key}"))
            .spawn(move || {
                let mut count = 0u64;
                while !thread_stop.load(Ordering::Relaxed) && count < cap {
                    let now = thread_clock.as_ref()();
                    // A refused tick never ends the loop; it simply produces no
                    // ingress. No value is logged or carried into an error.
                    let _ = tick(now);
                    count = count.saturating_add(1);
                    thread_sleep.as_ref()(interval);
                }
            });
        if let Ok(handle) = spawned {
            handles.push(handle);
        }
    }
    handles
}

// --------------------------------------------------------------------------- //
// Tests: fake token providers and fake transports only. No socket, clock, env,
// config file or profile home is touched.
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::Value;

    use crate::live_discord_adapter::DiscordError;
    use crate::live_matrix_adapter::{MatrixError, OutboundMedia};
    use crate::live_slack_adapter::{FileInfo, MessageRef, SlackError, WireMessage};
    use crate::live_telegram::{MediaSend, MessageSend, TelegramError};

    const TOKEN: &str = "sk-fake-token-123";

    fn present_token() -> TokenProvider {
        Rc::new(|| Some(TOKEN.to_string()))
    }

    fn absent_token() -> TokenProvider {
        Rc::new(|| None)
    }

    struct FakeTelegram;

    impl TelegramTransport for FakeTelegram {
        fn send_message(&self, _send: &MessageSend) -> Result<(), TelegramError> {
            Ok(())
        }
        fn answer_callback(&self, _callback_id: &str) -> Result<(), TelegramError> {
            Ok(())
        }
        fn send_media(&self, _send: &MediaSend) -> Result<(), TelegramError> {
            Ok(())
        }
    }

    struct FakeDiscord;

    impl DiscordTransport for FakeDiscord {
        fn send_message(&self, _channel_id: &str, _text: &str) -> Result<(), DiscordError> {
            Ok(())
        }
        fn send_embed(
            &self,
            _channel_id: &str,
            _title: &str,
            _description: &str,
        ) -> Result<(), DiscordError> {
            Ok(())
        }
        fn react(
            &self,
            _channel_id: &str,
            _message_id: &str,
            _emoji: &str,
        ) -> Result<(), DiscordError> {
            Ok(())
        }
        fn create_thread(
            &self,
            _channel_id: &str,
            _message_id: &str,
            _name: &str,
        ) -> Result<(), DiscordError> {
            Ok(())
        }
    }

    struct FakeSlack;

    impl SlackTransport for FakeSlack {
        fn post_message(&self, message: &WireMessage) -> Result<MessageRef, SlackError> {
            Ok(MessageRef {
                ts: "1".to_string(),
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
                ts: "2".to_string(),
                channel: message.channel.clone(),
            })
        }
        fn files_info(&self, _file_id: &str) -> Result<FileInfo, SlackError> {
            Ok(FileInfo {
                id: "f".to_string(),
                mimetype: "text/plain".to_string(),
                filename: "f.txt".to_string(),
                size: 1,
                url: String::new(),
                text_like: true,
            })
        }
        fn add_reaction(&self, _channel: &str, _ts: &str, _emoji: &str) -> Result<(), SlackError> {
            Ok(())
        }
        fn remove_reaction(
            &self,
            _channel: &str,
            _ts: &str,
            _emoji: &str,
        ) -> Result<(), SlackError> {
            Ok(())
        }
    }

    struct FakeMatrix;

    impl MatrixTransport for FakeMatrix {
        fn send_event(
            &self,
            _room_id: &str,
            _event_type: &str,
            _content: &Value,
        ) -> Result<(), MatrixError> {
            Ok(())
        }
        fn send_message(&self, _room_id: &str, _content: &Value) -> Result<(), MatrixError> {
            Ok(())
        }
        fn upload_media(&self, _room_id: &str, _media: &OutboundMedia) -> Result<(), MatrixError> {
            Ok(())
        }
        fn join_room(&self, _room_id: &str) -> Result<(), MatrixError> {
            Ok(())
        }
    }

    fn telegram_wire() -> PlatformWireTransport {
        PlatformWireTransport::Telegram(Rc::new(FakeTelegram))
    }

    fn discord_wire() -> PlatformWireTransport {
        PlatformWireTransport::Discord(Rc::new(FakeDiscord))
    }

    fn slack_wire() -> PlatformWireTransport {
        PlatformWireTransport::Slack(Rc::new(FakeSlack))
    }

    fn matrix_wire() -> PlatformWireTransport {
        PlatformWireTransport::Matrix(Rc::new(FakeMatrix))
    }

    fn factory(wire: PlatformWireTransport) -> TransportFactory {
        Rc::new(move |_base: &str, _token: TokenProvider| Ok(wire.clone()))
    }

    fn client_spec(wire: PlatformWireTransport, token: TokenProvider) -> PlatformClientSpec {
        PlatformClientSpec::new(
            "https://secret-host.invalid/bot-token-path",
            "bot-1",
            token,
            factory(wire),
        )
    }

    fn facts_for(
        platforms: &[&str],
        telegram: Option<PlatformClientSpec>,
        discord: Option<PlatformClientSpec>,
    ) -> PlatformBootstrapFacts {
        PlatformBootstrapFacts {
            bound_profile: "default".to_string(),
            allowed_platforms: platforms.iter().map(|name| name.to_string()).collect(),
            telegram,
            discord,
            slack: None,
            matrix: None,
            turn_seam: None,
        }
    }

    fn names(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn empty_allowed_list_yields_an_empty_router() {
        let router = bootstrap(facts_for(&[], None, None)).expect("empty bootstrap succeeds");
        assert!(router.platforms().is_empty());
        assert!(!router.has_platform("telegram"));
    }

    #[test]
    fn telegram_is_registered_with_its_transport() {
        let router = bootstrap(facts_for(
            &["telegram"],
            Some(client_spec(telegram_wire(), present_token())),
            None,
        ))
        .expect("telegram registers");
        assert_eq!(router.platforms(), names(&["telegram"]));
        assert!(router.has_platform("Telegram"));
    }

    #[test]
    fn discord_is_registered_with_its_transport() {
        let router = bootstrap(facts_for(
            &["discord"],
            None,
            Some(client_spec(discord_wire(), present_token())),
        ))
        .expect("discord registers");
        assert_eq!(router.platforms(), names(&["discord"]));
        assert!(router.has_platform("discord"));
    }

    #[test]
    fn token_missing_refuses_before_a_transport_is_built() {
        let builds = Rc::new(RefCell::new(0usize));
        let seen = builds.clone();
        let transport: TransportFactory = Rc::new(move |_base: &str, _token: TokenProvider| {
            *seen.borrow_mut() += 1;
            Ok(telegram_wire())
        });
        let spec = PlatformClientSpec::new(
            "https://example.invalid",
            "bot-1",
            absent_token(),
            transport,
        );
        assert_eq!(
            bootstrap(facts_for(&["telegram"], Some(spec), None)).err(),
            Some(WireError::TokenMissing)
        );
        assert_eq!(*builds.borrow(), 0);
    }

    #[test]
    fn unknown_platform_is_refused() {
        assert_eq!(
            bootstrap(facts_for(&["signal"], None, None)).err(),
            Some(WireError::UnknownPlatform)
        );
    }

    #[test]
    fn errors_never_echo_a_secret_or_a_url() {
        let secret = "sk-this-value-must-never-appear";
        let spec = PlatformClientSpec::new(
            format!("https://{secret}.invalid/path"),
            secret,
            Rc::new(move || Some(secret.to_string())),
            factory(telegram_wire()),
        );
        let facts = PlatformBootstrapFacts {
            bound_profile: secret.to_string(),
            allowed_platforms: names(&["telegram", "signal"]),
            telegram: Some(spec),
            ..PlatformBootstrapFacts::default()
        };
        let error = bootstrap(facts).expect_err("an unsupported platform refuses the bootstrap");
        for rendered in [
            error.as_str().to_string(),
            error.message().to_string(),
            error.to_string(),
            format!("{error:?}"),
        ] {
            assert!(!rendered.contains(secret));
            assert!(!rendered.contains("https://"));
        }
    }

    #[test]
    fn registration_order_is_deterministic() {
        let log = Rc::new(RefCell::new(Vec::<String>::new()));
        let spec_for = |label: &'static str, wire: PlatformWireTransport| -> PlatformClientSpec {
            let seen = log.clone();
            let token: TokenProvider = Rc::new(move || {
                seen.borrow_mut().push(label.to_string());
                Some(TOKEN.to_string())
            });
            PlatformClientSpec::new("https://example.invalid", "bot-1", token, factory(wire))
        };
        let facts = PlatformBootstrapFacts {
            bound_profile: "default".to_string(),
            allowed_platforms: names(&["slack", "matrix", "telegram", "discord"]),
            telegram: Some(spec_for("telegram", telegram_wire())),
            discord: Some(spec_for("discord", discord_wire())),
            slack: Some(spec_for("slack", slack_wire())),
            matrix: Some(spec_for("matrix", matrix_wire())),
            turn_seam: None,
        };
        let router = bootstrap(facts).expect("all four platforms register");
        let sorted = names(&["discord", "matrix", "slack", "telegram"]);
        assert_eq!(router.platforms(), sorted);
        assert_eq!(*log.borrow(), sorted);
    }

    #[test]
    fn missing_spec_for_a_configured_platform_is_refused() {
        assert_eq!(
            bootstrap(facts_for(&["matrix"], None, None)).err(),
            Some(WireError::MissingSpec)
        );
    }

    #[test]
    fn a_wrong_transport_kind_is_refused() {
        let router = bootstrap(facts_for(
            &["telegram"],
            Some(client_spec(discord_wire(), present_token())),
            None,
        ));
        assert_eq!(router.err(), Some(WireError::TransportMismatch));
    }

    #[test]
    fn poll_loops_only_run_for_registered_platforms_and_respect_the_cap() {
        let router = bootstrap(facts_for(
            &["telegram"],
            Some(client_spec(telegram_wire(), present_token())),
            None,
        ))
        .expect("telegram registers");
        let ticks = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&ticks);
        let registered_tick = PollLoopSpec {
            platform: "telegram".to_string(),
            interval_ms: 5,
            tick: Box::new(move |_now: u64| {
                seen.fetch_add(1, Ordering::Relaxed);
                Ok(1)
            }),
        };
        let unregistered_tick = PollLoopSpec {
            platform: "slack".to_string(),
            interval_ms: 5,
            tick: Box::new(move |_now: u64| {
                panic!("an unregistered platform must never be polled");
            }),
        };
        let handles = spawn_poll_loops(
            &router,
            PollLoopFacts {
                specs: vec![registered_tick, unregistered_tick],
                stop: Arc::new(AtomicBool::new(false)),
                sleep: Arc::new(|_millis: u64| {}),
                clock: Arc::new(|| 0u64),
                max_ticks: 2,
            },
        );
        assert_eq!(handles.len(), 1);
        for handle in handles {
            handle.join().expect("poll thread completes");
        }
        assert_eq!(ticks.load(Ordering::Relaxed), 2);
    }
}
