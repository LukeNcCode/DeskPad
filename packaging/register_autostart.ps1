param(
    [Parameter(Mandatory = $true)]
    [string]$InstallDir,
    [string]$UserName = ""
)

$ErrorActionPreference = "Stop"

$exe = Join-Path $InstallDir "deskpad.exe"
if (-not (Test-Path $exe)) {
    exit 1
}

# Refuse reparse-point install directories or executables when registering a Highest-IL task
$dirItem = Get-Item -LiteralPath $InstallDir -Force
$exeItem = Get-Item -LiteralPath $exe -Force
if (($dirItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0 -or
    ($exeItem.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
    exit 1
}

# If installed outside Program Files, harden ACL on the DeskPad install folder so non-admin
# processes cannot overwrite the elevated `deskpad.exe` binary or sideload DLLs.
$normDir = [IO.Path]::GetFullPath($InstallDir).TrimEnd('\')
$pf = [IO.Path]::GetFullPath($env:ProgramFiles).TrimEnd('\')
$pfx86 = if (${env:ProgramFiles(x86)}) { [IO.Path]::GetFullPath(${env:ProgramFiles(x86)}).TrimEnd('\') } else { "" }
$inProgramFiles = $normDir.StartsWith($pf + "\", [StringComparison]::OrdinalIgnoreCase) -or
                  ($pfx86 -and $normDir.StartsWith($pfx86 + "\", [StringComparison]::OrdinalIgnoreCase))
if (-not $inProgramFiles) {
    $icacls = Join-Path $env:SystemRoot "System32\icacls.exe"
    if (Test-Path $icacls) {
        & $icacls $normDir /inheritance:r /grant:r "*S-1-5-18:(OI)(CI)F" "*S-1-5-32-544:(OI)(CI)F" "*S-1-5-32-545:(OI)(CI)RX" | Out-Null
    }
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
$principal = New-ScheduledTaskPrincipal -UserId $UserName -LogonType Interactive -RunLevel Highest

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
