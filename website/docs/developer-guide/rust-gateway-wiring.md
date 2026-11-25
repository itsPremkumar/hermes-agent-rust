# Rust gateway wiring: minimum wire protocol for one real TUI turn

**Status:** research spec (no implementation). Scope: what a Rust-native gateway must put on the wire
so the *unmodified* Ink TUI (`ui-tui` + `apps/shared/src/node/gateway-client.ts`) boots and completes
one chat turn when `HERMES_TUI_GATEWAY_URL` points at it.

**Scale, honestly:** the Python gateway's method catalog has **262 methods**; the Rust side currently
has 260 real RPC handlers and no WebSocket server, ticket/auth handshake, notification transport or
stateful RPC services (`RUST_MIGRATION_PLAN.md:6`, `:331`, `:372`, `:1167`). This document is the
*minimum* subset for boot + one turn, not full parity. Full parity means implementing the generated
contracts (`tui_gateway/contracts/`, regenerated into
`apps/shared/src/gateway-contract.generated.ts`; see `tui_gateway/AGENTS.md`) plus profile scoping,
reconnect replay and server→client requests.

---

## 1. Transport and handshake

### 1.1 Endpoint and dial modes

The WS route is **`/api/ws`** (`hermes_cli/gateway_client.py:44`,
`hermes_cli/web_routers/chat_ws.py:650`, `gateway/run_api.py:399`). Frames are newline-delimited
JSON text (one JSON object per WebSocket message) in both directions; the Python side writes each
frame with `send_text` (`tui_gateway/ws.py:277-283`).

There are two dials the client code supports:

| Mode | Dial | Auth | Who uses it |
|---|---|---|---|
| Managed local grant | `url` + subprotocols `["hermes-gateway-v1", "hermes-gateway-ticket.<ticket>"]` from `hermes gateway attach --json` | single-use ticket redeemed at upgrade; server echoes `hermes-gateway-v1` | normal `hermes --tui` (`gateway_client.py:39-45`; assertion in `apps/shared/src/node/gateway-client.test.ts:73-75`) |
| Explicit `HERMES_TUI_GATEWAY_URL` | `new WebSocket(attachUrl)` **with no protocols** | whatever the URL carries: dashboard injects `ws://host:port/api/ws?token=<session-token>` or, in gated mode, `?internal=<credential>` | dashboard `/chat` child TUI (`gateway-client.ts:634-651`, `:778-785`; `hermes_cli/web_server_chat.py:602-627`) |

`native_dial` is a query marker the browser-hosted Desktop uses to select the canonical contract
(`apps/shared/src/websocket-url.ts:111-116`, `apps/desktop/src/api/canonical-protocol.ts:15`,
`apps/desktop/src/lib/browser-transport.ts:344`). The Ink TUI does **not** set it. The TUI instead
negotiates the canonical wire from the server's first event (§1.3). A Rust listener should therefore
treat a socket whose ready event carries `session_authority: true` as canonical regardless of
`native_dial`.

Handshake facts from the Python gate (important if you want compatibility with the real listeners,
not just the TUI):

- Native tickets ride the `hermes-gateway-ticket.` **subprotocol** or `?ticket=`; they are redeemed
  once, bound to a profile's session authority and to `interactive` or `worker-adoption` purpose
  (`gateway/run_api.py:469-503`, `:517-539`; `tui_gateway/ws_legacy_fallback.py:1-13`).
- Native ticket dials are loopback-only and must have no `Origin` header; otherwise 4403
  (`gateway/run_api.py:472-489`). `X-Hermes-Gateway-Ticket` is refused on core sockets like
  `/api/ws` (`hermes_cli/web_server_chat.py:230-256`).
- The dashboard `/api/ws` handler binds a session authority when one exists and answers with
  `session_authority: true`; a legacy-token-only connection still gets an identity and full
  capabilities (`hermes_cli/web_routers/chat_ws.py:661-707`; test
  `tests/tui_gateway/test_tui_gateway_ws.py:475-510`).

### 1.2 First client frames

After the socket opens, the shared channel binds its transport and (only for Desktop-local) may send
`client.capabilities {desktop_local: true}` (`apps/shared/src/json-rpc-channel.ts:264-278`). For the
TUI this flag is false. For an explicit attach the client sends **no** RPC until it sees the server's
ready event.

### 1.3 First server frame — `gateway.ready`

Immediately after `accept()`, the Python side sends exactly this notification
(`tui_gateway/ws.py:643-663`; payload contract `tui_gateway/contracts/events.py:51-64`):

```json
{"jsonrpc":"2.0","method":"event","params":{
  "type":"gateway.ready",
  "payload":{
    "skin":{"name":"default","colors":{},"branding":{},"...":"..."},
    "change_events":true,
    "heartbeat":true,
    "replay_epoch":"<string>",
    "session_authority":true
  }
}}
```

`session_authority: true` is the load-bearing field: the TUI sees it and adopts the canonical wire
(`apps/shared/src/node/gateway-client.ts:212-218`, `:248-258`). Without it, an explicit attach is
treated as a legacy/non-canonical listener and `session.create` is sent with legacy params
(`cols`, no `source`) — a different contract. **A Rust gateway serving the real TUI must set it.**

On that event the client synchronously sends `client.capabilities {server_requests: true}` (before
its own RPC burst) and then issues `runtime.describe`
(`apps/shared/src/json-rpc-channel.ts:546-576`, `gateway-client.ts:262-281`, `:902-922`). Only when
`runtime.describe` succeeds does the client publish its **own** `gateway.ready` event and consider
itself ready (`gateway-client.ts:268-281`). A failed describe closes the socket and restarts the
backoff loop (`gateway-client.ts:271-280`).

---

## 2. JSON-RPC envelope shapes

Source: `apps/shared/src/json-rpc-channel.ts:4-18`, `:292-370`, `:396-425`;
`tui_gateway/server.py:747-780`; `tui_gateway/rpc_dispatch.py:17-49`.

| Kind | Shape | Notes |
|---|---|---|
| Client request | `{"jsonrpc":"2.0","id":"r1","method":"runtime.describe","params":{}}` | ids are strings `r<n>` from a per-connection counter (`json-rpc-channel.ts:309`, `:363`); heartbeat uses `heartbeat-<n>` (`:636-649`); server→client answers reuse the server's `srq-<n>` id. |
| Success response | `{"jsonrpc":"2.0","id":"r1","result":{...}}` | correlation by `id`; any id not in the pending map is ignored (`json-rpc-channel.ts:473-500`). |
| Error response | `{"jsonrpc":"2.0","id":"r1","error":{"code":4001,"message":"...","data":{"reason":"..."}}}` | `data` optional; typed error exposes `code`/`data` (`json-rpc-channel.ts:64-110`). |
| Notification / event | `{"jsonrpc":"2.0","method":"event","params":{"type":"...","payload":{...},"session_id":"...","seq":1,"replay_epoch":"...","authority_epoch":1,"execution_generation":2,"admission_id":"..."}}` | no `id`; decoded to `GatewayEvent` (`apps/shared/src/gateway-events.ts:56-83`). `gateway.ready` is the first one. |
| Server→client request | `{"jsonrpc":"2.0","id":"srq-1","method":"approval\|clarify\|sudo\|secret\|...","params":{"session_id":"...", ...}}` | id is a **string** and method != `event`; the client answers with the same id: `{"jsonrpc":"2.0","id":"srq-1","result":{...}}` or an error (`json-rpc-channel.ts:61-62`, `:396-425`, `:527-531`). |

Error codes in play: `-32700` parse error, `-32600` invalid request, `-32602` invalid params,
`-32601` method not found (client constant `JSON_RPC_METHOD_NOT_FOUND`), `-32603` internal error,
`4000` unknown/invalid param key (legacy dispatcher), `4001 invalid_params` (canonical authority),
`4064` profile unavailable, `4404` session not shown, `5035` backend retiring
(`tui_gateway/rpc_dispatch.py:13`, `:23`, `:30`, `:37`, `:43`; `tui_gateway/ws.py:706-707`;
`json-rpc-channel.ts:93-100`).

**Heartbeat.** If ready advertises `heartbeat: true`, the shared channel sends
`{"jsonrpc":"2.0","id":"heartbeat-N","method":"gateway.ping","params":{}}` every 15 s and drops the
socket after 45 s without liveness (`json-rpc-channel.ts:177-178`, `:584-653`). The Python reader
answers it inline with `{"jsonrpc":"2.0","id":<id>,"result":{"ok":true}}` (`tui_gateway/ws.py:709-713`).
Note this is distinct from the ordinary `ping` method, which returns `{"pong": true}`
(`tui_gateway/contracts/liveness.py:9-18`). Implement both; `gateway.ping` is the one that keeps the
socket alive.

---

## 3. Ordered RPCs: connect → boot → one turn

All of the following are actual calls from the shipped TUI, in arrival order. "Fail-open" means the
caller wraps it in `.catch(() => {})` or `quietRpc` and continues.

### 3.1 Connect/readiness (mandatory, in order)

1. Server → client: `event gateway.ready` with `session_authority: true` (§1.3).
2. Client → server: `client.capabilities {server_requests: true}`. Minimal reply:
   `{"server_requests":[],"declines_not_shown":false,"canonical_clarify_batch":false}` or even
   `-32601` (ignored, `json-rpc-channel.ts:568-575`). Contract:
   `tui_gateway/contracts/liveness.py:29-58`.
3. Client → server: `runtime.describe {}` (`gateway-client.ts:902-922`). Minimal reply that unlocks
   the TUI:

```json
{"session_create":{"sources":["tui"],"parameters":["request_id","source"]},
 "capabilities":[],"skin":{},"instance_id":"rust","profile_id":"/home/u",
 "authority_epoch":1}
```

`canonicalRequest` throws unless `sources` contains `tui`, and it strips any `session.create` param
not listed in `parameters` (`apps/shared/src/gateway-canonical.ts:34-61`). Full contract:
`tui_gateway/contracts/canonical.py:394-414` and generated TS
`apps/shared/src/gateway-contract.generated.ts:5019-5030`.
4. Client publishes synthetic `gateway.ready`; UI calls `gw.drain()` to replay buffered events
   (`ui-tui/src/app/useMainApp.ts:1174-1177`).

### 3.2 Boot burst after `gateway.ready`

From `handleReady` (`ui-tui/src/app/createGatewayEventHandler.ts:1065-1154`):

5. `config.get {key:"full"}` — memoized; only `config.display.*` flags are read, so
   `{"config":{"display":{}}}` suffices; a refusal is swallowed (`:910`, `:1123-1153`; type
   `apps/shared/src/gateway-types.ts:200-208`).
6. `wake.start {surface:"tui"}` — fire-and-forget; `-32601` is fine (`:1082-1084`).
7. `commands.catalog {}` — `{"pairs":[],"categories":[],"canon":{},"sub":{}}` suffices
   (`ui-tui/src/app/slashCatalog.ts:18`; type `gateway-types.ts:98-105`).
8. `setup.status {}` — must answer `{"provider_configured":true}` **or** the TUI stops before
   creating a session and shows a setup-required panel (`ui-tui/src/app/useSessionLifecycle.ts:432-446`;
   type `gateway-types.ts:236-238`). If a model/provider is supplied from env, the client may also
   call `setup.runtime_check {provider}` and requires `ok === true` (`ui-tui/src/launchOptions.ts:54-64`).
9. `session.create` with **canonical** params, because the client is canonical
   (`useSessionLifecycle.ts:458-463`):

```json
{"method":"session.create","params":{"source":"tui","request_id":"<uuid>",
 "model":"...","provider":"...","cwd":"..."}}
```

The client rewrites plain `session.create` params into this shape
(`apps/shared/src/gateway-canonical.ts:34-61`); `localCreationOptions()` supplies `model`,
`provider`, `cwd`, `yolo`, etc. only when the corresponding env vars are set
(`ui-tui/src/launchOptions.ts:6-8`, `:42`). Minimum result fields the client reads:
`session_id`, `stored_session_id`, `messages`, `info` (plus `authority_epoch`, `execution_generation`
from the canonical snapshot), `subscription_id` for detach
(`useSessionLifecycle.ts:479-494`; `apps/shared/src/gateway-types.ts:249-257`;
canonical shape `tui_gateway/contracts/canonical_sessions.py:152-176` and
`canonicalResult` in `gateway-canonical.ts:91-109`).

After the session is set, the UI's 1.5 s poll calls, all fail-open
(`ui-tui/src/app/useMainApp.ts:707-774`): `session.control.read`, `subagent.list`, `process.list`,
and `session.list` / `session.active_list` (`ui-tui/src/app/liveSessions.ts:12-15`). Returning
`-32601` or empty results here keeps the chat usable.

### 3.3 One chat turn

10. Client → server: `prompt.submit` (`ui-tui/src/app/submissionCore.ts:414-425`) with params after
    canonical rewrite (`gateway-canonical.ts:63-66`):

```json
{"method":"prompt.submit","params":{
  "session_id":"<ui session_id>","text":"hello",
  "input_id":"<submission_id>","queued":true}}
```

`submission_id` is renamed to `input_id`; `clarify_batch: true` is added only if
`runtime.describe.capabilities` includes `clarify-batch-v1`
(`apps/shared/src/node/gateway-client.ts:894-898`, `gateway-canonical.ts:63-66`;
`submissionCore.ts:136-155`).

11. Server → client: admission receipt. Canonical contract `AdmissionStatus`
    (`tui_gateway/contracts/canonical.py:33-43`):

```json
{"admission_id":"...","ref":{"profile_id":"/home/u","session_id":"<stored id>"},
 "sequence":1,"status":"queued","outcome":null,"authority_epoch":1,
 "execution_generation":null}
```

`canonicalResult` adds `input_id`, `target_profile_home`, `target_session_id`
(`gateway-canonical.ts:87-89`); the client accepts the admission only when the echoed `input_id`
matches its submission, the target session/home match, and status is one of
`queued|started|terminal|unknown` (`submissionCore.ts:225-243`). A receipt that does not match is
reported as "delivery unconfirmed" — so **the receipt must be stateful and correct**.

12. Server → client events for the turn (notifications, no `id`): at minimum
    `message.start`, then zero or more `message.delta`
    (`params.payload.text` string or `null`; `turn_id`/`segment`/`offset` optional), then
    `message.complete` (`text`, `status: "complete"|"error"|"interrupted"`, `usage`)
    (`apps/shared/src/gateway-contract.generated.ts:5941-5990`; `gateway-events.ts:56-83`,
    `createGatewayEventHandler.ts:1293-1299`). `tool.*`, `thinking.delta`, `session.usage`,
    `session.info` are optional for a basic turn.
13. If the receipt was `terminal`/`unknown`, the client refreshes with
    `session.activate {session_id, omit_messages:true}` (`submissionCore.ts:245-284`), expecting a
    canonical snapshot with at least `session_id`, `info`, `running` (boolean). It may also call
    `prompt.receipt {session_id, admission_id}` for terminal outcomes.

The launch tool-progress pin (`config.set {key:"verbose", session_id, value}`) only fires when the
launcher opts in (`apps/shared/src/node/gateway-client.ts:975-994`); for a default Ink launch it is
absent.

---

## 4. What can be stubbed vs what must be stateful

**Safe to stub / fail closed** (the client already tolerates refusal or empty data):

- `client.capabilities`, `gateway.ping`, `ping`, `wake.start`, `commands.catalog`,
  `config.get {key:"full"}`, `setup.runtime_check`, `session.control.read`, `subagent.list`,
  `process.list`, `session.list`, `session.active_list`, `model.options`, `system.battery` — return
  minimal shapes or `-32601`; the surrounding code uses `quietRpc`/`.catch`
  (`ui-tui/src/app/useConfigSync.ts:143-153`; `createGatewayEventHandler.ts:1082-1153`;
  `useMainApp.ts:724-764`).
- Server→client requests (approval, clarify, sudo, secret, …) can be omitted for a no-tool turn; the
  client has already declared `server_requests: true`, so never send a request you cannot settle —
  unanswered requests block the turn until the deadline (`tui_gateway/AGENTS.md` Transport section).
- Skin can be `{}`; the TUI falls back to its boot theme.
- Legacy namespaces (anything the canonical authority would answer `-32601` for) are **not** a
  shortcut: the real server only lets a full interactive grant reach legacy handlers, and refuses
  session/process-global verbs outright (`tui_gateway/ws_legacy_fallback.py:26-63`).

**Must be genuinely stateful — a fake success is worse than a refusal:**

- `runtime.describe`: drives the `session.create` contract check; wrong values make every session
  create fail client-side (`gateway-canonical.ts:42-60`).
- `session.create`: must mint a stable `session_id`/`stored_session_id`, a `subscription_id`, and a
  subscription the turn's events belong to. Client stores these and uses them for resume/detach
  (`useSessionLifecycle.ts:479-494`, `:212-214`).
- `prompt.submit`: must return the matching `AdmissionStatus` and then actually drive a turn. A
  success receipt with no `message.delta`/`message.complete` leaves the TUI stuck busy; a mismatched
  receipt is an explicit "delivery unconfirmed" error.
- Events must carry the correct `session_id` — the handler drops events whose `session_id` differs
  from the focused session (`createGatewayEventHandler.ts:1184-1188`) — and, for canonical gateways,
  monotonic `seq`/`replay_epoch` stamps for reconnect replay (`gateway-events.ts:77-82`,
  `tui_gateway/event_replay.py`).
- `session.activate` / `session.resume` / `session.events.since` matter for reconnect and terminal
  receipts; a Phase-2 gateway can refuse them but must not pretend to have history it does not hold.

---

## 5. Phased plan

### Phase 1 — connect, boot, read-only methods (no live turn)

Goal: TUI reaches a ready chat with an empty transcript. Implement:

1. WS route `/api/ws`, text frames, accept without subprotocol for `HERMES_TUI_GATEWAY_URL`.
2. First frame `gateway.ready` with `session_authority: true`, `heartbeat: true`, `skin: {}`,
   `change_events: true`, `replay_epoch` — plus `gateway.ping` → `{"ok": true}` and ordinary `ping`
   → `{"pong": true}`.
3. `client.capabilities`, `runtime.describe` (with `sources: ["tui"]`),
   `config.get {key:"full"}`, `commands.catalog`, `setup.status {provider_configured:true}`,
   `wake.start`; `-32601` for everything else.
4. A deterministic `session.create` snapshot (no agent): `messages: []`, `info: {model: ...}`,
   `authority_epoch: 1`, `execution_generation: 0`, `subscription_id`.
5. Fail-closed empty/`-32601` for the 1.5 s poll methods.

Acceptance: `gw.isCanonical === true`, synthetic `gateway.ready` seen, `ui.sid` set, status `ready`,
no "setup required" panel, no request timeouts in `/logs`.

### Phase 2 — one live turn

6. Stateful session registry keyed by `session_id`/`stored_session_id`/`subscription_id`.
7. `prompt.submit` with canonical `input_id` translation and a matching `AdmissionStatus`.
8. Turn execution behind a seam; emit `message.start` → `message.delta`* → `message.complete` with
   `session_id` and `seq`, and a terminal `prompt.receipt` when asked.
9. `session.activate {omit_messages:true}` returning a snapshot with `running`; session.resume for a
   reconnect snapshot; optional `config.set` launch pin.

Acceptance: typing one prompt yields a streamed reply and `status: ready` after completion; receipt
matching passes (`submissionCore.ts:225-243`); no "delivery unconfirmed". If an approval/clarify is
needed, either implement the server→client request round trip or avoid tools entirely.

### Phase 3 — full parity

10. Generate/serve all 262 methods from the Pydantic contracts (`tui_gateway/contracts/` → generated
    TS), including `config.set`, `command.dispatch` and the canonical namespaces — the two methods
    still deferred in the Rust plan (`RUST_MIGRATION_PLAN.md:6`, `:331`).
11. Real ticket/native auth, profile scoping (SECRET scope + TERMINAL scope together,
    `tui_gateway/AGENTS.md` § Profile scope), capability-gated legacy fallback, profile multiplexing.
12. Event replay/`replay_epoch`/`last_sequence` reconnect replay, bounded fanout, server→client
    requests (`srq-<n>` + `open_requests` redelivery), heartbeat deadlines, drain/restart refusals.
13. Re-run the contract generators and parity suites (`scripts/gen_gateway_contracts.py`,
    `tests/tui_gateway/contracts/test_generated.py`, `tests/gateway/test_canonical_wire_contract.py`,
    TS typecheck + vitest) so the Rust surface cannot silently drift from the wire Python declares.

**Invariant to keep:** never answer a stateful method with a fabricated success to make a UI test go
green. The TUI's error paths are designed around fail-closed refusals; a lying receipt breaks the
turn ledger and is much harder to debug than a `-32601`.
