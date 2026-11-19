//! F3.7 — Anthropic Messages wire end-to-end tests against a LOCAL fake HTTP
//! server. No live network, no credentials, no side effects.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use hermes_providers::{ApiMode, Transport};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

async fn spawn_server(
    responses: Vec<(u16, String)>,
) -> (String, Arc<Mutex<Vec<String>>>, JoinHandle<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local server");
    let addr = listener.local_addr().expect("local addr");
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&seen);
    let handle: JoinHandle<usize> = tokio::spawn(async move {
        let mut served = 0usize;
        for (status, body) in responses {
            let (mut socket, _) = listener.accept().await.expect("accept request");
            let mut request = [0u8; 16384];
            let n = socket.read(&mut request).await.unwrap_or(0);
            captured
                .lock()
                .expect("lock")
                .push(String::from_utf8_lossy(&request[..n]).to_string());
            let reason = if status == 200 { "OK" } else { "Error" };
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
    (format!("http://{addr}"), seen, handle)
}

fn messages_response(content: &str, stop_reason: &str) -> String {
    json!({
        "id": "msg_1",
        "type": "message",
        "role": "assistant",
        "content": [{"type": "text", "text": content}],
        "stop_reason": stop_reason,
        "usage": {"input_tokens": 3, "output_tokens": 2}
    })
    .to_string()
}

fn tool_response() -> String {
    json!({
        "id": "msg_2",
        "content": [
            {"type": "text", "text": "using tool"},
            {"type": "tool_use", "id": "tu_1", "name": "read_file", "input": {"path": "a.txt"}}
        ],
        "stop_reason": "tool_use"
    })
    .to_string()
}

fn anthropic_sse(deltas: &[&str]) -> String {
    let mut out = String::new();
    for delta in deltas {
        out.push_str(&format!(
            "event: content_block_delta\ndata: {}\n\n",
            json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": delta}})
        ));
    }
    out.push_str("event: message_stop\ndata: [DONE]\n\n");
    out
}

#[tokio::test]
async fn anthropic_chat_uses_messages_wire_shape() {
    let (url, requests, server) =
        spawn_server(vec![(200, messages_response("hello", "end_turn"))]).await;
    let transport = Transport::new(&url, "test-key", "claude-opus-4-6", "anthropic")
        .expect("transport")
        .with_api_mode(ApiMode::AnthropicMessages);
    let messages = vec![json!({"role": "user", "content": "hi"})];
    let response: Value = transport
        .chat(&messages, None)
        .await
        .expect("chat succeeded");

    let request = requests.lock().expect("lock")[0].clone();
    assert!(
        request.starts_with("POST /v1/messages HTTP/1.1"),
        "request={request}"
    );
    assert!(
        request.to_ascii_lowercase().contains("x-api-key: test-key"),
        "request={request}"
    );
    assert!(
        request
            .to_ascii_lowercase()
            .contains("anthropic-version: 2023-06-01"),
        "request={request}"
    );
    let body: Value =
        serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap_or("")).expect("body JSON");
    assert_eq!(body["model"], "claude-opus-4-6");
    assert_eq!(body["messages"][0]["content"], "hi");
    assert_eq!(body["max_tokens"], 128000);
    assert!(body.get("stream").is_none());

    assert_eq!(response["choices"][0]["message"]["content"], "hello");
    assert_eq!(response["choices"][0]["finish_reason"], "stop");
    assert_eq!(server.await.expect("server task"), 1);
}

#[tokio::test]
async fn anthropic_tool_use_maps_to_openai_shape() {
    let (url, _requests, server) = spawn_server(vec![(200, tool_response())]).await;
    let transport = Transport::new(&url, "test-key", "claude-opus-4-6", "anthropic")
        .expect("transport")
        .with_api_mode(ApiMode::AnthropicMessages);
    let messages = vec![json!({"role": "user", "content": "read it"})];
    let response: Value = transport
        .chat(&messages, None)
        .await
        .expect("chat succeeded");
    let call = &response["choices"][0]["message"]["tool_calls"][0];
    assert_eq!(call["id"], "tu_1");
    assert_eq!(call["type"], "function");
    assert_eq!(call["function"]["name"], "read_file");
    assert_eq!(call["function"]["arguments"], "{\"path\": \"a.txt\"}");
    assert_eq!(response["choices"][0]["finish_reason"], "tool_calls");
    assert_eq!(server.await.expect("server task"), 1);
}

#[tokio::test]
async fn anthropic_stream_emits_text_deltas_in_order() {
    let (url, _requests, server) =
        spawn_server(vec![(200, anthropic_sse(&["Hel", "lo", "!"]))]).await;
    let transport = Transport::new(&url, "test-key", "claude-opus-4-6", "anthropic")
        .expect("transport")
        .with_api_mode(ApiMode::AnthropicMessages);
    let messages = vec![json!({"role": "user", "content": "hi"})];
    let flag = AtomicBool::new(false);
    let mut seen = Vec::new();
    let full: String = transport
        .chat_stream(
            &messages,
            None,
            &mut |d: &str| seen.push(d.to_string()),
            &flag,
        )
        .await
        .expect("stream succeeded");
    assert_eq!(full, "Hello!");
    assert_eq!(seen, vec!["Hel", "lo", "!"]);
    assert_eq!(server.await.expect("server task"), 1);
}
