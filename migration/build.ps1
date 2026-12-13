# Rebuild the Rust extension and run the dual-run parity gate.
#
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File migration\build.ps1
#
# Uses a dedicated cargo target dir so it never fights another workspace's
# build lock (e.g. a `cargo check` running in a different checkout).

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$rustDir = Join-Path $repo 'rust'
$targetDir = Join-Path $rustDir 'target-hermes'
$nativeDir = Join-Path $PSScriptRoot '_native'

$env:CARGO_TARGET_DIR = $targetDir
# Memory-pressure mitigation (COMPLETION_EXECUTION_PLAN §3.1): parallel rustc
# jobs OOM on the 6 GB dev box — cap build parallelism and drop incremental.
$env:CARGO_BUILD_JOBS = '2'
$env:CARGO_INCREMENTAL = '0'

Write-Host '[1/3] cargo gates (fmt, clippy, deny, test, builds)' -ForegroundColor Cyan
Push-Location $rustDir
try {
    # `cargo fmt --all` on one Windows invocation can exceed the OS command-line
    # length limit on this multi-crate workspace (os error 206). Format each
    # workspace member separately; identical coverage, smaller argv per call.
    $fmtPackages = (cargo metadata --no-deps --format-version 1 | ConvertFrom-Json).packages.name
    foreach ($fmtPkg in $fmtPackages) {
        cargo fmt -p $fmtPkg -- --check
        if ($LASTEXITCODE -ne 0) { throw "cargo fmt --check failed ($fmtPkg)" }
    }
    cargo clippy --workspace --all-targets -- -D warnings
    if ($LASTEXITCODE -ne 0) { throw 'cargo clippy failed' }
    # NOTE: no 2>&1 — PowerShell would treat cargo's stderr warnings as
    # terminating errors under $ErrorActionPreference='Stop'.
    cargo deny check
    if ($LASTEXITCODE -ne 0) { throw 'cargo deny check failed' }
    cargo test --workspace --all-targets
    if ($LASTEXITCODE -ne 0) { throw 'cargo test failed' }
    cargo build -p hermes_py --release
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
    cargo build -p hermes_backend --release
    if ($LASTEXITCODE -ne 0) { throw 'backend build failed' }
    cargo build -p hermes_persistence --release
    if ($LASTEXITCODE -ne 0) { throw 'persistence build failed' }
} finally {
    Pop-Location
}

Write-Host '[2/3] publishing hermes_rs.pyd' -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $nativeDir | Out-Null
Copy-Item (Join-Path $targetDir 'release\hermes_rs.dll') (Join-Path $nativeDir 'hermes_rs.pyd') -Force

Write-Host '[3/3] dual-run parity tests' -ForegroundColor Cyan
. (Join-Path $repo 'activate.ps1')
$testPy = (Get-ChildItem -Path 'C:\Users\PREM KUMAR\AppData\Local\hermes\installs' -Filter 'python.exe' -Recurse -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -like '*test-environment*' } | Select-Object -First 1).FullName
if (-not $testPy) { throw 'test-environment python (with pytest) not found' }
$env:PYTHONPATH = $repo
& $testPy -m pytest $PSScriptRoot -q --no-header
if ($LASTEXITCODE -ne 0) { throw 'parity/flip tests failed' }

Write-Host 'BUILD + PARITY OK' -ForegroundColor Green
