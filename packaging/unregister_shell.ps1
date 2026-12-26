param(
    [string]$InstallDir = ""
)

$ErrorActionPreference = "SilentlyContinue"

if ($InstallDir) {
    $exe = Join-Path $InstallDir "deskpad.exe"
    if (Test-Path $exe) {
        # Restores Original Desktop + exact layout + rescues any Clean Desktop files safely
        & $exe --uninstall-restore
        Start-Sleep -Milliseconds 300
        & $exe --quit
        Start-Sleep -Milliseconds 300
    }
}

Get-Process -Name "deskpad" | Stop-Process -Force

$pkg = Get-AppxPackage -Name "DeskPad.Launchpad"
if ($pkg) {
    Remove-AppxPackage -Package $pkg.PackageFullName
}

Unregister-ScheduledTask -TaskName "DeskPadAutoStart" -Confirm:$false -ErrorAction SilentlyContinue
Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "DeskPad" -ErrorAction SilentlyContinue
