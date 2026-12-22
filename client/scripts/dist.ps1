# Collects a finished build into one folder, under the names a release uses: the installer, the portable
# archive and SHA256SUMS.txt; with an updater key also a .sig beside each of the two.
#
#   scripts\dist.ps1 -Out <folder> [-UpdaterKey <file>]
#
# Without -UpdaterKey the key is taken from TAURI_SIGNING_PRIVATE_KEY; without either nothing is signed.
# A .sig covers its file byte for byte, so this runs after code signing. The version is part of the
# signature: an older file cannot be offered to clients as a newer one.
param(
    [Parameter(Mandatory)][string]$Out,
    [string]$UpdaterKey
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$app = "$root\crates\rid-app"
$version = (Get-Content "$app\tauri.conf.json" -Raw | ConvertFrom-Json).version

# Installers of earlier versions may still lie beside the new one.
$setup = @(Get-ChildItem "$root\target\release\bundle\nsis\*_${version}_*-setup.exe")
if ($setup.Count -ne 1) { throw "expected one installer of version $version, found $($setup.Count)" }

New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$installer = "$Out\RID-Uninstaller-$version-setup.exe"
$archive = "$Out\RID-Uninstaller-$version-portable.zip"
Copy-Item $setup[0].FullName $installer -Force

# The portable edition: the same two programs and the marker that keeps their data beside them. The program
# replaces itself from this archive and accepts exactly these three names (rid-core, selfupdate.rs).
$stage = Join-Path ([IO.Path]::GetTempPath()) "rid-portable-$PID"
New-Item -ItemType Directory $stage | Out-Null
try {
    Copy-Item "$root\target\release\rid-app.exe" "$stage\Rid Uninstaller.exe"
    Copy-Item "$root\target\release\rid.exe" $stage
    New-Item -ItemType File "$stage\portable" | Out-Null
    Compress-Archive "$stage\*" $archive -Force
} finally { Remove-Item $stage -Recurse -Force }

$files = $installer, $archive
$files | ForEach-Object { Remove-Item "$_.sig" -ErrorAction SilentlyContinue }
if ($UpdaterKey -or $env:TAURI_SIGNING_PRIVATE_KEY) {
    $key = if ($UpdaterKey) { '-f', $UpdaterKey } else { @() }
    $env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = ''
    Push-Location $app
    try {
        foreach ($file in $files) {
            # Its remarks on the error stream are no failures; Windows PowerShell would stop at them.
            & { $ErrorActionPreference = 'Continue'; pnpm tauri signer sign @key --app-version $version $file 2>&1 | Out-Null }
            if ($LASTEXITCODE -ne 0 -or -not (Test-Path "$file.sig")) { throw "updater signature failed: $file" }
        }
    } finally { Pop-Location }
} else { 'no updater key here: clients will not accept these files as an update' }

$files | ForEach-Object { "$((Get-FileHash $_ -Algorithm SHA256).Hash.ToLower())  $(Split-Path $_ -Leaf)" } | Set-Content "$Out\SHA256SUMS.txt"
Get-ChildItem $Out | ForEach-Object { "$($_.Length)  $($_.Name)" }
