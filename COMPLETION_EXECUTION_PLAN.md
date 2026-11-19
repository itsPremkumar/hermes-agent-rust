# Hermes Backend Rust Rewrite — Full Completion Execution Plan

> Status companion to `RUST_MIGRATION_PLAN.md` (the authoritative progress file).
> This document describes **how** to finish every remaining feature. It does not
> change progress tracking; all STARTED/COMPLETED evidence still goes in §9/§11
> of the authoritative file.

---

## 1. Current verified baseline

| Item | State |
|---|---|
| Gate | `BUILD + PARITY OK — 588 passed` (fmt / clippy -D warnings / cargo deny / cargo test all green; `CARGO_BUILD_JOBS=2` + `CARGO_INCREMENTAL=0` required — 6 GB box OOMs at default parallelism) |
| Crates | 7 (`hermes_core`, `hermes_contracts`, `hermes_config`, `hermes_persistence`, `hermes_providers`, `hermes_py`, `hermes_backend`) |
| Native binary | `hermes_backend.exe` runs: version/tools/sessions/offline run/live turn via fake server |
| Real tools | 16 registered: `current_time`, `echo`, `read_file`, `write_file`, `patch`, `search_files`, `terminal`, `process_manage`, `web_search`, `web_extract`, `execute_code`, `session_search`, `hermes_home`, `memory`, `clarify`, `todo_list` (10 real + 6 fake-sink/fail-closed) |
| CLI | ~11 real commands; catalog of 75 subcommands + 105 slash commands mirrored |
| RPC | 13 real methods; 262-method catalog mirrored; typed dispatcher + golden frames |
| Providers | SSE/policy/registry/credentials/classifier (all 30 reasons)/HTTP transport + Anthropic/Gemini/Codex/Bedrock codecs |
| Persistence | schema + migrations v16–v33 + WAL + writes + backup/restore + portability + retention + FTS |
| Config | YAML round-trip, .env parser/ladder, 1,141 DEFAULT_CONFIG keys mirrored |
| Real completion | **≈35–38% by capability; 0 of 7 §17.8 final gates pass** |

Remaining work is itemised in `RUST_MIGRATION_PLAN.md §9.1` and §4 below.

---

## 2. Governing rules (non-negotiable)

1. **Strangler Fig** — single deployable at all times. Python stays production until all §17.8 gates pass. No big-bang cutover.
2. **Capability ledger is the measure** — not LOC. A row closes only with: Rust implementation + owner + byte-parity contract + verification + rollout + Python-retirement evidence (§17.5).
3. **One complete vertical slice at a time** — integration, docs, tests, observability, rollback. Pure helper ports are optimizations, not capability replacement.
4. **Fixtures first** — record deterministic inputs/outputs from the pinned Python into `migration/fixtures/*.json` using temp homes/temp DBs. Never use production credentials or mutate user state.
5. **No side-effect shadowing** — dual-run only pure/read-only/idempotent work. Tools, sends, writes, auth, cron use fake sinks and recorded inputs.
6. **Freeze contracts** — CLI names/aliases/flags/exit codes, JSON-RPC frames, generated TS, tool schemas, SQLite schema, ACP, plugin `ctx`. Regenerate generated files; never hand-edit.
7. **Compile-time safety** — `#![forbid(unsafe_code)]`, `#![deny(warnings)]`, no `unwrap()`/`expect()` in production paths, `thiserror`, `Option`/`Result`/newtypes, committed lockfile, `cargo deny`.
8. **Profile identity** — `hermes_config::ProfileContext` for every turn/task/callback/cron/delivery/child. Process-global env is never the active profile.
9. **Prompt-cache invariant** — system prompt byte-stable; never swap system prompt, toolset or memory mid-conversation (compression excepted). Verify with invariant tests.
10. **Progress protocol** — before coding set task IN PROGRESS in §9 + append STARTED to §11; on verified completion append COMPLETED with real command output. Update "Last updated". `RUST_MIGRATION_PLAN.md` is the only progress file.
11. **Parallel subagent rule** — one owner per file. Agents never edit the progress file or run the full gate. Parent integrates, resolves conflicts, runs the gate, and records evidence.

---

## 3. Subagent orchestration model

### 3.1 How to split work
- Slice by **bounded context**, not by file count.
- Each agent gets: repo path, exact scope (files it owns), Python source of truth to record from, gate commands it may run, and an explicit "do not touch" list.
- Agents run **targeted** commands only: `cargo fmt`, `cargo clippy -p <crate> --all-targets -- -D warnings`, `cargo test -p <crate> --all-targets`, pytest on their own new test.
- Set `$env:CARGO_TARGET_DIR = ...\rust\target-hermes`. If cargo package-cache lock contention occurs, use an isolated `CARGO_HOME` with junctions/symlinks to the shared registry (a previous agent had to do this).
- All agents use `$env:CARGO_INCREMENTAL=0` and `cargo test -j 1` if memory pressure appears (a previous batch hit OOM with ~0.6 GB free).
- Parent runs `migration/build.ps1` **once after all agents in a batch report**.

### 3.2 File ownership map (critical — prevents integration conflicts)

| Area | Owner files | Other agents must not touch |
|---|---|---|
| Tools batch A | `rust/hermes_backend/src/tools.rs` + its tests + `migration/gen_*tools*.py` | — |
| Tools batch B | `rust/hermes_backend/src/tools.rs` (sequential, not concurrent with A) | — |
| CLI | `rust/hermes_backend/src/cli.rs`, `main.rs`, `lib.rs` | tools.rs, agent_loop.rs, llm.rs |
| Turn loop | `rust/hermes_backend/src/agent_loop.rs`, `llm.rs`, `session.rs` | tools.rs, cli.rs |
| RPC | `rust/hermes_contracts/src/rpc_dispatch.rs` + tests | other hermes_contracts modules |
| Catalogs | `rust/hermes_contracts/src/{rpc_methods,tool_schemas,cli_catalog,config_keys,backend_catalogs}.rs` + their `gen_*.py` | rpc_dispatch.rs |
| Providers | `rust/hermes_providers/src/{anthropic,codex,classifier,transport,policy,registry,credentials,sse}.rs` | — |
| Persistence | `rust/hermes_persistence/src/**` + `migration/gen_schema_sql.py` | — |
| Config | `rust/hermes_config/src/**` | — |
| Core | `rust/hermes_core/src/**` | — |
| New crates | new directory + one line in `rust/Cargo.toml` (parent owns Cargo.toml) | agents request, parent edits |

**Rule:** only one agent may own a given file per batch. If two slices need the same file, split them into sequential batches.

### 3.3 Agent prompt template (copy for each agent)

```
Repo: C:\Users\PREM KUMAR\Videos\hermes-agent (Windows/PowerShell).
Read AGENTS.md and <entry file> first. You are the ONLY agent touching <owned files> in this batch.

TASK: <wave/slice ID> — <one bounded capability>.
Python source of truth: <exact files/functions>.

SCOPE:
1. <exact files to create/modify>
2. Record fixtures from the pinned Python with <generator name> into migration/fixtures/<name>.json
   (temp homes/temp DBs only, no credentials, no user state).
3. Rust implementation in <owned files> with byte-exact output shape.
4. Rust parity test + Python freshness test.

RULES:
- Do NOT edit RUST_MIGRATION_PLAN.md or any file outside scope. Do NOT run migration/build.ps1.
- $env:CARGO_TARGET_DIR = "...\rust\target-hermes"; $env:CARGO_INCREMENTAL=0.
- Run only: cargo fmt, cargo clippy -p <crate> --all-targets -- -D warnings,
  cargo test -p <crate> --all-targets (-j 1 if OOM), pytest <your test>.
- Pinned python: C:\Users\PREM KUMAR\AppData\Local\hermes\installs\70eb0342ec19bb84\test-environment\gen-0e68c597822b4ba88c7b026c592b2484\venv\Scripts\python.exe
  (PYTHONPATH = repo root).
- No unwrap/expect in production paths, no new dependencies without asking parent.
- If a behavior is nondeterministic or side-effectful, mark it PARTIAL and document — never fake it.

REPORT: DONE/PARTIAL, exact files, commands + results, gaps. Concise.
```

---

## 4. Wave-by-wave implementation plan

## F3 — Providers (remaining)

### F3-A: Remaining provider wire protocols
| Slice | Python source | Rust output | Fixture | Gate |
|---|---|---|---|---|
| F3-Gemini | `plugins/model-providers/gemini/client.py`, `interactions.py` (580 LOC) | `hermes_providers::gemini` (`build_request`, `normalize_response`, stream translate) | `gemini_codec.json` | byte-parity replay + freshness |
| F3-Bedrock | `agent/bedrock_adapter.py` | `hermes_providers::bedrock` (Converse request/response) | `bedrock_codec.json` | byte-parity replay + freshness |
| F3-Relay | `agent/relay_llm.py`, `agent/chat_completion_helpers_relay.py` | `hermes_providers::relay` (codec routing + accumulator) | `relay_codec.json` | byte-parity replay + freshness |
| F3-Codex-quirks | `agent/transports/codex.py` endpoint predicates | extend `hermes_providers::codex` with xAI/Azure/Foundry/Astra rules | `codex_quirks.json` | byte-parity replay |

**Subagent split:** 4 agents, each owning one new module in `hermes_providers/src/` (no conflicts), parent registers modules in `lib.rs`.

### F3-B: Auth, credentials, auxiliary
| Slice | Python source | Approach |
|---|---|---|
| F3-Auth | `hermes_cli/auth_*.py`, `agent/anthropic_credentials.py`, `providers/base.py` auth hooks | Pure parts (auth-type inference, token normalization, device-code URL building) first; side-effectful flows use fake HTTP sinks + temp HOME |
| F3-Rotation | `agent/credential_pool.py` (2,966 LOC) selection/rotation/seeding state machine | Port state model + selection as pure functions with injected facts; persistence via temp-home E2E |
| F3-Aux | `agent/auxiliary_client.py` (8,234 LOC), `auxiliary_hooks.py`, `auxiliary_wire.py` | Start with task routing (`_resolve_auto_route`) and request funnels; depends on F4 tool resolution — schedule after F4-Loop |
| F3-Media | `agent/provider_media.py` | Pure cache path/content-type/size-limit helpers + SSRF-safe redirect policy |

**Gate per slice:** per-provider fixture replay; stream ordering/cancel/retry; secrets absent from logs; temp-home E2E for persistence.

---

## F4 — Agent / tools / context (largest wave)

### F4-Tools: ~28 remaining handlers
Split into **sequential batches of 3–4 handlers** (all need `tools.rs`, so one agent per batch, not parallel).

| Batch | Handlers | Python source | Notes |
|---|---|---|---|
| A | `terminal`, `process_manage` | `tools/terminal_tool.py`, `tools/process_registry*.py` | Highest risk: process lifecycle. Use fake process registry first, then real local env with temp cwd. Enforce `build_subprocess_env` contract. |
| B | `execute_code`, `session_search` | `tools/code_execution_tool.py` | Kernel lifecycle; fake kernel sink |
| C | `web_search`, `web_extract` | `tools/web_tools*.py` | Fake HTTP sink; no live network in tests |
| D | `browser_exec`, `browser_vault`, `vision_analyze` | `tools/browser_use_cli.py`, `tools/vision_tools.py` | CDP integration; fake CDP endpoint. Large; may need 2 agents sequential |
| E | `delegate_task` | `tools/delegate_tool.py` + dispatch | Subagent lifecycle; fake child runner |
| F | `cronjob`, `memory`, `todo_list`, `clarify` | respective `tools/*.py` | `memory` is file-based (`memories/*.md` §-delimited) |
| G | `skill_view/manage/list`, `sessions` | respective files | Depends on F8 skill parser |
| H | `TTS`, `image_gen`, `video_gen`, `kanban`, connectors, MCP | respective files | External services → fake sinks |

**Per-handler gate:** exact schema from `TOOL_SCHEMAS`, recorded I/O byte-parity, path-escape guard, bounded output, freshness test, caller routing through `Registry::call`.

### F4-Loop: Full `turn_*.py` phase parity
| Slice | Python source | Rust output |
|---|---|---|
| Loop-A | `turn_preflight*`, `turn_request_assembly`, `turn_api_request` | request builder + preamble |
| Loop-B | `turn_api_error`, `turn_retry_state`, `turn_recovery*` | retry/cooldown/recovery ladder with fake errors |
| Loop-C | `turn_overflow`, `turn_truncation`, `turn_context_compaction` | overflow handling + compression fence |
| Loop-D | `turn_tool_round`, `turn_tool_validation`, `turn_usage`, `turn_final_response`, `turn_finalizer` | tool round + usage accounting + finalization |

**Gates:** deterministic multi-turn transcripts on recorded fixtures; prompt-cache invariant test; failure/cancel/timeout with fakes; no side effects dual-run.

### F4-Context: compression + memory + delegation
- `agent/context_compressor.py` (5,237), `conversation_compression.py` (4,217)
- `agent/memory_provider.py`, `memory_manager.py`, `tools/memory_tool_store.py`
- `agent/delegation_context.py`, `delegation_backends.py`
- **Gate:** byte-parity on recorded summaries; compression is the only cache break; profile-scoped memory flush.

---

## F5 — CLI (remaining 69 commands + 105 slash commands)

| Batch | Commands | Python source |
|---|---|---|
| A | `config get/set/unset`, `model`, `tools`, `status`, `doctor` | `hermes_cli/config.py`, `model_cmd.py`, `doctor.py` |
| B | `setup`, `auth`, `login/logout`, `profile`, `plugins`, `skills` | respective subcommand modules |
| C | `gateway`, `serve`, `dashboard`, `cron`, `send`, `sessions` | respective modules (depends on F6/F7/F8 services) |
| D | `update`, `backup`, `migrate`, `logs`, `insights`, `usage` | updater + admin modules |
| E | REPL/slash registry (`hermes_cli/commands.py`), skins, i18n | `cli.py`, `cli_*_mixin.py` |

**Gate:** command/exit-code/machine-output matrix from pinned Python; profile-aware lifecycle; update snapshot/apply/rollback/verify; Windows/macOS/Linux behavior.

---

## F6 — RPC / dashboard / ACP (remaining 254 methods + transports)

| Slice | Scope | Notes |
|---|---|---|
| RPC-A | Session/agent methods (`session.*`, `agents.*`, `command.*`) | Stateful; needs session registry in Rust |
| RPC-B | Config/tools/commands mutating methods | Needs config write seam + tool routing |
| RPC-C | Approval, billing, gateway, cron, plugins methods | Depends on F7/F8 services |
| RPC-D | Transports: WebSocket + stdio, notifications, reconnect/stream/cancel | Wire contract from `tui_gateway/contracts` |
| RPC-E | Dashboard HTTP API (`web/`, `hermes_cli/web_routers/`) | Contract from FastAPI routes |
| RPC-F | ACP adapter (`acp_adapter/**`) | JSON-RPC server for editors |

**Gate:** golden frames/errors byte-identical; shipped frontend interop; reconnect/cancel contracts.

---

## F7 — Gateway / adapters

| Slice | Scope |
|---|---|
| GW-A | core routing, authz, profile multiplex, delivery, pairing, media, supervision |
| GW-B | discord + slack adapters |
| GW-C | telegram + whatsapp + wecom adapters |
| GW-D | matrix + feishu adapters |
| GW-E | relay + hosted rooms + kanban watchers |

**Gate:** per-adapter fixtures (ingress/egress/media); two-profile isolation; reconnect/rate-limit/shutdown; no wrong-bot delivery; canary with fake then test account.

---

## F8 — Cron / plugins / skills

| Slice | Scope |
|---|---|
| F8-Cron | `cron/scheduler.py`, `cron/jobs.py` — scheduling, ticks, DST/misfire, delivery, occurrences |
| F8-Plugin | discovery, install/catalog, host isolation, `ctx` API, all plugin kinds, boundary lint |
| F8-Skill | activation gates (env/app), curator/learning loop, bundles, hub; extend F8.1 parser gaps |

**Gate:** restart/DST/misfire/duplicate-delivery; plugin conformance + sample plugins; security/path tests; prompt-cache behavior.

---

## F9 — Distribution / cutover

- Rust owns all 3 console scripts + service/desktop launch paths
- Installers (shell/ps1), Docker, Nix, Windows service, updater
- Clean install/upgrade/rollback rehearsed on all targets
- No Python runtime dependency

## F10 — Python retirement

- Delete Python dispatch, `hermes_rs` bridge, all `HERMES_RUST_*` flags
- Process tree contains no CPython/Python subprocess
- Old DB/config upgrades pass; stability window completed
- Docs, installers, locks, automation describe Rust runtime
- **Quote §17.8 verbatim and verify all 7 gates before claiming completion.**

---

## 5. Parallel batch schedule (recommended)

| Batch | Agents | Independent slices (one owner per file) | Expected gate delta |
|---|---|---|---|
| 1 | 3 | `terminal/process_manage` handler · RPC session methods · cron job model | +3–6 tests |
| 2 | 4 | `web_search/web_extract` handler · `execute_code/session_search` handler · Gemini codec · gateway adapter fixtures (discord/telegram) | +5–10 tests |
| 3 | 4 | `memory/clarify/todo` handlers · Bedrock codec · plugin host skeleton · skill activation gates | +5–10 tests |
| 4 | 4 | `delegate_task` handler · ACL/auth flows (pure parts) · ACP adapter · dashboard routes | +5–10 tests |
| 5 | 3 | `browser/vision` handlers · relay codec · MCP client | +4–8 tests |
| 6 | 3 | turn-loop phases A/B/C · remaining CLI commands batch B | +4–8 tests |
| 7+ | 3–4 | remaining waves until §17.5 ledger has no Python-only required row | — |

After each batch: parent integrates → fix regressions → run `migration/build.ps1` → record evidence in §9/§11.

---

## 6. Verification protocol (every slice, every batch)

1. `cargo fmt --all -- --check`
2. `cargo clippy --workspace --all-targets -- -D warnings`
3. `cargo deny check`
4. `cargo test --workspace --all-targets`
5. `<pinned python> -m pytest migration/ -q --no-header` (via `build.ps1`)
6. `powershell -File migration/build.ps1` → must print `BUILD + PARITY OK` with a count **greater** than the previous run
7. Native smoke: `hermes_backend version`, `tools`, `sessions`, `run --prompt "..."` (offline + fake server)
8. Update `RUST_MIGRATION_PLAN.md` §9 tracker + §11 log + header "Last updated" with real command output

**Never** mark COMPLETED on assumption; **never** describe status as "fully Rust" before all §17.8 gates pass.

---

## 7. Risk register

| Risk | Mitigation |
|---|---|
| Big-bang temptation | One bounded slice at a time; single deployable; §17.5 ledger |
| Spec mistranslation | Recorded fixtures + byte-parity replay + integration tests |
| FFI overhead | Coarse stateful native objects; never marshall catalog/DB per call |
| Wire/storage drift | Frozen contracts; generated TS; schema_sql byte-parity |
| Plugin/tools breakage | Preserve `ctx` API; boundary lint; keep tool bodies behind parity gates |
| Prompt-cache violation | Explicit invariant tests in every loop/context slice |
| Subagent file conflicts | One owner per file; parent integrates; no agent edits plan or runs full gate |
| Memory/OOM in parallel builds | `CARGO_INCREMENTAL=0`, `cargo test -j 1`, isolated `CARGO_HOME` if needed |
| Nondeterministic Python output | Record only deterministic cases; document divergence; do not fake parity |

---

## 8. Definition of complete (§17.8, quote verbatim before claiming done)

1. Ledger has no unclassified or required-Python-only backend capability; every required item has Rust implementation, owner, contract tests, rollout and retirement proof.
2. All three console scripts and documented service/desktop launch paths use Rust, and setup/config/auth/update/tools/providers/memory/persistence/agent/gateway/RPC/cron/plugins/skills/ACP journeys work from clean installs.
3. Normal production install and process tree require no CPython, PyO3, Python subprocess, or Python-owned service.
4. Existing user state upgrades without loss; wire contracts compatible or versioned; rollback rehearsed.
5. Rust, JS/client compatibility, platform, security, package and end-to-end suites pass on supported targets; deviations documented.
6. Rust completes the maintainer-defined release stability window with rollback available; only then remove Python runtime packaging/dispatch.
7. Docs, installers, locks, release automation, diagnostics and support text describe the shipped Rust runtime.

Until every gate passes: **partial port / hybrid runtime**. Never "fully Rust".
