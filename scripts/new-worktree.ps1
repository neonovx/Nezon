# Creates a WIP worktree the way F:\ProjectModding\CLAUDE.md (Thread Protocol step 3) asks, from Windows git
# (a Cowork/VM shell writes /sessions/... gitdir paths and leaves .lock files behind):
#   1. git worktree add F:\ProjectModding\worktrees\<Name> on a new branch <Branch> from <Base> (default unified),
#      or on an existing <Branch> when it already exists;
#   2. copies the git-ignored files listed in Nezon-perf\.worktreeinclude (bcpack-tables.bin is needed to build;
#      .mcp.json, rust-analyzer.toml, .claude\, .symposium\ for Claude tooling);
#   3. writes <worktree>\.claude-owner (thread / item / results).
#
#   powershell -File scripts\new-worktree.ps1 -Name Nezon-foo -Branch foo -Thread "Foo port" -Item W13 -Results foo-port
#
# The worktree guard still binds a session at its first Edit/Write inside the worktree (or its cwd there at the
# first edit): make that first edit in the new worktree (e.g. append to .claude-owner) to bind the thread to it.
param(
    [Parameter(Mandatory)][string]$Name,
    [Parameter(Mandatory)][string]$Branch,
    [string]$Base = "unified",
    [Parameter(Mandatory)][string]$Thread,
    [Parameter(Mandatory)][string]$Item,
    [Parameter(Mandatory)][string]$Results,
    [switch]$DryRun
)
$perf = "F:\ProjectModding\Nezon-perf"
$wt = Join-Path "F:\ProjectModding\worktrees" $Name
if ($Name -notmatch '^[A-Za-z0-9_.-]+$') { Write-Error "-Name: letters, digits, _ . - only"; exit 2 }
if (Test-Path $wt) { Write-Error "$wt already exists"; exit 2 }
$Results = ($Results -replace '\.md$', '')

git -C $perf rev-parse --verify --quiet "refs/heads/$Branch" | Out-Null
$exists = $LASTEXITCODE -eq 0
$add = $(if ($exists) { @("worktree", "add", $wt, $Branch) } else { @("worktree", "add", "-b", $Branch, $wt, $Base) })
$include = Get-Content (Join-Path $perf ".worktreeinclude") | ForEach-Object { $_.Trim() } | Where-Object { $_ -and -not $_.StartsWith('#') }
Write-Host "git -C $perf $($add -join ' ')"
foreach ($i in $include) { Write-Host "copy $perf\$($i.TrimEnd('/') -replace '/', '\') -> $wt" }
Write-Host "write $wt\.claude-owner (thread: $Thread / item: $Item / results: $Results)"
if ($DryRun) { Write-Host "dry run: nothing done"; exit 0 }

git -C $perf @add
if ($LASTEXITCODE -ne 0) { Write-Error "git worktree add failed"; exit 1 }
foreach ($i in $include) {
    $rel = $i.TrimEnd('/') -replace '/', '\'
    $src = Join-Path $perf $rel
    if (-not (Test-Path $src)) { Write-Warning "not in Nezon-perf, skipped: $rel"; continue }
    $dst = Join-Path $wt $rel
    New-Item -ItemType Directory -Force (Split-Path $dst) | Out-Null
    if ((Get-Item $src).PSIsContainer) { Copy-Item $src (Split-Path $dst) -Recurse -Force } else { Copy-Item $src $dst -Force }
}
[IO.File]::WriteAllText((Join-Path $wt ".claude-owner"), "thread: $Thread`r`nitem: $Item`r`nresults: $Results`r`n", (New-Object Text.UTF8Encoding $false))
Write-Host "ready: $wt (branch $Branch$(if (-not $exists) { " from $Base" }))"
Write-Host "build: cargo build --profile diag -p victory --features `"diagnostics mimalloc`" --target-dir F:\ProjectModding\targets\target-$($Name -replace '^Nezon-', '') -j 8"
