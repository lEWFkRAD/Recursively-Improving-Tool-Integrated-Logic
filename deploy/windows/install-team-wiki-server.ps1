<#
.SYNOPSIS
    Installs the zero-SSH HTTP team-wiki MCP server on SHATNER and issues per-desk tokens.
.EXAMPLE
    .\install-team-wiki-server.ps1 -IssueFor @("jeffb","susan","charles","chris","reception")
#>
[CmdletBinding()]
param(
    [string]$WikiRoot = "C:\Users\Administrator\AppData\Local\hermes\wiki\team-wiki",
    [string]$ServiceDir = "C:\tools\modesty-team-wiki",
    [int]$Port = 8095,
    [string[]]$IssueFor = @()
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$SrcScript = Resolve-Path (Join-Path $ScriptDir "..\..\scripts\team_wiki_http_mcp.py")
New-Item -ItemType Directory -Force -Path $ServiceDir | Out-Null

$DestScript = Join-Path $ServiceDir "team_wiki_http_mcp.py"
$TokensFile = Join-Path $ServiceDir "tokens.json"
Copy-Item -Path $SrcScript -Destination $DestScript -Force

foreach ($u in $IssueFor) {
    $tok = & python $DestScript --issue-token $u --tokens-file $TokensFile
    Write-Host "[team-wiki] Issued token for '$u' (store via: modesty secret set firm team_wiki_token):"
    Write-Host "  $tok"
}

$py = (Get-Command python).Source
$action = New-ScheduledTaskAction -Execute $py -Argument "`"$DestScript`" --host 0.0.0.0 --port $Port --root `"$WikiRoot`" --tokens-file `"$TokensFile`"" -WorkingDirectory $ServiceDir
$trigger = New-ScheduledTaskTrigger -AtStartup
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
Register-ScheduledTask -TaskName "ModestyTeamWikiHTTP" -Action $action -Trigger $trigger -Settings $settings -Force | Out-Null
Start-ScheduledTask -TaskName "ModestyTeamWikiHTTP"
Start-Sleep -Seconds 2
$h = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/health" -TimeoutSec 5
Write-Host "[team-wiki] Live on :$Port -> $($h | ConvertTo-Json -Compress)"
