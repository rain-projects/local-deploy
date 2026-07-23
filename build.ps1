$ErrorActionPreference = 'Stop'

$projectRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$cargoCommand = Get-Command cargo.exe -ErrorAction SilentlyContinue
if ($null -eq $cargoCommand) {
    $cargoPath = (Get-Item -LiteralPath (Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe') -ErrorAction Stop).FullName
}
else {
    $cargoPath = $cargoCommand.Source
}

Push-Location $projectRoot
try {
    if ($null -ne (Get-Command mvn.cmd -ErrorAction SilentlyContinue)) {
        $env:LOCAL_DEPLOY_RUN_MAVEN_TESTS = '1'
    }

    & $cargoPath test --locked -j 1
    if ($LASTEXITCODE -ne 0) { throw "cargo test failed: $LASTEXITCODE" }

    & $cargoPath build --release --locked -j 1
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed: $LASTEXITCODE" }

    $dist = Join-Path $projectRoot 'dist'
    New-Item -ItemType Directory -Force -Path $dist | Out-Null
    $releaseExe = Join-Path $projectRoot 'target\release\local-deploy.exe'
    $distExe = Join-Path $dist 'local-deploy.exe'
    if (Test-Path -LiteralPath $distExe) {
        $oldHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $distExe).Hash
        $newHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $releaseExe).Hash
        if ($oldHash -ne $newHash) {
            $oldVersion = (& $distExe --version 2>$null)
            $newVersion = (& $releaseExe --version 2>$null)
            if ($oldVersion -ne $newVersion) {
                Copy-Item -LiteralPath $distExe -Destination (Join-Path $dist 'local-deploy.previous.exe') -Force
            }
        }
    }
    Copy-Item -LiteralPath $releaseExe -Destination $distExe -Force
    Get-FileHash -Algorithm SHA256 -LiteralPath $distExe
}
finally {
    Pop-Location
}
