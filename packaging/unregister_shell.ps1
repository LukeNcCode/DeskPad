param(
    [string]$InstallDir = ""
)

$ErrorActionPreference = "Continue"

function Test-HasReparseAncestor {
    param([string]$TargetPath)
    $cur = [IO.Path]::GetFullPath($TargetPath)
    while ($cur) {
        if (Test-Path -LiteralPath $cur) {
            $item = Get-Item -LiteralPath $cur -Force -ErrorAction SilentlyContinue
            if ($item -and (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0)) {
                return $true
            }
        }
        $parent = Split-Path -Path $cur -Parent
        if (-not $parent -or $parent -eq $cur) { break }
        $cur = $parent
    }
    return $false
}

# Never execute `$InstallDir\deskpad.exe` as Administrator during uninstall: `--uninstall-restore`
# already ran first, and we only terminate processes matching the exact install binary path below.
$normInstallExe = ""
if (-not [string]::IsNullOrWhiteSpace($InstallDir)) {
    $InstallDir = [IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
    $normInstallExe = Join-Path $InstallDir "deskpad.exe"
}

if ($normInstallExe) {
    Get-Process -Name "deskpad" -ErrorAction SilentlyContinue | Where-Object {
        $_.Path -and $_.Path.Equals($normInstallExe, [StringComparison]::OrdinalIgnoreCase)
    } | Stop-Process -Force -ErrorAction SilentlyContinue
} else {
    Write-Warning "InstallDir not specified; skipping process termination."
}

# Remove Sparse MSIX package across all user accounts (handles split-token / different-admin UAC)
$allPkgs = Get-AppxPackage -AllUsers -Name "DeskPad.Launchpad" -ErrorAction SilentlyContinue
if ($allPkgs) {
    foreach ($p in $allPkgs) {
        Remove-AppxPackage -Package $p.PackageFullName -AllUsers -ErrorAction SilentlyContinue
        Remove-AppxPackage -Package $p.PackageFullName -ErrorAction SilentlyContinue
    }
} else {
    $pkg = Get-AppxPackage -Name "DeskPad.Launchpad" -ErrorAction SilentlyContinue
    if ($pkg) {
        Remove-AppxPackage -Package $pkg.PackageFullName -ErrorAction SilentlyContinue
    }
}

Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "DeskPad" -ErrorAction SilentlyContinue
Unregister-ScheduledTask -TaskName "DeskPadAutoStart" -Confirm:$false -ErrorAction SilentlyContinue

# Note: User-profile `Clipboard` and `Logs` cleanup is performed safely in Rust under
# `runasoriginaluser` (`deskpad.exe --uninstall-restore`) with strict non-reparse traversal
# instead of elevated PowerShell 5.1 `Remove-Item -Recurse` (which follows directory junctions!).

# Revert Windows Developer Mode ONLY if DeskPad's installer originally enabled it, and clean empty key
$markerPath = "HKLM:\SOFTWARE\DeskPad"
$enabledByDeskPad = (Get-ItemProperty -Path $markerPath -Name "EnabledDevMode" -ErrorAction SilentlyContinue).EnabledDevMode
if ($enabledByDeskPad -eq 1) {
    Set-ItemProperty -Path "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock" -Name "AllowDevelopmentWithoutDevLicense" -Value 0 -Type DWord -ErrorAction SilentlyContinue
    Remove-ItemProperty -Path $markerPath -Name "EnabledDevMode" -ErrorAction SilentlyContinue
}
if (Test-Path -LiteralPath $markerPath) {
    $props = Get-ItemProperty -Path $markerPath -ErrorAction SilentlyContinue
    $hasValues = $props -and (($props.PSObject.Properties | Where-Object { $_.Name -notlike 'PS*' }).Count -gt 0)
    $hasSubkeys = (Get-ChildItem -Path $markerPath -ErrorAction SilentlyContinue).Count -gt 0
    if (-not $hasValues -and -not $hasSubkeys) {
        Remove-Item -LiteralPath $markerPath -ErrorAction SilentlyContinue
    }
}
