[CmdletBinding(DefaultParameterSetName='Replay')]
param(
    [Parameter(ParameterSetName='Replay')][string] $Replay,
    [Parameter(ParameterSetName='Fixture')][ValidateSet('benign')][string] $Fixture,
    [ValidateSet('codex','claude','pi','amp','kimi')][string[]] $Engine
)
if (!$Fixture -and [string]::IsNullOrWhiteSpace($Replay)) {
    [Console]::Error.WriteLine('expected -Replay cases.json or -Fixture benign')
    exit 2
}
$binary = if ([IO.Path]::DirectorySeparatorChar -eq '\') { 'autoreview.exe' } else { 'autoreview' }
$options = if ($PSCmdlet.ParameterSetName -eq 'Fixture') { @('--fixture', $Fixture) } else { @('--replay', $Replay) }
foreach ($selected in $Engine) { $options += @('--engine', $selected) }
& (Join-Path $PSScriptRoot $binary) harness @options
exit $LASTEXITCODE
