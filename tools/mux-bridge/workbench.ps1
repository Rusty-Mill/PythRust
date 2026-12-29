# Run from the PythRust checkout with rusty_mill next to it.
param([string]$Source = 'examples/native-ui/counter.pyr')
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$serverDir = Join-Path $root '../rusty_mill/target/release'
$oldPath = $env:PATH
Push-Location $root
try {
    if (!(Test-Path -LiteralPath 'target/debug/pythrust.exe') -or
        !(Test-Path -LiteralPath 'target/debug/pythrust-mux.exe')) {
        throw 'Build the compiler and tools/mux-bridge as described in docs/ui.md first.'
    }
    if (Test-Path -LiteralPath (Join-Path $serverDir 'rusty-mux-server.exe')) {
        $env:PATH = "$serverDir;$oldPath"
    }
    & .\target\debug\pythrust.exe workbench $Source
    if ($LASTEXITCODE) { throw "Workbench exited with code $LASTEXITCODE" }
} finally {
    $env:PATH = $oldPath
    Pop-Location
}
