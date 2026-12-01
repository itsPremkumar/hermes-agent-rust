// Live Slack Web API transport for the Rust native gateway.
//
// This is the impure edge behind the `SlackTransport` seam declared in
// `live_slack_adapter.rs`. The adapter itself reads no env, no file and no socket;
// this module is the single place that can touch the network, and even here the
// network call is reached through an injected HTTP closure so tests stay offline.
//
// Fail-closed rules:
// - base URL and token are injected by the host; this module never reads env or
//   process-global state to obtain either. The host binds the owning profile's
//   secret scope before it builds the token closure.
// - the base URL is validated as http(s) at construction, redirects are disabled,
//   proxies are bypassed and a request timeout is pinned.
// - every Slack `ok`/`error` response is reduced to the closed `SlackError`
//   vocabulary. The wire `error` string is used only for the rate-limit decision
//   and is never copied into an emitted error, log or returned value: a hostile
//   or compromised endpoint that echoes a token cannot leak it through this edge.
// - rate limiting is retried a bounded number of times using an injected delay.
//
// HOST WIRING (done by the parent, not here):
// * `pub mod live_slack_client;` in `src/lib.rs`;
// * construct `LiveSlackClient::new(base_url, token_closure)` inside the owning
//   profile's bound secret scope, wrap it in `Rc` and pass it to
//   `SlackAdapter::with_transport(config, transport)`;
// * `new` builds a dedicated current-thread tokio runtime and blocks on it, so
//   it must be used from a synchronous host scope, never from inside an async
//   runtime worker. The injected-seam constructor creates no runtime or client.

#![deny(warnings)]
#![forbid(unsafe_code)]

use std::time::Duration;

use serde_json::{Value, json};

use crate::live_slack_adapter::{FileInfo, MessageRef, SlackError, SlackTransport, WireMessage};

// The one network seam: (method, path, body) -> parsed Slack response.
// Production builds it from an injected base URL, token closure and reqwest
// client; tests inject a closure that returns canned JSON and opens no socket.
pub type SlackHttpFn = dyn Fn(&str, &str, &Value) -> Result<Value, SlackError>;

const DEFAULT_MAX_RETRIES: usize = 2;
const DEFAULT_RETRY_AFTER_MS: u64 = 1000;
const REQUEST_TIMEOUT_SECS: u64 = 30;

fn string(v: &Value, keys: &[&str]) -> String {
    for key in keys {
        match v.get(*key) {
            Some(Value::String(s)) if !s.is_empty() => return s.clone(),
            Some(Value::Number(n)) => return n.to_string(),
            _ => {}
        }
    }
    String::new()
}

fn is_ok(v: &Value) -> bool {
    v.get("ok").and_then(Value::as_bool).unwrap_or(false)
}

fn is_rate_limit(v: &Value) -> bool {
    matches!(
        string(v, &["error"]).as_str(),
        "ratelimited" | "rate_limited" | "too_many_requests" | "temporarily_unavailable"
    )
}

// Closed mapping. The wire error text is deliberately discarded: it is attacker
// controlled and could carry a token or a message body.
fn failure_for(v: &Value) -> SlackError {
    if !v.is_object() || v.get("ok").is_none() {
        return SlackError::MalformedEvent;
    }
    SlackError::TransportRejected
}

fn required(v: &Value, keys: &[&str]) -> Result<String, SlackError> {
    let found = string(v, keys);
    if found.is_empty() {
        Err(SlackError::MalformedEvent)
    } else {
        Ok(found)
    }
}

fn is_text_like(mimetype: &str, filename: &str) -> bool {
    if mimetype.starts_with("text/") {
        return true;
    }
    let lower = filename.to_ascii_lowercase();
    [
        ".txt", ".md", ".csv", ".json", ".log", ".py", ".rs", ".yaml", ".yml", ".toml",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

// Production seam. Owns the pooled reqwest client, the injected base URL and the
// injected token closure. No env read, no default credential, no redirect.
fn real_http<F>(
    base_url: String,
    token: F,
) -> impl Fn(&str, &str, &Value) -> Result<Value, SlackError>
where
    F: Fn() -> String + 'static,
{
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build();
    move |method, path, body| {
        let client = client.as_ref().map_err(|_| SlackError::TransportRejected)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| SlackError::TransportRejected)?;
        let url = format!(
            "{}/{}",
            base_url.trim_end_matches('/'),
            path.trim_start_matches('/')
        );
        let parsed = method
            .parse::<reqwest::Method>()
            .map_err(|_| SlackError::TransportRejected)?;
        let value = runtime.block_on(async {
            let secret = token();
            let response = client
                .request(parsed, &url)
                .bearer_auth(&secret)
                .json(body)
                .send()
                .await
                .map_err(|_| SlackError::TransportRejected)?;
            response
                .json::<Value>()
                .await
                .map_err(|_| SlackError::TransportRejected)
        })?;
        Ok(value)
    }
}

pub struct LiveSlackClient {
    http: Box<SlackHttpFn>,
    max_retries: usize,
    retry_after_ms: u64,
    sleep: Box<dyn Fn(u64)>,
}

impl std::fmt::Debug for LiveSlackClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSlackClient")
            .field("max_retries", &self.max_retries)
            .field("retry_after_ms", &self.retry_after_ms)
            .finish_non_exhaustive()
    }
}

impl LiveSlackClient {
    // Production constructor. Both inputs are injected; the token closure must
    // be built by the host under the bound profile's secret scope.
    pub fn new<F>(base_url: &str, token: F) -> Result<Self, SlackError>
    where
        F: Fn() -> String + 'static,
    {
        if !(base_url.starts_with("http://") || base_url.starts_with("https://")) {
            return Err(SlackError::TransportRejected);
        }
        Ok(Self {
            http: Box::new(real_http(base_url.to_string(), token)),
            max_retries: DEFAULT_MAX_RETRIES,
            retry_after_ms: DEFAULT_RETRY_AFTER_MS,
            sleep: Box::new(|ms| std::thread::sleep(Duration::from_millis(ms))),
        })
    }

    // Offline constructor. The injected closure is the only way a test reaches
    // the transport; its wait is a no-op unless overridden with `with_sleep`.
    pub fn with_http<H>(http: H) -> Self
    where
        H: Fn(&str, &str, &Value) -> Result<Value, SlackError> + 'static,
    {
        Self {
            http: Box::new(http),
            max_retries: DEFAULT_MAX_RETRIES,
            retry_after_ms: DEFAULT_RETRY_AFTER_MS,
            sleep: Box::new(|_| {}),
        }
    }

    pub fn with_retry(mut self, max_retries: usize, retry_after_ms: u64) -> Self {
        self.max_retries = max_retries;
        self.retry_after_ms = retry_after_ms;
        self
    }

    pub fn with_sleep<F>(mut self, sleep: F) -> Self
    where
        F: Fn(u64) + 'static,
    {
        self.sleep = Box::new(sleep);
        self
    }

    fn call(&self, method: &str, path: &str, body: &Value) -> Result<Value, SlackError> {
        let mut attempt = 0usize;
        loop {
            let value = (self.http)(method, path, body)?;
            if is_ok(&value) {
                return Ok(value);
            }
            if is_rate_limit(&value) && attempt < self.max_retries {
                attempt += 1;
                (self.sleep)(self.retry_after_ms);
                continue;
            }
            return Err(failure_for(&value));
        }
    }
}

impl SlackTransport for LiveSlackClient {
    fn post_message(&self, message: &WireMessage) -> Result<MessageRef, SlackError> {
        let mut body = json!({
            "channel": message.channel,
            "text": message.text,
        });
        if !message.thread_ts.is_empty() {
            body["thread_ts"] = json!(message.thread_ts);
        }
        if !message.blocks.is_empty() {
            body["blocks"] = json!(message.blocks);
        }
        let value = self.call("POST", "chat.postMessage", &body)?;
        Ok(MessageRef {
            ts: required(&value, &["ts"])?,
            channel: required(&value, &["channel"])?,
        })
    }

    fn update_message(&self, message: &WireMessage) -> Result<MessageRef, SlackError> {
        let mut body = json!({
            "channel": message.channel,
            "ts": message.ts,
            "text": message.text,
        });
        if !message.thread_ts.is_empty() {
            body["thread_ts"] = json!(message.thread_ts);
        }
        if !message.blocks.is_empty() {
            body["blocks"] = json!(message.blocks);
        }
        let value = self.call("POST", "chat.update", &body)?;
        Ok(MessageRef {
            ts: required(&value, &["ts"])?,
            channel: required(&value, &["channel"])?,
        })
    }

    fn post_ephemeral(
        &self,
        message: &WireMessage,
        user_id: &str,
    ) -> Result<MessageRef, SlackError> {
        let mut body = json!({
            "channel": message.channel,
            "user": user_id,
            "text": message.text,
        });
        if !message.thread_ts.is_empty() {
            body["thread_ts"] = json!(message.thread_ts);
        }
        let value = self.call("POST", "chat.postEphemeral", &body)?;
        Ok(MessageRef {
            ts: required(&value, &["message_ts", "ts"])?,
            channel: required(&value, &["channel"])?,
        })
    }

    fn files_info(&self, file_id: &str) -> Result<FileInfo, SlackError> {
        let body = json!({ "file": file_id });
        let value = self.call("POST", "files.info", &body)?;
        let file = value.get("file").ok_or(SlackError::MalformedEvent)?;
        let mimetype = string(file, &["mimetype", "filetype"]);
        let filename = string(file, &["name", "filename", "title"]);
        let text_like = is_text_like(&mimetype, &filename);
        Ok(FileInfo {
            id: required(file, &["id"])?,
            mimetype,
            filename,
            size: file.get("size").and_then(Value::as_i64).unwrap_or(0),
            url: string(file, &["url_private", "url_private_download", "url"]),
            text_like,
        })
    }

    fn add_reaction(&self, channel: &str, ts: &str, emoji: &str) -> Result<(), SlackError> {
        let body = json!({
            "channel": channel,
            "timestamp": ts,
            "name": emoji,
        });
        self.call("POST", "reactions.add", &body)?;
        Ok(())
    }

    fn remove_reaction(&self, channel: &str, ts: &str, emoji: &str) -> Result<(), SlackError> {
        let body = json!({
            "channel": channel,
            "timestamp": ts,
            "name": emoji,
        });
        self.call("POST", "reactions.remove", &body)?;
        Ok(())
    }
}

// --------------------------------------------------------------------------- //
// Tests: every HTTP call is captured by an injected closure; no socket is opened.
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Debug, Clone, PartialEq)]
    struct Call {
        method: String,
        path: String,
        body: Value,
    }

    struct Recorder {
        calls: RefCell<Vec<Call>>,
        response: RefCell<Value>,
    }

    impl Recorder {
        fn new(response: Value) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                response: RefCell::new(response),
            }
        }

        fn calls(&self) -> Vec<Call> {
            self.calls.borrow().clone()
        }
    }

    fn ok(fields: Value) -> Value {
        let mut value = json!({ "ok": true });
        if let Some(extra) = fields.as_object() {
            for (key, val) in extra {
                value[key.as_str()] = val.clone();
            }
        }
        value
    }

    fn client_with(recorder: Rc<Recorder>) -> LiveSlackClient {
        LiveSlackClient::with_http(move |method, path, body| {
            recorder.calls.borrow_mut().push(Call {
                method: method.to_string(),
                path: path.to_string(),
                body: body.clone(),
            });
            Ok((*recorder.response.borrow()).clone())
        })
    }

    fn wire() -> WireMessage {
        WireMessage {
            channel: "C1".into(),
            text: "hello".into(),
            thread_ts: "171.000001".into(),
            ts: String::new(),
            blocks: Vec::new(),
        }
    }

    #[test]
    fn post_message_shape_and_ref() {
        let recorder = Rc::new(Recorder::new(ok(json!({
            "channel": "C1",
            "ts": "171.000100"
        }))));
        let client = client_with(recorder.clone());
        let mut message = wire();
        message.blocks = vec![json!({"type": "markdown", "text": "hello"})];

        let reference = client.post_message(&message).expect("post succeeds");
        assert_eq!(
            reference,
            MessageRef {
                ts: "171.000100".into(),
                channel: "C1".into()
            }
        );
        let calls = recorder.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].method, "POST");
        assert_eq!(calls[0].path, "chat.postMessage");
        assert_eq!(calls[0].body["channel"], json!("C1"));
        assert_eq!(calls[0].body["text"], json!("hello"));
        assert_eq!(calls[0].body["thread_ts"], json!("171.000001"));
        assert_eq!(calls[0].body["blocks"][0]["type"], json!("markdown"));
    }

    #[test]
    fn update_message_carries_the_target_ts() {
        let recorder = Rc::new(Recorder::new(ok(json!({
            "channel": "C1",
            "ts": "171.000001"
        }))));
        let client = client_with(recorder.clone());
        let mut message = wire();
        message.ts = "171.000001".into();

        let reference = client.update_message(&message).expect("update succeeds");
        assert_eq!(reference.ts, "171.000001");
        let calls = recorder.calls();
        assert_eq!(calls[0].path, "chat.update");
        assert_eq!(calls[0].body["ts"], json!("171.000001"));
    }

    #[test]
    fn ephemeral_targets_a_user_and_omits_blocks() {
        let recorder = Rc::new(Recorder::new(ok(json!({
            "channel": "C1",
            "message_ts": "171.000200"
        }))));
        let client = client_with(recorder.clone());
        let message = wire();

        let reference = client
            .post_ephemeral(&message, "U1")
            .expect("ephemeral succeeds");
        assert_eq!(reference.ts, "171.000200");
        let calls = recorder.calls();
        assert_eq!(calls[0].path, "chat.postEphemeral");
        assert_eq!(calls[0].body["user"], json!("U1"));
        assert!(calls[0].body.get("blocks").is_none());
    }

    #[test]
    fn files_info_parses_file_metadata() {
        let recorder = Rc::new(Recorder::new(ok(json!({
            "file": {
                "id": "F1",
                "mimetype": "text/plain",
                "name": "notes.txt",
                "size": 42,
                "url_private": "https://example.invalid/notes.txt"
            }
        }))));
        let client = client_with(recorder.clone());

        let info = client.files_info("F1").expect("files.info succeeds");
        assert_eq!(info.id, "F1");
        assert_eq!(info.mimetype, "text/plain");
        assert_eq!(info.filename, "notes.txt");
        assert_eq!(info.size, 42);
        assert_eq!(info.url, "https://example.invalid/notes.txt");
        assert!(info.text_like);
        let calls = recorder.calls();
        assert_eq!(calls[0].path, "files.info");
        assert_eq!(calls[0].body["file"], json!("F1"));
    }

    #[test]
    fn reactions_add_and_remove_use_distinct_methods() {
        let recorder = Rc::new(Recorder::new(ok(json!({}))));
        let client = client_with(recorder.clone());

        assert_eq!(client.add_reaction("C1", "171.000001", "eyes"), Ok(()));
        assert_eq!(client.remove_reaction("C1", "171.000001", "eyes"), Ok(()));
        let calls = recorder.calls();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].path, "reactions.add");
        assert_eq!(calls[1].path, "reactions.remove");
        assert_eq!(calls[0].body["channel"], json!("C1"));
        assert_eq!(calls[0].body["timestamp"], json!("171.000001"));
        assert_eq!(calls[0].body["name"], json!("eyes"));
    }

    #[test]
    fn rate_limit_retries_are_bounded() {
        let attempts = Rc::new(RefCell::new(0usize));
        let seen = attempts.clone();
        let client = LiveSlackClient::with_http(move |_method, _path, _body| {
            *seen.borrow_mut() += 1;
            Ok(json!({ "ok": false, "error": "ratelimited" }))
        })
        .with_retry(2, 0)
        .with_sleep(|_ms: u64| {});
        let message = wire();

        assert_eq!(
            client.post_message(&message),
            Err(SlackError::TransportRejected)
        );
        assert_eq!(*attempts.borrow(), 3);

        let zero_attempts = Rc::new(RefCell::new(0usize));
        let seen = zero_attempts.clone();
        let no_retry = LiveSlackClient::with_http(move |_method, _path, _body| {
            *seen.borrow_mut() += 1;
            Ok(json!({ "ok": false, "error": "ratelimited" }))
        })
        .with_retry(0, 0);
        assert_eq!(
            no_retry.post_message(&message),
            Err(SlackError::TransportRejected)
        );
        assert_eq!(*zero_attempts.borrow(), 1);
    }

    #[test]
    fn secrets_and_wire_error_text_are_never_echoed() {
        let secret = "xoxb-very-secret-token-value";
        let echoed = json!({
            "ok": false,
            "error": format!("invalid_auth rejected {secret}")
        });
        let client = LiveSlackClient::with_http(move |_method, _path, _body| Ok(echoed.clone()));
        let message = wire();

        let error = client
            .post_message(&message)
            .expect_err("api failure is refused");
        assert_eq!(error, SlackError::TransportRejected);
        assert_eq!(error.as_str(), "transport_rejected");
        assert!(!error.message().contains(secret));
        assert!(!format!("{error:?}").contains(secret));
        assert!(!format!("{client:?}").contains(secret));

        // A rejected base URL is a closed error too; the injected token is not echoed.
        let token = || secret.to_string();
        let rejected = LiveSlackClient::new("not-a-url", token);
        assert_eq!(rejected.err(), Some(SlackError::TransportRejected));
    }

    #[test]
    fn malformed_success_payloads_refuse_closed() {
        let recorder = Rc::new(Recorder::new(json!({ "ok": true })));
        let client = client_with(recorder);
        assert_eq!(
            client.post_message(&wire()),
            Err(SlackError::MalformedEvent)
        );
    }
}
