<#
.SYNOPSIS
    Configures and launches the Excel sidecar bridge pointed natively at Modesty.
.DESCRIPTION
    Starts the unmodified zero-dependency Node broker from hermes-excel-sidecar
    pointing HERMES_EXCEL_ADAPTER_URL at Modesty's /api/excel/ingest adapter
    using Modesty's local gateway_token for constant-time X-Excel-Token auth.
#>
[CmdletBinding()]
param(
    [string]$ModestyAddr = "127.0.0.1:8790",
    [int]$BridgePort = 8788,
    [string]$BrokerPath = "",
    [switch]$CheckOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$TokenFile = Join-Path $env:USERPROFILE ".modesty\gateway_token"
if (-not (Test-Path $TokenFile)) {
    throw "Modesty gateway_token not found at $TokenFile. Run install-staff.ps1 first."
}
$Token = (Get-Content -Path $TokenFile -Raw).Trim()

# Verify Modesty's native Excel adapter endpoint
$health = Invoke-RestMethod -Uri "http://$ModestyAddr/api/excel/health" -Headers @{ "X-Excel-Token" = $Token } -TimeoutSec 5
if (-not $health.ok) {
    throw "Modesty Excel adapter health check failed."
}
Write-Host "[excel-modesty] Adapter healthy: $($health.service) (protocol $($health.protocol))"

if ($CheckOnly) {
    return $health
}

if (-not $BrokerPath) {
    $candidates = @(
        (Join-Path $env:LOCALAPPDATA "hermes\plugins\hermes-excel-sidecar\broker\server.mjs"),
        (Join-Path $env:LOCALAPPDATA "hermes\excel-addin\broker\server.mjs"),
        (Join-Path $env:USERPROFILE ".hermes\plugins\hermes-excel-sidecar\broker\server.mjs")
    )
    foreach ($c in $candidates) {
        if (Test-Path $c) { $BrokerPath = $c; break }
    }
}
if (-not $BrokerPath -or -not (Test-Path $BrokerPath)) {
    throw "Excel broker server.mjs not found. Install hermes-excel-sidecar or pass -BrokerPath."
}

$env:PORT = "$BridgePort"
$env:HERMES_EXCEL_ADAPTER_URL = "http://$ModestyAddr/api/excel/ingest"
$env:HERMES_EXCEL_INGEST_TOKEN = $Token
$env:HERMES_EXCEL_LLM_BASE_URL = "http://$ModestyAddr/v1"
$env:HERMES_EXCEL_LLM_MODEL = "modesty"
$env:HERMES_EXCEL_LLM_API_KEY = $Token

Write-Host "[excel-modesty] Launching Excel bridge on :$BridgePort -> $env:HERMES_EXCEL_ADAPTER_URL"
Start-Process -FilePath "node" -ArgumentList @($BrokerPath) -WindowStyle Hidden
Start-Sleep -Seconds 1
Write-Host "[excel-modesty] Excel bridge started."
