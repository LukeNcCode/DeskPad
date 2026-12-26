param(
    [switch]$SkipBuild,
    [switch]$NoAutoStart
)

$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent $scriptDir
$installDir = Join-Path $env:LOCALAPPDATA "DeskPad\App"
$assetsDest = Join-Path $installDir "Assets"

Write-Host "=== DeskPad 安装向导 (Windows 11) ===" -ForegroundColor Cyan

if (-not $SkipBuild) {
    Write-Host "[1/5] 正在编译 Release 版本..." -ForegroundColor Yellow
    Push-Location $repoRoot
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) {
            throw "Cargo release build failed."
        }
    } finally {
        Pop-Location
    }
}

$exeSrc = Join-Path $repoRoot "target\release\deskpad.exe"
$dllSrc = Join-Path $repoRoot "target\release\deskpad_shell.dll"
if (-not (Test-Path $exeSrc) -or -not (Test-Path $dllSrc)) {
    throw "未找到编译产物，请先运行 cargo build --release 或去掉 -SkipBuild 参数。"
}

Write-Host "[2/5] 正在停止旧进程并部署程序文件到 $installDir ..." -ForegroundColor Yellow
$existingExe = Join-Path $installDir "deskpad.exe"
if (Test-Path $existingExe) {
    try { & $existingExe --quit } catch {}
    Start-Sleep -Milliseconds 300
}
Get-Process -Name "deskpad" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 200

# Unregister previous sparse package first so explorer releases deskpad_shell.dll if needed
$oldPkg = Get-AppxPackage -Name "DeskPad.Launchpad" -ErrorAction SilentlyContinue
if ($oldPkg) {
    try { Remove-AppxPackage -Package $oldPkg.PackageFullName -ErrorAction SilentlyContinue } catch {}
    Start-Sleep -Milliseconds 250
}

New-Item -ItemType Directory -Force -Path $installDir | Out-Null
New-Item -ItemType Directory -Force -Path $assetsDest | Out-Null

Copy-Item -Force $exeSrc (Join-Path $installDir "deskpad.exe")
Copy-Item -Force $dllSrc (Join-Path $installDir "deskpad_shell.dll")
Copy-Item -Force (Join-Path $scriptDir "AppxManifest.xml") (Join-Path $installDir "AppxManifest.xml")
Copy-Item -Force (Join-Path $repoRoot "assets\StoreLogo.png") (Join-Path $assetsDest "StoreLogo.png")
Copy-Item -Force (Join-Path $repoRoot "assets\Square44x44Logo.png") (Join-Path $assetsDest "Square44x44Logo.png")
Copy-Item -Force (Join-Path $repoRoot "assets\Square150x150Logo.png") (Join-Path $assetsDest "Square150x150Logo.png")

Write-Host "[3/5] 正在注册 Windows 11 新版一级桌面右键菜单 (MSIX 稀疏包)..." -ForegroundColor Yellow
$devMode = $false
try {
    $unlock = Get-ItemProperty -Path "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock" -ErrorAction SilentlyContinue
    if ($unlock -and $unlock.AllowDevelopmentWithoutDevLicense -eq 1) {
        $devMode = $true
    }
} catch {}

if (-not $devMode) {
    Write-Host "提示：注册本地未签名 MSIX 稀疏包需要开启 Windows「开发人员模式」。" -ForegroundColor Magenta
    Write-Host "请打开：设置 -> 系统 -> 开发者选项 -> 开启「开发人员模式」，然后重新运行 install.ps1 -SkipBuild。" -ForegroundColor Magenta
    Write-Host "（同时已为你跳过稀疏包注册，你仍可先直接体验启动台本体）" -ForegroundColor DarkGray
} else {
    $manifestPath = Join-Path $installDir "AppxManifest.xml"
    Add-AppxPackage -Register $manifestPath -ExternalLocation $installDir -ForceApplicationShutdown
    Write-Host "  已成功注册 Win11 一级右键菜单！（桌面空白处右键即可看到「收纳桌面图标到启动台」）" -ForegroundColor Green
}

Write-Host "[4/5] 正在创建开始菜单快捷方式以便固定到任务栏..." -ForegroundColor Yellow
$startMenuDir = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs"
$lnkPath = Join-Path $startMenuDir "DeskPad.lnk"
$wsh = New-Object -ComObject WScript.Shell
$sc = $wsh.CreateShortcut($lnkPath)
$sc.TargetPath = Join-Path $installDir "deskpad.exe"
$sc.WorkingDirectory = $installDir
$sc.IconLocation = "$(Join-Path $installDir 'deskpad.exe'),0"
$sc.Description = "DeskPad 桌面启动台"
$sc.Save()

if (-not $NoAutoStart) {
    Set-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "DeskPad" -Value "`"$(Join-Path $installDir 'deskpad.exe')`" --silent"
}

Write-Host "[5/5] 正在无感启动 DeskPad 后台常驻进程..." -ForegroundColor Yellow
Start-Process -FilePath (Join-Path $installDir "deskpad.exe") -ArgumentList "--silent"

Write-Host ""
Write-Host "=== 安装完成！下一步 ===" -ForegroundColor Green
Write-Host "1. 固定到任务栏：在开始菜单搜索「DeskPad」，右键选择「固定到任务栏」，之后点击任务栏图标即可零延迟呼出/收起启动台。" -ForegroundColor White
Write-Host "2. 桌面一键收纳：在桌面空白处右键，点击一级菜单「收纳桌面图标到启动台」即可隐藏桌面图标并展开启动台。" -ForegroundColor White
Write-Host "3. 无托盘管理：点击启动台右上角「...」或在启动台空白处右键，可开关自启动、恢复桌面图标或彻底退出后台。" -ForegroundColor White
