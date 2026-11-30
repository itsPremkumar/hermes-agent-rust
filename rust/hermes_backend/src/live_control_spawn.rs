//! Live spawn seam for the control socket / discovery listener.
//!
//! `live_control_socket` owns one bound socket and answers exactly one JSON line
//! per accepted connection. This module is the only place that turns that
//! listener into a long-running OS thread. Every input is injected by the host:
//! `home`, `port`, `facts`, `state` and `stop`. Nothing here reads an env var, a
//! config file, a process table or a wall clock, and nothing derives a home from
//! `~`. The bind target is always the pure `control_bind_for_home` result.
//!
//! The thread is fail-closed: an empty home, a refused bind or a refused thread
//! spawn returns a payload-free `ControlSpawnError`. Accepted malformed requests
//! are answered by the core's closed-vocabulary refusal; they never kill the
//! thread. A failed accept/read closes the loop instead of spinning on errors.
//!
//! E2E note: the caller (currently `main.rs::ServeControl`) supplies the stop
//! flag and the discovery `ControlState`. The `ControlListener` binding owns its
//! own `ControlState` for `serve_one`; this module does not swap or clone that
//! store. Redemption against the WS upgrade remains a host-side wiring step.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use crate::gateway_control::ControlFacts;
use crate::live_control_socket::{ControlListener, ControlState, control_bind_for_home};

/// Fail-closed spawn refusals. No variant carries a value: a home path, a
/// ticket, a subject or a secret can never leak through an error string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlSpawnError {
    /// No home was injected; deriving one would invent a scope.
    NoHome,
    /// The OS refused the injected bind target.
    BindFailed,
    /// The OS refused to start the dedicated listener thread.
    SpawnFailed,
}

impl ControlSpawnError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoHome => "no_control_home",
            Self::BindFailed => "control_bind_failed",
            Self::SpawnFailed => "control_spawn_failed",
        }
    }
}

impl std::fmt::Display for ControlSpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::error::Error for ControlSpawnError {}

/// Bind once, then serve one request per connection until `stop` is set.
///
/// `state` is the caller's discovery handle: the thread publishes the exact
/// bound control address from it at startup and keeps that handle alive for the
/// listener's lifetime. `stop` is checked between connections, so a stop request
/// observed while a blocking `accept` is pending takes effect as soon as that
/// connection is answered. The process can also be terminated by the OS at any
/// time; no on-disk state is held by this thread.
pub fn spawn_control_listener(
    home: PathBuf,
    facts: ControlFacts,
    state: Arc<ControlState>,
    stop: Arc<AtomicBool>,
    port: u16,
) -> Result<JoinHandle<()>, ControlSpawnError> {
    if home.as_os_str().is_empty() {
        return Err(ControlSpawnError::NoHome);
    }
    let bind = control_bind_for_home(&home, port);
    let listener = ControlListener::bind(bind, facts).map_err(|_| ControlSpawnError::BindFailed)?;
    std::thread::Builder::new()
        .name("hermes-control-listener".to_string())
        .spawn(move || {
            tracing::info!(
                control = %state.discovery_descriptor().control,
                "control listener bound"
            );
            while !stop.load(Ordering::Relaxed) {
                // `serve_one` answers malformed lines itself; only a socket-level
                // failure ends the loop. Retrying those would spin on a dead fd.
                if listener.serve_one().is_err() {
                    break;
                }
            }
        })
        .map_err(|_| ControlSpawnError::SpawnFailed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_home_refuses_before_any_bind() {
        let facts = ControlFacts::default();
        let state = Arc::new(ControlState::new(facts.clone(), "test-control"));
        let stop = Arc::new(AtomicBool::new(false));
        let err = spawn_control_listener(PathBuf::new(), facts, state, stop, 0)
            .expect_err("an empty home must fail closed before binding");
        assert_eq!(err, ControlSpawnError::NoHome);
    }
}
