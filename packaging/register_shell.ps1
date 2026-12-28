param(
    [Parameter(Mandatory = $true)]
    [string]$InstallDir,
    [switch]$EnableAutoStart,
    [switch]$SkipContextMenu,
    [switch]$SkipHkcuRun
)

$ErrorActionPreference = "Continue"

$InstallDir = [IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
$manifest = Join-Path $InstallDir "AppxManifest.xml"
$exe = Join-Path $InstallDir "deskpad.exe"

if (-not $SkipContextMenu) {
    # Remove previous sparse package registration if upgrading
    $oldPkg = Get-AppxPackage -Name "DeskPad.Launchpad" -ErrorAction SilentlyContinue
    if ($oldPkg) {
        Remove-AppxPackage -Package $oldPkg.PackageFullName -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 300
    }

    if (Test-Path -LiteralPath $manifest) {
        Add-AppxPackage -Register $manifest -ExternalLocation $InstallDir -ForceApplicationShutdown -ErrorAction SilentlyContinue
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

if ($EnableAutoStart -and (Test-Path -LiteralPath $exe)) {
    # When Inno Setup already installed the fast scheduled task (`-SkipHkcuRun`), clean up any
    # legacy HKCU\Run entry directly without calling `Get-ScheduledTask` (which can fail with
    # Access Denied under non-admin `runasoriginaluser` and cause duplicate logon launches!).
    $hasFastTask = [bool]$SkipHkcuRun
    if (-not $hasFastTask) {
        try {
            $null = Get-ScheduledTask -TaskName "DeskPadAutoStart" -ErrorAction Stop
            $hasFastTask = $true
        } catch {}
    }

    if ($hasFastTask) {
        Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "DeskPad" -ErrorAction SilentlyContinue
    } else {
        Set-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "DeskPad" -Value "`"$exe`" --silent" -ErrorAction SilentlyContinue
    }
}
