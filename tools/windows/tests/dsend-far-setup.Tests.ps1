# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Tests of tools/windows/dsend-far-setup.ps1 (dstack #543), run by CI's
# Windows job under Windows PowerShell 5.1:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File tools\windows\tests\dsend-far-setup.Tests.ps1
# A plain assert script, not Pester (the inbox Pester 3.4 and the runner's
# Pester 5 differ). Exits 1 if any check fails.
#
# Nothing is downloaded, registered or started: the script's side-effect
# functions (Save-Url, the process, route and dtray-cli calls, the far
# status read, the current user, the clock) and the Task Scheduler cmdlets
# are replaced below by functions of the same name, which act on a fake
# release, a fake task store and a fake process list and record every call.
# The sha256 check is real, on files in a temporary folder. dsend's far
# status is dtray's own fixture (crates/dtray/src/far/sender.far.json, the
# shape dsend writes). It runs on PowerShell 7 too (dev1's portable pwsh).
# How the REAL Task Scheduler reads the task back: dsend-far-setup.Task.Tests.ps1.

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\dsend-far-setup.ps1')
# Two real readers, kept before the fakes below replace them: tested for
# real on files in the temporary folder.
$realReadFarStatus = ${function:Read-FarStatus}
$realDtrayCli = ${function:Invoke-DtrayCli}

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
$script:Tag = 'v0.6.263'
$script:Root = Join-Path ([IO.Path]::GetTempPath()) ("dsend-far-setup-test-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $script:Root | Out-Null
$script:StatusJson = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot '..\..\..\crates\dtray\src\far\sender.far.json')
$script:Now = [long]1765000000123

function Get-Sha256Hex {
    param([byte[]]$Bytes)
    $sha = [Security.Cryptography.SHA256]::Create()
    try { -join ($sha.ComputeHash($Bytes) | ForEach-Object { $_.ToString('x2') }) } finally { $sha.Dispose() }
}
# dsend's far status as the fixture has it, with a change.
function Status {
    param([hashtable]$Set = @{})
    $s = $script:StatusJson | ConvertFrom-Json
    $s.name = 'NB1-dsend'
    $s.unix_ms = $script:Now
    foreach ($k in $Set.Keys) { $s.$k = $Set[$k] }
    $s
}

function Reset-Fake {
    param([string]$Version = '0.6.263')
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
        NextId    = 100
        Version   = $Version
        Print     = @('NB1-dsend: far to 100.64.0.7:4791; Speakers (Realtek(R) Audio) (48000 Hz) to 100.64.0.7:4791: capt...')
        Status    = (Status)
        Autostart = 0
        User      = 'NB1\user'
        Routes    = @{ '100.64.0.7' = 'Wi-Fi'; '192.0.2.1' = 'Wi-Fi' }
        Virtual   = @{ 'Tailscale' = $true; 'Wi-Fi' = $false }
        Dns       = @{ 'bridge.lan' = '10.0.0.40' }
    }
    $script:Folder = Join-Path $script:Root ([guid]::NewGuid().ToString('N'))
}
function Note { param([string]$What, [string]$Target) [void]$script:Fake.Calls.Add("$What $Target") }
function Calls { param([string]$Like) @($script:Fake.Calls | Where-Object { $_ -like $Like }) }
# A call's first place in the record (with -Last its last), -1 when none.
function At {
    param([string]$Like, [switch]$Last)
    $found = -1
    for ($i = 0; $i -lt $script:Fake.Calls.Count; $i++) {
        if ([string]$script:Fake.Calls[$i] -like $Like) { $found = $i; if (-not $Last) { break } }
    }
    $found
}
function AddProcess {
    param([string]$Name, [string]$Path, [string]$CommandLine = '')
    $script:Fake.NextId++
    [void]$script:Fake.Processes.Add([pscustomobject]@{ Name = $Name; Id = $script:Fake.NextId; Path = $Path; CommandLine = $CommandLine })
}

function Save-Url {
    param([string]$Url, [string]$Path)
    Note 'Save-Url' $Url
    if (-not $script:Fake.Release.ContainsKey($Url)) { throw "404 Not Found: $Url" }
    [IO.File]::WriteAllBytes($Path, $script:Fake.Release[$Url])
}
function Get-CurrentUserId { $script:Fake.User }
function Get-NowMs { $script:Now + 1000 }
function Read-Processes { @($script:Fake.Processes) }
function Stop-FarProcess {
    param($Process)
    Note 'Stop-FarProcess' $Process.Path
    $script:Fake.Processes.Remove($Process)
}
function Start-Dtray {
    param([string]$Folder)
    Note 'Start-Dtray' (Join-Path $Folder 'dtray.exe')
    AddProcess 'dtray.exe' (Join-Path $Folder 'dtray.exe')
}
function Invoke-DtrayCli {
    param([string]$Folder, [string[]]$Arguments)
    Note 'dtray-cli' ($Arguments -join ' ')
    switch ($Arguments[0]) {
        '--version' { return @{ Exit = 0; Lines = @("dtray $($script:Fake.Version)") } }
        '--autostart' { return @{ Exit = $script:Fake.Autostart; Lines = @() } }
        '--print' { return @{ Exit = 0; Lines = @('dstack: 2 devices, ok', 'mbc-dasio: running') + $script:Fake.Print } }
    }
    throw "unexpected dtray-cli $Arguments"
}
function Read-RouteAlias {
    param([string]$Address)
    Note 'Read-RouteAlias' $Address
    if ($script:Fake.Routes.ContainsKey($Address)) { return $script:Fake.Routes[$Address] }
    ''
}
function Read-AdapterVirtual {
    param([string]$Alias)
    Note 'Read-AdapterVirtual' $Alias
    [bool]$script:Fake.Virtual[$Alias]
}
function Resolve-BridgeAddress {
    param([string]$BridgeHost)
    $ip = $null
    if ([Net.IPAddress]::TryParse($BridgeHost, [ref]$ip)) { return $BridgeHost }
    if (-not $script:Fake.Dns.ContainsKey($BridgeHost)) { throw "no such host $BridgeHost" }
    $script:Fake.Dns[$BridgeHost]
}
function Read-FarStatus {
    param([string]$Name)
    Note 'Read-FarStatus' $Name
    $script:Fake.Status
}

# The Task Scheduler cmdlets: one fake task store.
function Get-ScheduledTask { [CmdletBinding()] param([string]$TaskName) $script:Fake.Task }
function Stop-ScheduledTask { [CmdletBinding()] param([string]$TaskName) Note 'Stop-ScheduledTask' $TaskName }
function Start-ScheduledTask {
    [CmdletBinding()] param([string]$TaskName)
    Note 'Start-ScheduledTask' $TaskName
    $a = $script:Fake.Task.Actions[0]
    AddProcess 'dsend.exe' $a.Execute "`"$($a.Execute)`" $($a.Arguments)"
}
function Disable-ScheduledTask {
    [CmdletBinding()] param([string]$TaskName)
    Note 'Disable-ScheduledTask' $TaskName
    $script:Fake.Task.Settings.Enabled = $false
}
function Enable-ScheduledTask {
    [CmdletBinding()] param([string]$TaskName)
    Note 'Enable-ScheduledTask' $TaskName
    $script:Fake.Task.Settings.Enabled = $true
}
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
        Enabled                    = $true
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
    (Resolve-SetupTag -Tag 'v0.6.270' -Default 'v0.6.263') -eq 'v0.6.270' -and
    (Resolve-SetupTag -Tag '' -Default 'v0.6.263') -eq 'v0.6.263' -and
    (Throws { Resolve-SetupTag -Tag '' -Default ('__DSTACK' + '_TAG__') } '*-Tag*') -and
    (Throws { Resolve-SetupTag -Tag 'latest' -Default 'v0.6.263' } '*vX.Y.Z*') -and
    (Throws { Resolve-SetupTag -Tag '0.6.263' -Default '' } '*vX.Y.Z*')
}
Check 'the repo copy carries no tag; the release job writes it in' {
    $script:DefaultTag -eq ('__DSTACK' + '_TAG__')
}
Check 'the asset names and URLs are the release''s' {
    (Get-AssetName -Bin 'dtray-cli' -Tag 'v0.6.263') -eq 'dtray-cli-v0.6.263-windows-x86_64.exe' -and
    (Get-AssetUrl -Tag 'v0.6.263' -Name 'dsend-v0.6.263-windows-x86_64.exe') -eq
        'https://github.com/zbynekdrlik/dstack/releases/download/v0.6.263/dsend-v0.6.263-windows-x86_64.exe'
}
Check 'a sha256 line is read only when it names the file' {
    $h = 'ab' * 32
    (Read-Sha256Line -Text "$h  dsend.exe`n" -Name 'dsend.exe') -eq $h -and
    (Read-Sha256Line -Text "$($h.ToUpperInvariant()) *dsend.exe" -Name 'dsend.exe') -eq $h -and
    (Throws { Read-Sha256Line -Text "$h  dtray.exe" -Name 'dsend.exe' } '*names*') -and
    (Throws { Read-Sha256Line -Text 'abc  dsend.exe' -Name 'dsend.exe' } '*sha256*') -and
    (Throws { Read-Sha256Line -Text '' -Name 'dsend.exe' } '*sha256*')
}
Check 'dsend''s name is made as dstack_endpoint::cli::default_name makes it' {
    (Get-DsendName 'NB1') -eq 'NB1-dsend' -and
    (Get-DsendName 'MY_NB.1') -eq 'MY-NB-1-dsend' -and
    (Get-DsendName '_NB_') -eq 'NB-dsend' -and
    (Get-DsendName ('A' * 30)) -eq (('A' * 25) + '-dsend') -and
    (Get-DsendName (('A' * 24) + '_B')) -eq (('A' * 24) + '-dsend') -and
    (Get-DsendName '__') -eq 'pc-dsend' -and
    (Get-DsendName ([string][char]0x00E9 + 'x')) -eq 'x-dsend'
}
Check 'dsend is pinned to the bridge''s interface when it is virtual (a VPN, a full tunnel too) or not the default route''s' {
    (Get-IfaceChoice -BridgeAlias 'Tailscale' -DefaultAlias 'Wi-Fi' -BridgeVirtual $true) -eq 'Tailscale' -and
    # A full tunnel (an exit node): the default route goes through the VPN too.
    (Get-IfaceChoice -BridgeAlias 'Tailscale' -DefaultAlias 'Tailscale' -BridgeVirtual $true) -eq 'Tailscale' -and
    (Get-IfaceChoice -BridgeAlias 'Tailscale' -DefaultAlias '' -BridgeVirtual $true) -eq 'Tailscale' -and
    (Get-IfaceChoice -BridgeAlias 'Ethernet 2' -DefaultAlias 'Wi-Fi' -BridgeVirtual $false) -eq 'Ethernet 2' -and
    (Get-IfaceChoice -BridgeAlias 'Wi-Fi' -DefaultAlias 'Wi-Fi' -BridgeVirtual $false) -eq '' -and
    (Get-IfaceChoice -BridgeAlias 'Wi-Fi' -DefaultAlias '' -BridgeVirtual $false) -eq '' -and
    (Get-IfaceChoice -BridgeAlias '' -DefaultAlias 'Wi-Fi' -BridgeVirtual $true) -eq ''
}
Check 'the route note: no route, or a VPN address through a hardware interface (the VPN down), is said' {
    (Get-RouteNote -Address '100.64.0.7' -BridgeAlias 'Tailscale' -BridgeVirtual $true) -eq '' -and
    (Get-RouteNote -Address '10.0.0.40' -BridgeAlias 'Wi-Fi' -BridgeVirtual $false) -eq '' -and
    (Get-RouteNote -Address '100.64.0.7' -BridgeAlias 'Wi-Fi' -BridgeVirtual $false) -like '*VPN address*Wi-Fi*VPN down*' -and
    (Get-RouteNote -Address '100.127.255.1' -BridgeAlias 'Wi-Fi' -BridgeVirtual $false) -like '*VPN down*' -and
    (Get-RouteNote -Address '100.63.255.1' -BridgeAlias 'Wi-Fi' -BridgeVirtual $false) -eq '' -and
    (Get-RouteNote -Address '100.128.0.1' -BridgeAlias 'Wi-Fi' -BridgeVirtual $false) -eq '' -and
    (Get-RouteNote -Address '100.64.0.7' -BridgeAlias '' -BridgeVirtual $false) -like '*no route to the bridge 100.64.0.7*'
}
Check 'dsend''s arguments: the bridge, --iface when pinned, --output only when named (dsend''s own output is its fallback)' {
    (Format-DsendArguments -Bridge 'b.lan:4791' -Output '') -eq '--bridge b.lan:4791' -and
    (Format-DsendArguments -Bridge 'b.lan:4791' -Output 'Speakers (Realtek(R) Audio)') -eq '--bridge b.lan:4791 --output "Speakers (Realtek(R) Audio)"' -and
    (Format-DsendArguments -Bridge 'b.lan:4791' -Output 'Speakers' -Iface 'Ethernet 2') -eq '--bridge b.lan:4791 --iface "Ethernet 2" --output "Speakers"' -and
    (Throws { Format-DsendArguments -Bridge 'b.lan:4791' -Output 'a"b' } '*-Output*quote*') -and
    (Throws { Format-DsendArguments -Bridge 'b.lan:4791' -Output '' -Iface 'a"b' } '*-Iface*quote*')
}
Check 'the far line of this PC is picked from dtray''s print, any case' {
    $lines = @('mbc-dasio: running', 'OTHER-NB-dsend: far to b:1; x', 'nb1-dsend: far to b:4791; ok')
    (Select-FarLine -Lines $lines -Name 'NB1-dsend') -eq 'nb1-dsend: far to b:4791; ok' -and
    $null -eq (Select-FarLine -Lines @('mbc-dasio: running') -Name 'NB1-dsend') -and
    $null -eq (Select-FarLine -Lines @('NB1-dsend2: far to b:1; x') -Name 'NB1-dsend')
}
Check 'the proof is dsend''s own status: fresh and ok passes; none, stale, no capture, nothing sent or waiting fail' {
    $now = $script:Now + 1000
    (Get-ProofProblem (Status) $now) -eq '' -and
    (Get-ProofProblem $null $now) -like '*no far status*' -and
    (Get-ProofProblem (Status) ($script:Now + 5000)) -eq '' -and
    (Get-ProofProblem (Status) ($script:Now + 5001)) -like '*stopped*5 s old*' -and
    (Get-ProofProblem (Status @{ state = 'warn'; line = 'Speakers (48000 Hz) to b:1: no capture, resent 0, unavailable 0, send errors 0' }) $now) -like '*does not send: *no capture*' -and
    (Get-ProofProblem (Status @{ state = 'warn'; line = 'Speakers (48000 Hz) to b:1: capturing, nothing sent, resent 0, unavailable 0, send errors 0' }) $now) -like '*nothing sent*' -and
    (Get-ProofProblem (Status @{ state = 'warn'; line = 'waiting for the route to the bridge' }) $now) -like '*waiting for*'
}
Check 'a reinstall stops far dsends (the folder''s, or --bridge anywhere) and every dtray, never a Dante-mode dsend' {
    $f = 'C:\Users\u\AppData\Local\Programs\dstack'
    $ps = @(
        [pscustomobject]@{ Name = 'dsend.exe'; Id = 1; Path = [IO.Path]::Combine($f, 'dsend.exe'); CommandLine = 'dsend.exe --output x' },
        [pscustomobject]@{ Name = 'dsend.exe'; Id = 2; Path = 'C:\dstack\dsend.exe'; CommandLine = 'C:\dstack\dsend.exe --bridge b:1 --ip 100.64.0.9' },
        [pscustomobject]@{ Name = 'dsend.exe'; Id = 3; Path = 'C:\tools\dsend.exe'; CommandLine = 'C:\tools\dsend.exe --output Speakers' },
        [pscustomobject]@{ Name = 'dsend.exe'; Id = 4; Path = 'C:\tools\dsend.exe'; CommandLine = 'C:\tools\dsend.exe --bridgeless' },
        [pscustomobject]@{ Name = 'dtray.exe'; Id = 5; Path = 'C:\dstack\dtray.exe'; CommandLine = $null },
        [pscustomobject]@{ Name = 'dsend.exe'; Id = 6; Path = $null; CommandLine = $null }
    )
    (@(Select-FarProcesses -Processes $ps -Folder $f | ForEach-Object { $_.Id }) -join ',') -eq '1,2,5'
}

# ------------------------------------------------------------ the task's shape
$exe = 'C:\Users\user\AppData\Local\Programs\dstack\dsend.exe'
$arg = '--bridge b.lan:4791'
function GoodTask {
    Reset-Fake
    Register-DsendFarTask -Execute $exe -Argument $arg -UserId 'NB1\user'
    $script:Fake.Task
}
Check 'the registered task has the far sender''s shape' {
    $t = GoodTask
    (Test-DsendFarTaskShape -Task $t -Execute $exe -Argument $arg -UserId 'NB1\user') -eq ''
}
Check 'a task of another shape is named: action, user, logon, watchdog, battery, limit, instances, restart' {
    $bad = {
        param([scriptblock]$Change, [string]$Like)
        $t = GoodTask
        & $Change $t
        (Test-DsendFarTaskShape -Task $t -Execute $exe -Argument $arg -UserId 'NB1\user') -like $Like
    }
    (& $bad { param($t) $t.Actions[0].Execute = 'C:\Windows\System32\cmd.exe' } '*action*') -and
    (& $bad { param($t) $t.Actions[0].Arguments = '/c dsend.exe' } '*action*') -and
    (& $bad { param($t) $t.Principal.UserId = 'NB1\other' } '*runs as*') -and
    # Read back by its name alone: still this user.
    (& $bad { param($t) $t.Principal.UserId = 'USER' } '') -and
    (& $bad { param($t) $t.Principal.LogonType = 'Password' } '*Interactive*') -and
    (& $bad { param($t) $t.Triggers = @($t.Triggers[1]) } '*logon*') -and
    (& $bad { param($t) $t.Triggers = @($t.Triggers[0]) } '*watchdog*') -and
    (& $bad { param($t) $t.Triggers[1].Repetition.Interval = 'PT5M' } '*watchdog*') -and
    (& $bad { param($t) $t.Triggers[1].Repetition.Duration = 'P1D' } '*watchdog*') -and
    (& $bad { param($t) $t.Settings.Enabled = $false } '*disabled*') -and
    (& $bad { param($t) $t.Settings.DisallowStartIfOnBatteries = $true } '*battery*') -and
    (& $bad { param($t) $t.Settings.StopIfGoingOnBatteries = $true } '*battery*') -and
    (& $bad { param($t) $t.Settings.ExecutionTimeLimit = 'PT72H' } '*time limit*') -and
    (& $bad { param($t) $t.Settings.MultipleInstances = 'Parallel' } '*IgnoreNew*') -and
    (& $bad { param($t) $t.Settings.RestartCount = 0 } '*restart*') -and
    (& $bad { param($t) $t.Settings.RestartInterval = 'PT10M' } '*restart*')
}

# ------------------------------------------------------------ the whole run
function Run {
    param([string]$Output = '', [string]$Bridge = '100.64.0.7:4791')
    $out = @(Invoke-FarSetup -Bridge $Bridge -Tag $script:Tag -Output $Output -Folder $script:Folder -ComputerName 'NB1' 6>&1 | ForEach-Object { "$_" })
    @{ Exit = $script:SetupExit; Lines = $out }
}
Check 'a first run installs the three binaries checked, turns autostart on, starts dtray, registers and starts dsend-far, proves it sends' {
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
    @(Calls 'Read-FarStatus NB1-dsend').Count -eq 1 -and
    (Test-DsendFarTaskShape -Task $t -Execute $dsend -Argument '--bridge 100.64.0.7:4791' -UserId 'NB1\user') -eq '' -and
    ($r.Lines -contains $script:Fake.Print[0]) -and
    @($r.Lines | Where-Object { $_ -like 'OK: NB1-dsend sends to the far bridge 100.64.0.7:4791*' }).Count -eq 1
}
Check 'the order: everything downloaded and checked (dtray-cli''s version too) before the task is disabled or anything stopped; autostart before dtray''s start; the task read back before its start' {
    Reset-Fake
    [void](Run)
    $script:Fake.Calls.Clear()
    AddProcess 'dtray.exe' 'C:\dstack\dtray.exe'
    [void](Run)
    $lastSave = At 'Save-Url *' -Last
    $version = At 'dtray-cli --version'
    $disable = At 'Disable-ScheduledTask dsend-far'
    $stopTask = At 'Stop-ScheduledTask dsend-far'
    $stopTray = At 'Stop-FarProcess C:\dstack\dtray.exe'
    $auto = At 'dtray-cli --autostart on'
    $start = At 'Start-Dtray *'
    $reg = At 'Register-ScheduledTask dsend-far'
    $run = At 'Start-ScheduledTask dsend-far'
    $lastSave -ge 5 -and $lastSave -lt $version -and $version -lt $disable -and $disable -lt $stopTask -and
    $stopTask -lt $stopTray -and $stopTray -lt $auto -and $auto -lt $start -and $start -lt $reg -and $reg -lt $run -and
    @(Calls 'Enable-ScheduledTask *').Count -eq 0
}
Check 'a re-run (update) stops the task, the far dsends and every dtray, then installs over them' {
    Reset-Fake
    [void](Run)
    AddProcess 'dtray.exe' 'C:\dstack\dtray.exe'
    AddProcess 'dsend.exe' 'C:\dstack\dsend.exe' 'C:\dstack\dsend.exe --bridge 100.64.0.7:4791 --ip 100.64.0.9'
    AddProcess 'dsend.exe' 'C:\tools\dsend.exe' 'C:\tools\dsend.exe'
    $script:Fake.Calls.Clear()
    $r = Run
    $r.Exit -eq 0 -and @(Calls 'Stop-ScheduledTask dsend-far').Count -eq 1 -and
    @(Calls "Stop-FarProcess $(Join-Path $script:Folder 'dsend.exe')").Count -eq 1 -and
    @(Calls "Stop-FarProcess $(Join-Path $script:Folder 'dtray.exe')").Count -eq 1 -and
    @(Calls 'Stop-FarProcess C:\dstack\dtray.exe').Count -eq 1 -and
    @(Calls 'Stop-FarProcess C:\dstack\dsend.exe').Count -eq 1 -and
    @(Calls 'Stop-FarProcess C:\tools\dsend.exe').Count -eq 0 -and
    @(Calls 'Register-ScheduledTask dsend-far').Count -eq 1 -and @(Calls 'Start-Dtray *').Count -eq 1
}
Check 'no task yet: nothing to disable or stop, no error' {
    Reset-Fake
    $r = Run
    $r.Exit -eq 0 -and @(Calls 'Stop-ScheduledTask *').Count -eq 0 -and @(Calls 'Disable-ScheduledTask *').Count -eq 0
}
Check '-Output names the capture in the task''s arguments' {
    Reset-Fake
    [void](Run -Output 'Speakers')
    $script:Fake.Task.Actions[0].Arguments -eq '--bridge 100.64.0.7:4791 --output "Speakers"'
}
Check 'a bridge reached through a VPN pins dsend to that interface (it waits for it at logon), a full tunnel too; one on the LAN does not' {
    Reset-Fake
    $script:Fake.Routes['100.64.0.7'] = 'Tailscale'
    $r = Run
    $vpn = $script:Fake.Task.Actions[0].Arguments
    Reset-Fake
    $script:Fake.Routes['100.64.0.7'] = 'Tailscale'
    $script:Fake.Routes['192.0.2.1'] = 'Tailscale'
    [void](Run)
    $full = $script:Fake.Task.Actions[0].Arguments
    Reset-Fake
    $script:Fake.Routes['10.0.0.40'] = 'Wi-Fi'
    $lan = Run -Bridge 'bridge.lan:7000'
    $r.Exit -eq 0 -and $vpn -eq '--bridge 100.64.0.7:4791 --iface "Tailscale"' -and $full -eq $vpn -and
    ($r.Lines -contains "the bridge (100.64.0.7) is reached through 'Tailscale' (virtual), the default route through 'Wi-Fi'") -and
    @($r.Lines | Where-Object { $_ -like 'dsend gets --iface "Tailscale"*' }).Count -eq 1 -and
    $script:Fake.Task.Actions[0].Arguments -eq '--bridge bridge.lan:7000' -and
    ($lan.Lines -contains "the bridge (10.0.0.40) is reached through 'Wi-Fi' (hardware), the default route through 'Wi-Fi'") -and
    @($lan.Lines | Where-Object { $_ -like 'WARN:*' }).Count -eq 0 -and
    @(Calls 'Read-RouteAlias 10.0.0.40').Count -eq 1 -and @(Calls 'Read-RouteAlias 192.0.2.1').Count -eq 1
}
Check 'a VPN address reached through Wi-Fi (the VPN down): a WARN, no pin' {
    Reset-Fake
    $r = Run
    $r.Exit -eq 0 -and $script:Fake.Task.Actions[0].Arguments -eq '--bridge 100.64.0.7:4791' -and
    @($r.Lines | Where-Object { $_ -like 'WARN: *VPN down*' }).Count -eq 1
}
Check 'a bridge name that does not resolve: the run throws before any download, nothing stopped' {
    Reset-Fake
    [void](Run)
    $script:Fake.Calls.Clear()
    (Throws { Run -Bridge 'nosuch.lan:4791' } '*nosuch.lan*') -and @(Calls 'Save-Url *').Count -eq 0 -and
    @(Calls 'Stop-*').Count -eq 0 -and @(Calls 'Disable-*').Count -eq 0
}
Check 'an update registers the task enabled again (it was disabled for the update)' {
    Reset-Fake
    [void](Run)
    $r = Run
    $r.Exit -eq 0 -and @(Calls 'Disable-ScheduledTask dsend-far').Count -eq 1 -and $script:Fake.Task.Settings.Enabled -eq $true
}
Check 'a binary whose sha256 differs: nothing is installed, nothing stopped, the run throws' {
    Reset-Fake
    $url = "https://github.com/zbynekdrlik/dstack/releases/download/$($script:Tag)/dtray-$($script:Tag)-windows-x86_64.exe"
    $script:Fake.Release[$url] = [Text.Encoding]::ASCII.GetBytes('tampered')
    (Throws { Run } '*sha256*dtray*') -and -not (Test-Path (Join-Path $script:Folder 'dsend.exe')) -and
    @(Calls 'Stop-*').Count -eq 0 -and @(Calls 'Disable-*').Count -eq 0 -and $null -eq $script:Fake.Task
}
Check 'a tag the release does not have: the run throws on the download' {
    Reset-Fake
    (Throws { Invoke-FarSetup -Bridge '100.64.0.7:4791' -Tag 'v9.9.9' -Folder $script:Folder -ComputerName 'NB1' 6>$null } '*404*') -and
    $null -eq $script:Fake.Task
}
Check 'dtray-cli of another version than the tag: the run throws before anything is stopped or installed' {
    Reset-Fake -Version '0.6.262'
    (Throws { Run } '*0.6.262*v0.6.263*') -and $null -eq $script:Fake.Task -and @(Calls 'Stop-*').Count -eq 0 -and
    -not (Test-Path (Join-Path $script:Folder 'dsend.exe'))
}
Check 'an update that fails after the old task was disabled enables it again' {
    Reset-Fake
    [void](Run)
    $script:Fake.Calls.Clear()
    $script:Fake.Autostart = 1
    (Throws { Run } '*autostart*') -and @(Calls 'Disable-ScheduledTask dsend-far').Count -eq 1 -and
    @(Calls 'Enable-ScheduledTask dsend-far').Count -eq 1 -and @(Calls 'Register-ScheduledTask *').Count -eq 0
}
Check 'autostart refused on a first run: the run throws, nothing to enable' {
    Reset-Fake
    $script:Fake.Autostart = 1
    (Throws { Run } '*autostart*') -and @(Calls 'Enable-ScheduledTask *').Count -eq 0
}
Check 'a task that reads back in another shape is disabled and the run throws, never started nor enabled' {
    Reset-Fake
    [void](Run)
    $script:Fake.Calls.Clear()
    $real = ${function:Register-DsendFarTask}
    function Register-DsendFarTask {
        param([string]$Execute, [string]$Argument, [string]$UserId)
        & $real -Execute $Execute -Argument $Argument -UserId $UserId
        $script:Fake.Task.Settings.StopIfGoingOnBatteries = $true
    }
    $threw = Throws { Run } '*battery*'
    $threw -and @(Calls 'Disable-ScheduledTask dsend-far').Count -eq 2 -and @(Calls 'Start-ScheduledTask *').Count -eq 0 -and
    @(Calls 'Enable-ScheduledTask *').Count -eq 0
}
Check 'no far status of this PC''s dsend: exit 1, the setup stays in place' {
    Reset-Fake
    $script:Fake.Status = $null
    $script:Fake.Print = @()
    $r = Run
    $r.Exit -eq 1 -and @($r.Lines | Where-Object { $_ -like 'FAIL: no far status*' }).Count -eq 1 -and
    ($r.Lines -contains 'dtray shows no far line of NB1-dsend') -and $null -ne $script:Fake.Task
}
Check 'a far status that does not send (capturing, nothing sent): exit 1 with dsend''s line' {
    Reset-Fake
    $script:Fake.Status = Status @{ state = 'warn'; line = 'Speakers (48000 Hz) to 100.64.0.7:4791: capturing, nothing sent, resent 0, unavailable 0, send errors 0' }
    $r = Run
    $r.Exit -eq 1 -and @($r.Lines | Where-Object { $_ -like 'FAIL: the far sender does not send: *capturing, nothing sent*' }).Count -eq 1
}
Check 'the real far status read: the file of that name in the state folder, or $null' {
    $saved = $env:LOCALAPPDATA
    try {
        $env:LOCALAPPDATA = $script:Root
        $dir = Join-Path (Join-Path $script:Root 'dstack') 'dsend'
        New-Item -ItemType Directory -Path $dir -Force | Out-Null
        Set-Content -LiteralPath (Join-Path $dir 'NB1-dsend.far.json') -Value $script:StatusJson -Encoding ASCII
        $read = & $realReadFarStatus 'NB1-dsend'
        $none = & $realReadFarStatus 'NB2-dsend'
        $read.state -eq 'ok' -and $read.unix_ms -eq 1765000000123 -and $null -eq $none -and
        (Get-ProofProblem $read 1765000001123) -eq ''
    } finally { $env:LOCALAPPDATA = $saved }
}
Check 'the real dtray-cli call: no such file, or a file that does not run, throws' {
    $dir = Join-Path $script:Root 'cli'
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    $missing = Throws { & $realDtrayCli -Folder $dir -Arguments @('--version') } '*no *dtray-cli.exe*'
    Set-Content -LiteralPath (Join-Path $dir 'dtray-cli.exe') -Value 'not a program' -Encoding ASCII
    $broken = Throws { & $realDtrayCli -Folder $dir -Arguments @('--version') } '*'
    $missing -and $broken
}
# marek-nb, 9.12.2026 14:12: the update over v0.6.271 stopped dsend, then
# failed at the install with "Cannot create a file when that file already
# exists." (0x800700B7): a dsend from the folder still ran (in rundown,
# listed with no path or command line, so not stopped and not waited for).
# A running program stands in for it here: an inbox exe copied in as
# dsend.exe (PING.EXE on Windows, sleep elsewhere), not in the process list.
Check 'an update installs over a dsend.exe that still runs from the folder' {
    Reset-Fake
    New-Item -ItemType Directory -Path $script:Folder -Force | Out-Null
    $running = Join-Path $script:Folder 'dsend.exe'
    if ($env:OS -eq 'Windows_NT') {
        Copy-Item -LiteralPath (Join-Path $env:SystemRoot 'System32\PING.EXE') -Destination $running
        $p = Start-Process -FilePath $running -ArgumentList '-n', '60', '127.0.0.1' -WindowStyle Hidden -PassThru
    } else {
        Copy-Item -LiteralPath '/bin/sleep' -Destination $running
        $p = Start-Process -FilePath $running -ArgumentList '60' -PassThru
    }
    try {
        Start-Sleep -Milliseconds 500
        $alive = -not $p.HasExited
        $r = Run
        $alive -and $r.Exit -eq 0 -and -not $p.HasExited -and
        [IO.File]::ReadAllText($running) -eq "MZ fake dsend $($script:Tag)" -and
        -not (Test-Path (Join-Path $script:Folder '.download'))
    } finally {
        Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
        Wait-Process -Id $p.Id -Timeout 10 -ErrorAction SilentlyContinue
    }
}
Check 'a wrong bridge: the run throws before any download' {
    Reset-Fake
    (Throws { Invoke-FarSetup -Bridge 'bridge.lan' -Tag $script:Tag -Folder $script:Folder -ComputerName 'NB1' } '*host:port*') -and
    @(Calls 'Save-Url *').Count -eq 0
}

Remove-Item -LiteralPath $script:Root -Recurse -Force
Write-Host "$($script:passed) passed, $($script:failed) failed"
if ($script:failed -gt 0) { exit 1 }
exit 0
