$executable = Join-Path $PSScriptRoot 'autoreview.exe'
if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
    [Console]::Error.WriteLine('autoreview: the matching skill executable is missing')
    exit 1
}
if ($MyInvocation.ExpectingInput) {
    $input | & $executable @args
} else {
    & $executable @args
}
exit $LASTEXITCODE
