#Requires -Version 5.1
<#
.SYNOPSIS
  Phase-1 smoke harness: real Ink TUI -> Rust gateway -> fake OpenAI-compatible LLM.

.DESCRIPTION
  Steps (each echoed): build hermes_backend, start a stdlib-only fake OpenAI server,
  start the Rust gateway on a loopback port, then launch ui-tui's built entry.js with
  HERMES_TUI_GATEWAY_URL=ws://127.0.0.1:<port>/api/ws?ticket=<placeholder>.

  The Python source for the fake LLM is INLINE below (written to a temp file at runtime,
  so there is no extra source file in the repo). All children are killed in `finally`.

  NO REAL SECRETS: the API key and ticket are literals named "placeholder".

  HONEST SCOPE: `hermes_backend serve-gateway --port N` DOES NOT EXIST YET. Today the
  Rust `serve` command is a status-only probe (`rust/hermes_backend/src/main.rs:62`,
  `rust/hermes_backend/src/cli.rs:1-40`). See the TODO at step 3. Until that subcommand
  is implemented this harness verifies the wiring up to the gateway launch, not a turn.

  Usage:
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File migration\run_rust_gateway_smoke.ps1
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File migration\run_rust_gateway_smoke.ps1 -SkipBuild -GatewayPort 8792

  Why the real TUI can be launched this way: `ui-tui/src/gatewayClient.ts:14-30` feeds
  process.env.HERMES_TUI_GATEWAY_URL into the shared client's `attachUrl`, and
  `apps/shared/src/node/gateway-client.ts:768-789` prefers that explicit URL over the
  normal `gateway_bootstrap.py` local-gateway path. In explicit-URL mode the client dials
  with NO subprotocols (`gateway-client.ts:634-651`, `:783`), so the ticket must live in
  the URL query string, as assembled here.
#>
[CmdletBinding()]
param(
    [int]    $LlmPort     = 8791,
    [int]    $GatewayPort = 8792,
    [string] $Ticket      = 'smoke-ticket-placeholder',   # placeholder only, never a real secret
    [switch] $SkipBuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Write-Step([string] $message) {
    Write-Host "`n=== $message ===" -ForegroundColor Cyan
}

$repo     = Split-Path -Parent $PSScriptRoot
$rustDir  = Join-Path $repo 'rust'
$targetDir = Join-Path $rustDir 'target-hermes'
$exeSuffix = if ($env:OS -eq 'Windows_NT') { '.exe' } else { '' }
$workDir  = Join-Path ([System.IO.Path]::GetTempPath()) 'hermes-rust-gateway-smoke'
New-Item -ItemType Directory -Force -Path $workDir | Out-Null

$children = New-Object 'System.Collections.Generic.List[System.Diagnostics.Process]'
$savedEnv = @{
    HERMES_TUI_GATEWAY_URL = $env:HERMES_TUI_GATEWAY_URL
    OPENAI_API_KEY         = $env:OPENAI_API_KEY
    HERMES_BASE_URL        = $env:HERMES_BASE_URL
}

function Wait-Port([int] $port, [int] $tries = 60) {
    for ($i = 0; $i -lt $tries; $i++) {
        $client = New-Object System.Net.Sockets.TcpClient
        try {
            $handle = $client.BeginConnect('127.0.0.1', $port, $null, $null)
            if ($handle.AsyncWaitHandle.WaitOne(250) -and $client.Connected) { return $true }
        } catch {
            # port not up yet
        } finally {
            $client.Close()
        }
        Start-Sleep -Milliseconds 250
    }
    return $false
}

try {
    # ---------------------------------------------------------------- step 0
    Write-Step 'STEP 0/5 - resolve the pinned test Python (fallback: python on PATH)'
    # Discovery mirrors migration/build.ps1:49-51 (search installs/*test-environment*/python.exe).
    # Override with $env:HERMES_TEST_PYTHON if your checkout keeps it elsewhere.
    $testPy = $env:HERMES_TEST_PYTHON
    if (-not $testPy) {
        $installsRoot = Join-Path $env:LOCALAPPDATA 'hermes\installs'
        if (Test-Path $installsRoot) {
            $found = Get-ChildItem -Path $installsRoot -Filter 'python.exe' -Recurse -ErrorAction SilentlyContinue |
                Where-Object { $_.FullName -like '*test-environment*' } |
                Select-Object -First 1
            if ($found) { $testPy = $found.FullName }
        }
    }
    if (-not $testPy) {
        $onPath = Get-Command python -ErrorAction SilentlyContinue
        if ($onPath) {
            $testPy = $onPath.Source
            Write-Host '  Pinned test-environment Python not found; using python from PATH.' -ForegroundColor Yellow
        } else {
            throw 'No Python found. Set HERMES_TEST_PYTHON to a Python 3 executable (see migration/build.ps1:49-51).'
        }
    }
    Write-Host "  python = $testPy"

    # ---------------------------------------------------------------- step 1
    Write-Step 'STEP 1/5 - build the Rust backend binary'
    # migration/build.ps1:14-18 caps parallel rustc jobs on the 6 GB dev box.
    $env:CARGO_TARGET_DIR   = $targetDir
    $env:CARGO_BUILD_JOBS   = '2'
    $env:CARGO_INCREMENTAL  = '0'
    if (-not $SkipBuild) {
        Push-Location $rustDir
        try {
            & cargo build -p hermes_backend --release   # migration/build.ps1:35
            if ($LASTEXITCODE -ne 0) { throw 'cargo build -p hermes_backend --release failed' }
        } finally {
            Pop-Location
        }
    } else {
        Write-Host '  -SkipBuild set; reusing the existing release binary.' -ForegroundColor Yellow
    }
    $bin = Join-Path $targetDir "release\hermes_backend$exeSuffix"
    if (-not (Test-Path $bin)) { throw "Backend binary not found: $bin" }
    Write-Host "  binary = $bin"

    # ---------------------------------------------------------------- step 2
    Write-Step 'STEP 2/5 - start the inline fake OpenAI-compatible LLM server'
    # Inline Python (stdlib only). Mirrors the fake server used for the verified live
    # turn recorded in RUST_MIGRATION_PLAN.md:496. It serves /v1/models and
    # POST /v1/chat/completions. It deliberately does NOT serve /api/ws:
    # website/docs/user-guide/tui.md:302 (an OpenAI API server never exposes TUI RPC).
    $fakePySource = @'
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1])

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        sys.stderr.write("[fake-llm] " + (fmt % args) + "\n")

    def _json(self, obj, code=200):
        body = json.dumps(obj).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        if self.path.startswith("/v1/models"):
            self._json({"object": "list", "data": [
                {"id": "gpt-4o-mini", "object": "model", "owned_by": "fake"}]})
        else:
            self._json({"error": "not found"}, 404)

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length)
        try:
            request = json.loads(raw or b"{}")
        except Exception:
            self._json({"error": "bad json"}, 400)
            return
        model = request.get("model", "gpt-4o-mini")
        sys.stderr.write("[fake-llm] PATH /v1/chat/completions MODEL %s\n" % model)
        self._json({
            "id": "chatcmpl-fake",
            "object": "chat.completion",
            "model": model,
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "Hello from the fake LLM"},
                "finish_reason": "stop",
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 5, "total_tokens": 6},
        })

ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
'@
    $fakePy = Join-Path $workDir 'fake_openai_server.py'
    Set-Content -Path $fakePy -Value $fakePySource -Encoding UTF8

    $llmOut = Join-Path $workDir 'fake-llm.out.log'
    $llmErr = Join-Path $workDir 'fake-llm.err.log'
    $llmProc = Start-Process -FilePath $testPy `
        -ArgumentList @('-u', $fakePy, "$LlmPort") `
        -PassThru -WindowStyle Hidden `
        -RedirectStandardOutput $llmOut -RedirectStandardError $llmErr
    $children.Add($llmProc)
    if (-not (Wait-Port $LlmPort)) {
        Get-Content $llmErr -ErrorAction SilentlyContinue
        throw "Fake LLM did not bind 127.0.0.1:$LlmPort"
    }
    Write-Host "  fake LLM ready at http://127.0.0.1:$LlmPort/v1 (PID $($llmProc.Id))"

    # ---------------------------------------------------------------- step 3
    Write-Step 'STEP 3/5 - start the Rust gateway'
    # ============================================================== TODO(Phase-1 F7) ===
    # `serve-gateway --port N` is NOT IMPLEMENTED YET. The current binary only has the
    # status-only `serve` subcommand (rust/hermes_backend/src/main.rs:62), and its CLI
    # dispatcher reports unimplemented commands honestly (rust/hermes_backend/src/cli.rs:1-40).
    #
    # When implementing it, the listener MUST:
    #   * bind 127.0.0.1:<port> and accept WebSocket GET /api/ws;
    #   * read the ticket from the URL query (?ticket=...) — explicit-URL mode sends NO
    #     subprotocols (apps/shared/src/node/gateway-client.ts:634-651, :783), unlike the
    #     local grant path which uses `hermes-gateway-ticket.<ticket>` as a subprotocol
    #     (hermes_cli/gateway_client.py:16, :39-45; ui-tui/scripts/gateway_bootstrap.py:62);
    #   * speak newline-delimited JSON-RPC frames (tui_gateway/entry.py:387-421 for the
    #     stdio equivalent) and serve read-only methods from
    #     rust/hermes_contracts/src/rpc_dispatch.rs (260 read-only handlers per plan),
    #     e.g. config.get / session.list / tools.list / ping;
    #   * optionally emit a `gateway.ready` event whose payload carries
    #     session_authority:true to opt into canonical wire negotiation
    #     (apps/shared/src/node/gateway-client.ts:212-218, :262-281).
    #   * point its model route at --llm-base-url (the fake server above).
    # ====================================================================================
    $gwArgs = @(
        'serve-gateway', '--port', "$GatewayPort",
        '--llm-base-url', "http://127.0.0.1:$LlmPort/v1",
        '--ticket', $Ticket
    )
    $gwOut = Join-Path $workDir 'rust-gateway.out.log'
    $gwErr = Join-Path $workDir 'rust-gateway.err.log'
    Write-Host "  command: $bin $($gwArgs -join ' ')"
    $gwProc = Start-Process -FilePath $bin -ArgumentList $gwArgs `
        -PassThru -WindowStyle Hidden `
        -RedirectStandardOutput $gwOut -RedirectStandardError $gwErr
    $children.Add($gwProc)
    if (-not (Wait-Port $GatewayPort)) {
        Write-Host '  Last gateway stderr lines:' -ForegroundColor Yellow
        Get-Content $gwErr -ErrorAction SilentlyContinue | Select-Object -Last 20
        throw "Rust gateway did not bind 127.0.0.1:$GatewayPort (see TODO at step 3)."
    }
    Write-Host "  gateway ready at ws://127.0.0.1:$GatewayPort/api/ws (PID $($gwProc.Id))"

    # ---------------------------------------------------------------- step 4
    Write-Step 'STEP 4/5 - launch the real Ink TUI in explicit-attach mode'
    $env:HERMES_TUI_GATEWAY_URL = "ws://127.0.0.1:$GatewayPort/api/ws?ticket=$Ticket"
    $env:OPENAI_API_KEY         = 'placeholder-not-a-real-key'
    $env:HERMES_BASE_URL        = "http://127.0.0.1:$LlmPort/v1"
    Write-Host "  HERMES_TUI_GATEWAY_URL=$env:HERMES_TUI_GATEWAY_URL"

    $entry = Join-Path $repo 'ui-tui\dist\entry.js'
    if (-not (Test-Path $entry)) {
        throw "TUI bundle missing: $entry`nBuild it first:  cd ui-tui; pnpm install --frozen-lockfile; pnpm run build`n(ui-tui/package.json:12 defines the build script; packaging path in hermes_cli/main_tui_launch.py:170-179)."
    }
    $node = (Get-Command node -ErrorAction SilentlyContinue).Source
    if (-not $node) { throw 'node not on PATH. Install Node.js (see hermes_cli/main_tui_launch.py:122-137).' }
    # The production launcher runs [node, --expose-gc, <tui-dir>/dist/entry.js]
    # (hermes_cli/main_tui_launch.py:168, :172, :179, :215).
    $tuiProc = Start-Process -FilePath $node -ArgumentList @('--expose-gc', $entry) `
        -WorkingDirectory (Join-Path $repo 'ui-tui') -PassThru
    $children.Add($tuiProc)
    Write-Host "  TUI started (PID $($tuiProc.Id)). Close it (or Ctrl+C here) to end the smoke test."
    Write-Step 'STEP 5/5 - waiting for the TUI to exit'
    Wait-Process -Id $tuiProc.Id -ErrorAction SilentlyContinue

} finally {
    Write-Step 'CLEANUP - stopping child processes and restoring env'
    foreach ($proc in $children) {
        if ($null -eq $proc) { continue }
        try {
            if (-not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -ErrorAction Stop }
        } catch {
            Write-Warning "Could not stop PID $($proc.Id): $($_.Exception.Message)"
        }
    }
    foreach ($key in $savedEnv.Keys) {
        if ($null -eq $savedEnv[$key]) { Remove-Item "env:$key" -ErrorAction SilentlyContinue }
        else { Set-Item "env:$key" -Value $savedEnv[$key] }
    }
    Write-Host "Logs and inline fake server: $workDir"
}
