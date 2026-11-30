// Live email platform adapter transport shell.
//
// This is the Rust counterpart of plugins/platforms/email/adapter.py at the
// ingress/egress boundary only: a typed, injected IMAP-poll / SMTP-send seam,
// explicit configuration, and a deterministic admission screen. Every external
// fact is injected by the host. This module reads no environment variable, no
// file, no clock and no socket; the transport trait is the sole I/O door.
//
// Invariants:
// * An unbound profile, a missing transport, an unknown sender, an oversized
//   attachment or a bad subject fail closed. No default widens admission.
// * Every error and refusal is a static, closed-vocabulary variant. No sender,
//   address, subject, secret, filesystem path or transport detail is echoed.
// * Screening is a small pure function, and batches keep transport order: no
//   sorting, hashing or dedup happens here.
// * The generated contract mirror (hermes_contracts::gateway_adapters) has no
//   email row and is deliberately not hand-edited; this module owns its own
//   explicit message/outbound shapes and does not claim contract parity.
//
// HOST WIRING (done by the parent, not here):
// * declare `pub mod live_email;` in src/lib.rs;
// * construct an EmailAdapter with a real EmailTransport implementation that
//   owns IMAP/SMTP, credentials and TLS;
// * poll, screen and dispatch from the owning profile's bound activity scope.

#![deny(warnings)]

use std::rc::Rc;

use thiserror::Error;

// Adapter identity. "imap+smtp" mirrors the Python adapter's two live legs; it
// is a label only, not a live client declaration.
pub const ADAPTER_NAME: &str = "email";
pub const TRANSPORT_LABEL: &str = "imap+smtp";

pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 15;
// RFC 5322 caps a header line at 998 chars; the Python adapter caps the body at
// 50_000 chars. Only the subject cap is screened here.
pub const DEFAULT_MAX_SUBJECT_CHARS: usize = 998;
pub const DEFAULT_MAX_ATTACHMENT_BYTES: u64 = 25 * 1024 * 1024;
pub const DEFAULT_MAX_ATTACHMENTS: usize = 10;

// Automated senders mirrored from plugins/platforms/email/adapter.py. A match is
// checked on the ASCII-lowercased bare address, never on a display name.
const AUTOMATED_SENDER_PATTERNS: &[&str] = &[
    "noreply",
    "no-reply",
    "no_reply",
    "donotreply",
    "do-not-reply",
    "mailer-daemon",
    "postmaster",
    "bounce",
    "notifications@",
    "automated@",
    "auto-confirm",
    "auto-reply",
    "automailer",
];

// Closed error vocabulary for construction, polling and dispatch. No variant
// carries a value, so no caller-supplied text can escape through Display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum EmailError {
    #[error("email: invalid adapter configuration")]
    InvalidConfig,
    #[error("email: profile scope is unbound")]
    UnboundProfile,
    #[error("email: no transport is bound")]
    MissingTransport,
    #[error("email: cross-profile delivery refused")]
    CrossProfile,
    #[error("email: message refused by admission policy")]
    ScreenRefused,
    #[error("email: transport refused the operation")]
    TransportRefused,
}

// Closed refusal vocabulary for ingress. Reasons are static; the rejected
// sender, subject and attachment metadata are never carried into a verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum IngressRefusal {
    #[error("email: profile scope is unbound")]
    UnboundProfile,
    #[error("email: no transport is bound")]
    MissingTransport,
    #[error("email: sender is empty")]
    EmptySender,
    #[error("email: sender is this mailbox")]
    SelfSender,
    #[error("email: sender is automated")]
    AutomatedSender,
    #[error("email: sender is not allowed")]
    UnknownSender,
    #[error("email: subject exceeds the configured cap")]
    SubjectTooLong,
    #[error("email: too many attachments")]
    TooManyAttachments,
    #[error("email: attachment exceeds the configured byte cap")]
    AttachmentTooLarge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngressVerdict {
    Admit,
    Refused(IngressRefusal),
}

impl IngressVerdict {
    pub fn is_admitted(self) -> bool {
        matches!(self, IngressVerdict::Admit)
    }

    pub fn refusal(self) -> Option<IngressRefusal> {
        match self {
            IngressVerdict::Admit => None,
            IngressVerdict::Refused(reason) => Some(reason),
        }
    }
}

// An explicitly bound profile. There is no implicit default: an empty or
// whitespace-only name is an unbound scope, never a fallback to "default".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailProfile {
    name: String,
}

impl EmailProfile {
    pub fn bind(name: impl Into<String>) -> Result<Self, EmailError> {
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(EmailError::UnboundProfile);
        }
        Ok(Self {
            name: trimmed.to_string(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

// All reach limits are explicit. No Default impl quietly admits an unbounded
// attachment or an unbounded subject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmailCaps {
    pub max_subject_chars: usize,
    pub max_attachment_bytes: u64,
    pub max_attachments: usize,
}

impl EmailCaps {
    pub fn new(
        max_subject_chars: usize,
        max_attachment_bytes: u64,
        max_attachments: usize,
    ) -> Self {
        Self {
            max_subject_chars,
            max_attachment_bytes,
            max_attachments,
        }
    }
}

// Explicit account addresses, sender allowlist, scheduler interval, bound
// profile and caps. Nothing here is read from env, config.yaml or .env.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailConfig {
    pub addresses: Vec<String>,
    pub allowlist: Vec<String>,
    pub poll_interval_secs: u64,
    pub profile: Option<EmailProfile>,
    pub caps: EmailCaps,
}

impl EmailConfig {
    pub fn new(
        addresses: Vec<String>,
        allowlist: Vec<String>,
        poll_interval_secs: u64,
        profile: Option<EmailProfile>,
        caps: EmailCaps,
    ) -> Self {
        Self {
            addresses,
            allowlist,
            poll_interval_secs,
            profile,
            caps,
        }
    }
}

// Attachment metadata only. This module never decodes MIME, caches a file or
// opens a path derived from filename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailAttachment {
    pub filename: String,
    pub media_type: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailMessage {
    pub message_id: String,
    pub sender: String,
    pub subject: String,
    pub body: String,
    pub attachments: Vec<EmailAttachment>,
}

impl EmailMessage {
    pub fn new(
        message_id: impl Into<String>,
        sender: impl Into<String>,
        subject: impl Into<String>,
        body: impl Into<String>,
        attachments: Vec<EmailAttachment>,
    ) -> Self {
        Self {
            message_id: message_id.into(),
            sender: sender.into(),
            subject: subject.into(),
            body: body.into(),
            attachments,
        }
    }
}

// Outbound mail. The profile stamp must be the adapter's bound profile; a
// missing or different stamp is a cross-profile refusal, never a send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundEmail {
    pub to: String,
    pub subject: String,
    pub body: String,
    pub profile: Option<EmailProfile>,
}

impl OutboundEmail {
    pub fn new(
        to: impl Into<String>,
        subject: impl Into<String>,
        body: impl Into<String>,
        profile: Option<EmailProfile>,
    ) -> Self {
        Self {
            to: to.into(),
            subject: subject.into(),
            body: body.into(),
            profile,
        }
    }
}

// The one I/O seam. Implementations own IMAP/SMTP, credentials and TLS; none of
// that lives in this module. Production wiring with no client uses
// NoEmailTransport, which refuses every call.
pub trait EmailTransport {
    fn poll(&self) -> Result<Vec<EmailMessage>, EmailError>;
    fn send(&self, email: &OutboundEmail) -> Result<(), EmailError>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct NoEmailTransport;

impl EmailTransport for NoEmailTransport {
    fn poll(&self) -> Result<Vec<EmailMessage>, EmailError> {
        Err(EmailError::MissingTransport)
    }

    fn send(&self, _email: &OutboundEmail) -> Result<(), EmailError> {
        Err(EmailError::MissingTransport)
    }
}

// ASCII-only case folding, matching the Python adapter's str.translate table:
// unicode folds such as U+212A KELVIN SIGN must not alias an allowlisted address.
fn ascii_lower(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_uppercase() {
                ch.to_ascii_lowercase()
            } else {
                ch
            }
        })
        .collect()
}

fn list_contains(candidate: &str, list: &[String]) -> bool {
    let needle = ascii_lower(candidate.trim());
    !needle.is_empty() && list.iter().any(|entry| ascii_lower(entry.trim()) == needle)
}

fn valid_address(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        return false;
    }
    match value.split_once('@') {
        Some((local, domain)) => !local.is_empty() && !domain.is_empty() && !domain.contains('@'),
        None => false,
    }
}

// The whole admission decision for one message, as a pure function. Checks run
// in a fixed order so a message with several faults always yields the same
// first reason: sender identity, automated origin, allowlist, subject, count,
// then per-attachment size.
pub fn screen_inbound(
    message: &EmailMessage,
    addresses: &[String],
    allowlist: &[String],
    caps: &EmailCaps,
) -> IngressVerdict {
    let sender = message.sender.trim();
    if sender.is_empty() {
        return IngressVerdict::Refused(IngressRefusal::EmptySender);
    }
    if list_contains(sender, addresses) {
        return IngressVerdict::Refused(IngressRefusal::SelfSender);
    }
    let folded = ascii_lower(sender);
    if AUTOMATED_SENDER_PATTERNS
        .iter()
        .any(|pattern| folded.contains(pattern))
    {
        return IngressVerdict::Refused(IngressRefusal::AutomatedSender);
    }
    if !list_contains(sender, allowlist) {
        return IngressVerdict::Refused(IngressRefusal::UnknownSender);
    }
    if message.subject.chars().count() > caps.max_subject_chars {
        return IngressVerdict::Refused(IngressRefusal::SubjectTooLong);
    }
    if message.attachments.len() > caps.max_attachments {
        return IngressVerdict::Refused(IngressRefusal::TooManyAttachments);
    }
    if message
        .attachments
        .iter()
        .any(|attachment| attachment.size_bytes > caps.max_attachment_bytes)
    {
        return IngressVerdict::Refused(IngressRefusal::AttachmentTooLarge);
    }
    IngressVerdict::Admit
}

// The live shell. No timer is started and no wall-clock value is read; the host
// owns scheduling from config.poll_interval_secs.
pub struct EmailAdapter {
    config: EmailConfig,
    transport: Option<Rc<dyn EmailTransport>>,
}

impl std::fmt::Debug for EmailAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmailAdapter")
            .field("profile", &self.config.profile)
            .field("has_transport", &self.transport.is_some())
            .finish_non_exhaustive()
    }
}

impl EmailAdapter {
    // Structural validation only. A missing profile binding is accepted here
    // and refused at every operation, so an unbound adapter can never act.
    pub fn new(
        config: EmailConfig,
        transport: Option<Rc<dyn EmailTransport>>,
    ) -> Result<Self, EmailError> {
        if config.addresses.is_empty()
            || config.poll_interval_secs == 0
            || config.caps.max_subject_chars == 0
            || config.caps.max_attachment_bytes == 0
            || config.caps.max_attachments == 0
            || config.addresses.iter().any(|a| !valid_address(a))
            || config.allowlist.iter().any(|a| !valid_address(a))
        {
            return Err(EmailError::InvalidConfig);
        }
        Ok(Self { config, transport })
    }

    pub fn config(&self) -> &EmailConfig {
        &self.config
    }

    pub fn profile(&self) -> Option<&EmailProfile> {
        self.config.profile.as_ref()
    }

    // One poll of the injected mailbox. The returned order is the transport's
    // order, unchanged.
    pub fn poll(&self) -> Result<Vec<EmailMessage>, EmailError> {
        if self.config.profile.is_none() {
            return Err(EmailError::UnboundProfile);
        }
        let transport = self
            .transport
            .as_ref()
            .ok_or(EmailError::MissingTransport)?;
        transport.poll()
    }

    // Admission for one inbound message. Binding and transport presence are
    // checked before the pure screen, so an unbound or transport-less adapter
    // admits nothing.
    pub fn handle_message(&self, message: &EmailMessage) -> IngressVerdict {
        if self.config.profile.is_none() {
            return IngressVerdict::Refused(IngressRefusal::UnboundProfile);
        }
        if self.transport.is_none() {
            return IngressVerdict::Refused(IngressRefusal::MissingTransport);
        }
        screen_inbound(
            message,
            &self.config.addresses,
            &self.config.allowlist,
            &self.config.caps,
        )
    }

    // Screen a batch in transport order. One verdict per message, no reordering
    // and no early exit: the caller decides how to handle each refusal.
    pub fn screen_batch(&self, messages: &[EmailMessage]) -> Vec<IngressVerdict> {
        messages.iter().map(|m| self.handle_message(m)).collect()
    }

    // Guarded egress. The caller must already have admitted the turn; this door
    // independently re-checks profile binding, profile stamp, recipient and
    // subject before handing anything to the transport.
    pub fn dispatch(&self, email: &OutboundEmail) -> Result<(), EmailError> {
        let bound = self
            .config
            .profile
            .as_ref()
            .ok_or(EmailError::UnboundProfile)?;
        let transport = self
            .transport
            .as_ref()
            .ok_or(EmailError::MissingTransport)?;
        if email.profile.as_ref() != Some(bound) {
            return Err(EmailError::CrossProfile);
        }
        let to = email.to.trim();
        if to.is_empty()
            || (!list_contains(to, &self.config.allowlist)
                && !list_contains(to, &self.config.addresses))
        {
            return Err(EmailError::ScreenRefused);
        }
        if email.subject.chars().count() > self.config.caps.max_subject_chars {
            return Err(EmailError::ScreenRefused);
        }
        transport.send(email)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Debug, Default)]
    struct FakeEmailTransport {
        inbox: RefCell<Vec<EmailMessage>>,
        sent: RefCell<Vec<OutboundEmail>>,
    }

    impl FakeEmailTransport {
        fn with_inbox(inbox: Vec<EmailMessage>) -> Self {
            Self {
                inbox: RefCell::new(inbox),
                sent: RefCell::new(Vec::new()),
            }
        }

        fn sent(&self) -> Vec<OutboundEmail> {
            self.sent.borrow().clone()
        }
    }

    impl EmailTransport for FakeEmailTransport {
        fn poll(&self) -> Result<Vec<EmailMessage>, EmailError> {
            Ok(self.inbox.borrow().clone())
        }

        fn send(&self, email: &OutboundEmail) -> Result<(), EmailError> {
            self.sent.borrow_mut().push(email.clone());
            Ok(())
        }
    }

    fn config(profile: Option<&str>) -> EmailConfig {
        EmailConfig::new(
            vec!["bot@example.test".to_string()],
            vec![
                "alice@example.test".to_string(),
                "Bob@Example.Test".to_string(),
            ],
            15,
            profile.and_then(|name| EmailProfile::bind(name).ok()),
            EmailCaps::new(998, 1024, 2),
        )
    }

    fn adapter(profile: Option<&str>) -> (EmailAdapter, Rc<FakeEmailTransport>) {
        let fake = Rc::new(FakeEmailTransport::default());
        let adapter = EmailAdapter::new(config(profile), Some(fake.clone())).expect("adapter");
        (adapter, fake)
    }

    fn message(sender: &str, subject: &str) -> EmailMessage {
        EmailMessage::new("m1", sender, subject, "body", Vec::new())
    }

    fn attachment(size_bytes: u64) -> EmailAttachment {
        EmailAttachment {
            filename: "report.bin".to_string(),
            media_type: "application/octet-stream".to_string(),
            size_bytes,
        }
    }

    #[test]
    fn allowed_sender_is_admitted() {
        let (adapter, _) = adapter(Some("default"));
        assert_eq!(
            adapter.handle_message(&message("alice@example.test", "hello")),
            IngressVerdict::Admit
        );
        // Addresses fold ASCII case only, as in the Python adapter.
        assert_eq!(
            adapter.handle_message(&message("ALICE@example.test", "hello")),
            IngressVerdict::Admit
        );
        assert_eq!(
            adapter.handle_message(&message("bob@example.test", "hello")),
            IngressVerdict::Admit
        );
    }

    #[test]
    fn unknown_and_self_and_automated_senders_are_refused() {
        let (adapter, _) = adapter(Some("default"));
        assert_eq!(
            adapter.handle_message(&message("stranger@example.test", "hello")),
            IngressVerdict::Refused(IngressRefusal::UnknownSender)
        );
        assert_eq!(
            adapter.handle_message(&message("bot@example.test", "hello")),
            IngressVerdict::Refused(IngressRefusal::SelfSender)
        );
        assert_eq!(
            adapter.handle_message(&message("noreply@example.test", "hello")),
            IngressVerdict::Refused(IngressRefusal::AutomatedSender)
        );
        assert_eq!(
            adapter.handle_message(&message("", "hello")),
            IngressVerdict::Refused(IngressRefusal::EmptySender)
        );
    }

    #[test]
    fn attachment_cap_is_enforced() {
        let (adapter, _) = adapter(Some("default"));
        let mut msg = message("alice@example.test", "hello");
        msg.attachments = vec![attachment(1024)];
        assert_eq!(adapter.handle_message(&msg), IngressVerdict::Admit);

        msg.attachments = vec![attachment(1025)];
        assert_eq!(
            adapter.handle_message(&msg),
            IngressVerdict::Refused(IngressRefusal::AttachmentTooLarge)
        );

        msg.attachments = vec![attachment(1), attachment(1), attachment(1)];
        assert_eq!(
            adapter.handle_message(&msg),
            IngressVerdict::Refused(IngressRefusal::TooManyAttachments)
        );
    }

    #[test]
    fn missing_transport_refuses_ingress_poll_and_egress() {
        let adapter = EmailAdapter::new(config(Some("default")), None).expect("adapter");
        assert_eq!(
            adapter.handle_message(&message("alice@example.test", "hello")),
            IngressVerdict::Refused(IngressRefusal::MissingTransport)
        );
        assert_eq!(adapter.poll(), Err(EmailError::MissingTransport));
        let outbound = OutboundEmail::new(
            "alice@example.test",
            "reply",
            "body",
            EmailProfile::bind("default").ok(),
        );
        assert_eq!(
            adapter.dispatch(&outbound),
            Err(EmailError::MissingTransport)
        );
    }

    #[test]
    fn batch_order_and_refusal_precedence_are_deterministic() {
        let first = message("alice@example.test", "one");
        let second = message("stranger@example.test", "two");
        let third = message("bob@example.test", "three");
        let fake = Rc::new(FakeEmailTransport::with_inbox(vec![
            first.clone(),
            second.clone(),
            third.clone(),
        ]));
        let adapter = EmailAdapter::new(config(Some("default")), Some(fake)).expect("adapter");

        let polled = adapter.poll().expect("poll");
        assert_eq!(polled, vec![first, second, third]);
        assert_eq!(
            adapter.screen_batch(&polled),
            vec![
                IngressVerdict::Admit,
                IngressVerdict::Refused(IngressRefusal::UnknownSender),
                IngressVerdict::Admit,
            ]
        );

        // An unknown sender with an oversized attachment reports the sender
        // fault: the screen order never depends on field iteration order.
        let mut multi_fault = message("stranger@example.test", "four");
        multi_fault.attachments = vec![attachment(9999)];
        assert_eq!(
            adapter.handle_message(&multi_fault),
            IngressVerdict::Refused(IngressRefusal::UnknownSender)
        );
    }

    #[test]
    fn unbound_profile_fails_closed() {
        let (adapter, _) = adapter(None);
        assert_eq!(
            adapter.handle_message(&message("alice@example.test", "hello")),
            IngressVerdict::Refused(IngressRefusal::UnboundProfile)
        );
        assert_eq!(adapter.poll(), Err(EmailError::UnboundProfile));
        let outbound = OutboundEmail::new(
            "alice@example.test",
            "reply",
            "body",
            EmailProfile::bind("default").ok(),
        );
        assert_eq!(adapter.dispatch(&outbound), Err(EmailError::UnboundProfile));
        assert_eq!(EmailProfile::bind("  "), Err(EmailError::UnboundProfile));
    }

    #[test]
    fn dispatch_is_gated_by_profile_recipient_and_subject() {
        let (adapter, fake) = adapter(Some("default"));
        let outbound = OutboundEmail::new(
            "ALICE@example.test",
            "reply",
            "body",
            EmailProfile::bind("default").ok(),
        );
        adapter.dispatch(&outbound).expect("dispatch");
        assert_eq!(fake.sent(), vec![outbound]);

        assert_eq!(
            adapter.dispatch(&OutboundEmail::new(
                "stranger@example.test",
                "reply",
                "body",
                EmailProfile::bind("default").ok(),
            )),
            Err(EmailError::ScreenRefused)
        );
        assert_eq!(
            adapter.dispatch(&OutboundEmail::new(
                "alice@example.test",
                "reply",
                "body",
                EmailProfile::bind("other").ok(),
            )),
            Err(EmailError::CrossProfile)
        );
        assert_eq!(
            adapter.dispatch(&OutboundEmail::new(
                "alice@example.test",
                "x".repeat(999),
                "body",
                EmailProfile::bind("default").ok(),
            )),
            Err(EmailError::ScreenRefused)
        );
    }

    #[test]
    fn invalid_config_is_refused() {
        let bad = EmailConfig::new(
            vec!["not-an-address".to_string()],
            Vec::new(),
            15,
            None,
            EmailCaps::new(998, 1024, 2),
        );
        assert_eq!(
            EmailAdapter::new(bad, None).unwrap_err(),
            EmailError::InvalidConfig
        );
        let zero_caps = EmailConfig::new(
            vec!["bot@example.test".to_string()],
            Vec::new(),
            0,
            None,
            EmailCaps::new(998, 1024, 2),
        );
        assert_eq!(
            EmailAdapter::new(zero_caps, None).unwrap_err(),
            EmailError::InvalidConfig
        );
    }

    #[test]
    fn errors_and_refusals_never_echo_values_or_paths() {
        let secret = "sk-very-secret-value";
        let bad = EmailConfig::new(
            vec![secret.to_string()],
            Vec::new(),
            15,
            None,
            EmailCaps::new(998, 1024, 2),
        );
        let error_text = EmailAdapter::new(bad, None).unwrap_err().to_string();
        assert!(!error_text.contains(secret), "error leaked a secret");
        assert!(!error_text.contains("C:"), "error leaked a path");
        assert!(!error_text.contains('/'), "error leaked a path");

        let refusal_text = IngressRefusal::UnknownSender.to_string();
        assert!(
            !refusal_text.contains("alice@example.test"),
            "refusal leaked an address"
        );
    }
}
