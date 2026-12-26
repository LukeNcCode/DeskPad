param(
    [Parameter(Mandatory = $true)]
    [string]$InstallDir,
    [switch]$EnableAutoStart,
    [switch]$SkipContextMenu
)

$ErrorActionPreference = "SilentlyContinue"

$manifest = Join-Path $InstallDir "AppxManifest.xml"
$exe = Join-Path $InstallDir "deskpad.exe"

if (-not $SkipContextMenu) {
    # Remove previous sparse package registration if upgrading
    $oldPkg = Get-AppxPackage -Name "DeskPad.Launchpad"
    if ($oldPkg) {
        Remove-AppxPackage -Package $oldPkg.PackageFullName
        Start-Sleep -Milliseconds 300
    }

    if (Test-Path $manifest) {
        Add-AppxPackage -Register $manifest -ExternalLocation $InstallDir -ForceApplicationShutdown
        # Notify Explorer shell so the modern right-click menu refreshes immediately
        try {
            Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class DeskPadShellNotify {
    [DllImport("shell32.dll")]
    public static extern void SHChangeNotify(uint wEventId, uint uFlags, IntPtr dwItem1, IntPtr dwItem2);
}
"@
            [DeskPadShellNotify]::SHChangeNotify(0x08000000, 0x0000, [IntPtr]::Zero, [IntPtr]::Zero)
        } catch {}
    }
}

if ($EnableAutoStart -and (Test-Path $exe)) {
    # Prefer the zero-delay Task Scheduler logon task (bypasses Windows 11 ~10s HKCU\Run throttle).
    # If the scheduled task is installed, remove legacy HKCU\Run so DeskPad starts cleanly once at t=0.
    $hasFastTask = $false
    try {
        $null = Get-ScheduledTask -TaskName "DeskPadAutoStart" -ErrorAction Stop
        $hasFastTask = $true
    } catch {}

    if ($hasFastTask) {
        Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "DeskPad" -ErrorAction SilentlyContinue
    } else {
        Set-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "DeskPad" -Value "`"$exe`" --silent"
    }
}
