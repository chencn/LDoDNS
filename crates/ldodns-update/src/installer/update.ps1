# Runs outside the application so Windows can replace both native executables.
# Passed with -Command; parameters come from LDODNS_UPDATE_* environment variables.
$ErrorActionPreference = 'Stop'
$ParentId = [int]$env:LDODNS_UPDATE_PARENT
$Setup = $env:LDODNS_UPDATE_SETUP
$Executable = $env:LDODNS_UPDATE_EXE
$Relaunch = $env:LDODNS_UPDATE_RELAUNCH
$Expected = $env:LDODNS_UPDATE_SHA256
$held = $null
function Get-Sha256([IO.Stream]$stream) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { -join ($sha.ComputeHash($stream) | ForEach-Object { $_.ToString('x2') }) }
    finally { $sha.Dispose() }
}
$Log = if ($Setup) { Join-Path (Split-Path -Parent $Setup) 'install-error.log' }
try {
    Remove-Item -Path Env:LDODNS_UPDATE_*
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
    $arguments = if ($Relaunch -eq '1') { '--autostart' } else { '' }
    Start-Process -FilePath $Executable -WorkingDirectory $directory -ArgumentList $arguments
    exit 0
} catch {
    if ($held) { $held.Dispose() }
    if ($Log) {
        try { $_ | Out-String | Set-Content -Path $Log -ErrorAction Stop }
        catch { Write-Error "could not write $Log" -ErrorAction Continue }
    }
    try {
        Add-Type -AssemblyName System.Windows.Forms
        [System.Windows.Forms.MessageBox]::Show(
            "自动安装失败，请手动运行已下载的安装包：`n$Setup",
            'LDoDNS 更新失败',
            [System.Windows.Forms.MessageBoxButtons]::OK,
            [System.Windows.Forms.MessageBoxIcon]::Error) | Out-Null
    } catch { }
    exit 1
}
