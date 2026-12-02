# Remaining Python backend â†’ Rust: inventory and execution plan

> **Status (2026-11-27): partial/hybrid.** A full chat turn works in the official Desktop UI
> against the Rust gateway, and the TUI does too. That is **not** a full backend port:
> Â§17.8 gates remain **0/7**, and Python is still the production implementation/parity oracle.
> Every number below comes from repository file counts, `RUST_MIGRATION_PLAN.md` Â§17, and
> source-line checks â€” not from an estimate.

## 1. What Rust already owns (verified live)

| Capability | Rust owner | Evidence |
|---|---|---|
| WS `/api/ws` transport + JSON-RPC envelopes | `gateway_transport.rs` | 101 handshake, real frame codec |
| Desktop boot RPCs, secret redaction, model/profiles/plugins catalogs | `gateway_boot.rs`, `gateway_desktop.rs` | live WS probe |
| REST GET `/api/config`, `/config/defaults`, `/sessions`, `/profiles`, `/health`, `/status` | `gateway_rest.rs` | live HTTP probe, 29 replay cases |
| Admission, turn frames, session decisions | `gateway_turn.rs`, `gateway_state.rs` | real `prompt.submit` turn |
| Canonical events + chunked `message.delta` | `gateway_events.rs`, `gateway_stream.rs` | seq 1â†’2â†’3â†’4â†’5, UI rendered full reply |
| Native agent loop with **real** tools | `agent_loop.rs`, `tools.rs` | `read_file`, `write_file`, `patch`, `search_files`, `memory`, `todo_list`, `current_time`, `echo`, `hermes_home` execute natively (9 native-local + 11 sink-only + 50 seam-only = 70) |
| Provider codecs + reqwest transport (incl. `chat_stream`) | `hermes_providers` | Anthropic/Gemini/Codex/Bedrock fixtures, local-server E2E |
| Config leaf cores, persistence schema/init/backup/retention, cron decisions | `hermes_config`, `hermes_persistence`, `cron_*` | parity fixtures |

Baseline gates currently green: **1527 Rust tests**, **1225 Python parity tests**, clippy `-D warnings` clean.

## 2. Remaining backend inventory

Legend: **Pure** = decision core ported, no I/O; **Contract** = wire mirror only; **Live** = native implementation; **NONE** = no Rust owner. Difficulty S/M/L.

### 2.1 Gateway, RPC and interfaces (â‰ˆ223k Python LOC; â‰ˆ13k Rust LOC)

| Python owner | Responsibility | Rust owner | Diff | Impact |
|---|---|---|---|---|
| `gateway/control_socket.py:204`, `control_dispatch.py:34`, `status.py:58`, `hermes_cli/gateway.py` (~16k) | discovery / `gateway ensure` / named-pipe ticket `session-ticket` / service lifecycle | Pure `gateway_tickets.rs`, `gateway_attach.rs`; **no live listener** | L | Stock Desktop cannot find or attach to Rust; needs the `HERMES_DESKTOP_GATEWAY_URL` dev seam |
| `gateway/run.py:3290` + 90 siblings (~40k) | ingressâ†’turnâ†’egress, busy/idle, shutdown | `gateway_runtime.rs` (3640) is a skeleton; agent loop not wired to ingress | L | No platform messages flow through Rust |
| `gateway/run_notifications.py`, `delivery_ledger.py`, `outbound/send.py` (~3.7k) | crash-safe delivery, retry/backoff | **NONE** live | L | Lost/duplicated replies after restart |
| `gateway/session.py`, `session_controls.py`, `session_authority.py`, `tui_gateway/session_registry.py` (~6k) | authority/generation, controls, durable snapshot | Pure `gateway_state.rs`; live store is **JSON**, not `state.db` | L | `session.activate`, revision/generation fences, reconnect are dishonest |
| `tui_gateway/server.py:756`, `ws.py:140`, `rpc_dispatch.py:8`, `methods_*.py` (~33k) | 262-method JSON-RPC | Catalog of 262 names; live table â‰ˆ9 methods | L | Most RPCs return `-32601` |
| `tui_gateway/event_replay.py:53`, `session_history.py:546` (~0.9k) | per-session ring, `seq`, `replay_epoch`, `events.since` | Pure decisions only | M | Reconnect cannot replay frames |
| `gateway/slash_commands*.py` (~3.7k) | slash parse/auth/exec | Parity tests only | M | Slash commands unavailable on Rust gateway |
| `hermes_cli/web_server*.py`, `web_routers/*` (~31k) | FastAPI dashboard: auth, config writes, files, cron, MCP, chat WS | `gateway_rest.rs` GET-only; `dashboard_routes.rs` is a catalog | L | Sidebar empty; settings/uploads/console WS stay Python |
| `gateway/platforms/*`, `relay/*` (~15k) | Telegram/Discord/Slack/relay/OpenAI-compatible server | Contract mirror only | L | No messaging platform works on Rust |

### 2.2 Agent runtime and tools (â‰ˆ40k Python LOC; â‰ˆ11k Rust LOC)

| Python owner | Responsibility | Rust owner | Diff | Impact |
|---|---|---|---|---|
| `run_agent.py:215`, `agent/conversation_loop.py:1777` (~3.2k) | streaming, approvals, hooks, persistence | `agent_loop.rs:2785` **Live but partial** | L | No streaming/approval/hooks in native turns |
| `agent/turn_context.py`, `turn_facade*.py` (~3.2k) | per-turn identity, multimodal, MCP refresh | Pure `turn_preflight.rs`, `turn_liveness.rs`, `final_response.rs` | L | No scoped turn identity |
| `agent/turn_recovery.py`, `turn_truncation.py`, `turn_overflow.py` (~3.4k) | recovery ladders | Partial `agent_loop.rs`; pure `autorecover_ladder.rs`, `api_error_recovery.rs` | L | Native turns fail on overflow/truncation/provider errors |
| `agent/context_compressor.py`, `conversation_compression.py` (~8.8k) | real LLM compaction/checkpoints | `CompactionEngine` trait; production uses `NoCompaction` (`agent_loop.rs:194,2798`) | L | Long sessions overflow |
| `tools/terminal_tool.py`, `environments/*`, `process_registry.py` (~6.5k) | shell, env, background processes | `tools.rs:1789` with `no_executor` sink | L | Agent cannot run commands; no practical work |
| `tools/web_tools.py`, `vision_tools.py`, `image_generation_tool.py` (~3k) | web/vision/image gen | Sink stubs; pure `query_safety.rs`, `media.rs` | L | No research or vision |
| `tools/delegate_tool*.py`, `async_delegation.py` (~3.7k) | subagents/fan-out | Pure `delegation_runtime.rs`; `delegate_task` stub | L | No subagents |
| `tools/browser_use_cli.py`, `browser_cdp_tool.py` (~2.5k) | CDP browser control | `NoBrowserRunner` stub | L | No browser automation |
| `tools/mcp_tool*.py`, `mcp_oauth.py` (~3.2k) | MCP client/discovery/OAuth | Config/policy only; no live client | L | No third-party tools |
| `tools/registry.py:596`, `model_tools.py:906` (~2.4k) | `check_fn`, TTL/profile gating, hooks | Live `tools.rs:8182`, no gating | M | Wrong tool surface per session/profile; prompt-cache risk |

### 2.3 State, config, scheduling, skills, plugins (â‰ˆ60k Python LOC)

| Python owner | Responsibility | Rust owner | Diff | Impact |
|---|---|---|---|---|
| `hermes_cli/config.py:1853`, `config_backend.py:63,145,591` (~4.4k) | single-writer seam, fail-closed omission, 3 loaders | Pure leaves; live orchestration **NONE** | H | `config.set` deliberately deferred |
| `hermes_cli/profiles.py:1091,1342`, `profile_channels.py`, `gateway_migrate*.py` (~4.8k) | profile islands, clone strip, multiplex migration | Pure `profile_identity.rs`, `profile_distribution.rs` | H | **Profile/secret scope invariant** unenforced natively |
| `persistence/sqlite/_holder.py`, `_state/*`, `authority/*`, `gateway/*`, `_store/*` (~25k) | DB generation guards, admissions, hosted rooms, checkpoints | Core schema/init/backup/retention live; rest **NONE** | H | Unsafe for dual writers; no durable admission |
| `cron/scheduler.py:33,3565`, `lifecycle_guard.py`, `scheduler_provider.py` (~10k) | tick lock, at-most-once accounting, headless refusal | Pure `cron_*` cores + `cron_runtime.rs`; no timer/lock/spawn | H | No native scheduled automation |
| `agent/skill_commands.py:84,485,741`, `tools/skills_guard.py` (~10k) | JIT skill injection as **user message**, trust gate | Pure activation/catalog only | H | **Prompt-cache invariant** at risk |
| `hermes_cli/plugin_host.py:73`, `mcp_catalog.py` (~8k) | frozen `ctx`, plugin runner, MCP connections | Contract `plugin_host.rs`; no runner | H | Plugin runtime stays Python |

## 3. Top blocking gaps (ordered by user-visible impact)

1. **Profile + secret scope binding** â€” Rust binds the launch profile globally; a second home silently reads/writes the wrong store and credentials. This is a security boundary, not cosmetic.
2. **Live control socket / discovery / ticket redemption** â€” stock Desktop cannot attach without the env seam.
3. **RPC surface â‰ˆ9 of 262 methods, no serverâ†’client requests** â€” approvals/clarify block; most controls fail.
4. **Canonical snapshot, receipts and replay not durable** (`state.db` JSON instead) â€” reconnect and revision fences are dishonest.
5. **Side-effecting tool executors + token streaming** â€” terminal/process, web, delegation, MCP are stubs; deltas are emitted only after the full answer arrives.

## 4. Execution plan (aligned with Â§17.4 exit gates)

Each slice must ship with: recorded Python fixtures, byte-parity replay, Rust unit tests, `cargo fmt` + `clippy -D warnings`, a live wire probe where applicable, and a plan-log entry. No fake success; native handlers fail closed.

| Phase | Slice | Exit evidence | Gate |
|---|---|---|---|
| **P0** (complete) | **Session replay ring + `session.events.since`** â€” pure `gateway_replay.rs` + process-wide per-session live ring in `gateway_server`. | 8 fixtures, live WS probe replayed 5 frames with `last_seen` cursor | partial G6 |
| **P1** | **Profile scope binding** â€” explicit profile from `?profile=` / connection descriptor; per-profile config + store routing; fail-closed unknown profile; clone-channel credential strip decisions. | two-profile isolation test, no cross-write, secret-scope test | F1/F7 |
| **P2** | **Live control socket + ticket verbs** â€” UDS/named pipe, `identify`/`status`/`resolve-profile`/`session-ticket`, discovery descriptor; remove the need for `HERMES_DESKTOP_GATEWAY_URL`. | unmodified Desktop attaches, one-use ticket rejected on replay | G1/G2, F6/F7 |
| **P3** | **Token streaming + serverâ†’client requests** â€” `LlmClient::chat_stream` callback â†’ `message.delta`; `srq-<n>` approval/clarify round trip. | incremental deltas observed mid-turn, approval answered over WS | G8, F4/F6 |
| **P4** | **Real tool executors** â€” terminal/process (with approval), web search/extract, delegation, MCP client. | real shell turn, tool result persisted, fake sinks only in tests | F4 |
| **P5** | **Durable state + full RPC + adapters** â€” `state.db` writer, 262 methods, delivery ledger, platform adapters, compaction, skill guard. | Â§17.5 ledger classified, full suites, canary | F2/F3/F7/F8 |
| **P6** | **Cutover/retirement** â€” Rust entry points/services, no CPython in process tree, stability window. | Â§17.8 7/7 | F9/F10 |

Honest sequencing: P0 is independent; P1 must precede P2 (a ticket is scoped to a home); P3 precedes P4 (tools need approvals); P5 and P6 depend on all earlier phases. No phase will be described as "fully Rust" until its gate is actually proven.

### Parallel implementation wave (in flight)

Four agents own **disjoint new-file sets** so parent integration is conflict-free:
- `gateway_profile_scope.rs` â€” profile/secret scope decisions (P1), 39 cases
- `gateway_server_requests.rs` â€” `srq-<n>` approval/clarify round trips (P3), 38 cases
- `gateway_control.rs` â€” control-socket verb routing/ticket verbs (P2), 33 cases
- `gateway_tool_exec.rs` â€” safe tool-execution policy (P4), 34 cases

Each ships a Python fixture generator (ast-read from the pinned Python/TS source), a byte-parity Rust replay test, a Python freshness guard and Rust unit tests. **Status: all four pure cores are merged and green** (clippy clean, 1583 Rust tests, 21 freshness tests), but none is live-wired yet:

- P1: feed real profile dirs/markers/scope stamps from `hermes_cli/profiles.py` seams; bind boot/RPC calls.
- P2: bind a real UDS/named-pipe listener, peer auth and TicketStore lifecycle; `session-ticket` mint must set `TicketMatchKind::Mint` explicitly (the default is `Redeem`).
- P3: `may_send` before writing frames, `match_reply` in the response dispatcher, `open_requests` in replay snapshots.
- P4: inject a real `CommandSink` via `Registry::builtin_with_sink` (`tools.rs:8211`) and apply `ToolExecVerdict` before spawning.

These are the next implementation steps; a pure core alone does not change runtime behavior, so Â§17.8 remains 0/7.

### Wave 2 + live executor (2026-11-28)

Four more pure cores landed via parallel agents: `gateway_compaction.rs` (61 cases),
`gateway_delivery.rs` (30), `gateway_cron_lifecycle.rs` (67), `gateway_skill_guard.rs` (27).
P4 is now **partly live**: `native_exec.rs` supplies a real `CommandSink` to both registries
(`Registry::builtin_with_sink`), applies `gateway_tool_exec::decide` before spawning, and runs a
conservative read-only allowlist (`echo`, `pwd`, `whoami`, `ls`/`dir`, read-only `git`/version
probes) with shell metacharacters rejected. Anything requiring approval is **denied** because the
serverâ†’client request transport is not live â€” no silent bypass. Arbitrary command execution,
terminal process registry, delegation, MCP, browser and vision executors remain stubbed.

Wave 2 gates: clippy `-D warnings` clean, **1668 Rust tests**, Python fixture freshness 15/15.

### Wave 3 (in flight)

Three parallel agents delivered: a live `gateway_approval.rs` hub (server→client `srq-` requests using the P3 pure decisions), plus pure cores for MCP client/discovery (43 cases) and provider auth/rotation (32 cases). Parent wired the hub into `gateway_server.rs`:
- `client.capabilities {server_requests:true}` records capability
- `srq-<id>` answer frames are routed to the hub before RPC parsing
- a 25 ms tick drains the hub outbox to the same WebSocket
- `ServeExtras` bundles turn/store/hub to keep `serve` within the arity cap

**Honest limitation:** `native_exec.rs` does **not** yet call the hub. The synchronous `Tool::execute` sink cannot block on a viewer reply while the async frame loop is awaiting the turn — doing so would deadlock until timeout. Wiring it requires making tool execution async (or moving the turn loop to a dedicated task with an answer pump). Until that refactor, arbitrary command execution remains fail-closed denied; the transport itself is live and unit-tested in memory.

## 5. First slice: P0 â€” session replay ring

Python source of truth: `tui_gateway/event_replay.py:53-228` (ring, `seq`, `replay_epoch`, `events.since`) and `tui_gateway/session_history.py:546`. The Rust gateway currently emits frames once and discards them, so a reconnecting Desktop cannot recover a turn and its revision fences throw client-side. P0 ports the replay decisions and makes them live in `gateway_server.rs`, then verifies a real reconnect replay over WebSocket.
