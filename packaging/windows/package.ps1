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
    $exe = Join-Path $stage "yumuzip.exe"
    Copy-Item -Path $binaryPath -Destination $exe
    if ($env:WINDOWS_CERT_PFX -and $env:WINDOWS_CERT_PASSWORD) {
        $sdk = Join-Path ${env:ProgramFiles(x86)} "Windows Kits\10\bin"
        $signTool = Get-ChildItem -Path "$sdk\*\x64\signtool.exe" -File |
            Sort-Object { [version]$_.Directory.Parent.Name } -Descending |
            Select-Object -First 1
        if (-not $signTool) { throw "SignTool is required for Windows signing." }

        # Keep the certificate outside the directory that becomes the zip.
        $pfx = [System.IO.Path]::GetTempFileName()
        try {
            [System.IO.File]::WriteAllBytes($pfx, [Convert]::FromBase64String($env:WINDOWS_CERT_PFX))
            & $signTool.FullName sign /q /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 `
                /f $pfx /p $env:WINDOWS_CERT_PASSWORD $exe *> $null
            if ($LASTEXITCODE -ne 0) { throw "Windows signing or timestamping failed." }
        } finally {
            Remove-Item -LiteralPath $pfx -Force
        }
        if ($env:GITHUB_OUTPUT) {
            "signed=true" | Out-File -FilePath $env:GITHUB_OUTPUT -Encoding utf8 -Append
        }
    }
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
