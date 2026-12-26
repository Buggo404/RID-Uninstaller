# Signs Rid's binaries with a code-signing certificate held on a hardware token.
# Run this on the machine the token is plugged into; signtool will ask for the token password.
#
#   scripts\sign.ps1 -Thumbprint <SHA-1 thumbprint of the certificate>
#
# The thumbprint is shown by:  Get-ChildItem Cert:\CurrentUser\My -CodeSigningCert
# Order matters: the files inside the installer must be signed BEFORE the installer is
# built, so the flow is  build.ps1 (once, to produce the binaries)  ->  sign.ps1 -Stage binaries
# ->  pnpm tauri build (repackages the signed files)  ->  sign.ps1 -Stage installer.
#
# The installer stage then collects the release into client\dist (dist.ps1): the installer, the portable
# archive with the signed programs, and for both a .sig made with the updater key. Clients only accept an
# update whose .sig matches the file byte for byte, so these are made after the code signatures.
param(
    [Parameter(Mandatory)][string]$Thumbprint,
    [ValidateSet('binaries', 'installer')][string]$Stage = 'binaries',
    [string]$TimestampUrl = 'http://timestamp.globalsign.com/tsa/r6advanced1',
    [string]$UpdaterKey = "$HOME\.tauri\rid-updater.key"
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent

$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
    Sort-Object FullName | Select-Object -Last 1
if (-not $signtool) { throw 'signtool.exe not found; install the Windows SDK' }

$binaries = "$root\target\release\Rid Uninstaller.exe", "$root\target\release\rid.exe"
$version = (Get-Content "$root\crates\rid-app\tauri.conf.json" -Raw | ConvertFrom-Json).version
$files = if ($Stage -eq 'binaries') { $binaries } else {
    # They go into the portable archive as they are now.
    foreach ($file in $binaries) {
        & $signtool.FullName verify /pa $file
        if ($LASTEXITCODE -ne 0) { throw "not signed, or changed since it was signed: $file" }
    }
    @(Get-ChildItem "$root\target\release\bundle\nsis\*_${version}_*-setup.exe").FullName
}
if (-not $files) { throw "no installer of version $version was built" }
foreach ($file in $files) {
    if (-not (Test-Path $file)) { throw "not built yet: $file" }
    & $signtool.FullName sign /sha1 $Thumbprint /fd SHA256 /tr $TimestampUrl /td SHA256 /d 'Rid Uninstaller' $file
    if ($LASTEXITCODE -ne 0) { throw "signing failed: $file" }
    & $signtool.FullName verify /pa $file
    if ($LASTEXITCODE -ne 0) { throw "signature does not verify: $file" }
}
if ($Stage -eq 'installer') { & "$PSScriptRoot\dist.ps1" -Out "$root\dist" -UpdaterKey $UpdaterKey }
"signed $(@($files).Count) file(s)"
