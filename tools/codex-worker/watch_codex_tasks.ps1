param(
    [int]$IntervalSeconds = 30
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent (Split-Path -Parent $scriptDir)

Push-Location $repoRoot
try {
    python (Join-Path $scriptDir "claim_tasks.py") --watch --interval $IntervalSeconds
} finally {
    Pop-Location
}
