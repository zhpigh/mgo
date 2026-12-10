<#
.SYNOPSIS
    mgo v2 installer & auto-discovery helper for Windows (PowerShell).
.DESCRIPTION
    Installs mgo.exe and mgo-desktop.exe from a GitHub Release zip, a local
    archive, or a local Cargo target\release build; configures user PATH;
    optionally installs skills\mgo-control\SKILL.md into standard AI Harness
    skill directories; checks optional platform tools (adb, scrcpy-server, hdc,
    ffmpeg); prints a ready-to-paste MCP JSON snippet; and immediately runs
    `mgo.exe doctor --json`.
.EXAMPLE
    .\scripts\install.ps1 -InstallSkill
.EXAMPLE
    .\scripts\install.ps1 -FromLocal .\target\release -InstallSkill
.EXAMPLE
    .\scripts\install.ps1 -Archive .\mgo-v2.0.0-alpha.1-x86_64-pc-windows-msvc.zip
#>

[CmdletBinding()]
param(
    [string]$Version = "latest",
    [string]$Repo = "zhpigh/mgo",
    [string]$InstallDir = $(if ($env:MGO_INSTALL_DIR) { $env:MGO_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\mgo\bin" }),
    [string]$FromLocal = "",
    [string]$Archive = "",
    [string]$Checksum = "",
    [switch]$AllowUnverified,
    [switch]$InstallSkill,
    [string]$SkillDir = $(if ($env:MGO_SKILL_DIR) { $env:MGO_SKILL_DIR } else { Join-Path $HOME ".agents\skills\mgo-control" }),
    [string]$DaemonUrl = $(if ($env:MGO_DAEMON_URL) { $env:MGO_DAEMON_URL } else { "http://127.0.0.1:17320" }),
    [switch]$NoPathUpdate,
    [switch]$NoDoctor,
    [switch]$DryRun,
    [switch]$Help
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

function Show-Usage {
    @'
mgo v2 Installer & Auto-Discover Script (Windows PowerShell)

Usage:
  .\scripts\install.ps1 [OPTIONS]

Install Sources (choose one; defaults to GitHub Release download):
  -Version <TAG>       Release tag to download from GitHub (default: latest)
  -Repo <OWNER/REPO>   GitHub repository slug (default: zhpigh/mgo)
  -Archive <PATH>      Install from a pre-downloaded release .zip archive
  -Checksum <SHA256>   Verify archive against an explicit SHA-256 hex digest
  -AllowUnverified     Explicit opt-in to skip SHA-256 verification if SHA256SUMS.txt is missing
  -FromLocal <DIR>     Install from a local Cargo build dir (e.g. .\target\release)

Destinations & Extras:
  -InstallDir <DIR>    Install directory for mgo.exe & mgo-desktop.exe
                       (default: %LOCALAPPDATA%\Programs\mgo\bin)
  -InstallSkill        Copy skills\mgo-control\SKILL.md to ~\.agents\skills\mgo-control\
  -SkillDir <DIR>      Custom AI harness skill directory (implies -InstallSkill)
  -DaemonUrl <URL>     Daemon URL for MCP snippet & doctor probe (default: http://127.0.0.1:17320)
  -NoPathUpdate        Skip adding InstallDir to the User PATH environment variable
  -NoDoctor            Skip running `mgo.exe doctor --json` after installation
  -DryRun              Print planned actions without downloading or modifying files
  -Help                Show this help message and exit
'@ | Write-Host
}

function Write-Info([string]$Message) {
    Write-Host "[mgo-install] $Message"
}

function Write-WarnMsg([string]$Message) {
    Write-Warning "[mgo-install] $Message"
}

function Test-ArchiveSha256([string]$FilePath, [string]$ExpectedHex) {
    $actual = (Get-FileHash -Algorithm SHA256 -Path $FilePath).Hash.ToLowerInvariant()
    $expected = $ExpectedHex.Trim().ToLowerInvariant()
    if ($actual -ne $expected) {
        throw "SHA-256 mismatch for $FilePath : expected $expected, got $actual"
    }
    Write-Info "Verified SHA-256: $actual"
}

function Resolve-LatestTag([string]$RepoSlug) {
    $apiUrl = "https://api.github.com/repos/$RepoSlug/releases/latest"
    try {
        $resp = Invoke-RestMethod -Uri $apiUrl -Headers @{ Accept = "application/vnd.github+json"; "User-Agent" = "mgo-install-ps1" }
        if (-not $resp.tag_name) {
            throw "Empty tag_name in response"
        }
        return [string]$resp.tag_name
    } catch {
        throw "Unable to resolve latest release tag from $apiUrl. Pass -Version <tag>, -Archive <zip>, or -FromLocal .\target\release. Details: $($_.Exception.Message)"
    }
}

function Find-OptionalTool([string[]]$Candidates, [string]$CommandName) {
    foreach ($candidate in $Candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            return $candidate
        }
    }
    if ($CommandName) {
        $cmd = Get-Command $CommandName -ErrorAction SilentlyContinue
        if ($cmd) {
            return $cmd.Source
        }
    }
    return $null
}

function Show-OptionalTools {
    Write-Info "Checking optional platform tools (read-only):"

    $adbCandidates = @()
    if ($env:ADB_BIN) { $adbCandidates += $env:ADB_BIN }
    if ($env:LOCALAPPDATA) { $adbCandidates += (Join-Path $env:LOCALAPPDATA "Android\Sdk\platform-tools\adb.exe") }
    $adb = Find-OptionalTool -Candidates $adbCandidates -CommandName "adb.exe"
    if ($adb) {
        Write-Host "  [ok]      adb           : $adb"
    } else {
        Write-Host "  [missing] adb           : optional (required for Windows -> Android link B4; install Android platform-tools)"
    }

    $scrcpyCandidates = @()
    if ($env:MGO_SCRCPY_SERVER) { $scrcpyCandidates += $env:MGO_SCRCPY_SERVER }
    $scrcpy = Find-OptionalTool -Candidates $scrcpyCandidates -CommandName $null
    if ($scrcpy) {
        Write-Host "  [ok]      scrcpy-server : $scrcpy"
    } else {
        Write-Host "  [missing] scrcpy-server : optional (required for Android live mirror; set MGO_SCRCPY_SERVER)"
    }

    Write-Host "  [n/a]     xcdevice      : macOS only (Windows -> iOS B6 fails closed locally or uses RemotePeerBackend)"

    $hdcCandidates = @()
    if ($env:HDC_BIN) { $hdcCandidates += $env:HDC_BIN }
    $hdc = Find-OptionalTool -Candidates $hdcCandidates -CommandName "hdc.exe"
    if ($hdc) {
        Write-Host "  [ok]      hdc           : $hdc"
    } else {
        Write-Host "  [missing] hdc           : optional (required for Windows -> HarmonyOS link B7; set HDC_BIN or add hdc.exe to PATH)"
    }

    $ffmpeg = Find-OptionalTool -Candidates @() -CommandName "ffmpeg.exe"
    if ($ffmpeg) {
        Write-Host "  [ok]      ffmpeg        : $ffmpeg"
    } else {
        Write-Host "  [missing] ffmpeg        : optional (used for H.264 RGBA snapshot fallback)"
    }
}

function Update-UserPath([string]$TargetDir) {
    if ($NoPathUpdate) {
        Write-Info "Skipping User PATH update (-NoPathUpdate)."
        return
    }
    if ($DryRun) {
        Write-Info "[dry-run] Would ensure $TargetDir is present in User PATH."
        return
    }

    $normalizedTarget = $TargetDir.TrimEnd('\')
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $entries = @()
    if ($userPath) {
        $entries = @($userPath -split ';' | Where-Object { $_ -and $_.Trim() -ne "" })
    }
    $alreadyPresent = $false
    foreach ($entry in $entries) {
        if ($entry.TrimEnd('\').Equals($normalizedTarget, [System.StringComparison]::OrdinalIgnoreCase)) {
            $alreadyPresent = $true
            break
        }
    }

    if (-not $alreadyPresent) {
        $newPath = if ($entries.Count -gt 0) { ($entries + $normalizedTarget) -join ';' } else { $normalizedTarget }
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
        Write-Info "Added $normalizedTarget to User PATH (new terminals will pick it up automatically)."
    } else {
        Write-Info "$normalizedTarget is already in User PATH."
    }

    $sessionEntries = @($env:Path -split ';' | Where-Object { $_ })
    $inSession = $false
    foreach ($entry in $sessionEntries) {
        if ($entry.TrimEnd('\').Equals($normalizedTarget, [System.StringComparison]::OrdinalIgnoreCase)) {
            $inSession = $true
            break
        }
    }
    if (-not $inSession) {
        $env:Path = "$normalizedTarget;$env:Path"
    }
}

function Show-McpSnippet([string]$MgoExePath, [string]$Url) {
    $snippetObj = [ordered]@{
        mcpServers = [ordered]@{
            mgo = [ordered]@{
                command = $MgoExePath
                args    = @("mcp", "--daemon-url", $Url)
            }
        }
    }
    Write-Host ""
    Write-Host "Ready-to-paste MCP configuration (Claude Code / Claude Desktop / Antigravity / Codex / Cursor):"
    Write-Host ($snippetObj | ConvertTo-Json -Depth 5)
}

if ($Help) {
    Show-Usage
    exit 0
}

if ($FromLocal -and $Archive) {
    throw "Specify only one of -FromLocal or -Archive."
}

if ($PSBoundParameters.ContainsKey("SkillDir")) {
    $InstallSkill = $true
}

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent $scriptDir
$targetTriple = "x86_64-pc-windows-msvc"
$tmpDir = $null

$srcMgo = $null
$srcDesktop = $null
$srcSkill = $null

try {
    Write-Info "Host detected: windows ($targetTriple)"

    if ($FromLocal) {
        if ($DryRun) {
            Write-Info "[dry-run] Would install mgo.exe and mgo-desktop.exe from $FromLocal"
        } else {
            if (-not (Test-Path -LiteralPath $FromLocal -PathType Container)) {
                throw "Local build directory not found: $FromLocal (run 'cargo build --release -p mgo-cli -p mgo-desktop' first)"
            }
            $srcMgo = Join-Path $FromLocal "mgo.exe"
            $srcDesktop = Join-Path $FromLocal "mgo-desktop.exe"
            $repoSkill = Join-Path $repoRoot "skills\mgo-control\SKILL.md"
            if (Test-Path -LiteralPath $repoSkill -PathType Leaf) {
                $srcSkill = $repoSkill
            }
        }
    } elseif ($Archive) {
        if ($DryRun) {
            Write-Info "[dry-run] Would extract $Archive"
        } else {
            if (-not (Test-Path -LiteralPath $Archive -PathType Leaf)) {
                throw "Archive not found: $Archive"
            }
            if ($Checksum) {
                Test-ArchiveSha256 -FilePath $Archive -ExpectedHex $Checksum
            } else {
                $archiveBase = [System.IO.Path]::GetFileName($Archive)
                $adjSums = Join-Path (Split-Path -Parent (Resolve-Path -LiteralPath $Archive).Path) "SHA256SUMS.txt"
                $expectedHash = $null
                if (Test-Path -LiteralPath $adjSums -PathType Leaf) {
                    $matchLine = Get-Content -Path $adjSums | Where-Object { $_ -match ("(\s|\*)" + [regex]::Escape($archiveBase) + "$") } | Select-Object -First 1
                    if ($matchLine) {
                        $expectedHash = ($matchLine -split '\s+')[0]
                    }
                }
                if ($expectedHash) {
                    Test-ArchiveSha256 -FilePath $Archive -ExpectedHex $expectedHash
                } elseif ($AllowUnverified) {
                    Write-WarnMsg "No -Checksum or adjacent SHA256SUMS.txt entry for $archiveBase; continuing due to -AllowUnverified."
                } else {
                    throw "No -Checksum or adjacent SHA256SUMS.txt entry for $archiveBase; refusing unverified archive (pass -Checksum <sha256> or -AllowUnverified to override)."
                }
            }
            $tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("mgo-install-" + [System.Guid]::NewGuid().ToString("N"))
            New-Item -ItemType Directory -Path $tmpDir -Force | Out-Null
            Expand-Archive -Path $Archive -DestinationPath $tmpDir -Force
            $mgoItem = Get-ChildItem -Path $tmpDir -Recurse -Filter "mgo.exe" -File | Select-Object -First 1
            if ($mgoItem) { $srcMgo = $mgoItem.FullName }
            $desktopItem = Get-ChildItem -Path $tmpDir -Recurse -Filter "mgo-desktop.exe" -File | Select-Object -First 1
            if ($desktopItem) { $srcDesktop = $desktopItem.FullName }
            $skillItem = Get-ChildItem -Path $tmpDir -Recurse -Filter "SKILL.md" -File | Select-Object -First 1
            if ($skillItem) { $srcSkill = $skillItem.FullName }
        }
    } else {
        $tag = $Version
        if ($tag -eq "latest") {
            if ($DryRun) {
                $tag = "<latest-release-tag>"
            } else {
                $tag = Resolve-LatestTag -RepoSlug $Repo
            }
        }
        $archiveName = "mgo-$tag-$targetTriple.zip"
        $baseUrl = "https://github.com/$Repo/releases/download/$tag"
        $archiveUrl = "$baseUrl/$archiveName"
        $sumsUrl = "$baseUrl/SHA256SUMS.txt"

        if ($DryRun) {
            Write-Info "[dry-run] Would download $archiveUrl"
            Write-Info "[dry-run] Would download & verify $sumsUrl"
        } else {
            $tmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("mgo-install-" + [System.Guid]::NewGuid().ToString("N"))
            New-Item -ItemType Directory -Path $tmpDir -Force | Out-Null
            $zipPath = Join-Path $tmpDir $archiveName
            $sumsPath = Join-Path $tmpDir "SHA256SUMS.txt"

            Write-Info "Downloading $archiveUrl..."
            Invoke-WebRequest -Uri $archiveUrl -OutFile $zipPath -UseBasicParsing

            if ($Checksum) {
                Test-ArchiveSha256 -FilePath $zipPath -ExpectedHex $Checksum
            } else {
                $sumsDownloaded = $false
                try {
                    Invoke-WebRequest -Uri $sumsUrl -OutFile $sumsPath -UseBasicParsing
                    $sumsDownloaded = $true
                } catch {
                    $sumsDownloaded = $false
                }

                if ($sumsDownloaded) {
                    $matchLine = Get-Content -Path $sumsPath | Where-Object { $_ -match ("(\s|\*)" + [regex]::Escape($archiveName) + "$") } | Select-Object -First 1
                    if ($matchLine) {
                        $expectedHash = ($matchLine -split '\s+')[0]
                        Test-ArchiveSha256 -FilePath $zipPath -ExpectedHex $expectedHash
                    } elseif ($AllowUnverified) {
                        Write-WarnMsg "SHA256SUMS.txt did not contain $archiveName; continuing due to -AllowUnverified."
                    } else {
                        throw "SHA256SUMS.txt did not contain an entry for $archiveName; refusing unverified archive (pass -Checksum <sha256> or -AllowUnverified to override)."
                    }
                } elseif ($AllowUnverified) {
                    Write-WarnMsg "SHA256SUMS.txt not found at $sumsUrl; continuing due to -AllowUnverified."
                } else {
                    throw "SHA256SUMS.txt not found at $sumsUrl; refusing unverified download (pass -Checksum <sha256> or -AllowUnverified to override)."
                }
            }

            $extractDir = Join-Path $tmpDir "extract"
            Expand-Archive -Path $zipPath -DestinationPath $extractDir -Force
            $mgoItem = Get-ChildItem -Path $extractDir -Recurse -Filter "mgo.exe" -File | Select-Object -First 1
            if ($mgoItem) { $srcMgo = $mgoItem.FullName }
            $desktopItem = Get-ChildItem -Path $extractDir -Recurse -Filter "mgo-desktop.exe" -File | Select-Object -First 1
            if ($desktopItem) { $srcDesktop = $desktopItem.FullName }
            $skillItem = Get-ChildItem -Path $extractDir -Recurse -Filter "SKILL.md" -File | Select-Object -First 1
            if ($skillItem) { $srcSkill = $skillItem.FullName }
        }
    }

    $destMgo = Join-Path $InstallDir "mgo.exe"
    $destDesktop = Join-Path $InstallDir "mgo-desktop.exe"

    if ($DryRun) {
        Write-Info "[dry-run] Would install mgo.exe and mgo-desktop.exe into $InstallDir"
    } else {
        if (-not $srcMgo -or -not (Test-Path -LiteralPath $srcMgo -PathType Leaf)) {
            throw "Binary 'mgo.exe' not found in install source."
        }
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
        Copy-Item -LiteralPath $srcMgo -Destination $destMgo -Force
        Write-Info "Installed $destMgo"

        if ($srcDesktop -and (Test-Path -LiteralPath $srcDesktop -PathType Leaf)) {
            Copy-Item -LiteralPath $srcDesktop -Destination $destDesktop -Force
            Write-Info "Installed $destDesktop"
        } else {
            Write-WarnMsg "Binary 'mgo-desktop.exe' was not present in source; installed 'mgo.exe' only."
        }
    }

    if ($InstallSkill) {
        if ($DryRun) {
            Write-Info "[dry-run] Would copy skills\mgo-control\SKILL.md to $(Join-Path $SkillDir 'SKILL.md')"
        } else {
            if (-not $srcSkill) {
                $fallbackSkill = Join-Path $repoRoot "skills\mgo-control\SKILL.md"
                if (Test-Path -LiteralPath $fallbackSkill -PathType Leaf) {
                    $srcSkill = $fallbackSkill
                }
            }
            if (-not $srcSkill -or -not (Test-Path -LiteralPath $srcSkill -PathType Leaf)) {
                throw "skills\mgo-control\SKILL.md not found in release bundle or local repo."
            }
            New-Item -ItemType Directory -Path $SkillDir -Force | Out-Null
            Copy-Item -LiteralPath $srcSkill -Destination (Join-Path $SkillDir "SKILL.md") -Force
            Write-Info "Installed AI Harness skill -> $(Join-Path $SkillDir 'SKILL.md')"
        }
    }

    Update-UserPath -TargetDir $InstallDir
    Show-OptionalTools
    Show-McpSnippet -MgoExePath $destMgo -Url $DaemonUrl

    if ($NoDoctor) {
        Write-Info "Skipping auto-discovery doctor check (-NoDoctor)."
    } elseif ($DryRun) {
        Write-Info "[dry-run] Would execute: `"$destMgo`" --daemon-url `"$DaemonUrl`" doctor --json"
    } else {
        Write-Host ""
        Write-Info "Running auto-discovery check: $destMgo doctor --json"
        & $destMgo --daemon-url $DaemonUrl doctor --json
        if ($LASTEXITCODE -ne 0) {
            throw "mgo doctor --json exited with code $LASTEXITCODE"
        }
    }
} finally {
    if ($tmpDir -and (Test-Path -LiteralPath $tmpDir)) {
        Remove-Item -LiteralPath $tmpDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
