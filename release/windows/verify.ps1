param([string]$Target = 'x86_64-pc-windows-msvc')
$ErrorActionPreference = 'Stop'
$version = (& node "$PSScriptRoot/../common/version.mjs").Trim()
if ($LASTEXITCODE -ne 0) { throw 'cannot read the VERSION file' }
$bundle = "target/$Target/release/bundle"
$setup = "$bundle/nsis/LDoDNS-$version-windows-x64-setup.exe"
$feed = "$bundle/updates/appcast-windows.xml"
if (-not (Test-Path $setup)) { throw "missing installer $setup" }
if (-not (Test-Path $feed)) { throw "missing appcast $feed" }
$xml = Get-Content $feed -Raw
if ($xml -notmatch '<!-- sparkle-signatures:' -or $xml -notmatch 'edSignature:') { throw 'appcast is not signed' }
if ($xml -notmatch "LDoDNS-$([regex]::Escape($version))-windows-x64-setup\.exe") { throw 'appcast does not list this version' }
$hash = (Get-FileHash $setup -Algorithm SHA256).Hash
Write-Host "Verified $setup ($hash)"
