param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]] $DeployArguments
)

$ErrorActionPreference = 'Stop'
$candidates = [System.Collections.Generic.List[string]]::new()
if (-not [string]::IsNullOrWhiteSpace($env:LOCAL_DEPLOY_BIN)) {
    $candidates.Add($env:LOCAL_DEPLOY_BIN)
}
$candidates.Add((Join-Path $env:LOCALAPPDATA 'Programs\local-deploy\local-deploy.exe'))

$pathCommand = Get-Command local-deploy.exe -ErrorAction SilentlyContinue
if ($null -ne $pathCommand) {
    $candidates.Add($pathCommand.Source)
}

$projectDist = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..\dist\local-deploy.exe'))
$candidates.Add($projectDist)

$executable = $candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
if ($null -eq $executable) {
    Write-Error 'local-deploy.exe was not found. Run build.ps1 and install-user.ps1, or set LOCAL_DEPLOY_BIN.'
    exit 2
}

& $executable @DeployArguments
exit $LASTEXITCODE
