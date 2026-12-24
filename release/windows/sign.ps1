param(
    [Parameter(Mandatory)][string]$Target,
    [Parameter(Mandatory)][string[]]$FilePath
)
$ErrorActionPreference = 'Stop'
if (-not $env:WINDOWS_CERTIFICATE_THUMBPRINT) { return }
$thumb = $env:WINDOWS_CERTIFICATE_THUMBPRINT
foreach ($file in $FilePath) {
    & signtool.exe sign /fd SHA256 /sha1 $thumb /tr http://timestamp.digicert.com /td SHA256 $file
    if ($LASTEXITCODE -ne 0) { throw "signtool failed for $file" }
}
