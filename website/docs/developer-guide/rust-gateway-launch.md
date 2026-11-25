# Launching the real TUI against a Rust gateway (Phase 1 smoke)

> **Status: Phase 1 only.** This documents a boot/read-only smoke harness. A live turn
> (`prompt.submit`, `session.create`, tool calls, server→client approvals) **requires
> Phase 2** and does not work yet. The `serve-gateway --port N` subcommand below is a
> future interface, not a command in today's binary. See [Limitations](#honest-limitations).

## How the real TUI is launched (verified from source)

There is **no `hermes tui` subcommand**. `--tui` is a flag on the default `chat`
parser (`hermes_cli/_parser.py:385-399`, `hermes_cli/main.py:2810-2815`, `:3077-3078`);
`_resolve_use_tui` decides TUI vs classic from `--tui` / `--native` / `HERMES_TUI=1` /
the TTY gate / `display.interface` (`hermes_cli/main_tui_launch.py:559-583`,
`hermes_cli/main.py:199-210`). There is likewise no user-facing `hermes serve` subcommand
that runs a gateway: the Rust binary's `serve` is a **status-only probe**
(`rust/hermes_backend/src/main.rs:62`, `rust/hermes_backend/src/cli.rs:1-40`), while the
Python gateway owner is `hermes gateway run`.

`_launch_tui` (`hermes_cli/main_tui_launch.py:402-531`) prepares the child environment
with `build_subprocess_env` and pins its interpreter via
`_apply_tui_python_env` (`HERMES_PYTHON_SRC_ROOT`, `HERMES_PYTHON` —
`hermes_cli/main_tui_launch.py:301-314`). `_make_tui_argv`
(`hermes_cli/main_tui_launch.py:140-215`) selects `[node, --expose-gc, <dir>/dist/entry.js]`
for a built bundle (`:168`, `:172`, `:179`, `:215`) or `tsx src/entry.tsx` for `--dev`
(`:205-211`). The npm scripts agree: `start` = `tsx src/entry.tsx`, `dev` = rebuild ink +
watch, `build` = `node ../scripts/build/tui.mjs` (`ui-tui/package.json:9-15`).

### The `HERMES_TUI_GATEWAY_URL` seam

Ink's client reads the variable per request:

```ts
// ui-tui/src/gatewayClient.ts:14-30
const envUrl = (name) => () => process.env[name]?.trim() || null
super({ attachUrl: envUrl('HERMES_TUI_GATEWAY_URL'), connect: bootstrap, ... })
```

The shared client's `start()` prefers that explicit URL over the local bootstrap
(`apps/shared/src/node/gateway-client.ts:768-789`), calls `startAttachedGateway(attachUrl)`
with **no subprotocols** (`:634-651`, `:783`), and dials a WebSocket at that URL (`:651`).
`request()` also detects the variable rotating at runtime and restarts the transport
(`:929-945`). Two important consequences for a gateway implementation:

1. **The ticket must be in the URL in explicit mode.** The normal local grant path gets
   `{url, protocols}` from `ui-tui/scripts/gateway_bootstrap.py:30-64` and passes
   `hermes-gateway-v1` plus `hermes-gateway-ticket.<ticket>` as subprotocols
   (`hermes_cli/gateway_client.py:16`, `:39-45`; protocol constant
   `gateway/session_contract.py:9`). Explicit mode sends no protocols, so the harness
   uses `?ticket=<placeholder>`.
2. **Wire negotiation is opt-in.** An explicit-URL listener that emits `gateway.ready`
   with `payload.session_authority === true` is adopted as canonical and then answers
   `runtime.describe` (`apps/shared/src/node/gateway-client.ts:212-218`, `:248-281`,
   `:902-922`). Without that flag the client stays on the legacy non-canonical path
   and issues plain JSON-RPC requests (`:942-944`, `:924-927`). A Phase-1 read-only
   gateway can pick either, but must be consistent.

The variable is normally **dashboard-internal wiring**: `hermes_cli/web_server_chat.py:579`
injects it so the embedded TUI child attaches to the dashboard's in-process gateway;
the user guide states there is no general "point any TUI at any gateway port" mode and
that the OpenAI-compatible API server does **not** serve `/api/ws`
(`website/docs/user-guide/tui.md:300-302`). This harness is a deliberate dev exception.

The Python stdio gateway is not what you attach to here: `tui_gateway/entry.py:36-84`
guards its RPC stdin, `:321-331` refuses to start beside a live gateway owner, and
`:333-421` runs a newline-delimited JSON-RPC loop over stdin/stdout. The WebSocket
equivalent lives in `tui_gateway/ws.py` and `/api/ws` is a dashboard-internal endpoint.

## Prerequisites

| Need | Why / source |
|---|---|
| Rust toolchain + `cargo` | Builds `-p hermes_backend --release` (`migration/build.ps1:20-41`); the dev box needs `CARGO_BUILD_JOBS=2`, `CARGO_INCREMENTAL=0` (`migration/build.ps1:14-18`) |
| Node.js on `PATH` | The TUI is a Node/Ink process (`hermes_cli/main_tui_launch.py:122-137`) |
| `pnpm` + a built `ui-tui/dist/entry.js` | `pnpm install --frozen-lockfile`, then `pnpm run build` (`ui-tui/package.json:6`, `:12`); bundle launch path in `hermes_cli/main_tui_launch.py:170-179` |
| Python 3 (pinned test env preferred) | Runs the inline fake OpenAI server; discovery mirrors `migration/build.ps1:49-51`, overridable with `HERMES_TEST_PYTHON` |
| Windows PowerShell 5.1+ | Harness is `migration/run_rust_gateway_smoke.ps1` |
| No real credentials | Ticket and key are placeholders in the script |

## Exact steps

1. From the repository root:

   ```powershell
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File migration\run_rust_gateway_smoke.ps1
   ```

   Optional: `-SkipBuild -GatewayPort 8792 -LlmPort 8791 -Ticket smoke-ticket-placeholder`.

2. The script echoes each step:

   1. **STEP 0** — resolves the pinned `test-environment` Python (or `python` on PATH).
   2. **STEP 1** — `cargo build -p hermes_backend --release` with `CARGO_TARGET_DIR=rust/target-hermes`.
   3. **STEP 2** — writes the inline stdlib fake OpenAI server to a temp dir and starts it on
      `127.0.0.1:8791`; serves `GET /v1/models` and `POST /v1/chat/completions`, logging
      each request (the pattern verified in `RUST_MIGRATION_PLAN.md:496`).
   4. **STEP 3** — starts the Rust gateway:

      ```text
      hermes_backend serve-gateway --port 8792 --llm-base-url http://127.0.0.1:8791/v1 --ticket smoke-ticket-placeholder
      ```

      *(TODO: this subcommand is future work — see the marker in the script at step 3.)*

   5. **STEP 4** — sets `HERMES_TUI_GATEWAY_URL=ws://127.0.0.1:8792/api/ws?ticket=smoke-ticket-placeholder`
      plus placeholder `OPENAI_API_KEY` / `HERMES_BASE_URL`, then starts
      `node --expose-gc ui-tui/dist/entry.js`.
   6. **STEP 5** — waits for the TUI to exit. A `finally` block kills every child and
      restores the touched environment variables; logs stay under the temp directory
      printed at the end.

3. Expected Phase-1 result: the TUI renders, connects over `/api/ws`, and read-only RPCs
   answer. Do **not** expect a working prompt submission.

## Honest limitations

- **No live turn.** The native dispatcher serves 260 of 262 mirrored RPC methods, all
  read-only; `config.set` and `command.dispatch` are intentionally deferred
  (`RUST_MIGRATION_PLAN.md:6`, `:330-331`, `:372`). `prompt.submit`, `session.create`,
  session mutations, tool execution, approvals/clarify server→client requests and
  streaming `message.delta` need Phase 2 services (sessions, agent, tools, credentials).
  The catalog presence of a slash command does not imply execution support
  (`tui_gateway/AGENTS.md`, "Canonical local slash execution").
- **`serve-gateway --port N` does not exist yet.** The binary currently exposes
  `serve --status` (`rust/hermes_backend/src/main.rs:62`) and reports unimplemented
  commands instead of faking them (`rust/hermes_backend/src/cli.rs:1-40`). Step 3 needs
  that subcommand implemented (WS handshake at `/api/ws`, query ticket, JSON-RPC frames,
  read-only handlers from `rust/hermes_contracts/src/rpc_dispatch.rs`, model route to the
  fake server).
- **Ticket is a placeholder.** A real owner issues a single-use ticket through
  `attach_gateway` (`ui-tui/scripts/gateway_bootstrap.py:50-64`) and carries it as the
  `hermes-gateway-ticket.<ticket>` subprotocol (`hermes_cli/gateway_client.py:39-45`).
  The `?ticket=` form is a simplified dev contract that the Phase-1 listener must accept.
- **The fake LLM is not a gateway.** It serves only `/v1/*`; sending the TUI to that port
  returns 404 (`website/docs/user-guide/tui.md:302`). It also ignores `stream:true` and
  returns a single non-streaming completion — sufficient for a Phase-2 turn probe, not
  for streaming UI validation.
- **Windows-only orchestration, 6 GB build box.** The script uses PowerShell `Start-Process`
  and Windows-style paths; the pinned-Python search assumes `%LOCALAPPDATA%\hermes\installs`
  (`migration/build.ps1:49-51`). Other platforms need an equivalent shell driver.
- **Not an §17.8 gate.** This smoke harness demonstrates wiring only; 0 of 7 cutover
  gates pass as of the current plan state (`RUST_MIGRATION_PLAN.md:6`).
