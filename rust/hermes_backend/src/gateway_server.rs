//! Minimal live gateway listener (Phase 1).
//!
//! Wraps the pure `gateway_transport` decisions in a real tokio TCP server:
//! HTTP upgrade on `/api/ws`, then RFC 6455 text frames carrying JSON-RPC.
//! Only the read-only boot methods are served; unknown methods fail closed
//! with `MethodNotFound`. No TLS, origin check, ticket redemption, events,
//! fragmentation or streaming — see `website/docs/developer-guide/rust-gateway-wiring.md`.

use std::io;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::gateway_boot::{BootFacts, boot_method_names, dispatch as boot_dispatch};
use crate::gateway_events::{GatewayReadyFacts, ReadyTransport, gateway_ready};
use crate::gateway_transport::{
    ClientFrame, GatewayFacts, ServePlan, UpgradeDecision, dispatch, parse_client_frame,
    parse_rpc_request, parse_upgrade_request, rejection_response, reply_to_client_frame,
    server_text_frame, switching_protocols_response, upgrade_decision,
};

/// Serve forever on the plan's bind address. Each connection is independent.
pub async fn serve(plan: ServePlan, facts: GatewayFacts, boot_facts: BootFacts) -> io::Result<()> {
    let listener = TcpListener::bind(&plan.bind_addr).await?;
    tracing::info!(bind = %plan.bind_addr, "rust gateway listening");
    loop {
        let (socket, peer) = listener.accept().await?;
        let plan = plan.clone();
        let facts = facts.clone();
        let boot_facts = boot_facts.clone();
        tokio::spawn(async move {
            if let Err(error) = handle(socket, plan, facts, boot_facts).await {
                tracing::debug!(%peer, ?error, "gateway connection ended");
            }
        });
    }
}

/// Total byte length of the first complete client frame, if one is present.
fn frame_len(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 2 {
        return None;
    }
    let mut length = (bytes[1] & 0x7F) as usize;
    let mut header = 2usize;
    if length == 126 {
        if bytes.len() < 4 {
            return None;
        }
        length = u16::from_be_bytes([bytes[2], bytes[3]]) as usize;
        header = 4;
    } else if length == 127 {
        if bytes.len() < 10 {
            return None;
        }
        length = u64::from_be_bytes([
            bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9],
        ]) as usize;
        header = 10;
    }
    // Client frames are always masked: 4 mask bytes follow the length header.
    bytes
        .len()
        .checked_sub(header + 4 + length)
        .map(|_| header + 4 + length)
}

fn head_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

async fn handle(
    mut socket: TcpStream,
    plan: ServePlan,
    facts: GatewayFacts,
    boot_facts: BootFacts,
) -> io::Result<()> {
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];

    // 1. Read the HTTP upgrade head bytes.
    let head_len = loop {
        if let Some(end) = head_end(&pending) {
            break end;
        }
        let read = socket.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        pending.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&pending[..head_len]).into_owned();
    let rest = pending.split_off(head_len);

    let request = match parse_upgrade_request(&head) {
        Ok(request) => request,
        Err(reject) => {
            socket
                .write_all(rejection_response(&reject).as_bytes())
                .await?;
            return socket.shutdown().await;
        }
    };
    match upgrade_decision(&request, &plan) {
        UpgradeDecision::Reject(reject) => {
            socket
                .write_all(rejection_response(&reject).as_bytes())
                .await?;
            return socket.shutdown().await;
        }
        UpgradeDecision::Accept(accepted) => {
            socket
                .write_all(switching_protocols_response(&accepted).as_bytes())
                .await?;
        }
    }
    tracing::debug!(path = %request.path, "gateway client upgraded");

    // The load-bearing first server frame: canonical wire with session authority.
    let ready = gateway_ready(&GatewayReadyFacts {
        transport: ReadyTransport::WebSocket,
        authority_connection: true,
        change_events: true,
        heartbeat_capable: true,
        skin_name: "default".to_string(),
        replay_epoch: "phase2".to_string(),
    });
    let ready_wire = serde_json::to_string(&ready.to_wire())
        .unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"method\":\"event\",\"params\":{}}".to_string());
    socket.write_all(&server_text_frame(&ready_wire)).await?;

    // 2. Frame loop. `rest` holds any bytes read past the HTTP head.
    pending = rest;
    loop {
        while let Some(length) = frame_len(&pending) {
            let frame_bytes = pending.drain(..length).collect::<Vec<_>>();
            let frame = match parse_client_frame(&frame_bytes) {
                Ok(frame) => frame,
                Err(error) => {
                    tracing::debug!(?error, "invalid client frame");
                    return socket.shutdown().await;
                }
            };
            match frame {
                ClientFrame::Text(text) => {
                    let request = match parse_rpc_request(&text) {
                        Ok(request) => request,
                        Err(error) => {
                            tracing::debug!(?error, "invalid rpc request");
                            continue;
                        }
                    };
                    let response = if boot_method_names().contains(&request.method.as_str()) {
                        boot_dispatch(&boot_facts, &request).response
                    } else {
                        dispatch(&facts, &request).response
                    };
                    let wire = serde_json::to_string(&response)
                        .unwrap_or_else(|_| "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32603,\"message\":\"serialization failed\"}}".to_string());
                    socket.write_all(&server_text_frame(&wire)).await?;
                }
                ClientFrame::Ping(_) | ClientFrame::Close { .. } => {
                    if let Some(reply) = reply_to_client_frame(&frame) {
                        socket.write_all(&reply).await?;
                    }
                    if matches!(frame, ClientFrame::Close { .. }) {
                        return socket.shutdown().await;
                    }
                }
            }
        }

        let read = socket.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        pending.extend_from_slice(&chunk[..read]);
    }
}
