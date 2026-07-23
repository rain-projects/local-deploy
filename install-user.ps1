$ErrorActionPreference = 'Stop'

$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$sourceExe = Join-Path $projectRoot 'dist\deploy-tui.exe'
$sourceSkill = Join-Path $projectRoot 'skills\deploy-with-deploy-tui'
if (-not (Test-Path -LiteralPath $sourceExe)) { throw "Run build.ps1 first." }
if (-not (Test-Path -LiteralPath $sourceSkill)) { throw "Skill distribution copy is missing." }

$programDir = Join-Path $env:LOCALAPPDATA 'Programs\deploy-tui'
$skillDir = Join-Path $env:USERPROFILE '.codex\skills\deploy-with-deploy-tui'
New-Item -ItemType Directory -Force -Path $programDir | Out-Null
New-Item -ItemType Directory -Force -Path $skillDir | Out-Null
$installedExe = Join-Path $programDir 'deploy-tui.exe'
if (Test-Path -LiteralPath $installedExe) {
    $sourceHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $sourceExe).Hash
    $currentHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $installedExe).Hash
    if ($sourceHash -ne $currentHash) {
        $sourceVersion = (& $sourceExe --version 2>$null)
        $currentVersion = (& $installedExe --version 2>$null)
        if ($sourceVersion -ne $currentVersion) {
            Copy-Item -LiteralPath $installedExe -Destination (Join-Path $programDir 'deploy-tui.previous.exe') -Force
        }
    }
}
Copy-Item -LiteralPath $sourceExe -Destination (Join-Path $programDir 'deploy-tui.exe') -Force
Copy-Item -Path (Join-Path $sourceSkill '*') -Destination $skillDir -Recurse -Force

$sourceExeHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $sourceExe).Hash
$installedExeHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $installedExe).Hash
if ($sourceExeHash -ne $installedExeHash) { throw 'Executable hash verification failed.' }

$verifiedSkillFiles = 0
foreach ($sourceFile in Get-ChildItem -LiteralPath $sourceSkill -Recurse -File) {
    $relativePath = $sourceFile.FullName.Substring($sourceSkill.Length).TrimStart('\')
    $installedFile = Join-Path $skillDir $relativePath
    if (-not (Test-Path -LiteralPath $installedFile -PathType Leaf)) {
        throw "Installed Skill file is missing: $relativePath"
    }
    $sourceHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $sourceFile.FullName).Hash
    $installedHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $installedFile).Hash
    if ($sourceHash -ne $installedHash) { throw "Skill hash verification failed: $relativePath" }
    $verifiedSkillFiles++
}

Write-Output "Executable SHA256: $sourceExeHash"
Write-Output "Skill files verified: $verifiedSkillFiles"
Write-Output "Skill installed: $skillDir"
Write-Output "Executable installed: $installedExe"
