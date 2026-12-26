param(
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent $scriptDir

if (-not $SkipBuild) {
    Write-Host "[1/2] 编译 DeskPad Release 版本..." -ForegroundColor Yellow
    Push-Location $repoRoot
    try {
        cargo build --release --workspace
        if ($LASTEXITCODE -ne 0) {
            throw "Cargo release build failed."
        }
    } finally {
        Pop-Location
    }
}

$isccCandidates = @(
    (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe"),
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
)
$iscc = $isccCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) {
    throw "未找到 Inno Setup 6 (ISCC.exe)。"
}

Write-Host "[2/2] 正在通过 Inno Setup 6 打包一键安装包..." -ForegroundColor Yellow
$issPath = Join-Path $scriptDir "DeskPad.iss"
& $iscc $issPath
if ($LASTEXITCODE -ne 0) {
    throw "Inno Setup 打包失败。"
}

$outExe = Get-ChildItem (Join-Path $repoRoot "dist") -Filter "DeskPad-Setup-*.exe" | Sort-Object LastWriteTime -Descending | Select-Object -First 1
Write-Host "打包成功：$($outExe.FullName)" -ForegroundColor Green
$outExe | Select-Object Name, Length, FullName
