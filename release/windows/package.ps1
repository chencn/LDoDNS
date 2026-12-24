param(
    [Parameter(Mandatory)][ValidateSet('installers')][string]$Phase,
    [string]$Target = 'x86_64-pc-windows-msvc'
)
$ErrorActionPreference = 'Stop'
if ($Target -ne 'x86_64-pc-windows-msvc') { throw "unsupported Windows target: $Target" }
$root = (Resolve-Path "$PSScriptRoot/../..").Path
$version = (& node "$PSScriptRoot/../common/version.mjs").Trim()
if ($LASTEXITCODE -ne 0) { throw 'cannot read the VERSION file' }
$config = Get-Content "$env:RUNNER_TEMP/build-config.json" -Raw | ConvertFrom-Json
if ($config.version -ne $version) { throw 'build configuration does not match the VERSION file' }
$release = "$root/target/$Target/release"
$bundle = "$release/bundle"
$stage = "$bundle/stage"
$stem = "LDoDNS-$version-windows-x64"
New-Item -ItemType Directory -Force $stage, "$bundle/nsis", "$bundle/updates" | Out-Null
foreach ($name in @('ldodns.exe', 'ldodns_plugin_github.dll')) {
    if (-not (Test-Path "$release/$name")) { throw "missing $name" }
}
Copy-Item "$release/ldodns.exe" "$stage/ldodns.exe" -Force
$pluginStage = "$stage/plugins/github-acceleration"
New-Item -ItemType Directory -Force $pluginStage | Out-Null
Copy-Item "$release/ldodns_plugin_github.dll" "$pluginStage/ldodns_plugin_github.dll" -Force
Copy-Item "$root/plugins/github-acceleration/plugin.json" "$pluginStage/plugin.json" -Force
Copy-Item "$root/assets/icons/ldodns.ico" "$stage/ldodns.ico" -Force
[IO.File]::WriteAllText("$stage/ldodns-installation", "nsis`n")
$makensis = "${env:ProgramFiles(x86)}\NSIS\makensis.exe"
if (-not (Test-Path $makensis)) { throw 'NSIS 3.11 is required' }
$parts = $version.Split('.')
$numericVersion = (($parts + @('0'))[0..3] -join '.')
$nsis = "$bundle/nsis/$stem-setup.exe"
$nsisArgs = @('/V2', '/INPUTCHARSET', 'UTF8', "/DVERSION=$version", "/DVIVERSION=$numericVersion", "/DSOURCE=$stage", "/DOUT_FILE=$nsis")
if ($env:WINDOWS_CERTIFICATE_THUMBPRINT) { $nsisArgs += "/DSIGN_SCRIPT=$PSScriptRoot/sign.ps1" }
& $makensis @nsisArgs "$root/release/windows/installer.nsi"
if ($LASTEXITCODE -ne 0) { throw "makensis failed with $LASTEXITCODE" }
if (Test-Path "$PSScriptRoot/sign.ps1") { & "$PSScriptRoot/sign.ps1" -Target $Target -FilePath @($nsis) }
