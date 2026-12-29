param(
    [switch]$InstallDeps,
    [switch]$InstallAutostart,
    [switch]$RemoveAutostart
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent (Split-Path -Parent $scriptDir)
$startupShortcut = Join-Path ([Environment]::GetFolderPath("Startup")) "DeskPad-Codex-Feishu-Bridge.lnk"

if ($RemoveAutostart) {
    if (Test-Path $startupShortcut) {
        Remove-Item $startupShortcut -Force
        Write-Host "[codex-bridge] Removed Windows Startup shortcut: $startupShortcut" -ForegroundColor Yellow
    } else {
        Write-Host "[codex-bridge] No Startup shortcut found."
    }
    exit 0
}

if ($InstallDeps) {
    Write-Host "[codex-bridge] Installing Python dependency (lark-oapi)..." -ForegroundColor Cyan
    python -m pip install -r (Join-Path $scriptDir "requirements.txt")
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

if ($InstallAutostart) {
    $pythonw = (Get-Command pythonw -ErrorAction SilentlyContinue).Source
    if (-not $pythonw) {
        $pythonw = (Get-Command python -ErrorAction Stop).Source
    }
    $bridgePy = Join-Path $scriptDir "codex_bridge.py"
    $wsh = New-Object -ComObject WScript.Shell
    $sc = $wsh.CreateShortcut($startupShortcut)
    $sc.TargetPath = $pythonw
    $sc.Arguments = "`"$bridgePy`""
    $sc.WorkingDirectory = $repoRoot
    $sc.Description = "DeskPad Codex Real-Time Feishu Push Bridge"
    $sc.WindowStyle = 7
    $sc.Save()
    Write-Host "[codex-bridge] Registered Windows Startup shortcut: $startupShortcut" -ForegroundColor Green
    exit 0
}

$envFile = Join-Path $env:LOCALAPPDATA "DeskPad\codex_worker.env"
$localEnv = Join-Path $scriptDir ".env"
if (-not (Test-Path $envFile) -and -not (Test-Path $localEnv)) {
    Write-Host "[codex-bridge] Missing env file!" -ForegroundColor Yellow
    Write-Host "Copy tools\codex-worker\.env.example to: $envFile"
    Write-Host "Fill CODEX_FEISHU_APP_ID, CODEX_FEISHU_APP_SECRET, FEISHU_CHAT_ID, TRUSTED_FEISHU_APP_ID and retry."
    exit 1
}

Push-Location $repoRoot
try {
    Write-Host "[codex-bridge] Starting Codex Real-Time Feishu Push Bridge (startup catch-up + WS push)..." -ForegroundColor Green
    python (Join-Path $scriptDir "codex_bridge.py")
} finally {
    Pop-Location
}
