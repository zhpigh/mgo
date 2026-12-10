<#
.SYNOPSIS
    Native pure-Rust Windows desktop bundle builder for mgo (zero external dependencies).
.DESCRIPTION
    Packages compiled mgo.exe and mgo-desktop.exe binaries together with a
    clean-room minimalist dark-obsidian rounded-bezel mgo.ico (generated in pure
    PowerShell as multi-resolution PNG-in-ICO bytes with zero external tools),
    plus install-desktop.ps1 and uninstall-desktop.ps1 helpers that create and
    remove a Start Menu mgo.lnk shortcut pointing to `mgo.exe ui` with mgo.ico.
.EXAMPLE
    .\scripts\package-windows-desktop.ps1
.EXAMPLE
    .\scripts\package-windows-desktop.ps1 -BinDir .\target\x86_64-pc-windows-msvc\release -OutDir .\dist -Version v2.0.0-alpha.1 -Arch x86_64
.EXAMPLE
    .\scripts\package-windows-desktop.ps1 -BinDir .\target\release -OutDir .\dist -DirOnly
#>

[CmdletBinding()]
param(
    [string]$BinDir = "",
    [string]$OutDir = "",
    [string]$Version = "",
    [string]$Arch = "",
    [switch]$DirOnly,
    [switch]$Help
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

function Show-Usage {
    @'
mgo Native Windows Desktop Bundle Builder (Pure Rust + GPU, zero external tools)

Usage:
  .\scripts\package-windows-desktop.ps1 [OPTIONS]

Options:
  -BinDir <DIR>     Directory containing mgo.exe and mgo-desktop.exe
                    (default: target\release)
  -OutDir <DIR>     Output directory for the versioned zip or staged directory
                    (default: dist)
  -Version <VER>    Package version string matching ^[0-9A-Za-z][0-9A-Za-z._+-]{0,63}$
                    (default: read from Cargo.toml)
  -Arch <ARCH>      Target architecture label: x86_64 or arm64
                    (default: detected host architecture)
  -DirOnly          Write staged directory instead of .zip archive
  -Help             Show this help message and exit

Output:
  Default:   <OutDir>\mgo-<Version>-windows-<Arch>-desktop.zip
  -DirOnly:  <OutDir>\mgo-<Version>-windows-<Arch>-desktop\
'@ | Write-Host
}

function Write-Info([string]$Message) {
    Write-Host "[mgo-win-package] $Message"
}

function Read-WorkspaceVersion([string]$RepoRoot) {
    $cargoToml = Join-Path $RepoRoot "Cargo.toml"
    if (Test-Path -LiteralPath $cargoToml -PathType Leaf) {
        $inSection = $false
        foreach ($line in (Get-Content -LiteralPath $cargoToml -Encoding UTF8)) {
            if ($line -match '^\s*\[workspace\.package\]\s*$') {
                $inSection = $true
                continue
            }
            if ($line -match '^\s*\[') {
                $inSection = $false
                continue
            }
            if ($inSection -and $line -match '^\s*version\s*=\s*"([^"]+)"') {
                return $Matches[1]
            }
        }
    }
    return "2.0.0-alpha.1"
}

function Get-DefaultArch {
    $raw = $env:PROCESSOR_ARCHITECTURE
    if ($raw -and $raw.Trim().ToUpperInvariant() -eq "ARM64") {
        return "arm64"
    }
    return "x86_64"
}

function Assert-ValidVersion([string]$Value) {
    if ([string]::IsNullOrEmpty($Value) -or
        $Value -match '[\x00-\x1F\x7F]' -or
        $Value -cnotmatch '^[0-9A-Za-z][0-9A-Za-z._+-]{0,63}\z') {
        throw "Invalid -Version '$Value': must match ^[0-9A-Za-z][0-9A-Za-z._+-]{0,63}$ with no control characters or whitespace"
    }
}

function Assert-ValidArch([string]$Value) {
    if ([string]::IsNullOrEmpty($Value) -or
        $Value -match '[\x00-\x1F\x7F]' -or
        $Value -cnotmatch '^(x86_64|arm64)\z') {
        throw "Invalid -Arch '$Value': must be 'x86_64' or 'arm64'"
    }
}

function Resolve-AbsolutePath([string]$PathValue) {
    if ([System.IO.Path]::IsPathRooted($PathValue)) {
        return [System.IO.Path]::GetFullPath($PathValue)
    }
    return [System.IO.Path]::GetFullPath((Join-Path (Get-Location).Path $PathValue))
}

# Precomputed IEEE 802.3 CRC-32 lookup table using int64 to avoid signed-32 shift issues
# across both Windows PowerShell 5.1 and PowerShell 7+.
$script:Crc32Table = New-Object int64[] 256
for ($n = 0; $n -lt 256; $n++) {
    [int64]$c = $n
    for ($k = 0; $k -lt 8; $k++) {
        if (($c -band 1L) -ne 0L) {
            $c = (($c -shr 1) -bxor 0xEDB88320L) -band 0xFFFFFFFFL
        } else {
            $c = ($c -shr 1) -band 0xFFFFFFFFL
        }
    }
    $script:Crc32Table[$n] = $c
}

function Get-Crc32([byte[]]$Bytes) {
    [int64]$crc = 0xFFFFFFFFL
    $table = $script:Crc32Table
    $len = $Bytes.Length
    for ($i = 0; $i -lt $len; $i++) {
        $idx = [int](($crc -bxor [int64]$Bytes[$i]) -band 0xFFL)
        $crc = ($table[$idx] -bxor ($crc -shr 8)) -band 0xFFFFFFFFL
    }
    return (($crc -bxor 0xFFFFFFFFL) -band 0xFFFFFFFFL)
}

function Write-UInt32BE([System.IO.MemoryStream]$Stream, [int64]$Value) {
    $Stream.WriteByte([byte](($Value -shr 24) -band 0xFFL))
    $Stream.WriteByte([byte](($Value -shr 16) -band 0xFFL))
    $Stream.WriteByte([byte](($Value -shr 8) -band 0xFFL))
    $Stream.WriteByte([byte]($Value -band 0xFFL))
}

function Write-UInt16LE([System.IO.MemoryStream]$Stream, [int]$Value) {
    $Stream.WriteByte([byte]($Value -band 0xFF))
    $Stream.WriteByte([byte](($Value -shr 8) -band 0xFF))
}

function Write-UInt32LE([System.IO.MemoryStream]$Stream, [int64]$Value) {
    $Stream.WriteByte([byte]($Value -band 0xFFL))
    $Stream.WriteByte([byte](($Value -shr 8) -band 0xFFL))
    $Stream.WriteByte([byte](($Value -shr 16) -band 0xFFL))
    $Stream.WriteByte([byte](($Value -shr 24) -band 0xFFL))
}

function ConvertTo-ZlibBytes([byte[]]$InputBytes) {
    $deflateMs = New-Object System.IO.MemoryStream
    try {
        $deflate = New-Object System.IO.Compression.DeflateStream(
            $deflateMs,
            [System.IO.Compression.CompressionMode]::Compress,
            $true
        )
        try {
            $deflate.Write($InputBytes, 0, $InputBytes.Length)
        } finally {
            $deflate.Dispose()
        }
        $compressed = $deflateMs.ToArray()
    } finally {
        $deflateMs.Dispose()
    }

    # RFC 1950 Adler-32 checksum over uncompressed scanlines.
    [int64]$s1 = 1
    [int64]$s2 = 0
    $len = $InputBytes.Length
    $pos = 0
    while ($pos -lt $len) {
        $end = $pos + 5552
        if ($end -gt $len) { $end = $len }
        while ($pos -lt $end) {
            $s1 += [int64]$InputBytes[$pos]
            $s2 += $s1
            $pos++
        }
        $s1 = $s1 % 65521L
        $s2 = $s2 % 65521L
    }
    [int64]$adler = (($s2 -shl 16) -bor $s1) -band 0xFFFFFFFFL

    $out = New-Object byte[] (2 + $compressed.Length + 4)
    $out[0] = 0x78
    $out[1] = 0x9C
    [System.Buffer]::BlockCopy($compressed, 0, $out, 2, $compressed.Length)
    $tail = 2 + $compressed.Length
    $out[$tail]     = [byte](($adler -shr 24) -band 0xFFL)
    $out[$tail + 1] = [byte](($adler -shr 16) -band 0xFFL)
    $out[$tail + 2] = [byte](($adler -shr 8) -band 0xFFL)
    $out[$tail + 3] = [byte]($adler -band 0xFFL)
    return ,$out
}

function Write-PngChunk([System.IO.MemoryStream]$Stream, [string]$ChunkType, [byte[]]$Data) {
    $typeBytes = [System.Text.Encoding]::ASCII.GetBytes($ChunkType)
    if ($typeBytes.Length -ne 4) {
        throw "Invalid PNG chunk type: $ChunkType"
    }
    $dataLen = $Data.Length
    Write-UInt32BE -Stream $Stream -Value ([int64]$dataLen)
    $Stream.Write($typeBytes, 0, 4)
    if ($dataLen -gt 0) {
        $Stream.Write($Data, 0, $dataLen)
    }

    $crcBuf = New-Object byte[] (4 + $dataLen)
    [System.Buffer]::BlockCopy($typeBytes, 0, $crcBuf, 0, 4)
    if ($dataLen -gt 0) {
        [System.Buffer]::BlockCopy($Data, 0, $crcBuf, 4, $dataLen)
    }
    $crc = Get-Crc32 -Bytes $crcBuf
    Write-UInt32BE -Stream $Stream -Value $crc
}

function New-MgoIconPngBytes([int]$Size) {
    # Clean-room minimalist dark-obsidian rounded bezel with concentric dual-device
    # silhouette (host display + overlapping mobile card + sky-cyan status pulse),
    # matching scripts/package-macos-app.sh and scripts/package-linux-desktop.sh.
    $stride = 1 + ($Size * 4)
    $raw = New-Object byte[] ($Size * $stride)

    [double]$inv = 1.0 / [double]$Size
    [double]$half = 0.5
    [double]$aa = 1.5 * $inv
    [double]$aaSpan = 2.0 * $aa

    for ($y = 0; $y -lt $Size; $y++) {
        $rowBase = $y * $stride
        $raw[$rowBase] = 0

        [double]$ny = ($y + 0.5) * $inv - $half
        [double]$grad = ($ny + 0.44) / 0.88
        if ($grad -lt 0.0) { $grad = 0.0 } elseif ($grad -gt 1.0) { $grad = 1.0 }

        # Dark obsidian vertical surface gradient (#161C27 top -> #090C11 bottom)
        [double]$bgR = 22.0 + (9.0 - 22.0) * $grad
        [double]$bgG = 28.0 + (12.0 - 28.0) * $grad
        [double]$bgB = 39.0 + (17.0 - 39.0) * $grad

        [double]$ay = [System.Math]::Abs($ny)
        [double]$qyOuter = $ay - (0.435 - 0.112)
        [double]$oyOuter = if ($qyOuter -gt 0.0) { $qyOuter } else { 0.0 }

        [double]$dyDesk = [System.Math]::Abs($ny + 0.035) - (0.155 - 0.034)
        [double]$oyDesk = if ($dyDesk -gt 0.0) { $dyDesk } else { 0.0 }

        [double]$dyPhone = [System.Math]::Abs($ny - 0.065) - (0.178 - 0.036)
        [double]$oyPhone = if ($dyPhone -gt 0.0) { $dyPhone } else { 0.0 }

        [double]$dotDy = $ny - 0.175
        [double]$dotDySq = $dotDy * $dotDy

        for ($x = 0; $x -lt $Size; $x++) {
            [double]$nx = ($x + 0.5) * $inv - $half

            # Outer rounded-bezel squircle silhouette
            [double]$qxOuter = [System.Math]::Abs($nx) - (0.435 - 0.112)
            [double]$oxOuter = if ($qxOuter -gt 0.0) { $qxOuter } else { 0.0 }
            [double]$maxQOuter = if ($qxOuter -gt $qyOuter) { $qxOuter } else { $qyOuter }
            [double]$inOuter = if ($maxQOuter -lt 0.0) { $maxQOuter } else { 0.0 }
            [double]$dOuter = [System.Math]::Sqrt($oxOuter * $oxOuter + $oyOuter * $oyOuter) + $inOuter - 0.112
            if ($dOuter -gt $aa) {
                continue
            }

            [double]$tOuter = ($dOuter + $aa) / $aaSpan
            if ($tOuter -lt 0.0) { $tOuter = 0.0 } elseif ($tOuter -gt 1.0) { $tOuter = 1.0 }
            [double]$outerAlpha = 1.0 - ($tOuter * $tOuter * (3.0 - 2.0 * $tOuter))

            [double]$r = $bgR
            [double]$g = $bgG
            [double]$b = $bgB

            # Subtle brushed-titanium outer rim highlight
            [double]$tRim = [System.Math]::Abs($dOuter + 0.008) / 0.014
            if ($tRim -lt 1.0) {
                if ($tRim -lt 0.0) { $tRim = 0.0 }
                [double]$rim = 1.0 - ($tRim * $tRim * (3.0 - 2.0 * $tRim))
                [double]$rimBoost = $rim * $(if ($ny -lt 0.0) { 0.48 } else { 0.24 })
                $r += (94.0 - $r) * $rimBoost
                $g += (112.0 - $g) * $rimBoost
                $b += (142.0 - $b) * $rimBoost
            }

            # Inner minimalist monitor / mirror frame (top-left biased)
            [double]$qxDesk = [System.Math]::Abs($nx + 0.055) - (0.215 - 0.034)
            [double]$oxDesk = if ($qxDesk -gt 0.0) { $qxDesk } else { 0.0 }
            [double]$maxQDesk = if ($qxDesk -gt $dyDesk) { $qxDesk } else { $dyDesk }
            [double]$inDesk = if ($maxQDesk -lt 0.0) { $maxQDesk } else { 0.0 }
            [double]$dDesk = [System.Math]::Sqrt($oxDesk * $oxDesk + $oyDesk * $oyDesk) + $inDesk - 0.034
            if ($dDesk -lt 0.0) {
                $r += (26.0 - $r) * 0.45
                $g += (34.0 - $g) * 0.45
                $b += (48.0 - $b) * 0.45
            }
            [double]$tDesk = [System.Math]::Abs($dDesk) / 0.012
            if ($tDesk -lt 1.0) {
                if ($tDesk -lt 0.0) { $tDesk = 0.0 }
                [double]$deskStroke = 1.0 - ($tDesk * $tDesk * (3.0 - 2.0 * $tDesk))
                $r += (184.0 - $r) * $deskStroke * 0.78
                $g += (198.0 - $g) * $deskStroke * 0.78
                $b += (220.0 - $b) * $deskStroke * 0.78
            }

            # Overlapping mobile-device obsidian card (bottom-right)
            [double]$qxPhone = [System.Math]::Abs($nx - 0.135) - (0.108 - 0.036)
            [double]$oxPhone = if ($qxPhone -gt 0.0) { $qxPhone } else { 0.0 }
            [double]$maxQPhone = if ($qxPhone -gt $dyPhone) { $qxPhone } else { $dyPhone }
            [double]$inPhone = if ($maxQPhone -lt 0.0) { $maxQPhone } else { 0.0 }
            [double]$dPhone = [System.Math]::Sqrt($oxPhone * $oxPhone + $oyPhone * $oyPhone) + $inPhone - 0.036
            if ($dPhone -lt $aa) {
                [double]$tPhone = ($dPhone + $aa) / $aaSpan
                if ($tPhone -lt 0.0) { $tPhone = 0.0 } elseif ($tPhone -gt 1.0) { $tPhone = 1.0 }
                [double]$phoneMask = 1.0 - ($tPhone * $tPhone * (3.0 - 2.0 * $tPhone))
                [double]$pr = 12.0 + 7.0 * (1.0 - $grad)
                [double]$pg = 16.0 + 9.0 * (1.0 - $grad)
                [double]$pb = 24.0 + 13.0 * (1.0 - $grad)
                $r += ($pr - $r) * $phoneMask
                $g += ($pg - $g) * $phoneMask
                $b += ($pb - $b) * $phoneMask

                [double]$tPRim = [System.Math]::Abs($dPhone + 0.006) / 0.011
                if ($tPRim -lt 1.0) {
                    if ($tPRim -lt 0.0) { $tPRim = 0.0 }
                    [double]$phoneRim = 1.0 - ($tPRim * $tPRim * (3.0 - 2.0 * $tPRim))
                    $r += (226.0 - $r) * $phoneRim * 0.85
                    $g += (234.0 - $g) * $phoneRim * 0.85
                    $b += (245.0 - $b) * $phoneRim * 0.85
                }
            }

            # Crisp sky-cyan live-sync indicator dot inside mobile card (#38BDF8)
            [double]$dotDx = $nx - 0.135
            [double]$dDot = [System.Math]::Sqrt($dotDx * $dotDx + $dotDySq) - 0.022
            if ($dDot -lt 0.045) {
                [double]$dPos = if ($dDot -gt 0.0) { $dDot } else { 0.0 }
                [double]$gRaw = 1.0 - ($dPos / 0.045)
                if ($gRaw -lt 0.0) { $gRaw = 0.0 } elseif ($gRaw -gt 1.0) { $gRaw = 1.0 }
                [double]$glow = $gRaw * $gRaw

                [double]$tDot = ($dDot + $aa) / $aaSpan
                if ($tDot -lt 0.0) { $tDot = 0.0 } elseif ($tDot -gt 1.0) { $tDot = 1.0 }
                [double]$core = 1.0 - ($tDot * $tDot * (3.0 - 2.0 * $tDot))

                [double]$mix = $glow * 0.35
                if ($core -gt $mix) { $mix = $core }
                $r += (56.0 - $r) * $mix
                $g += (189.0 - $g) * $mix
                $b += (248.0 - $b) * $mix
            }

            if ($r -lt 0.0) { $r = 0.0 } elseif ($r -gt 255.0) { $r = 255.0 }
            if ($g -lt 0.0) { $g = 0.0 } elseif ($g -gt 255.0) { $g = 255.0 }
            if ($b -lt 0.0) { $b = 0.0 } elseif ($b -gt 255.0) { $b = 255.0 }
            [double]$aVal = $outerAlpha * 255.0
            if ($aVal -lt 0.0) { $aVal = 0.0 } elseif ($aVal -gt 255.0) { $aVal = 255.0 }

            $pxOff = $rowBase + 1 + ($x * 4)
            $raw[$pxOff]     = [byte][int]$r
            $raw[$pxOff + 1] = [byte][int]$g
            $raw[$pxOff + 2] = [byte][int]$b
            $raw[$pxOff + 3] = [byte][int]$aVal
        }
    }

    $pngMs = New-Object System.IO.MemoryStream
    try {
        [byte[]]$sig = @(0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A)
        $pngMs.Write($sig, 0, $sig.Length)

        $ihdrMs = New-Object System.IO.MemoryStream
        try {
            Write-UInt32BE -Stream $ihdrMs -Value ([int64]$Size)
            Write-UInt32BE -Stream $ihdrMs -Value ([int64]$Size)
            $ihdrMs.WriteByte(8) # bit depth
            $ihdrMs.WriteByte(6) # color type: RGBA
            $ihdrMs.WriteByte(0) # compression
            $ihdrMs.WriteByte(0) # filter
            $ihdrMs.WriteByte(0) # interlace
            $ihdrBytes = $ihdrMs.ToArray()
        } finally {
            $ihdrMs.Dispose()
        }

        [byte[]]$idatBytes = ConvertTo-ZlibBytes -InputBytes $raw
        [byte[]]$emptyBytes = New-Object byte[] 0

        Write-PngChunk -Stream $pngMs -ChunkType "IHDR" -Data $ihdrBytes
        Write-PngChunk -Stream $pngMs -ChunkType "IDAT" -Data $idatBytes
        Write-PngChunk -Stream $pngMs -ChunkType "IEND" -Data $emptyBytes

        $pngBytes = $pngMs.ToArray()
    } finally {
        $pngMs.Dispose()
    }

    return ,$pngBytes
}

function Write-MgoIcoFile([string]$OutPath) {
    $sizes = @(32, 64, 128)
    $images = New-Object System.Collections.Generic.List[object]
    foreach ($sz in $sizes) {
        [byte[]]$png = New-MgoIconPngBytes -Size $sz
        $images.Add([PSCustomObject]@{ Size = [int]$sz; Png = $png }) | Out-Null
    }

    $icoMs = New-Object System.IO.MemoryStream
    try {
        # ICONDIR header (6 bytes)
        Write-UInt16LE -Stream $icoMs -Value 0              # idReserved
        Write-UInt16LE -Stream $icoMs -Value 1              # idType (1 = ICO)
        Write-UInt16LE -Stream $icoMs -Value $images.Count  # idCount

        [int64]$offset = 6 + (16 * $images.Count)
        foreach ($entry in $images) {
            [int]$sz = $entry.Size
            [byte[]]$png = $entry.Png
            [byte]$dimByte = if ($sz -ge 256) { [byte]0 } else { [byte]$sz }

            # ICONDIRENTRY (16 bytes)
            $icoMs.WriteByte($dimByte) # bWidth
            $icoMs.WriteByte($dimByte) # bHeight
            $icoMs.WriteByte(0)        # bColorCount
            $icoMs.WriteByte(0)        # bReserved
            Write-UInt16LE -Stream $icoMs -Value 1                    # wPlanes
            Write-UInt16LE -Stream $icoMs -Value 32                   # wBitCount
            Write-UInt32LE -Stream $icoMs -Value ([int64]$png.Length) # dwBytesInRes
            Write-UInt32LE -Stream $icoMs -Value $offset              # dwImageOffset

            $offset += [int64]$png.Length
        }

        foreach ($entry in $images) {
            [byte[]]$png = $entry.Png
            $icoMs.Write($png, 0, $png.Length)
        }

        [System.IO.File]::WriteAllBytes($OutPath, $icoMs.ToArray())
    } finally {
        $icoMs.Dispose()
    }
}

function Write-Utf8NoBom([string]$Path, [string]$Content) {
    $encoding = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $Content, $encoding)
}

function Write-InstallDesktopScript([string]$Path) {
    $content = @'
<#
.SYNOPSIS
    User-space Windows desktop installer for the mgo desktop bundle.
.DESCRIPTION
    Copies mgo.exe, mgo-desktop.exe, and mgo.ico into the install directory,
    optionally adds the install directory to User PATH, and creates a Start Menu
    shortcut (mgo.lnk) launching `mgo.exe ui` with mgo.ico.
.EXAMPLE
    .\install-desktop.ps1
.EXAMPLE
    .\install-desktop.ps1 -InstallDir "$env:LOCALAPPDATA\Programs\mgo\bin" -NoPathUpdate
#>

[CmdletBinding()]
param(
    [string]$InstallDir = $(if ($env:MGO_INSTALL_DIR) { $env:MGO_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\mgo\bin" }),
    [string]$StartMenuDir = $([Environment]::GetFolderPath("Programs")),
    [switch]$NoPathUpdate,
    [switch]$Help
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

if ($Help) {
    Write-Host "mgo Windows Desktop Installer"
    Write-Host ""
    Write-Host "Usage:"
    Write-Host "  .\install-desktop.ps1 [OPTIONS]"
    Write-Host ""
    Write-Host "Options:"
    Write-Host "  -InstallDir <DIR>     Install directory for mgo.exe, mgo-desktop.exe, and mgo.ico"
    Write-Host "                        (default: %LOCALAPPDATA%\Programs\mgo\bin)"
    Write-Host "  -StartMenuDir <DIR>   Start Menu Programs directory for mgo.lnk"
    Write-Host "                        (default: current user Start Menu Programs folder)"
    Write-Host "  -NoPathUpdate         Skip adding InstallDir to User PATH"
    Write-Host "  -Help                 Show this help message and exit"
    exit 0
}

function Write-Info([string]$Message) {
    Write-Host "[mgo-desktop-install] $Message"
}

function Assert-SafeDirPath([string]$Name, [string]$Value) {
    if ([string]::IsNullOrWhiteSpace($Value) -or $Value -match '[\x00-\x1F\x7F]') {
        throw "Invalid -$Name path: must be non-empty and free of control characters"
    }
}

Assert-SafeDirPath -Name "InstallDir" -Value $InstallDir
Assert-SafeDirPath -Name "StartMenuDir" -Value $StartMenuDir

$bundleDir = $PSScriptRoot
$srcMgo = Join-Path $bundleDir "mgo.exe"
$srcDesktop = Join-Path $bundleDir "mgo-desktop.exe"
$srcIcon = Join-Path $bundleDir "mgo.ico"

foreach ($required in @($srcMgo, $srcDesktop, $srcIcon)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Missing bundled file: $required"
    }
}

$resolvedInstallDir = [System.IO.Path]::GetFullPath($InstallDir)
$resolvedStartMenuDir = [System.IO.Path]::GetFullPath($StartMenuDir)

New-Item -ItemType Directory -Path $resolvedInstallDir -Force | Out-Null
New-Item -ItemType Directory -Path $resolvedStartMenuDir -Force | Out-Null

$dstMgo = Join-Path $resolvedInstallDir "mgo.exe"
$dstDesktop = Join-Path $resolvedInstallDir "mgo-desktop.exe"
$dstIcon = Join-Path $resolvedInstallDir "mgo.ico"

Copy-Item -LiteralPath $srcMgo -Destination $dstMgo -Force
Copy-Item -LiteralPath $srcDesktop -Destination $dstDesktop -Force
Copy-Item -LiteralPath $srcIcon -Destination $dstIcon -Force

# Create Start Menu mgo.lnk shortcut pointing directly to mgo.exe with Arguments = "ui"
# (uses IShellLink structured fields via WScript.Shell; zero cmd.exe / shell string interpolation).
$shortcutPath = Join-Path $resolvedStartMenuDir "mgo.lnk"
$wsh = New-Object -ComObject WScript.Shell
try {
    $shortcut = $wsh.CreateShortcut($shortcutPath)
    $shortcut.TargetPath = $dstMgo
    $shortcut.Arguments = "ui"
    $shortcut.WorkingDirectory = $resolvedInstallDir
    $shortcut.IconLocation = "$dstIcon,0"
    $shortcut.Description = "mgo - Native Device Mirror and Control"
    $shortcut.Save()
} finally {
    if ($wsh -is [System.__ComObject]) {
        [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($wsh)
    }
}

if (-not $NoPathUpdate) {
    $normalizedTarget = $resolvedInstallDir.TrimEnd('\')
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
        Write-Info "Added $normalizedTarget to User PATH."
    }
}

Write-Info "Installed binaries and icon into $resolvedInstallDir"
Write-Info "Created Start Menu shortcut: $shortcutPath"
'@
    Write-Utf8NoBom -Path $Path -Content $content
}

function Write-UninstallDesktopScript([string]$Path) {
    $content = @'
<#
.SYNOPSIS
    User-space Windows desktop uninstaller for the mgo desktop bundle.
.DESCRIPTION
    Removes the Start Menu mgo.lnk shortcut, deletes mgo.exe, mgo-desktop.exe,
    and mgo.ico from the install directory, and optionally removes the install
    directory from User PATH.
.EXAMPLE
    .\uninstall-desktop.ps1
#>

[CmdletBinding()]
param(
    [string]$InstallDir = $(if ($env:MGO_INSTALL_DIR) { $env:MGO_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\mgo\bin" }),
    [string]$StartMenuDir = $([Environment]::GetFolderPath("Programs")),
    [switch]$NoPathUpdate,
    [switch]$Help
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

if ($Help) {
    Write-Host "mgo Windows Desktop Uninstaller"
    Write-Host ""
    Write-Host "Usage:"
    Write-Host "  .\uninstall-desktop.ps1 [OPTIONS]"
    Write-Host ""
    Write-Host "Options:"
    Write-Host "  -InstallDir <DIR>     Install directory containing mgo.exe, mgo-desktop.exe, and mgo.ico"
    Write-Host "                        (default: %LOCALAPPDATA%\Programs\mgo\bin)"
    Write-Host "  -StartMenuDir <DIR>   Start Menu Programs directory containing mgo.lnk"
    Write-Host "                        (default: current user Start Menu Programs folder)"
    Write-Host "  -NoPathUpdate         Skip removing InstallDir from User PATH"
    Write-Host "  -Help                 Show this help message and exit"
    exit 0
}

function Write-Info([string]$Message) {
    Write-Host "[mgo-desktop-uninstall] $Message"
}

function Assert-SafeDirPath([string]$Name, [string]$Value) {
    if ([string]::IsNullOrWhiteSpace($Value) -or $Value -match '[\x00-\x1F\x7F]') {
        throw "Invalid -$Name path: must be non-empty and free of control characters"
    }
}

Assert-SafeDirPath -Name "InstallDir" -Value $InstallDir
Assert-SafeDirPath -Name "StartMenuDir" -Value $StartMenuDir

$resolvedInstallDir = [System.IO.Path]::GetFullPath($InstallDir)
$resolvedStartMenuDir = [System.IO.Path]::GetFullPath($StartMenuDir)

$shortcutPath = Join-Path $resolvedStartMenuDir "mgo.lnk"
if (Test-Path -LiteralPath $shortcutPath -PathType Leaf) {
    Remove-Item -LiteralPath $shortcutPath -Force
    Write-Info "Removed Start Menu shortcut: $shortcutPath"
}

foreach ($name in @("mgo.exe", "mgo-desktop.exe", "mgo.ico")) {
    $filePath = Join-Path $resolvedInstallDir $name
    if (Test-Path -LiteralPath $filePath -PathType Leaf) {
        Remove-Item -LiteralPath $filePath -Force
    }
}

if (Test-Path -LiteralPath $resolvedInstallDir -PathType Container) {
    $remaining = @(Get-ChildItem -LiteralPath $resolvedInstallDir -Force)
    if ($remaining.Count -eq 0) {
        Remove-Item -LiteralPath $resolvedInstallDir -Force
    }
}

if (-not $NoPathUpdate) {
    $normalizedTarget = $resolvedInstallDir.TrimEnd('\')
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if ($userPath) {
        $entries = @($userPath -split ';' | Where-Object { $_ -and $_.Trim() -ne "" })
        $filtered = @($entries | Where-Object {
            -not $_.TrimEnd('\').Equals($normalizedTarget, [System.StringComparison]::OrdinalIgnoreCase)
        })
        if ($filtered.Count -ne $entries.Count) {
            [Environment]::SetEnvironmentVariable("Path", ($filtered -join ';'), "User")
            Write-Info "Removed $normalizedTarget from User PATH."
        }
    }
}

Write-Info "Removed mgo desktop binaries, icon, and Start Menu shortcut."
'@
    Write-Utf8NoBom -Path $Path -Content $content
}

if ($Help) {
    Show-Usage
    exit 0
}

$scriptDir = $PSScriptRoot
$repoRoot = [System.IO.Path]::GetFullPath((Join-Path $scriptDir ".."))

if (-not $PSBoundParameters.ContainsKey("BinDir") -or [string]::IsNullOrWhiteSpace($BinDir)) {
    $BinDir = Join-Path $repoRoot "target\release"
}
if (-not $PSBoundParameters.ContainsKey("OutDir") -or [string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $repoRoot "dist"
}
if (-not $PSBoundParameters.ContainsKey("Version")) {
    $Version = Read-WorkspaceVersion -RepoRoot $repoRoot
}
if (-not $PSBoundParameters.ContainsKey("Arch")) {
    $Arch = Get-DefaultArch
}

Assert-ValidVersion -Value $Version
Assert-ValidArch -Value $Arch

$resolvedBinDir = Resolve-AbsolutePath -PathValue $BinDir
$resolvedOutDir = Resolve-AbsolutePath -PathValue $OutDir

$mgoExe = Join-Path $resolvedBinDir "mgo.exe"
$desktopExe = Join-Path $resolvedBinDir "mgo-desktop.exe"
if (-not (Test-Path -LiteralPath $mgoExe -PathType Leaf)) {
    throw "Missing binary: $mgoExe (build with: cargo build --release -p mgo-cli -p mgo-desktop)"
}
if (-not (Test-Path -LiteralPath $desktopExe -PathType Leaf)) {
    throw "Missing binary: $desktopExe (build with: cargo build --release -p mgo-cli -p mgo-desktop)"
}

$bundleName = "mgo-$Version-windows-$Arch-desktop"
New-Item -ItemType Directory -Path $resolvedOutDir -Force | Out-Null
# Stage on the same volume as OutDir so Move-Item is atomic and never fails across drive letters (e.g. C: -> D:).
$tmpRoot = Join-Path $resolvedOutDir (".tmp-mgo-win-desktop-" + [System.Guid]::NewGuid().ToString("N"))

try {
    $stageDir = Join-Path $tmpRoot $bundleName
    New-Item -ItemType Directory -Path $stageDir -Force | Out-Null

    Write-Info "Staging $bundleName..."
    Copy-Item -LiteralPath $mgoExe -Destination (Join-Path $stageDir "mgo.exe") -Force
    Copy-Item -LiteralPath $desktopExe -Destination (Join-Path $stageDir "mgo-desktop.exe") -Force

    Write-MgoIcoFile -OutPath (Join-Path $stageDir "mgo.ico")
    Write-InstallDesktopScript -Path (Join-Path $stageDir "install-desktop.ps1")
    Write-UninstallDesktopScript -Path (Join-Path $stageDir "uninstall-desktop.ps1")
    Write-Utf8NoBom -Path (Join-Path $stageDir "VERSION") -Content "$Version`n"

    if ($DirOnly) {
        $destDir = Join-Path $resolvedOutDir $bundleName
        if (Test-Path -LiteralPath $destDir) {
            Remove-Item -LiteralPath $destDir -Recurse -Force
        }
        Move-Item -LiteralPath $stageDir -Destination $destDir
        Write-Info "Created directory $destDir"
    } else {
        $archiveName = "$bundleName.zip"
        $tmpArchive = Join-Path $tmpRoot $archiveName
        $destArchive = Join-Path $resolvedOutDir $archiveName
        Compress-Archive -LiteralPath $stageDir -DestinationPath $tmpArchive -Force
        if (Test-Path -LiteralPath $destArchive) {
            Remove-Item -LiteralPath $destArchive -Force
        }
        Move-Item -LiteralPath $tmpArchive -Destination $destArchive
        $sizeKiB = [System.Math]::Round(((Get-Item -LiteralPath $destArchive).Length / 1024.0), 1)
        Write-Info "Created $destArchive ($sizeKiB KiB)"
    }
} finally {
    if (Test-Path -LiteralPath $tmpRoot) {
        Remove-Item -LiteralPath $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}
