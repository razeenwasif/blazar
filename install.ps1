# Blazar Windows x64 installer.
# Usage:
#   irm https://raw.githubusercontent.com/razeenwasif/blazar/main/install.ps1 | iex
$ErrorActionPreference = "Stop"

$Repo = if ($env:BLAZAR_RELEASE_REPO) { $env:BLAZAR_RELEASE_REPO } else { "razeenwasif/blazar" }
$InstallDir = if ($env:BLAZAR_INSTALL_DIR) { $env:BLAZAR_INSTALL_DIR } else { Join-Path $HOME ".local\bin" }
$BaseUrl = $env:BLAZAR_RELEASE_BASE_URL
$ReqVersion = $env:BLAZAR_VERSION

if ([Environment]::Is64BitOperatingSystem -eq $false) {
    throw "Blazar Windows releases currently require 64-bit Windows (x64)."
}

$Headers = @{ "User-Agent" = "blazar-install" }
if ($env:GITHUB_TOKEN -and -not $BaseUrl) {
    $Headers["Authorization"] = "Bearer $($env:GITHUB_TOKEN)"
}

if ($ReqVersion) {
    $Version = $ReqVersion -replace '^(blazar-v|v)', ''
} else {
    $MetaUrl = if ($BaseUrl) { "$($BaseUrl.TrimEnd('/'))/latest.json" } else { "https://api.github.com/repos/$Repo/releases/latest" }
    $Meta = Invoke-RestMethod -Uri $MetaUrl -Headers $Headers
    $Tag = if ($Meta.tag_name) { $Meta.tag_name } else { $Meta.version }
    if (-not $Tag) { throw "Could not determine latest Blazar version from $MetaUrl" }
    $Version = $Tag -replace '^(blazar-v|v)', ''
}

$Tag = "v$Version"
$Stem = "blazar-$Version-windows-x64"
$Archive = "$Stem.zip"

if ($BaseUrl) {
    $SumsUrl = "$($BaseUrl.TrimEnd('/'))/$Tag/SHA256SUMS"
    $ArchiveUrl = "$($BaseUrl.TrimEnd('/'))/$Tag/$Archive"
} else {
    $SumsUrl = "https://github.com/$Repo/releases/download/$Tag/SHA256SUMS"
    $ArchiveUrl = "https://github.com/$Repo/releases/download/$Tag/$Archive"
}

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("blazar-install-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TmpDir -Force | Out-Null

try {
    Write-Host "blazar-install: installing blazar $Version (windows-x64) into $InstallDir"
    $SumsPath = Join-Path $TmpDir "SHA256SUMS"
    $ArchivePath = Join-Path $TmpDir $Archive
    Invoke-WebRequest -Uri $SumsUrl -Headers $Headers -OutFile $SumsPath -UseBasicParsing
    Invoke-WebRequest -Uri $ArchiveUrl -Headers $Headers -OutFile $ArchivePath -UseBasicParsing

    $Expected = $null
    foreach ($Line in Get-Content $SumsPath) {
        if ($Line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
            if ($Matches[2] -eq $Archive) {
                $Expected = $Matches[1].ToLowerInvariant()
                break
            }
        }
    }
    if (-not $Expected) {
        throw "SHA256SUMS missing entry for $Archive"
    }

    $Actual = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($Actual -ne $Expected) {
        throw "SHA-256 checksum mismatch for ${Archive}: expected $Expected, got $Actual"
    }
    Write-Host "blazar-install: verified SHA-256 ($Actual)"

    $ExtractDir = Join-Path $TmpDir "extract"
    Expand-Archive -LiteralPath $ArchivePath -DestinationPath $ExtractDir -Force

    $Extracted = Join-Path (Join-Path $ExtractDir $Stem) "blazar.exe"
    if (-not (Test-Path $Extracted)) {
        $Extracted = Join-Path $ExtractDir "blazar.exe"
    }
    if (-not (Test-Path $Extracted)) {
        throw "Archive did not contain blazar.exe"
    }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $TargetExe = Join-Path $InstallDir "blazar.exe"
    Copy-Item -LiteralPath $Extracted -Destination $TargetExe -Force

    $VersionOut = & $TargetExe version
    Write-Host "blazar-install: installed: $VersionOut"

    if ($env:BLAZAR_NO_MODIFY_PATH -ne "1") {
        $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
        if (-not $UserPath) { $UserPath = "" }
        $Parts = $UserPath -split ';' | Where-Object { $_ -ne "" }
        if ($Parts -notcontains $InstallDir) {
            $NewPath = if ($UserPath) { "$InstallDir;$UserPath" } else { $InstallDir }
            [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
            Write-Host "blazar-install: added $InstallDir to user PATH (open a new terminal to use 'blazar')"
        }
    }
} finally {
    Remove-Item -LiteralPath $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
}
