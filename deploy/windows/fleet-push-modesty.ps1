<#
.SYNOPSIS
    Push Modesty Windows binary, Desktop UI, firm config, and MCP manifests to staff PCs over SSH.
.EXAMPLE
    .\fleet-push-modesty.ps1 -Targets @("jeffb") -Stage push
    .\fleet-push-modesty.ps1 -Targets @("jeffb","susan-work","charles") -Stage check
#>
[CmdletBinding()]
param(
    [string[]]$Targets = @("jeffb"),
    [ValidateSet("check", "push")]
    [string]$Stage = "check",
    [string]$BinaryPath = "",
    [switch]$ForceConfig,
    [switch]$EnableSage50
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Resolve-Path (Join-Path $ScriptDir "..\..")

if ($Stage -eq "push" -and -not $BinaryPath) {
    $Candidate = Join-Path $RepoRoot "target\release\modesty.exe"
    if (Test-Path $Candidate) { $BinaryPath = $Candidate }
}

foreach ($hostName in $Targets) {
    Write-Host "`n=== [$hostName] ($Stage) ==="
    if ($Stage -eq "check") {
        $cmd = 'try { $h = Invoke-RestMethod http://127.0.0.1:8790/api/health -TimeoutSec 3; $p = Invoke-RestMethod http://127.0.0.1:8790/api/plugins -TimeoutSec 3; [PSCustomObject]@{Host=$env:COMPUTERNAME; Ok=$true; Version=$h.version; Model=$h.model; Tools=@($p.tools).Count} | ConvertTo-Json -Compress } catch { [PSCustomObject]@{Host=$env:COMPUTERNAME; Ok=$false; Error=$_.Exception.Message} | ConvertTo-Json -Compress }'
        & ssh -o ConnectTimeout=6 -o BatchMode=yes $hostName $cmd
        continue
    }

    if (-not $BinaryPath -or -not (Test-Path $BinaryPath)) {
        throw "BinaryPath '$BinaryPath' not found. Build modesty.exe first."
    }

    $remoteStage = '$env:USERPROFILE\.modesty\staging'
    & ssh -o ConnectTimeout=6 -o BatchMode=yes $hostName "New-Item -ItemType Directory -Force -Path `"$remoteStage\plugins`" | Out-Null"
    & scp -q $BinaryPath "${hostName}:.modesty/staging/modesty.exe"
    & scp -q (Join-Path $ScriptDir "install-staff.ps1") "${hostName}:.modesty/staging/install-staff.ps1"
    & scp -q (Join-Path $ScriptDir "wire-excel-modesty.ps1") "${hostName}:.modesty/staging/wire-excel-modesty.ps1"
    & scp -q (Join-Path $ScriptDir "config.staff.toml") "${hostName}:.modesty/staging/config.staff.toml"
    & scp -q (Join-Path $ScriptDir "scopes.staff.toml") "${hostName}:.modesty/staging/scopes.staff.toml"
    & scp -q -r (Join-Path $ScriptDir "plugins") "${hostName}:.modesty/staging/"

    $flags = @("-BinaryPath", '"$env:USERPROFILE\.modesty\staging\modesty.exe"')
    if ($ForceConfig) { $flags += "-ForceConfig" }
    if ($EnableSage50) { $flags += "-EnableSage50" }
    $flagStr = $flags -join " "
    & ssh -o ConnectTimeout=10 -o BatchMode=yes $hostName "powershell -NoProfile -ExecutionPolicy Bypass -File `"`$env:USERPROFILE\.modesty\staging\install-staff.ps1`" $flagStr"
}
