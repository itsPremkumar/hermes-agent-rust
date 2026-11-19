//! End-to-end transport tests against a LOCAL fake HTTP server.
//! No live network, no credentials, no side effects.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use hermes_providers::Transport;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

async fn spawn_server(responses: Vec<(u16, String)>) -> (String, JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local test server");
    let addr = listener.local_addr().expect("local addr");
    let handle: JoinHandle<usize> = tokio::spawn(async move {
        let mut served = 0usize;
        for (status, body) in responses {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let mut request = [0u8; 8192];
            let _ = socket.read(&mut request).await;
            let reason = match status {
                200 => "OK",
                429 => "Too Many Requests",
                _ => "Error",
            };
            let response = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write response");
            served += 1;
        }
        served
    });
    (format!("http://{addr}"), handle)
}

fn chat_response(content: &str) -> String {
    json!({
        "choices": [{
            "message": {"role": "assistant", "content": content},
            "finish_reason": "stop"
        }]
    })
    .to_string()
}

fn sse_response(deltas: &[&str]) -> String {
    let mut out = String::new();
    for delta in deltas {
        out.push_str(&format!(
            "data: {}\n\n",
            json!({"choices": [{"delta": {"content": delta}}]})
        ));
    }
    out.push_str("data: [DONE]\n\n");
    out
}

#[tokio::test]
async fn chat_returns_parsed_response() {
    let (url, server) = spawn_server(vec![(200, chat_response("hello"))]).await;
    let transport = Transport::new(&url, "test-key", "test-model", "openai").expect("transport");
    let messages = vec![json!({"role": "user", "content": "hi"})];
    let response = transport
        .chat(&messages, None)
        .await
        .expect("chat succeeded");
    assert_eq!(response["choices"][0]["message"]["content"], "hello");
    assert_eq!(server.await.expect("server task"), 1);
}

#[tokio::test]
async fn chat_stream_emits_deltas_in_order() {
    let (url, server) = spawn_server(vec![(200, sse_response(&["Hel", "lo", "!"]))]).await;
    let transport = Transport::new(&url, "test-key", "test-model", "openai").expect("transport");
    let messages = vec![json!({"role": "user", "content": "hi"})];
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let flag = AtomicBool::new(false);
    let full = transport
        .chat_stream(
            &messages,
            None,
            &mut |delta: &str| {
                sink.lock().expect("lock").push(delta.to_string());
            },
            &flag,
        )
        .await
        .expect("stream succeeded");
    assert_eq!(full, "Hello!");
    assert_eq!(seen.lock().expect("lock").clone(), vec!["Hel", "lo", "!"]);
    assert_eq!(server.await.expect("server task"), 1);
}

#[tokio::test]
async fn retry_on_429_then_success() {
    let rate_limited =
        json!({"error": {"message": "rate limit exceeded", "code": "rate_limit"}}).to_string();
    let (url, server) =
        spawn_server(vec![(429, rate_limited), (200, chat_response("recovered"))]).await;
    let transport = Transport::new(&url, "test-key", "test-model", "openai")
        .expect("transport")
        .with_retry(3, 5);
    let messages = vec![json!({"role": "user", "content": "hi"})];
    let response = transport.chat(&messages, None).await.expect("retried chat");
    assert_eq!(response["choices"][0]["message"]["content"], "recovered");
    assert_eq!(server.await.expect("server task"), 2);
}

#[tokio::test]
async fn cancellation_stops_stream() {
    let (url, server) = spawn_server(vec![(200, sse_response(&["a", "b"]))]).await;
    let transport = Transport::new(&url, "test-key", "test-model", "openai").expect("transport");
    let messages = vec![json!({"role": "user", "content": "hi"})];
    let flag = AtomicBool::new(true);
    let result = transport
        .chat_stream(&messages, None, &mut |_: &str| {}, &flag)
        .await;
    assert!(result.is_err(), "cancelled stream must fail");
    let _ = server.await;
}
