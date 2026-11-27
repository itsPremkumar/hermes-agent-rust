# Rust gateway wiring for the real Desktop app

**Status:** research spec (no implementation). Scope: what a Rust-native gateway must put on the wire
so the **unmodified** `apps/desktop` Electron + React app boots, attaches a session and completes one
chat turn. Companion docs: [`rust-gateway-wiring.md`](./rust-gateway-wiring.md) (the Ink TUI) and
[`rust-gateway-launch.md`](./rust-gateway-launch.md) (TUI smoke harness).

**Bottom line.** Desktop does **not** have a `HERMES_TUI_GATEWAY_URL`-style renderer env override.
Its renderer obtains *every* connection from Electron IPC, and local connections are minted by an
Electron-main `hermes gateway ensure` + private control-socket ticket flow. A Rust listener can
already speak most of the *wire* the TUI needs, but it cannot serve the real Desktop app today for
four independent reasons: (1) no way for Electron to resolve/describe it, (2) the renderer's ticket
arrives as a **subprotocol**, which the Rust upgrade parser discards, (3) missing `session.resume`
(which Desktop sends *before every* control/submit) and missing REST `/api/*` surface, and (4) no
`gateway.ping` handler although the Rust ready frame advertises heartbeat support (self-inflicted
socket drop after 45 s). All four are concrete and file-citable; none is a hypothetical.

---

## 1. Native process chain: `hermes desktop` → Electron → gateway

### 1.1 The launcher and backend resolution

1. `hermes desktop` (alias `hermes gui`) is a CLI subcommand, not a gateway:
   `hermes_cli/subcommands/gui.py:9-40` defines `--source`, `--build-only`, `--fake-boot`,
   `--ignore-existing`, `--hermes-root`, `--cwd`, `--skip-build`. The implementation builds/launches
   the Electron artifact in `hermes_cli/main_desktop.py`.
2. `_desktop_launch_env()` builds the Electron child environment and turns `--hermes-root` into
   `HERMES_DESKTOP_HERMES_ROOT` (`hermes_cli/main_desktop.py:1555-1575`, specifically `:1572-1573`).
   `HERMES_DESKTOP_BOOT_FAKE` / `HERMES_DESKTOP_IGNORE_EXISTING` are set at `:1568-1571`.
3. Electron main resolves the **Python backend** in `resolveHermesBackend()`
   (`apps/desktop/electron/main.ts:4824`). The ladder is named in code:
   - rung 1 `HERMES_DESKTOP_HERMES_ROOT` (an explicit developer checkout) — `main.ts:4846-4861`;
   - rung 2 the unpackaged dev checkout — `main.ts:4863-4877`;
   - rung 3 `HERMES_DESKTOP_HERMES` (deployment override, e.g. Nix) — `main.ts:4879-4909`;
   - then managed install / bootstrap. The documented order is also in
     `website/docs/reference/environment-variables.md:586-588`; the renderer-facing provenance
     type is `RuntimeSource` at `apps/desktop/src/global.d.ts:953-964`.
4. There is **no per-profile child gateway**. The app invokes the canonical owner:
   `hermes --profile <p> gateway ensure --json` via `resolveHermesBackend(['--profile', profile,
   'gateway', 'ensure', '--json'])` (`main.ts:11090`) run by `runGatewayEnsure()`
   (`apps/desktop/electron/local-gateway.ts:14-58`). `ensure` either attaches to the one gateway
   serving that home or starts a detached owner; it is not owned by the app
   (`apps/desktop/src/AGENTS.md:6-28`, `apps/desktop/docs/canonical-gateway-protocol.md:1-7`).

### 1.2 What `gateway ensure --json` returns (and what it does *not* do)

`parseGatewayEnsureOutput()` expects one JSON object on stdout
(`apps/desktop/electron/local-gateway.ts:140-157`). The important fields are `state` (`ready` or a
verdict), `endpoint`, `detail`, `reason_code`, `code_sha`/`client_code_sha`, and `drain_reason`
(`:162-169`, `:186-192`, `:219-255`). `GatewayEndpoint`
(`local-gateway.ts:64-76`) is validated fail-closed by `assertLocalGatewayEndpoint()`:
`api_origin` must be `http(s)://127.0.0.1[:port]/` or `[::1]`, with a port, no userinfo/query/path;
`runtime_protocol === 1`; `instance_id` and `profile_id` present; capabilities include
`session-authority-v1` (`local-gateway.ts:171-181`). A served secondary carries
`control_home` pointing at the multiplexer root (`:72-73`, `:450-484`).

`ensureLocalGateway()` turns the endpoint into a **credential-free** descriptor:

```ts
// apps/desktop/electron/local-gateway.ts:251-254
{ baseUrl: endpoint.api_origin,
  wsUrl: `${endpoint.api_origin.replace(/^http/, 'ws')}/api/ws?native_dial=unminted`,
  mode: 'local', source: 'local', authMode: 'native', token: '', gatewayEndpoint: endpoint }
```

**Correction to a common premise:** `gateway ensure` does **not** mint the one-use ticket. It
publishes a credential-free endpoint. The same Python control socket also serves `resolve-profile`
(`gateway/control_resolve.py:1-7`, `:106-128`, which adds `ws_url`, `ws_protocol`,
`ticket_protocol_prefix`), and the **Electron main process** mints the ticket itself by connecting
to that socket and writing a `session-ticket` verb:
`{"protocol":1,"id":1,"verb":"session-ticket","params":{"profile_id":…,"instance_id":…,
"purpose":"interactive","scope":"host"}}`
(`apps/desktop/electron/local-gateway.ts:625-683`, with `ticketScope()` at `:618-623`; the socket
verb is `gateway/control_socket.py:351`). Rust currently has only a *pure decision* mirror of that
verb (`rust/hermes_backend/src/gateway_tickets.rs:1-49`) — no live control socket.

The ticket is redeemed at the Python WS upgrade boundary in `gateway/run_api.py:388-539`: loopback
peer, no `Origin`, redeemed once with purpose `interactive` (or `worker-adoption`), then bound to
that profile's session authority (`:469-539`). REST calls use a freshly minted `native-http`
grant in `X-Hermes-Gateway-Ticket` (`apps/desktop/electron/local-gateway.ts:486-524`;
`hermes_cli/dashboard_auth/native_http.py:15`, `:18-43`, `:62-90`) with profile scope checked against
the grant (`:62-90`).

### 1.3 URL and subprotocol handed to the renderer

Electron main re-mints a fresh ticket before **every** connect (tickets are single-use):
`freshGatewayWsUrl()` (`main.ts:7500-7527`) calls `ensureBackend(profile)`, then
`localGatewayDial()` (`local-gateway.ts:290-315`) → `createLocalGatewayDials().prepare()`
(`local-gateway.ts:335-355`). `prepare()` reserves a one-use nonce and returns:

```
ws://127.0.0.1:<port>/api/ws?native_dial=<uuid>&ticket=<ticket>
```

The nonce is keyed in a private pending map with a 25 s expiry, bound to the requesting
`webContentsId` and origin; the `onBeforeSendHeaders` handler strips `Origin` **only** for that
unknown-to-the-renderer, unexpired, path-and-window-matched dial
(`local-gateway.ts:336-380`). The URL is exposed to the renderer through IPC
`hermes:gateway:ws-url` / `hermes:gateway:ws-url-for` (`apps/desktop/electron/preload.ts:60-65`;
types `apps/desktop/src/global.d.ts:85`), and the ticket never appears in a persisted descriptor.

Renderer side: `openGatewaySocket()` (`apps/desktop/src/api/canonical-protocol.ts:12-22`) sees
`native_dial`, reads and **deletes** `ticket` from the URL, then constructs:

```ts
new WebSocket(parsed.toString(), ['hermes-gateway-v1', `hermes-gateway-ticket.${ticket}`])
```

(`CANONICAL_GATEWAY_PROTOCOL` at `:8`). That is also the exact shape asserted for the Node client
in `apps/shared/src/node/gateway-client.test.ts:60,74`. `apps/desktop/src/api/client.ts:354-381`
sets `nativeDial`/`canonical` from the presence of `native_dial`, and treats the server's first
`gateway.ready` with `payload.session_authority === true` as wire adoption (`:592-594`).

---

## 2. Renderer client: exact URL, params, subprotocol — and the override question

| Item | Native local Desktop dial |
|---|---|
| URL | `ws(s)://127.0.0.1:<port>/api/ws?native_dial=<uuid>&ticket=<ticket>` (`local-gateway.ts:353-355`; the cached descriptor uses `native_dial=unminted` until re-mint, `:254`) |
| `ticket` query param | Present in the IPC URL, **removed before `new WebSocket()`** and re-offered as subprotocol (`canonical-protocol.ts:16-21`) |
| `native_dial` query param | Present; its mere presence selects the canonical wire (`canonical-protocol.ts:15`, `client.ts:357-358`); also gates ticket refresh (`apps/shared/src/websocket-url.ts:84`, `:111-120`) |
| `profile` query param | **Not** on the local native WS URL. Sibling profiles are routed by a `profile` field in each JSON-RPC param (`canonical-protocol.ts:354-360`) and by `?profile=` on REST calls (`apps/desktop/src/AGENTS.md:21-28`, `local-gateway.ts:424-445`). `profile`/`ticket` on a WS URL is a *remote OAuth* shape (`apps/desktop/src/app/gateway/hooks/use-gateway-request.test.ts:122,149`) |
| Subprotocols | `hermes-gateway-v1` plus `hermes-gateway-ticket.<ticket>` (`canonical-protocol.ts:8,21`) |
| Wire | Newline-delimited JSON-RPC 2.0 text frames; `event` notifications have no `id` (`rust-gateway-wiring.md:93-119`) |

**Env override: none.** `HERMES_TUI_GATEWAY_URL` is consumed by the Node/Ink client only —
`GatewayClientOptions.attachUrl` is documented as "Ink: `HERMES_TUI_GATEWAY_URL`"
(`apps/shared/src/node/gateway-client.ts:53-60,57`) and `start()` prefers it (`:768-789`). The
browser renderer used by Desktop has no such option: `apps/desktop/src/api/client.ts` builds its
client with only `socketFactory: openGatewaySocket` (`:573-589`); its URL comes from
`resolveDesktopGatewayWsUrl(desktop, conn)` → `getGatewayWsUrl` IPC
(`use-gateway-boot.ts:25,1625-1639`; `websocket-url.ts:39-109`). Connection descriptors themselves
are Electron-owned (`preload.ts:53-65`). Setting `HERMES_TUI_GATEWAY_URL` for Desktop does nothing.

**Smallest honest patch point (proposed, not in tree).** Do not try to make the renderer read an
env var. Add an opt-in branch in Electron main at `freshGatewayWsUrl()` (`main.ts:7500-7527`)
and/or the `hermes:gateway:ws-url` IPC handler, keyed by a new dev-only variable (name proposed:
`HERMES_DESKTOP_GATEWAY_URL`), that returns `{ok:true, wsUrl}` for an explicit external listener
and skips `ensureBackend()`/ticket minting for that connection. Build the URL with the existing
helper `buildGatewayWsUrlWithTicket` / `buildGatewayWsUrl` (`apps/desktop/electron/connection-config.ts:96-104`)
but keep a `native_dial` marker so `openGatewaySocket()` still offers the two subprotocols; a
Rust listener must then accept the ticket from the subprotocol (see §4 gap G2). This buys a wire
dial **only** — boot data that Desktop fetches over REST (`/api/config`, `/api/sessions`,
`/api/profiles`, …) still needs a descriptor whose `baseUrl`/headers route to the same listener,
so the honest Phase-0 patch must cover both the WS descriptor and the REST descriptor path
(`apps/desktop/src/AGENTS.md:21-28`, `apps/desktop/docs/canonical-gateway-protocol.md:9-23`).

---

## 3. Ordered RPCs Desktop calls, boot → one chat turn

Two kinds of traffic are easy to conflate: **WS JSON-RPC** (the list below) and **HTTP REST**
(profile-scoped config/session/profile reads, via Electron IPC with fresh `native-http` tickets —
`use-gateway-boot.ts:1650-1678`, `apps/desktop/src/api/config.ts:132-168`). Boot needs **both**.

### 3.1 Transport/readiness (mandatory, in arrival order)

1. **Server → client** `event gateway.ready`. Desktop waits on this event in `DialReadiness`
   (`apps/desktop/src/api/client.ts:98,592-595`). Required payload fields: `session_authority: true`
   (selects canonical wire, `:592-594`), `heartbeat: true`, `skin`, `change_events`, `replay_epoch`.
   The Rust listener already sends this (`rust/hermes_backend/src/gateway_server.rs:391-402`) —
   but see gap G4.
2. **Client → server** `client.capabilities {desktop_local: true}` — sent *first*, before any other
   request, by `JsonRpcRequestChannel.attach()` when Desktop's client reports
   `isDesktopLocal() === nativeDial` (`apps/shared/src/json-rpc-channel.ts:264-277`;
   `apps/desktop/src/api/client.ts:328-329`). A `-32601` is tolerated (`.catch(() => {})`).
3. **Client → server** `client.capabilities {server_requests: true}` on seeing `gateway.ready`
   (`json-rpc-channel.ts:546-576`). Result shape read:
   `{server_requests?, declines_not_shown?, canonical_clarify_batch?}`; a refusal is ignored.
4. Ongoing **client → server** `gateway.ping` every ~15 s if `heartbeat` was advertised; 45 s
   without liveness drops the socket (`json-rpc-channel.ts:584-653`). **Must answer**
   `{"ok": true}` — this is *not* the ordinary `ping` → `{pong:true}` method
   (`rust-gateway-wiring.md:113-119`).

### 3.2 Boot burst after ready

All fail-open unless noted. Desktop does **not** call `runtime.describe` (that is the Node/Ink
client, `gateway-client.ts:902-922`); it negotiates from `gateway.ready` alone.

| # | Method | Params | Result shape Desktop reads | Class |
|---|---|---|---|---|
| 5 | `setup.status` | `{profile?}` | `{provider_configured:true}` stops the setup-required panel; richer `{ready, free_tier_account, free_tier_route, inference_provider, ok, error}` from the boot record (`apps/desktop/src/app/shell/hooks/use-status-snapshot.test.ts:159,515-517`) | **Stateful-ish**: must be truthful about provider readiness |
| 6 | `setup.runtime_check` | `{provider}` | `{ok: true}` gates the inference chip (`use-status-snapshot.test.ts:174,208,365`) | Stub-able `ok:true` if a model is actually wired |
| 7 | `free_tier.status` | `{}` | notice/status object; pull-only, failures swallowed (`apps/desktop/src/AGENTS.md:105-113`, `use-status-snapshot.test.ts:515`) | Stub-able |
| 8 | `shared_metrics.startup_latency` | `{elapsed_ms, launch_id, surface:'desktop_attach'}` | ignored (fire-and-forget, `.catch(()=>{})`) (`apps/desktop/src/app/gateway/report-startup-latency.ts:11-28`) | Stub-able |
| 9 | `config.get` | `{key:'full', session_id?, profile?}` (also `{key:'project'}` / reasoning reads later) | `{config:{display:{},approvals:{},voice:{record_key?,submit_mode?},…}}`; secret-shaped leaves redacted (`gateway/session_config.py:46-62`; Rust projection `gateway_boot.rs:956-1014`) | Stub-able if config is supplied; keep redaction |
| 10 | `commands.catalog` | `{session_id?,profile?}` | `{pairs, categories, canon, sub, commands, skills, skill_count, warning, plugin_commands}` (`apps/desktop/src/AGENTS.md:34-52`; Rust verdict `gateway_boot.rs:465-477,685-743`) | Stub-able (empty + mirrored CLI catalog) |
| 11 | `complete.slash` | `{command, offset?, session_id?}` | `{items?:[{name, kind, ...}], replace_from?}` used only by the `/` popover (`use-slash-completions.ts:67,235`) | Stub-able |
| 12 | `profiles.list` | `{}` | `{profiles:[{name, canonical_session?, last_session?, ...}]}` (Bot Mode resolves the `"Bot Chat"` row server-side; `apps/desktop/src/AGENTS.md:63-97`, `src/plugins/hermes-bots/session-sweep.ts:278-317`) | Stub-able for one profile; **stateful** for multi-profile/Bot Mode |
| 13 | `session.list` / sidebar / `session.active_list` | `{title?, include_hidden?, limit?, profile?}` | rows `{id, resolved_id, title, preview, started_at, message_count, live_message_count, source, _lineage_root_id}` (`gateway_state.rs:173-206`, `apps/desktop/src/AGENTS.md:70`) | **Stateful** if history must appear |

REST fetches interleaved here: `GET /api/config`, `/api/config/defaults`, the session sidebar, and
profile roster (`use-gateway-boot.ts:1650-1678`; `apps/desktop/src/api/config.ts:132-168`). A Rust
listener that only serves `/api/ws` leaves the sidebar and settings empty but does not brick boot —
`refreshSessions()` is explicitly non-fatal (`:1669-1677`).

### 3.3 Attach a session (the load-bearing pre-submit step)

14. **`session.resume`** (`session.activate` is rewritten to it by the desktop adapter
    `canonical-protocol.ts:318-326,408-410`). Desktop sends `session.resume` **automatically**
    before `prompt.submit`, `approval.respond`, `clarify.respond`, `session.interrupt`,
    `session.steer/redirect`, `prompt.cancel`, `session.rewind`, etc., with
    `{session_id, defer_history:true, omit_messages:true, profile?}`
    (`apps/desktop/src/api/client.ts:48-59,532-548`). A `-32601` here fails the subsequent call
    before it reaches the wire. Result is a canonical snapshot; fields the client reads:
    `session_id`, `stored_session_id`, `session_key`, `resumed`, `messages`, `message_count`,
    `revision`, `execution_generation`, `replay_epoch`, `last_sequence`, `running`, `info`
    (incl. `profile_name`/`profile_id`, `pending_submissions`), `prompts`, `open_requests`, `pending`,
    `subscription_id` (`apps/desktop/src/types/hermes.ts:766-854`, normalization
    `canonical-protocol.ts:751-769`, `client.ts:551-571`). **Must be stateful** for revision/
    generation fences and event replay.
15. **`session.create`** for a new tile: `{request_id, source:'gui', cwd?, model?, provider?,
    toolsets?, reasoning?, service_tier?, title?, hidden?, follow_profile_config?, profile?}`
    (`canonical-protocol.ts:523-557`; note `source:'gui'`, not `cli`). Result: same snapshot plus
    `subscription_id` for detach. **Must be stateful** (idempotency keyed on `request_id`).
    Rust already has a JSON-store-backed `session.create`/`session.list` in the live listener
    (`gateway_server.rs:96-154`) but its verdict lacks canonical snapshot fields (§4).

### 3.4 One chat turn

16. Client → server **`prompt.submit`** with `{session_id, text, submission_id:<uuid>, …}`
    (`canonical-protocol.ts:218-223` auto-mints `submission_id`); `clarify_batch` is added only if
    `client.capabilities` advertised it (`apps/desktop/src/api/client.ts:454-457`). Desktop keeps
    `submission_id` on the wire; the Python canonical authority accepts either spelling
    (`gateway/session_controls.py:875-877`), unlike the Ink client which rewrites it to `input_id`
    (`apps/shared/src/gateway-canonical.ts:63-66`).
17. Server → client **RPC result** = `AdmissionStatus`:
    `{admission_id, ref:{profile_id, session_id}, sequence, status:'queued'|'started'|'unknown'|'terminal',
    outcome, authority_epoch, execution_generation}`; `canonicalResult` adds `input_id`,
    `target_profile_home`, `target_session_id`
    (`tui_gateway/contracts/canonical.py:33-43`, `apps/shared/src/gateway-canonical.ts:82-89`).
    Desktop's acceptance check is narrower than the TUI's: it requires `ref.session_id ===
    params.session_id` and a string `admission_id` (`canonical-protocol.ts:678-693`). **Must be
    stateful** — a generic `{ok:true}` is rejected.
18. Server → client events (notifications, no `id`), in order: `session.info`, `message.start`,
    `message.delta`* (`payload.text`), `message.complete`
    (`{text, status:'complete'|'error'|'interrupted', usage}`), each with `session_id`, `seq`,
    `replay_epoch`, `authority_epoch`, `execution_generation`, `admission_id`
    (`gateway/session_events.py:75-91`, `tui_gateway/contracts/events.py:135-178`, Rust
    `gateway_turn.rs:664-734`, `gateway_server.rs:250-303`). **Must be stateful** and correctly
    stamped; a receipt with no terminal event leaves the composer stuck busy.
19. Control side of a turn (all require the prior `session.resume`): `session.interrupt`,
    `session.steer`, `session.redirect` with `execution_generation`; `session.mutate` (from
    `session.title`/`session.archive`/`session.rewind`/`session.model`/branch/compress and
    `config.set`/slash policy edits) with `expected_revision`/`expected_generation`
    (`canonical-protocol.ts:245-252,318-352,441-491`); `approval.respond {choice}` /
    `clarify.respond {answer}`; `session.events.since` for replay. A Phase-2 gateway may refuse
    these with `-32601`, but must not fake receipts.

**Stub-able summary:** `client.capabilities`, `shared_metrics.startup_latency`, `free_tier.status`,
`commands.catalog`, `complete.slash`, `wake.start`, skin, `config.get {key:'full'}` (with
redaction), `profiles.list` for a single profile. **Must be stateful:** `gateway.ready` (authority
flag + heartbeat), `session.resume`/`session.activate`, `session.create`, `prompt.submit` receipt
and turn events, revision/generation fences, and `gateway.ping`.

---

## 4. What the Rust gateway implements today, and the concrete gaps

### 4.1 What exists

| File | Current capability |
|---|---|
| `rust/hermes_backend/src/gateway_transport.rs` | RFC 6455 handshake (`GET /api/ws`), SHA-1/Base64 accept (`:89-286`), query parse for `ticket`+`profile` (`:288-295,359-374`), masked text frame codec + ping/pong/close (`:484-627`), JSON-RPC envelopes (`:631-721`), seven-method read-only table `ping`, `config.get`, `tools.list`, `sessions.list`/`session.list`, `client.capabilities`, `gateway.capabilities` (`:824-921`), serve-plan decision + `ticket_subprotocol()` (`:959-1049`) |
| `rust/hermes_backend/src/gateway_boot.rs` | Pure `Facts → Verdict` decisions for six boot methods (`runtime.describe`, `commands.catalog`, `setup.status`, `session.create`, `config.get full`, `wake.start`) — table `:1105-1112`; secret redaction `:839-1000`. **Pure: no store, clock, env or profile.** |
| `rust/hermes_backend/src/gateway_turn.rs` | Pure canonical request/result rewrite (`:145-190`), fail-closed admission projection (`:368-412`), `settleAdmissionReply` checks (`:501-543`), six-step `plan_turn` frame sequence (`:760-898`). |
| `rust/hermes_backend/src/gateway_state.rs` | Pure session id mint/idempotency/create/list/info/append decisions (`:476-693`). No live store. |
| `rust/hermes_backend/src/gateway_server.rs` | Real tokio TCP listener: upgrade at `/api/ws` (`:342-388`), sends `gateway.ready` (`:391-402`), per-frame dispatch, JSON-store-backed `session.create`/`session.list` (`:96-154`), real `prompt.submit` through `run_turn` with receipt + `session.info`/`message.start`/`message.delta`/`message.complete` events (`:156-304`). Fail-closed `-32601` for unknowns (`:433-440`). |
| `rust/hermes_backend/src/gateway_tickets.rs` | Pure decision cores for ticket reply/matching/discovery (`:1-49`); **no live control socket**. |
| `rust/hermes_backend/src/main.rs:318-326,797-901` | `serve-gateway --host --port --ticket-required` builds facts and calls `serve()`. Default bind `127.0.0.1:8792`. |

### 4.2 Gap list for Desktop (each with the blocking consumer)

| ID | Gap | Evidence | Desktop consequence |
|---|---|---|---|
| **G1** | No discovery/`ensure` surface, no control socket, no `api_origin` descriptor or `session-ticket` verb | `gateway_tickets.rs:16-19` (pure only); `local-gateway.ts:171-181,625-683`; `gateway/control_socket.py:351` | Electron never resolves a Rust listener as a local backend; no tickets can be minted. Needs the Phase-0 env override or a Rust control-socket implementation. |
| **G2** | Native ticket is offered as a **subprotocol**, but the upgrade parser keeps only the first comma-separated value and the ticket gate checks only `?ticket=` | `canonical-protocol.ts:16-21`; `gateway_transport.rs:435-440` (first value only), `:1028-1040` (`request.query.ticket`); `ticket_subprotocol()` at `:1023-1026` is never applied to the live request | Every unmodified Desktop local dial sends `hermes-gateway-v1, hermes-gateway-ticket.<t>` with **no** `?ticket=`. If `--ticket-required`, the Rust listener returns `MissingTicket`; without it, it authenticates nobody. Must parse the second protocol (or accept `ticket` as a valid substitute) and validate it. |
| **G3** | ~~`session.resume` / `session.activate` absent from the live dispatcher~~ — **`session.resume` is now live** | `gateway_server.rs` handles `session.resume` (loads store rows, returns `session_id`/`stored_session_id`/`messages`/`info`); `session.activate` is still absent | `attachForRequest()` (`apps/desktop/src/api/client.ts:532-542`) awaits `session.resume` before `prompt.submit`; that call now succeeds. Reconnect/replay metadata is still thin (see G6). |
| **G4** | ~~No `gateway.ping` handler~~ — **implemented** | `gateway_transport.rs` boot table now includes `gateway.ping → {ok:true}`; `client.capabilities` carries `desktop_local:true` | Heartbeat no longer trips the 45 s liveness deadline. Verified live over a real WS client. |
| **G5** | ~~No REST `/api/*` surface~~ — **GET-only core is now live** | `rust/hermes_backend/src/gateway_rest.rs` + `gateway_server.rs` plain-HTTP branch serve `GET /api/config`, `/api/config/defaults`, `/api/sessions`, `/api/profiles`, `/api/health` and a typed 404; 27 replay cases. No REST writes, grants, downloads or profile-scoped writes. | Boot config fetches now resolve; sidebar stays empty because the harness injects no session/profile rows. Native HTTP grants, file download and writes remain `TODO`. |
| **G6** | Canonical snapshot is too thin | `gateway_server.rs:118-124` (`info:{status:'active'}` only); `canonical-protocol.ts:751-769`, `apps/desktop/src/types/hermes.ts:766-854` need `stored_session_id`, `revision`, `execution_generation`, `replay_epoch`, `last_sequence`, `prompts`, `open_requests`, `running`, `subscription_id`, `info.profile_name` | Revision/generation fences throw ("Session revision unavailable", "Session execution identity unavailable") at `canonical-protocol.ts:341-344`; metadata edits and control RPCs fail client-side. |
| **G7** | Admission receipt and event stamps not stateful | `gateway_server.rs:199-216` hardcodes `admission_id:'adm-rust-gateway'`, `profile_id:''`, `sequence:1`, `authority_epoch:0`, `execution_generation:null`, `replay_epoch:'rust-gateway'`; receipt input_id echoed from request (Desktop sends `submission_id`, not `input_id`) | Desktop's check (`canonical-protocol.ts:686-692`) passes on session id alone, but replay routing (`client.ts:275-297`), generation-bound controls and any reconnect are not honest. The pure `project_admission` core (`gateway_turn.rs:373-412`) exists to fix this but is not wired. |
| **G8** | No server→client request transport | `gateway_server.rs` writes one response per request; no `srq-<n>` path (`tui_gateway/AGENTS.md` Transport) | Any tool that asks approval/clarify/sudo will block. Keep the first turn tool-free (`Registry::builtin` has no real executors; `tools.rs:8189-8204`) or implement the request/answer round trip. |
| **G9** | No profile scope / multiplex binding | `main.rs:844-900` uses launch-process `Config` and one `SessionStore`; `gateway_state.rs:25-28`, `secret_scope.rs`/`runtime_scope.rs` are pure ports (`rust-gateway-wiring.md:538-548`) | Named profiles, `?profile=` routing and secondary homes silently read/write the launch profile — a real cross-profile boundary, not cosmetic. |
| **G10** | Subprotocol echo detail | `gateway_transport.rs:308-315,451-466` echoes only `plan.subprotocol` (the first requested value) when any was requested | It echoes `hermes-gateway-v1`, which is what the renderer expects; harmless *if* G2 is fixed. Do not echo the ticket subprotocol (Python echoes only the base protocol). |

Point **G2 is the single most important finding**: the Rust code already defines
`ticket_subprotocol()` (`gateway_transport.rs:1023-1026`) but the live upgrade path never
redeems it, and the Desktop renderer deliberately removes `?ticket=` from the URL.

---

## 5. Phased plan to run the real Desktop app on the Rust backend

### Phase 0 — honest dev seam (no Desktop code change beyond an Electron patch)
1. Add the opt-in main-process override described in §2 (`main.ts:7500-7527` plus the
   `hermes:gateway:ws-url`/`hermes:connection` IPC handlers). Return an explicit descriptor with a
   `native_dial` marker so the renderer offers `hermes-gateway-v1` + ticket subprotocols.
2. Point it at `hermes_backend serve-gateway --host 127.0.0.1 --port <p>` (`main.rs:797-901`) and
   use a local fake OpenAI endpoint for `LlmClient` (`rust-gateway-wiring.md:6.3`).
3. Fix G2 first: accept the ticket from the second subprotocol (keep `?ticket=` as the dev fallback
   from `rust-gateway-launch.md:44-49`). Fix G4 (answer `gateway.ping` or set `heartbeat:false`).
4. **Acceptance:** the real renderer reaches `gateway.ready`, `sessionWire === 'canonical'`, no
   reconnect storm, and boot completes with an empty sidebar. This is a transport win only — do
   not claim a usable chat yet.

### Phase 1 — boot shell without a turn
5. Wire the existing pure boot cores (`gateway_boot.rs:1105-1112`) into the live table with real
   injected facts: `runtime.describe` (not used by Desktop but needed for other clients),
   `commands.catalog`, `setup.status {provider_configured:true}`, `setup.runtime_check {ok:true}`,
   `config.get {key:'full'}` with redaction, `wake.start`, `free_tier.status`, `profiles.list`.
6. Serve the minimal REST endpoints Desktop fetches at boot (`/api/config`,
   `/api/config/defaults`, sidebar/sessions, profiles) with per-request grants, or accept that
   the sidebar stays empty and label it.
7. **Acceptance:** no request timeouts in the UI, settings can render, no "setup required" panel.

### Phase 2 — one real chat turn (minimum viable usable app)
8. Implement `session.resume`/`session.activate` (G3) backed by a stateful registry; return the
   full canonical snapshot (G6) with stable `revision`, `execution_generation`, `replay_epoch`,
   `last_sequence`, `subscription_id`, `prompts`, `open_requests`, `running`.
9. Make `prompt.submit` stateful using `gateway_turn.rs`: mint a real `admission_id`, echo the
   `ref` with the owner profile home, add canonical `input_id`/`target_*` fields, then run
   `run_turn` off the frame loop (`Registry::call` is synchronous — `tools.rs:8327`) and emit the
   `session.info` → `message.start` → `message.delta`* → `message.complete` sequence with correct
   `session_id` and monotonic `seq` (G7). Keep it tool-free (G8).
10. Answer `gateway.ping`, `prompt.receipt`, and the generation-bound controls honestly; refuse
    anything not implemented with `-32601`.
11. **Acceptance:** typing one prompt yields a streamed reply and the composer returns to ready;
    receipt validation in `canonical-protocol.ts:678-693` passes; no "delivery unconfirmed"; a
    second turn in the same session works (proves state, not a one-shot demo).

### Phase 3 — parity (not required for the first turn)
12. Live control socket + `session-ticket` / `resolve-profile` verbs and a real discovery
    descriptor, so Desktop can use the **stock** `hermes gateway ensure` path with no Electron
    patch (closes G1 properly).
13. Full REST surface, profile-scoped secrets/terminal scope, multiplex routing, event replay,
    server→client requests, session mutations, slash execution and the generated canonical
    contracts (`tui_gateway/contracts/` → `apps/shared/src/gateway-contract.generated.ts`).
14. Re-run the shipped contract and E2E suites rather than a hand-rolled client:
    `scripts/run_tests.sh` for `tests/gateway/` / `tests/tui_gateway/`, vitest in `apps/desktop`,
    and the Windows attach E2E (`.github/workflows/windows-desktop-attach-e2e.yml`).

### Honest blockers (why "one turn" is bounded)
- **No override in the shipped renderer** — Phase 0 requires a small Electron-main patch; an env
  var alone cannot reach it (§2).
- **Ticket-in-subprotocol** — the Rust upgrade parser must change (G2); this is a wire fix, not a
  flag.
- **No live control socket / ledger** — until G1/G7 are real, tickets, receipts and replay are
  process-lifetime fakes; `gateway_tickets.rs` and `gateway_turn.rs` are decision cores, not
  services.
- **Session persistence is JSON, not `state.db`** (`rust/hermes_backend/src/session.rs:1-49`);
  reconnect/resume/durable admission cannot be honest past a process restart.
- **No profile binding** (G9) — a second profile is a silent default-profile credential leak;
  refuse named profiles rather than pretend.
- **No token streaming / tool side effects** — `ChatClient::complete` is unary and `Registry`
  executors/sinks are unwired (`rust-gateway-wiring.md:566-580`); the first turn must emit one
  delta and avoid tools.
- **The prompt surface is much wider than one turn** — Boot Mode, Bot Mode (`profiles.list` +
  canonical `"Bot Chat"`), slash palette, free tier, connectors, settings writes and media all
  have their own RPC/REST contracts. "Boots and chats once" is not "Desktop works".
