param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]] $DeployArguments
)

$ErrorActionPreference = 'Stop'
$candidates = [System.Collections.Generic.List[string]]::new()
if (-not [string]::IsNullOrWhiteSpace($env:DEPLOY_TUI_BIN)) {
    $candidates.Add($env:DEPLOY_TUI_BIN)
}
$candidates.Add((Join-Path $env:LOCALAPPDATA 'Programs\deploy-tui\deploy-tui.exe'))

$pathCommand = Get-Command deploy-tui.exe -ErrorAction SilentlyContinue
if ($null -ne $pathCommand) {
    $candidates.Add($pathCommand.Source)
}

$projectDist = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..\dist\deploy-tui.exe'))
$candidates.Add($projectDist)

$executable = $candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
if ($null -eq $executable) {
    Write-Error 'deploy-tui.exe was not found. Run build.ps1 and install-user.ps1, or set DEPLOY_TUI_BIN.'
    exit 2
}

& $executable @DeployArguments
exit $LASTEXITCODE
