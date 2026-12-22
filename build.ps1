# Build installer. Uses portable toolchain at ../all-in-ai/.toolchain (or .toolchain)
# when present; otherwise falls back to cargo/npm on PATH.
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$toolchain = Join-Path (Split-Path -Parent $root) 'all-in-ai\.toolchain'
if (-not (Test-Path $toolchain)) { $toolchain = Join-Path $root '.toolchain' }

if (Test-Path (Join-Path $toolchain 'cargo\bin')) {
    $env:RUSTUP_HOME = Join-Path $toolchain 'rustup'
    $env:CARGO_HOME = Join-Path $toolchain 'cargo'
    $env:PATH = @(
        (Join-Path $toolchain 'cargo\bin'),
        (Join-Path $toolchain 'mingw\bin'),
        $env:PATH
    ) -join ';'
    $env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-gnu'
}

Set-Location $root
& npm.cmd run build
