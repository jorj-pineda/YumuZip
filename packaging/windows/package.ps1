# Package a portable Windows x86_64 zip containing yumuzip.exe and notices.
param(
    [Parameter(Mandatory = $true)]
    [string]$Version,

    [Parameter(Mandatory = $true)]
    [string]$Binary,

    [Parameter(Mandatory = $true)]
    [string]$OutDir
)

$ErrorActionPreference = "Stop"

if ($Version -notmatch '^[0-9A-Za-z.+-]+$') {
    throw "Invalid version: $Version"
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$binaryPath = (Resolve-Path $Binary).Path
if (-not (Test-Path -Path $binaryPath -PathType Leaf)) {
    throw "Missing binary: $Binary"
}

New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
$outFull = (Resolve-Path $OutDir).Path
$zipPath = Join-Path $outFull "YumuZip-$Version-windows-x86_64.zip"

$stage = Join-Path ([System.IO.Path]::GetTempPath()) ("yumuzip-pkg-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $stage -Force | Out-Null

try {
    Copy-Item -Path $binaryPath -Destination (Join-Path $stage "yumuzip.exe")
    Copy-Item -Path (Join-Path $repoRoot "LICENSE") -Destination (Join-Path $stage "LICENSE")
    Copy-Item -Path (Join-Path $repoRoot "THIRD_PARTY_NOTICES.md") -Destination (Join-Path $stage "THIRD_PARTY_NOTICES.md")

    if (Test-Path $zipPath) {
        Remove-Item -Force $zipPath
    }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [System.IO.Compression.ZipFile]::CreateFromDirectory(
        $stage,
        $zipPath,
        [System.IO.Compression.CompressionLevel]::Optimal,
        $false
    )
    Write-Output "Created $zipPath"
} finally {
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
}
