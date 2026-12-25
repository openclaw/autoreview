$ErrorActionPreference = 'Stop'
# Launch errors must fail, while a started review keeps its actual exit code.
$PSNativeCommandUseErrorActionPreference = $false
$executable = Join-Path $PSScriptRoot 'autoreview.exe'
if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
    [Console]::Error.WriteLine('autoreview: the matching skill executable is missing')
    exit 1
}
$previousPathExt = $env:PATHEXT
try {
    # PowerShell otherwise shell-opens .exe files without waiting or capturing output.
    if (($env:PATHEXT -split ';') -notcontains '.EXE') { $env:PATHEXT = "$previousPathExt;.EXE" }
    if ($MyInvocation.ExpectingInput) {
        $input | & $executable @args
    } else {
        & $executable @args
    }
    $code = $LASTEXITCODE
} finally {
    $env:PATHEXT = $previousPathExt
}
exit $code
