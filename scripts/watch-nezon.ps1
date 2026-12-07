# Live frame stats for a Nezon run: run it in a second PowerShell window while the game plays.
# Follows the game log that scripts\play-nezon.ps1 writes (and so the launcher's runs): %TEMP%\ztrx.log.
# Prints one compact line per frame line (one every 5 s): time, fps, ms/frame, preparing, GPU, copy-back,
# and the running median of ms/frame over the samples seen so far. 'device removed' and 'panicked' lines
# are shown in red. When the log is started again by a new run, it follows the new run from its start.
#
# The frame line is an info line from victory_gpu::host: play-nezon.ps1's preset logs it with
# VICTORY_LOG=warn,victory_gpu::host=info. A run with VICTORY_LOG=warn alone writes no frame lines.
#
#   powershell -ExecutionPolicy Bypass -File scripts\watch-nezon.ps1          follow the log now (from its end)
#   powershell -ExecutionPolicy Bypass -File scripts\watch-nezon.ps1 -New     wait for the next run's log
#   powershell -ExecutionPolicy Bypass -File scripts\watch-nezon.ps1 -Log F:\some.log -FromStart
param(
    [switch]$New,
    [string]$Log = '',
    # Read the whole file first instead of only what is written from now on.
    [switch]$FromStart
)
$ErrorActionPreference = 'Continue'
$started = Get-Date

$candidates = if ($Log) { @($Log) } else { @((Join-Path $env:TEMP 'ztrx.log')) }
function Get-NewestLog {
    $candidates | ForEach-Object { Get-Item -LiteralPath $_ -ErrorAction SilentlyContinue } |
        Where-Object { -not $New -or $_.LastWriteTime -gt $started } |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
}

$file = Get-NewestLog
if (-not $file) {
    Write-Host "Waiting for $(if ($New) { 'a new run to write ' })$($candidates -join ' or ') ..."
    while (-not ($file = Get-NewestLog)) { Start-Sleep 1 }
    $FromStart = $true   # a new log: read it from its start
}
$path = $file.FullName
Write-Host "Following $path  (Ctrl+C to stop)"
$header = '{0,-8} {1,7} {2,9} {3,9} {4,7} {5,9} {6,10}' -f 'time', 'fps', 'ms/frame', 'prepare', 'GPU', 'copyback', 'median ms'
Write-Host $header

$pat = [regex]'([0-9.]+) fps, ([0-9.]+) ms/frame \(([0-9.]+) preparing: copies ([0-9.]+) ms [0-9.]+ MB, textures ([0-9.]+) ms[^;]*; ([0-9.]+) on the GPU; ([0-9.]+) copying back'
$ansi = [regex]"\x1b\[[0-9;]*m"
$inv = [Globalization.CultureInfo]::InvariantCulture
$ms = New-Object System.Collections.Generic.List[double]

function Show-Line([string]$line) {
    $line = $ansi.Replace($line, '')
    if ($line -match 'device removed|panicked') { Write-Host $line -ForegroundColor Red; return }
    $m = $pat.Match($line)
    if (-not $m.Success) { return }
    $v = 1..7 | ForEach-Object { [double]::Parse($m.Groups[$_].Value, $inv) }
    $ms.Add($v[1])
    $sorted = $ms.ToArray(); [Array]::Sort($sorted)
    $n = $sorted.Length
    $median = if ($n % 2) { $sorted[($n - 1) / 2] } else { ($sorted[$n / 2 - 1] + $sorted[$n / 2]) / 2 }
    Write-Host ('{0,-8} {1,7:N1} {2,9:N1} {3,9:N1} {4,7:N1} {5,9:N1} {6,10:N1}' -f
        (Get-Date -Format 'HH:mm:ss'), $v[0], $v[1], $v[2], $v[5], $v[6], $median)
}

# The encoding from the file's start: Out-File writes UTF-8 with a BOM for -Encoding utf8, UTF-16 by default.
function Get-Decoder([string]$p) {
    $enc = [Text.UTF8Encoding]::new($false)
    try {
        $fs = [IO.File]::Open($p, 'Open', 'Read', 'ReadWrite, Delete')
        $b = New-Object byte[] 3; $got = $fs.Read($b, 0, 3); $fs.Close()
        if ($got -ge 2 -and $b[0] -eq 0xFF -and $b[1] -eq 0xFE) { $enc = [Text.UnicodeEncoding]::new($false, $true) }
        elseif ($got -ge 2 -and $b[0] -eq 0xFE -and $b[1] -eq 0xFF) { $enc = [Text.UnicodeEncoding]::new($true, $true) }
    } catch {}
    $enc.GetDecoder()
}

# Own tail loop instead of Get-Content -Wait: it reads while the game holds the file open for writing,
# keeps multi-byte characters split across reads whole, and starts over when a new run rewrites the file.
$pos = if ($FromStart) { 0L } else { (Get-Item -LiteralPath $path).Length }
$decoder = Get-Decoder $path
$pending = ''
$buf = New-Object byte[] 65536
$chars = New-Object char[] 131072
while ($true) {
    $info = Get-Item -LiteralPath $path -ErrorAction SilentlyContinue
    if (-not $info) { Start-Sleep -Milliseconds 500; continue }
    if ($info.Length -lt $pos) {
        # Rewritten by a new run: follow it from its start with a fresh median.
        Write-Host "--- new run in $path ---" -ForegroundColor Cyan
        Write-Host $header
        $pos = 0L; $pending = ''; $ms.Clear(); $decoder = Get-Decoder $path
    }
    if ($info.Length -gt $pos) {
        try {
            $fs = [IO.File]::Open($path, 'Open', 'Read', 'ReadWrite, Delete')
            [void]$fs.Seek($pos, 'Begin')
            while (($got = $fs.Read($buf, 0, $buf.Length)) -gt 0) {
                $pos += $got
                $nc = $decoder.GetChars($buf, 0, $got, $chars, 0)
                $pending += [string]::new($chars, 0, $nc)
                $parts = $pending -split "`r?`n"
                $pending = $parts[-1]
                for ($i = 0; $i -lt $parts.Length - 1; $i++) { Show-Line $parts[$i] }
            }
            $fs.Close()
        } catch { Start-Sleep -Milliseconds 500; continue }
    }
    Start-Sleep -Milliseconds 500
}
