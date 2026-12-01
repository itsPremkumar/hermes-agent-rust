// CronNativeRuntime: a REAL, startable/stoppable native cron runtime for the wire layer.
//
// This module is the native host layer the pure cores defer to. It composes, never
// re-implements:
//   * `cron_runtime::evaluate_tick`            - pure due scan + `plan_delivery` gates;
//   * `gateway_cron_lifecycle::tick_admission` - per-tick admission (fail-closed);
//   * `gateway_cron_lifecycle::slot_claim_verdict` - per-occurrence slot gate;
//   * `live_cron::dispatch_decision`           - admission + slot folded to one verdict;
//   * `live_cron::slot_facts_for_plan`         - `SlotClaimFacts` from a plan + record;
//   * `live_cron::jobs_for_profile`            - cross-profile jobs are never eligible;
//   * `live_cron::bound_admission_facts`       - admission facts from injected facts only;
//   * `hermes_core::cron_store::JobStore::claim_job_for_fire` - durable at-most-once claim.
//
// GOAL: make cron actually run. A `CronNativeRuntime` owns a per-home `.tick.lock`, a timer
// loop on a dedicated worker thread, job spawn through an injected seam, delivery through an
// injected seam, and at-most-once settlement.
//
// `.tick.lock` (`gateway_cron_lifecycle::TICK_LOCK_DIR` + `TICK_LOCK_FILE`, i.e.
// `<store_path>/.tick.lock`; Python `cron/scheduler.py::_get_lock_paths` uses `<home>/cron/.tick.lock`):
// `start` acquires it through the injected `lock` seam FIRST and refuses to start when the
// seam reports it is held (`WireError`). `shutdown` releases it. The runtime never opens or
// creates the lock file itself; the host seam owns the real flock and its `LockGuard` release.
//
// Timer loop: `start` spawns one `std::thread`, checks the stop flag, runs `tick_once`, then
// calls the injected `sleep` seam with the injected tick interval. No tokio, no ambient clock,
// no `std::thread::sleep` inside the runtime. `shutdown` sets the stop flag and releases the
// lock; the caller joins the returned handle. `Drop` shuts down.
//
// Per due occurrence, at-most-once (mirrors `live_cron::CronScheduler::tick_once` ordering):
//   1. `tick_admission` first; a refused tick never opens the store.
//   2. `evaluate_tick` on a profile-scoped snapshot; cross-profile jobs are skipped.
//   3. `slot_claim_verdict` + `dispatch_decision`; a non-`Fire` verdict is dropped.
//   4. `JobStore::claim_job_for_fire` persists `fire_claim` and advances `next_run_at`
//      BEFORE any spawn; a lost/failed claim is skipped. A crash mid-run cannot re-fire.
//   5. `spawn(JobRecord)` (injected). Its `Err` is not retried; at-most-once is preserved.
//   6. `settle`: clear `fire_claim`; a settle failure is ignored, never re-fires.
//   7. `delivery(JobRecord)` (injected, required for a non-headless start). `Err` is not
//      retried; the slot was already consumed.
//
// Spawn and delivery run OUTSIDE the store lock.
//
// Profile scope (`gateway/AGENTS.md` "Profile scope", HX002/HX005): every operation binds one
// explicit `bound_profile`; nothing reads the environment, a profile home, a secret store or
// ambient state; no env var or global is consulted; the store is built from the injected
// `store_path`; a job whose `profile` names a different profile is never selected, claimed,
// spawned or delivered; an unbound/empty profile refuses `start`. No cross-profile reads.
//
// `.tick.lock` + lock rules (`gateway/AGENTS.md` "Token locks", `cron/scheduler.py`):
// one lock per home/cron-dir; `start` refuses if the seam says it is held; the lock is held
// for the runtime's lifetime; `shutdown` releases; a second `start` while held is refused.
// Lock contention/failure is `WireError`, never silently treated as "not contended".
//
// No secrets. `WireError` is the closed set of static sentences from `wire_platform_clients`;
// no profile, path, job id, token, URL, secret or store error string is rendered into any
// `WireError`. `JobStore`/`StoreError` detail is swallowed; spawn/delivery refusals carry
// only the injected `WireError`, which is a static variant. No secret is stored.
//
// Fail closed. No fabricated success. Cron is inert until a host wires `start`; a missing
// delivery seam (headless) refuses `start`; an unbound profile refuses; a zero tick interval
// refuses; no delivery is invented. The `spawn` seam is required; `settle`/`delivery`
// failures never re-fire. NOTHING here spawns a real process, sends a real notification,
// opens a real lock file, reads env, or contacts a network itself; it calls the injected
// seams. Inert until `start`.
//
// No `unsafe`. No new dependencies. `//` comments only. `#![deny(warnings)]`.
//
// HOST WIRING (done by the parent, not here):
//   * declare `pub mod wire_cron_runtime;` in `src/lib.rs`;
//   * build `CronNativeRuntime` with the bound profile's resolved store path (`<home>/cron`,
//     profile-aware on the host; never a `~/.hermes` literal), the bound profile id, a
//     non-zero tick interval, an injected clock (epoch ms), an injected sleep, a `lock` seam
//     that acquires `<store_path>/.tick.lock` (flock/msvcrt; `WireError::TransportRefused`
//     when held) returning a `LockGuard` that releases on `shutdown`, a `spawn` seam
//     (`JobRecord -> Result<(), WireError>`), and a `Some(delivery)` seam
//     (`JobRecord -> Result<(), WireError>`); pass `None` only for a headless probe that
//     should refuse `start`;
//   * the host binds its profile scope for the whole tick (`gateway/AGENTS.md` Profile scope);
//     a job carrying a foreign `profile` stays inert;
//   * `start`, then `shutdown`, then `JoinHandle::join`.
//
// E2E seam: this build cannot run cargo, so the parent compiles and wires. Until a host
// calls `start`, no branch opens a lock, reads ambient state, spawns, or delivers.

#![forbid(unsafe_code)]
#![deny(warnings)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use hermes_core::cron_store::{CronStorePaths, JobRecord, JobStore, Json, LedgerRow, format_iso};

use crate::cron_runtime::{TickContext, evaluate_tick};
use crate::gateway_cron_lifecycle::{
    MIN_GRACE_MS, TICK_LOCK_FILE, slot_claim_verdict, tick_admission,
};
use crate::live_cron::{
    DispatchDecision, SlotFactInputs, bound_admission_facts, dispatch_decision, jobs_for_profile,
    slot_facts_for_plan,
};
use crate::wire_platform_clients::WireError;

// --------------------------------------------------------------------------- //
// `.tick.lock` guard. The injected `lock` seam acquires; releasing happens once,
// on `shutdown`/`Drop`. No filesystem touch here.
// --------------------------------------------------------------------------- //

// Releases one acquired `.tick.lock`. `on_release` runs at most once. `noop` when the seam
// has nothing to release. Opaque to callers; constructed via `LockGuard::new`.
pub struct LockGuard {
    on_release: Option<Box<dyn FnOnce() + Send + 'static>>,
}

impl LockGuard {
    // Wrap a release action. `f` runs once when the guard is released or dropped.
    pub fn new(on_release: impl FnOnce() + Send + 'static) -> Self {
        Self {
            on_release: Some(Box::new(on_release)),
        }
    }

    // A guard with nothing to release.
    pub fn noop() -> Self {
        Self { on_release: None }
    }

    // Release explicitly. Equivalent to dropping.
    pub fn release(mut self) {
        self.release_inner();
    }

    fn release_inner(&mut self) {
        if let Some(on_release) = self.on_release.take() {
            on_release();
        }
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        self.release_inner();
    }
}

// --------------------------------------------------------------------------- //
// Injected seams. All are `Arc`, `Send + Sync`; nothing reads env/home/secrets.
// --------------------------------------------------------------------------- //

// Wall clock, epoch milliseconds. Injected; no ambient `SystemTime` read.
pub type ClockSeam = Arc<dyn Fn() -> i64 + Send + Sync>;

// Injected sleep for the timer loop. The runtime never calls `std::thread::sleep`.
pub type SleepSeam = Arc<dyn Fn(Duration) + Send + Sync>;

// Acquires `<store_path>/.tick.lock`. `WireError` (e.g. `TransportRefused`) when held/failed.
// No path/secret is rendered into the `WireError`. Returns a `LockGuard`.
pub type LockSeam = Arc<dyn Fn(&Path) -> Result<LockGuard, WireError> + Send + Sync>;

// Spawn one claimed job. `JobRecord -> Result<(), WireError>`. `Err` is not retried.
pub type SpawnSeam = Arc<dyn Fn(JobRecord) -> Result<(), WireError> + Send + Sync>;

// Deliver one claimed job. `JobRecord -> Result<(), WireError>`. `Err` is not retried.
// A `None` delivery seam is headless: `start` refuses.
pub type DeliverySeam = Arc<dyn Fn(JobRecord) -> Result<(), WireError> + Send + Sync>;

// --------------------------------------------------------------------------- //
// The runtime.
// --------------------------------------------------------------------------- //

struct Core {
    cron_dir: PathBuf,
    bound_profile: String,
    tick_interval: Duration,
    clock: ClockSeam,
    sleep: SleepSeam,
    lock: LockSeam,
    spawn: SpawnSeam,
    delivery: Option<DeliverySeam>,
    store: Mutex<JobStore>,
    held_lock: Mutex<Option<LockGuard>>,
    stop: Arc<AtomicBool>,
    started: AtomicBool,
    machine_id: String,
    profile_zone: String,
    grace_ms: i64,
    catch_up_default: bool,
    claim_counter: AtomicU64,
}

// A native cron runtime bound to one explicit profile scope. Cheap to `Clone`; clones share
// the same store, lock, stop flag and bound profile. `Send + Sync`.
#[derive(Clone)]
pub struct CronNativeRuntime {
    core: Arc<Core>,
}

impl CronNativeRuntime {
    // Bind a runtime. `store_path` is the profile-scoped cron directory (or its `jobs.json`;
    // the directory is used). `bound_profile` must be non-empty. Nothing is read from env.
    // `delivery` `None` => headless; `start` refuses. `tick_interval` must be non-zero.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store_path: impl Into<PathBuf>,
        bound_profile: impl Into<String>,
        tick_interval: Duration,
        clock: ClockSeam,
        sleep: SleepSeam,
        lock: LockSeam,
        spawn: SpawnSeam,
        delivery: Option<DeliverySeam>,
    ) -> Self {
        let store_path = store_path.into();
        let cron_dir = cron_dir_for(&store_path);
        let store = JobStore::new(CronStorePaths {
            cron_dir: cron_dir.clone(),
        });
        Self {
            core: Arc::new(Core {
                cron_dir,
                bound_profile: bound_profile.into().trim().to_string(),
                tick_interval,
                clock,
                sleep,
                lock,
                spawn,
                delivery,
                store: Mutex::new(store),
                held_lock: Mutex::new(None),
                stop: Arc::new(AtomicBool::new(false)),
                started: AtomicBool::new(false),
                machine_id: "rust-cron-native".to_string(),
                profile_zone: "UTC".to_string(),
                grace_ms: MIN_GRACE_MS,
                catch_up_default: true,
                claim_counter: AtomicU64::new(0),
            }),
        }
    }

    // The bound profile id. Never read from env.
    pub fn bound_profile(&self) -> &str {
        &self.core.bound_profile
    }

    // The injected tick interval.
    pub fn tick_interval(&self) -> Duration {
        self.core.tick_interval
    }

    // The `<store_path>/.tick.lock` path handed to the `lock` seam.
    pub fn lock_path(&self) -> PathBuf {
        self.core.cron_dir.join(TICK_LOCK_FILE)
    }

    // Whether `start` has been called and not yet `shutdown`.
    pub fn is_running(&self) -> bool {
        self.core.started.load(Ordering::SeqCst)
    }

    // Whether a `.tick.lock` guard is currently held.
    pub fn lock_held(&self) -> bool {
        lock_mutex(&self.core.held_lock).is_some()
    }

    // Start the timer loop on one worker thread. Acquires `.tick.lock` first via `lock`;
    // refuses `WireError::EmptyProfile` (unbound profile), `WireError::TransportRefused`
    // (headless: no delivery; zero tick interval; already running; lock propagated/refused;
    // worker spawn failed). The caller `shutdown`s then `JoinHandle::join`s.
    pub fn start(&self) -> Result<JoinHandle<()>, WireError> {
        if self.core.bound_profile.trim().is_empty() {
            return Err(WireError::EmptyProfile);
        }
        // Headless refusal: no delivery seam wired.
        if self.core.delivery.is_none() {
            return Err(WireError::TransportRefused);
        }
        if self.core.tick_interval.is_zero() {
            return Err(WireError::TransportRefused);
        }
        if self.core.started.swap(true, Ordering::SeqCst) {
            return Err(WireError::TransportRefused);
        }

        // Acquire `.tick.lock` first. Fail if held. No env/fs here; the seam owns the lock.
        let lock_path = self.lock_path();
        let guard = match (self.core.lock)(lock_path.as_path()) {
            Ok(guard) => guard,
            Err(error) => {
                self.core.started.store(false, Ordering::SeqCst);
                return Err(error);
            }
        };
        *lock_mutex(&self.core.held_lock) = Some(guard);
        self.core.stop.store(false, Ordering::SeqCst);

        let core = Arc::clone(&self.core);
        let stop = Arc::clone(&core.stop);
        let interval = core.tick_interval;
        let spawned = std::thread::Builder::new()
            .name("hermes-cron-native".to_string())
            .spawn(move || {
                loop {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    core.tick_once();
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    (core.sleep)(interval);
                }
            });

        match spawned {
            Ok(handle) => Ok(handle),
            Err(_) => {
                // Release the just-acquired lock; no worker exists.
                let taken = lock_mutex(&self.core.held_lock).take();
                drop(taken);
                self.core.started.store(false, Ordering::SeqCst);
                Err(WireError::TransportRefused)
            }
        }
    }

    // Stop the loop and release `.tick.lock`. Idempotent. Safe from a non-async caller.
    // Does not join; the caller joins the `JoinHandle` from `start`.
    pub fn shutdown(&self) {
        self.core.stop.store(true, Ordering::SeqCst);
        let taken = lock_mutex(&self.core.held_lock).take();
        drop(taken); // releases the lock
        self.core.started.store(false, Ordering::SeqCst);
    }

    // Run exactly one tick synchronously (same pipeline as the worker). No lock change.
    pub fn tick_once(&self) {
        self.core.tick_once();
    }
}

impl Drop for CronNativeRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// --------------------------------------------------------------------------- //
// Tick pipeline on `Core`.
// --------------------------------------------------------------------------- //

impl Core {
    fn tick_once(&self) {
        let now_ms = (self.clock)();
        let now_iso = format_iso(now_ms, 0);
        let home = self.home_string();

        // 1. Admission first; a refused tick never opens the store. We hold `.tick.lock`.
        let lock_held = lock_mutex(&self.held_lock).is_some();
        let facts = bound_admission_facts(&self.bound_profile, &home, lock_held);
        let admission = tick_admission(&facts);
        if !admission.admit {
            return;
        }

        let completed: Vec<LedgerRow> = Vec::new();
        let in_flight: HashSet<String> = HashSet::new();

        let claimed: Vec<JobRecord> = {
            let mut store = lock_mutex(&self.store);
            let jobs = match store.load(&now_iso) {
                Ok(jobs) => jobs,
                Err(_) => return,
            };
            // Cross-profile skipped: only this bound profile's jobs + unscoped jobs.
            let scoped: Vec<JobRecord> = jobs_for_profile(&jobs, &self.bound_profile)
                .into_iter()
                .cloned()
                .collect();
            let ctx = TickContext {
                now_ms,
                now_iso: now_iso.clone(),
                jobs: scoped.clone(),
                last_run: completed.clone(),
                profile: self.bound_profile.clone(),
                grace_ms: self.grace_ms,
                in_flight: in_flight.clone(),
            };
            let outcome = evaluate_tick(&ctx);
            let mut claimed = Vec::new();
            for plan in outcome.plans {
                let Some(record) = scoped.iter().find(|job| job.id() == plan.job_id) else {
                    continue;
                };
                // Cross-profile skipped, independently of `evaluate_tick`'s own gate.
                if !profile_admits(record, &self.bound_profile) {
                    continue;
                }
                // Per-slot claim gate folded with admission.
                let slot = slot_facts_for_plan(
                    record,
                    &plan,
                    SlotFactInputs {
                        machine_id: &self.machine_id,
                        now_ms,
                        completed: &completed,
                        in_flight: &in_flight,
                        catch_up_default: self.catch_up_default,
                        store_unwritable: false,
                    },
                );
                let claim = slot_claim_verdict(&slot);
                match dispatch_decision(&admission, &claim) {
                    DispatchDecision::Fire => {}
                    _ => continue,
                }
                // At-most-once: persist `fire_claim` + advance `next_run_at` BEFORE spawn.
                let token = format!(
                    "cron-native-{}",
                    self.claim_counter.fetch_add(1, Ordering::SeqCst)
                );
                match store.claim_job_for_fire(
                    &plan.job_id,
                    &now_iso,
                    &self.machine_id,
                    &token,
                    &completed,
                    &self.profile_zone,
                ) {
                    Ok(Some(claimed_record)) => claimed.push(claimed_record),
                    Ok(None) => continue,
                    Err(_) => continue,
                }
            }
            claimed
        };

        // Dispatch outside the store lock. No retry: the slot was already consumed.
        for job in claimed {
            let _ = (self.spawn)(job.clone()); // at-most-once; spawn `Err` not retried
            self.settle(job.id(), &now_iso);
            if let Some(delivery) = &self.delivery {
                let _ = delivery(job.clone()); // `Err` not retried; slot already consumed
            }
        }
    }

    // Settle a claimed occurrence: clear `fire_claim`. A failure is ignored; never re-fires.
    fn settle(&self, job_id: &str, now_iso: &str) {
        let mut store = lock_mutex(&self.store);
        let _ = store.update_job(
            job_id,
            &[("fire_claim".to_string(), Json::Null)],
            now_iso,
            &self.profile_zone,
        );
    }

    fn home_string(&self) -> String {
        self.cron_dir.to_string_lossy().into_owned()
    }
}

// --------------------------------------------------------------------------- //
// Helpers.
// --------------------------------------------------------------------------- //

fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// A store path naming `jobs.json` resolves to its directory; a directory is used as-is.
fn cron_dir_for(store_path: &Path) -> PathBuf {
    if store_path
        .file_name()
        .is_some_and(|name| name == std::ffi::OsStr::new("jobs.json"))
    {
        store_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    } else {
        store_path.to_path_buf()
    }
}

// A job with no `profile`, an empty `profile`, or `profile == bound_profile` is eligible;
// any other `profile` (cross-profile) is skipped.
fn profile_admits(job: &JobRecord, bound_profile: &str) -> bool {
    match job.get_str("profile") {
        Some(owner) => owner.is_empty() || owner == bound_profile,
        None => true,
    }
}

// --------------------------------------------------------------------------- //
// Tests: fake lock / clock / spawn / sleep. No real lock file, no env, no fs profile,
// no network, no real time, no process spawn.
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    // 2026-01-01T00:00:00+00:00
    const T0_MS: i64 = 1_767_225_600_000;
    const SECRET: &str = "sk-cron-native-secret-9f4c2a";

    struct Harness {
        _dir: PathBuf,
        acquired: Arc<AtomicUsize>,
        released: Arc<AtomicUsize>,
        spawned: Arc<AtomicUsize>,
        delivered: Arc<AtomicUsize>,
        slept: Arc<AtomicUsize>,
        slept_for: Arc<Mutex<Vec<Duration>>>,
        clock_ms: Arc<AtomicU64>,
        // captured spawned records
        spawned_records: Arc<Mutex<Vec<JobRecord>>>,
    }

    impl Harness {
        fn new(jobs_json: &str) -> (Self, PathBuf) {
            let dir = std::env::temp_dir().join(format!(
                "hermes-cron-native-{}-{}",
                std::process::id(),
                TEST_SEQ.fetch_add(1, Ordering::SeqCst)
            ));
            std::fs::create_dir_all(&dir).expect("create temp cron dir");
            std::fs::write(dir.join("jobs.json"), jobs_json).expect("write jobs.json");
            let harness = Self {
                _dir: dir.clone(),
                acquired: Arc::new(AtomicUsize::new(0)),
                released: Arc::new(AtomicUsize::new(0)),
                spawned: Arc::new(AtomicUsize::new(0)),
                delivered: Arc::new(AtomicUsize::new(0)),
                slept: Arc::new(AtomicUsize::new(0)),
                slept_for: Arc::new(Mutex::new(Vec::new())),
                clock_ms: Arc::new(AtomicU64::new(T0_MS as u64 + 10_000)),
                spawned_records: Arc::new(Mutex::new(Vec::new())),
            };
            (harness, dir)
        }

        fn lock_seam(&self) -> LockSeam {
            let acquired = Arc::clone(&self.acquired);
            let released = Arc::clone(&self.released);
            Arc::new(move |_path: &Path| -> Result<LockGuard, WireError> {
                acquired.fetch_add(1, Ordering::SeqCst);
                let released = Arc::clone(&released);
                Ok(LockGuard::new(move || {
                    released.fetch_add(1, Ordering::SeqCst);
                }))
            })
        }

        fn clock_seam(&self) -> ClockSeam {
            let clock = Arc::clone(&self.clock_ms);
            Arc::new(move || clock.load(Ordering::SeqCst) as i64)
        }

        fn sleep_seam(&self) -> SleepSeam {
            let slept = Arc::clone(&self.slept);
            let slept_for = Arc::clone(&self.slept_for);
            Arc::new(move |d: Duration| {
                slept.fetch_add(1, Ordering::SeqCst);
                slept_for.lock().expect("slept lock").push(d);
                // tiny real yield so a no-op fake sleep does not spin the CPU in tests
                std::thread::sleep(Duration::from_millis(1));
            })
        }

        fn spawn_seam(&self) -> SpawnSeam {
            let spawned = Arc::clone(&self.spawned);
            let records = Arc::clone(&self.spawned_records);
            Arc::new(move |job: JobRecord| -> Result<(), WireError> {
                spawned.fetch_add(1, Ordering::SeqCst);
                records.lock().expect("spawn lock").push(job);
                Ok(())
            })
        }

        fn delivery_seam(&self) -> DeliverySeam {
            let delivered = Arc::clone(&self.delivered);
            Arc::new(move |_job: JobRecord| -> Result<(), WireError> {
                delivered.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }

        fn runtime(&self, dir: &Path, profile: &str, delivery: bool) -> CronNativeRuntime {
            CronNativeRuntime::new(
                dir.to_path_buf(),
                profile.to_string(),
                Duration::from_millis(5),
                self.clock_seam(),
                self.sleep_seam(),
                self.lock_seam(),
                self.spawn_seam(),
                if delivery {
                    Some(self.delivery_seam())
                } else {
                    None
                },
            )
        }
    }

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn due_job(id: &str, profile: Option<&str>) -> String {
        let profile_field = match profile {
            Some(p) => format!(",\"profile\":\"{p}\""),
            None => String::new(),
        };
        format!(
            "{{\"id\":\"{id}\",\"name\":\"{id}\",\"schedule\":{{\"kind\":\"interval\",\"minutes\":1,\"display\":\"every 1m\"}},\"enabled\":true,\"next_run_at\":\"2026-01-01T00:00:00+00:00\",\"prompt\":\"hello\",\"state\":\"scheduled\"{profile_field}}}"
        )
    }

    fn store_body(jobs: &str) -> String {
        format!("{{\"jobs\":[{jobs}]}}")
    }

    fn wait_for(mut predicate: impl FnMut() -> bool) {
        for _ in 0..500 {
            if predicate() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("condition was not met before the test deadline");
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    // due fires once: one due job -> spawn once + delivery once; a second tick does not re-fire.
    #[test]
    fn due_fires_once_with_fake_lock_clock_spawn_sleep() {
        let body = store_body(&due_job("job-1", Some("alice")));
        let (h, dir) = Harness::new(&body);
        let rt = h.runtime(&dir, "alice", true);

        let handle = rt.start().expect("start");
        assert!(rt.is_running());
        assert_eq!(h.acquired.load(Ordering::SeqCst), 1); // `.tick.lock` acquired
        // Wait until the worker reaches `(core.sleep)(interval)`: `spawned` fires before
        // settle, and `stop` is checked before `sleep`, so waiting on `spawned` races.
        wait_for(|| h.slept.load(Ordering::SeqCst) >= 1);
        // let any extra (spinning) ticks run; at-most-once must hold
        std::thread::sleep(Duration::from_millis(15));
        rt.shutdown();
        handle.join().expect("join");

        assert_eq!(
            h.spawned.load(Ordering::SeqCst),
            1,
            "due job fires exactly once"
        );
        assert_eq!(h.delivered.load(Ordering::SeqCst), 1);
        let spawned = h.spawned_records.lock().expect("spawn lock");
        assert_eq!(spawned.len(), 1);
        assert_eq!(spawned[0].id(), "job-1");
        // injected sleep used the injected tick interval
        let slept_for = h.slept_for.lock().expect("slept lock");
        assert!(!slept_for.is_empty());
        assert!(slept_for.iter().all(|d| *d == Duration::from_millis(5)));
        assert_eq!(h.released.load(Ordering::SeqCst), 1); // shutdown releases `.tick.lock`
        assert!(!rt.is_running());
        assert!(!rt.lock_held());
        cleanup(&dir);
    }

    // lock contention refused: seam says held -> start refuses, no worker, no spawn.
    #[test]
    fn lock_contention_refused() {
        let body = store_body(&due_job("job-1", Some("alice")));
        let (h, dir) = Harness::new(&body);
        let contended: LockSeam = Arc::new(|_path: &Path| -> Result<LockGuard, WireError> {
            Err(WireError::TransportRefused)
        });
        let rt = CronNativeRuntime::new(
            dir.clone(),
            "alice".to_string(),
            Duration::from_millis(5),
            h.clock_seam(),
            h.sleep_seam(),
            contended,
            h.spawn_seam(),
            Some(h.delivery_seam()),
        );
        let err = rt.start().expect_err("lock contention refused");
        assert_eq!(err, WireError::TransportRefused);
        assert!(!rt.is_running());
        assert!(!rt.lock_held());
        assert_eq!(h.spawned.load(Ordering::SeqCst), 0);
        assert_eq!(h.acquired.load(Ordering::SeqCst), 0); // contended seam owns accounting
        cleanup(&dir);
    }

    // cross-profile skipped: a job owned by another profile is never spawned.
    #[test]
    fn cross_profile_skipped() {
        let body = store_body(&due_job("foreign", Some("bob")));
        let (h, dir) = Harness::new(&body);
        let rt = h.runtime(&dir, "alice", true);

        let handle = rt.start().expect("start");
        assert_eq!(h.acquired.load(Ordering::SeqCst), 1);
        std::thread::sleep(Duration::from_millis(20));
        rt.shutdown();
        handle.join().expect("join");

        assert_eq!(h.spawned.load(Ordering::SeqCst), 0, "cross-profile skipped");
        assert_eq!(h.delivered.load(Ordering::SeqCst), 0);
        cleanup(&dir);
    }

    // shutdown releases the lock. Idempotent. Releases after `start`.
    #[test]
    fn shutdown_releases_lock() {
        let body = store_body(&due_job("job-1", Some("alice")));
        let (h, dir) = Harness::new(&body);
        let rt = h.runtime(&dir, "alice", true);
        let handle = rt.start().expect("start");
        assert_eq!(h.acquired.load(Ordering::SeqCst), 1);
        assert!(rt.lock_held());
        assert_eq!(h.released.load(Ordering::SeqCst), 0);
        rt.shutdown();
        assert_eq!(h.released.load(Ordering::SeqCst), 1);
        assert!(!rt.lock_held());
        handle.join().expect("join");
        rt.shutdown(); // idempotent
        assert_eq!(h.released.load(Ordering::SeqCst), 1);
        cleanup(&dir);
    }

    // headless refused: no delivery seam -> start refuses; no lock acquired; no spawn.
    #[test]
    fn headless_refused_when_no_delivery() {
        let body = store_body(&due_job("job-1", Some("alice")));
        let (h, dir) = Harness::new(&body);
        let rt = h.runtime(&dir, "alice", false); // headless: no delivery
        let err = rt.start().expect_err("headless refused");
        assert_eq!(err, WireError::TransportRefused);
        assert!(!rt.is_running());
        assert!(!rt.lock_held());
        assert_eq!(h.acquired.load(Ordering::SeqCst), 0);
        assert_eq!(h.spawned.load(Ordering::SeqCst), 0);
        cleanup(&dir);
    }

    // no-secret-error: no secret/path/profile/job text in any rendering of WireError.
    #[test]
    fn no_secret_error() {
        let body = store_body(&due_job("job-1", Some("alice")));
        let (h, dir) = Harness::new(&body);
        let secret_dir = dir.join(SECRET);
        std::fs::create_dir_all(&secret_dir).expect("secret dir");
        std::fs::write(secret_dir.join("jobs.json"), &body).expect("write");
        // headless + unbound + contended all render statically
        let headless = CronNativeRuntime::new(
            secret_dir.clone(),
            "alice".to_string(),
            Duration::from_millis(5),
            h.clock_seam(),
            h.sleep_seam(),
            h.lock_seam(),
            h.spawn_seam(),
            None,
        );
        let unbound = CronNativeRuntime::new(
            secret_dir.clone(),
            "   ".to_string(),
            Duration::from_millis(5),
            h.clock_seam(),
            h.sleep_seam(),
            h.lock_seam(),
            h.spawn_seam(),
            Some(h.delivery_seam()),
        );
        let contended = CronNativeRuntime::new(
            secret_dir.clone(),
            "alice".to_string(),
            Duration::from_millis(5),
            h.clock_seam(),
            h.sleep_seam(),
            Arc::new(|_p: &Path| -> Result<LockGuard, WireError> {
                Err(WireError::TransportRefused)
            }),
            h.spawn_seam(),
            Some(h.delivery_seam()),
        );

        let errors = [
            headless.start().expect_err("headless"),
            unbound.start().expect_err("unbound"),
            contended.start().expect_err("contended"),
        ];
        for error in errors {
            let rendered = [
                error.as_str().to_string(),
                error.message().to_string(),
                error.to_string(),
                format!("{error:?}"),
            ];
            for text in rendered {
                assert!(!text.contains(SECRET), "secret leaked: {text}");
                assert!(!text.contains("job-1"), "job id leaked: {text}");
                assert!(!text.contains("alice"), "profile leaked: {text}");
                assert!(!text.contains(".tick.lock"), "path leaked: {text}");
                assert!(!text.contains("jobs.json"), "path leaked: {text}");
            }
        }
        cleanup(&dir);
    }

    // `.tick.lock` path: `<store_path>/.tick.lock`; `jobs.json` resolves to its directory.
    #[test]
    fn tick_lock_path_is_dot_tick_lock() {
        let body = store_body(&due_job("job-1", Some("alice")));
        let (h, dir) = Harness::new(&body);
        let rt = h.runtime(&dir, "alice", true);
        assert_eq!(rt.lock_path(), dir.join(".tick.lock"));
        assert_eq!(rt.bound_profile(), "alice");
        assert_eq!(rt.tick_interval(), Duration::from_millis(5));
        // injected lock receives the `.tick.lock` path
        let seen = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let seen_clone = Arc::clone(&seen);
        let capturing: LockSeam = Arc::new(move |p: &Path| -> Result<LockGuard, WireError> {
            seen_clone.lock().expect("seen").push(p.to_path_buf());
            Ok(LockGuard::noop())
        });
        let rt2 = CronNativeRuntime::new(
            dir.join("jobs.json"), // store path may name jobs.json
            "alice".to_string(),
            Duration::from_millis(5),
            h.clock_seam(),
            h.sleep_seam(),
            capturing,
            h.spawn_seam(),
            Some(h.delivery_seam()),
        );
        let handle = rt2.start().expect("start");
        rt2.shutdown();
        handle.join().expect("join");
        let got = seen.lock().expect("seen").clone();
        assert_eq!(got, vec![dir.join(".tick.lock")]);
        cleanup(&dir);
    }
}
