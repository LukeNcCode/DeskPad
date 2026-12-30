param(
    [Parameter(Mandatory = $true)]
    [string]$InstallDir,
    [string]$UserName = "",
    [switch]$HardenAclOnly
)

$ErrorActionPreference = "Stop"

$InstallDir = [IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
$exe = Join-Path $InstallDir "deskpad.exe"
if (-not (Test-Path -LiteralPath $exe)) {
    exit 1
}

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

function Test-HasReparseDescendant {
    param([string]$RootDir)
    $children = Get-ChildItem -LiteralPath $RootDir -Recurse -Force -ErrorAction SilentlyContinue
    foreach ($child in $children) {
        if (($child.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            return $true
        }
    }
    return $false
}

# Refuse any reparse-point ancestor, descendant, install directory, or executable before hardening or registering
if ((Test-HasReparseAncestor -TargetPath $InstallDir) -or
    (Test-HasReparseAncestor -TargetPath $exe) -or
    (Test-HasReparseDescendant -RootDir $InstallDir)) {
    exit 1
}

# If installed outside Program Files, transfer ownership to Administrators (revoking the original
# standard-user owner's implicit WRITE_DAC!) AND harden ACLs strictly, failing closed on error.
# IMPORTANT: NEVER combine `/inheritance:r /grant:r "...:(OI)(CI)..."` with `/T` directly — on
# Windows, `icacls` strips inherited ACEs on files via `/inheritance:r` and silently ignores
# container-inherit `(OI)(CI)` grants on files, leaving every file with an empty DACL (Access Denied)!
# Instead: set the explicit inheritable ACL on `$normDir` ONLY, then `/reset /T` its children.
$normDir = [IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
$pf = [IO.Path]::GetFullPath($env:ProgramFiles).TrimEnd('\')
$pfx86 = if (${env:ProgramFiles(x86)}) { [IO.Path]::GetFullPath(${env:ProgramFiles(x86)}).TrimEnd('\') } else { "" }
$inProgramFiles = $normDir.StartsWith($pf + "\", [StringComparison]::OrdinalIgnoreCase) -or
                  ($pfx86 -and $normDir.StartsWith($pfx86 + "\", [StringComparison]::OrdinalIgnoreCase))
if (-not $inProgramFiles) {
    $icacls = Join-Path $env:SystemRoot "System32\icacls.exe"
    if (-not (Test-Path -LiteralPath $icacls)) {
        exit 1
    }
    & $icacls $normDir /setowner "*S-1-5-32-544" /T /L /C /Q | Out-Null
    if ($LASTEXITCODE -ne 0) {
        exit 1
    }
    & $icacls $normDir /inheritance:r /remove:g "*S-1-5-11" /grant:r "*S-1-5-18:(OI)(CI)F" "*S-1-5-32-544:(OI)(CI)F" "*S-1-5-32-545:(OI)(CI)RX" "*S-1-15-2-1:(OI)(CI)RX" /Q | Out-Null
    if ($LASTEXITCODE -ne 0) {
        exit 1
    }
    & $icacls "$normDir\*" /reset /T /L /C /Q | Out-Null
    if ($LASTEXITCODE -ne 0) {
        exit 1
    }
}

if ($HardenAclOnly) {
    exit 0
}

if ([string]::IsNullOrWhiteSpace($UserName)) {
    try {
        $csUser = (Get-CimInstance -ClassName Win32_ComputerSystem -ErrorAction SilentlyContinue).UserName
        if (-not [string]::IsNullOrWhiteSpace($csUser)) {
            $UserName = $csUser
        }
    } catch {}
}
if ([string]::IsNullOrWhiteSpace($UserName)) {
    $UserName = "$env:USERDOMAIN\$env:USERNAME"
}

$taskName = "DeskPadAutoStart"

$action = New-ScheduledTaskAction -Execute $exe -Argument "--silent" -WorkingDirectory $InstallDir
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $UserName
# 2-second logon breath lets Winlogon + Explorer finish dismissing the Welcome screen at 100% native
# speed with zero Disk/Defender/GPU contention, while still beating HKCU\Run (10-40s delay) cleanly!
$trigger.Delay = "PT2S"

# Highest run level lets DeskPad silently capture & click BOTH normal AND Admin-elevated tray apps
# (e.g. EcoPaste, Legion Zone, Argus) with ZERO UAC prompts at logon, while launched apps still run
# cleanly at normal Medium user privilege via Explorer's IShellDispatch2 de-elevation!
# Security invariant: ONLY grant `-RunLevel Highest` when installed inside Admin-protected
# `%ProgramFiles%` / `%ProgramFiles(x86)%` so a custom directory under a user-writable parent
# (where non-Admins hold Modify / FILE_DELETE_CHILD and can rename the folder) can NEVER be
# abused for local privilege escalation!
$runLevel = if ($inProgramFiles) { "Highest" } else { "Limited" }
$principal = New-ScheduledTaskPrincipal -UserId $UserName -LogonType Interactive -RunLevel $runLevel

$settings = New-ScheduledTaskSettingsSet `
    -AllowStartIfOnBatteries `
    -DontStopIfGoingOnBatteries `
    -ExecutionTimeLimit (New-TimeSpan -Seconds 0) `
    -MultipleInstances IgnoreNew `
    -StartWhenAvailable
# Normal scheduling priority (5) instead of Task Scheduler's default low priority (7)
$settings.Priority = 5

Register-ScheduledTask `
    -TaskName $taskName `
    -Action $action `
    -Trigger $trigger `
    -Principal $principal `
    -Settings $settings `
    -Description "DeskPad zero-delay logon startup (bypasses Windows HKCU Run startup throttle)" `
    -Force | Out-Null
