param(
    [switch]$InstallDeps
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path

if ($InstallDeps) {
    Write-Host "[1/2] Installing Python dependencies (lark-oapi, python-dotenv)..." -ForegroundColor Yellow
    python -m pip install -r (Join-Path $scriptDir "requirements.txt")
    if ($LASTEXITCODE -ne 0) {
        throw "pip install failed."
    }
}

$envPath = Join-Path $env:LOCALAPPDATA "DeskPad\feishu_triage.env"
$localEnv = Join-Path $scriptDir ".env"
if (-not (Test-Path $envPath) -and -not (Test-Path $localEnv)) {
    Write-Warning "未检测到配置文件。请先复制 tools\feishu-triage\.env.example 到:"
    Write-Host "  $envPath" -ForegroundColor Cyan
    Write-Host "填好 FEISHU_APP_ID / FEISHU_APP_SECRET / FEISHU_CHAT_ID / APPROVER_OPEN_IDS 后再运行本脚本。"
    exit 1
}

Write-Host "[Start] Launching DeskPad Feishu Long-Connection Triage Bridge..." -ForegroundColor Green
python (Join-Path $scriptDir "bridge.py")
