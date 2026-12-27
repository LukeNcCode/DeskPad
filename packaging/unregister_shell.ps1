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

# Remove Sparse MSIX package across all user accounts (handles split-token / different-admin UAC)
$allPkgs = Get-AppxPackage -AllUsers -Name "DeskPad.Launchpad"
if ($allPkgs) {
    foreach ($p in $allPkgs) {
        Remove-AppxPackage -Package $p.PackageFullName -AllUsers -ErrorAction SilentlyContinue
        Remove-AppxPackage -Package $p.PackageFullName -ErrorAction SilentlyContinue
    }
} else {
    $pkg = Get-AppxPackage -Name "DeskPad.Launchpad"
    if ($pkg) {
        Remove-AppxPackage -Package $pkg.PackageFullName
    }
}

Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "DeskPad" -ErrorAction SilentlyContinue
Unregister-ScheduledTask -TaskName "DeskPadAutoStart" -Confirm:$false -ErrorAction SilentlyContinue

# Clean up persisted clipboard history secrets on uninstall
$clipDir = Join-Path $env:LOCALAPPDATA "DeskPad\Clipboard"
if (Test-Path $clipDir) {
    Remove-Item -LiteralPath $clipDir -Recurse -Force -ErrorAction SilentlyContinue
}

# Revert Windows Developer Mode ONLY if DeskPad's installer originally enabled it
$markerPath = "HKLM:\SOFTWARE\DeskPad"
$enabledByDeskPad = (Get-ItemProperty -Path $markerPath -Name "EnabledDevMode" -ErrorAction SilentlyContinue).EnabledDevMode
if ($enabledByDeskPad -eq 1) {
    Set-ItemProperty -Path "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock" -Name "AllowDevelopmentWithoutDevLicense" -Value 0 -Type DWord -ErrorAction SilentlyContinue
    Remove-ItemProperty -Path $markerPath -Name "EnabledDevMode" -ErrorAction SilentlyContinue
}
