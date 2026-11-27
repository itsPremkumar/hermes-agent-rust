# Launching Hermes Desktop against the Rust gateway (Phase 1)

> **Status: Phase-1 transport probe only.** This documents how to build the official Electron
> app from this checkout and point it at `hermes_backend serve-gateway`, with a fake
> OpenAI-compatible SSE endpoint alongside. It does **not** claim a usable chat turn.
> The Rust listener has no model-route flag and Desktop expects a full Python gateway
> (REST + ticket minting + canonical session state); those gaps are marked `TODO(Phase-1)`.

## Prerequisites (all verified on this checkout)

| Need | Why / source |
|---|---|
| Pinned Node **26.12.1** and pnpm **12.15.0** from `pm/lock.json` | `apps/desktop/package.json:14-17` requires Node >=26, root `package.json:43-47` requires pnpm ^12; the ambient Node 24 / pnpm 11 are refused. `activate.ps1:21-28,53-72` composes the pinned tools; manual equivalent below. |
| `pnpm install --frozen-lockfile` at the **repo root** | `apps/desktop/BUILDING.md:378-383`; `apps/desktop/scripts/assert-root-install.mjs:45,89-100` refuses a partial install. |
| Electron binary prepared | `justfile:31-34` → `node scripts/build/electron-runtime.mjs --source .`; `scripts/build/electron-runtime.mjs:17-63` verifies the lock-pinned Electron version and runs its installer. |
| Rust debug binary at `rust\target-hermes\debug\hermes_backend.exe` | `migration/build.ps1:11,14-18,35`; this checkout already has it. |
| PowerShell 5.1+ and Python 3 for the inline fake server | `migration/run_desktop_rust.ps1` discovers `%LOCALAPPDATA%\hermes\installs\*test-environment*\python.exe`, else `HERMES_TEST_PYTHON`, else `python` on PATH (mirrors `migration/build.ps1:49-51`). |
| No real credentials | Ticket, token and API key in the harness are placeholders. |

## Build the official Desktop app (exact commands and outcomes)

From the repository root on Windows PowerShell:

```powershell
$nodeDir  = Join-Path $env:LOCALAPPDATA 'hermes\tools\node-26.12.1-win32-x64'
$pnpmDir  = Join-Path $env:LOCALAPPDATA 'hermes\tools\pnpm-12.15.0-win32-x64'
$env:PATH = "$pnpmDir;$nodeDir;$env:PATH"

pnpm install --frozen-lockfile
node scripts/build/electron-runtime.mjs --source .
pnpm --dir apps/desktop run build
pnpm --dir apps/desktop run builder --dir --publish never
```

Observed on this machine:

| Command | Result |
|---|---|
| `pnpm --dir apps/desktop run build` with ambient Node 24.21.0 / pnpm 11.25.0 | **Failed**: `ERR_PNPM_UNSUPPORTED_ENGINE`, expected Node >=26 (`apps/desktop/package.json:15`). |
| `pnpm install --frozen-lockfile` with pinned tools | **Succeeded** (1123 packages, 5m20s; exit 0). |
| `pnpm --dir apps/desktop run build` with pinned tools | **Succeeded** (`✓ built in 13m 25s`, exit 0). Produced `apps\desktop\dist\` (`index.html`, `electron-main.mjs`, `assets\`, `native\`). This is the `build` script at `apps/desktop/package.json:32`, implemented by `apps/desktop/scripts/build.mjs:9-32`. |
| `node scripts/build/electron-runtime.mjs --source .` | **Succeeded** (exit 0). Binary at `node_modules\.pnpm\electron@44.10.2_supports-color@10.2.2\node_modules\electron\dist\electron.exe` (246 MB). |
| `pnpm --dir apps/desktop run builder --dir --publish never` | **Succeeded** (exit 0). Produced `apps\desktop\release\win-unpacked\Hermes.exe` (the Windows packaged-exe location used by `hermes_cli/main_desktop.py:167-170`). Payload EXEs are unsigned; that is expected for a local build (`apps/desktop/BUILDING.md:89-92`). |

`apps\desktop\dist\` did **not** exist before the build. Installer targets (MSIX, signed bundles)
are a different pipeline: `apps/desktop/BUILDING.md:71-108`.

## How `hermes desktop` behaves on Windows

`desktop` is canonical and `gui` is a deprecated alias (`hermes_cli/main.py:3171-3173`;
`hermes_cli/subcommands/gui.py:10-14`). `cmd_gui` lives at `hermes_cli/main_desktop.py:1697`.

- **Default**: install workspace deps, build the current OS's unpacked Electron app, then
  launch that packaged artifact (`gui.py:12-14`; `main_desktop.py:1765-1784`).
- **Windows handoff**: `hermes desktop` detaches the app from the parent console and returns
  immediately, so closing the shell does not kill it (`main_desktop.py:1865-1906`).
- `--source` launches `electron .` against `apps/desktop/dist`
  (`gui.py:15-17`; `main_desktop.py:1823-1836`); it needs the prepared Electron runtime.
- `--skip-build` uses the existing `release\win-unpacked` app and validates it first
  (`gui.py:36-38`; `main_desktop.py:1601-1621`).
- `--ignore-existing` skips the installed runtime so **no local Python backend starts**
  (`gui.py:25-28`) — the switch that matters for this harness.
- `--hermes-root` sets `HERMES_DESKTOP_HERMES_ROOT` (`gui.py:29-31`; `main_desktop.py:1572-1573`).

## Gateway and endpoint facts (verified from the actual binary)

```text
hermes_backend.exe serve-gateway --help
  --config-path <PATH>   --host <HOST> [127.0.0.1]   --port <PORT> [8792]
  --ticket-required
```

There is **no** `--llm-base-url` and no `--ticket` flag. The current binary *does* have a real
`serve-gateway` listener (confirmed by launching it on a free port: it logged
`INFO rust gateway listening bind=127.0.0.1:<port>` and bound the port). Older notes that call
it a status-only probe are stale (`migration/run_rust_gateway_smoke.ps1:16-19`,
`website/docs/developer-guide/rust-gateway-launch.md:123-128`).

The fake endpoint is stdlib-only and serves `GET /v1/models` and
`POST /v1/chat/completions`; with `stream:true` it returns `text/event-stream` chunks and
`data: [DONE]` (verified: HTTP 200, `Content-Type: text/event-stream`). It deliberately returns
404 for `/api/ws` — an OpenAI-compatible server is not a gateway.

## Launch with the harness

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File migration\run_desktop_rust.ps1
```

Useful switches:

```powershell
# Detach the orchestrator itself; returns immediately, prints a PID and a -Stop command.
powershell.exe -NoProfile -ExecutionPolicy Bypass -File migration\run_desktop_rust.ps1 -Detach

# Stop every child recorded in <workdir>\pids.txt (taskkill /T /F).
powershell.exe -NoProfile -ExecutionPolicy Bypass -File migration\run_desktop_rust.ps1 -Stop

# Alternate ports / packaged app / custom work dir.
... -LlmPort 8791 -GatewayPort 8792 -DesktopExe <path\Hermes.exe> -WorkDir <dir>
```

What the script sets (all real seams, no invented flags):

| Variable | Value | Why |
|---|---|---|
| `HERMES_DESKTOP_REMOTE_URL` | `http://127.0.0.1:8792` | Env override is rung 2 of remote resolution (`apps/desktop/electron/main.ts:9632-9638`; `apps/desktop/electron/desktop-remote-route.ts:121-134`). |
| `HERMES_DESKTOP_REMOTE_TOKEN` | `placeholder-not-a-real-token` | Both URL **and** token are required or boot throws (`desktop-remote-route.ts:126-131`). Token mode dials `ws://host/api/ws?token=…` (`apps/desktop/electron/connection-config.ts:91-97`). |
| `HERMES_DESKTOP_IGNORE_EXISTING` | `1` | No local Python backend spawn (`gui.py:25-28`). |
| `HERMES_HOME`, `HERMES_DESKTOP_USER_DATA_DIR`, `HERMES_DESKTOP_APP_NAME` | scratch paths / `HermesRustPhase1` | Isolated state and a distinct single-instance lock (`apps/desktop/BUILDING.md:225-230`; `apps/desktop/e2e/fixtures.ts:186-227`). |
| `OPENAI_API_KEY`, `HERMES_BASE_URL` | placeholders / fake URL | Inherited only; **not** a proven route (see limitations). |

Logs and the inline fake-server source go to `%TEMP%\hermes-desktop-rust-phase1\`
(`fake-llm.*.log`, `rust-gateway.*.log`, `desktop.*.log`, `pids.txt`). The `finally` block
stops all children and restores every variable it changed.

## Honest limitations — `TODO(Phase-1)`

1. **No Rust → fake-LLM route.** `serve-gateway --help` has no model/base-url flag. The fake
   SSE server is started and its URL exported, but no request is routed to it. Adding a flag
   and wiring it is `TODO(Phase-1)`; do not pass an invented `--llm-base-url`.
2. **Auth mismatch.** Desktop token mode sends `?token=…` (`connection-config.ts:96`); the
   Rust listener gates on `?ticket=` when `--ticket-required` is used. Harness therefore starts
   the listener **without** `--ticket-required`, and `$Ticket` is unused. Fixing either side
   (or adding a dedicated Electron override) is `TODO(Phase-1)`.
3. **Boot/transport gaps remain.** No discovery/control socket, no REST `/api/*`, no
   `session.resume`/`session.activate`, no `gateway.ping`, thin canonical snapshot and no
   server→client requests — see the G1–G10 table in
   [Rust Desktop wiring](./rust-desktop-wiring.md#4-what-the-rust-gateway-implements-today-and-the-concrete-gaps).
   Expect an empty sidebar/timeouts, not a working chat turn.
4. **Token is a placeholder** and is not validated by this listener. Real tickets are minted
   by the Python owner (`hermes_cli/gateway_client.py:39-45`); there is no Rust minter here.
5. **Packaged app only.** The harness requires `release\win-unpacked\Hermes.exe`; for
   `electron .` in source mode use `hermes desktop --source` manually with the same env.
6. **Not a release acceptance test.** Unsigned local packaging does not prove native install,
   update or signed-package behavior (`apps/desktop/BUILDING.md:89-92,394-399`).

## What was and was not verified here

- Verified: pinned-tool build, Electron runtime preparation, unpacked packaging, Rust
  `serve-gateway` binding a free loopback port, fake SSE response, launcher step sequence
  through a real Desktop launch, and `-Stop` cleanup.
- Not verified: a chat turn, renderer boot success against the Rust listener, canonical wire
  negotiation, tool calls, approvals, or signed/MSIX install. The live Desktop process was
  started by the harness on alternate ports and then stopped; no UI assertion was made.
