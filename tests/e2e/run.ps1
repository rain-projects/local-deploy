$ErrorActionPreference = 'Stop'

$projectRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..'))
$cargoCommand = Get-Command cargo.exe -ErrorAction SilentlyContinue
if ($null -eq $cargoCommand) {
    $cargoPath = (Get-Item -LiteralPath (Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe') -ErrorAction Stop).FullName
}
else {
    $cargoPath = $cargoCommand.Source
}

function Get-FreeTcpPort {
    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    try { return ([System.Net.IPEndPoint] $listener.LocalEndpoint).Port }
    finally { $listener.Stop() }
}

$containerName = "local-deploy-e2e-$PID"
$sshPort = Get-FreeTcpPort
$httpPort = Get-FreeTcpPort

& docker.exe build --tag local-deploy-e2e:local $PSScriptRoot
if ($LASTEXITCODE -ne 0) { throw "docker build failed: $LASTEXITCODE" }

& docker.exe run --detach --rm --name $containerName --publish "127.0.0.1:$($sshPort):22" --publish "127.0.0.1:$($httpPort):8080" local-deploy-e2e:local | Out-Null
if ($LASTEXITCODE -ne 0) { throw "docker run failed: $LASTEXITCODE" }

try {
    $ready = $false
    for ($attempt = 0; $attempt -lt 40; $attempt++) {
        $client = [System.Net.Sockets.TcpClient]::new()
        try {
            $client.Connect('127.0.0.1', $sshPort)
            $ready = $true
            break
        }
        catch {
            Start-Sleep -Milliseconds 250
        }
        finally {
            $client.Dispose()
        }
    }
    if (-not $ready) { throw 'SSH test service did not become ready.' }

    $httpReady = $false
    for ($attempt = 0; $attempt -lt 40; $attempt++) {
        $client = [System.Net.Sockets.TcpClient]::new()
        try {
            $client.Connect('127.0.0.1', $httpPort)
            $httpReady = $true
            break
        }
        catch {
            Start-Sleep -Milliseconds 250
        }
        finally {
            $client.Dispose()
        }
    }
    if (-not $httpReady) {
        & docker.exe logs $containerName
        throw 'HTTP test service did not become ready.'
    }

    $env:LOCAL_DEPLOY_E2E = '1'
    $env:LOCAL_DEPLOY_E2E_SSH_PORT = [string] $sshPort
    $env:LOCAL_DEPLOY_E2E_HTTP_PORT = [string] $httpPort
    Push-Location $projectRoot
    try {
        & $cargoPath test --test ssh_e2e -j 1 -- --exact docker_password_ssh_sftp_deploy_and_rollback --nocapture
        if ($LASTEXITCODE -ne 0) {
            & docker.exe logs $containerName
            throw "SSH E2E test failed: $LASTEXITCODE"
        }
    }
    finally {
        Pop-Location
    }
}
finally {
    & docker.exe rm --force $containerName 2>$null | Out-Null
}
