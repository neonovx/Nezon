# Nezon launcher: a small WinForms window over scripts\play-nezon.ps1.
# Double-click Launch.cmd (or: powershell -ExecutionPolicy Bypass -File launcher.ps1).
# Tests live in tests.json next to this file; Claude threads add entries there.
param([switch]$SelfTest, [switch]$SaveTest)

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
$OwnData   = Join-Path $env:LOCALAPPDATA "ztrx\data"         # Neon's real save (play-nezon.ps1's default)
$CopyRoot  = Join-Path $env:LOCALAPPDATA "nezon-launcher\saves"  # the launcher only ever writes saves here
$SaveZips  = "F:\ProjectModding\savefiles"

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
    return @{ ok = $true; why = "2x frames with DLSS Quality at 1440p, from the DLSS build (Nezon-dlss). New and untested in the game: save the log after."; exe = $exe }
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

# ---------------------------------------------------------------- saves
# Every save other than Neon's own is played from a copy under $CopyRoot, so a
# test can never write into Neon's real save or into a thread's pristine copy.

function Get-Slug([string]$s) { ($s -replace '[^A-Za-z0-9]+', '-').Trim('-').ToLower() }

function New-Save([string]$name, [string]$kind, [string]$source) {
    return [pscustomobject]@{ Name = $name; Kind = $kind; Source = $source }
}

function Get-SaveSources($cfg) {
    $list = New-Object System.Collections.ArrayList
    [void]$list.Add((New-Save "Your own save (plays your real save)" "own" $OwnData))
    $seen = @{}
    foreach ($s in @($cfg.saves)) {
        if (-not $s) { continue }
        $src = [Environment]::ExpandEnvironmentVariables([string]$s.source)
        $kind = if ($src -like "*.zip") { "zip" } else { "folder" }
        if (Test-Path $src) { [void]$list.Add((New-Save "$($s.name) (test copy)" $kind $src)); $seen[$src.ToLower()] = 1 }
    }
    foreach ($d in Get-ChildItem $env:LOCALAPPDATA -Directory -Filter "nezon-*" -ErrorAction SilentlyContinue) {
        $p = Join-Path $d.FullName "pristine"
        if ((Test-Path $p) -and -not $seen[$p.ToLower()]) { [void]$list.Add((New-Save "$($d.Name) pristine (test copy)" "folder" $p)) }
    }
    foreach ($z in Get-ChildItem $SaveZips -Filter *.zip -ErrorAction SilentlyContinue) {
        if (-not $seen[$z.FullName.ToLower()]) { [void]$list.Add((New-Save "$($z.BaseName) (zip, test copy)" "zip" $z.FullName)) }
    }
    return $list
}

function Test-Within([string]$path, [string]$dir) {
    $p = [IO.Path]::GetFullPath($path).TrimEnd('\'); $d = [IO.Path]::GetFullPath($dir).TrimEnd('\')
    return ($p -ieq $d) -or $p.StartsWith($d + '\', [StringComparison]::OrdinalIgnoreCase)
}

# Refuses any path the launcher must not write: outside $CopyRoot, Neon's save, or the source.
function Assert-CopyTarget([string]$target, [string]$source) {
    $root = [IO.Path]::GetFullPath($CopyRoot).TrimEnd('\')
    if (-not ([IO.Path]::GetFullPath($target).StartsWith($root + '\', [StringComparison]::OrdinalIgnoreCase))) { throw "refusing to write outside $root : $target" }
    if ((Test-Within $target $OwnData) -or (Test-Within $OwnData $target)) { throw "refusing to write over your own save: $target" }
    if ($source -and ((Test-Within $target $source) -or (Test-Within $source $target))) { throw "refusing: the copy and its source overlap ($target, $source)" }
}

# The data folder play-nezon.ps1 gets for a save: Neon's own as it is, or a copy
# under $CopyRoot (made fresh when $fresh, or when there is none yet).
function Get-SaveData($save, [bool]$fresh) {
    if ($save.Kind -eq "own") { return $OwnData }
    $target = Join-Path $CopyRoot (Get-Slug $save.Name)
    Assert-CopyTarget $target $save.Source
    if (-not $fresh -and (Test-Path $target)) { return $target }
    if (Test-Path $target) { Remove-Item $target -Recurse -Force }
    New-Item -ItemType Directory -Force $target | Out-Null
    if ($save.Kind -eq "folder") {
        Copy-Item (Join-Path $save.Source "*") $target -Recurse -Force
        return $target
    }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($save.Source)
    try { $whole = @($zip.Entries | Where-Object { $_.FullName -match '^[^/]+/saves/' }).Count -gt 0 } finally { $zip.Dispose() }
    if ($whole) {
        [IO.Compression.ZipFile]::ExtractToDirectory($save.Source, $target)
        return $target
    }
    # A zip of save slots only: added to a copy of Neon's save (the copy, never the real one).
    Copy-Item (Join-Path $OwnData "*") $target -Recurse -Force
    $slots = Get-ChildItem (Join-Path $target "*\saves\*\*") -Directory -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $slots) { throw "the copy of your save has no saves folder to add the slot to" }
    $tmp = Join-Path $CopyRoot ("_unzip-" + [guid]::NewGuid().ToString("N"))
    [IO.Compression.ZipFile]::ExtractToDirectory($save.Source, $tmp)
    Copy-Item (Join-Path $tmp "*") $slots.FullName -Recurse -Force
    Remove-Item $tmp -Recurse -Force
    return $target
}

# Builds the launch: what play-nezon.ps1 gets, and the VICTORY_* variables.
function New-Launch($entry, $cfg, [string]$game, [string]$console, [bool]$framegen, [string]$data = "", [string]$saveLabel = "") {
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
    if ($data -and -not ($pargs -contains "-Data")) { $pargs += @("-Data", $data) }
    $name = [string]$entry.name; if ($framegen) { $name += " + DLSS FG" }
    if ($saveLabel) { $name += " [save: $saveLabel]" }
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
    if ($fg.ok) {
        $l = New-Launch $cfg.play $cfg $cfg.game "" $true "C:\example\data"
        "[{0}]`n  {1}`n  env: {2}" -f $l.Name, $l.Arguments, (($l.Env.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join " ")
    }
    foreach ($s in Get-SaveSources $cfg) { "save: [{0}] {1} <- {2}" -f $s.Kind, $s.Name, $s.Source }
    "busy: $((Test-GameBusy) -join ' | ')"
    exit 0
}

if ($SaveTest) {
    # Makes a fresh copy of every save that is not Neon's own, and checks that
    # Neon's save and every source are byte for byte as they were.
    function Get-TreeHash([string]$p) {
        if ($p -like "*.zip") { return (Get-FileHash $p).Hash }
        ((Get-ChildItem $p -Recurse -File | Sort-Object FullName | ForEach-Object { $_.FullName.Substring($p.Length) + ":" + (Get-FileHash $_.FullName).Hash }) -join "`n").GetHashCode()
    }
    $cfg = Read-Config
    $all = Get-SaveSources $cfg
    $before = @{}; foreach ($s in $all) { $before[$s.Source] = Get-TreeHash $s.Source }
    foreach ($s in $all | Where-Object { $_.Kind -ne "own" }) {
        $d = Get-SaveData $s $true
        $slots = @(Get-ChildItem (Join-Path $d "*\saves\*\*") -Directory -ErrorAction SilentlyContinue | ForEach-Object { Get-ChildItem $_.FullName -Directory } | ForEach-Object Name)
        "{0} -> {1} ({2} slots: {3})" -f $s.Name, $d, $slots.Count, ($slots -join ", ")
    }
    foreach ($s in $all) { if ((Get-TreeHash $s.Source) -ne $before[$s.Source]) { "CHANGED: $($s.Source)" } else { "unchanged: $($s.Source)" } }
    foreach ($bad in @($OwnData, (Join-Path $OwnData "x"), "C:\Temp\x")) { try { Assert-CopyTarget $bad ""; "NOT REFUSED: $bad" } catch { "refused: $bad" } }
    exit 0
}
# ---------------------------------------------------------------- window
$cfg = Read-Config
$script:proc = $null; $script:running = $null; $script:started = $null

$form = New-Object Windows.Forms.Form
$form.Text = "Nezon launcher"
$form.Size = New-Object Drawing.Size(640, 694)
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

# Save
$l3 = Add-Ctl (New-Object Windows.Forms.Label) 14 80 60 22; $l3.Text = "Save"
$saveBox = Add-Ctl (New-Object Windows.Forms.ComboBox) 76 78 290 24; $saveBox.DropDownStyle = "DropDownList"
$saveBrowse = Add-Ctl (New-Object Windows.Forms.Button) 372 77 80 26; $saveBrowse.Text = "Browse..."
$freshBox = Add-Ctl (New-Object Windows.Forms.CheckBox) 460 79 160 24; $freshBox.Text = "Fresh copy each run"; $freshBox.Checked = $true
$tips = New-Object Windows.Forms.ToolTip
$tips.SetToolTip($saveBox, "Your own save is played as it is. Anything else is copied to $CopyRoot first, so your real save and the threads' pristine copies are never written.")
$tips.SetToolTip($freshBox, "On: each run starts from the save as it was. Off: a test copy keeps its progress between runs.")
$script:saves = New-Object System.Collections.ArrayList

function Update-Saves([string]$keep) {
    $script:saves.Clear()
    foreach ($s in Get-SaveSources $cfg) { [void]$script:saves.Add($s) }
    foreach ($s in @($script:browsed)) { if ($s) { [void]$script:saves.Add($s) } }
    $saveBox.Items.Clear()
    foreach ($s in $script:saves) { [void]$saveBox.Items.Add($s.Name) }
    $i = if ($keep) { $saveBox.Items.IndexOf($keep) } else { -1 }
    $saveBox.SelectedIndex = [Math]::Max(0, $i)
}
$script:browsed = New-Object System.Collections.ArrayList
$saveBrowse.Add_Click({
    $d = New-Object Windows.Forms.FolderBrowserDialog
    $d.Description = "Pick a save folder (one with a 7952987A folder inside). It is copied, never played in place, unless it is your own save."
    if ($d.ShowDialog() -ne "OK") { return }
    $p = $d.SelectedPath
    if (Test-Within $p $OwnData) { $saveBox.SelectedIndex = 0; return }
    if (Test-Within $p $CopyRoot) { [void][Windows.Forms.MessageBox]::Show("That folder is one of the launcher's own copies. Pick the original instead.", "Nezon launcher"); return }
    if (-not (Get-ChildItem $p -Directory -ErrorAction SilentlyContinue | Where-Object { Test-Path (Join-Path $_.FullName "saves") })) {
        $r = [Windows.Forms.MessageBox]::Show("$p has no folder with a 'saves' folder inside, so it may not be a save folder. Use it anyway?", "Nezon launcher", "YesNo", "Question")
        if ($r -ne "Yes") { return }
    }
    $s = New-Save ("{0} (browsed, test copy)" -f (Split-Path $p -Leaf)) "folder" $p
    [void]$script:browsed.Add($s)
    Update-Saves $s.Name
})

# Play
$play = Add-Ctl (New-Object Windows.Forms.Button) 14 114 598 64
$play.Text = "PLAY"; $play.Font = New-Object Drawing.Font("Segoe UI", 18, [Drawing.FontStyle]::Bold)
$play.BackColor = [Drawing.Color]::FromArgb(16, 124, 16); $play.ForeColor = [Drawing.Color]::White; $play.FlatStyle = "Flat"
$playInfo = Add-Ctl (New-Object Windows.Forms.Label) 14 182 598 20; $playInfo.ForeColor = [Drawing.Color]::DimGray

# DLSS FG
$fgBox = Add-Ctl (New-Object Windows.Forms.CheckBox) 14 208 260 24; $fgBox.Text = "DLSS Frame Generation"
$fgWhy = Add-Ctl (New-Object Windows.Forms.Label) 34 232 578 36; $fgWhy.ForeColor = [Drawing.Color]::DimGray

# Tests
$grp = Add-Ctl (New-Object Windows.Forms.GroupBox) 14 274 598 300; $grp.Text = "Tests other threads want you to try"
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
$saveLog = Add-Ctl (New-Object Windows.Forms.Button) 14 584 150 30; $saveLog.Text = "Save log"
$openLogs = Add-Ctl (New-Object Windows.Forms.Button) 170 584 150 30; $openLogs.Text = "Open saved logs"
$status = Add-Ctl (New-Object Windows.Forms.Label) 14 622 598 34; $status.ForeColor = [Drawing.Color]::DarkSlateGray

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
    $busy = Test-GameBusy
    if ($busy.Count -gt 0) {
        $r = [Windows.Forms.MessageBox]::Show(("The GPU looks busy (a bench or screenshot run from another thread?):`n`n" + ($busy -join "`n") + "`n`nTwo runs at once will skew its timings. Launch anyway?"), "Nezon launcher", "YesNo", "Warning", "Button2")
        if ($r -ne "Yes") { return }
    }
    $save = $script:saves[[Math]::Max(0, $saveBox.SelectedIndex)]
    $data = ""
    if (@($entry.args) -contains "-Data") {
        Set-Status "This test names its own save (-Data); the Save choice is not used."
    } else {
        try {
            if ($save.Kind -ne "own") { Set-Status "Copying the save '$($save.Name)'..."; $form.Refresh() }
            $data = Get-SaveData $save $freshBox.Checked
        } catch { [void][Windows.Forms.MessageBox]::Show("The save could not be prepared:`n$($_.Exception.Message)", "Nezon launcher"); return }
    }
    $label = if ($save.Kind -ne "own" -and $data) { $save.Name -replace ' \([^()]*\)$', '' } else { "" }
    $l = New-Launch $entry $cfg $game (Get-ConsoleArg) $fg $data $label
    if (-not (Test-Path $l.Exe)) { [void][Windows.Forms.MessageBox]::Show("Emulator exe not found:`n$($l.Exe)", "Nezon launcher"); return }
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
    try { $script:cfg = Read-Config; Update-Tests; Update-Fg; Update-Saves ([string]$saveBox.SelectedItem); Set-Status "Reloaded tests.json ($(@($cfg.tests).Count) tests)." }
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

Update-Tests; Update-Fg; Update-Saves ""; Set-Status "Ready."
$form.Add_Shown({ $play.Focus() })
$timer.Start()
[void]$form.ShowDialog()
