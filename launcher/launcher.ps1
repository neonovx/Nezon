# Nezon launcher: a small WinForms window over scripts\play-nezon.ps1.
# Double-click Launch.cmd (or: powershell -ExecutionPolicy Bypass -File launcher.ps1).
# Tests live in tests.json next to this file; Claude threads add entries there.
param([switch]$SelfTest)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
[System.Windows.Forms.Application]::EnableVisualStyles()

$Here      = $PSScriptRoot
$Root      = Split-Path $Here -Parent                      # Nezon-perf
$PlayPs1   = Join-Path $Root "scripts\play-nezon.ps1"
$RunPs1    = Join-Path $Here "run-game.ps1"                # holds GAME_RUN.lock while the game runs
$Config    = Join-Path $Here "tests.json"
$LogsDir   = Join-Path $Here "logs"
$GameLog   = Join-Path $env:TEMP "ztrx.log"
$Lock      = "F:\ProjectModding\GAME_RUN.lock"             # bench.ps1 / capture.ps1 hold this

function Resolve-RepoPath([string]$p) {
    if ([string]::IsNullOrWhiteSpace($p)) { return "" }
    $p = [Environment]::ExpandEnvironmentVariables($p)
    if ([IO.Path]::IsPathRooted($p)) { return $p }
    return [IO.Path]::GetFullPath((Join-Path $Root $p))
}

function Get-Pairs($obj) {
    $h = [ordered]@{}
    if ($obj) { foreach ($pr in $obj.PSObject.Properties) { if ($pr.Name -notlike "_*") { $h[$pr.Name] = [string]$pr.Value } } }
    return $h
}

function Read-Config {
    $raw = [IO.File]::ReadAllText($Config, [Text.Encoding]::UTF8)
    return $raw | ConvertFrom-Json
}

function Get-FramegenState($cfg) {
    $fg = $cfg.framegen
    if (-not $fg) { return @{ ok = $false; why = "No 'framegen' section in tests.json." } }
    $exe = Resolve-RepoPath $fg.exe
    $sl  = Join-Path ([string]$fg.streamline_dir) "sl.interposer.dll"
    if (-not $exe -or -not (Test-Path $exe)) {
        return @{ ok = $false; why = "Not available: no DLSS build at '$($fg.exe)'. DLSS lives on branch dlss-framegen (F:\ProjectModding\Nezon-dlss); build it with cargo build --release -p victory --features mimalloc." }
    }
    if (-not (Test-Path $sl)) {
        return @{ ok = $false; why = "Streamline SDK not found at $($fg.streamline_dir) (needs sl.interposer.dll and the DLSS-G DLLs)." }
    }
    return @{ ok = $true; why = "DLSS Frame Generation (2x) with DLSS Quality, 1440p output. Uses the DLSS build ($exe). New and untested in the game: save the log after."; exe = $exe }
}

function Test-GameBusy {
    $msgs = @()
    if (Test-Path $Lock) {
        $who = (Get-Content $Lock -Raw -ErrorAction SilentlyContinue)
        if ($who) { $who = $who.Trim() }
        $msgs += "GAME_RUN.lock is held: $who"
    }
    $procs = @(Get-Process victory -ErrorAction SilentlyContinue)
    if ($procs.Count -gt 0) {
        $msgs += "victory.exe is already running (PID $(($procs | ForEach-Object Id) -join ', '))."
    }
    return $msgs
}

function Format-Arg([string]$a) {
    if ($a -match '[\s"]') { return '"' + ($a -replace '"', '\"') + '"' }
    return $a
}

# Builds the launch: what play-nezon.ps1 gets, and the VICTORY_* variables.
function New-Launch($entry, $cfg, [string]$game, [string]$console, [bool]$framegen) {
    $exe  = Resolve-RepoPath $entry.exe
    $vars  = Get-Pairs $entry.env
    $pargs = @(); if ($entry.args) { $pargs = @($entry.args | ForEach-Object { [string]$_ }) }
    if ($framegen) {
        $st = Get-FramegenState $cfg
        $exe = $st.exe
        foreach ($kv in (Get-Pairs $cfg.framegen.env).GetEnumerator()) { $vars[$kv.Key] = $kv.Value }
        $vars["VICTORY_STREAMLINE_DIR"] = [string]$cfg.framegen.streamline_dir
    }
    if ($console -and -not ($pargs -contains "-Console")) { $pargs += @("-Console", $console) }
    $name = [string]$entry.name; if ($framegen) { $name += " + DLSS FG" }
    $all = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", $RunPs1, "-LockText", "Neon playing from the launcher: $name",
             "-Game", $game, "-Exe", $exe) + $pargs
    return [pscustomobject]@{
        Name = $name; Exe = $exe; Env = $vars; PlayArgs = $pargs
        Arguments = ($all | ForEach-Object { Format-Arg $_ }) -join " "
    }
}

function Get-CommandText($l, [string]$game) {
    $lines = @()
    foreach ($kv in $l.Env.GetEnumerator()) { $lines += "`$env:$($kv.Key)='$($kv.Value)'" }
    $tail = ($l.PlayArgs | ForEach-Object { Format-Arg $_ }) -join " "
    $lines += "& '$PlayPs1' -Game '$game' -Exe '$($l.Exe)' $tail".TrimEnd()
    return $lines -join "`r`n"
}

if ($SelfTest) {
    # Checks the config and the launch it would make, without starting anything.
    $cfg = Read-Config
    $entries = @($cfg.play) + @($cfg.tests)
    foreach ($e in $entries) {
        $l = New-Launch $e $cfg $cfg.game "" $false
        "[{0}] exe exists={1}`n  {2}`n  env: {3}" -f $l.Name, (Test-Path $l.Exe), $l.Arguments, (($l.Env.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join " ")
    }
    $fg = Get-FramegenState $cfg
    "framegen ok=$($fg.ok): $($fg.why)"
    "busy: $((Test-GameBusy) -join ' | ')"
    exit 0
}

# ---------------------------------------------------------------- window
$cfg = Read-Config
$script:proc = $null; $script:running = $null; $script:started = $null

$form = New-Object Windows.Forms.Form
$form.Text = "Nezon launcher"
$form.Size = New-Object Drawing.Size(640, 660)
$form.StartPosition = "CenterScreen"
$form.Font = New-Object Drawing.Font("Segoe UI", 9.5)
$form.FormBorderStyle = "FixedSingle"; $form.MaximizeBox = $false

function Add-Ctl($c, $x, $y, $w, $h) { $c.Location = New-Object Drawing.Point($x, $y); $c.Size = New-Object Drawing.Size($w, $h); $form.Controls.Add($c); return $c }

# Game + console
$l1 = Add-Ctl (New-Object Windows.Forms.Label) 14 14 60 22; $l1.Text = "Game"
$gameBox = Add-Ctl (New-Object Windows.Forms.TextBox) 76 12 450 24; $gameBox.Text = $cfg.game
$browse = Add-Ctl (New-Object Windows.Forms.Button) 532 11 80 26; $browse.Text = "Browse..."
$browse.Add_Click({
    $d = New-Object Windows.Forms.OpenFileDialog; $d.Filter = "Game exe (*.exe)|*.exe"
    if ($d.ShowDialog() -eq "OK") { $gameBox.Text = $d.FileName }
})
$l2 = Add-Ctl (New-Object Windows.Forms.Label) 14 46 60 22; $l2.Text = "Console"
$consoleBox = Add-Ctl (New-Object Windows.Forms.ComboBox) 76 44 160 24
$consoleBox.DropDownStyle = "DropDownList"; [void]$consoleBox.Items.AddRange(@("Series X", "Series S")); $consoleBox.SelectedIndex = 0

# Play
$play = Add-Ctl (New-Object Windows.Forms.Button) 14 80 598 64
$play.Text = "PLAY"; $play.Font = New-Object Drawing.Font("Segoe UI", 18, [Drawing.FontStyle]::Bold)
$play.BackColor = [Drawing.Color]::FromArgb(16, 124, 16); $play.ForeColor = [Drawing.Color]::White; $play.FlatStyle = "Flat"
$playInfo = Add-Ctl (New-Object Windows.Forms.Label) 14 148 598 20; $playInfo.ForeColor = [Drawing.Color]::DimGray

# DLSS FG
$fgBox = Add-Ctl (New-Object Windows.Forms.CheckBox) 14 174 260 24; $fgBox.Text = "DLSS Frame Generation"
$fgWhy = Add-Ctl (New-Object Windows.Forms.Label) 34 198 578 36; $fgWhy.ForeColor = [Drawing.Color]::DimGray

# Tests
$grp = Add-Ctl (New-Object Windows.Forms.GroupBox) 14 240 598 300; $grp.Text = "Tests other threads want you to try"
$testBox = New-Object Windows.Forms.ComboBox; $testBox.DropDownStyle = "DropDownList"
$testBox.Location = New-Object Drawing.Point(12, 26); $testBox.Size = New-Object Drawing.Size(470, 24); $grp.Controls.Add($testBox)
$runTest = New-Object Windows.Forms.Button; $runTest.Text = "Run test"
$runTest.Location = New-Object Drawing.Point(490, 25); $runTest.Size = New-Object Drawing.Size(96, 27); $grp.Controls.Add($runTest)
$details = New-Object Windows.Forms.TextBox; $details.Multiline = $true; $details.ReadOnly = $true; $details.ScrollBars = "Vertical"
$details.Location = New-Object Drawing.Point(12, 58); $details.Size = New-Object Drawing.Size(574, 196); $grp.Controls.Add($details)
$reload = New-Object Windows.Forms.Button; $reload.Text = "Reload list"
$reload.Location = New-Object Drawing.Point(12, 262); $reload.Size = New-Object Drawing.Size(100, 27); $grp.Controls.Add($reload)
$editCfg = New-Object Windows.Forms.Button; $editCfg.Text = "Edit tests.json"
$editCfg.Location = New-Object Drawing.Point(118, 262); $editCfg.Size = New-Object Drawing.Size(120, 27); $grp.Controls.Add($editCfg)
$copyCmd = New-Object Windows.Forms.Button; $copyCmd.Text = "Copy as PowerShell"
$copyCmd.Location = New-Object Drawing.Point(244, 262); $copyCmd.Size = New-Object Drawing.Size(150, 27); $grp.Controls.Add($copyCmd)

# Bottom
$saveLog = Add-Ctl (New-Object Windows.Forms.Button) 14 550 150 30; $saveLog.Text = "Save log"
$openLogs = Add-Ctl (New-Object Windows.Forms.Button) 170 550 150 30; $openLogs.Text = "Open saved logs"
$status = Add-Ctl (New-Object Windows.Forms.Label) 14 588 598 34; $status.ForeColor = [Drawing.Color]::DarkSlateGray

function Set-Status([string]$t) { $status.Text = $t }

function Update-Fg {
    $st = Get-FramegenState $cfg
    $fgBox.Enabled = $st.ok; if (-not $st.ok) { $fgBox.Checked = $false }
    $fgWhy.Text = $st.why
}

function Update-Tests {
    $testBox.Items.Clear()
    foreach ($t in @($cfg.tests)) { if ($t) { [void]$testBox.Items.Add([string]$t.name) } }
    if ($testBox.Items.Count -gt 0) { $testBox.SelectedIndex = 0 } else { $details.Text = "No pending tests." }
    $runTest.Enabled = $testBox.Items.Count -gt 0
    $pe = Resolve-RepoPath $cfg.play.exe
    $playInfo.Text = "$($cfg.play.name)  -  " + $(if (Test-Path $pe) { "built $((Get-Item $pe).LastWriteTime.ToString('MMM d HH:mm'))" } else { "MISSING: $pe" })
}

function Get-SelectedTest { if ($testBox.SelectedIndex -ge 0) { return @($cfg.tests)[$testBox.SelectedIndex] } return $null }

function Get-ConsoleArg { if ($consoleBox.SelectedIndex -eq 1) { return "series-s" } return "" }

$testBox.Add_SelectedIndexChanged({
    $t = Get-SelectedTest; if (-not $t) { return }
    $exe = Resolve-RepoPath $t.exe
    $envs = (Get-Pairs $t.env).GetEnumerator() | ForEach-Object { "    $($_.Key)=$($_.Value)" }
    $details.Text = (@(
        ("Exe: $exe" + $(if (Test-Path $exe) { "" } else { "   (MISSING)" })),
        "Env:") + @($envs) + @(
        "Args: $(if ($t.args) { $t.args -join ' ' } else { '(none; cool_fox preset)' })",
        "",
        "What to look for:",
        [string]$t.look_for,
        "",
        "From: $($t.from)   Added: $($t.added)"
    )) -join "`r`n"
})

function Start-Game($entry, [bool]$fg) {
    if ($script:proc -and -not $script:proc.HasExited) { [void][Windows.Forms.MessageBox]::Show("A game started from here is still running.", "Nezon launcher"); return }
    $game = $gameBox.Text
    if (-not (Test-Path $game)) { [void][Windows.Forms.MessageBox]::Show("Game not found:`n$game", "Nezon launcher"); return }
    $l = New-Launch $entry $cfg $game (Get-ConsoleArg) $fg
    if (-not (Test-Path $l.Exe)) { [void][Windows.Forms.MessageBox]::Show("Emulator exe not found:`n$($l.Exe)", "Nezon launcher"); return }
    $busy = Test-GameBusy
    if ($busy.Count -gt 0) {
        $r = [Windows.Forms.MessageBox]::Show(("The GPU looks busy (a bench or screenshot run from another thread?):`n`n" + ($busy -join "`n") + "`n`nTwo runs at once will skew its timings. Launch anyway?"), "Nezon launcher", "YesNo", "Warning", "Button2")
        if ($r -ne "Yes") { return }
    }
    $psi = New-Object Diagnostics.ProcessStartInfo
    $psi.FileName = "powershell.exe"; $psi.Arguments = $l.Arguments
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true; $psi.WorkingDirectory = $Root
    foreach ($k in @($psi.EnvironmentVariables.Keys)) { if ($k -like "VICTORY_*") { $psi.EnvironmentVariables.Remove($k) } }
    foreach ($kv in $l.Env.GetEnumerator()) { $psi.EnvironmentVariables[$kv.Key] = $kv.Value }
    $script:proc = [Diagnostics.Process]::Start($psi)
    $script:running = $l.Name; $script:started = Get-Date
    Set-Status "Running: $($script:running)"
}

$play.Add_Click({ Start-Game $cfg.play $fgBox.Checked })
$runTest.Add_Click({ $t = Get-SelectedTest; if ($t) { Start-Game $t $false } })
$reload.Add_Click({
    try { $script:cfg = Read-Config; Update-Tests; Update-Fg; Set-Status "Reloaded tests.json ($(@($cfg.tests).Count) tests)." }
    catch { [void][Windows.Forms.MessageBox]::Show("tests.json could not be read:`n$($_.Exception.Message)", "Nezon launcher") }
})
$editCfg.Add_Click({ Start-Process notepad.exe $Config })
$copyCmd.Add_Click({
    $t = Get-SelectedTest; if (-not $t) { return }
    [Windows.Forms.Clipboard]::SetText((Get-CommandText (New-Launch $t $cfg $gameBox.Text (Get-ConsoleArg) $false) $gameBox.Text))
    Set-Status "Copied the PowerShell commands for '$($t.name)'."
})
$saveLog.Add_Click({
    if (-not (Test-Path $GameLog)) { Set-Status "No log at $GameLog yet."; return }
    New-Item -ItemType Directory -Force $LogsDir | Out-Null
    $tag = if ($script:running) { ($script:running -replace '[^A-Za-z0-9]+', '-').Trim('-') } else { "run" }
    if ($tag.Length -gt 40) { $tag = $tag.Substring(0, 40) }
    $dst = Join-Path $LogsDir ("ztrx-{0}-{1}.log" -f (Get-Date -Format "yyyyMMdd-HHmmss"), $tag)
    Copy-Item $GameLog $dst
    Set-Status "Saved: $dst"
})
$openLogs.Add_Click({ New-Item -ItemType Directory -Force $LogsDir | Out-Null; Start-Process explorer.exe $LogsDir })

$timer = New-Object Windows.Forms.Timer; $timer.Interval = 1000
$timer.Add_Tick({
    if ($script:proc) {
        if ($script:proc.HasExited) {
            $code = $script:proc.ExitCode; $script:proc = $null
            Set-Status "Finished: $($script:running) (exit $code). Press Save log to keep $GameLog."
        } else {
            $m = [int]((Get-Date) - $script:started).TotalMinutes
            Set-Status "Running: $($script:running) ($m min)"
        }
    } elseif (-not $status.Text.StartsWith("Finished") -and -not $status.Text.StartsWith("Saved") -and -not $status.Text.StartsWith("Copied") -and -not $status.Text.StartsWith("Reloaded")) {
        $b = Test-GameBusy
        if ($b.Count -gt 0) { Set-Status ("Busy: " + ($b -join "  ")) } else { Set-Status "Ready." }
    }
})
$form.Add_FormClosing({ $timer.Stop() })   # a running game keeps going; run-game.ps1 frees the lock

Update-Tests; Update-Fg; Set-Status "Ready."
$form.Add_Shown({ $play.Focus() })
$timer.Start()
[void]$form.ShowDialog()
