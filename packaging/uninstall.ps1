$ErrorActionPreference = "SilentlyContinue"

$installDir = Join-Path $env:LOCALAPPDATA "DeskPad\App"
$exePath = Join-Path $installDir "deskpad.exe"

Write-Host "=== DeskPad 卸载程序 ===" -ForegroundColor Cyan

# 1. Restore desktop icons so user's desktop is never left hidden after uninstall
if (Test-Path $exePath) {
    Write-Host "[1/4] 正在恢复原始桌面文件与布局并退出后台..." -ForegroundColor Yellow
    & $exePath --uninstall-restore
    Start-Sleep -Milliseconds 300
    & $exePath --quit
    Start-Sleep -Milliseconds 300
}
Get-Process -Name "deskpad" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue

# 2. Remove Win11 Sparse Package context menu
Write-Host "[2/4] 正在移除 Win11 右键菜单扩展..." -ForegroundColor Yellow
$pkg = Get-AppxPackage -Name "DeskPad.Launchpad" -ErrorAction SilentlyContinue
if ($pkg) {
    Remove-AppxPackage -Package $pkg.PackageFullName
}

# 3. Remove auto-start & Start Menu shortcut
Write-Host "[3/4] 正在清理开机自启、剪贴板缓存与快捷方式..." -ForegroundColor Yellow
Unregister-ScheduledTask -TaskName "DeskPadAutoStart" -Confirm:$false -ErrorAction SilentlyContinue
Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "DeskPad" -ErrorAction SilentlyContinue
$clipDir = Join-Path $env:LOCALAPPDATA "DeskPad\Clipboard"
if (Test-Path $clipDir) {
    Remove-Item -LiteralPath $clipDir -Recurse -Force -ErrorAction SilentlyContinue
}
$lnkPath = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\DeskPad.lnk"
if (Test-Path $lnkPath) {
    Remove-Item -Force $lnkPath
}

# 4. Remove app binaries (keep or remove config cleanly)
Write-Host "[4/4] 正在删除程序文件..." -ForegroundColor Yellow
Start-Sleep -Milliseconds 300
if (Test-Path $installDir) {
    Remove-Item -Recurse -Force $installDir -ErrorAction SilentlyContinue
}

Write-Host "DeskPad 已卸载完成，桌面图标已恢复。" -ForegroundColor Green
