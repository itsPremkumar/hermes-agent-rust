// Live, fail-closed IRC platform adapter transport shell for the Rust native gateway.
//
// This is the real transport shell for the IRC platform whose Python adapter lives at
// `plugins/platforms/irc/adapter.py`. It is deliberately a shell, not a client:
//
// - Every decision is made by the small PURE helpers in this file (`decide_ingress`,
//   `decide_outbound`, `decide_action`). They read no environment, socket, clock,
//   filesystem, process table or secret store; all facts are injected.
// - The impure edge is exactly ONE seam: `IrcTransport`. The adapter only ever
//   calls `send_line`/`act` on a transport the host injected at construction.
//   There is no default client and no fake success: with no transport, every
//   operation that would write to the wire refuses closed.
// - All config is injected through `IrcConfig` (server, nick, channels, allowlist,
//   profile, caps). Nothing here derives a home, reads an env var, opens a socket
//   or resolves a profile from process globals. The host binds the owning profile
//   scope before constructing the adapter.
//
// Field names mirror `rust/hermes_contracts/src/gateway_adapters.rs` and the IRC
// plugin: nicks are case-insensitive, channels are `#`/`&`/`+`/`!` targets, and
// the in-channel addressing rule is the pinned `nick:` / `nick,` / `nick ` form.
// The Python adapter's empty-allowlist means "allow all"; this shell intentionally
// fails closed instead: an empty allowlist admits nobody and `*` is an explicit
// operator opt-in. That divergence is a hardening choice, not a protocol change.
//
// No emitted decision or error ever contains a raw line, a message body, a nick,
// a channel, a tag or any config value: errors are a closed vocabulary of static
// sentences and raw identifiers are consumed only inside comparisons.
//
// E2E seam: this build cannot run cargo, so the parent compiles. The host must add
// `pub mod live_irc;` to `rust/hermes_backend/src/lib.rs`, then construct an
// `IrcAdapter` with a real `IrcTransport` from an IRC connection branch.

use std::rc::Rc;

// Bounds mirrored from the pinned Python adapter (`max_message_length` 450, IRC
// 510-byte line limit, NickServ/NICKLEN 30-ish; generous caps kept bounded here).
pub const MAX_IRC_LINE_BYTES: usize = 512;
pub const MAX_NAME_CHARS: usize = 64;
pub const MAX_ALLOWLIST_ENTRIES: usize = 256;
pub const MAX_TEXT_BYTES: usize = 450;
pub const MAX_LINES_PER_SEND: usize = 16;
pub const MAX_NAMES_PER_REPLY: usize = 512;
pub const MAX_TAG_CHARS: usize = 256;
// Cap required to send tagged PRIVMSG lines (`@tag=value PRIVMSG ...`).
pub const TAG_CAP: &str = "message-tags";

// --------------------------------------------------------------------------- //
// Closed error vocabulary (never carries a secret, raw line or config value)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrcError {
    NoTransport,
    UnboundProfile,
    NotConfigured,
    UnauthorizedSender,
    UnauthorizedChannel,
    MalformedLine,
    UnknownCommand,
    CapDenied,
    SendFailed,
}

impl IrcError {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoTransport => "no_transport",
            Self::UnboundProfile => "unbound_profile",
            Self::NotConfigured => "not_configured",
            Self::UnauthorizedSender => "unauthorized_sender",
            Self::UnauthorizedChannel => "unauthorized_channel",
            Self::MalformedLine => "malformed_line",
            Self::UnknownCommand => "unknown_command",
            Self::CapDenied => "cap_denied",
            Self::SendFailed => "send_failed",
        }
    }

    pub fn message(&self) -> &'static str {
        match self {
            Self::NoTransport => "refused: IRC transport unavailable",
            Self::UnboundProfile => "refused: profile is unbound",
            Self::NotConfigured => "refused: IRC server or nick is not configured",
            Self::UnauthorizedSender => "refused: sender is not allowlisted",
            Self::UnauthorizedChannel => "refused: channel is not allowlisted",
            Self::MalformedLine => "refused: IRC line is malformed",
            Self::UnknownCommand => "refused: unknown IRC command",
            Self::CapDenied => "refused: required IRC capability is absent",
            Self::SendFailed => "refused: IRC transport rejected the line",
        }
    }
}

impl std::fmt::Display for IrcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for IrcError {}

// --------------------------------------------------------------------------- //
// The one impure seam: an injected connection. No implementation opens a socket.
// --------------------------------------------------------------------------- //

pub trait IrcTransport {
    // Send one already-validated IRC line (no CRLF; the transport frames it).
    fn send_line(&self, line: &str) -> Result<(), IrcError>;
    // Act on the injected connection (PONG / JOIN / tagged sends). The default
    // shares the same wire seam so a fake only has to implement `send_line`.
    fn act(&self, line: &str) -> Result<(), IrcError> {
        self.send_line(line)
    }
}

// --------------------------------------------------------------------------- //
// Injected config and pure normalization helpers
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Default)]
pub struct IrcConfig {
    pub server: String,
    pub nick: String,
    pub channels: Vec<String>,
    pub allowed_nicks: Vec<String>,
    pub profile: String,
    pub caps: Vec<String>,
    // 0 selects the bounded Python default (450 payload bytes per line).
    pub max_line_bytes: usize,
}

fn normalize_profile(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("default") {
        return Some("default".to_string());
    }
    Some(trimmed.to_ascii_lowercase())
}

fn normalize_nick(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_NAME_CHARS {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_[]{}\\^".contains(&b))
    {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn normalize_channel(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() < 2 || trimmed.len() > MAX_NAME_CHARS {
        return None;
    }
    let bytes = trimmed.as_bytes();
    if !matches!(bytes[0], b'#' | b'&' | b'+' | b'!') {
        return None;
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_graphic() && *b != b',')
    {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn is_channel(target: &str) -> bool {
    normalize_channel(target).is_some()
}

// Trim, lowercase, drop blanks, sort, dedupe and BOUND. Used for the nick and
// channel allowlists and for capability names; `"*"` is kept as an explicit
// opt-in wildcard (an empty set always denies).
pub fn coerce_allow_set(raw: &[String]) -> Vec<String> {
    let mut values: Vec<String> = raw
        .iter()
        .take(MAX_ALLOWLIST_ENTRIES)
        .map(|entry| entry.trim().to_ascii_lowercase())
        .filter(|entry| !entry.is_empty())
        .collect();
    values.sort();
    values.dedup();
    values
}

pub fn admits_nick(allowed: &[String], candidate: &str) -> bool {
    let Some(nick) = normalize_nick(candidate) else {
        return false;
    };
    allowed
        .iter()
        .take(MAX_ALLOWLIST_ENTRIES)
        .any(|entry| entry == "*" || entry == &nick)
}

pub fn admits_channel(allowed: &[String], candidate: &str) -> bool {
    let Some(channel) = normalize_channel(candidate) else {
        return false;
    };
    allowed
        .iter()
        .take(MAX_ALLOWLIST_ENTRIES)
        .any(|entry| entry == "*" || entry == &channel)
}

pub fn has_cap(caps: &[String], name: &str) -> bool {
    let wanted = name.trim().to_ascii_lowercase();
    caps.iter()
        .take(MAX_ALLOWLIST_ENTRIES)
        .any(|cap| cap.trim().to_ascii_lowercase() == wanted)
}

fn valid_tags(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed.starts_with('@')
        && trimmed.len() <= MAX_TAG_CHARS
        && trimmed.bytes().all(|b| b > b' ' && b != 0x7f)
}

// Strip CR/LF (IRC command-injection vector) and NUL, trim, and fail closed when
// the cleaned body is empty or longer than the budget. Never truncates content.
fn clean_text(raw: &str, max_bytes: usize) -> Option<String> {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\r' | '\n' => cleaned.push(' '),
            '\0' => {}
            other => cleaned.push(other),
        }
    }
    let cleaned = cleaned.trim();
    if cleaned.is_empty() || cleaned.len() > max_bytes {
        return None;
    }
    Some(cleaned.to_string())
}

// Bound outbound content into <=max_bytes lines, preferring space boundaries.
// Returns no lines at all (fail closed) when it cannot fit inside max_chunks.
fn chunk_text(raw: &str, max_bytes: usize, max_chunks: usize) -> Vec<String> {
    if max_bytes == 0 || max_chunks == 0 {
        return Vec::new();
    }
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\r' | '\n' => cleaned.push(' '),
            '\0' => {}
            other => cleaned.push(other),
        }
    }
    let mut rest = cleaned.trim();
    let mut parts: Vec<String> = Vec::new();
    while !rest.is_empty() {
        if parts.len() >= max_chunks {
            return Vec::new();
        }
        if rest.len() <= max_bytes {
            parts.push(rest.trim().to_string());
            break;
        }
        let mut cut = max_bytes.min(rest.len());
        while cut > 0 && !rest.is_char_boundary(cut) {
            cut -= 1;
        }
        if cut == 0 {
            cut = rest.chars().next().map(char::len_utf8).unwrap_or(1);
        }
        let window = &rest[..cut];
        let split = window
            .rfind(' ')
            .filter(|idx| *idx >= cut / 2)
            .unwrap_or(cut);
        let piece = rest[..split].trim();
        if !piece.is_empty() {
            parts.push(piece.to_string());
        }
        rest = rest[split..].trim_start();
    }
    parts.retain(|part| !part.is_empty());
    parts
}

// --------------------------------------------------------------------------- //
// Parsing (pure): prefix / command / params, including a trailing `:` param
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrcLine {
    pub prefix: String,
    pub command: String,
    pub params: Vec<String>,
}

pub fn parse_line(raw: &str) -> Option<IrcLine> {
    let raw = raw.trim_end_matches(['\r', '\n']);
    if raw.is_empty() || raw.len() > MAX_IRC_LINE_BYTES {
        return None;
    }
    let (prefix, rest) = if let Some(after) = raw.strip_prefix(':') {
        let (prefix, rest) = after.split_once(' ')?;
        if prefix.is_empty() {
            return None;
        }
        (prefix.to_string(), rest)
    } else {
        (String::new(), raw)
    };
    if rest.trim().is_empty() {
        return None;
    }
    let (head, trailing) = match rest.find(" :") {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 2..])),
        None => (rest, None),
    };
    let mut words = head.split_whitespace();
    let command = words.next()?.to_string();
    let mut params: Vec<String> = words.map(str::to_string).collect();
    if let Some(trailing) = trailing {
        params.push(trailing.to_string());
    }
    Some(IrcLine {
        prefix,
        command,
        params,
    })
}

fn extract_nick(prefix: &str) -> String {
    prefix.split('!').next().unwrap_or("").to_string()
}

fn strip_ctcp(raw: &str) -> Option<String> {
    let action = "\u{0001}ACTION ";
    if !raw.starts_with('\u{0001}') {
        return Some(raw.to_string());
    }
    if raw.starts_with(action) && raw.ends_with('\u{0001}') && raw.len() > action.len() {
        return Some(raw[action.len()..raw.len() - 1].to_string());
    }
    None
}

fn strip_addressed(raw: &str, bot_nick_lower: &str) -> Option<String> {
    let lowered = raw.to_lowercase();
    for suffix in [":", ",", " "] {
        let prefix = format!("{bot_nick_lower}{suffix}");
        if lowered.starts_with(&prefix) {
            return Some(raw[prefix.len()..].trim_start().to_string());
        }
    }
    None
}

// --------------------------------------------------------------------------- //
// Pure ingress decision core
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatKind {
    Dm,
    Channel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundMessage {
    pub text: String,
    pub chat_id: String,
    pub chat_type: ChatKind,
    pub user_id: String,
    pub channel: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngressVerdict {
    Pong,
    Message(InboundMessage),
    Join(String),
    Part(String),
    Names { channel: String, names: Vec<String> },
    Ignored,
    Refused(IrcError),
}

#[derive(Debug, Clone, Default)]
pub struct IngressFacts {
    pub prefix: String,
    pub command: String,
    pub params: Vec<String>,
    pub bot_nick: String,
    pub server: String,
    pub profile: String,
    pub allowed_channels: Vec<String>,
    pub allowed_nicks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngressDecision {
    pub verdict: IngressVerdict,
    // The PONG payload the shell must send; never populated on a refusal.
    pub pong: Option<String>,
}

pub fn decide_ingress(facts: &IngressFacts) -> IngressDecision {
    let refuse = |err| IngressDecision {
        verdict: IngressVerdict::Refused(err),
        pong: None,
    };
    let ignored = || IngressDecision {
        verdict: IngressVerdict::Ignored,
        pong: None,
    };
    if normalize_profile(&facts.profile).is_none() {
        return refuse(IrcError::UnboundProfile);
    }
    if facts.server.trim().is_empty() || facts.bot_nick.trim().is_empty() {
        return refuse(IrcError::NotConfigured);
    }
    let command = facts.command.trim().to_ascii_uppercase();
    match command.as_str() {
        "PING" => {
            let token = match facts
                .params
                .first()
                .map(|param| clean_text(param, MAX_TEXT_BYTES))
            {
                Some(Some(token)) => token,
                Some(None) => return refuse(IrcError::MalformedLine),
                None => String::new(),
            };
            IngressDecision {
                verdict: IngressVerdict::Pong,
                pong: Some(token),
            }
        }
        "PRIVMSG" | "NOTICE" => {
            if facts.prefix.is_empty() || facts.params.len() < 2 {
                return refuse(IrcError::MalformedLine);
            }
            let sender = extract_nick(&facts.prefix);
            if normalize_nick(&sender).is_none() {
                return refuse(IrcError::MalformedLine);
            }
            let sender_lower = sender.to_ascii_lowercase();
            if sender_lower == facts.bot_nick {
                return ignored();
            }
            let target = facts.params[0].trim();
            let is_channel = is_channel(target);
            if is_channel {
                if !admits_channel(&facts.allowed_channels, target) {
                    return refuse(IrcError::UnauthorizedChannel);
                }
            } else if normalize_nick(target).as_deref() != Some(facts.bot_nick.as_str()) {
                return refuse(IrcError::MalformedLine);
            }
            let Some(body) = strip_ctcp(&facts.params[1]) else {
                return ignored();
            };
            let body = if is_channel {
                match strip_addressed(&body, &facts.bot_nick) {
                    Some(addressed) if !addressed.is_empty() => addressed,
                    _ => return ignored(),
                }
            } else {
                body
            };
            if !admits_nick(&facts.allowed_nicks, &sender) {
                return refuse(IrcError::UnauthorizedSender);
            }
            let Some(text) = clean_text(&body, MAX_TEXT_BYTES) else {
                return refuse(IrcError::MalformedLine);
            };
            let chat_id = if is_channel {
                target.to_ascii_lowercase()
            } else {
                sender_lower.clone()
            };
            IngressDecision {
                verdict: IngressVerdict::Message(InboundMessage {
                    text,
                    chat_id,
                    chat_type: if is_channel {
                        ChatKind::Channel
                    } else {
                        ChatKind::Dm
                    },
                    user_id: sender_lower,
                    channel: if is_channel {
                        Some(target.to_ascii_lowercase())
                    } else {
                        None
                    },
                }),
                pong: None,
            }
        }
        "JOIN" | "PART" => {
            if facts.params.is_empty() {
                return refuse(IrcError::MalformedLine);
            }
            let channel = facts.params[0].trim();
            if !admits_channel(&facts.allowed_channels, channel) {
                return refuse(IrcError::UnauthorizedChannel);
            }
            let channel = channel.to_ascii_lowercase();
            IngressDecision {
                verdict: if command == "JOIN" {
                    IngressVerdict::Join(channel)
                } else {
                    IngressVerdict::Part(channel)
                },
                pong: None,
            }
        }
        "353" => {
            let Some(channel) = facts.params.iter().find(|param| is_channel(param.as_str())) else {
                return refuse(IrcError::MalformedLine);
            };
            if !admits_channel(&facts.allowed_channels, channel) {
                return refuse(IrcError::UnauthorizedChannel);
            }
            let mut names: Vec<String> = Vec::new();
            if let Some(list) = facts.params.last() {
                for word in list.split_whitespace() {
                    if names.len() >= MAX_NAMES_PER_REPLY {
                        return refuse(IrcError::MalformedLine);
                    }
                    let bare = word.trim_start_matches(['@', '+', '~', '%', '&']);
                    if let Some(nick) = normalize_nick(bare) {
                        if !names.contains(&nick) {
                            names.push(nick);
                        }
                    }
                }
            }
            IngressDecision {
                verdict: IngressVerdict::Names {
                    channel: channel.to_ascii_lowercase(),
                    names,
                },
                pong: None,
            }
        }
        _ => refuse(IrcError::UnknownCommand),
    }
}

// --------------------------------------------------------------------------- //
// Pure outbound decision core
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, Default)]
pub struct OutboundMessage {
    pub target: String,
    pub text: String,
    pub profile: String,
    // When present, requires the `message-tags` capability.
    pub tags: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct OutboundFacts {
    pub bound_server: String,
    pub bound_nick: String,
    pub bound_profile: String,
    pub message_profile: String,
    pub transport_present: bool,
    pub target: String,
    pub text: String,
    pub tags: Option<String>,
    pub allowed_channels: Vec<String>,
    pub allowed_nicks: Vec<String>,
    pub caps: Vec<String>,
    pub max_line_bytes: usize,
    pub max_lines: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundVerdict {
    Admitted,
    RefusedUnboundProfile,
    RefusedForeignProfile,
    RefusedNotConfigured,
    RefusedNoTransport,
    RefusedUnauthorizedChannel,
    RefusedMalformedTarget,
    RefusedCapDenied,
    RefusedEmptyText,
    SendFailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundDecision {
    pub verdict: OutboundVerdict,
    // Final wire lines, ready for `IrcTransport::send_line`.
    pub lines: Vec<String>,
}

pub fn decide_outbound(facts: &OutboundFacts) -> OutboundDecision {
    let refuse = |verdict| OutboundDecision {
        verdict,
        lines: Vec::new(),
    };
    let Some(bound) = normalize_profile(&facts.bound_profile) else {
        return refuse(OutboundVerdict::RefusedUnboundProfile);
    };
    if facts.bound_server.trim().is_empty() || facts.bound_nick.trim().is_empty() {
        return refuse(OutboundVerdict::RefusedNotConfigured);
    }
    if !facts.transport_present {
        return refuse(OutboundVerdict::RefusedNoTransport);
    }
    match normalize_profile(&facts.message_profile) {
        None => return refuse(OutboundVerdict::RefusedUnboundProfile),
        Some(profile) if profile != bound => {
            return refuse(OutboundVerdict::RefusedForeignProfile);
        }
        Some(_) => {}
    }
    let target = facts.target.trim();
    let target_norm = if is_channel(target) {
        if !admits_channel(&facts.allowed_channels, target) {
            return refuse(OutboundVerdict::RefusedUnauthorizedChannel);
        }
        target.to_ascii_lowercase()
    } else {
        match normalize_nick(target) {
            Some(nick) => nick,
            None => return refuse(OutboundVerdict::RefusedMalformedTarget),
        }
    };
    let tag_prefix = match &facts.tags {
        None => String::new(),
        Some(tags) => {
            if !has_cap(&facts.caps, TAG_CAP) || !valid_tags(tags) {
                return refuse(OutboundVerdict::RefusedCapDenied);
            }
            format!("{} ", tags.trim())
        }
    };
    let budget = if facts.max_line_bytes == 0 {
        MAX_TEXT_BYTES
    } else {
        facts.max_line_bytes.min(MAX_TEXT_BYTES)
    };
    let lines = chunk_text(&facts.text, budget, facts.max_lines.min(MAX_LINES_PER_SEND));
    if lines.is_empty() {
        return refuse(OutboundVerdict::RefusedEmptyText);
    }
    let wire = lines
        .into_iter()
        .map(|line| format!("{}PRIVMSG {} :{}", tag_prefix, target_norm, line))
        .collect();
    OutboundDecision {
        verdict: OutboundVerdict::Admitted,
        lines: wire,
    }
}

// --------------------------------------------------------------------------- //
// Pure action decision core (cap-gated JOIN / NOTICE / tagged PRIVMSG)
// --------------------------------------------------------------------------- //

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrcAction {
    Join {
        channel: String,
    },
    Notice {
        target: String,
        text: String,
    },
    TaggedPrivmsg {
        target: String,
        text: String,
        tags: String,
    },
}

#[derive(Debug, Clone)]
pub struct ActionFacts {
    pub bound_server: String,
    pub bound_nick: String,
    pub bound_profile: String,
    pub transport_present: bool,
    pub caps: Vec<String>,
    pub allowed_channels: Vec<String>,
    pub allowed_nicks: Vec<String>,
    pub max_line_bytes: usize,
    pub action: IrcAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionVerdict {
    Performed,
    RefusedUnboundProfile,
    RefusedNotConfigured,
    RefusedNoTransport,
    RefusedUnauthorizedChannel,
    RefusedMalformed,
    RefusedCapDenied,
    RefusedEmptyText,
    SendFailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionDecision {
    pub verdict: ActionVerdict,
    pub line: Option<String>,
}

fn action_target(target: &str, channels: &[String], _nicks: &[String]) -> Option<String> {
    let trimmed = target.trim();
    if is_channel(trimmed) {
        if admits_channel(channels, trimmed) {
            Some(trimmed.to_ascii_lowercase())
        } else {
            None
        }
    } else {
        normalize_nick(trimmed)
    }
}

pub fn decide_action(facts: &ActionFacts) -> ActionDecision {
    let refuse = |verdict| ActionDecision {
        verdict,
        line: None,
    };
    if normalize_profile(&facts.bound_profile).is_none() {
        return refuse(ActionVerdict::RefusedUnboundProfile);
    }
    if facts.bound_server.trim().is_empty() || facts.bound_nick.trim().is_empty() {
        return refuse(ActionVerdict::RefusedNotConfigured);
    }
    if !facts.transport_present {
        return refuse(ActionVerdict::RefusedNoTransport);
    }
    let budget = if facts.max_line_bytes == 0 {
        MAX_TEXT_BYTES
    } else {
        facts.max_line_bytes.min(MAX_TEXT_BYTES)
    };
    let line = match &facts.action {
        IrcAction::Join { channel } => {
            if !admits_channel(&facts.allowed_channels, channel) {
                return refuse(ActionVerdict::RefusedUnauthorizedChannel);
            }
            format!("JOIN {}", channel.trim().to_ascii_lowercase())
        }
        IrcAction::Notice { target, text } => {
            let trimmed = target.trim();
            if is_channel(trimmed) && !admits_channel(&facts.allowed_channels, trimmed) {
                return refuse(ActionVerdict::RefusedUnauthorizedChannel);
            }
            let Some(target_norm) =
                action_target(trimmed, &facts.allowed_channels, &facts.allowed_nicks)
            else {
                return refuse(ActionVerdict::RefusedMalformed);
            };
            let Some(text) = clean_text(text, budget) else {
                return refuse(ActionVerdict::RefusedEmptyText);
            };
            format!("NOTICE {target_norm} :{text}")
        }
        IrcAction::TaggedPrivmsg { target, text, tags } => {
            if !has_cap(&facts.caps, TAG_CAP) || !valid_tags(tags) {
                return refuse(ActionVerdict::RefusedCapDenied);
            }
            let trimmed = target.trim();
            if is_channel(trimmed) && !admits_channel(&facts.allowed_channels, trimmed) {
                return refuse(ActionVerdict::RefusedUnauthorizedChannel);
            }
            let Some(target_norm) =
                action_target(trimmed, &facts.allowed_channels, &facts.allowed_nicks)
            else {
                return refuse(ActionVerdict::RefusedMalformed);
            };
            let Some(text) = clean_text(text, budget) else {
                return refuse(ActionVerdict::RefusedEmptyText);
            };
            format!("{} PRIVMSG {} :{}", tags.trim(), target_norm, text)
        }
    };
    ActionDecision {
        verdict: ActionVerdict::Performed,
        line: Some(line),
    }
}

// --------------------------------------------------------------------------- //
// The shell: config bound once, transport injected, decisions delegated
// --------------------------------------------------------------------------- //

struct BoundConfig {
    server: String,
    nick_lower: String,
    channels: Vec<String>,
    allowed_nicks: Vec<String>,
    profile: String,
    caps: Vec<String>,
    max_line_bytes: usize,
}

impl BoundConfig {
    fn from_config(config: IrcConfig) -> Self {
        let max_line_bytes = if config.max_line_bytes == 0 {
            MAX_TEXT_BYTES
        } else {
            config.max_line_bytes.min(MAX_TEXT_BYTES)
        };
        Self {
            server: config.server.trim().to_string(),
            nick_lower: config.nick.trim().to_ascii_lowercase(),
            channels: coerce_allow_set(&config.channels),
            allowed_nicks: coerce_allow_set(&config.allowed_nicks),
            profile: normalize_profile(&config.profile).unwrap_or_default(),
            caps: coerce_allow_set(&config.caps),
            max_line_bytes,
        }
    }
}

pub struct IrcAdapter {
    config: BoundConfig,
    transport: Option<Rc<dyn IrcTransport>>,
}

impl std::fmt::Debug for IrcAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IrcAdapter")
            .field("profile", &self.config.profile)
            .field("transport_present", &self.transport.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchResult {
    pub verdict: OutboundVerdict,
    pub sent: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionOutcome {
    pub verdict: ActionVerdict,
    pub sent: usize,
}

impl IrcAdapter {
    // No transport: every action that would write to the wire refuses closed.
    pub fn new(config: IrcConfig) -> Self {
        Self {
            config: BoundConfig::from_config(config),
            transport: None,
        }
    }

    pub fn with_transport(config: IrcConfig, transport: Rc<dyn IrcTransport>) -> Self {
        Self {
            config: BoundConfig::from_config(config),
            transport: Some(transport),
        }
    }

    pub fn profile(&self) -> &str {
        &self.config.profile
    }

    pub fn has_transport(&self) -> bool {
        self.transport.is_some()
    }

    fn ingress_facts(&self, line: IrcLine) -> IngressFacts {
        IngressFacts {
            prefix: line.prefix,
            command: line.command,
            params: line.params,
            bot_nick: self.config.nick_lower.clone(),
            server: self.config.server.clone(),
            profile: self.config.profile.clone(),
            allowed_channels: self.config.channels.clone(),
            allowed_nicks: self.config.allowed_nicks.clone(),
        }
    }

    fn outbound_facts(&self, message: &OutboundMessage) -> OutboundFacts {
        OutboundFacts {
            bound_server: self.config.server.clone(),
            bound_nick: self.config.nick_lower.clone(),
            bound_profile: self.config.profile.clone(),
            message_profile: message.profile.clone(),
            transport_present: self.transport.is_some(),
            target: message.target.clone(),
            text: message.text.clone(),
            tags: message.tags.clone(),
            allowed_channels: self.config.channels.clone(),
            allowed_nicks: self.config.allowed_nicks.clone(),
            caps: self.config.caps.clone(),
            max_line_bytes: self.config.max_line_bytes,
            max_lines: MAX_LINES_PER_SEND,
        }
    }

    fn action_facts(&self, action: IrcAction) -> ActionFacts {
        ActionFacts {
            bound_server: self.config.server.clone(),
            bound_nick: self.config.nick_lower.clone(),
            bound_profile: self.config.profile.clone(),
            transport_present: self.transport.is_some(),
            caps: self.config.caps.clone(),
            allowed_channels: self.config.channels.clone(),
            allowed_nicks: self.config.allowed_nicks.clone(),
            max_line_bytes: self.config.max_line_bytes,
            action,
        }
    }

    // Parse, delegate every decision to the pure core, then execute the one
    // allowed side effect (a PONG) through the injected connection.
    pub fn handle_line(&self, raw: &str) -> IngressVerdict {
        let Some(line) = parse_line(raw) else {
            return IngressVerdict::Refused(IrcError::MalformedLine);
        };
        let decision = decide_ingress(&self.ingress_facts(line));
        if let Some(token) = decision.pong {
            let pong = format!("PONG :{token}");
            let sent = match self.transport.as_ref() {
                Some(transport) => transport.act(&pong),
                None => Err(IrcError::NoTransport),
            };
            if let Err(error) = sent {
                return IngressVerdict::Refused(error);
            }
        }
        decision.verdict
    }

    // Admit through the pure core FIRST; only then touch the transport.
    pub fn dispatch(&self, message: &OutboundMessage) -> DispatchResult {
        let decision = decide_outbound(&self.outbound_facts(message));
        let verdict = decision.verdict;
        if verdict != OutboundVerdict::Admitted {
            return DispatchResult { verdict, sent: 0 };
        }
        let Some(transport) = self.transport.as_ref() else {
            return DispatchResult {
                verdict: OutboundVerdict::RefusedNoTransport,
                sent: 0,
            };
        };
        let mut sent = 0usize;
        for line in decision.lines {
            match transport.send_line(&line) {
                Ok(()) => sent += 1,
                Err(_) => {
                    return DispatchResult {
                        verdict: OutboundVerdict::SendFailed,
                        sent,
                    };
                }
            }
        }
        DispatchResult {
            verdict: OutboundVerdict::Admitted,
            sent,
        }
    }

    pub fn act(&self, action: IrcAction) -> ActionOutcome {
        let decision = decide_action(&self.action_facts(action));
        let verdict = decision.verdict;
        if verdict != ActionVerdict::Performed {
            return ActionOutcome { verdict, sent: 0 };
        }
        let Some(line) = decision.line else {
            return ActionOutcome {
                verdict: ActionVerdict::RefusedMalformed,
                sent: 0,
            };
        };
        let Some(transport) = self.transport.as_ref() else {
            return ActionOutcome {
                verdict: ActionVerdict::RefusedNoTransport,
                sent: 0,
            };
        };
        match transport.act(&line) {
            Ok(()) => ActionOutcome {
                verdict: ActionVerdict::Performed,
                sent: 1,
            },
            Err(_) => ActionOutcome {
                verdict: ActionVerdict::SendFailed,
                sent: 0,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct FakeTransport {
        lines: RefCell<Vec<String>>,
        fail: bool,
    }

    impl FakeTransport {
        fn new() -> Self {
            Self {
                lines: RefCell::new(Vec::new()),
                fail: false,
            }
        }

        fn failing() -> Self {
            Self {
                lines: RefCell::new(Vec::new()),
                fail: true,
            }
        }

        fn lines(&self) -> Vec<String> {
            self.lines.borrow().clone()
        }
    }

    impl IrcTransport for FakeTransport {
        fn send_line(&self, line: &str) -> Result<(), IrcError> {
            if self.fail {
                return Err(IrcError::SendFailed);
            }
            self.lines.borrow_mut().push(line.to_string());
            Ok(())
        }
    }

    fn config() -> IrcConfig {
        IrcConfig {
            server: "irc.example.test".into(),
            nick: "hermes-bot".into(),
            channels: vec!["#hermes".into()],
            allowed_nicks: vec!["alice".into()],
            profile: "default".into(),
            caps: vec![TAG_CAP.into()],
            max_line_bytes: 0,
        }
    }

    fn outbound(target: &str, text: &str) -> OutboundMessage {
        OutboundMessage {
            target: target.into(),
            text: text.into(),
            profile: "default".into(),
            tags: None,
        }
    }

    #[test]
    fn private_message_admitted_from_allowlisted_sender() {
        let transport = Rc::new(FakeTransport::new());
        let adapter = IrcAdapter::with_transport(config(), transport);
        let verdict = adapter.handle_line(":alice!u@host PRIVMSG hermes-bot :hello there");
        let message = match verdict {
            IngressVerdict::Message(message) => message,
            other => panic!("expected an admitted message, got {other:?}"),
        };
        assert_eq!(message.text, "hello there");
        assert_eq!(message.chat_id, "alice");
        assert_eq!(message.chat_type, ChatKind::Dm);
        assert_eq!(message.user_id, "alice");
        assert_eq!(message.channel, None);
    }

    #[test]
    fn notice_from_allowlisted_sender_is_admitted() {
        let adapter = IrcAdapter::with_transport(config(), Rc::new(FakeTransport::new()));
        let verdict = adapter.handle_line(":alice!u@host NOTICE hermes-bot :heads up");
        let message = match verdict {
            IngressVerdict::Message(message) => message,
            other => panic!("expected an admitted notice, got {other:?}"),
        };
        assert_eq!(message.text, "heads up");
        assert_eq!(message.chat_type, ChatKind::Dm);
    }

    #[test]
    fn unauthorized_sender_and_unknown_command_refuse_closed() {
        let adapter = IrcAdapter::with_transport(config(), Rc::new(FakeTransport::new()));
        assert_eq!(
            adapter.handle_line(":mallory!u@host PRIVMSG hermes-bot :hi"),
            IngressVerdict::Refused(IrcError::UnauthorizedSender)
        );
        assert_eq!(
            adapter.handle_line(":alice!u@host WHATEVER x"),
            IngressVerdict::Refused(IrcError::UnknownCommand)
        );
        assert_eq!(
            adapter.handle_line(""),
            IngressVerdict::Refused(IrcError::MalformedLine)
        );
    }

    #[test]
    fn channel_allowlist_and_addressing_are_case_insensitive() {
        let adapter = IrcAdapter::with_transport(config(), Rc::new(FakeTransport::new()));
        let verdict = adapter.handle_line(":ALICE!u@host PRIVMSG #HERMES :HERMES-BOT: deploy now");
        let message = match verdict {
            IngressVerdict::Message(message) => message,
            other => panic!("expected an admitted channel message, got {other:?}"),
        };
        assert_eq!(message.text, "deploy now");
        assert_eq!(message.chat_type, ChatKind::Channel);
        assert_eq!(message.chat_id, "#hermes");
        assert_eq!(message.channel.as_deref(), Some("#hermes"));
        assert_eq!(
            adapter.handle_line(":alice!u@host PRIVMSG #other :hermes-bot: hi"),
            IngressVerdict::Refused(IrcError::UnauthorizedChannel)
        );
        // A channel message that never addresses the bot opens no turn.
        assert_eq!(
            adapter.handle_line(":alice!u@host PRIVMSG #hermes :just chatting"),
            IngressVerdict::Ignored
        );
    }

    #[test]
    fn ping_is_answered_with_pong_over_the_injected_transport() {
        let transport = Rc::new(FakeTransport::new());
        let adapter = IrcAdapter::with_transport(config(), transport.clone());
        assert_eq!(adapter.handle_line("PING :abc123"), IngressVerdict::Pong);
        assert_eq!(transport.lines(), vec!["PONG :abc123".to_string()]);
    }

    #[test]
    fn tagged_action_is_cap_gated() {
        let transport = Rc::new(FakeTransport::new());
        let adapter = IrcAdapter::with_transport(config(), transport.clone());
        let action = IrcAction::TaggedPrivmsg {
            target: "alice".into(),
            text: "hi".into(),
            tags: "@label=hermes".into(),
        };
        let outcome = adapter.act(action.clone());
        assert_eq!(outcome.verdict, ActionVerdict::Performed);
        assert_eq!(outcome.sent, 1);
        assert_eq!(
            transport.lines(),
            vec!["@label=hermes PRIVMSG alice :hi".to_string()]
        );

        let mut without_cap = config();
        without_cap.caps.clear();
        let denied_transport = Rc::new(FakeTransport::new());
        let denied = IrcAdapter::with_transport(without_cap, denied_transport.clone());
        assert_eq!(denied.act(action).verdict, ActionVerdict::RefusedCapDenied);
        assert!(denied_transport.lines().is_empty());
    }

    #[test]
    fn missing_transport_refuses_dispatch_and_pong() {
        let adapter = IrcAdapter::new(config());
        assert!(!adapter.has_transport());
        assert_eq!(adapter.profile(), "default");
        let result = adapter.dispatch(&outbound("alice", "hi"));
        assert_eq!(result.verdict, OutboundVerdict::RefusedNoTransport);
        assert_eq!(result.sent, 0);
        assert_eq!(
            adapter.handle_line("PING :x"),
            IngressVerdict::Refused(IrcError::NoTransport)
        );
    }

    #[test]
    fn errors_never_echo_raw_secrets_or_payloads() {
        let transport = Rc::new(FakeTransport::new());
        let adapter = IrcAdapter::with_transport(config(), transport);
        let verdict = adapter.handle_line("WATCH s3cr3t-token-value");
        let IngressVerdict::Refused(error) = &verdict else {
            panic!("expected a refusal, got {verdict:?}");
        };
        assert!(!error.message().contains("s3cr3t-token-value"));
        assert!(!format!("{verdict:?}").contains("s3cr3t-token-value"));

        let result = adapter.dispatch(&outbound("#not-allowed", "s3cr3t-token-value"));
        assert_eq!(result.verdict, OutboundVerdict::RefusedUnauthorizedChannel);
        assert!(!format!("{result:?}").contains("s3cr3t-token-value"));

        let failing = Rc::new(FakeTransport::failing());
        let failing_adapter = IrcAdapter::with_transport(config(), failing);
        let failed = failing_adapter.dispatch(&outbound("alice", "s3cr3t-token-value"));
        assert_eq!(failed.verdict, OutboundVerdict::SendFailed);
        assert!(!format!("{failed:?}").contains("s3cr3t-token-value"));
    }

    #[test]
    fn pure_helpers_are_bounded_and_case_insensitive() {
        let allow = coerce_allow_set(&[" Alice ".into(), "alice".into(), "".into(), "*".into()]);
        assert_eq!(allow, vec!["*".to_string(), "alice".to_string()]);
        assert!(admits_nick(&allow, "ALICE"));
        assert!(admits_nick(&allow, "mallory"));
        assert!(!admits_nick(&[], "alice"));
        assert!(admits_channel(
            &coerce_allow_set(&["#hermes".into()]),
            "#HERMES"
        ));
        assert!(!admits_channel(
            &coerce_allow_set(&["#hermes".into()]),
            "#other"
        ));
        assert!(!is_channel("hermes-bot"));
        assert!(has_cap(
            &coerce_allow_set(&["Message-Tags".into()]),
            TAG_CAP
        ));
        assert_eq!(normalize_profile(" DEFAULT "), Some("default".to_string()));
        assert_eq!(normalize_profile(" "), None);
        assert_eq!(
            parse_line(":srv 353 bot = #hermes :alice @bob +carol"),
            Some(IrcLine {
                prefix: "srv".into(),
                command: "353".into(),
                params: vec![
                    "bot".into(),
                    "=".into(),
                    "#hermes".into(),
                    "alice @bob +carol".into()
                ],
            })
        );
    }

    #[test]
    fn names_join_part_and_injection_sanitizing() {
        let adapter = IrcAdapter::with_transport(config(), Rc::new(FakeTransport::new()));
        assert_eq!(
            adapter.handle_line(":srv 353 bot = #hermes :alice @bob +carol"),
            IngressVerdict::Names {
                channel: "#hermes".into(),
                names: vec!["alice".into(), "bob".into(), "carol".into()],
            }
        );
        assert_eq!(
            adapter.handle_line(":alice!u@host JOIN #hermes"),
            IngressVerdict::Join("#hermes".into())
        );
        assert_eq!(
            adapter.handle_line(":alice!u@host PART #hermes"),
            IngressVerdict::Part("#hermes".into())
        );
        // CRLF and NUL are injection vectors: every CR/LF becomes one space (so a
        // CRLF pair yields two) and NUL is dropped. This mirrors the Python plugin's
        // _strip_irc_control_chars; no whitespace normalization is intended.
        let verdict =
            adapter.handle_line(":alice!u@host PRIVMSG hermes-bot :ok\r\nQUIT :in\0jected");
        let message = match verdict {
            IngressVerdict::Message(message) => message,
            other => panic!("expected a sanitized message, got {other:?}"),
        };
        assert_eq!(message.text, "ok  QUIT :injected");
        assert!(!message.text.contains('\r'));
        assert!(!message.text.contains('\n'));
        assert!(!message.text.contains('\0'));
    }

    #[test]
    fn outbound_admission_checks_profile_target_and_budget() {
        let transport = Rc::new(FakeTransport::new());
        let adapter = IrcAdapter::with_transport(config(), transport.clone());
        let result = adapter.dispatch(&outbound("alice", "hello"));
        assert_eq!(result.verdict, OutboundVerdict::Admitted);
        assert_eq!(result.sent, 1);
        assert_eq!(transport.lines(), vec!["PRIVMSG alice :hello".to_string()]);

        let mut foreign = outbound("alice", "hello");
        foreign.profile = "other".into();
        assert_eq!(
            adapter.dispatch(&foreign).verdict,
            OutboundVerdict::RefusedForeignProfile
        );
        assert_eq!(
            adapter.dispatch(&outbound("bad target", "hello")).verdict,
            OutboundVerdict::RefusedMalformedTarget
        );
        assert_eq!(
            adapter.dispatch(&outbound("alice", "   ")).verdict,
            OutboundVerdict::RefusedEmptyText
        );
        assert_eq!(
            adapter.dispatch(&outbound("#other", "hello")).verdict,
            OutboundVerdict::RefusedUnauthorizedChannel
        );

        let mut unbound = config();
        unbound.profile = "  ".into();
        let unbound_adapter = IrcAdapter::with_transport(unbound, Rc::new(FakeTransport::new()));
        assert_eq!(
            unbound_adapter
                .dispatch(&outbound("alice", "hello"))
                .verdict,
            OutboundVerdict::RefusedUnboundProfile
        );
    }
}
