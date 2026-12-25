[CmdletBinding()]
param(
    [string] $Replay,
    [ValidateSet('codex')]
    [string] $Engine = 'codex'
)
if ([string]::IsNullOrWhiteSpace($Replay)) {
    [Console]::Error.WriteLine('usage: test-review-harness.ps1 -Replay cases.json')
    exit 2
}
$binary = if ([IO.Path]::DirectorySeparatorChar -eq '\') { 'autoreview.exe' } else { 'autoreview' }
& (Join-Path $PSScriptRoot $binary) replay $Replay
exit $LASTEXITCODE
