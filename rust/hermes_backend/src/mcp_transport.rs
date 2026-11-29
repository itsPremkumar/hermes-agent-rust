// F9.3 - live MCP transport: a real `McpTransport` backed by `live_mcp_client`.
//
// The bridge (`mcp_tool_bridge`) owns validation and name resolution but no
// I/O; this module is the I/O seam. The host injects a validated `McpCallPlan`
// (config already passed `live_mcp_client::validate_config`, target already
// checked against its allowlists), and this transport performs exactly one
// JSON-RPC exchange via `McpClient::call_stdio` / `McpClient::call_http`.
//
// Runtime discipline mirrors `native_exec::bridge_web`: a dedicated
// multi-thread Tokio runtime is owned by the struct and is the only executor
// that drives MCP client futures. `Handle::block_on` is NEVER called from a
// runtime worker - it is always entered through `block_in_place`, which hands
// the worker back before blocking. A missing or current-thread ambient runtime
// is refused with typed `McpRegistryError::{NoRuntime, NonMultiThreadRuntime}`
// on the synchronous entry point (`call_blocking`) instead of panicking.
//
// Fail closed: config and request are re-validated before a client is built or
// reused; no peer text ever crosses the boundary (only `McpError`'s static
// vocabulary); this module logs nothing at all. Cache keys are process-private
// and are never logged or emitted in a tool spec.
//
// Caching: clients are keyed by (server, target, config) in a bounded,
// deterministic LRU (`BTreeMap` + monotonic stamp). Reusing an `McpClient`
// reuses its pooled HTTP `reqwest::Client`; stdio stays one-shot by design
// (`call_stdio` spawns and reaps a child per call), so the cache only avoids
// repeated client construction for that target.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::runtime::{Builder, Handle, Runtime, RuntimeFlavor};

use crate::live_mcp_client::{
    McpClient, McpClientConfig, McpError, validate_config, validate_request,
};
use crate::mcp_tool_bridge::{McpBridgeError, McpCallFuture, McpCallPlan, McpTarget, McpTransport};
use crate::tools::McpRegistryError;

const DEFAULT_CACHE_CAPACITY: usize = 16;
const MAX_CACHE_CAPACITY: usize = 64;

// ── Internal, closed refusal vocabulary ──────────────────────────────────────

// Runtime refusals are typed here and surfaced as `McpRegistryError` on the
// synchronous entry point. The async `McpTransport` path collapses them into
// `McpError`'s static transport vocabulary (it cannot return a different type).
#[derive(Debug)]
enum Refusal {
    NoRuntime,
    NonMultiThreadRuntime,
    Client(McpError),
}

// ── Bounded, deterministic client cache ──────────────────────────────────────

// A flat, fully comparable key: for stdio `url` is empty, for http `command`
// and `args` are empty, so the two target shapes can never collide. Every
// field is cloned from the injected plan; none is ever logged.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CacheKey {
    server_name: String,
    command: String,
    args: Vec<String>,
    url: String,
    timeout_secs: u64,
    timeout_nanos: u32,
    max_output_bytes: usize,
    prefixes: Vec<String>,
    allowed_urls: Vec<String>,
}

impl CacheKey {
    fn from_plan(plan: &McpCallPlan) -> Self {
        let (command, args, url) = match &plan.target {
            McpTarget::Stdio { command, args } => (command.clone(), args.clone(), String::new()),
            McpTarget::Http { url } => (String::new(), Vec::new(), url.clone()),
        };
        Self {
            server_name: plan.server_name.clone(),
            command,
            args,
            url,
            timeout_secs: plan.config.timeout.as_secs(),
            timeout_nanos: plan.config.timeout.subsec_nanos(),
            max_output_bytes: plan.config.max_output_bytes,
            prefixes: plan.config.allowed_command_prefixes.clone(),
            allowed_urls: plan.config.allowed_urls.clone(),
        }
    }
}

struct ClientCache {
    // (last-use stamp, client); the smallest stamp is evicted first.
    entries: BTreeMap<CacheKey, (u64, Arc<dyn CallSink>)>,
    stamp: u64,
    capacity: usize,
}

impl ClientCache {
    fn new(capacity: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            stamp: 0,
            capacity,
        }
    }

    fn get_or_create(
        &mut self,
        key: &CacheKey,
        factory: &dyn SinkFactory,
        config: &McpClientConfig,
    ) -> Result<Arc<dyn CallSink>, McpError> {
        if let Some(entry) = self.entries.get_mut(key) {
            self.stamp = self.stamp.saturating_add(1);
            entry.0 = self.stamp;
            return Ok(Arc::clone(&entry.1));
        }
        // `create` re-validates via `McpClient::new`; `prepare` has already
        // checked `validate_config` before we ever reach this point.
        let sink = factory.create(config)?;
        if self.entries.len() >= self.capacity {
            let victim = self
                .entries
                .iter()
                .min_by_key(|(_, (stamp, _))| *stamp)
                .map(|(key, _)| key.clone());
            if let Some(victim) = victim {
                self.entries.remove(&victim);
            }
        }
        self.stamp = self.stamp.saturating_add(1);
        self.entries
            .insert(key.clone(), (self.stamp, Arc::clone(&sink)));
        Ok(sink)
    }
}

// ── Call seam: live client in production, recording fake in tests ────────────

type SinkFuture = Pin<Box<dyn Future<Output = Result<Value, McpError>> + Send + 'static>>;

// Both methods mirror `McpClient`'s async surface exactly. The seam exists
// only so unit tests can prove plan routing without spawning a process or
// opening a socket; production always uses `LiveSink`.
trait CallSink: Send + Sync {
    fn call_stdio(&self, command: &str, args: &[String], request: Value) -> SinkFuture;
    fn call_http(&self, url: &str, request: Value) -> SinkFuture;
}

struct LiveSink {
    client: Arc<McpClient>,
}

impl CallSink for LiveSink {
    fn call_stdio(&self, command: &str, args: &[String], request: Value) -> SinkFuture {
        let client = Arc::clone(&self.client);
        let command = command.to_string();
        let args = args.to_vec();
        Box::pin(async move { client.call_stdio(&command, &args, request).await })
    }

    fn call_http(&self, url: &str, request: Value) -> SinkFuture {
        let client = Arc::clone(&self.client);
        let url = url.to_string();
        Box::pin(async move { client.call_http(&url, request).await })
    }
}

trait SinkFactory: Send + Sync {
    fn create(&self, config: &McpClientConfig) -> Result<Arc<dyn CallSink>, McpError>;
}

struct LiveSinkFactory;

impl SinkFactory for LiveSinkFactory {
    fn create(&self, config: &McpClientConfig) -> Result<Arc<dyn CallSink>, McpError> {
        let client = McpClient::new(config.clone())?;
        Ok(Arc::new(LiveSink {
            client: Arc::new(client),
        }))
    }
}

struct Inner {
    runtime: Runtime,
    cache: Mutex<ClientCache>,
    factory: Arc<dyn SinkFactory>,
}

// ── Preparation and runtime-safe driving ─────────────────────────────────────

struct Prepared {
    sink: Arc<dyn CallSink>,
    action: PreparedAction,
}

enum PreparedAction {
    Stdio {
        command: String,
        args: Vec<String>,
        request: Value,
    },
    Http {
        url: String,
        request: Value,
    },
}

// Pure with respect to the peer: re-validates, resolves a cached client and
// copies the plan into owned values. No process, socket or clock is touched.
fn prepare(inner: &Inner, plan: &McpCallPlan) -> Result<Prepared, McpError> {
    // Fail closed even though the bridge already validated: never build a
    // client, and therefore never dial, from an unvalidated config/request.
    validate_config(&plan.config)?;
    validate_request(&plan.request)?;
    let key = CacheKey::from_plan(plan);
    let sink = {
        let mut cache = inner.cache.lock().expect("mcp client cache lock");
        cache.get_or_create(&key, inner.factory.as_ref(), &plan.config)?
    };
    let action = match &plan.target {
        McpTarget::Stdio { command, args } => PreparedAction::Stdio {
            command: command.clone(),
            args: args.clone(),
            request: plan.request.clone(),
        },
        McpTarget::Http { url } => PreparedAction::Http {
            url: url.clone(),
            request: plan.request.clone(),
        },
    };
    Ok(Prepared { sink, action })
}

// Drives one client future on the dedicated runtime. The ambient multi-thread
// flavor check and `block_in_place` guarantee `Handle::block_on` is never
// entered from a runtime worker (panic/deadlock).
fn drive(inner: &Inner, prepared: Prepared) -> Result<Value, Refusal> {
    let handle = Handle::try_current().map_err(|_| Refusal::NoRuntime)?;
    if handle.runtime_flavor() != RuntimeFlavor::MultiThread {
        return Err(Refusal::NonMultiThreadRuntime);
    }
    let Prepared { sink, action } = prepared;
    let call = match action {
        PreparedAction::Stdio {
            command,
            args,
            request,
        } => sink.call_stdio(&command, &args, request),
        PreparedAction::Http { url, request } => sink.call_http(&url, request),
    };
    let runtime = &inner.runtime;
    tokio::task::block_in_place(move || runtime.handle().block_on(call)).map_err(Refusal::Client)
}

// ── Public transport ─────────────────────────────────────────────────────────

pub struct LiveMcpTransport {
    inner: Arc<Inner>,
}

impl LiveMcpTransport {
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_CACHE_CAPACITY)
    }

    // Capacity is clamped to a small, fixed range: a hostile plan stream can
    // grow the cache only up to a predictable, bounded number of clients.
    pub fn with_capacity(capacity: usize) -> Self {
        let runtime = Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("dedicated mcp runtime can be built");
        Self::from_parts(
            runtime,
            Arc::new(LiveSinkFactory),
            capacity.clamp(1, MAX_CACHE_CAPACITY),
        )
    }

    fn from_parts(runtime: Runtime, factory: Arc<dyn SinkFactory>, capacity: usize) -> Self {
        Self {
            inner: Arc::new(Inner {
                runtime,
                cache: Mutex::new(ClientCache::new(capacity)),
                factory,
            }),
        }
    }

    // Synchronous entry point for hosts driving the registry on a multi-thread
    // runtime. Runtime refusals are typed here rather than collapsed into the
    // transport's closed error vocabulary.
    pub fn call_blocking(&self, plan: &McpCallPlan) -> Result<Value, McpRegistryError> {
        let prepared = prepare(&self.inner, plan)
            .map_err(|error| McpRegistryError::Bridge(McpBridgeError::Transport(error)))?;
        drive(&self.inner, prepared).map_err(|refusal| match refusal {
            Refusal::NoRuntime => McpRegistryError::NoRuntime,
            Refusal::NonMultiThreadRuntime => McpRegistryError::NonMultiThreadRuntime,
            Refusal::Client(error) => McpRegistryError::Bridge(McpBridgeError::Transport(error)),
        })
    }
}

impl Default for LiveMcpTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl McpTransport for LiveMcpTransport {
    fn call(&self, plan: &McpCallPlan) -> McpCallFuture {
        let inner = Arc::clone(&self.inner);
        let owned = plan.clone();
        Box::pin(async move {
            let prepared = prepare(&inner, &owned)?;
            drive(&inner, prepared).map_err(|refusal| match refusal {
                Refusal::NoRuntime | Refusal::NonMultiThreadRuntime => McpError::Stdio,
                Refusal::Client(error) => error,
            })
        })
    }
}

// ── Tests: recording fake only, no process and no socket ─────────────────────

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use serde_json::json;

    use super::*;
    use crate::live_mcp_client::JSONRPC_VERSION;
    use crate::tools::McpRegistryError;

    #[derive(Default)]
    struct RecordingState {
        created: AtomicUsize,
        stdio_calls: Mutex<Vec<(String, Vec<String>, Value)>>,
        http_calls: Mutex<Vec<(String, Value)>>,
        result: Mutex<Value>,
        fail: AtomicBool,
    }

    struct RecordingFactory {
        state: Arc<RecordingState>,
    }

    struct RecordingSink {
        state: Arc<RecordingState>,
    }

    impl CallSink for RecordingSink {
        fn call_stdio(&self, command: &str, args: &[String], request: Value) -> SinkFuture {
            self.state
                .stdio_calls
                .lock()
                .expect("recording lock")
                .push((command.to_string(), args.to_vec(), request.clone()));
            let result = self.state.result.lock().expect("recording lock").clone();
            let fail = self.state.fail.load(Ordering::Relaxed);
            Box::pin(async move {
                if fail {
                    Err(McpError::RemoteError(7))
                } else {
                    Ok(result)
                }
            })
        }

        fn call_http(&self, url: &str, request: Value) -> SinkFuture {
            self.state
                .http_calls
                .lock()
                .expect("recording lock")
                .push((url.to_string(), request.clone()));
            let result = self.state.result.lock().expect("recording lock").clone();
            let fail = self.state.fail.load(Ordering::Relaxed);
            Box::pin(async move {
                if fail {
                    Err(McpError::RemoteError(7))
                } else {
                    Ok(result)
                }
            })
        }
    }

    impl SinkFactory for RecordingFactory {
        fn create(&self, _config: &McpClientConfig) -> Result<Arc<dyn CallSink>, McpError> {
            self.state.created.fetch_add(1, Ordering::Relaxed);
            Ok(Arc::new(RecordingSink {
                state: Arc::clone(&self.state),
            }))
        }
    }

    impl LiveMcpTransport {
        fn prepare_for_test(&self, plan: &McpCallPlan) {
            let _ = prepare(&self.inner, plan).expect("plan prepares");
        }
    }

    fn test_runtime() -> Runtime {
        Builder::new_multi_thread()
            .enable_all()
            .worker_threads(1)
            .build()
            .expect("test runtime builds")
    }

    fn transport(state: &Arc<RecordingState>, capacity: usize) -> LiveMcpTransport {
        LiveMcpTransport::from_parts(
            test_runtime(),
            Arc::new(RecordingFactory {
                state: Arc::clone(state),
            }),
            capacity,
        )
    }

    fn config() -> McpClientConfig {
        McpClientConfig {
            timeout: Duration::from_secs(5),
            max_output_bytes: 1_000_000,
            allowed_command_prefixes: vec!["python3".to_string()],
            allowed_urls: vec!["https://mcp.example.com/v1".to_string()],
        }
    }

    fn plan(target: McpTarget) -> McpCallPlan {
        McpCallPlan {
            server_name: "demo".to_string(),
            target,
            remote_name: "echo".to_string(),
            config: config(),
            request: json!({
                "jsonrpc": JSONRPC_VERSION,
                "id": 1,
                "method": "tools/call",
                "params": {"name": "echo", "arguments": {}},
            }),
        }
    }

    fn stdio_target() -> McpTarget {
        McpTarget::Stdio {
            command: "python3".to_string(),
            args: vec!["server.py".to_string()],
        }
    }

    fn http_target() -> McpTarget {
        McpTarget::Http {
            url: "https://mcp.example.com/v1".to_string(),
        }
    }

    #[test]
    fn stdio_plan_routes_to_call_stdio() {
        let state = Arc::new(RecordingState::default());
        *state.result.lock().expect("lock") = json!({"content": [{"type": "text", "text": "ok"}]});
        let transport = transport(&state, 2);
        let plan = plan(stdio_target());

        let result = test_runtime()
            .block_on(transport.call(&plan))
            .expect("stdio call succeeds");
        assert_eq!(result, json!({"content": [{"type": "text", "text": "ok"}]}));

        let calls = state.stdio_calls.lock().expect("lock");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "python3");
        assert_eq!(calls[0].1, vec!["server.py".to_string()]);
        assert_eq!(calls[0].2, plan.request);
        assert!(state.http_calls.lock().expect("lock").is_empty());
    }

    #[test]
    fn http_plan_routes_to_call_http() {
        let state = Arc::new(RecordingState::default());
        *state.result.lock().expect("lock") = json!({"content": []});
        let transport = transport(&state, 2);
        let plan = plan(http_target());

        let result = test_runtime()
            .block_on(transport.call(&plan))
            .expect("http call succeeds");
        assert_eq!(result, json!({"content": []}));

        let calls = state.http_calls.lock().expect("lock");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "https://mcp.example.com/v1");
        assert_eq!(calls[0].1, plan.request);
        assert!(state.stdio_calls.lock().expect("lock").is_empty());
    }

    #[test]
    fn no_runtime_refusal_is_typed() {
        // A plain #[test] thread has no ambient Tokio runtime.
        let state = Arc::new(RecordingState::default());
        let transport = transport(&state, 2);
        let error = transport
            .call_blocking(&plan(stdio_target()))
            .expect_err("no runtime refuses");
        assert!(matches!(&error, McpRegistryError::NoRuntime), "{error}");
        // Refusal happens before the sink is ever driven.
        assert!(state.stdio_calls.lock().expect("lock").is_empty());
        assert!(state.http_calls.lock().expect("lock").is_empty());
    }

    #[test]
    fn current_thread_runtime_refusal_is_typed() {
        // Dropping a Tokio runtime inside an async context panics ("Cannot drop a runtime in a
        // context where blocking is not allowed"). Build and drop the transport's dedicated
        // runtime on a plain thread; a separate current-thread runtime only supplies the ambient
        // flavor that `call_blocking` inspects. The result travels back over a channel.
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let state = Arc::new(RecordingState::default());
            let transport = transport(&state, 2);
            let current_thread = Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("current-thread runtime builds");
            let error = current_thread.block_on(async {
                // `call_blocking` sees the current-thread ambient runtime and must refuse with a
                // typed error before any sink is driven.
                transport.call_blocking(&plan(http_target()))
            });
            // Both runtimes are dropped here, on the plain thread after `block_on` returns.
            let sink_undriven = state.http_calls.lock().expect("lock").is_empty();
            tx.send((error, sink_undriven)).expect("send result");
        });

        let (error, sink_undriven) = rx.recv().expect("worker result");
        worker.join().expect("worker thread");
        let error = error.expect_err("current-thread runtime refuses");
        assert!(
            matches!(&error, McpRegistryError::NonMultiThreadRuntime),
            "{error}"
        );
        assert!(sink_undriven, "refusal happens before the sink is driven");
    }

    #[test]
    fn config_is_revalidated_and_no_credential_is_leaked() {
        let state = Arc::new(RecordingState::default());
        let transport = transport(&state, 2);

        // An unvalidated config never reaches the factory, so nothing dials.
        let mut bad = plan(stdio_target());
        bad.config.max_output_bytes = 0;
        assert!(matches!(
            prepare(&transport.inner, &bad),
            Err(McpError::Config)
        ));
        assert_eq!(state.created.load(Ordering::Relaxed), 0);

        // Peer error text and request arguments never cross the boundary: the
        // only error is the static `McpError` vocabulary.
        let secret = "SUPER_SECRET_TOKEN_VALUE";
        let mut secret_plan = plan(stdio_target());
        secret_plan.request["params"]["arguments"] = json!({"api_key": secret});
        state.fail.store(true, Ordering::Relaxed);
        let error = test_runtime()
            .block_on(transport.call(&secret_plan))
            .expect_err("remote error");
        let text = format!("{error}");
        assert!(!text.contains(secret), "{text}");
        assert_eq!(text, "mcp: remote error code 7");
    }

    #[test]
    fn cache_is_bounded_and_reuses_clients() {
        let state = Arc::new(RecordingState::default());
        let transport = transport(&state, 2);

        let first = plan(McpTarget::Stdio {
            command: "python3".to_string(),
            args: vec!["a.py".to_string()],
        });
        let second = plan(McpTarget::Stdio {
            command: "python3".to_string(),
            args: vec!["b.py".to_string()],
        });
        let third = plan(http_target());

        transport.prepare_for_test(&first);
        transport.prepare_for_test(&first);
        assert_eq!(state.created.load(Ordering::Relaxed), 1);

        transport.prepare_for_test(&second);
        transport.prepare_for_test(&third);
        assert_eq!(state.created.load(Ordering::Relaxed), 3);
        assert_eq!(transport.inner.cache.lock().expect("lock").entries.len(), 2);

        // The least-recently-used key was evicted, so it is rebuilt anew.
        transport.prepare_for_test(&first);
        assert_eq!(state.created.load(Ordering::Relaxed), 4);
    }
}
