# Dot-sourced by bench.ps1 and shots.ps1: Write-ExeAge prints the exe, its build time and the HEAD commit time of the
# checkout it was built from, with a loud WARNING when the exe is older than that commit. Never blocks a run.
# Why: the rt30 FILL_FORWARD verify run (2026-12-02) used a release exe built before the check's fix, and its
# "33% wrong" was the old check (results\gpu-ro-skip-map-bug.md).
# The checkout: the folder before \crates\ in cargo's dep-info file next to the exe (victory.d lists the sources it
# was built from), else the git worktree holding the exe, else $Fallback (the scripts' own checkout).
function Write-ExeAge {
    param([string]$Exe, [string]$Fallback)
    $item = Get-Item $Exe -ErrorAction SilentlyContinue
    if (-not $item) { return }
    $repo = $null; $how = $null
    $dep = [IO.Path]::ChangeExtension($item.FullName, ".d")
    if (Test-Path $dep) {
        $head = Get-Content $dep -TotalCount 1
        if ($head -match '([A-Za-z]:\\[^:]*?)\\crates\\') { $repo = $Matches[1]; $how = "sources in $(Split-Path $dep -Leaf)" }
        # Worktrees that moved into worktrees\ (2026-12-02 layout) keep their old path in older dep-info files.
        if ($repo -and -not (Test-Path $repo)) {
            $moved = Join-Path (Split-Path $repo -Parent) "worktrees\$(Split-Path $repo -Leaf)"
            if (Test-Path $moved) { $repo = $moved; $how += ", moved" }
        }
    }
    if (-not $repo) {
        $top = (git -C $item.DirectoryName rev-parse --show-toplevel 2>$null)
        if ($LASTEXITCODE -eq 0 -and $top) { $repo = $top; $how = "git worktree holding the exe" }
    }
    if (-not $repo) { $repo = $Fallback; $how = "unknown build checkout, using the scripts' checkout" }
    Write-Output "exe: $($item.FullName)"
    Write-Output "exe built: $($item.LastWriteTime.ToString('yyyy-MM-dd HH:mm:ss'))"
    $line = (git -C $repo log -1 --format="%cI %h" HEAD 2>$null)
    if ($LASTEXITCODE -ne 0 -or -not $line) { Write-Output "HEAD of ${repo}: unknown ($how)"; return }
    $when, $hash = $line -split ' ', 2
    $commitAt = [DateTimeOffset]::Parse($when).LocalDateTime
    Write-Output "HEAD of ${repo}: $hash at $($commitAt.ToString('yyyy-MM-dd HH:mm:ss')) ($how)"
    if ($item.LastWriteTime -lt $commitAt) {
        Write-Warning "STALE EXE: $($item.Name) was built $([int]($commitAt - $item.LastWriteTime).TotalMinutes) min BEFORE HEAD $hash of $repo. Rebuild, or the run does not test that commit."
    }
}
