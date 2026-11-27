#Requires -Version 5.1
<#
.SYNOPSIS
  Phase-1 Windows launcher: Rust gateway + fake OpenAI-compatible SSE endpoint + real Hermes Desktop.

.DESCRIPTION
  Starts three detached children in this order:

    1. rust\target-hermes\debug\hermes_backend.exe serve-gateway --host 127.0.0.1 --port 8792
       (the exact subcommand/flags exposed by the current binary: `--help` lists only
        --config-path, --host, --port, --ticket-required).
    2. A stdlib-only Python fake LLM on 127.0.0.1:8791. GET /v1/models and
       POST /v1/chat/completions; stream:true returns SSE `data:` chunks + [DONE].
    3. The packaged Hermes Desktop (release\win-unpacked\Hermes.exe), with
       HERMES_DESKTOP_REMOTE_URL + _TOKEN so Electron dials the Rust gateway instead of
       spawning its local Python `hermes serve` backend.

  HONEST SCOPE / TODO(Phase-1):
    * The Rust listener has NO --llm-base-url flag today, so the fake LLM is started and
      its URL is exported, but NO Rust -> fake-LLM route is claimed. Wiring it is TODO(Phase-1).
    * Desktop token mode dials ws://host/api/ws?token=... (electron/connection-config.ts:91-97);
      the Rust listener gates on ?ticket= when --ticket-required is passed. No ticket
      minter exists for this path. Revising either side is TODO(Phase-1).
    * Gaps G1-G10 in website/docs/developer-guide/rust-desktop-wiring.md still apply:
      no discovery/control socket, no REST /api/*, no session.resume, no gateway.ping.
      Expect a boot/transport probe, NOT a usable chat turn.

  All secrets are placeholders. No real key, token or ticket is accepted or stored.

  Usage:
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File migration\run_desktop_rust.ps1
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File migration\run_desktop_rust.ps1 -Detach
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File migration\run_desktop_rust.ps1 -Stop
#>
[CmdletBinding()]
param(
    [int]    $LlmPort     = 8791,
    [int]    $GatewayPort = 8792,
    [string] $Ticket      = 'placeholder-not-a-real-ticket',
    [string] $Token       = 'placeholder-not-a-real-token',
    [string] $DesktopExe  = '',
    [string] $WorkDir     = '',
    [switch] $Detach,
    [switch] $Stop,
    [switch] $InternalOrchestrator
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Write-Step([string] $message) {
    Write-Host "`n=== $message ===" -ForegroundColor Cyan
}

$repo = Split-Path -Parent $PSScriptRoot
if (-not $WorkDir) {
    $WorkDir = Join-Path ([System.IO.Path]::GetTempPath()) 'hermes-desktop-rust-phase1'
}
$work = [System.IO.Path]::GetFullPath($WorkDir)
New-Item -ItemType Directory -Force -Path $work | Out-Null
$pidFile = Join-Path $work 'pids.txt'
$orchLog = Join-Path $work 'orchestrator.log'

function Save-Pids {
    param([string] $label, [int] $id)
    $line = "$label=$id"
    if (Test-Path $pidFile) {
        $lines = @(Get-Content $pidFile | Where-Object { $_ -and ($_ -split '=')[0] -ne $label })
    } else {
        $lines = @()
    }
    $lines += $line
    Set-Content -Path $pidFile -Value $lines -Encoding ASCII
}

function Stop-Tree([int] $id) {
    if ($id -le 0) { return }
    # /T kills Electron's renderer/GPU descendants too; /F does not ask nicely.
    # taskkill writes "not found" to stderr for an already-dead PID; in PowerShell
    # 5.1 that is an ErrorRecord, so lower the preference for this call only.
    $prior = $ErrorActionPreference
    try {
        $ErrorActionPreference = 'Continue'
        & taskkill.exe /PID $id /T /F 2>&1 | Out-Null
    } catch {
        # already gone
    } finally {
        $ErrorActionPreference = $prior
    }
}

function Stop-All {
    if (-not (Test-Path $pidFile)) {
        Write-Host "No pid file at $pidFile; nothing to stop."
        return
    }
    foreach ($line in Get-Content $pidFile) {
        if (-not $line) { continue }
        if ($line -match '^([^=]+)=(\d+)$') {
            $label = $Matches[1]
            $id = [int] $Matches[2]
            Write-Host "  stopping $label (pid $id)"
            Stop-Tree $id
        }
    }
    Remove-Item $pidFile -Force -ErrorAction SilentlyContinue
}

if ($Stop) {
    Stop-All
    return
}

if ($Detach -and -not $InternalOrchestrator) {
    $self = Join-Path $PSScriptRoot 'run_desktop_rust.ps1'
    $inner = @('-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass',
               '-File', "`"$self`"", '-InternalOrchestrator',
               '-LlmPort', "$LlmPort", '-GatewayPort', "$GatewayPort",
               '-Ticket', "`"$Ticket`"", '-Token', "`"$Token`"",
               '-WorkDir', "`"$work`"")
    if ($DesktopExe) { $inner += @('-DesktopExe', "`"$DesktopExe`"") }
    $orchestrator = Start-Process -FilePath 'powershell.exe' -ArgumentList $inner `
        -PassThru -WindowStyle Hidden -RedirectStandardOutput $orchLog `
        -RedirectStandardError (Join-Path $work 'orchestrator.err.log')
    Save-Pids 'orchestrator' $orchestrator.Id
    Write-Host "Detached orchestrator pid $($orchestrator.Id). Logs: $work"
    Write-Host "Stop everything: powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$self`" -Stop -WorkDir `"$work`""
    return
}

function Wait-Port([int] $port, [int] $tries = 80) {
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

$children = New-Object 'System.Collections.Generic.List[object]'
$savedEnv = @{
    HERMES_DESKTOP_REMOTE_URL   = $env:HERMES_DESKTOP_REMOTE_URL
    HERMES_DESKTOP_REMOTE_TOKEN = $env:HERMES_DESKTOP_REMOTE_TOKEN
    HERMES_DESKTOP_IGNORE_EXISTING = $env:HERMES_DESKTOP_IGNORE_EXISTING
    HERMES_DESKTOP_USER_DATA_DIR = $env:HERMES_DESKTOP_USER_DATA_DIR
    HERMES_DESKTOP_APP_NAME     = $env:HERMES_DESKTOP_APP_NAME
    HERMES_DESKTOP_SKIP_QUIT_CONFIRM = $env:HERMES_DESKTOP_SKIP_QUIT_CONFIRM
    HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION = $env:HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION
    HERMES_HOME                 = $env:HERMES_HOME
    OPENAI_API_KEY              = $env:OPENAI_API_KEY
    HERMES_BASE_URL             = $env:HERMES_BASE_URL
}

try {
    # ------------------------------------------------------------------ step 0
    Write-Step 'STEP 0/4 - resolve the fake-LLM Python'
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
            Write-Host '  test-environment Python not found; using python from PATH.' -ForegroundColor Yellow
        } else {
            throw 'No Python found. Set HERMES_TEST_PYTHON (see migration/build.ps1:49-51).'
        }
    }
    Write-Host "  python = $testPy"

    # ------------------------------------------------------------------ step 1
    Write-Step 'STEP 1/4 - start the fake OpenAI-compatible SSE endpoint'
    $fakePySource = @'
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1])
MODEL = "gpt-4o-mini"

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
                {"id": MODEL, "object": "model", "owned_by": "fake"}]})
        else:
            # Deliberately NOT a gateway: the fake LLM never serves /api/ws.
            self._json({"error": "not found"}, 404)

    def do_POST(self):
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length)
        try:
            req = json.loads(raw or b"{}")
        except Exception:
            self._json({"error": "bad json"}, 400)
            return
        model = req.get("model", MODEL)
        sys.stderr.write("[fake-llm] POST /v1/chat/completions model=%s stream=%s\n"
                         % (model, bool(req.get("stream"))))
        if req.get("stream"):
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.send_header("Connection", "close")
            self.end_headers()
            cid = "chatcmpl-fake-sse"
            first = {"id": cid, "object": "chat.completion.chunk", "model": model,
                     "choices": [{"index": 0, "delta": {"role": "assistant"},
                                  "finish_reason": None}]}
            self.wfile.write(("data: " + json.dumps(first) + "\n\n").encode("utf-8"))
            self.wfile.flush()
            for piece in ("Hello ", "from ", "the ", "fake ", "SSE ", "endpoint."):
                chunk = {"id": cid, "object": "chat.completion.chunk", "model": model,
                         "choices": [{"index": 0, "delta": {"content": piece},
                                      "finish_reason": None}]}
                self.wfile.write(("data: " + json.dumps(chunk) + "\n\n").encode("utf-8"))
                self.wfile.flush()
            last = {"id": cid, "object": "chat.completion.chunk", "model": model,
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}
            self.wfile.write(("data: " + json.dumps(last) + "\n\n").encode("utf-8"))
            self.wfile.write(b"data: [DONE]\n\n")
            self.wfile.flush()
            self.close_connection = True
            return
        self._json({
            "id": "chatcmpl-fake",
            "object": "chat.completion",
            "model": model,
            "choices": [{"index": 0,
                         "message": {"role": "assistant", "content": "Hello from the fake LLM"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 5, "total_tokens": 6},
        })

ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
'@
    $fakePy = Join-Path $work 'fake_openai_sse_server.py'
    Set-Content -Path $fakePy -Value $fakePySource -Encoding UTF8
    $llmOut = Join-Path $work 'fake-llm.out.log'
    $llmErr = Join-Path $work 'fake-llm.err.log'
    $llmProc = Start-Process -FilePath $testPy `
        -ArgumentList @('-u', "`"$fakePy`"", "$LlmPort") `
        -PassThru -WindowStyle Hidden `
        -RedirectStandardOutput $llmOut -RedirectStandardError $llmErr
    $children.Add(@{ label = 'fake-llm'; proc = $llmProc })
    Save-Pids 'fake-llm' $llmProc.Id
    if (-not (Wait-Port $LlmPort)) {
        Get-Content $llmErr -ErrorAction SilentlyContinue
        throw "Fake LLM did not bind 127.0.0.1:$LlmPort"
    }
    Write-Host "  fake LLM ready at http://127.0.0.1:$LlmPort/v1 (PID $($llmProc.Id))"

    # The gateway reads OPENAI_API_KEY / HERMES_BASE_URL at startup (Config::from_env).
    # These MUST be set before it is spawned, not in STEP 3 below.
    $env:OPENAI_API_KEY = 'placeholder-not-a-real-key'
    $env:HERMES_BASE_URL = "http://127.0.0.1:$LlmPort/v1"
    $env:HERMES_HOME = Join-Path $work 'hermes-home'

    # ------------------------------------------------------------------ step 2
    Write-Step 'STEP 2/4 - start the Rust gateway'
    $bin = Join-Path $repo 'rust\target-hermes\debug\hermes_backend.exe'
    if (-not (Test-Path $bin)) {
        throw "Backend binary missing: $bin`nBuild it with: cargo build -p hermes_backend (CARGO_TARGET_DIR=rust\target-hermes); see migration/build.ps1."
    }
    $gwArgs = @('serve-gateway', '--host', '127.0.0.1', '--port', "$GatewayPort")
    # TODO(Phase-1): no --llm-base-url / --ticket flag exists in `serve-gateway --help`.
    # Do NOT invent one. When the Rust side gains an LLM route flag, add it here;
    # until then the fake endpoint above is only a placeholder target.
    $gwOut = Join-Path $work 'rust-gateway.out.log'
    $gwErr = Join-Path $work 'rust-gateway.err.log'
    Write-Host "  command: $bin $($gwArgs -join ' ')"
    $gwProc = Start-Process -FilePath $bin -ArgumentList $gwArgs `
        -PassThru -WindowStyle Hidden `
        -RedirectStandardOutput $gwOut -RedirectStandardError $gwErr
    $children.Add(@{ label = 'rust-gateway'; proc = $gwProc })
    Save-Pids 'rust-gateway' $gwProc.Id
    Start-Sleep -Milliseconds 800
    if ($gwProc.HasExited -or -not (Wait-Port $GatewayPort)) {
        Write-Host '  Last gateway stderr lines:' -ForegroundColor Yellow
        Get-Content $gwErr -ErrorAction SilentlyContinue | Select-Object -Last 20
        throw "Rust gateway did not bind 127.0.0.1:$GatewayPort. Is another process holding the port?"
    }
    Write-Host "  gateway ready at ws://127.0.0.1:$GatewayPort/api/ws (PID $($gwProc.Id))"

    # ------------------------------------------------------------------ step 3
    Write-Step 'STEP 3/4 - launch Hermes Desktop against the Rust gateway'
    if (-not $DesktopExe) {
        $DesktopExe = Join-Path $repo 'apps\desktop\release\win-unpacked\Hermes.exe'
    }
    if (-not (Test-Path $DesktopExe)) {
        throw "Desktop app not found: $DesktopExe`nPre-build it first:  hermes desktop --build-only  (or: pnpm --dir apps/desktop run build; pnpm --dir apps/desktop run builder --dir --publish never)"
    }

    # Verified Desktop env seam (electron/desktop-remote-route.ts:121-134):
    # URL + TOKEN together force the global/primary remote route. Both are required.
    $env:HERMES_DESKTOP_REMOTE_URL   = "http://127.0.0.1:$GatewayPort"
    $env:HERMES_DESKTOP_REMOTE_TOKEN = $Token
    # Keep the app off its local Python backend and off the user's real state.
    $env:HERMES_DESKTOP_IGNORE_EXISTING = '1'
    $env:HERMES_DESKTOP_USER_DATA_DIR   = Join-Path $work 'electron-user-data'
    $env:HERMES_DESKTOP_APP_NAME        = 'HermesRustPhase1'
    $env:HERMES_DESKTOP_SKIP_QUIT_CONFIRM = '1'
    $env:HERMES_DESKTOP_SKIP_PROTOCOL_REGISTRATION = '1'
    $env:HERMES_HOME                    = Join-Path $work 'hermes-home'
    $env:OPENAI_API_KEY                 = 'placeholder-not-a-real-key'
    # TODO(Phase-1): the Rust listener does not read HERMES_BASE_URL yet; this is
    # inherited by children only, not proof of a model route.
    $env:HERMES_BASE_URL                = "http://127.0.0.1:$LlmPort/v1"
    # TODO(Phase-1): no dedicated Rust-gateway override exists in Electron today
    # (proposed in rust-desktop-wiring.md phase 0). Do not set an invented flag.
    # TODO(Phase-1): $Ticket is unused: Desktop token mode sends ?token=..., not
    # ?ticket=..., and --ticket-required is deliberately NOT passed here.

    $deskOut = Join-Path $work 'desktop.out.log'
    $deskErr = Join-Path $work 'desktop.err.log'
    Write-Host "  HERMES_DESKTOP_REMOTE_URL=$env:HERMES_DESKTOP_REMOTE_URL"
    $deskProc = Start-Process -FilePath $DesktopExe -WorkingDirectory (Split-Path -Parent $DesktopExe) `
        -PassThru -WindowStyle Hidden `
        -RedirectStandardOutput $deskOut -RedirectStandardError $deskErr
    $children.Add(@{ label = 'desktop'; proc = $deskProc })
    Save-Pids 'desktop' $deskProc.Id
    Write-Host "  Desktop started (PID $($deskProc.Id))."

    # ------------------------------------------------------------------ step 4
    Write-Step 'STEP 4/4 - waiting for the Desktop process to exit'
    try { Wait-Process -Id $deskProc.Id -ErrorAction Stop } catch { }
} finally {
    Write-Step 'CLEANUP - stopping children and restoring env'
    foreach ($entry in $children) {
        $p = $entry.proc
        try {
            if ($p -and -not $p.HasExited) {
                Stop-Tree $p.Id
                Write-Host "  stopped $($entry.label) (pid $($p.Id))"
            }
        } catch {
            Write-Warning "Could not stop $($entry.label) (pid $($p.Id)): $($_.Exception.Message)"
        }
    }
    foreach ($key in $savedEnv.Keys) {
        if ($null -eq $savedEnv[$key]) { Remove-Item "env:$key" -ErrorAction SilentlyContinue }
        else { Set-Item "env:$key" -Value $savedEnv[$key] }
    }
    Remove-Item $pidFile -Force -ErrorAction SilentlyContinue
    Write-Host "Logs: $work"
}
