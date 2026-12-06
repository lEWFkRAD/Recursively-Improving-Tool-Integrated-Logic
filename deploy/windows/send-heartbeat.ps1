<#
.SYNOPSIS
    Sends a non-PII compliance and health heartbeat from a Windows Modesty workstation
    to Onyx's Fleet Health board (/api/modesty/heartbeat).
#>
[CmdletBinding()]
param(
    [string]$TargetUrl = "http://onyx-linux.tail3bf242.ts.net:8778/api/modesty/heartbeat",
    [string]$BindAddr = "127.0.0.1:8790",
    [string]$Channel = "stable",
    [string]$Token = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$DataDir = Join-Path $env:USERPROFILE ".modesty"
if (-not $Token) {
    $tokFile = Join-Path $DataDir "heartbeat_token"
    if (-not (Test-Path $tokFile)) {
        throw "Heartbeat token not found at $tokFile."
    }
    $Token = (Get-Content -Path $tokFile -Raw).Trim()
}

$health = Invoke-RestMethod -Uri "http://$BindAddr/api/health" -TimeoutSec 5
$plugins = Invoke-RestMethod -Uri "http://$BindAddr/api/plugins" -TimeoutSec 5
$docReader = Invoke-RestMethod -Uri "http://$BindAddr/api/doc-reader/status" -TimeoutSec 5
$audit = Invoke-RestMethod -Method Post -Uri "http://$BindAddr/api/audit/verify" -TimeoutSec 10

$relState = $null
$stateFile = Join-Path $DataDir "release-state.json"
if (Test-Path $stateFile) {
    try { $relState = Get-Content -Path $stateFile -Raw | ConvertFrom-Json } catch {}
}

$osCaption = ""
try { $osCaption = (Get-CimInstance Win32_OperatingSystem).Caption } catch { $osCaption = "Windows" }

$payload = [PSCustomObject]@{
    hostname              = $env:COMPUTERNAME
    os                    = $osCaption
    channel               = if ($relState -and $relState.channel) { $relState.channel } else { $Channel }
    version               = if ($relState -and $relState.version) { $relState.version } else { $health.version }
    sha256                = if ($relState -and $relState.sha256) { $relState.sha256 } else { "" }
    model                 = $health.model
    firm_config_active    = [bool]$health.firm_config_active
    auto_approve          = [bool]$health.auto_approve
    mcp_tool_count        = @($plugins.tools).Count
    doc_reader_backend    = $docReader.backend
    hindsight_bank        = $health.hindsight.bank
    hindsight_shared_bank = if ($health.hindsight.shared_bank) { $health.hindsight.shared_bank } else { "" }
    audit_ok              = [bool]$audit.ok
    audit_verified        = [int]$audit.verified
    audit_head_hash       = if ($audit.head_hash) { [string]$audit.head_hash } else { "" }
    uptime_secs           = [int]$health.uptime_secs
}

$json = $payload | ConvertTo-Json -Depth 4
$resp = Invoke-RestMethod -Method Post -Uri $TargetUrl -Headers @{ "Authorization" = "Bearer $Token" } -ContentType "application/json" -Body $json -TimeoutSec 10
return $resp
