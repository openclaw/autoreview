[CmdletBinding(DefaultParameterSetName='Replay')]
param(
    [Parameter(ParameterSetName='Replay')][string] $Replay,
    [Parameter(ParameterSetName='Fixture')][ValidateSet('benign')][string] $Fixture,
    [Alias('h')][switch] $Help,
    [ValidateSet('codex','claude','pi','amp','kimi')][string[]] $Engine
)
$ErrorActionPreference = 'Stop'
# Launch errors must fail, while a started review keeps its actual exit code.
$PSNativeCommandUseErrorActionPreference = $false
if (!$Help -and !$Fixture -and [string]::IsNullOrWhiteSpace($Replay)) {
    [Console]::Error.WriteLine('expected -Replay cases.json or -Fixture benign')
    exit 2
}
$binary = if ([IO.Path]::DirectorySeparatorChar -eq '\') { 'autoreview.exe' } else { 'autoreview' }
$executable = Join-Path $PSScriptRoot $binary
if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
    [Console]::Error.WriteLine('autoreview: the matching skill executable is missing')
    exit 1
}
# Splatting a scalar string would pass each character of --help as an argument.
[string[]] $options = if ($Help) { '--help' } elseif ($PSCmdlet.ParameterSetName -eq 'Fixture') { @('--fixture', $Fixture) } else { @('--replay', $Replay) }
foreach ($selected in $Engine) { $options += @('--engine', $selected) }
$previousPathExt = $env:PATHEXT
try {
    # PowerShell otherwise shell-opens .exe files without waiting or capturing output.
    if (($env:PATHEXT -split ';') -notcontains '.EXE') { $env:PATHEXT = "$previousPathExt;.EXE" }
    & $executable harness @options
    $code = $LASTEXITCODE
} finally {
    $env:PATHEXT = $previousPathExt
}
exit $code
