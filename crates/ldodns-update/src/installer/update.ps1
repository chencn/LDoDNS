# Runs outside the application so Windows can replace both native executables.
# Passed with -Command; parameters come from LDODNS_UPDATE_* environment variables.
$ErrorActionPreference = 'Stop'
$ParentId = [int]$env:LDODNS_UPDATE_PARENT
$Setup = $env:LDODNS_UPDATE_SETUP
$Version = $env:LDODNS_UPDATE_VERSION
$Executable = $env:LDODNS_UPDATE_EXE
$Relaunch = $env:LDODNS_UPDATE_RELAUNCH
$Expected = $env:LDODNS_UPDATE_SHA256
$ResultFile = if ($Setup) { Join-Path (Split-Path -Parent $Setup) 'install-result.json' }
$LogFile = if ($Setup) { Join-Path (Split-Path -Parent $Setup) 'install-error.log' }
$held = $null
function Get-Sha256([IO.Stream]$stream) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { -join ($sha.ComputeHash($stream) | ForEach-Object { $_.ToString('x2') }) }
    finally { $sha.Dispose() }
}
function Start-Ldodns([string]$Arguments) {
    if (-not (Test-Path -LiteralPath $Executable)) { return }
    $dir = Split-Path -Parent $Executable
    if ($Arguments) {
        Start-Process -FilePath $Executable -WorkingDirectory $dir -ArgumentList $Arguments | Out-Null
    } else {
        Start-Process -FilePath $Executable -WorkingDirectory $dir | Out-Null
    }
}
try {
    Remove-Item -Path Env:LDODNS_UPDATE_* -ErrorAction SilentlyContinue
    $parent = Get-Process -Id $ParentId -ErrorAction SilentlyContinue
    if ($parent) { $parent.WaitForExit() }
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $deadline -and (Get-Process -Name 'ldodns' -ErrorAction SilentlyContinue)) {
        Start-Sleep -Milliseconds 300
    }
    $directory = Split-Path -Parent $Executable
    $held = [IO.File]::Open($Setup, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    if (-not $Expected -or (Get-Sha256 $held) -ne $Expected) {
        throw 'the update package changed after it was verified'
    }
    $before = (Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash
    # NSIS requires /D to be last and unquoted; it consumes the remaining command line.
    $process = Start-Process -FilePath $Setup -ArgumentList "/S /D=$directory" -Wait -PassThru
    if ($process.ExitCode -notin @(0, 1641, 3010)) { throw "installer failed with $($process.ExitCode)" }
    $after = (Get-FileHash -LiteralPath $Executable -Algorithm SHA256).Hash
    if ($process.ExitCode -eq 0 -and $after -eq $before) {
        throw 'the installer left the application unchanged'
    }
    $held.Dispose()
    $held = $null
    if ($Relaunch -eq '1') {
        Start-Ldodns '--autostart'
    } else {
        Start-Ldodns ''
    }
    if ($ResultFile) { Remove-Item -LiteralPath $ResultFile -ErrorAction SilentlyContinue }
    if ($LogFile) { Remove-Item -LiteralPath $LogFile -ErrorAction SilentlyContinue }
    exit 0
} catch {
    if ($held) { $held.Dispose() }
    $message = $_.Exception.Message
    if (-not $message) { $message = ($_ | Out-String).Trim() }
    if ($LogFile) {
        try {
            [IO.File]::WriteAllText($LogFile, ($_ | Out-String), (New-Object System.Text.UTF8Encoding($false)))
        } catch { }
    }
    if ($ResultFile -and $Setup -and $Expected) {
        try {
            $payload = @{
                error = $message
                version = $Version
                setup = $Setup
                sha256 = $Expected
            } | ConvertTo-Json -Compress
            [IO.File]::WriteAllText($ResultFile, $payload, (New-Object System.Text.UTF8Encoding($false)))
        } catch { }
    }
    try { Start-Ldodns '' } catch { }
    exit 1
}