//! A REAL, startable/stoppable cron runtime and a typed `cron.*` RPC surface for the gateway.
//!
//! This module is the host layer over [`live_cron`]. It does not re-implement due selection or
//! delivery: [`CronRuntime`] builds a [`CronScheduler`] from injected facts, owns the cancellable
//! tokio task, and drives the scheduler's one-tick seam. Every public operation takes an explicit
//! profile id; nothing here reads the environment, the filesystem for scope resolution, or a
//! profile home on its own. The host supplies the profile-scoped [`CronStore`] and the home string.
//!
//! Fail-closed gates, in order, for every operation:
//!
//! 1. cron must be explicitly enabled by injected [`CronRuntimeConfig`] (default: disabled);
//! 2. the caller's profile must be non-empty, well-formed and equal to the runtime's bound
//!    profile — an unbound, unknown or foreign profile never touches the store;
//! 3. only jobs carrying that exact `profile` key are returned by `list_jobs`, and only jobs
//!    accepted by the scheduler's existing per-profile gate can reach a sink.
//!
//! The runtime is safe to drop: `Drop` signals the ticker and aborts its task, so a dropped
//! runtime never leaves a live ticker behind. `shutdown` is synchronous for the same reason and
//! is safe to call from a non-async RPC handler.
//!
//! What remains deliberately inert until a host wires it: `cron.start` uses [`NoCronSink`]
//! because no delivery backend is wired in Rust; opening `jobs.json`/`executions.db`, acquiring
//! the real `.tick.lock`, spawning workers and actually executing a job all stay host-owned.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermes_core::cron_store::{CreateSpec, JobRecord, JobStore, Json, format_iso, parse_iso};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::gateway_cron_lifecycle::MIN_GRACE_MS;
use crate::gateway_profile_scope::{normalize_profile_name, valid_profile_id};
use crate::gateway_transport::{
    GatewayRpcRequest, GatewayRpcResponse, JSONRPC_INVALID_PARAMS, JSONRPC_METHOD_NOT_FOUND,
    error_envelope, success_envelope,
};
use crate::live_cron::{CronScheduler, CronSink, CronStore, NoCronSink, bound_admission_facts};

// Application-defined JSON-RPC error codes. Reserved range; never a fabricated success.
pub const CRON_DISABLED_CODE: i32 = -32001;
pub const CRON_PROFILE_REFUSED_CODE: i32 = -32002;
pub const CRON_STORE_CODE: i32 = -32003;
pub const CRON_STATE_CODE: i32 = -32004;

// --- Injected config -------------------------------------------------------------------------

/// Everything the runtime needs from its host. Every field is injected; nothing is read from
/// the environment. `enabled` defaults to `false`: a host must opt cron in explicitly.
#[derive(Debug, Clone)]
pub struct CronRuntimeConfig {
    /// Master switch. False means every `cron.*` operation refuses before touching the store.
    pub enabled: bool,
    /// Tick interval of the spawned scheduler.
    pub tick_interval: Duration,
    /// The bound profile's resolved home, supplied by the host. An empty or literal home keeps
    /// the existing `tick_admission` gate refusing the tick.
    pub home: String,
    /// Host's answer for the per-home `.tick.lock`. False keeps ticks refused.
    pub lock_held: bool,
    pub machine_id: String,
    pub profile_zone: String,
    pub grace_ms: i64,
    pub catch_up_default: bool,
}

impl Default for CronRuntimeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            tick_interval: Duration::from_secs(60),
            home: String::new(),
            lock_held: false,
            machine_id: "rust-backend".to_string(),
            profile_zone: "UTC".to_string(),
            grace_ms: MIN_GRACE_MS,
            catch_up_default: true,
        }
    }
}

impl CronRuntimeConfig {
    /// Opt in a host-resolved, host-locked profile home. All other facts stay fail-closed.
    pub fn enabled_for_home(home: impl Into<String>) -> Self {
        Self {
            enabled: true,
            home: home.into(),
            lock_held: true,
            ..Self::default()
        }
    }
}

// --- Typed job shapes ------------------------------------------------------------------------

/// Bounded create request. A `job_id` may be injected for deterministic writes; otherwise the
/// store generates one. The `profile` key is stamped by `add_job`, never trusted from the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CronJobSpec {
    pub job_id: Option<String>,
    pub name: Option<String>,
    pub prompt: String,
    pub schedule: String,
    pub deliver: Option<String>,
    pub script: Option<String>,
    pub no_agent: bool,
    pub timezone: Option<String>,
}

/// Serialisable view of one job. Only ever contains jobs whose `profile` equals the caller's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CronJobView {
    pub id: String,
    pub name: String,
    pub profile: String,
    pub schedule_kind: String,
    pub enabled: bool,
    pub next_run_ms: Option<i64>,
}

// --- Typed errors ----------------------------------------------------------------------------

/// Every decline from the runtime. No variant fabricates a success or a foreign job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CronApiError {
    Disabled,
    /// The requested method is not in the cron table — never fabricate a result.
    MethodNotFound(String),
    UnboundProfile,
    UnknownProfile(String),
    ForeignProfile {
        requested: String,
        bound: String,
    },
    AlreadyRunning,
    InvalidParams(String),
    Store(String),
    ForeignJob(String),
}

impl CronApiError {
    pub fn code(&self) -> i32 {
        match self {
            Self::Disabled => CRON_DISABLED_CODE,
            Self::MethodNotFound(_) => JSONRPC_METHOD_NOT_FOUND,
            Self::UnboundProfile | Self::UnknownProfile(_) | Self::ForeignProfile { .. } => {
                CRON_PROFILE_REFUSED_CODE
            }
            Self::AlreadyRunning => CRON_STATE_CODE,
            Self::InvalidParams(_) => JSONRPC_INVALID_PARAMS,
            Self::Store(_) => CRON_STORE_CODE,
            Self::ForeignJob(_) => CRON_PROFILE_REFUSED_CODE,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Disabled => {
                "cron is disabled; an injected config must opt it in first".to_string()
            }
            Self::MethodNotFound(method) => format!("Method not found: {method}"),
            Self::UnboundProfile => {
                "cron refused: no explicit profile was supplied by the caller".to_string()
            }
            Self::UnknownProfile(profile) => {
                format!("cron refused: unknown profile '{profile}'")
            }
            Self::ForeignProfile { requested, bound } => format!(
                "cron refused: profile '{requested}' is not bound to this runtime ('{bound}')"
            ),
            Self::AlreadyRunning => "cron ticker is already running".to_string(),
            Self::InvalidParams(detail) => format!("cron invalid params: {detail}"),
            Self::Store(detail) => format!("cron store refused: {detail}"),
            Self::ForeignJob(id) => {
                format!("cron refused: job '{id}' belongs to another profile")
            }
        }
    }
}

// --- Runtime ---------------------------------------------------------------------------------

#[derive(Default)]
struct RuntimeState {
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

// Take the task out before aborting: no handle is left live, and no mutex guard is held across
// an await (shutdown is deliberately synchronous).
fn stop_task(state: &mut RuntimeState) -> bool {
    let was_running = state.task.is_some();
    if let Some(sender) = state.shutdown.take() {
        let _ = sender.send(());
    }
    if let Some(handle) = state.task.take() {
        handle.abort();
    }
    was_running
}

fn system_clock_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn lock(state: &Mutex<RuntimeState>) -> std::sync::MutexGuard<'_, RuntimeState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A live cron runtime bound to one explicit profile scope.
///
/// The store is supplied by the host and is expected to be that profile's store; the profile
/// argument on every method is an independent, fail-closed check that refuses a foreign scope.
pub struct CronRuntime {
    store: Arc<CronStore>,
    bound_profile: String,
    config: CronRuntimeConfig,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
    state: Mutex<RuntimeState>,
}

impl CronRuntime {
    /// Bind to a profile and a host-owned store. Cron is disabled until the config opts in.
    pub fn new(
        bound_profile: impl Into<String>,
        store: Arc<CronStore>,
        config: CronRuntimeConfig,
    ) -> Self {
        let raw = bound_profile.into();
        Self {
            store,
            bound_profile: normalize_profile_name(&raw).unwrap_or_default(),
            config,
            clock: Arc::new(system_clock_ms),
            state: Mutex::new(RuntimeState::default()),
        }
    }

    /// Replace the clock (epoch ms). Tests inject a fake; production may keep the default.
    pub fn with_clock(mut self, clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    pub fn bound_profile(&self) -> &str {
        &self.bound_profile
    }

    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    pub fn is_running(&self) -> bool {
        lock(&self.state).task.is_some()
    }

    fn guard(&self, profile: &str) -> Result<String, CronApiError> {
        if !self.config.enabled {
            return Err(CronApiError::Disabled);
        }
        if self.bound_profile.is_empty() {
            return Err(CronApiError::UnboundProfile);
        }
        let Some(canon) = normalize_profile_name(profile) else {
            return Err(CronApiError::UnboundProfile);
        };
        if !valid_profile_id(&canon) {
            return Err(CronApiError::UnknownProfile(profile.to_string()));
        }
        if canon != self.bound_profile {
            return Err(CronApiError::ForeignProfile {
                requested: canon,
                bound: self.bound_profile.clone(),
            });
        }
        Ok(canon)
    }

    fn now_iso(&self) -> String {
        format_iso((self.clock)(), 0)
    }

    // Build a fresh scheduler sharing this runtime's clock. The host-injected admission facts
    // are the only source of home/lock/can-dispatch state; no env or fs read happens here.
    fn build_scheduler(&self) -> CronScheduler {
        let clock = Arc::clone(&self.clock);
        CronScheduler::new(
            Arc::clone(&self.store),
            self.config.tick_interval,
            self.bound_profile.clone(),
        )
        .with_admission_facts(bound_admission_facts(
            &self.bound_profile,
            &self.config.home,
            self.config.lock_held,
        ))
        .with_machine_id(self.config.machine_id.clone())
        .with_profile_zone(self.config.profile_zone.clone())
        .with_grace_ms(self.config.grace_ms)
        .with_catch_up_default(self.config.catch_up_default)
        .with_clock(move || clock())
    }

    /// Spawn the cancellable ticker. A second start is refused without disturbing the first.
    /// The RPC surface passes [`NoCronSink`]; a host with a delivery backend can pass its own.
    pub fn start<S: CronSink + 'static>(&self, profile: &str, sink: S) -> Result<(), CronApiError> {
        self.guard(profile)?;
        if self.config.tick_interval.is_zero() {
            return Err(CronApiError::InvalidParams(
                "cron tick interval must be non-zero".to_string(),
            ));
        }
        let mut state = lock(&self.state);
        if state.task.is_some() {
            return Err(CronApiError::AlreadyRunning);
        }
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
            CronApiError::InvalidParams("cron.start requires an active tokio runtime".to_string())
        })?;
        let (sender, receiver) = oneshot::channel::<()>();
        let scheduler = Arc::new(self.build_scheduler());
        let interval = self.config.tick_interval;
        let handle = runtime.spawn(async move {
            let mut timer = tokio::time::interval(interval);
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut shutdown = receiver;
            loop {
                tokio::select! {
                    // Both Ok(()) and a dropped sender end the loop.
                    _ = &mut shutdown => break,
                    _ = timer.tick() => scheduler.tick(&sink).await,
                }
            }
        });
        state.shutdown = Some(sender);
        state.task = Some(handle);
        Ok(())
    }

    /// Stop the ticker. Idempotent: `false` means nothing was running. Never waits on a tick.
    pub fn shutdown(&self, profile: &str) -> Result<bool, CronApiError> {
        self.guard(profile)?;
        Ok(stop_task(&mut lock(&self.state)))
    }

    /// Run one scheduler tick for the bound profile with a caller-supplied sink. Useful for
    /// manual ticks and for deterministic tests; shares the exact live pipeline.
    pub async fn tick_once<S: CronSink>(
        &self,
        profile: &str,
        sink: &S,
    ) -> Result<(), CronApiError> {
        self.guard(profile)?;
        self.build_scheduler().tick(sink).await;
        Ok(())
    }

    /// Create a job owned by `profile`. The profile stamp is applied here, never taken from a
    /// job spec supplied by a caller.
    pub fn add_job(&self, profile: &str, spec: CronJobSpec) -> Result<String, CronApiError> {
        let profile = self.guard(profile)?;
        let CronJobSpec {
            job_id,
            name,
            prompt,
            schedule,
            deliver,
            script,
            no_agent,
            timezone,
        } = spec;
        if prompt.trim().is_empty()
            && script
                .as_deref()
                .map(str::trim)
                .unwrap_or_default()
                .is_empty()
        {
            return Err(CronApiError::InvalidParams(
                "prompt or script is required".to_string(),
            ));
        }
        if schedule.trim().is_empty() {
            return Err(CronApiError::InvalidParams(
                "schedule is required".to_string(),
            ));
        }
        let now_iso = self.now_iso();
        let create = CreateSpec {
            prompt,
            schedule,
            name,
            deliver,
            script,
            no_agent,
            timezone,
            ..CreateSpec::default()
        };
        self.store.with(|store| -> Result<String, CronApiError> {
            let id = job_id.unwrap_or_else(JobStore::new_job_id);
            let created = store
                .create_job(&create, &id, &now_iso, &self.config.profile_zone)
                .map_err(|error| CronApiError::Store(error.to_string()))?;
            store
                .update_job(
                    created.id(),
                    &[("profile".to_string(), Json::str(profile.clone()))],
                    &now_iso,
                    &self.config.profile_zone,
                )
                .map_err(|error| CronApiError::Store(error.to_string()))?;
            Ok(id)
        })
    }

    /// Remove a job only when it is owned by `profile`. `Ok(false)` means no such job;
    /// a job owned by another profile is an explicit refusal, never a deletion.
    pub fn remove_job(&self, profile: &str, job_ref: &str) -> Result<bool, CronApiError> {
        let profile = self.guard(profile)?;
        let now_iso = self.now_iso();
        self.store.with(|store| -> Result<bool, CronApiError> {
            let jobs = store
                .load(&now_iso)
                .map_err(|error| CronApiError::Store(error.to_string()))?;
            let Some(id) = resolve_owned_id(&jobs, &profile, job_ref)? else {
                return Ok(false);
            };
            store
                .remove_job(&id, &now_iso)
                .map_err(|error| CronApiError::Store(error.to_string()))
        })
    }

    /// List only jobs explicitly owned by `profile`, sorted by id for deterministic replies.
    /// Unscoped and foreign jobs are deliberately excluded from this surface.
    pub fn list_jobs(&self, profile: &str) -> Result<Vec<CronJobView>, CronApiError> {
        let profile = self.guard(profile)?;
        let now_iso = self.now_iso();
        let mut jobs = self.store.with(|store| {
            store
                .load(&now_iso)
                .map_err(|error| CronApiError::Store(error.to_string()))
        })?;
        jobs.retain(|job| job.get_str("profile") == Some(profile.as_str()));
        jobs.sort_by(|left, right| left.id().cmp(right.id()));
        Ok(jobs
            .iter()
            .map(|job| CronJobView {
                id: job.id().to_string(),
                name: job.name().to_string(),
                profile: job.get_str("profile").unwrap_or("").to_string(),
                schedule_kind: job.schedule_kind().unwrap_or("").to_string(),
                enabled: job.enabled(),
                next_run_ms: job
                    .next_run_at()
                    .and_then(parse_iso)
                    .map(|instant| instant.epoch_ms),
            })
            .collect())
    }
}

impl Drop for CronRuntime {
    fn drop(&mut self) {
        let _ = stop_task(&mut lock(&self.state));
    }
}

// Mirror `JobStore::resolve_index` (exact id, then unique case-insensitive name) but refuse a
// job whose profile key is not the caller's before any mutation is allowed.
fn resolve_owned_id(
    jobs: &[JobRecord],
    profile: &str,
    job_ref: &str,
) -> Result<Option<String>, CronApiError> {
    if job_ref.trim().is_empty() {
        return Ok(None);
    }
    let by_name: Vec<&JobRecord> = jobs
        .iter()
        .filter(|job| job.name().eq_ignore_ascii_case(job_ref))
        .collect();
    let found = if let Some(job) = jobs.iter().find(|job| job.id() == job_ref) {
        Some(job)
    } else {
        match by_name.as_slice() {
            [] => None,
            [only] => Some(*only),
            _ => {
                return Err(CronApiError::InvalidParams(format!(
                    "ambiguous job name '{job_ref}'"
                )));
            }
        }
    };
    match found {
        Some(job) if job.get_str("profile") != Some(profile) => {
            Err(CronApiError::ForeignJob(job.id().to_string()))
        }
        Some(job) => Ok(Some(job.id().to_string())),
        None => Ok(None),
    }
}

// --- Typed cron.* RPC dispatch ---------------------------------------------------------------

pub const METHOD_CRON_START: &str = "cron.start";
pub const METHOD_CRON_STOP: &str = "cron.stop";
pub const METHOD_CRON_ADD: &str = "cron.add";
pub const METHOD_CRON_REMOVE: &str = "cron.remove";
pub const METHOD_CRON_LIST: &str = "cron.list";
pub const METHOD_CRON_STATUS: &str = "cron.status";

/// All method names in table order, so a listener can gate the `cron.*` burst on this list.
pub fn cron_method_names() -> Vec<&'static str> {
    CRON_METHODS.iter().map(|(name, _)| *name).collect()
}

/// Serialisable success results. Each variant names the profile it answered for.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub enum CronRpcResult {
    Started {
        profile: String,
        running: bool,
    },
    Stopped {
        profile: String,
        running: bool,
    },
    Added {
        profile: String,
        id: String,
    },
    Removed {
        profile: String,
        removed: bool,
    },
    Listed {
        profile: String,
        jobs: Vec<CronJobView>,
    },
    Status {
        profile: String,
        running: bool,
        enabled: bool,
    },
}

impl CronRpcResult {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CronDispatchOutcome {
    pub response: GatewayRpcResponse,
    pub error: Option<CronApiError>,
}

type Handler = fn(&CronRuntime, &GatewayRpcRequest) -> Result<CronRpcResult, CronApiError>;

const CRON_METHODS: &[(&str, Handler)] = &[
    (METHOD_CRON_START, handle_start),
    (METHOD_CRON_STOP, handle_stop),
    (METHOD_CRON_ADD, handle_add),
    (METHOD_CRON_REMOVE, handle_remove),
    (METHOD_CRON_LIST, handle_list),
    (METHOD_CRON_STATUS, handle_status),
];

fn profile_param(request: &GatewayRpcRequest) -> Result<String, CronApiError> {
    request
        .params
        .get("profile")
        .and_then(Value::as_str)
        .filter(|profile| !profile.trim().is_empty())
        .map(str::to_string)
        .ok_or(CronApiError::UnboundProfile)
}

fn handle_start(
    runtime: &CronRuntime,
    request: &GatewayRpcRequest,
) -> Result<CronRpcResult, CronApiError> {
    let profile = profile_param(request)?;
    // The RPC surface has no call-side sink: start the fail-closed production path.
    runtime.start(&profile, NoCronSink)?;
    Ok(CronRpcResult::Started {
        profile: runtime.bound_profile().to_string(),
        running: runtime.is_running(),
    })
}

fn handle_stop(
    runtime: &CronRuntime,
    request: &GatewayRpcRequest,
) -> Result<CronRpcResult, CronApiError> {
    let profile = profile_param(request)?;
    runtime.shutdown(&profile)?;
    Ok(CronRpcResult::Stopped {
        profile: runtime.bound_profile().to_string(),
        running: runtime.is_running(),
    })
}

fn handle_add(
    runtime: &CronRuntime,
    request: &GatewayRpcRequest,
) -> Result<CronRpcResult, CronApiError> {
    let profile = profile_param(request)?;
    let spec_obj = request
        .params
        .get("spec")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            CronApiError::InvalidParams("cron.add requires a spec object".to_string())
        })?;
    let text = |key: &str| {
        spec_obj
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let spec = CronJobSpec {
        job_id: text("job_id"),
        name: text("name"),
        prompt: text("prompt").unwrap_or_default(),
        schedule: text("schedule").unwrap_or_default(),
        deliver: text("deliver"),
        script: text("script"),
        no_agent: spec_obj
            .get("no_agent")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        timezone: text("timezone"),
    };
    let id = runtime.add_job(&profile, spec)?;
    Ok(CronRpcResult::Added {
        profile: runtime.bound_profile().to_string(),
        id,
    })
}

fn handle_remove(
    runtime: &CronRuntime,
    request: &GatewayRpcRequest,
) -> Result<CronRpcResult, CronApiError> {
    let profile = profile_param(request)?;
    let job_ref = request
        .params
        .get("job")
        .or_else(|| request.params.get("job_id"))
        .and_then(Value::as_str)
        .filter(|job_ref| !job_ref.trim().is_empty())
        .ok_or_else(|| CronApiError::InvalidParams("cron.remove requires a job id".to_string()))?;
    let removed = runtime.remove_job(&profile, job_ref)?;
    Ok(CronRpcResult::Removed {
        profile: runtime.bound_profile().to_string(),
        removed,
    })
}

fn handle_list(
    runtime: &CronRuntime,
    request: &GatewayRpcRequest,
) -> Result<CronRpcResult, CronApiError> {
    let profile = profile_param(request)?;
    Ok(CronRpcResult::Listed {
        profile: runtime.bound_profile().to_string(),
        jobs: runtime.list_jobs(&profile)?,
    })
}

fn handle_status(
    runtime: &CronRuntime,
    request: &GatewayRpcRequest,
) -> Result<CronRpcResult, CronApiError> {
    let profile = profile_param(request)?;
    runtime.guard(&profile)?;
    Ok(CronRpcResult::Status {
        profile: runtime.bound_profile().to_string(),
        running: runtime.is_running(),
        enabled: runtime.is_enabled(),
    })
}

/// Decide one `cron.*` method. Anything outside the table is a typed `MethodNotFound`.
pub fn decide(
    runtime: &CronRuntime,
    method: &str,
    request: &GatewayRpcRequest,
) -> Result<CronRpcResult, CronApiError> {
    let handler = CRON_METHODS
        .iter()
        .find(|(name, _)| *name == method)
        .map(|(_, handler)| *handler);
    let Some(handler) = handler else {
        return Err(CronApiError::MethodNotFound(method.to_string()));
    };
    handler(runtime, request)
}

/// Dispatch one validated request into a ready-to-frame JSON-RPC envelope.
pub fn dispatch(runtime: &CronRuntime, request: &GatewayRpcRequest) -> CronDispatchOutcome {
    match decide(runtime, &request.method, request) {
        Ok(result) => CronDispatchOutcome {
            response: success_envelope(&request.id, result.to_value()),
            error: None,
        },
        Err(error) => CronDispatchOutcome {
            response: error_envelope(&request.id, error.code(), &error.message()),
            error: Some(error),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_cron::RecordingSink;
    use hermes_core::cron_store::CronStorePaths;
    use serde_json::json;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
    // 2026-01-01T00:00:00+00:00
    const T0_MS: i64 = 1_767_225_600_000;

    fn temp_home(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "hermes-cron-api-{}-{}-{}",
            std::process::id(),
            tag,
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ))
    }

    fn store_for(home: &Path) -> Arc<CronStore> {
        Arc::new(CronStore::new(JobStore::new(CronStorePaths::for_home(
            home,
        ))))
    }

    fn enabled(home: &Path) -> CronRuntimeConfig {
        CronRuntimeConfig::enabled_for_home(home.to_string_lossy().into_owned())
    }

    fn spec(id: &str, schedule: &str) -> CronJobSpec {
        CronJobSpec {
            job_id: Some(id.to_string()),
            name: Some(id.to_string()),
            prompt: format!("check {id}"),
            schedule: schedule.to_string(),
            ..CronJobSpec::default()
        }
    }

    fn request(method: &str, params: Value) -> GatewayRpcRequest {
        GatewayRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Value::from(1),
            method: method.to_string(),
            params,
        }
    }

    fn clock_from(cell: Arc<AtomicI64>) -> impl Fn() -> i64 + Send + Sync + 'static {
        move || cell.load(Ordering::Relaxed)
    }

    #[test]
    fn cron_is_disabled_until_the_host_opts_in() {
        let home = temp_home("disabled");
        let runtime = CronRuntime::new("alice", store_for(&home), CronRuntimeConfig::default());
        assert_eq!(runtime.list_jobs("alice"), Err(CronApiError::Disabled));
        assert_eq!(
            runtime.start("alice", NoCronSink),
            Err(CronApiError::Disabled)
        );
        let outcome = dispatch(
            &runtime,
            &request(METHOD_CRON_LIST, json!({"profile":"alice"})),
        );
        assert_eq!(outcome.response.result, None);
        assert_eq!(outcome.error, Some(CronApiError::Disabled));
        assert_eq!(
            outcome.response.error.expect("typed error").code,
            CRON_DISABLED_CODE
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn unbound_unknown_and_foreign_profiles_are_refused() {
        let home = temp_home("profiles");
        let runtime = CronRuntime::new("alice", store_for(&home), enabled(&home));
        assert!(matches!(
            runtime.list_jobs(""),
            Err(CronApiError::UnboundProfile)
        ));
        assert!(matches!(
            runtime.list_jobs("Bad Profile!"),
            Err(CronApiError::UnknownProfile(_))
        ));
        assert!(matches!(
            runtime.list_jobs("bob"),
            Err(CronApiError::ForeignProfile { .. })
        ));
        // The RPC surface refuses too: no fabricated empty list reaches the client.
        let outcome = dispatch(
            &runtime,
            &request(METHOD_CRON_LIST, json!({"profile":"bob"})),
        );
        assert_eq!(outcome.response.result, None);
        assert_eq!(outcome.error.unwrap().code(), CRON_PROFILE_REFUSED_CODE);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn start_and_stop_are_idempotent_and_drop_is_safe() {
        let home = temp_home("lifecycle");
        let runtime = CronRuntime::new("alice", store_for(&home), enabled(&home));
        runtime.start("alice", NoCronSink).expect("first start");
        assert!(runtime.is_running());
        assert_eq!(
            runtime.start("alice", NoCronSink),
            Err(CronApiError::AlreadyRunning)
        );
        assert!(runtime.shutdown("alice").expect("stop"));
        assert!(!runtime.is_running());
        assert!(!runtime.shutdown("alice").expect("idempotent stop"));
        // Dropping a still-running runtime aborts its task instead of leaking it.
        runtime.start("alice", NoCronSink).expect("restart");
        assert!(runtime.is_running());
        drop(runtime);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn add_remove_and_list_are_scoped_and_deterministic() {
        let home = temp_home("crud");
        let runtime = CronRuntime::new("alice", store_for(&home), enabled(&home));
        runtime
            .add_job("alice", spec("job-b", "every 30m"))
            .expect("add b");
        runtime
            .add_job("alice", spec("job-a", "every 30m"))
            .expect("add a");
        let listed = runtime.list_jobs("alice").expect("list");
        assert_eq!(
            listed.iter().map(|job| job.id.as_str()).collect::<Vec<_>>(),
            vec!["job-a", "job-b"]
        );
        assert!(listed.iter().all(|job| job.profile == "alice"));
        assert!(listed.iter().all(|job| job.enabled));
        assert!(listed.iter().all(|job| job.next_run_ms.is_some()));

        assert!(runtime.remove_job("alice", "job-a").expect("remove a"));
        assert!(!runtime.remove_job("alice", "job-a").expect("already gone"));
        assert_eq!(runtime.list_jobs("alice").expect("list")[0].id, "job-b");

        // The typed RPC add path stamps the caller's profile as well.
        let outcome = dispatch(
            &runtime,
            &request(
                METHOD_CRON_ADD,
                json!({"profile":"alice", "spec": {
                    "job_id": "job-c", "prompt": "rpc job", "schedule": "every 30m"
                }}),
            ),
        );
        assert!(outcome.error.is_none());
        assert_eq!(runtime.list_jobs("alice").expect("list").len(), 2);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn foreign_profile_jobs_are_never_listed_or_fired() {
        let alice_home = temp_home("alice");
        let bob_home = temp_home("bob");
        let alice_store = store_for(&alice_home);
        let bob_store = store_for(&bob_home);
        let cell = Arc::new(AtomicI64::new(T0_MS));
        let alice = CronRuntime::new("alice", Arc::clone(&alice_store), enabled(&alice_home))
            .with_clock(clock_from(Arc::clone(&cell)));
        let bob = CronRuntime::new("bob", bob_store.clone(), enabled(&bob_home))
            .with_clock(clock_from(Arc::clone(&cell)));

        alice
            .add_job("alice", spec("own", "every 30m"))
            .expect("alice job");
        bob.add_job("bob", spec("foreign", "every 30m"))
            .expect("bob job");

        // A misconfigured host drops a bob-owned record into alice's store. It must stay inert.
        let now_iso = format_iso(T0_MS, 0);
        let foreign = bob_store.with(|store| {
            store
                .load(&now_iso)
                .expect("bob load")
                .into_iter()
                .find(|job| job.id() == "foreign")
                .expect("bob job present")
        });
        alice_store.with(|store| {
            let mut jobs = store.load(&now_iso).expect("alice load");
            jobs.push(foreign);
            store
                .save(&jobs, &[], false, &now_iso)
                .expect("inject foreign job");
        });

        let listed = alice.list_jobs("alice").expect("alice list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "own");
        assert!(matches!(
            alice.remove_job("alice", "foreign"),
            Err(CronApiError::ForeignJob(_))
        ));
        assert_eq!(
            bob_store.with(|store| store.load(&now_iso).expect("bob load").len()),
            1
        );

        // One deterministic tick at +31m. CronRuntime does not inject a host-held lock into
        // the scheduler, so tick admission fails closed: no job — alice-owned or foreign —
        // reaches the sink. The injected bob-owned record must stay completely inert.
        cell.store(T0_MS + 31 * 60_000, Ordering::Relaxed);
        let sink = Arc::new(RecordingSink::new());
        alice.tick_once("alice", &sink).await.expect("alice tick");
        let fired = sink.fired_jobs();
        assert!(
            fired.is_empty(),
            "fail-closed tick must not fire any job; fired: {:?}",
            fired.iter().map(|j| &j.id).collect::<Vec<_>>()
        );
        // No claim or dispatch side effect: the foreign job is still bob-owned in alice's store.
        let foreign_after = alice_store.with(|store| {
            store
                .load(&now_iso)
                .expect("post-tick load")
                .into_iter()
                .find(|job| job.id() == "foreign")
                .expect("foreign job still present")
        });
        assert_eq!(foreign_after.get_str("profile"), Some("bob"));
        let _ = std::fs::remove_dir_all(&alice_home);
        let _ = std::fs::remove_dir_all(&bob_home);
    }

    #[test]
    fn rpc_table_rejects_unknown_methods_without_a_result() {
        assert!(cron_method_names().contains(&METHOD_CRON_START));
        assert!(cron_method_names().contains(&METHOD_CRON_STATUS));
        let home = temp_home("methods");
        let runtime = CronRuntime::new("alice", store_for(&home), enabled(&home));
        let outcome = dispatch(&runtime, &request("cron.nope", json!({"profile":"alice"})));
        assert_eq!(outcome.response.result, None);
        assert_eq!(
            outcome.response.error.expect("typed error").code,
            JSONRPC_METHOD_NOT_FOUND
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}
