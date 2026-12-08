# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Tests of tools/windows/dsend-far-setup.ps1 (dstack #543), run by CI's
# Windows job under Windows PowerShell 5.1:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File tools\windows\tests\dsend-far-setup.Tests.ps1
# A plain assert script, not Pester (the inbox Pester 3.4 and the runner's
# Pester 5 differ). Exits 1 if any check fails.
#
# Nothing is downloaded, registered or started: the script's side-effect
# functions (Save-Url, the process and dtray-cli calls, the current user)
# and the Task Scheduler cmdlets are replaced below by functions of the
# same name, which act on a fake release, a fake task store and a fake
# process list and record every call. The sha256 check is real, on files in
# a temporary folder. It runs on PowerShell 7 too (dev1's portable pwsh).

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\dsend-far-setup.ps1')

$script:failed = 0
$script:passed = 0
function Check {
    param([string]$Name, [scriptblock]$Body)
    try {
        $ok = & $Body
        if ($ok -is [bool] -and $ok) { $script:passed++; Write-Host "ok   $Name" }
        else {
            $type = if ($null -eq $ok) { 'null' } else { $ok.GetType().Name }
            $script:failed++; Write-Host "FAIL $Name (got '$ok', $type)"
        }
    } catch {
        $script:failed++; Write-Host "FAIL $Name (threw: $($_.Exception.Message))"
    }
}
function Throws {
    param([scriptblock]$Body, [string]$Like)
    try { & $Body | Out-Null; return $false } catch { return [bool]($_.Exception.Message -like $Like) }
}

# ------------------------------------------------------------ the fakes
$script:Tag = 'v0.6.264'
$script:Root = Join-Path ([IO.Path]::GetTempPath()) ("dsend-far-setup-test-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $script:Root | Out-Null

function Get-Sha256Hex {
    param([byte[]]$Bytes)
    $sha = [Security.Cryptography.SHA256]::Create()
    try { -join ($sha.ComputeHash($Bytes) | ForEach-Object { $_.ToString('x2') }) } finally { $sha.Dispose() }
}

function Reset-Fake {
    param([string]$Version = '0.6.264')
    $release = @{}
    foreach ($bin in 'dsend', 'dtray', 'dtray-cli') {
        $name = "$bin-$($script:Tag)-windows-x86_64.exe"
        $bytes = [Text.Encoding]::ASCII.GetBytes("MZ fake $bin $($script:Tag)")
        $base = "https://github.com/zbynekdrlik/dstack/releases/download/$($script:Tag)"
        $release["$base/$name"] = $bytes
        # sha256sum's format: the hash, two spaces, the name.
        $release["$base/$name.sha256"] = [Text.Encoding]::ASCII.GetBytes("$(Get-Sha256Hex $bytes)  $name`n")
    }
    $script:Fake = @{
        Calls     = New-Object System.Collections.ArrayList
        Release   = $release
        Task      = $null
        Processes = New-Object System.Collections.ArrayList
        Version   = $Version
        Print     = @('ZBYNEK-NB-dsend: far to 100.64.0.7:4791; Speakers (Realtek(R) Audio) (48000 Hz) capturing, 200 packets/s')
        Autostart = 0
        User      = 'NB\user'
    }
    $script:Folder = Join-Path $script:Root ([guid]::NewGuid().ToString('N'))
}
function Note { param([string]$What, [string]$Target) [void]$script:Fake.Calls.Add("$What $Target") }
function Calls { param([string]$Like) @($script:Fake.Calls | Where-Object { $_ -like $Like }) }

function Save-Url {
    param([string]$Url, [string]$Path)
    Note 'Save-Url' $Url
    if (-not $script:Fake.Release.ContainsKey($Url)) { throw "404 Not Found: $Url" }
    [IO.File]::WriteAllBytes($Path, $script:Fake.Release[$Url])
}
function Get-CurrentUserId { $script:Fake.User }
function Get-FarProcesses {
    param([string]$Folder)
    @($script:Fake.Processes | Where-Object { $_.Path -like "$Folder*" -or $_.Name -eq 'dtray' })
}
function Stop-FarProcess {
    param($Process)
    Note 'Stop-FarProcess' $Process.Path
    $script:Fake.Processes.Remove($Process)
}
function Start-Dtray {
    param([string]$Folder)
    Note 'Start-Dtray' (Join-Path $Folder 'dtray.exe')
    [void]$script:Fake.Processes.Add([pscustomobject]@{ Name = 'dtray'; Path = (Join-Path $Folder 'dtray.exe') })
}
function Invoke-DtrayCli {
    param([string]$Folder, [string[]]$Arguments)
    Note 'dtray-cli' ($Arguments -join ' ')
    switch ($Arguments[0]) {
        '--version' { return @{ Exit = 0; Lines = @("dtray $($script:Fake.Version)") } }
        '--autostart' { return @{ Exit = $script:Fake.Autostart; Lines = @() } }
        '--print' { return @{ Exit = 0; Lines = @('mbc-dasio: running') + $script:Fake.Print } }
    }
    throw "unexpected dtray-cli $Arguments"
}

# The Task Scheduler cmdlets: one fake task store.
function Get-ScheduledTask { [CmdletBinding()] param([string]$TaskName) $script:Fake.Task }
function Stop-ScheduledTask { [CmdletBinding()] param([string]$TaskName) Note 'Stop-ScheduledTask' $TaskName }
function Start-ScheduledTask {
    [CmdletBinding()] param([string]$TaskName)
    Note 'Start-ScheduledTask' $TaskName
    $a = $script:Fake.Task.Actions[0]
    [void]$script:Fake.Processes.Add([pscustomobject]@{ Name = 'dsend'; Path = $a.Execute })
}
function Disable-ScheduledTask { [CmdletBinding()] param([string]$TaskName) Note 'Disable-ScheduledTask' $TaskName }
function Register-ScheduledTask {
    [CmdletBinding()] param([string]$TaskName, $Action, $Trigger, $Principal, $Settings, [switch]$Force)
    Note 'Register-ScheduledTask' $TaskName
    $script:Fake.Task = [pscustomobject]@{ TaskName = $TaskName; Actions = @($Action); Triggers = @($Trigger); Principal = $Principal; Settings = $Settings }
}
function New-ScheduledTaskAction { [CmdletBinding()] param([string]$Execute, [string]$Argument) [pscustomobject]@{ Execute = $Execute; Arguments = $Argument } }
function New-ScheduledTaskPrincipal {
    [CmdletBinding()] param([string]$UserId, [string]$LogonType, [string]$RunLevel)
    [pscustomobject]@{ UserId = $UserId; LogonType = $LogonType; RunLevel = $RunLevel }
}
function FakeTrigger {
    param([string]$Class, $Interval, [string]$UserId = '')
    [pscustomobject]@{ CimClass = [pscustomobject]@{ CimClassName = $Class }; UserId = $UserId; Repetition = [pscustomobject]@{ Interval = $Interval; Duration = $null } }
}
function New-ScheduledTaskTrigger {
    [CmdletBinding()] param([switch]$AtLogOn, [string]$User, [switch]$Once, $At, [timespan]$RepetitionInterval)
    if ($AtLogOn) { return FakeTrigger 'MSFT_TaskLogonTrigger' $null $User }
    FakeTrigger 'MSFT_TaskTimeTrigger' ('PT{0}M' -f [int]$RepetitionInterval.TotalMinutes)
}
function New-ScheduledTaskSettingsSet {
    [CmdletBinding()] param([switch]$AllowStartIfOnBatteries, [switch]$DontStopIfGoingOnBatteries,
        [string]$MultipleInstances, [timespan]$ExecutionTimeLimit, [int]$RestartCount, [timespan]$RestartInterval)
    $limit = if ($ExecutionTimeLimit.TotalSeconds -eq 0) { 'PT0S' } else { 'PT{0}M' -f [int]$ExecutionTimeLimit.TotalMinutes }
    [pscustomobject]@{
        DisallowStartIfOnBatteries = -not $AllowStartIfOnBatteries
        StopIfGoingOnBatteries     = -not $DontStopIfGoingOnBatteries
        ExecutionTimeLimit         = $limit
        MultipleInstances          = $MultipleInstances
        RestartCount               = $RestartCount
        RestartInterval            = ('PT{0}M' -f [int]$RestartInterval.TotalMinutes)
    }
}

# ------------------------------------------------------------ the pure parts
Check 'the bridge is host:port' {
    (Test-BridgeArg '100.64.0.7:4791') -eq '' -and (Test-BridgeArg 'bridge.lan:7000') -eq '' -and
    (Test-BridgeArg '') -like '*-Bridge*' -and (Test-BridgeArg 'bridge.lan') -like '*host:port*' -and
    (Test-BridgeArg 'bridge.lan:0') -like '*port*' -and (Test-BridgeArg 'bridge.lan:65536') -like '*port*' -and
    (Test-BridgeArg 'bridge.lan:65535') -eq '' -and (Test-BridgeArg 'bridge.lan:1') -eq '' -and
    (Test-BridgeArg ':4791') -like '*host:port*' -and (Test-BridgeArg 'a b:4791') -like '*host:port*' -and
    (Test-BridgeArg 'a"b:4791') -like '*host:port*'
}
Check 'the tag: -Tag, else the release''s own, else an error; only vX.Y.Z' {
    (Resolve-SetupTag -Tag 'v0.6.270' -Default 'v0.6.264') -eq 'v0.6.270' -and
    (Resolve-SetupTag -Tag '' -Default 'v0.6.264') -eq 'v0.6.264' -and
    (Throws { Resolve-SetupTag -Tag '' -Default ('__DSTACK' + '_TAG__') } '*-Tag*') -and
    (Throws { Resolve-SetupTag -Tag 'latest' -Default 'v0.6.264' } '*vX.Y.Z*') -and
    (Throws { Resolve-SetupTag -Tag '0.6.264' -Default '' } '*vX.Y.Z*')
}
Check 'the repo copy carries no tag; the release job writes it in' {
    $script:DefaultTag -eq ('__DSTACK' + '_TAG__')
}
Check 'the asset names and URLs are the release''s' {
    (Get-AssetName -Bin 'dtray-cli' -Tag 'v0.6.264') -eq 'dtray-cli-v0.6.264-windows-x86_64.exe' -and
    (Get-AssetUrl -Tag 'v0.6.264' -Name 'dsend-v0.6.264-windows-x86_64.exe') -eq
        'https://github.com/zbynekdrlik/dstack/releases/download/v0.6.264/dsend-v0.6.264-windows-x86_64.exe'
}
Check 'a sha256 line is read only when it names the file' {
    $h = 'ab' * 32
    (Read-Sha256Line -Text "$h  dsend.exe`n" -Name 'dsend.exe') -eq $h -and
    (Read-Sha256Line -Text "$($h.ToUpperInvariant()) *dsend.exe" -Name 'dsend.exe') -eq $h -and
    (Throws { Read-Sha256Line -Text "$h  dtray.exe" -Name 'dsend.exe' } '*names*') -and
    (Throws { Read-Sha256Line -Text 'abc  dsend.exe' -Name 'dsend.exe' } '*sha256*') -and
    (Throws { Read-Sha256Line -Text '' -Name 'dsend.exe' } '*sha256*')
}
Check 'dsend''s arguments: the bridge, and --output only when named (dsend''s own output is its fallback)' {
    (Format-DsendArguments -Bridge 'b.lan:4791' -Output '') -eq '--bridge b.lan:4791' -and
    (Format-DsendArguments -Bridge 'b.lan:4791' -Output 'Speakers (Realtek(R) Audio)') -eq '--bridge b.lan:4791 --output "Speakers (Realtek(R) Audio)"' -and
    (Throws { Format-DsendArguments -Bridge 'b.lan:4791' -Output 'a"b' } '*quote*')
}
Check 'the far line of this PC is picked from dtray''s print, any case' {
    $lines = @('mbc-dasio: running', 'OTHER-NB-dsend: far to b:1; x', 'zbynek-nb-dsend: far to b:4791; ok')
    (Select-FarLine -Lines $lines -Name 'ZBYNEK-NB-dsend') -eq 'zbynek-nb-dsend: far to b:4791; ok' -and
    $null -eq (Select-FarLine -Lines @('mbc-dasio: running') -Name 'ZBYNEK-NB-dsend') -and
    $null -eq (Select-FarLine -Lines @('ZBYNEK-NB-dsend2: far to b:1; x') -Name 'ZBYNEK-NB-dsend')
}
Check 'the proof: a far line that sends passes; none, stopped, unreadable or waiting fails' {
    (Get-ProofProblem 'NB-dsend: far to b:4791; Speakers (48000 Hz) capturing') -eq '' -and
    (Get-ProofProblem $null) -like '*no far line*' -and
    (Get-ProofProblem 'NB-dsend: far sender stopped (12 s ago)') -like '*stopped*' -and
    (Get-ProofProblem 'NB-dsend: far status unreadable (bad json)') -like '*unreadable*' -and
    (Get-ProofProblem 'NB-dsend: far to b:4791; waiting for the route to the bridge') -like '*not sending yet*'
}

# ------------------------------------------------------------ the task's shape
$exe = 'C:\Users\user\AppData\Local\Programs\dstack\dsend.exe'
$arg = '--bridge b.lan:4791'
function GoodTask {
    Reset-Fake
    Register-DsendFarTask -Execute $exe -Argument $arg -UserId 'NB\user'
    $script:Fake.Task
}
Check 'the registered task has the far sender''s shape' {
    $t = GoodTask
    (Test-DsendFarTaskShape -Task $t -Execute $exe -Argument $arg -UserId 'NB\user') -eq ''
}
Check 'a task of another shape is named: action, user, logon, watchdog, battery, limit, instances, restart' {
    $bad = {
        param([scriptblock]$Change, [string]$Like)
        $t = GoodTask
        & $Change $t
        (Test-DsendFarTaskShape -Task $t -Execute $exe -Argument $arg -UserId 'NB\user') -like $Like
    }
    (& $bad { param($t) $t.Actions[0].Execute = 'C:\Windows\System32\cmd.exe' } '*action*') -and
    (& $bad { param($t) $t.Actions[0].Arguments = '/c dsend.exe' } '*action*') -and
    (& $bad { param($t) $t.Principal.UserId = 'NB\other' } '*runs as*') -and
    # Read back by its name alone: still this user.
    (& $bad { param($t) $t.Principal.UserId = 'USER' } '') -and
    (& $bad { param($t) $t.Principal.LogonType = 'Password' } '*Interactive*') -and
    (& $bad { param($t) $t.Triggers = @($t.Triggers[1]) } '*logon*') -and
    (& $bad { param($t) $t.Triggers = @($t.Triggers[0]) } '*watchdog*') -and
    (& $bad { param($t) $t.Triggers[1].Repetition.Interval = 'PT5M' } '*watchdog*') -and
    (& $bad { param($t) $t.Triggers[1].Repetition.Duration = 'P1D' } '*watchdog*') -and
    (& $bad { param($t) $t.Settings.DisallowStartIfOnBatteries = $true } '*battery*') -and
    (& $bad { param($t) $t.Settings.StopIfGoingOnBatteries = $true } '*battery*') -and
    (& $bad { param($t) $t.Settings.ExecutionTimeLimit = 'PT72H' } '*time limit*') -and
    (& $bad { param($t) $t.Settings.MultipleInstances = 'Parallel' } '*IgnoreNew*') -and
    (& $bad { param($t) $t.Settings.RestartCount = 0 } '*restart*') -and
    (& $bad { param($t) $t.Settings.RestartInterval = 'PT10M' } '*restart*')
}

# ------------------------------------------------------------ the whole run
function Run {
    param([string]$Output = '')
    $out = @(Invoke-FarSetup -Bridge '100.64.0.7:4791' -Tag $script:Tag -Output $Output -Folder $script:Folder -ComputerName 'ZBYNEK-NB' 6>&1 | ForEach-Object { "$_" })
    @{ Exit = $script:SetupExit; Lines = $out }
}
Check 'a first run installs the three binaries checked, turns autostart on, starts dtray, registers and starts dsend-far, prints the far line' {
    Reset-Fake
    $r = Run
    $t = $script:Fake.Task
    $dsend = Join-Path $script:Folder 'dsend.exe'
    $r.Exit -eq 0 -and
    (Test-Path (Join-Path $script:Folder 'dsend.exe')) -and (Test-Path (Join-Path $script:Folder 'dtray.exe')) -and
    (Test-Path (Join-Path $script:Folder 'dtray-cli.exe')) -and
    -not (Test-Path (Join-Path $script:Folder '.download')) -and
    @(Calls 'Save-Url *').Count -eq 6 -and
    @(Calls 'dtray-cli --autostart on').Count -eq 1 -and
    @(Calls 'Start-Dtray *').Count -eq 1 -and
    @(Calls 'Start-ScheduledTask dsend-far').Count -eq 1 -and
    (Test-DsendFarTaskShape -Task $t -Execute $dsend -Argument '--bridge 100.64.0.7:4791' -UserId 'NB\user') -eq '' -and
    ($r.Lines -contains 'ZBYNEK-NB-dsend: far to 100.64.0.7:4791; Speakers (Realtek(R) Audio) (48000 Hz) capturing, 200 packets/s') -and
    @($r.Lines | Where-Object { $_ -like 'OK: *' }).Count -eq 1
}
Check 'the order: everything downloaded and checked (dtray-cli''s version too) before anything running is stopped; autostart before dtray''s start; the task read back before its start' {
    Reset-Fake
    [void]$script:Fake.Processes.Add([pscustomobject]@{ Name = 'dtray'; Path = 'C:\dstack\dtray.exe' })
    [void](Run)
    # Each call's first place in the record (the last for the downloads).
    $at = { param([string]$Like, [switch]$Last)
        $found = -1
        for ($i = 0; $i -lt $script:Fake.Calls.Count; $i++) {
            if ([string]$script:Fake.Calls[$i] -like $Like) { $found = $i; if (-not $Last) { break } }
        }
        $found }
    $lastSave = & $at 'Save-Url *' -Last
    $version = & $at 'dtray-cli --version'
    $stopTask = & $at 'Stop-FarProcess C:\dstack\dtray.exe'
    $auto = & $at 'dtray-cli --autostart on'
    $start = & $at 'Start-Dtray *'
    $reg = & $at 'Register-ScheduledTask dsend-far'
    $run = & $at 'Start-ScheduledTask dsend-far'
    $lastSave -ge 5 -and $run -ge 0 -and
    $lastSave -lt $version -and $version -lt $stopTask -and $stopTask -lt $auto -and $auto -lt $start -and $start -lt $reg -and $reg -lt $run
}
Check 'a re-run (update) stops the task, dsend from the folder and any dtray, then installs over them' {
    Reset-Fake
    [void](Run)
    [void]$script:Fake.Processes.Add([pscustomobject]@{ Name = 'dtray'; Path = 'C:\dstack\dtray.exe' })
    $script:Fake.Calls.Clear()
    $r = Run
    $r.Exit -eq 0 -and @(Calls 'Stop-ScheduledTask dsend-far').Count -eq 1 -and
    @(Calls "Stop-FarProcess $(Join-Path $script:Folder 'dsend.exe')").Count -eq 1 -and
    @(Calls "Stop-FarProcess $(Join-Path $script:Folder 'dtray.exe')").Count -eq 1 -and
    @(Calls 'Stop-FarProcess C:\dstack\dtray.exe').Count -eq 1 -and
    @(Calls 'Register-ScheduledTask dsend-far').Count -eq 1 -and @(Calls 'Start-Dtray *').Count -eq 1
}
Check 'no task yet: nothing to stop, no error' {
    Reset-Fake
    $r = Run
    $r.Exit -eq 0 -and @(Calls 'Stop-ScheduledTask *').Count -eq 0
}
Check '-Output names the capture in the task''s arguments' {
    Reset-Fake
    [void](Run -Output 'Speakers')
    $script:Fake.Task.Actions[0].Arguments -eq '--bridge 100.64.0.7:4791 --output "Speakers"'
}
Check 'a binary whose sha256 differs: nothing is installed, nothing stopped, the run throws' {
    Reset-Fake
    $url = "https://github.com/zbynekdrlik/dstack/releases/download/$($script:Tag)/dtray-$($script:Tag)-windows-x86_64.exe"
    $script:Fake.Release[$url] = [Text.Encoding]::ASCII.GetBytes('tampered')
    (Throws { Run } '*sha256*dtray*') -and -not (Test-Path (Join-Path $script:Folder 'dsend.exe')) -and
    @(Calls 'Stop-*').Count -eq 0 -and $null -eq $script:Fake.Task
}
Check 'a tag the release does not have: the run throws on the download' {
    Reset-Fake
    (Throws { Invoke-FarSetup -Bridge 'b:1' -Tag 'v9.9.9' -Folder $script:Folder -ComputerName 'NB' 6>$null } '*404*') -and
    $null -eq $script:Fake.Task
}
Check 'dtray-cli of another version than the tag: the run throws before anything is stopped or installed' {
    Reset-Fake -Version '0.6.263'
    (Throws { Run } '*0.6.263*v0.6.264*') -and $null -eq $script:Fake.Task -and @(Calls 'Stop-*').Count -eq 0 -and
    -not (Test-Path (Join-Path $script:Folder 'dsend.exe'))
}
Check 'autostart refused: the run throws' {
    Reset-Fake
    $script:Fake.Autostart = 1
    (Throws { Run } '*autostart*')
}
Check 'a task that reads back in another shape is disabled and the run throws, never started' {
    Reset-Fake
    $real = ${function:Register-DsendFarTask}
    function Register-DsendFarTask {
        param([string]$Execute, [string]$Argument, [string]$UserId)
        & $real -Execute $Execute -Argument $Argument -UserId $UserId
        $script:Fake.Task.Settings.StopIfGoingOnBatteries = $true
    }
    $threw = Throws { Run } '*battery*'
    $threw -and @(Calls 'Disable-ScheduledTask dsend-far').Count -eq 1 -and @(Calls 'Start-ScheduledTask *').Count -eq 0
}
Check 'no far line in dtray''s print: exit 1, the setup stays in place' {
    Reset-Fake
    $script:Fake.Print = @()
    $r = Run
    $r.Exit -eq 1 -and @($r.Lines | Where-Object { $_ -like 'FAIL: *no far line*' }).Count -eq 1 -and $null -ne $script:Fake.Task
}
Check 'a waiting far line: exit 1, the line is printed' {
    Reset-Fake
    $script:Fake.Print = @('ZBYNEK-NB-dsend: far to 100.64.0.7:4791; waiting for the route to the bridge')
    $r = Run
    $r.Exit -eq 1 -and ($r.Lines -contains 'ZBYNEK-NB-dsend: far to 100.64.0.7:4791; waiting for the route to the bridge') -and
    @($r.Lines | Where-Object { $_ -like 'FAIL: *not sending yet*' }).Count -eq 1
}
Check 'a wrong bridge: the run throws before any download' {
    Reset-Fake
    (Throws { Invoke-FarSetup -Bridge 'bridge.lan' -Tag $script:Tag -Folder $script:Folder -ComputerName 'NB' } '*host:port*') -and
    @(Calls 'Save-Url *').Count -eq 0
}

Remove-Item -LiteralPath $script:Root -Recurse -Force
Write-Host "$($script:passed) passed, $($script:failed) failed"
if ($script:failed -gt 0) { exit 1 }
exit 0
