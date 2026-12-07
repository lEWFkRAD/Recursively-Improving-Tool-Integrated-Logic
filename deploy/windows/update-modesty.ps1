<#
.SYNOPSIS
    Zero-toolchain SHA-256 pull updater for Windows firm workstations.
.DESCRIPTION
    Checks a firm release channel (canary or stable) on \\SHATNER\M\modesty-deploy
    (or a local test root), verifies modesty.exe SHA-256 before touching disk,
    updates ONLY fleet-owned files (modesty.exe, config.firm.toml, scopes.toml,
    fleet MCP manifests, skills), preserves all user state and opt-in plugins,
    restarts Modesty Server, and automatically rolls back if /api/health fails.
    Then updates the desktop app when the release carries one, after checking
    its app and Electron tree hashes against manifest.json.
#>
[CmdletBinding()]
param(
    [string]$DeployRoot = "\\SHATNER\M\modesty-deploy",
    [ValidateSet("canary", "stable")]
    [string]$Channel = "stable",
    [string]$BindAddr = "127.0.0.1:8790",
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$DataDir = Join-Path $env:USERPROFILE ".modesty"
$BinDir = Join-Path $env:USERPROFILE ".local\bin"
$DestBin = Join-Path $BinDir "modesty.exe"
$PluginsDir = Join-Path $DataDir "plugins"
$SkillsDir = Join-Path $DataDir "skills"
$StatePath = Join-Path $DataDir "release-state.json"
$LogPath = Join-Path $DataDir "updater.log"

New-Item -ItemType Directory -Force -Path $DataDir, $BinDir, $PluginsDir, $SkillsDir | Out-Null

function Write-Log {
    param([string]$Msg)
    $line = "$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')  $Msg"
    Add-Content -Path $LogPath -Value $line
    Write-Host "[modesty-updater] $Msg"
}

function Test-Healthy {
    param([string]$Addr)
    try {
        $h = Invoke-RestMethod -Uri "http://$Addr/api/health" -TimeoutSec 3
        return ($h.ok -eq $true -or $h.status -eq "ok")
    } catch {
        return $false
    }
}

$ChannelFile = Join-Path $DeployRoot "channels\$Channel.json"
if (-not (Test-Path $ChannelFile)) {
    Write-Log "Channel file unavailable: $ChannelFile (skipping)"
    exit 0
}

$Ptr = Get-Content -Path $ChannelFile -Raw | ConvertFrom-Json
$TargetVersion = [string]$Ptr.version
$ExpectedHash = ([string]$Ptr.sha256).ToLowerInvariant()
$ReleaseDir = Join-Path $DeployRoot "releases\$TargetVersion"
$SrcBin = Join-Path $ReleaseDir "modesty.exe"

if (-not (Test-Path $SrcBin)) {
    throw "Release binary missing: $SrcBin"
}

$CurrentState = $null
if (Test-Path $StatePath) {
    try { $CurrentState = Get-Content -Path $StatePath -Raw | ConvertFrom-Json } catch {}
}

if (-not $Force -and $CurrentState -and $CurrentState.version -eq $TargetVersion -and $CurrentState.sha256 -eq $ExpectedHash -and (Test-Path $DestBin)) {
    Write-Log "Up to date ($Channel @ $TargetVersion)"
    exit 0
}

# 1. Verify SHA-256 BEFORE touching the running workstation binary (fail-closed)
$ActualHash = (Get-FileHash -Path $SrcBin -Algorithm SHA256).Hash.ToLowerInvariant()
if ($ActualHash -ne $ExpectedHash) {
    throw "SHA-256 mismatch for $SrcBin! Expected=$ExpectedHash Actual=$ActualHash. Aborting update."
}
Write-Log "Verified SHA-256 for $TargetVersion ($ActualHash)"

# 2. Stop running server and back up current binary
$BackupBin = ""
if (Test-Path $DestBin) {
    $BackupBin = "$DestBin.prev"
    Copy-Item -Path $DestBin -Destination $BackupBin -Force
}

$task = Get-ScheduledTask -TaskName "Modesty Server" -ErrorAction SilentlyContinue
if ($task) { Stop-ScheduledTask -TaskName "Modesty Server" -ErrorAction SilentlyContinue }
Get-Process -Name "modesty" -ErrorAction SilentlyContinue | ForEach-Object {
    try { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue } catch {}
}
Start-Sleep -Milliseconds 700

# 3. Install fleet-owned payload (never touches user config.toml, vault, sessions, audit, or opt-in plugins)
Copy-Item -Path $SrcBin -Destination $DestBin -Force

$FirmCfg = Join-Path $ReleaseDir "config.firm.toml"
if (Test-Path $FirmCfg) {
    Copy-Item -Path $FirmCfg -Destination (Join-Path $DataDir "config.firm.toml") -Force
}
$FirmScopes = Join-Path $ReleaseDir "scopes.staff.toml"
if (Test-Path $FirmScopes) {
    Copy-Item -Path $FirmScopes -Destination (Join-Path $DataDir "scopes.toml") -Force
}
foreach ($p in @("anydoc-mcp.toml", "openaccountants.toml", "zvec-grep.toml")) {
    $srcP = Join-Path $ReleaseDir "plugins\$p"
    if (Test-Path $srcP) { Copy-Item -Path $srcP -Destination (Join-Path $PluginsDir $p) -Force }
}
if ((Test-Path "C:\ProgramData\Bearden\Cua\bin\cua-driver.exe") -and (Test-Path (Join-Path $ReleaseDir "plugins\cua-history.toml"))) {
    Copy-Item -Path (Join-Path $ReleaseDir "plugins\cua-history.toml") -Destination (Join-Path $PluginsDir "cua-history.toml") -Force
}

$RelSkills = Join-Path $ReleaseDir "skills"
if (Test-Path $RelSkills) {
    Get-ChildItem -Path $RelSkills -Directory | ForEach-Object {
        if (Test-Path (Join-Path $_.FullName "SKILL.md")) {
            Copy-Item -Path $_.FullName -Destination (Join-Path $SkillsDir $_.Name) -Recurse -Force
        }
    }
}

# 4. Restart and health-check (with automatic binary rollback)
if ($task) {
    Start-ScheduledTask -TaskName "Modesty Server"
} else {
    Start-Process -FilePath $DestBin -ArgumentList @("serve", "--bind", $BindAddr) -WindowStyle Hidden
}

$Healthy = $false
for ($i = 0; $i -lt 30; $i++) {
    Start-Sleep -Milliseconds 350
    if (Test-Healthy -Addr $BindAddr) {
        $Healthy = $true
        break
    }
}

if (-not $Healthy) {
    Write-Log "HEALTH CHECK FAILED after updating to $TargetVersion! Rolling back."
    if ($BackupBin -and (Test-Path $BackupBin)) {
        Get-Process -Name "modesty" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 600
        Copy-Item -Path $BackupBin -Destination $DestBin -Force
        if ($task) { Start-ScheduledTask -TaskName "Modesty Server" }
    }
    throw "Update to $TargetVersion failed health check and was rolled back."
}

$NewState = [PSCustomObject]@{
    channel    = $Channel
    version    = $TargetVersion
    sha256     = $ActualHash
    updated_at = (Get-Date).ToUniversalTime().ToString("o")
}
[IO.File]::WriteAllText($StatePath, ($NewState | ConvertTo-Json -Depth 4), (New-Object Text.UTF8Encoding($false)))

# 5. Desktop app (hash-verified; a failure here never rolls back the server)
$ManifestPath = Join-Path $ReleaseDir "manifest.json"
$DesktopModule = Join-Path $ReleaseDir "ModestyDesktop.psm1"
$RelDesktop = $null
if (Test-Path $ManifestPath) {
    $rel = Get-Content -Path $ManifestPath -Raw | ConvertFrom-Json
    if ($rel.PSObject.Properties["desktop"]) { $RelDesktop = $rel.desktop }
}
if ($RelDesktop -and (Test-Path $DesktopModule)) {
    try {
        Import-Module $DesktopModule -Force
        # Always refresh the Start-menu entry; touch the desktop icon only if
        # the user still has one (don't resurrect a deleted shortcut daily).
        $ShortcutDirs = @(Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs")
        $UserDesktop = [Environment]::GetFolderPath("Desktop")
        if (Test-Path (Join-Path $UserDesktop "Modesty.lnk")) { $ShortcutDirs += $UserDesktop }
        $d = Install-ModestyDesktop `
            -ShortcutDirs $ShortcutDirs `
            -AppSource (Join-Path $ReleaseDir "desktop") `
            -ElectronDist (Join-Path $DeployRoot "runtime\electron-$($RelDesktop.electron_version)") `
            -ExpectedAppHash $RelDesktop.app_tree_sha256 `
            -ExpectedElectronHash $RelDesktop.electron_tree_sha256
        Write-Log "Desktop app updated (Electron $($d.electron_version))"
    } catch {
        Write-Log "WARNING: desktop app update failed: $($_.Exception.Message)"
    }
}
Write-Log "OK: updated to $TargetVersion ($Channel)"
return $NewState
