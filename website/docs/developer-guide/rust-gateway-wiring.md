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

---

## 6. Phase 2 in exact detail — `prompt.submit` → the native turn loop

This section is research only. It names the *existing* Python/TS contract and the *existing* Rust
seams; proposed Rust types are marked **new** and are not present in the tree today.

### 6.1 The `prompt.submit` contract the shipped TUI validates

**Params (what arrives on the wire after the client's canonical rewrite).** The generated canonical
shape is `CanonicalSubmitParams` (`apps/shared/src/gateway-contract.generated.ts:5412-5424`):
`session_id`, `text`, `submission_id?`/`input_id?`, `queued?`, `attachments?`, `finite?`,
`unattended?`, `surface?`, `voice_context?`, `interrupted?`, `voice_turn?`, `display_kind?`,
`title_preview?`, `model_override?`, `clarify_batch?`. The Python authority accepts exactly that key
set and refuses anything else with `invalid_params` (`gateway/session_controls.py:866-877`).

- **`submission_id` → `input_id` translation is client-side, once.**
  `canonicalRequest` copies `params.submission_id` into `params.input_id` and *deletes*
  `submission_id` for `prompt.submit`/`session.steer`/`session.redirect`
  (`apps/shared/src/gateway-canonical.ts:63-66`). The unit test pins the exact rewrite:
  `{session_id:'sid', submission_id:'prepared-id', text:'hello', queued:true}` becomes
  `{session_id:'sid', input_id:'prepared-id', text:'hello', queued:true}`
  (`ui-tui/src/__tests__/canonicalGateway.test.ts:20`). The TUI builds `submission_id` from its own
  durable `QueueItem.submissionId` and sets `queued: true` for a normal input
  (`ui-tui/src/app/submissionCore.ts:136-155`, `:414-425`). The Python side accepts either spelling as
  the admission's request identity (`gateway/session_controls.py:875-877`).
- **The reply is translated back on the client.** `canonicalResult` takes a receipt with a `ref` and
  returns `{...value, input_id: request.input_id, target_profile_home: value.ref.profile_id,
  target_session_id: value.ref.session_id}` (`apps/shared/src/gateway-canonical.ts:82-89`); the test
  pins those three fields (`ui-tui/src/__tests__/canonicalGateway.test.ts:22-23`). The server's
  `admission_id` is **not** overwritten by the input id.
- **`clarify_batch: true` is only sent when `runtime.describe` advertised `clarify-batch-v1`**
  (`ui-tui/src/app/submissionCore.ts:414-425`; `apps/shared/src/json-rpc-channel.ts:225`).

**AdmissionStatus — the exact receipt fields.** Canonical model
`AdmissionStatus` (`tui_gateway/contracts/canonical.py:33-43`): `admission_id: str`,
`ref: {profile_id, session_id}`, `sequence: int`,
`status: 'queued'|'started'|'unknown'|'terminal'`, `outcome: str|null`,
`authority_epoch: int`, `execution_generation: int|null`. Same shape as the Python dataclass
`gateway/session_contract.py:52-60`, projected from the durable ledger row by
`gateway/session_authority.py:461-466` and sent by `gateway/session_controls.py:811-813`
(`asdict(receipt)`). Generated TS: `apps/shared/src/gateway-contract.generated.ts:4807-4815`.

**What the client actually checks.** `settleAdmissionReply` accepts the receipt only when all four
conditions hold (`ui-tui/src/app/submissionCore.ts:221-243`):

1. `(r.input_id ?? r.admission_id) === item.submissionId`;
2. `destination.storedSid` is truthy and `r.target_session_id === destination.storedSid`;
3. `r.target_profile_home === (destination.ownerHome ?? destination.profileHome)`;
4. `r.status` is one of `queued|started|terminal|unknown`.

`ownerHome` is the *gateway's* `info.profile_id` when `HERMES_TUI_GATEWAY_URL` is set, otherwise the
client's canonicalized `HERMES_HOME` (`ui-tui/src/app/submissionDestination.ts:16-45`; the
`realpathSync` detail is exercised in `ui-tui/src/__tests__/busyQueueAdmission.test.tsx:28-31`,
`:45-47`). Any mismatch produces "delivery unconfirmed" (`submissionCore.ts:239-242`). **A Rust
gateway must echo the same `ref` and mint a stable admission id; a generic success object is
rejected even though the RPC answered 2.0.** On a `terminal`/`unknown` receipt the client immediately
calls `session.activate {session_id, omit_messages:true}` and requires a snapshot with
`session_id`, `info`, and a boolean `running` (`submissionCore.ts:245-286`).

**Exact frame sequence for one canonical turn** (notifications are JSON-RPC `method:"event"` with no
`id`; see §2 of this doc):

1. Server → client: RPC **response** to `prompt.submit` carrying the `AdmissionStatus` above
   (`gateway/session_controls.py:806-813`). This is a *result*, not an event.
2. Server → client: `session.info` event publishing the FIFO row `queued` → `started`
   (`gateway/session_authority.py:668-675` → `_publish_pending`; the claim's execution stamp and its
   `message.start` are committed in one tracked write at `gateway/session_authority.py:1229-1242`).
   This drives the busy/queue panel (`ui-tui/src/app/createGatewayEventHandler.ts:1240`,
   `ui-tui/src/hooks/useQueue.ts:373`).
3. Server → client: `message.start` (`tui_gateway/prompt_turn.py:1177-1182`; contract
   `tui_gateway/contracts/events.py:135-151`). Payload may be `{}` for an ordinary admission.
4. Server → client: zero or more `message.delta` with `payload.text` string (or `null` as a segment
   boundary), optional `rendered`, `turn_id`, `segment`, `offset`
   (`tui_gateway/prompt_turn.py:770-787`; `tui_gateway/contracts/events.py:154-178`; generated TS
   `apps/shared/src/gateway-contract.generated.ts:5948-5956`).
5. Server → client: `message.complete` with `payload.{text, status:'complete'|'error'|'interrupted',
   usage}` (`tui_gateway/prompt_turn.py:1210-1215`, `:935-964`; generated TS
   `apps/shared/src/gateway-contract.generated.ts:5970-5990`).
6. Client → server (only if the receipt was `terminal`/`unknown`): `prompt.receipt
   {session_id, admission_id, include_result?}` (`ui-tui/src/app/submissionCore.ts:245-284`;
   canonical contract `tui_gateway/contracts/canonical.py:45-60`; handler
   `gateway/session_controls.py:911-920`).

Every event frame's `params` carries `type`, `session_id`, `payload`, plus the canonical stamps
`seq`, `replay_epoch`, `authority_epoch`, `execution_generation`, `admission_id`
(`gateway/session_events.py:75-91`; client envelope `apps/shared/src/gateway-events.ts:56-83`).
`session_id` must equal the UI's `sid` or the handler drops the frame outright
(`ui-tui/src/app/createGatewayEventHandler.ts:1183-1188`). The client dispatches `message.start`,
`message.delta`, `message.complete` at `createGatewayEventHandler.ts:1293-1297`, `:1817-1820`,
`:1831-1837`.

### 6.2 Driving the existing Rust loop from the gateway server

**What exists today.** `hermes_backend::run_turn` is a re-export alias of `agent_loop::run`
(`rust/hermes_backend/src/lib.rs:71`). `run` delegates to `run_with_recovery`
(`rust/hermes_backend/src/agent_loop.rs:2783-2802`, `:2820-2949`): for up to `max_turns` it calls
`client.complete(model, &assembled_request, &registry.specs())`, pushes the assistant `Message`,
either returns on a final answer or executes each `ToolCall` synchronously via `registry.call(...)`,
appends `Message::tool(...)` rows, and loops. `final_answer(&messages)` extracts the last assistant
text (`agent_loop.rs:3019-3026`). The only in-tree caller is the CLI `Command::Run` path
(`rust/hermes_backend/src/main.rs:967-1010`): it builds
`vec![Message::text("system", &system_prompt()), user_message(&prompt)]`, constructs
`LlmClient::with_mode(&config.base_url, &config.api_key, config.api_mode())`, awaits `run_turn`,
prints `final_answer`, then `SessionStore::save(id, &messages)`. `Config` is env-derived
(`rust/hermes_backend/src/config.rs:11-29`, `:29-70`), with `has_credentials()` requiring a non-empty
API key (`:83-85`), `api_mode()` inferred from model/URL (`:87-95`), and `sessions_dir()` (`:75`).

**The seams to use, not reimplement:**

- `ChatClient` trait — `complete(&self, model, &[Message], &[ToolSpec]) -> Future<ChatResponse>`
  (`agent_loop.rs:28-48`). `LlmClient` implements it (`llm.rs:104-169`): `with_mode` builds a
  `hermes_providers::Transport` (`:121-134`), `chat` serializes `Message`/`ToolSpec` to JSON and
  calls `transport.chat` (`:147-168`). A fake endpoint therefore only needs to speak OpenAI chat
  completions at `HERMES_BASE_URL` with a non-empty key; `LlmClient::new` is ChatCompletions mode
  (`llm.rs:111-117`).
- `Message` (`llm.rs:13-50`), `ToolCall`/`FunctionCall`/`ToolSpec` (`llm.rs:52-91`), `ChatResponse`
  /`Choice` (`llm.rs:93-102`) are plain serde types — build the initial transcript directly, no wire
  adapter needed.
- `EventSink` (`agent_loop.rs:63-119`) and `CompactionEngine` (`agent_loop.rs:125-194`) are the
  side-effect seams; the shipped defaults `NullSink` (`:121-123`) and `NoCompaction` (`:194`)
  discard/neutralize everything. `run_with_recovery` accepts both, `run` hardcodes them.
- `Registry` (`rust/hermes_backend/src/tools.rs:8182-8339`): `specs()` (`:8318-8323`), `call()`
  (`:8327-8339`), built by `builtin(ctx)` (`:8193-8205`) or `builtin_with_sink` (`:8211-8223`).

**Re-entrant / stateful split:**

| Concern | Classification | Why |
|---|---|---|
| `run_turn` / `run_with_recovery`, message canonicalization, phase decisions | **re-entrant** | inputs are `&impl ChatClient`, `&Registry`, `&mut Vec<Message>` and injected facts; no process-global state (`agent_loop.rs:2820-2828`, `:3028-3034`) |
| The `Vec<Message>` transcript | **stateful per session** | the loop mutates it in place and callers persist it (`agent_loop.rs:2783-2784`); one vector per session, never shared across turns |
| Admission ledger (`admission_id`, `sequence`, `status`, `authority_epoch`, `execution_generation`) | **stateful per session/owner** | Python keeps it in SQLite and reads it back to build receipts (`gateway/session_authority.py:461-466`, `:783-788`); the Rust port has no live ledger in the gateway |
| `EventSink` instance | **stateful per turn** | `&mut impl EventSink` (`agent_loop.rs:2827`); a sink must route frames to the right subscribers |
| `LlmClient` / `hermes_providers::Transport` | **build per session (or per turn)** | owns a transport, no shared `Arc` in `llm.rs:104-108`; do not read credentials from launch-time env per turn (see blockers) |
| `Registry` | **shared with care** | `ToolContext` carries `Arc<Mutex<TodoState>>` (`tools.rs:8240`), i.e. mutable state; `builtin()` has no real executors (`tools.rs:8189-8204`) |
| Tool execution | **blocking** | `Registry::call` is synchronous (`tools.rs:8327`); it cannot run inline on the single-threaded accept/frame loop (`gateway_server.rs:114-156`) |
| Boot-method dispatch | **pure** | `dispatch` is a fn-table lookup over injected `GatewayFacts`, no state (`rust/hermes_backend/src/gateway_transport.rs:26-28`, `:904-945`) |

**Critical honesty note:** the Rust *contract* catalog does register the string `prompt.submit`
(`rust/hermes_contracts/src/rpc_methods.rs:175`) with a handler that returns a recorded clean-profile
snapshot (`rust/hermes_contracts/src/rpc_dispatch.rs:1931-1934` via `batch_q_result`, `:1883-1893` —
"no turn admitted on a clean session: all-null snapshot"). That is **not** an admission receipt and
must never be wired to the live socket as one. The live `gateway_server.rs` does not use that catalog
at all: its table is the seven read-only boot methods
(`gateway_transport.rs:906-915`), and unknown methods already fail closed with `-32601`
(`:922-945`). The Phase-1 listener clones `GatewayFacts` per accepted socket
(`gateway_server.rs:20-33`) and writes exactly one response frame per request (`:127-139`) — there is
no notification path, no per-session state and no event fanout yet (`:1-7`).

### 6.3 Minimal implementation plan (one turn, fake or real endpoint)

The names below are **proposed**; no such types exist today. Keep the change to `gateway_server.rs`,
`gateway_transport.rs`, `main.rs` and one small new module.

1. **Make the listener stateful by injection.** Change `serve`/`handle`
   (`gateway_server.rs:21`, `:72`) to take an `Arc`-backed service handle alongside `GatewayFacts`,
   instead of cloning value facts per connection (`:26-27`). Keep the existing HTTP upgrade, RFC 6455
   frame parsing and fail-closed `-32601` dispatch (`:76-148`) untouched. Add a per-connection
   writer half so the turn task can emit notifications; today the writer is only `socket.write_all`
   inside the frame loop (`:138`).
2. **Add the smallest state types (new).** `SessionState { messages: Vec<Message>, running: bool,
   authority_epoch: u64, execution_generation: u64, next_seq: u64, receipts:
   HashMap<String, AdmissionReceipt> }` and `AdmissionReceipt { admission_id, ref:{profile_id,
   session_id}, sequence, status, outcome, authority_epoch, execution_generation }` mirroring
   `gateway/session_contract.py:52-60` field-for-field. A `HashMap<String, SessionState>` keyed by
   the UI `session_id` is the whole registry; `stored_session_id` and `subscription_id` can map to
   the same key for one turn. Use `new_session_id()`/`valid_session_id()`
   (`rust/hermes_backend/src/session.rs:67-80`) for id minting/validation.
3. **Wire config + client + registry at startup.** In `Command::ServeGateway`
   (`rust/hermes_backend/src/main.rs:318-326`, dispatch at `:802-840`), build `Config::from_env()`,
   a `Registry`, and a `LlmClient::with_mode(...)` factory per session (mirror the CLI path at
   `main.rs:975-990`). Point `HERMES_BASE_URL`/`OPENAI_API_KEY` at a local fake OpenAI-compatible
   server for the first end-to-end test; `Config::has_credentials()` gates real calls
   (`config.rs:83-85`).
4. **Implement `prompt.submit` on the live dispatcher** (a new entry beside `BOOT_METHODS`,
   `gateway_transport.rs:906-915`): validate the key set from `gateway/session_controls.py:870-877`,
   read `input_id` (falling back to `submission_id`), append `Message::text("user", text)` to that
   session's transcript, mint an `admission_id` (uuid) plus `sequence` and set `status:"queued"`,
   store the receipt, then **immediately** answer the RPC with the full `AdmissionStatus` object
   (`tui_gateway/contracts/canonical.py:33-43`). Flip `running = true` and spawn a Tokio task — do
   not run `run_turn` on the frame loop; `Registry::call` is blocking (`tools.rs:8327`).
5. **Run the turn in the spawned task.** For a first turn with no tool side effects, construct a
   `Registry` with no specs (or accept that `builtin()` tools report typed errors until a sink is
   injected, `tools.rs:8189-8204`) and call
   `hermes_backend::run_turn(&client, &config.model, &registry, &mut state.messages, config.max_turns).await`
   (`main.rs:983-990` is the exact call shape). Initialize `messages` with
   `Message::text("system", &system_prompt())` plus the user row, as the CLI does
   (`main.rs:975-978`).
6. **Emit the frames from that task (new `GatewayEventSink`).** Implement `agent_loop::EventSink`
   (`agent_loop.rs:63-119`) to record phase events into a bounded channel consumed by the connection
   writer, and additionally wrap the final `final_answer` (`agent_loop.rs:3019-3026`) into the
   `message.start` → one `message.delta` → `message.complete` sequence. The delta is a single chunk
   until a token-streaming seam exists (§6.4). Stamp each frame exactly as
   `gateway/session_events.py:75-91`: `params.type`, `params.session_id` (the UI sid, or the handler
   drops it — `createGatewayEventHandler.ts:1186-1188`), `params.payload`, `seq` (monotonic per
   session), `replay_epoch` (constant string per process), `authority_epoch`,
   `execution_generation`, `admission_id`. Payload shapes: `events.py:135-178` and generated TS
   `:5941-5990`.
7. **Settle the receipt.** On success set `status:"terminal"`, `outcome:"completed"` and attach the
   final text/usage to the stored receipt; on task error set `outcome:"error"` (or `"interrupted"`).
   Answer `prompt.receipt {session_id, admission_id}` from that map (`canonical.py:45-60`,
   `session_controls.py:911-920`). Clear `running` only after `message.complete` is queued, so a
   following `session.activate` cannot report `running:false` while the final frame is still in
   flight.
8. **Keep the Phase-1 stubs for everything else.** `runtime.describe`, `session.create`,
   `session.activate {omit_messages:true}` etc. remain as specified in §3–§5 of this doc;
   `session.activate` must now read `running` from `SessionState` instead of a constant. Never let
   the contract-catalog `prompt_submit` stub (`rpc_dispatch.rs:1931-1934`) shadow the live handler.
9. **Verify against the shipped tests, not a hand-rolled client.** Point `HERMES_TUI_GATEWAY_URL` at
   the Rust listener and require: receipt matching passes (`submissionCore.ts:224-229`,
   `canonicalGateway.test.ts:20-23`, `busyQueueAdmission.test.tsx:45-47`); one
   `message.start`/`delta`/`complete` triple with the correct `session_id`; UI returns to
   `status: ready` after completion; no "delivery unconfirmed" or request timeouts.

### 6.4 Honest blockers (why "one turn" is still bounded)

1. **Profile scope binding is not ported.** The Rust `secret_scope` and `runtime_scope` modules are
   *pure decision* ports with no context binding: they explicitly do no env/file/contextvar work and
   leave hydration and the mutating context managers to Python
   (`rust/hermes_backend/src/secret_scope.rs:1-37`, `runtime_scope.rs:1-45`). `Config::from_env`
   reads launch-process env once (`config.rs:29-70`), and `ServeGateway` has no profile selector
   (`main.rs:318-326`). A gateway serving a second profile must bind that profile's home + secret
   scope + terminal scope *before* credential/config reads (`tui_gateway/AGENTS.md` § Profile scope);
   a Rust listener that just uses launch env is a silent default-profile credential leak. This is a
   real cross-profile boundary, not a cosmetic gap.
2. **Session persistence is JSON, not `state.db`.** `SessionStore` writes `{id, created_at,
   messages}` to `<dir>/<id>.json` (`rust/hermes_backend/src/session.rs:1-4`, `:14-49`). The TUI
   client's completion path explicitly reconciles against `state.db` for interrupted partials
   (`createGatewayEventHandler.ts:1839-1843`) and `canonicalResult` expects stored rows with
   `content`/`row_id`/`stored_session_id` (`gateway-canonical.ts:91-109`). Rust `hermes_persistence`
   does define `session_admissions` and its indexes (`rust/hermes_persistence/src/schema_sql.rs:152-178`),
   but `gateway_server.rs` does not open that store. Until it does, reconnect/resume, replay and a
   durable receipt ledger cannot be honest — an in-memory `HashMap` is acceptable only for a single
   process-lifetime demo and must be labelled as such.
3. **Cancellation / interrupt has no seam.** Canonical `prompt.cancel` and `prompt.resolve_unknown`
   exist (`tui_gateway/contracts/canonical.py:63-80`; handler
   `gateway/session_controls.py:926-947`), but `run_with_recovery` is a plain `for _ in 0..max_turns`
   loop with no cancellation token (`agent_loop.rs:2820-2949`) and Rust has no `running` flag / turn
   handle equivalent to Python's `_run_thread` + `_turn_cancel_requested`
   (`tui_gateway/methods_prompt.py:1002-1009`, `:710-719`). A Phase-2 gateway should refuse cancel
   rather than pretend: `-32601` is honest, `{"status":"terminal","outcome":"cancelled"}` without an
   abort is not.
4. **No token-level streaming.** `ChatClient::complete` returns the whole `ChatResponse`
   (`agent_loop.rs:28-37`; `llm.rs:138-168`) and `hermes_providers::Transport::chat` is a unary call.
   The `turn_id`/`segment`/`offset` stamping in `tui_gateway/stream_segments.py:64-68` is Python-only.
   The minimal plan therefore emits one `message.delta` with the final text; true incremental
   streaming needs a new streaming `ChatClient` variant plus an SSE-capable transport, i.e. a new
   core seam, not a flag.
5. **Tool execution is not wired to the gateway.** `Registry::builtin` installs no executors and
   terminal/browser/vision/delegate side effects fail with typed errors until a sink is injected
   (`tools.rs:8189-8204`); the deterministic `builtin_with_sink` exists for parity tests
   (`:8211-8223`). `Registry::call` is synchronous (`:8327`) so it must be off the frame loop. More
   fundamentally, the live listener has no server→client request transport: it only answers
   client requests and writes one response frame (`gateway_server.rs:114-148`), while approval /
   clarify / sudo / secret are `srq-<n>` requests the client must settle
   (`tui_gateway/AGENTS.md` Transport section; `json-rpc-channel.ts:396-425`). Per §4, keep the first
   turn tool-free (`tools: []`) or never send a question you cannot settle.
6. **Boot surface is still incomplete.** `runtime.describe` and `session.create` are not in the seven
   method boot table (`gateway_transport.rs:906-915`); they remain Phase-1 stubs in this document's
   §3.1–§3.2 and must be correct before `prompt.submit` is even reachable, because a wrong
   `session.create.sources` makes every session fail client-side (`gateway-canonical.ts:42-60`).
   Event `seq`/`replay_epoch` replay is likewise not implemented: per §4, refuse
   `session.resume`/`session.events.since` rather than fabricate history.
