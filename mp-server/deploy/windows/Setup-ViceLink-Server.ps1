# Vice Link dedicated server setup for Windows (started by Setup-ViceLink-Server.cmd).
# Asks the server name, most players and the owner's name, then:
#   - writes server.ini beside vicelink-server.exe with a strong admin password (kept if it exists),
#   - opens the game port (UDP) in Windows Firewall,
#   - makes the scheduled task "Vice Link Server" that starts the server with Windows and
#     restarts it after a crash or an update (run-server.cmd loop).
# Safe to run again: settings, run-server.cmd, data and the program are kept; the task and the
# firewall rule are refreshed.
# Update later: vicelink-server.exe update --config server.ini   (in the server folder)
param(
    [string]$ServerExe = "",
    [string]$Name = "",
    [int]$MaxPlayers = 0,
    [string]$Owner = $null,
    [int]$Port = 27460,
    [ValidateSet("", "yes", "no")][string]$Listed = "",
    [string]$PublicAddress = $null,
    [switch]$NoTask,
    [switch]$Yes,
    [switch]$DryRun
)
$ErrorActionPreference = "Stop"
$TaskName = "Vice Link Server"
$RuleName = "Vice Link Server (UDP)"
$MasterUrl = "https://vicelink.vicelink-mp.workers.dev"

function Say($m) { Write-Host "[setup] $m" }
function Fail($m) { Write-Host "[setup] ERROR: $m" -ForegroundColor Red; exit 1 }
function Ask($question, $default) {
    if ($Yes) { return $default }
    $a = Read-Host "[setup] $question [$default]"
    if ([string]::IsNullOrWhiteSpace($a)) { return $default } else { return $a.Trim() }
}

# Admin rights are needed for the firewall rule and the start-up task: ask once.
$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin -and -not $DryRun) {
    Say "Asking Windows for administrator rights (firewall rule and start-up task)..."
    $pass = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", "`"$PSCommandPath`"")
    foreach ($k in $PSBoundParameters.Keys) {
        $v = $PSBoundParameters[$k]
        if ($v -is [switch]) { if ($v) { $pass += "-$k" } } else { $pass += "-$k"; $pass += "`"$v`"" }
    }
    $p = Start-Process powershell -Verb RunAs -ArgumentList $pass -Wait -PassThru
    exit $p.ExitCode
}

# 1. The program: next to this script, or one or two folders up (the release zip's server\).
if (-not $ServerExe) {
    foreach ($d in @($PSScriptRoot, (Split-Path $PSScriptRoot), (Join-Path (Split-Path $PSScriptRoot) "server"))) {
        $c = Join-Path $d "vicelink-server.exe"
        if (Test-Path $c) { $ServerExe = $c; break }
    }
}
if (-not $ServerExe -or -not (Test-Path $ServerExe)) { Fail "vicelink-server.exe not found: put this script beside it, or use -ServerExe <path>" }
$ServerExe = (Resolve-Path $ServerExe).Path
$Dir = Split-Path $ServerExe
$Ini = Join-Path $Dir "server.ini"
$Runner = Join-Path $Dir "run-server.cmd"
$listArgs = ""   # server list flags for run-server.cmd (master URL and address are flags only)
$newIni = -not (Test-Path $Ini)
Say "Program: $ServerExe ($(& $ServerExe --version))"

# 2. Settings (kept when they exist).
if (Test-Path $Ini) {
    Say "$Ini exists: kept as it is"
} else {
    if (-not $Name) { $Name = Ask "Server name" "Vice Link Server" }
    if ($MaxPlayers -le 0) { $MaxPlayers = [int](Ask "Most players at once (1-200; above 64 needs a strong PC)" "16") }
    if ($null -eq $Owner) { $Owner = Ask "Owner's player name (shown as the host; blank = none)" "" }
    if (-not $Listed) { $Listed = Ask "Show it in the in-game Server Browser? (yes/no)" "yes" }
    if ($MaxPlayers -lt 1 -or $MaxPlayers -gt 200) { Fail "most players must be 1 to 200, not $MaxPlayers" }
    if ($Listed -notin @("yes", "no")) { Fail "answer yes or no, not $Listed" }
    $pw = (& $ServerExe gen-password).Trim()
    $settings = @("name=$Name", "max_players=$MaxPlayers", "port=$Port", "admin_password=$pw", "public=$(if ($Listed -eq 'yes') { 'true' } else { 'false' })")
    if ($Owner) { $settings += "host_name=$Owner" }
    if ($Listed -eq "yes") {
        if ($null -eq $PublicAddress) { $PublicAddress = Ask "Your internet address IP:$Port with UDP $Port forwarded on the router" "" }
        $listArgs = " --master-url $MasterUrl"
        # A dedicated server is plain UDP only: players need its address.
        if (-not $PublicAddress) { Fail "a listed server needs its internet address (IP:$Port with UDP $Port forwarded). Without a router change, host from the game instead (Host a Free Roam Game)." }
        if ($PublicAddress -notmatch '^[0-9.]+:[0-9]+$') { Fail "the address must look like 203.0.113.7:$Port" }
        $listArgs += " --public-address $PublicAddress"
    }
    if ($DryRun) {
        Say "Dry run: would write $Ini with name=$Name max_players=$MaxPlayers port=$Port listed=$Listed owner=$Owner"
    } else {
        & $ServerExe new-config $Ini @settings | Out-Null
        if ($LASTEXITCODE -ne 0) { Fail "could not write $Ini (see above)" }
        Say "Wrote $Ini"
        Say "Admin password for /login in game (also in server.ini, keep it private):"
        Write-Host "`n    $pw`n"
    }
}
if (-not $DryRun) {
    $m = Select-String -Path $Ini -Pattern '^\s*port\s*=\s*(\d+)' | Select-Object -First 1
    if ($m) { $Port = [int]$m.Matches[0].Groups[1].Value }
    & $ServerExe --check-config --config $Ini $listArgs.Trim().Split(" ", [StringSplitOptions]::RemoveEmptyEntries)
    if ($LASTEXITCODE -ne 0) { Fail "the settings do not pass; fix $Ini and run this again" }
}

# 3. Firewall: the game port, UDP in.
if ($DryRun) {
    Say "Dry run: would allow UDP $Port in Windows Firewall"
} else {
    Get-NetFirewallRule -DisplayName $RuleName -ErrorAction SilentlyContinue | Remove-NetFirewallRule
    New-NetFirewallRule -DisplayName $RuleName -Direction Inbound -Protocol UDP -LocalPort $Port -Action Allow -Profile Any | Out-Null
    Say "Windows Firewall: UDP $Port open (rule `"$RuleName`")"
}

# 4. Start-up task: runs run-server.cmd, which starts the server again after `restart`, an
# update countdown (exit 75) or a crash, and not after `shutdown` or `stop` (exit 0).
if ($NoTask) { Say "-NoTask: no start-up task; start it with run-server.cmd"; }
$oldRunner = if (Test-Path $Runner) { Get-Content $Runner -Raw } else { "" }
if (-not $newIni -and $oldRunner -match 'Written by Setup-ViceLink-Server' -and $oldRunner -notmatch '"75"') {
    # A runner from an older setup loops on every exit: rewrite it, keeping its server list flags.
    if ($oldRunner -match 'vicelink-server\.exe" --config "%~dp0server\.ini"([^\r\n]*)') { $listArgs = $Matches[1] }
    $oldRunner = ""
}
$runnerText = @'
@echo off
rem Written by Setup-ViceLink-Server.
rem   exit 75  `restart` or an update countdown: started again after 3 s
rem   exit 0   `shutdown`, `stop`: stays stopped (the task ends)
rem   exit 2   wrong settings: stays stopped (fix server.ini first)
rem   other    a crash: started again after 3 s, but not after 5 crashes in a row
setlocal
cd /d "%~dp0"
set VICELINK_SUPERVISOR=run-server.cmd
set crashes=0
:loop
"%~dp0vicelink-server.exe" --config "%~dp0server.ini"LIST_ARGS
set code=%errorlevel%
if "%code%"=="0" goto stopped
if "%code%"=="2" goto settings
if "%code%"=="75" (
    set crashes=0
    echo [run-server] restart requested: starting the server again in 3 s
    goto again
)
set /a crashes+=1
if %crashes% geq 5 goto crashed
echo [run-server] the server ended with code %code%: starting it again in 3 s
:again
rem ping waits 3 s (timeout fails without a console, as in the start-up task)
ping -n 4 127.0.0.1 >nul
goto loop
:stopped
echo [run-server] the server was shut down: not starting it again
exit /b 0
:settings
echo [run-server] the settings are wrong (see above): fix server.ini, then start the task again
exit /b 2
:crashed
echo [run-server] the server ended with an error 5 times in a row (last code %code%): stopped. See logs\
exit /b 1
'@
$runnerText = ($runnerText -replace "`r?`n", "`r`n").Replace("LIST_ARGS", $listArgs) + "`r`n"
if ($DryRun) {
    Say "Dry run: would write $Runner and the task `"$TaskName`" (at start-up, as $env:USERNAME)"
    exit 0
}
if ($newIni -or -not $oldRunner) {
    [IO.File]::WriteAllText($Runner, $runnerText, [Text.Encoding]::ASCII)
    Say "Wrote $Runner"
} else {
    Say "$Runner exists: kept"
}
if (-not $NoTask) {
    $action = New-ScheduledTaskAction -Execute "cmd.exe" -Argument "/c `"$Runner`"" -WorkingDirectory $Dir
    $trigger = New-ScheduledTaskTrigger -AtStartup
    # S4U: runs at start-up without anyone logged in and without storing a password.
    $principal = New-ScheduledTaskPrincipal -UserId "$env:USERDOMAIN\$env:USERNAME" -LogonType S4U -RunLevel Limited
    $set = New-ScheduledTaskSettingsSet -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable
    $existing = Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
    if ($existing) {
        if ($existing.State -eq "Running") { Say "The task is running: left running (new settings apply at its next start)" }
        Set-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Principal $principal -Settings $set | Out-Null
        Say "Task `"$TaskName`" updated"
    } else {
        Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Principal $principal -Settings $set | Out-Null
        Say "Task `"$TaskName`" created: starts the server with Windows"
    }
    if ((Get-ScheduledTask -TaskName $TaskName).State -ne "Running") {
        Start-ScheduledTask -TaskName $TaskName
        Say "Server started in the background"
    }
}
Say "Logs: $Dir\logs   Console: add lines to $Dir\console.cmd (e.g. say hello)"
Say "Stop: shutdown in console.cmd (stays stopped), or Stop-ScheduledTask `"$TaskName`" (then end vicelink-server.exe in Task Manager if needed)"
Say "Update: `"$ServerExe`" update --config `"$Ini`""
Say "Also forward UDP $Port on your router so players outside your network can join."
