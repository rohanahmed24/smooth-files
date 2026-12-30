[CmdletBinding()]
param(
    [string]$Version = '',
    [string]$IsccPath = '',
    [switch]$SkipBuild,
    [switch]$ValidateOnly
)

$ErrorActionPreference = 'Stop'
$RepoRoot = Split-Path -Parent $PSScriptRoot
$IssPath = Join-Path $RepoRoot 'installer\smooth-files.iss'
$IconPath = Join-Path $RepoRoot 'crates\smooth-files\res\smooth-files.ico'
$ExePath = Join-Path $RepoRoot 'target\release\smooth-files.exe'
$OutputDir = Join-Path $RepoRoot 'target\installer'

function Get-WorkspaceVersion {
    $cargo = Get-Content -LiteralPath (Join-Path $RepoRoot 'Cargo.toml') -Raw
    $match = [regex]::Match($cargo, '(?ms)^\[workspace\.package\].*?^version\s*=\s*"([^"]+)"')
    if (-not $match.Success) { throw 'Could not read [workspace.package] version from Cargo.toml.' }
    return $match.Groups[1].Value
}

if ([string]::IsNullOrWhiteSpace($Version)) { $Version = Get-WorkspaceVersion }
$Version = $Version.Trim()
if ($Version.StartsWith('v')) { $Version = $Version.Substring(1) }
if ($Version -notmatch '^\d+\.\d+\.\d+([-.][0-9A-Za-z.-]+)?$') { throw "Invalid version '$Version'. Expected x.y.z or x.y.z-suffix." }

$numeric = @()
foreach ($part in ($Version -split '[.\-+]')) {
    if ($part -match '^\d+$') { $numeric += [int]$part } else { break }
}
while ($numeric.Count -lt 4) { $numeric += 0 }
$NumericVersion = ($numeric[0..3] -join '.')

foreach ($required in @($IssPath, $IconPath)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) { throw "Required file not found: $required" }
}

$candidates = @()
if (-not [string]::IsNullOrWhiteSpace($IsccPath)) { $candidates += $IsccPath }
if (-not [string]::IsNullOrWhiteSpace($env:ISCC_EXE)) { $candidates += $env:ISCC_EXE }
$cmd = Get-Command 'ISCC.exe' -ErrorAction SilentlyContinue
if ($null -ne $cmd) { $candidates += $cmd.Source }
if (${env:ProgramFiles(x86)}) { $candidates += (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe') }
if ($env:ProgramFiles) { $candidates += (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe') }
if ($env:LOCALAPPDATA) { $candidates += (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe') }
$iscc = $candidates | Where-Object { -not [string]::IsNullOrWhiteSpace($_) -and (Test-Path -LiteralPath $_ -PathType Leaf) } | Select-Object -First 1

Write-Host "Smooth Files version: $Version (VersionInfoVersion $NumericVersion)"
if (-not $iscc) {
    $hint = 'ISCC.exe was not found. Install Inno Setup 6 with: winget install JRSoftware.InnoSetup'
    if ($ValidateOnly) {
        Write-Host $hint
        Write-Host 'Validation: installer script, icon, and helper inputs are present; compilation skipped.'
        exit 0
    }
    throw $hint
}
Write-Host "ISCC: $iscc"
if ($ValidateOnly) {
    Write-Host 'Validation: installer script, icon, and helper inputs are present; compilation skipped.'
    exit 0
}

if (-not $SkipBuild) {
    Push-Location $RepoRoot
    try {
        & cargo build --release --locked -p smooth-files --bin smooth-files
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
    } finally {
        Pop-Location
    }
}
if (-not (Test-Path -LiteralPath $ExePath -PathType Leaf)) {
    throw "Release executable not found: $ExePath. Run without -SkipBuild or build it first."
}

New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
Push-Location $RepoRoot
try {
    & $iscc "/DAppVersion=$Version" "/DAppVersionNumeric=$NumericVersion" "/O$OutputDir" $IssPath
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }
} finally {
    Pop-Location
}

$installer = Join-Path $OutputDir "SmoothFiles-Setup-v$Version-x64.exe"
if (-not (Test-Path -LiteralPath $installer -PathType Leaf)) { throw "Installer output not found: $installer" }
$item = Get-Item -LiteralPath $installer
$hash = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash.ToLowerInvariant()
Write-Host "Installer: $installer"
Write-Host "Size: $($item.Length) bytes"
Write-Host "SHA-256: $hash"
