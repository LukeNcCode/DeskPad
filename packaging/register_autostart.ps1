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
