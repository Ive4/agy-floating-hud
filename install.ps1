<#
.SYNOPSIS
    Build/download and install AGY Floating HUD for Antigravity Desktop on Windows.

.DESCRIPTION
    Compatible with Windows PowerShell 5.1 and PowerShell 7+.
    Resolves bin\agy-floating-hud.exe (up-to-date local binary -> GitHub Release zip
    with SHA256 verification -> local cargo build --release fallback), installs to
    %USERPROFILE%\.gemini\config\plugins\agy-floating-hud, patches the installed
    hooks.json to invoke "bin\\agy-floating-hud.exe hook", and launches the HUD cleanly.

.PARAMETER Copy
    Copy plugin files into %USERPROFILE%\.gemini\config\plugins\agy-floating-hud (default on Windows).

.PARAMETER Link
    Create a directory junction at %USERPROFILE%\.gemini\config\plugins\agy-floating-hud.

.PARAMETER Rebuild
    Force compiling bin\agy-floating-hud.exe locally via cargo build --release.

.PARAMETER Source
    Skip prebuilt GitHub Release download (use local binary or cargo build --release).

.PARAMETER NoLaunch
    Do not auto-start agy-floating-hud.exe after install.

.PARAMETER Uninstall
    Stop running agy-floating-hud.exe and remove the installed plugin directory.

.PARAMETER Help
    Show usage information.
#>
[CmdletBinding()]
param(
    [switch]$Copy,
    [switch]$Link,
    [switch]$Rebuild,
    [switch]$Source,
    [switch]$NoLaunch,
    [switch]$Uninstall,
    [switch]$Help
)

$ErrorActionPreference = 'Stop'

function Show-Usage {
    @"
Usage: .\install.ps1 [OPTIONS]

Build/download and install AGY Floating HUD for Antigravity Desktop (Windows).

Options:
  -Copy        Copy plugin files into %USERPROFILE%\.gemini\config\plugins\agy-floating-hud (default)
  -Link        Create a directory junction instead of copying
  -Rebuild     Force compiling bin\agy-floating-hud.exe locally via cargo build --release
  -Source      Skip prebuilt GitHub Release download (use local binary or cargo build)
  -NoLaunch    Do not auto-start agy-floating-hud.exe after install
  -Uninstall   Stop helper and remove installed plugin directory
  -Help        Show this help message
"@
}

if ($Help) {
    Show-Usage
    exit 0
}

if ($Copy -and $Link) {
    throw "Options -Copy and -Link are mutually exclusive."
}

$Mode = 'copy'
if ($Link) {
    $Mode = 'link'
}

function Join-Paths {
    param([Parameter(Mandatory = $true)][string[]]$Parts)
    $result = $Parts[0]
    for ($i = 1; $i -lt $Parts.Length; $i++) {
        $result = Join-Path $result $Parts[$i]
    }
    return $result
}

$PluginName = 'agy-floating-hud'
$ReleaseRepo = 'Ive4/agy-floating-hud'
if (-not [string]::IsNullOrWhiteSpace($env:AGY_HUD_RELEASE_REPO)) {
    $ReleaseRepo = $env:AGY_HUD_RELEASE_REPO.Trim()
}
$ReleaseTag = ''
if (-not [string]::IsNullOrWhiteSpace($env:AGY_HUD_RELEASE_TAG)) {
    $ReleaseTag = $env:AGY_HUD_RELEASE_TAG.Trim()
}

$ScriptDir = $PSScriptRoot
$PluginsDir = Join-Paths @($env:USERPROFILE, '.gemini', 'config', 'plugins')
$TargetDir = Join-Path $PluginsDir $PluginName
$DataDir = Join-Paths @($env:USERPROFILE, '.gemini', 'antigravity', 'plugin_data', $PluginName)

function Read-PidFromJsonFile {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) {
        return 0
    }
    try {
        $obj = Get-Content -LiteralPath $Path -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($null -ne $obj -and $null -ne $obj.pid) {
            return [int]$obj.pid
        }
    } catch {
        # Ignore unreadable or partial status JSON
    }
    return 0
}

function Stop-ProcessGracefullyById {
    param([int]$ProcessId)
    if ($ProcessId -le 1) {
        return
    }
    try {
        $proc = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
        if ($null -ne $proc) {
            try {
                if ($proc.MainWindowHandle -ne [IntPtr]::Zero) {
                    $null = $proc.CloseMainWindow()
                    $null = $proc.WaitForExit(500)
                }
            } catch {
                # Fall through to Stop-Process
            }
            if (-not $proc.HasExited) {
                Stop-Process -Id $ProcessId -Force -ErrorAction SilentlyContinue
                try {
                    $null = $proc.WaitForExit(1500)
                } catch {
                    # Ignore
                }
            }
        }
    } catch {
        # Ignore already exited process
    }
}

function Stop-ExistingHud {
    $helperPid = Read-PidFromJsonFile (Join-Path $DataDir 'helper_status.json')
    if ($helperPid -gt 1) {
        Stop-ProcessGracefullyById -ProcessId $helperPid
    }
    $procs = Get-Process -Name 'agy-floating-hud' -ErrorAction SilentlyContinue
    if ($null -ne $procs) {
        foreach ($p in $procs) {
            Stop-ProcessGracefullyById -ProcessId $p.Id
        }
    }
}

function Stop-ExistingSidecar {
    $fbPid = Read-PidFromJsonFile (Join-Path $DataDir 'fast_bridge.json')
    if ($fbPid -gt 1) {
        Stop-ProcessGracefullyById -ProcessId $fbPid
    }
}

function Remove-TargetDirSafely {
    param([string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) {
        return
    }
    $item = Get-Item -LiteralPath $Path -Force
    $isReparse = ($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0
    if ($isReparse) {
        # Remove junction/symlink itself without recursing into target repository
        [System.IO.Directory]::Delete($Path, $false)
    } else {
        Remove-Item -LiteralPath $Path -Recurse -Force
    }
}

if ($Uninstall) {
    Stop-ExistingHud
    Remove-TargetDirSafely -Path $TargetDir
    Write-Host "Stopped agy-floating-hud.exe and removed $TargetDir"
    exit 0
}

function Test-BinaryUpToDate {
    param([string]$BinPath)
    if (-not (Test-Path -LiteralPath $BinPath -PathType Leaf)) {
        return $false
    }
    $binTime = (Get-Item -LiteralPath $BinPath).LastWriteTimeUtc
    $cargoToml = Join-Path $ScriptDir 'Cargo.toml'
    $cratesDir = Join-Path $ScriptDir 'crates'
    if ((Test-Path -LiteralPath $cargoToml) -and (Test-Path -LiteralPath $cratesDir)) {
        if ((Get-Item -LiteralPath $cargoToml).LastWriteTimeUtc -gt $binTime) {
            return $false
        }
        $cargoLock = Join-Path $ScriptDir 'Cargo.lock'
        if ((Test-Path -LiteralPath $cargoLock) -and ((Get-Item -LiteralPath $cargoLock).LastWriteTimeUtc -gt $binTime)) {
            return $false
        }
        $newer = Get-ChildItem -LiteralPath $cratesDir -Recurse -File -ErrorAction SilentlyContinue |
            Where-Object { ($_.Extension -eq '.rs' -or $_.Name -eq 'Cargo.toml') -and $_.LastWriteTimeUtc -gt $binTime } |
            Select-Object -First 1
        if ($null -ne $newer) {
            return $false
        }
    }
    return $true
}

function Install-PrebuiltBinary {
    param([string]$DestBin)

    $asset = 'agy-floating-hud-x86_64-pc-windows-msvc.zip'
    if ([string]::IsNullOrWhiteSpace($ReleaseTag)) {
        $baseUrl = "https://github.com/$ReleaseRepo/releases/latest/download"
    } else {
        $baseUrl = "https://github.com/$ReleaseRepo/releases/download/$ReleaseTag"
    }

    $tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("agy-floating-hud-" + [System.Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmpDir -Force | Out-Null

    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

        $zipPath = Join-Path $tmpDir $asset
        $sumsPath = Join-Path $tmpDir 'SHA256SUMS.txt'

        Write-Host "Downloading prebuilt binary $asset from $ReleaseRepo..."
        Invoke-WebRequest -Uri "$baseUrl/$asset" -OutFile $zipPath -UseBasicParsing
        Invoke-WebRequest -Uri "$baseUrl/SHA256SUMS.txt" -OutFile $sumsPath -UseBasicParsing

        $expectedHash = $null
        $lines = Get-Content -LiteralPath $sumsPath -Encoding UTF8
        foreach ($line in $lines) {
            if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
                if ($Matches[2].Trim() -eq $asset) {
                    $expectedHash = $Matches[1].ToLowerInvariant()
                    break
                }
            }
        }

        if ([string]::IsNullOrWhiteSpace($expectedHash)) {
            Write-Warning "SHA256SUMS.txt does not contain a valid checksum for $asset."
            return $false
        }

        $actualHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualHash -ne $expectedHash) {
            Write-Warning "SHA256 mismatch for $asset (expected $expectedHash, got $actualHash)."
            return $false
        }

        $extractDir = Join-Path $tmpDir 'extract'
        Expand-Archive -LiteralPath $zipPath -DestinationPath $extractDir -Force

        $extractedExe = Get-ChildItem -LiteralPath $extractDir -Recurse -File -Filter 'agy-floating-hud.exe' | Select-Object -First 1
        if ($null -eq $extractedExe) {
            Write-Warning "Archive $asset did not contain agy-floating-hud.exe."
            return $false
        }

        Stop-ExistingHud
        $destDir = Split-Path -Parent $DestBin
        if (-not (Test-Path -LiteralPath $destDir)) {
            New-Item -ItemType Directory -Path $destDir -Force | Out-Null
        }
        Copy-Item -LiteralPath $extractedExe.FullName -Destination $DestBin -Force
        (Get-Item -LiteralPath $DestBin).LastWriteTimeUtc = [DateTime]::UtcNow
        Write-Host "Verified SHA256 and installed $DestBin"
        return $true
    } catch {
        Write-Warning "Prebuilt download failed: $($_.Exception.Message)"
        return $false
    } finally {
        if (Test-Path -LiteralPath $tmpDir) {
            Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

function Build-FromSource {
    param([string]$DestBin)

    $cargoCmd = Get-Command cargo -ErrorAction SilentlyContinue
    if ($null -eq $cargoCmd) {
        throw "cargo is required to build from source. Install Rust from https://rustup.rs and retry."
    }

    Write-Host "Building AGY Floating HUD from source (cargo build --release)..."
    Push-Location $ScriptDir
    try {
        & cargo build --release
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }

    $builtExe = Join-Paths @($ScriptDir, 'target', 'release', 'agy-floating-hud.exe')
    if (-not (Test-Path -LiteralPath $builtExe -PathType Leaf)) {
        throw "Expected release binary at $builtExe was not produced."
    }

    Stop-ExistingHud
    $destDir = Split-Path -Parent $DestBin
    if (-not (Test-Path -LiteralPath $destDir)) {
        New-Item -ItemType Directory -Path $destDir -Force | Out-Null
    }
    Copy-Item -LiteralPath $builtExe -Destination $DestBin -Force
    Write-Host "Built $DestBin"
}

function Copy-PluginTree {
    param(
        [string]$SourceRoot,
        [string]$DestRoot
    )

    $excludedDirs = @('.git', 'target', '__pycache__', 'AgyFloatingHud.app')
    $excludedFiles = @('.DS_Store')

    if (-not (Test-Path -LiteralPath $DestRoot)) {
        New-Item -ItemType Directory -Path $DestRoot -Force | Out-Null
    }

    $entries = Get-ChildItem -LiteralPath $SourceRoot -Force
    foreach ($entry in $entries) {
        if ($entry.PSIsContainer) {
            if ($excludedDirs -contains $entry.Name) {
                continue
            }
            Copy-PluginTree -SourceRoot $entry.FullName -DestRoot (Join-Path $DestRoot $entry.Name)
        } else {
            if ($excludedFiles -contains $entry.Name) {
                continue
            }
            Copy-Item -LiteralPath $entry.FullName -Destination (Join-Path $DestRoot $entry.Name) -Force
        }
    }
}

function Update-HookCommandsRecursive {
    param(
        $Node,
        [string]$NewCommand
    )
    if ($null -eq $Node) {
        return
    }
    if ($Node -is [PSCustomObject]) {
        foreach ($prop in $Node.PSObject.Properties) {
            if ($prop.Name -eq 'command' -and $prop.Value -is [string]) {
                $prop.Value = $NewCommand
            } else {
                Update-HookCommandsRecursive -Node $prop.Value -NewCommand $NewCommand
            }
        }
        return
    }
    if ($Node -is [System.Collections.IEnumerable] -and -not ($Node -is [string])) {
        foreach ($item in $Node) {
            Update-HookCommandsRecursive -Node $item -NewCommand $NewCommand
        }
    }
}

function Patch-InstalledHooksJson {
    param([string]$HooksPath)
    if (-not (Test-Path -LiteralPath $HooksPath -PathType Leaf)) {
        throw "hooks.json not found at $HooksPath"
    }
    $parsed = Get-Content -LiteralPath $HooksPath -Raw -Encoding UTF8 | ConvertFrom-Json
    Update-HookCommandsRecursive -Node $parsed -NewCommand 'bin\agy-floating-hud.exe hook'
    $serialized = ($parsed | ConvertTo-Json -Depth 16) + "`n"
    # Validate serialized output is strictly valid JSON before writing
    $null = $serialized | ConvertFrom-Json
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($HooksPath, $serialized, $utf8NoBom)
}

$BinPath = Join-Paths @($ScriptDir, 'bin', 'agy-floating-hud.exe')

if ((-not $Rebuild) -and (Test-BinaryUpToDate -BinPath $BinPath)) {
    Write-Host "Using up-to-date binary: $BinPath"
} else {
    $resolved = $false
    if ((-not $Rebuild) -and (-not $Source)) {
        $resolved = Install-PrebuiltBinary -DestBin $BinPath
        if (-not $resolved) {
            Write-Host "Prebuilt download unavailable; falling back to local cargo build..."
        }
    }
    if (-not $resolved) {
        Build-FromSource -DestBin $BinPath
    }
}

New-Item -ItemType Directory -Path $PluginsDir -Force | Out-Null
New-Item -ItemType Directory -Path $DataDir -Force | Out-Null

Stop-ExistingSidecar
Stop-ExistingHud
Start-Sleep -Milliseconds 200
Remove-TargetDirSafely -Path $TargetDir

if ($Mode -eq 'link') {
    New-Item -ItemType Junction -Path $TargetDir -Target $ScriptDir | Out-Null
    Write-Host "Linked junction $TargetDir -> $ScriptDir"
    Write-Host "Note: -Link shares repository hooks.json directly. Use -Copy (default) on Windows to tailor hooks.json to bin\agy-floating-hud.exe hook."
} else {
    Copy-PluginTree -SourceRoot $ScriptDir -DestRoot $TargetDir
    Patch-InstalledHooksJson -HooksPath (Join-Path $TargetDir 'hooks.json')
    Write-Host "Copied $ScriptDir -> $TargetDir (patched installed hooks.json for Windows)"
}

if (-not $NoLaunch) {
    $InstalledExe = Join-Paths @($TargetDir, 'bin', 'agy-floating-hud.exe')
    if (Test-Path -LiteralPath $InstalledExe -PathType Leaf) {
        Start-Process -FilePath $InstalledExe -WorkingDirectory $TargetDir -WindowStyle Hidden
        Write-Host "Launched AGY Floating HUD on desktop (right-click HUD or system tray icon to configure)."
    }
}
