param(
    [Parameter(Mandatory = $true)][string]$InstallDir
)

# Keep this script ASCII-only: Windows PowerShell 5.1 reads BOM-less scripts as ANSI.
# Use CIM instead of Get-Process.Path here: the NSIS nsExec host does not always
# expose Process.Path, while Win32_Process.ExecutablePath works reliably.
$ErrorActionPreference = 'SilentlyContinue'
$dir = [IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
$prefix = $dir + '\'
$exe = Join-Path $dir 'ldodns.exe'
$wasRunning = $false

try {
    $processes = @(Get-CimInstance Win32_Process -Filter "Name='ldodns.exe'" | Where-Object {
        $_.ExecutablePath -and $_.ExecutablePath.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)
    })
    $wasRunning = @($processes | Where-Object {
        $_.CommandLine -match '(^|\s)daemon(\s|$)'
    }).Count -gt 0
} catch { }

if ($wasRunning -and (Test-Path -LiteralPath $exe)) {
    try { & $exe helper-stop | Out-Null } catch { }
}

$deadline = (Get-Date).AddSeconds(15)
do {
    $alive = @(Get-CimInstance Win32_Process -Filter "Name='ldodns.exe'" | Where-Object {
        $_.ExecutablePath -and $_.ExecutablePath.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)
    })
    if ($alive.Count -eq 0) { break }
    foreach ($proc in $alive) {
        try { Stop-Process -Id $proc.ProcessId -Force -ErrorAction SilentlyContinue } catch { }
    }
    Start-Sleep -Milliseconds 250
} while ((Get-Date) -lt $deadline)

# Wait until the executable is no longer locked by a dying process.
if (Test-Path -LiteralPath $exe) {
    $unlock = (Get-Date).AddSeconds(5)
    while ((Get-Date) -lt $unlock) {
        try {
            $stream = [IO.File]::Open($exe, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
            $stream.Close()
            break
        } catch { Start-Sleep -Milliseconds 200 }
    }
}

if ($wasRunning) { exit 0 } else { exit 1 }