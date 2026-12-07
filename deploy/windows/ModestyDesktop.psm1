<#
.SYNOPSIS
    Stage, verify and install the Modesty desktop app (Electron) on Windows.
.DESCRIPTION
    Shared by publish-release.ps1 (staging on the deploy share),
    install-staff.ps1 (first install) and update-modesty.ps1 (updates).
    Windows PowerShell 5.1 compatible: staff PCs run powershell.exe.

    Layout on a workstation (per user, no admin rights needed):
      %LOCALAPPDATA%\Modesty\desktop\app\                 app files (main.js, renderer\, ...)
      %LOCALAPPDATA%\Modesty\desktop\electron-<version>\  Electron runtime
      %LOCALAPPDATA%\Modesty\desktop\install.json         what is installed
    Each Electron version gets its own folder, so an update never overwrites
    an electron.exe that a running Modesty window has locked.

    Layout on the deploy share:
      releases\<version>\desktop\            app files for that release
      runtime\electron-<electron version>\   one runtime per Electron version
#>

Set-StrictMode -Version Latest

# Windows AppUserModelID; must match desktop/app-identity.js so a pinned
# shortcut and the running window share one taskbar button.
$script:DefaultAppUserModelId = 'com.onyxisystems.modesty'

# Repo files that are not part of the installed app.
$script:AppExcludeDirs = @('node_modules', 'tests')
$script:AppExcludeFiles = @('*.sh', '*.icns', 'package-lock.json', 'glassen-entry.js')

function Get-ModestyTreeHash {
    <#
    .SYNOPSIS
        SHA-256 over a directory tree: every file's relative path (forward
        slashes, ordinal order) and SHA-256, one "path<TAB>hash" line each.
    #>
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$Path)

    $root = (Resolve-Path -LiteralPath $Path).ProviderPath.TrimEnd('\')
    $files = Get-ChildItem -LiteralPath $root -Recurse -File -Force
    $entries = foreach ($f in $files) {
        $rel = $f.FullName.Substring($root.Length + 1).Replace('\', '/')
        $hash = (Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        "$rel`t$hash"
    }
    $sorted = [string[]]@($entries)
    [Array]::Sort($sorted, [StringComparer]::Ordinal)
    $text = ($sorted -join "`n") + "`n"
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($text))
    } finally {
        $sha.Dispose()
    }
    return (($bytes | ForEach-Object { $_.ToString('x2') }) -join '')
}

function Invoke-ModestyRobocopy {
    param(
        [Parameter(Mandatory)][string]$Source,
        [Parameter(Mandatory)][string]$Destination,
        [string[]]$ExtraArgs = @()
    )
    $rcArgs = @($Source, $Destination) + $ExtraArgs + @('/NFL', '/NDL', '/NJH', '/NJS', '/NP', '/R:2', '/W:1')
    & robocopy.exe @rcArgs | Out-Null
    # robocopy: 0-7 = success (with or without changes), 8+ = failure.
    if ($LASTEXITCODE -ge 8) {
        throw "robocopy $Source -> $Destination failed (exit $LASTEXITCODE)"
    }
    $global:LASTEXITCODE = 0
}

function Copy-ModestyDesktopApp {
    <# Mirror the app files from a desktop\ folder, skipping dev-only files. #>
    param(
        [Parameter(Mandatory)][string]$Source,
        [Parameter(Mandatory)][string]$Destination
    )
    $extra = @('/MIR', '/XD') + $script:AppExcludeDirs + @('/XF') + $script:AppExcludeFiles
    Invoke-ModestyRobocopy -Source $Source -Destination $Destination -ExtraArgs $extra
}

function Get-ModestyElectronVersion {
    <# Version of an Electron dist folder (dist\version), or $null. #>
    param([Parameter(Mandatory)][string]$ElectronDist)
    $versionFile = Join-Path $ElectronDist 'version'
    if (Test-Path -LiteralPath $versionFile) {
        return (Get-Content -LiteralPath $versionFile -Raw).Trim().TrimStart('v')
    }
    return $null
}

function Publish-ModestyDesktop {
    <#
    .SYNOPSIS
        Stage the desktop app into a release folder and its Electron runtime
        into <DeployRoot>\runtime\electron-<version> (once per version).
        Returns the manifest "desktop" object.
    #>
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$DesktopSource,
        [Parameter(Mandatory)][string]$ElectronDist,
        [Parameter(Mandatory)][string]$ReleaseDir,
        [Parameter(Mandatory)][string]$DeployRoot
    )
    $electronExe = Join-Path $ElectronDist 'electron.exe'
    if (-not (Test-Path -LiteralPath $electronExe)) {
        throw "Electron runtime not found at $ElectronDist (in desktop\ run 'npm ci' then 'npx install-electron --no'; Electron 45+ no longer downloads its runtime during npm install)."
    }
    $electronVersion = Get-ModestyElectronVersion -ElectronDist $ElectronDist
    if (-not $electronVersion) { throw "Cannot read the Electron version from $ElectronDist." }

    $relApp = Join-Path $ReleaseDir 'desktop'
    Copy-ModestyDesktopApp -Source $DesktopSource -Destination $relApp
    $appHash = Get-ModestyTreeHash -Path $relApp

    $runtimeDir = Join-Path $DeployRoot "runtime\electron-$electronVersion"
    if (-not (Test-Path -LiteralPath (Join-Path $runtimeDir 'electron.exe'))) {
        $tmp = "$runtimeDir.staging"
        if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Recurse -Force }
        Invoke-ModestyRobocopy -Source $ElectronDist -Destination $tmp -ExtraArgs @('/E')
        Rename-Item -LiteralPath $tmp -NewName (Split-Path -Leaf $runtimeDir)
    }
    $runtimeHash = Get-ModestyTreeHash -Path $runtimeDir

    return [PSCustomObject]@{
        electron_version     = $electronVersion
        electron_tree_sha256 = $runtimeHash
        app_tree_sha256      = $appHash
    }
}

# Electron main-process script that writes .lnk files with an AppUserModelID.
# Electron's shell.writeShortcutLink sets System.AppUserModel.ID, which plain
# WScript.Shell cannot. Spec and result are passed as JSON files.
$script:ShortcutWriterJs = @'
const { app, shell } = require('electron');
const fs = require('fs');
const spec = JSON.parse(fs.readFileSync(process.env.MODESTY_SHORTCUT_SPEC, 'utf8'));
const results = [];
app.whenReady().then(() => {
  for (const lnk of spec.links) {
    try {
      fs.mkdirSync(require('path').dirname(lnk), { recursive: true });
      // 'create' makes the link or overwrites it; 'replace' fails if absent.
      const ok = shell.writeShortcutLink(lnk, 'create', {
        target: spec.target,
        args: spec.args,
        cwd: spec.cwd,
        icon: spec.icon,
        iconIndex: 0,
        description: 'Modesty',
        appUserModelId: spec.appUserModelId,
      });
      const back = ok ? shell.readShortcutLink(lnk) : {};
      const idOk = back.appUserModelId === spec.appUserModelId;
      results.push({
        lnk,
        ok: ok && idOk,
        error: !ok ? 'writeShortcutLink failed' : idOk ? undefined : 'AppUserModelID not set',
      });
    } catch (err) {
      results.push({ lnk, ok: false, error: String(err && err.message || err) });
    }
  }
  fs.writeFileSync(process.env.MODESTY_SHORTCUT_RESULT, JSON.stringify(results));
  app.quit();
});
'@

function Get-ModestyAppUserModelId {
    <# Read APP_USER_MODEL_ID from app-identity.js when the app ships it. #>
    param([Parameter(Mandatory)][string]$AppDir)
    $identity = Join-Path $AppDir 'app-identity.js'
    if (Test-Path -LiteralPath $identity) {
        $m = [regex]::Match((Get-Content -LiteralPath $identity -Raw), "APP_USER_MODEL_ID\s*=\s*'([^']+)'")
        if ($m.Success) { return $m.Groups[1].Value }
    }
    return $script:DefaultAppUserModelId
}

function New-ModestyShortcuts {
    param(
        [Parameter(Mandatory)][string]$ElectronExe,
        [Parameter(Mandatory)][string]$AppDir,
        [Parameter(Mandatory)][string[]]$Links
    )
    $work = Join-Path ([System.IO.Path]::GetTempPath()) ("modesty-shortcut-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $work | Out-Null
    try {
        $utf8 = New-Object System.Text.UTF8Encoding($false)
        $scriptPath = Join-Path $work 'main.js'
        $specPath = Join-Path $work 'spec.json'
        $resultPath = Join-Path $work 'result.json'
        [IO.File]::WriteAllText($scriptPath, $script:ShortcutWriterJs, $utf8)
        $spec = [PSCustomObject]@{
            links          = $Links
            target         = $ElectronExe
            args           = '"' + $AppDir + '"'
            cwd            = $AppDir
            icon           = (Join-Path $AppDir 'icon.ico')
            appUserModelId = (Get-ModestyAppUserModelId -AppDir $AppDir)
        }
        [IO.File]::WriteAllText($specPath, ($spec | ConvertTo-Json -Depth 4), $utf8)

        $env:MODESTY_SHORTCUT_SPEC = $specPath
        $env:MODESTY_SHORTCUT_RESULT = $resultPath
        try {
            $p = Start-Process -FilePath $ElectronExe -ArgumentList ('"' + $scriptPath + '"') -PassThru -Wait -WindowStyle Hidden
        } finally {
            Remove-Item Env:MODESTY_SHORTCUT_SPEC, Env:MODESTY_SHORTCUT_RESULT -ErrorAction SilentlyContinue
        }
        if (-not (Test-Path -LiteralPath $resultPath)) {
            throw "Shortcut writer produced no result (electron exit $($p.ExitCode))."
        }
        $results = @(Get-Content -LiteralPath $resultPath -Raw | ConvertFrom-Json)
        $failed = @($results | Where-Object { -not $_.ok })
        if ($failed.Count -gt 0) {
            throw "Shortcut(s) not written: $(($failed | ForEach-Object { "$($_.lnk) ($($_.error))" }) -join ', ')"
        }
        return $results
    } finally {
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Install-ModestyDesktop {
    <#
    .SYNOPSIS
        Install or update the desktop app and its shortcuts for this user.
    .PARAMETER ExpectedAppHash
        Tree SHA-256 the app source must match (from the release manifest).
        Omit when installing from a local checkout.
    .PARAMETER ExpectedElectronHash
        Tree SHA-256 the Electron runtime must match. Omit for a local checkout.
    #>
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$AppSource,
        [Parameter(Mandatory)][string]$ElectronDist,
        [string]$ExpectedAppHash = '',
        [string]$ExpectedElectronHash = '',
        [string]$InstallRoot = (Join-Path $env:LOCALAPPDATA 'Modesty\desktop'),
        [string[]]$ShortcutDirs = @(
            (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'),
            [Environment]::GetFolderPath('Desktop')
        )
    )
    if (-not (Test-Path -LiteralPath (Join-Path $AppSource 'main.js'))) {
        throw "Desktop app source not found: $AppSource"
    }
    if (-not (Test-Path -LiteralPath (Join-Path $ElectronDist 'electron.exe'))) {
        throw "Electron runtime not found: $ElectronDist"
    }
    $electronVersion = Get-ModestyElectronVersion -ElectronDist $ElectronDist
    if (-not $electronVersion) { throw "Cannot read the Electron version from $ElectronDist." }

    # Verify the sources before touching the installed copy (fail closed).
    if ($ExpectedAppHash) {
        $actual = Get-ModestyTreeHash -Path $AppSource
        if ($actual -ne $ExpectedAppHash.ToLowerInvariant()) {
            throw "Desktop app hash mismatch for $AppSource. Expected=$ExpectedAppHash Actual=$actual"
        }
    }
    if ($ExpectedElectronHash) {
        $actual = Get-ModestyTreeHash -Path $ElectronDist
        if ($actual -ne $ExpectedElectronHash.ToLowerInvariant()) {
            throw "Electron runtime hash mismatch for $ElectronDist. Expected=$ExpectedElectronHash Actual=$actual"
        }
    }

    New-Item -ItemType Directory -Force -Path $InstallRoot | Out-Null
    $appDir = Join-Path $InstallRoot 'app'
    $runtimeDir = Join-Path $InstallRoot "electron-$electronVersion"

    # Runtime: copy to a staging folder and rename, so a half-copied runtime
    # is never used. Skipped when this version is already installed intact.
    $runtimeOk = $false
    if (Test-Path -LiteralPath (Join-Path $runtimeDir 'electron.exe')) {
        if ($ExpectedElectronHash) {
            $runtimeOk = ((Get-ModestyTreeHash -Path $runtimeDir) -eq $ExpectedElectronHash.ToLowerInvariant())
        } else {
            $runtimeOk = $true
        }
    }
    if (-not $runtimeOk) {
        $tmp = "$runtimeDir.staging"
        if (Test-Path -LiteralPath $tmp) { Remove-Item -LiteralPath $tmp -Recurse -Force }
        Invoke-ModestyRobocopy -Source $ElectronDist -Destination $tmp -ExtraArgs @('/E')
        if (Test-Path -LiteralPath $runtimeDir) { Remove-Item -LiteralPath $runtimeDir -Recurse -Force }
        Rename-Item -LiteralPath $tmp -NewName (Split-Path -Leaf $runtimeDir)
    }

    # App files are plain JS/HTML read at startup, so mirroring them under a
    # running window is safe; the new code loads on the next launch.
    Copy-ModestyDesktopApp -Source $AppSource -Destination $appDir

    $electronExe = Join-Path $runtimeDir 'electron.exe'
    $links = @($ShortcutDirs | Where-Object { $_ } | ForEach-Object { Join-Path $_ 'Modesty.lnk' })
    $shortcuts = @()
    if ($links.Count -gt 0) {
        $shortcuts = New-ModestyShortcuts -ElectronExe $electronExe -AppDir $appDir -Links $links
    }

    # Drop older runtimes; one still in use by an open window is kept and
    # removed on a later run.
    Get-ChildItem -LiteralPath $InstallRoot -Directory -Filter 'electron-*' |
        Where-Object { $_.FullName -ne $runtimeDir } |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Recurse -Force -ErrorAction SilentlyContinue }

    $state = [PSCustomObject]@{
        electron_version = $electronVersion
        electron_exe     = $electronExe
        app_dir          = $appDir
        shortcuts        = $links
        installed_at     = (Get-Date).ToUniversalTime().ToString('o')
    }
    [IO.File]::WriteAllText((Join-Path $InstallRoot 'install.json'), ($state | ConvertTo-Json -Depth 4), (New-Object System.Text.UTF8Encoding($false)))
    return $state
}

Export-ModuleMember -Function Get-ModestyTreeHash, Get-ModestyElectronVersion, Publish-ModestyDesktop, Install-ModestyDesktop
