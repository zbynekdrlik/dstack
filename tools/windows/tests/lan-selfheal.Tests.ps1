# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Tests of tools/windows/lan-selfheal.ps1 (dstack #239), run by CI's Windows
# job under Windows PowerShell 5.1:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File tools\windows\tests\lan-selfheal.Tests.ps1
# A plain assert script, not Pester: the inbox Pester 3.4 and the runner's
# Pester 5 differ in syntax. Exits 1 if any check fails.
#
# No real network adapter is touched: the NetAdapter/NetTCPIP cmdlets the
# script calls are replaced below by functions of the same name (a function
# wins over a cmdlet), which act on a fake LAN adapter and a fake Dante
# adapter and record every call with its target.

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\lan-selfheal.ps1')
# The loop's .NET readers (#312), kept before the fakes below replace them:
# they are tested for real on the runner's loopback interface.
$realReadQuickLan = ${function:Read-QuickLan}
$realRouteSource = ${function:Get-RouteSourceAddress}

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

# --------------------------------------------------- the fake adapters
function Reset-Fake {
    $script:Fake = @{
        Calls        = New-Object System.Collections.ArrayList
        LanName      = 'LAN'
        DanteName    = 'Dante70'
        LanIndex     = 5
        DanteIndex   = 9
        Status       = 'Up'
        Vlan         = ''
        Bound        = $true
        Dhcp         = 'Enabled'
        Addresses    = @('10.0.0.20')
        # Get-NetIPAddress's PrefixOrigin of those addresses: 'Dhcp' (a
        # lease) or 'Manual' (a static address, resolume-pp's LAN, #592).
        Origin       = 'Dhcp'
        # The persistent store's IPv4 addresses (a static configuration,
        # also while the adapter is Disconnected, #592).
        Persistent   = @()
        RouteIndex   = 5
        FailStep     = ''
        ExtraLan     = $false
        PingOk       = $true
        NoIpIf       = $false
        VlanProp     = $true    # the LAN driver exposes the "VLAN ID" property
        AdapterVlan  = ''       # Get-NetAdapter's VlanID of the LAN adapter
        # The LAN adapter's InterfaceDescription: a physical USB NIC (layout
        # A) by default; 'Realtek Virtual Adapter' is layout B (#239).
        LanDesc      = 'Realtek USB 2.5GbE Family Controller'
        NoRestart    = $null    # -NoRestart of the last Set-NetAdapterAdvancedProperty
        RenewRc      = 0        # RenewDHCPLease's ReturnValue
        # The firewall store (0.6.109's legacy cleanup, #239): rules by Name.
        Fw           = New-Object System.Collections.ArrayList
        FwStuck      = ''       # a rule Name that stays disabled when enabled
        FwThrow      = ''       # 'Get' or 'Enable': that firewall cmdlet throws
        # The loop's quick check (#312): the .NET view of the LAN adapter.
        QuickCount   = 1        # interfaces carrying the LAN adapter's name
        RouteSource  = '10.0.0.20'   # the source address of the route to the gateway
        Task         = $null    # the registered scheduled task
        # The link watch (#465): Get-NetAdapter's Speed (bits/s) and
        # FullDuplex of the LAN adapter, and what a restart leaves.
        Speed        = 2500000000
        FullDuplex   = $true
        SpeedAfter   = $null
        DuplexAfter  = $null
    }
}
function Add-FakeRule {
    param([string]$Name, [string]$DisplayName, [string]$Enabled)
    [void]$script:Fake.Fw.Add([pscustomobject]@{ Name = $Name; DisplayName = $DisplayName; Enabled = $Enabled })
}
function Get-NetFirewallRule {
    [CmdletBinding()] param([string]$Name, [string]$DisplayName)
    Note 'FwRead' "$Name$DisplayName"   # not 'NetFirewallRule': FwCalls counts the changes
    if ($script:Fake.FwThrow -eq 'Get') { throw 'fake CIM failure in Get-NetFirewallRule' }
    if ($Name) { return @($script:Fake.Fw | Where-Object { $_.Name -eq $Name }) }
    @($script:Fake.Fw | Where-Object { $_.DisplayName -like $DisplayName })
}
function Enable-NetFirewallRule {
    [CmdletBinding()] param([string]$Name)
    Note 'Enable-NetFirewallRule' $Name
    if ($script:Fake.FwThrow -eq 'Enable') { throw 'fake failure in Enable-NetFirewallRule' }
    if ($script:Fake.FwStuck -eq $Name) { return }
    @($script:Fake.Fw | Where-Object { $_.Name -eq $Name }) | ForEach-Object { $_.Enabled = 'True' }
}
function Remove-NetFirewallRule {
    [CmdletBinding()] param([string]$Name)
    Note 'Remove-NetFirewallRule' $Name
    foreach ($r in @($script:Fake.Fw | Where-Object { $_.Name -eq $Name })) { $script:Fake.Fw.Remove($r) }
}
# The Task Scheduler cmdlets: one fake task store (#312).
function Get-ScheduledTask { [CmdletBinding()] param([string]$TaskName) $script:Fake.Task }
function Stop-ScheduledTask { [CmdletBinding()] param([string]$TaskName) Note 'Stop-ScheduledTask' $TaskName }
function Start-ScheduledTask { [CmdletBinding()] param([string]$TaskName) Note 'Start-ScheduledTask' $TaskName }
function Disable-ScheduledTask { [CmdletBinding()] param([string]$TaskName) Note 'Disable-ScheduledTask' $TaskName }
function Unregister-ScheduledTask {
    [CmdletBinding(SupportsShouldProcess)] param([string]$TaskName)
    Note 'Unregister-ScheduledTask' $TaskName; $script:Fake.Task = $null
}
function Register-ScheduledTask {
    [CmdletBinding()] param([string]$TaskName, $Action, $Trigger, $Principal, $Settings, [switch]$Force)
    Note 'Register-ScheduledTask' $TaskName
    $script:Fake.Task = [pscustomobject]@{ TaskName = $TaskName; Actions = @($Action); Triggers = @($Trigger); Principal = $Principal; Settings = $Settings }
}
function New-ScheduledTaskAction { [CmdletBinding()] param([string]$Execute, [string]$Argument) [pscustomobject]@{ Execute = $Execute; Arguments = $Argument } }
function New-ScheduledTaskPrincipal { [CmdletBinding()] param([string]$UserId, [string]$LogonType, [string]$RunLevel) [pscustomobject]@{ UserId = $UserId } }
function FakeTrigger {
    param([string]$Class, $Interval)
    [pscustomobject]@{ CimClass = [pscustomobject]@{ CimClassName = $Class }; Repetition = [pscustomobject]@{ Interval = $Interval; Duration = $null } }
}
function New-ScheduledTaskTrigger {
    [CmdletBinding()] param([switch]$AtStartup, [switch]$Once, $At, [timespan]$RepetitionInterval)
    if ($AtStartup) { return FakeTrigger 'MSFT_TaskBootTrigger' $null }
    FakeTrigger 'MSFT_TaskTimeTrigger' ('PT{0}M' -f [int]$RepetitionInterval.TotalMinutes)
}
function New-ScheduledTaskSettingsSet {
    [CmdletBinding()] param([switch]$AllowStartIfOnBatteries, [switch]$DontStopIfGoingOnBatteries, [switch]$StartWhenAvailable,
        [string]$MultipleInstances, [timespan]$ExecutionTimeLimit, [int]$RestartCount, [timespan]$RestartInterval, [int]$Priority = 7)
    $limit = if ($ExecutionTimeLimit.TotalSeconds -eq 0) { 'PT0S' } else { 'PT{0}M' -f [int]$ExecutionTimeLimit.TotalMinutes }
    [pscustomobject]@{ ExecutionTimeLimit = $limit; MultipleInstances = $MultipleInstances; Priority = $Priority; RestartCount = $RestartCount }
}
function Set-AdminOnlyAcl { param([string]$Path) Note 'Set-AdminOnlyAcl' $Path }
function Old-Task {
    # The task as installed before #312: a new process every minute.
    param([string]$Exe, [string]$Target)
    [pscustomobject]@{
        TaskName  = 'dstack LAN self-heal'
        Actions   = @([pscustomobject]@{ Execute = $Exe; Arguments = ('-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{0}"' -f $Target) })
        Triggers  = @((FakeTrigger 'MSFT_TaskTimeTrigger' 'PT1M'), (FakeTrigger 'MSFT_TaskBootTrigger' $null))
        Principal = [pscustomobject]@{ UserId = 'SYSTEM' }
        Settings  = [pscustomobject]@{ ExecutionTimeLimit = 'PT5M'; MultipleInstances = 'IgnoreNew'; Priority = 7; RestartCount = 0 }
    }
}
function FwCalls { @($script:Fake.Calls | Where-Object { $_ -match 'NetFirewallRule ' }) }
function Legacy {
    # What 0.6.109 left after an emergency path that never closed: the
    # dstack155 TCP-in rule disabled, the two emergency rules on.
    Add-FakeRule '{blk}' 'Dante70: block TCP Inbound' 'False'
    Add-FakeRule 'dstack-emergency-block-others' 'dstack emergency: others' 'True'
    Add-FakeRule 'dstack-emergency-block-source-ports' 'dstack emergency: source ports' 'True'
}
function FwState { @($script:Fake.Fw | ForEach-Object { "$($_.Name)=$($_.Enabled)" }) -join ' ' }
function Note { param([string]$Verb, [string]$Target) [void]$script:Fake.Calls.Add("$Verb $Target") }
function Assert-FakeTarget {
    param([string]$Verb, [string]$Target)
    Note $Verb $Target
    if ($script:Fake.FailStep -eq $Verb) { throw "fake failure in $Verb" }
}
function Get-NetAdapter {
    [CmdletBinding()] param([string]$Name, [switch]$IncludeHidden)
    $all = @(
        [pscustomobject]@{ Name = $script:Fake.LanName; ifIndex = $script:Fake.LanIndex; Status = $script:Fake.Status; VlanID = $script:Fake.AdapterVlan; InterfaceDescription = $script:Fake.LanDesc; Speed = $script:Fake.Speed; FullDuplex = $script:Fake.FullDuplex },
        [pscustomobject]@{ Name = $script:Fake.DanteName; ifIndex = $script:Fake.DanteIndex; Status = 'Up'; VlanID = ''; InterfaceDescription = 'Realtek Gaming 2.5GbE Family Controller' }
    )
    if ($script:Fake.ExtraLan) { $all += [pscustomobject]@{ Name = $script:Fake.LanName; ifIndex = 7; Status = 'Up'; InterfaceDescription = 'x' } }
    if ($Name) { Note 'Get-NetAdapter' $Name; return @($all | Where-Object { $_.Name -eq $Name })[0] }
    $all
}
function Enable-NetAdapter {
    [CmdletBinding(SupportsShouldProcess)] param([string]$Name)
    Assert-FakeTarget 'Enable-NetAdapter' $Name; $script:Fake.Status = 'Up'
}
function Restart-NetAdapter {
    [CmdletBinding(SupportsShouldProcess)] param([string]$Name)
    Assert-FakeTarget 'Restart-NetAdapter' $Name
    if ($null -ne $script:Fake.SpeedAfter) { $script:Fake.Speed = $script:Fake.SpeedAfter; $script:Fake.FullDuplex = $script:Fake.DuplexAfter }
}
function Disable-NetAdapter {
    [CmdletBinding(SupportsShouldProcess)] param([string]$Name)
    Assert-FakeTarget 'Disable-NetAdapter' $Name; $script:Fake.Status = 'Disabled'
}
function Get-CimInstance {
    [CmdletBinding()] param([string]$ClassName, [string]$Filter)
    Note 'Get-CimInstance' "$ClassName $Filter"
    [pscustomobject]@{ Fake = 'Win32_NetworkAdapterConfiguration'; Filter = $Filter }
}
function Invoke-CimMethod {
    [CmdletBinding()] param($InputObject, [string]$MethodName)
    # Recorded as 'Invoke-CimMethod <method> <the filter it was read by>'.
    Assert-FakeTarget 'Invoke-CimMethod' "$MethodName $($InputObject.Filter)"
    [pscustomobject]@{ ReturnValue = $script:Fake.RenewRc }
}
function Get-NetAdapterAdvancedProperty {
    [CmdletBinding()] param([string]$Name)
    Note 'Get-NetAdapterAdvancedProperty' $Name
    if (-not $script:Fake.VlanProp) { return }
    [pscustomobject]@{ DisplayName = 'VLAN ID'; RegistryKeyword = 'RegVlanID'; RegistryValue = @($script:Fake.Vlan) }
}
function Set-NetAdapterAdvancedProperty {
    [CmdletBinding()] param([string]$Name, [string]$RegistryKeyword, [string]$RegistryValue, [switch]$NoRestart)
    Assert-FakeTarget 'Set-NetAdapterAdvancedProperty' $Name; $script:Fake.Vlan = $RegistryValue
    $script:Fake.NoRestart = [bool]$NoRestart
}
function Get-NetAdapterBinding {
    [CmdletBinding()] param([string]$Name, [string]$ComponentID)
    Note 'Get-NetAdapterBinding' $Name
    [pscustomobject]@{ Enabled = $script:Fake.Bound }
}
function Enable-NetAdapterBinding {
    [CmdletBinding()] param([string]$Name, [string]$ComponentID)
    Assert-FakeTarget 'Enable-NetAdapterBinding' $Name; $script:Fake.Bound = $true
}
function Get-NetIPInterface {
    [CmdletBinding()] param([string]$InterfaceAlias, [string]$AddressFamily)
    Note 'Get-NetIPInterface' $InterfaceAlias
    if ($script:Fake.NoIpIf) { return }
    [pscustomobject]@{ Dhcp = $script:Fake.Dhcp }
}
function Set-NetIPInterface {
    [CmdletBinding()] param([string]$InterfaceAlias, [string]$AddressFamily, [string]$Dhcp)
    Assert-FakeTarget 'Set-NetIPInterface' $InterfaceAlias; $script:Fake.Dhcp = $Dhcp
}
function Get-NetIPAddress {
    [CmdletBinding()] param([int]$InterfaceIndex, [string]$AddressFamily, [string]$PolicyStore)
    Note 'Get-NetIPAddress' $InterfaceIndex
    if ($InterfaceIndex -ne $script:Fake.LanIndex) { return }
    if ($PolicyStore -eq 'PersistentStore') {
        foreach ($a in $script:Fake.Persistent) { [pscustomobject]@{ IPAddress = $a; PrefixOrigin = 'Manual' } }
        return
    }
    foreach ($a in $script:Fake.Addresses) { [pscustomobject]@{ IPAddress = $a; PrefixOrigin = $script:Fake.Origin } }
}
function Test-Gateway {
    # The ping, faked like the cmdlets: no test reaches the network.
    param([string]$Address)
    Note 'Test-Gateway' $Address
    $script:Fake.PingOk
}
function Start-Sleep { param([int]$Seconds) }
function Find-NetRoute {
    [CmdletBinding()] param([string]$RemoteIPAddress)
    Note 'Find-NetRoute' $RemoteIPAddress
    [pscustomobject]@{ InterfaceIndex = $script:Fake.RouteIndex }
}
# The loop's .NET reads (#312), faked on the same adapter: a disabled adapter
# is not listed by .NET.
function Read-QuickLan {
    param([string]$Name)
    Note 'Read-QuickLan' $Name
    $count = if ($script:Fake.Status -eq 'Disabled') { 0 } else { $script:Fake.QuickCount }
    [pscustomobject]@{ Count = $count; Up = ($count -eq 1 -and $script:Fake.Status -eq 'Up'); Addresses = @($script:Fake.Addresses) }
}
function Get-RouteSourceAddress { param([string]$Gateway) Note 'Get-RouteSourceAddress' $Gateway; $script:Fake.RouteSource }
# Every read through CIM/WMI (the stall of #312): none on a healthy loop minute.
function CimReads {
    @($script:Fake.Calls | Where-Object { $_ -match '^(Get-NetAdapter|Get-NetIPAddress|Find-NetRoute|Get-NetFirewallRule|Get-CimInstance|Get-NetAdapterAdvancedProperty|Get-NetAdapterBinding|Get-NetIPInterface|FwRead) ' })
}
function Changes {
    # The calls that change an adapter (not the reads).
    @($script:Fake.Calls | Where-Object { $_ -match '^(Enable|Disable|Set|Restart|Invoke)-' })
}
# Any call that cycles an adapter (the bugcheck trigger on a Realtek Virtual Adapter, #239).
function Cycles { @($script:Fake.Calls | Where-Object { $_ -match '^(Enable|Disable|Restart)-NetAdapter ' }) }
$virtualDesc = 'Realtek Virtual Adapter #2'
function DanteCalls { @($script:Fake.Calls | Where-Object { $_ -match ' Dante70$' }) }
Reset-Fake

$good = '{"lanAdapter":"LAN","gateway":"192.0.2.1","danteAdapter":"Dante70","thresholdMinutes":3,"lanVlanId":0}'
# The reverse layout (dasio's test PC): Dante is the physical adapter,
# untagged; the LAN is a VLAN adapter on VLAN 123.
$reverse = $good.Replace('"lanVlanId":0', '"lanVlanId":123')

# --- counter and threshold
Check 'a healthy leg resets the counter' {
    $n = Get-NextState -Failures 2 -GatewayOk $true -Threshold 3
    $n.Failures -eq 0 -and -not $n.Heal -and $n.Previous -eq 2
}
Check 'a failed minute adds one, below the threshold no repair' {
    $a = Get-NextState -Failures 0 -GatewayOk $false -Threshold 3
    $b = Get-NextState -Failures $a.Failures -GatewayOk $false -Threshold 3
    $a.Failures -eq 1 -and -not $a.Heal -and $b.Failures -eq 2 -and -not $b.Heal
}
Check 'the third consecutive failed minute repairs and restarts the count' {
    $n = Get-NextState -Failures 2 -GatewayOk $false -Threshold 3
    $n.Heal -and $n.Failures -eq 0
}
Check 'one healthy minute between failures starts the count again' {
    $s = 0
    foreach ($ok in $false, $false, $true, $false, $false) {
        $n = Get-NextState -Failures $s -GatewayOk $ok -Threshold 3
        if ($n.Heal) { return $false }
        $s = $n.Failures
    }
    $s -eq 2
}
Check 'a threshold of 1 repairs on the first failed minute' {
    (Get-NextState -Failures 0 -GatewayOk $false -Threshold 1).Heal
}

# --- the leg's health
Check 'a healthy leg: lease, route on the LAN, gateway answers' {
    (Get-LegFault -Addresses @('10.0.0.20') -RouteIfIndex 5 -LanIfIndex 5 -PingOk $true) -eq ''
}
Check 'a gateway answer over another leg does not count' {
    (Get-LegFault -Addresses @('10.0.0.20') -RouteIfIndex 9 -LanIfIndex 5 -PingOk $true) -like '*route*'
}
Check 'no address or only APIPA on the LAN adapter is down' {
    ((Get-LegFault -Addresses @() -RouteIfIndex 5 -LanIfIndex 5 -PingOk $true) -like '*no usable IPv4*') -and
    ((Get-LegFault -Addresses @('169.254.3.4') -RouteIfIndex 5 -LanIfIndex 5 -PingOk $true) -like '*no usable IPv4*')
}
Check 'no gateway answer is down' {
    (Get-LegFault -Addresses @('10.0.0.20') -RouteIfIndex 5 -LanIfIndex 5 -PingOk $false) -like '*does not answer*'
}

# --- the restart decision
Check 'a step that changed something restarts' {
    (Get-RestartDecision -Changed $true -HasLease $true -MinutesSinceRestart 1 -GapMinutes 30).Restart
}
Check 'no lease restarts, but at most once per gap (a DHCP server outage)' {
    -not (Get-RestartDecision -Changed $false -HasLease $false -MinutesSinceRestart 3 -GapMinutes 30).Restart -and
    (Get-RestartDecision -Changed $false -HasLease $false -MinutesSinceRestart -1 -GapMinutes 30).Restart -and
    (Get-RestartDecision -Changed $false -HasLease $false -MinutesSinceRestart 31 -GapMinutes 30).Restart
}
Check 'an ACE writes when it holds a write, delete, owner or generic write bit' {
    $w = foreach ($m in 0x2, 0x4, 0x10000, 0x40, 0x40000, 0x80000, 0x40000000, 0x10000000, 0x1F01FF) { Test-AceGrantsWrite -Rights $m }
    $r = foreach ($m in 0x1200A9, 0x120089, 0x80000000) { Test-AceGrantsWrite -Rights $m }
    @($w | Where-Object { -not $_ }).Count -eq 0 -and @($r | Where-Object { $_ }).Count -eq 0
}
Check 'a healthy adapter with a lease is never restarted: a router outage is past the PC, and in layout A a restart drops Dante (songplayer review, 29.11)' {
    $d = Get-RestartDecision -Changed $false -HasLease $true -MinutesSinceRestart -1 -GapMinutes 30
    -not $d.Restart -and $d.Why -match 'past the PC' -and
    -not (Get-RestartDecision -Changed $false -HasLease $true -MinutesSinceRestart 30 -GapMinutes 30).Restart -and
    -not (Get-RestartDecision -Changed $false -HasLease $true -MinutesSinceRestart 500 -GapMinutes 30).Restart
}

# --- config
Check 'a valid config parses, threshold and VLAN display name defaults' {
    $c = Read-HealConfig -Json '{"lanAdapter":" LAN ","gateway":"192.0.2.1","danteAdapter":"Dante70","lanVlanId":0}'
    $c.LanAdapter -eq 'LAN' -and $c.ThresholdMinutes -eq 3 -and $c.VlanDisplayName -eq 'VLAN ID' -and $c.LanVlanId -eq 0
}
Check 'the LAN VLAN ID is read (123: a LAN on a VLAN adapter)' {
    (Read-HealConfig -Json $reverse).LanVlanId -eq 123
}
Check 'a config without lanVlanId is refused, naming the key' {
    Throws { Read-HealConfig -Json '{"lanAdapter":"LAN","gateway":"192.0.2.1","danteAdapter":"Dante70"}' } "*'lanVlanId' is missing*"
}
Check 'a lanVlanId that is not a whole number from 0 to 4094 is refused' {
    $bad = foreach ($v in '4095', '-1', '"123a"', '"123"', '1.5', '""', 'null', 'true') {
        Throws { Read-HealConfig -Json $good.Replace('"lanVlanId":0', ('"lanVlanId":' + $v)) } "*'lanVlanId'*"
    }
    @($bad | Where-Object { -not $_ }).Count -eq 0
}
Check 'the configured threshold is read' {
    (Read-HealConfig -Json $good.Replace('"thresholdMinutes":3', '"thresholdMinutes":5')).ThresholdMinutes -eq 5
}
Check 'a missing Dante adapter name is refused' {
    Throws { Read-HealConfig -Json '{"lanAdapter":"LAN","gateway":"192.0.2.1"}' } "*'danteAdapter'*"
}
Check 'a gateway that is not IPv4 is refused' {
    Throws { Read-HealConfig -Json $good.Replace('192.0.2.1', 'router') } "*'gateway'*"
}
Check 'a LAN adapter named as the Dante adapter is refused' {
    Throws { Read-HealConfig -Json $good.Replace('"LAN"', '"dante70"') } '*same adapter*'
}
Check 'an adapter name with a wildcard character is refused' {
    (Throws { Read-HealConfig -Json $good.Replace('"LAN"', '"Ethernet*"') } '*wildcard*') -and
    (Throws { Read-HealConfig -Json $good.Replace('"Dante70"', '"Realtek [VLAN 70]"') } '*wildcard*')
}
Check 'a threshold below 1 is refused' {
    Throws { Read-HealConfig -Json $good.Replace('"thresholdMinutes":3', '"thresholdMinutes":0') } '*thresholdMinutes*'
}
Check 'a missing state counts from zero' {
    $z = Read-HealState -Json ''
    $z.Failures -eq 0 -and $null -eq $z.LastRestart
}
Check 'the restart gap counts in UTC' {
    $s = Read-HealState -Json '{"failures":2,"lastRestart":"2026-11-12T16:20:00.0000000+01:00"}'
    $s.Failures -eq 2 -and $s.LastRestart.Kind -eq 'Utc' -and $s.LastRestart.Hour -eq 15
}

# --- never the Dante adapter
Check 'the repair plan is the five steps in order, all on the LAN adapter' {
    $p = @(Get-RepairPlan -LanAdapter 'LAN' -DanteAdapter 'Dante70')
    ($p.Action -join ',') -eq 'Enable,VlanId,BindIPv4,Dhcp,Restart' -and
    @($p | Where-Object { $_.Target -ne 'LAN' }).Count -eq 0
}
# --- never cycle a virtual VLAN adapter (#239: it bugchecked a PC)
Check 'a Realtek Virtual Adapter or any VLAN adapter is virtual' {
    (Test-VirtualVlanAdapter -InterfaceDescription 'Realtek Virtual Adapter') -and
    (Test-VirtualVlanAdapter -InterfaceDescription 'Realtek Virtual Adapter #3') -and
    (Test-VirtualVlanAdapter -InterfaceDescription 'realtek virtual adapter') -and
    (Test-VirtualVlanAdapter -InterfaceDescription 'Intel(R) Ethernet Connection I219-V - VLAN : VLAN89') -and
    (Test-VirtualVlanAdapter -InterfaceDescription 'Intel(R) Advanced Network Services Virtual Adapter')
}
Check 'a physical NIC, an empty or a missing description is not virtual' {
    -not (Test-VirtualVlanAdapter -InterfaceDescription 'Realtek USB 2.5GbE Family Controller') -and
    -not (Test-VirtualVlanAdapter -InterfaceDescription 'Realtek Gaming 2.5GbE Family Controller') -and
    -not (Test-VirtualVlanAdapter -InterfaceDescription 'Intel(R) Ethernet Controller I225-V') -and
    -not (Test-VirtualVlanAdapter -InterfaceDescription '') -and
    -not (Test-VirtualVlanAdapter -InterfaceDescription $null)
}
Check 'the plan for a virtual LAN adapter has no Enable and no Restart, a DHCP renew instead' {
    $p = @(Get-RepairPlan -LanAdapter 'LAN' -DanteAdapter 'Dante70' -LanIsVirtual)
    ($p.Action -join ',') -eq 'VlanId,BindIPv4,Dhcp,Renew' -and @($p | Where-Object { $_.Target -ne 'LAN' }).Count -eq 0
}
Check 'Enable and Restart on a virtual adapter are refused before any change' {
    Reset-Fake; $script:Fake.LanDesc = $virtualDesc; $script:Fake.Status = 'Disabled'
    $cfg = Read-HealConfig -Json $good
    $all = foreach ($a in 'Enable', 'Restart') {
        Throws { Invoke-RepairStep -Step ([pscustomobject]@{ Action = $a; Target = 'LAN' }) -Config $cfg } '*virtual VLAN adapter*'
    }
    @($all | Where-Object { -not $_ }).Count -eq 0 -and @(Cycles).Count -eq 0
}
Check 'an adapter with no description is never cycled either (fail closed)' {
    Reset-Fake; $script:Fake.LanDesc = ''; $script:Fake.Status = 'Disabled'
    $cfg = Read-HealConfig -Json $good
    $all = foreach ($a in 'Enable', 'Restart') {
        Throws { Invoke-RepairStep -Step ([pscustomobject]@{ Action = $a; Target = 'LAN' }) -Config $cfg } '*description*'
    }
    @($all | Where-Object { -not $_ }).Count -eq 0 -and @(Cycles).Count -eq 0
}
Check 'a plan aimed at the Dante adapter is refused' {
    Throws { Get-RepairPlan -LanAdapter 'Dante70' -DanteAdapter 'dante70' } '*Dante adapter*'
}
Check 'a repair step aimed at the Dante adapter is refused before any change' {
    Reset-Fake
    $cfg = Read-HealConfig -Json $good
    $all = foreach ($a in 'Enable', 'VlanId', 'BindIPv4', 'Dhcp', 'Restart', 'Renew') {
        Throws { Invoke-RepairStep -Step ([pscustomobject]@{ Action = $a; Target = ' dante70' }) -Config $cfg } '*Dante adapter*'
    }
    @($all | Where-Object { -not $_ }).Count -eq 0 -and $script:Fake.Calls.Count -eq 0
}
Check 'the adapters resolve by exact name to two interfaces; a missing Dante adapter does not block' {
    $cfg = Read-HealConfig -Json $good
    Reset-Fake; $script:Fake.DanteIndex = 5
    $same = Throws { Resolve-HealAdapters -Config $cfg } '*Dante adapter*'
    Reset-Fake; $script:Fake.DanteName = 'Other'
    $r = Resolve-HealAdapters -Config $cfg
    $missing = $r.Lan.ifIndex -eq 5 -and $null -eq $r.Dante
    Reset-Fake; $script:Fake.ExtraLan = $true
    $two = Throws { Resolve-HealAdapters -Config $cfg } "*2 adapters named 'LAN'*"
    Reset-Fake; $script:Fake.LanName = 'Gone'
    $nolan = Throws { Resolve-HealAdapters -Config $cfg } "*0 adapters named 'LAN'*"
    $same -and $missing -and $two -and $nolan
}

# --- each repair step: needed and not needed
$cfgGood = Read-HealConfig -Json $good
$cfgReverse = Read-HealConfig -Json $reverse
function Step {
    param([string]$A, $Cfg = $cfgGood)
    Invoke-RepairStep -Step ([pscustomobject]@{ Action = $A; Target = 'LAN' }) -Config $Cfg
}
Check 'Enable: a disabled adapter is enabled, an enabled one left alone' {
    Reset-Fake; $script:Fake.Status = 'Disabled'
    $a = Step 'Enable'
    $after = $script:Fake.Status
    Reset-Fake; $b = Step 'Enable'
    $a.Changed -and $after -eq 'Up' -and -not $b.Changed -and @(Changes).Count -eq 0
}
Check 'Dhcp: a static LAN address is never turned into DHCP (#592)' {
    # resolume-pp: 10.77.8.201/23, PrefixOrigin Manual, DHCP Disabled.
    Reset-Fake; $script:Fake.Dhcp = 'Disabled'; $script:Fake.Addresses = @('10.77.8.201'); $script:Fake.Origin = 'Manual'
    $a = Step 'Dhcp'
    $kept = $script:Fake.Dhcp
    # A static setting with no usable address (none, or only APIPA) is
    # broken: DHCP on, as before.
    Reset-Fake; $script:Fake.Dhcp = 'Disabled'; $script:Fake.Addresses = @('169.254.3.4'); $script:Fake.Origin = 'WellKnown'
    $b = Step 'Dhcp'
    -not $a.Changed -and $kept -eq 'Disabled' -and $a.Text -match 'static' -and
    $b.Changed -and $script:Fake.Dhcp -eq 'Enabled'
}
Check 'Dhcp: a static address kept in the persistent store is kept while the cable is out (#592)' {
    # Disconnected: the active store lists nothing, the persistent store
    # still holds the static configuration.
    Reset-Fake; $script:Fake.Status = 'Disconnected'; $script:Fake.Dhcp = 'Disabled'
    $script:Fake.Addresses = @(); $script:Fake.Persistent = @('10.77.8.201')
    $a = Step 'Dhcp'
    $kept = $script:Fake.Dhcp
    # Nothing in either store: a broken static setting, DHCP on as before.
    Reset-Fake; $script:Fake.Dhcp = 'Disabled'; $script:Fake.Addresses = @(); $script:Fake.Persistent = @()
    $b = Step 'Dhcp'
    -not $a.Changed -and $kept -eq 'Disabled' -and $a.Text -match '10\.77\.8\.201' -and
    $b.Changed -and $script:Fake.Dhcp -eq 'Enabled'
}
Check 'VlanId, lanVlanId 0: 70 is set to 0; empty and 0 are left alone' {
    Reset-Fake; $script:Fake.Vlan = '70'
    $a = Step 'VlanId'; $after = $script:Fake.Vlan
    Reset-Fake; $b = Step 'VlanId'
    Reset-Fake; $script:Fake.Vlan = '0'; $c = Step 'VlanId'
    $a.Changed -and $after -eq '0' -and -not $b.Changed -and -not $c.Changed -and @(Changes).Count -eq 0
}
Check 'VlanId, lanVlanId 123: 123 is left alone, never set to 0' {
    Reset-Fake; $script:Fake.Vlan = '123'
    $a = Step 'VlanId' $cfgReverse
    -not $a.Changed -and $script:Fake.Vlan -eq '123' -and @(Changes).Count -eq 0
}
Check 'VlanId, lanVlanId 123: empty, 0 and 70 are set to 123' {
    $ok = foreach ($v in '', '0', '70') {
        Reset-Fake; $script:Fake.Vlan = $v
        $r = Step 'VlanId' $cfgReverse
        $r.Changed -and $script:Fake.Vlan -eq '123' -and (@(Changes) -join ';') -eq 'Set-NetAdapterAdvancedProperty LAN'
    }
    @($ok | Where-Object { -not $_ }).Count -eq 0
}
Check 'VlanId, no VLAN property, lanVlanId 0: nothing to set, nothing changed' {
    Reset-Fake; $script:Fake.VlanProp = $false
    $a = Step 'VlanId'
    -not $a.Changed -and $a.Text -like "*no 'VLAN ID' property*" -and @(Changes).Count -eq 0
}
Check 'VlanId, no VLAN property, lanVlanId 0, the adapter reads 70: the mismatch is logged, nothing changed' {
    Reset-Fake; $script:Fake.VlanProp = $false; $script:Fake.AdapterVlan = '70'
    $a = Step 'VlanId'
    -not $a.Changed -and $a.Text -like "WARN VLAN mismatch*reads '70'*expects 0*not changed*" -and @(Changes).Count -eq 0
}
Check 'VlanId, no VLAN property, lanVlanId 123: the mismatch read is logged, nothing guessed' {
    Reset-Fake; $script:Fake.VlanProp = $false; $script:Fake.AdapterVlan = '0'
    $a = Step 'VlanId' $cfgReverse
    Reset-Fake; $script:Fake.VlanProp = $false; $script:Fake.AdapterVlan = ''
    $b = Step 'VlanId' $cfgReverse
    Reset-Fake; $script:Fake.VlanProp = $false; $script:Fake.AdapterVlan = '123'
    $c = Step 'VlanId' $cfgReverse
    -not $a.Changed -and $a.Text -like "*VLAN mismatch*reads '0'*expects 123*not changed*" -and
    -not $b.Changed -and $b.Text -like "*VLAN mismatch*reads ''*expects 123*" -and
    -not $c.Changed -and $c.Text -notlike '*mismatch*' -and $c.Text -like "*VLAN 123*" -and @(Changes).Count -eq 0
}
Check 'BindIPv4: an unbound IPv4 is bound, a bound one left alone' {
    Reset-Fake; $script:Fake.Bound = $false
    $a = Step 'BindIPv4'; $after = $script:Fake.Bound
    Reset-Fake; $b = Step 'BindIPv4'
    $a.Changed -and $after -and -not $b.Changed -and @(Changes).Count -eq 0
}
Check 'Dhcp: no IPv4 interface after the wait is an error' {
    Reset-Fake; $script:Fake.NoIpIf = $true
    Throws { Step 'Dhcp' } "*no IPv4 interface on 'LAN'*"
}
Check 'Dhcp: a static interface gets DHCP, a DHCP one left alone' {
    Reset-Fake; $script:Fake.Dhcp = 'Disabled'
    $a = Step 'Dhcp'; $after = $script:Fake.Dhcp
    Reset-Fake; $b = Step 'Dhcp'
    $a.Changed -and $after -eq 'Enabled' -and -not $b.Changed -and @(Changes).Count -eq 0
}

Check 'Renew: renews the DHCP lease of the LAN adapter, by its interface index' {
    Reset-Fake
    $r = Step 'Renew'
    $r.Changed -and ($script:Fake.Calls -contains 'Get-CimInstance Win32_NetworkAdapterConfiguration InterfaceIndex = 5') -and
    ($script:Fake.Calls -contains 'Invoke-CimMethod RenewDHCPLease InterfaceIndex = 5') -and
    @(Cycles).Count -eq 0
}
Check 'Renew: a failed renew is an error naming its code' {
    Reset-Fake; $script:Fake.RenewRc = 83
    Throws { Step 'Renew' } '*RenewDHCPLease returned 83*'
}

# --- log rotation
Check 'the log rotates at 1 MB' {
    (Test-LogNeedsRotation -Size 1MB -Max 1MB) -and -not (Test-LogNeedsRotation -Size (1MB - 1) -Max 1MB)
}
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("lan-selfheal-test-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $tmp | Out-Null
function NewRun {
    param([string]$Name, [string]$Config, [string]$State)
    $d = Join-Path $tmp $Name
    New-Item -ItemType Directory -Path $d | Out-Null
    if ($Config) { Set-Content -Path (Join-Path $d 'lan-selfheal.json') -Value $Config }
    if ($State) { Set-Content -Path (Join-Path $d 'lan-selfheal.state.json') -Value $State }
    $d
}
function LogOf { param([string]$D) Get-Content (Join-Path $D 'lan-selfheal.log') -Raw }
function StateOf { param([string]$D) Get-Content (Join-Path $D 'lan-selfheal.state.json') -Raw | ConvertFrom-Json }
try {
    Check 'a full log moves to .1 and a new one starts' {
        $log = Join-Path $tmp 'rot.log'
        [System.IO.File]::WriteAllBytes($log, (New-Object byte[] (1MB)))
        Write-HealLog -Path $log -Message 'after rotation'
        (Test-Path "$log.1") -and (Get-Item "$log.1").Length -eq 1MB -and
        (Get-Content $log -Raw) -match 'after rotation' -and (Get-Item $log).Length -lt 1KB
    }

    # --- the removed emergency path (#239, 0.6.111): legacy keys and cleanup
    $legacyCfg = $good.Replace('"lanVlanId":0', '"lanVlanId":0,"emergencySource":"192.0.2.9","emergencyPort":22,"danteBlockRule":"Dante70: block TCP Inbound"')
    Check 'a config with the emergency keys is accepted; they are listed as ignored' {
        $c = Read-HealConfig -Json $legacyCfg
        (@($c.IgnoredKeys) -join ',') -eq 'emergencySource,emergencyPort,danteBlockRule' -and
        $c.LegacyBlockRule -eq 'Dante70: block TCP Inbound'
    }
    Check 'the emergency keys are not validated any more (a bad value is still accepted)' {
        $c = Read-HealConfig -Json $good.Replace('"lanVlanId":0', '"lanVlanId":0,"emergencySource":"nope","emergencyPort":"x"')
        @($c.IgnoredKeys).Count -eq 2 -and $null -eq $c.LegacyBlockRule
    }
    Check 'a config without them ignores nothing' {
        @((Read-HealConfig -Json $good).IgnoredKeys).Count -eq 0
    }
    Check 'a run with the keys logs them as ignored and still checks the LAN' {
        Reset-Fake
        $d = NewRun 'legacykeys' $legacyCfg
        $rc = Invoke-Check -Dir $d
        $l = LogOf $d
        $rc -eq 0 -and $l -match "config: 'emergencySource', 'emergencyPort', 'danteBlockRule' ignored" -and
        $l -match 'gateway ok' -and @(FwCalls).Count -eq 0
    }
    Check 'a dstack155 rule left disabled (state file) is enabled first, then the emergency rules removed' {
        Reset-Fake; Legacy
        $d = NewRun 'legacystate' $good '{"failures":0,"emergencyRule":"{blk}"}'
        $rc = Invoke-Check -Dir $d
        $fw = @(FwCalls)
        $rc -eq 0 -and (FwState) -eq '{blk}=True' -and
        $fw[0] -eq 'Enable-NetFirewallRule {blk}' -and
        ($fw -contains 'Remove-NetFirewallRule dstack-emergency-block-others') -and
        ($fw -contains 'Remove-NetFirewallRule dstack-emergency-block-source-ports') -and
        -not ((StateOf $d).PSObject.Properties.Name -contains 'emergencyRule') -and
        (LogOf $d) -match "enabled 'Dante70: block TCP Inbound' again"
    }
    Check 'the rule is also found by the config danteBlockRule name with no state entry' {
        Reset-Fake; Legacy
        $d = NewRun 'legacyname' $legacyCfg
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and (FwState) -eq '{blk}=True'
    }
    Check 'the cleanup runs with the LAN down too (the rule never stays disabled)' {
        Reset-Fake; Legacy; $script:Fake.PingOk = $false
        $d = NewRun 'legacydown' $good '{"failures":0,"emergencyRule":"{blk}"}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and (FwState) -eq '{blk}=True' -and (LogOf $d) -match 'LAN down 1/3'
    }
    Check 'emergency rules with no record of the disabled rule are still removed' {
        Reset-Fake; Legacy; $script:Fake.Fw[0].Enabled = 'True'
        $d = NewRun 'legacyrules' $good
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and (FwState) -eq '{blk}=True' -and -not (@(FwCalls) -contains 'Enable-NetFirewallRule {blk}')
    }
    Check 'a rule that does not come back on: emergency rules kept, the id kept, exit 1' {
        Reset-Fake; Legacy; $script:Fake.FwStuck = '{blk}'
        $d = NewRun 'legacystuck' $good '{"failures":0,"emergencyRule":"{blk}"}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 1 -and @($script:Fake.Fw).Count -eq 3 -and -not (@(FwCalls) -match '^Remove-') -and
        (StateOf $d).emergencyRule -eq '{blk}' -and (LogOf $d) -match 'ERROR legacy emergency path' -and
        (LogOf $d) -match 'gateway ok'
    }
    Check 'a recorded rule that is gone is forgotten with a WARN, the emergency rules removed' {
        Reset-Fake; Legacy; $script:Fake.Fw.RemoveAt(0)
        $d = NewRun 'legacygone' $good '{"failures":0,"emergencyRule":"{blk}"}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and @($script:Fake.Fw).Count -eq 0 -and (LogOf $d) -match "WARN legacy emergency path: rule '\{blk\}'" -and
        -not ((StateOf $d).PSObject.Properties.Name -contains 'emergencyRule')
    }
    Check 'nothing left over: no firewall change at all' {
        Reset-Fake; Add-FakeRule '{blk}' 'Dante70: block TCP Inbound' 'True'
        $d = NewRun 'legacynone' $legacyCfg
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and @($script:Fake.Calls | Where-Object { $_ -match '^(Enable|Remove)-NetFirewallRule' }).Count -eq 0
    }
    Check 'a broad rule disabled with no emergency rule on is not enabled by the config name' {
        Reset-Fake; Add-FakeRule '{blk}' 'Dante70: block TCP Inbound' 'False'
        $d = NewRun 'legacyunrelated' $legacyCfg
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and (FwState) -eq '{blk}=False' -and @(FwCalls).Count -eq 0
    }
    Check 'an Enable that throws: ERROR, emergency rules kept, exit 1, the LAN still checked' {
        Reset-Fake; Legacy; $script:Fake.FwThrow = 'Enable'
        $d = NewRun 'legacythrow' $good '{"failures":0,"emergencyRule":"{blk}"}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 1 -and @($script:Fake.Fw).Count -eq 3 -and (LogOf $d) -match "ERROR legacy emergency path: 'Dante70: block TCP Inbound' not enabled again" -and
        (LogOf $d) -match 'gateway ok'
    }
    Check 'a firewall read that throws never stops the LAN repair' {
        Reset-Fake; $script:Fake.FwThrow = 'Get'; $script:Fake.Status = 'Disabled'; $script:Fake.Addresses = @()
        $d = NewRun 'legacyget' $good '{"failures":2,"emergencyRule":"{blk}"}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 1 -and (@(Changes) -contains 'Enable-NetAdapter LAN') -and (LogOf $d) -match 'ERROR legacy emergency path: fake CIM failure' -and
        (StateOf $d).emergencyRule -eq '{blk}'
    }
    Check 'the ignored-keys line (also written at install) names each key' {
        Reset-Fake
        $d = NewRun 'legacyignored' $null
        Write-IgnoredKeys -Config (Read-HealConfig -Json $legacyCfg) -Log (Join-Path $d 'lan-selfheal.log')
        Write-IgnoredKeys -Config (Read-HealConfig -Json $good) -Log (Join-Path $d 'lan-selfheal.log')
        @((LogOf $d) -split "`n" | Where-Object { $_ -match 'ignored' }).Count -eq 1 -and
        (LogOf $d) -match "'emergencySource', 'emergencyPort', 'danteBlockRule' ignored"
    }
    Check 'uninstall enables a left-disabled rule and removes the emergency rules' {
        Reset-Fake; Legacy
        $d = NewRun 'legacyuninstall' $legacyCfg '{"failures":0,"emergencyRule":"{blk}"}'
        $out = Uninstall-SelfHeal -Dir $d
        (FwState) -eq '{blk}=True' -and "$out" -match 'removed' -and
        -not ((StateOf $d).PSObject.Properties.Name -contains 'emergencyRule')
    }
    Check 'uninstall refuses when the rule does not come back on' {
        Reset-Fake; Legacy; $script:Fake.FwStuck = '{blk}'
        $d = NewRun 'legacyuninstallstuck' $good '{"failures":0,"emergencyRule":"{blk}"}'
        (Throws { Uninstall-SelfHeal -Dir $d } '*uninstall refused*') -and @($script:Fake.Fw).Count -eq 3
    }

    # --- the run path
    Check 'no config: nothing done, exit 0' {
        Reset-Fake
        $d = NewRun 'noconf'
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and -not (Test-Path (Join-Path $d 'lan-selfheal.state.json')) -and
        (LogOf $d) -match 'config missing' -and $script:Fake.Calls.Count -eq 0
    }
    Check 'a broken config: nothing done, exit 1' {
        Reset-Fake
        $d = NewRun 'badconf' '{"lanAdapter":"LAN"}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 1 -and (LogOf $d) -match 'ERROR' -and $script:Fake.Calls.Count -eq 0
    }
    Check 'a healthy leg logs "gateway ok" and resets the count' {
        Reset-Fake
        $d = NewRun 'up' $good.Replace('192.0.2.1', '127.0.0.1') '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and (StateOf $d).failures -eq 0 -and (LogOf $d) -match 'gateway ok \(down count 2 reset\)' -and
        @(Changes).Count -eq 0
    }
    Check 'a config without lanVlanId: nothing done, exit 1, the log names the key' {
        Reset-Fake
        $d = NewRun 'novlan' '{"lanAdapter":"LAN","gateway":"192.0.2.1","danteAdapter":"Dante70"}' '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 1 -and (LogOf $d) -match "ERROR config: 'lanVlanId' is missing" -and @(Changes).Count -eq 0
    }
    Check 'the reverse layout (LAN on VLAN 123): the repair keeps VLAN 123 and never touches the Dante adapter' {
        Reset-Fake
        $script:Fake.LanDesc = $virtualDesc; $script:Fake.Vlan = '123'; $script:Fake.Addresses = @()
        $d = NewRun 'reverse' $reverse '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $ch = @(Changes)
        $rc -eq 0 -and $script:Fake.Vlan -eq '123' -and
        ($ch -join ';') -eq 'Invoke-CimMethod RenewDHCPLease InterfaceIndex = 5' -and @(DanteCalls).Count -eq 0
    }
    Check 'layout B (a Realtek Virtual Adapter as the LAN): the repair never disables, enables or restarts it' {
        Reset-Fake
        $script:Fake.LanDesc = $virtualDesc; $script:Fake.Vlan = ''; $script:Fake.Bound = $false
        $script:Fake.Dhcp = 'Disabled'; $script:Fake.Addresses = @()
        $d = NewRun 'layoutb' $reverse '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $ch = @(Changes)
        $text = LogOf $d
        # Exit 1: the repair wrote the VLAN ID to a virtual adapter (its WARN, tested below).
        $rc -eq 1 -and @(Cycles).Count -eq 0 -and
        ($ch -join ';') -eq ('Set-NetAdapterAdvancedProperty LAN;Enable-NetAdapterBinding LAN;' +
            'Set-NetIPInterface LAN;Invoke-CimMethod RenewDHCPLease InterfaceIndex = 5') -and
        $script:Fake.NoRestart -eq $true -and $script:Fake.Vlan -eq '123' -and @(DanteCalls).Count -eq 0 -and
        $text -match "Restart: skipped, the LAN adapter is a virtual VLAN adapter \('Realtek Virtual Adapter #2'\)" -and
        $text -match 'Renew: renewed the DHCP lease' -and -not (StateOf $d).lastRestart
    }
    Check 'layout B, a VLAN ID written to the virtual adapter: a WARN that it applies only at a re-initialization, exit 1' {
        Reset-Fake
        $script:Fake.LanDesc = $virtualDesc; $script:Fake.Vlan = '70'; $script:Fake.Addresses = @()
        $d = NewRun 'layoutbvlan' $reverse '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 1 -and @(Cycles).Count -eq 0 -and $script:Fake.Vlan -eq '123' -and
        (LogOf $d) -match 'WARN the VLAN ID was written to a virtual VLAN adapter.*reboot'
    }
    Check 'an unreadable LAN adapter description: repaired like a virtual adapter, never cycled, a WARN' {
        Reset-Fake
        $script:Fake.LanDesc = ''; $script:Fake.Addresses = @()
        $d = NewRun 'nodesc' $good '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and @(Cycles).Count -eq 0 -and
        (@(Changes) -join ';') -eq 'Invoke-CimMethod RenewDHCPLease InterfaceIndex = 5' -and
        (LogOf $d) -match "WARN the LAN adapter's description is unreadable"
    }
    Check 'layout B, the virtual LAN adapter disabled: never enabled, a WARN, the other steps run, exit 1' {
        Reset-Fake
        $script:Fake.LanDesc = $virtualDesc; $script:Fake.Status = 'Disabled'; $script:Fake.Vlan = '123'; $script:Fake.Addresses = @()
        $d = NewRun 'layoutbdis' $reverse '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 1 -and @(Cycles).Count -eq 0 -and $script:Fake.Status -eq 'Disabled' -and
        (LogOf $d) -match 'WARN the LAN adapter is Disabled and is a virtual VLAN adapter: not enabled' -and
        (@(Changes) -contains 'Invoke-CimMethod RenewDHCPLease InterfaceIndex = 5')
    }
    Check 'layout B in a router outage: no restart ever, the renew runs each repair' {
        Reset-Fake; $script:Fake.LanDesc = $virtualDesc; $script:Fake.Vlan = '123'; $script:Fake.PingOk = $false
        $d = NewRun 'layoutbout' $reverse '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and @(Cycles).Count -eq 0 -and (@(Changes) -join ';') -eq 'Invoke-CimMethod RenewDHCPLease InterfaceIndex = 5'
    }
    Check 'the reverse layout with the LAN VLAN cleared: the repair sets 123 back' {
        Reset-Fake
        $script:Fake.Vlan = ''; $script:Fake.Addresses = @()
        $d = NewRun 'reverse0' $reverse '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and $script:Fake.Vlan -eq '123' -and (@(Changes) -contains 'Set-NetAdapterAdvancedProperty LAN') -and
        (LogOf $d) -match "VlanId: set RegVlanID from '' to 123" -and @(DanteCalls).Count -eq 0
    }
    Check 'a gateway that does not answer counts 1/3 and changes nothing' {
        Reset-Fake; $script:Fake.PingOk = $false
        $d = NewRun 'down' $good
        $rc = Invoke-Check -Dir $d
        $text = LogOf $d
        $rc -eq 0 -and (StateOf $d).failures -eq 1 -and $text -match 'LAN down 1/3 min: the gateway does not answer' -and
        $text -notmatch 'repair' -and @(Changes).Count -eq 0
    }
    Check 'the third failed minute repairs the LAN adapter in order and never the Dante adapter' {
        Reset-Fake
        $script:Fake.Status = 'Disabled'; $script:Fake.Vlan = '70'; $script:Fake.Bound = $false
        $script:Fake.Dhcp = 'Disabled'; $script:Fake.Addresses = @()
        $d = NewRun 'heal' $good '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $ch = @(Changes)
        $rc -eq 0 -and ($ch -join ';') -eq ('Enable-NetAdapter LAN;Set-NetAdapterAdvancedProperty LAN;' +
            'Enable-NetAdapterBinding LAN;Set-NetIPInterface LAN;Restart-NetAdapter LAN') -and
        @(DanteCalls).Count -eq 0 -and (StateOf $d).failures -eq 0 -and (StateOf $d).lastRestart -and
        (LogOf $d) -match "repairing LAN adapter 'LAN' \(Dante adapter 'Dante70' untouched\)"
    }
    Check 'a static PC whose gateway is silent keeps its address and is never restarted (#592)' {
        Reset-Fake; $script:Fake.PingOk = $false
        $script:Fake.Dhcp = 'Disabled'; $script:Fake.Addresses = @('10.77.8.201'); $script:Fake.Origin = 'Manual'
        $d = NewRun 'static' $good '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $text = LogOf $d
        $rc -eq 0 -and @(Changes).Count -eq 0 -and $script:Fake.Dhcp -eq 'Disabled' -and
        $text -match 'Dhcp: .*static' -and $text -match 'Restart: skipped, adapter healthy' -and
        -not (StateOf $d).lastRestart
    }
    Check 'layout B: a static virtual LAN adapter with a silent gateway is neither turned to DHCP nor renewed (#592)' {
        Reset-Fake; $script:Fake.PingOk = $false; $script:Fake.LanDesc = 'Realtek Virtual Adapter'
        $script:Fake.Dhcp = 'Disabled'; $script:Fake.Addresses = @('10.77.8.201'); $script:Fake.Origin = 'Manual'
        $d = NewRun 'staticvirt' $good '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $text = LogOf $d
        $rc -eq 0 -and @(Changes).Count -eq 0 -and $script:Fake.Dhcp -eq 'Disabled' -and
        $text -match 'Renew: skipped, DHCP is off' -and $text -notmatch 'ERROR'
    }
    Check 'a static address of another origin than Manual is kept too; a lease is not static (#592)' {
        Reset-Fake; $script:Fake.Dhcp = 'Disabled'; $script:Fake.Addresses = @('10.77.8.201'); $script:Fake.Origin = 'Other'
        $a = Step 'Dhcp'
        Reset-Fake; $script:Fake.Dhcp = 'Disabled'; $script:Fake.Addresses = @('10.77.8.201'); $script:Fake.Origin = 'Dhcp'
        $b = Step 'Dhcp'
        -not $a.Changed -and $b.Changed -and $script:Fake.Dhcp -eq 'Enabled'
    }
    Check 'a healthy adapter in a router outage is not restarted again within the gap' {
        Reset-Fake; $script:Fake.PingOk = $false
        $recent = [datetime]::UtcNow.AddMinutes(-3).ToString('o')
        $d = NewRun 'outage' $good ('{"failures":2,"lastRestart":"' + $recent + '"}')
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and @(Changes).Count -eq 0 -and (LogOf $d) -match 'Restart: skipped, adapter healthy' -and
        (StateOf $d).lastRestart -eq $recent
    }
    Check 'a failed step does not stop the rest, the run exits 1' {
        Reset-Fake
        $script:Fake.Vlan = '70'; $script:Fake.Bound = $false; $script:Fake.FailStep = 'Set-NetAdapterAdvancedProperty'
        $script:Fake.PingOk = $false
        $d = NewRun 'stepfail' $good '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $ch = @(Changes)
        $rc -eq 1 -and ($ch -contains 'Enable-NetAdapterBinding LAN') -and ($ch -contains 'Restart-NetAdapter LAN') -and
        (LogOf $d) -match 'VlanId: ERROR fake failure' -and @(DanteCalls).Count -eq 0
    }
    Check 'the state file round-trips through Save and Read' {
        $f = Join-Path $tmp 'rt.json'
        $t = [datetime]::UtcNow
        Save-HealState -Path $f -Failures 2 -LastRestart $t
        $s = Read-HealState -Json (Get-Content $f -Raw)
        $s.Failures -eq 2 -and $s.LastRestart -eq $t
    }
    Check 'a corrupt state file is logged and counts from zero' {
        Reset-Fake; $script:Fake.PingOk = $false
        $d = NewRun 'corrupt' $good '{not json'
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and (LogOf $d) -match 'state file unreadable' -and (StateOf $d).failures -eq 1
    }
    Check 'a state file of NUL bytes (a crash mid-write) is logged and counts from zero' {
        Reset-Fake; $script:Fake.PingOk = $false
        $d = NewRun 'nulstate' $good
        [System.IO.File]::WriteAllBytes((Join-Path $d 'lan-selfheal.state.json'), (New-Object byte[] 24))
        $rc = Invoke-Check -Dir $d
        $rc -eq 0 -and (LogOf $d) -match 'state file unreadable, counting from 0' -and (StateOf $d).failures -eq 1
    }
    Check 'the state is written whole through a temporary file: an old file is replaced, no temporary left' {
        $d = NewRun 'atomic' $good
        $f = Join-Path $d 'lan-selfheal.state.json'
        [System.IO.File]::WriteAllBytes($f, (New-Object byte[] 400))
        # A temporary file a crash left behind is overwritten and swapped in.
        [System.IO.File]::WriteAllBytes("$f.tmp", (New-Object byte[] 50))
        Save-HealState -Path $f -Failures 1 -LastRestart $null
        $bytes = [System.IO.File]::ReadAllBytes($f)
        $s = Read-HealState -Json (Get-Content $f -Raw)
        $s.Failures -eq 1 -and @($bytes | Where-Object { $_ -eq 0 }).Count -eq 0 -and
        @(Get-ChildItem -LiteralPath $d -Filter '*.tmp').Count -eq 0
    }
    Check 'a missing Dante adapter is a warning: the LAN is still repaired, by name' {
        Reset-Fake; $script:Fake.DanteName = 'Other'; $script:Fake.Status = 'Disabled'; $script:Fake.Addresses = @()
        $d = NewRun 'nodante' $good '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $ch = @(Changes)
        $rc -eq 0 -and ($ch -contains 'Enable-NetAdapter LAN') -and (LogOf $d) -match "WARN no adapter named 'Dante70'"
    }
    Check 'the Dante adapter on the same interface: no repair at all, exit 1' {
        Reset-Fake
        $script:Fake.DanteIndex = 5; $script:Fake.Status = 'Disabled'
        $d = NewRun 'same' $good '{"failures":2}'
        $rc = Invoke-Check -Dir $d
        $rc -eq 1 -and @(Changes).Count -eq 0 -and (LogOf $d) -match 'ERROR refused'
    }

    # --- the loop (#312): a quick .NET check a minute, the full check only on a fault
    Check 'the quick check: healthy only with one interface, up, a usable address, the route from it, an answer' {
        (Get-QuickFault -Count 1 -Up $true -Addresses @('10.0.0.20') -RouteSource '10.0.0.20' -PingOk $true) -eq '' -and
        (Get-QuickFault -Count 0 -Up $false -Addresses @() -RouteSource '' -PingOk $false) -like '0 interfaces*' -and
        (Get-QuickFault -Count 2 -Up $true -Addresses @('10.0.0.20') -RouteSource '10.0.0.20' -PingOk $true) -like '2 interfaces*' -and
        (Get-QuickFault -Count 1 -Up $false -Addresses @('10.0.0.20') -RouteSource '10.0.0.20' -PingOk $true) -like '*not up*' -and
        (Get-QuickFault -Count 1 -Up $true -Addresses @('169.254.3.4') -RouteSource '169.254.3.4' -PingOk $true) -like '*no usable IPv4*' -and
        (Get-QuickFault -Count 1 -Up $true -Addresses @() -RouteSource '' -PingOk $true) -like '*no usable IPv4*' -and
        (Get-QuickFault -Count 1 -Up $true -Addresses @('10.0.0.20') -RouteSource '10.70.0.5' -PingOk $true) -like "*route*not on the LAN*'10.70.0.5'*" -and
        (Get-QuickFault -Count 1 -Up $true -Addresses @('10.0.0.20') -RouteSource '' -PingOk $true) -like '*route*not on the LAN*' -and
        (Get-QuickFault -Count 1 -Up $true -Addresses @('10.0.0.20') -RouteSource '10.0.0.20' -PingOk $false) -like '*does not answer*'
    }
    Check 'the real .NET readers: loopback is one interface, up, 127.0.0.1, and the route to it starts there' {
        $nic = [System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces() |
            Where-Object { $_.NetworkInterfaceType -eq 'Loopback' } | Select-Object -First 1
        Reset-Fake
        $q = & $realReadQuickLan -Name $nic.Name
        $none = & $realReadQuickLan -Name 'no adapter is called this 312'
        $q.Count -eq 1 -and $q.Up -and (@($q.Addresses) -contains '127.0.0.1') -and
        (& $realRouteSource -Gateway '127.0.0.1') -eq '127.0.0.1' -and $none.Count -eq 0 -and -not $none.Up -and
        @(CimReads).Count -eq 0   # the real readers call no NetAdapter/NetTCPIP cmdlet (the fakes record any)
    }
    Check 'the loop priority is BelowNormal' {
        $p = [pscustomobject]@{ Id = 42; PriorityClass = 'Normal' }
        Set-LoopPriority -Process $p
        [string]$p.PriorityClass -eq 'BelowNormal'
    }
    Check 'the loop sets BelowNormal, logs its start and runs its iterations' {
        Reset-Fake
        $d = NewRun 'loopstart' $good
        $p = [pscustomobject]@{ Id = 42; PriorityClass = 'Normal' }
        Invoke-Loop -Dir $d -MaxIterations 2 -IntervalSeconds 0 -Process $p
        $l = LogOf $d
        [string]$p.PriorityClass -eq 'BelowNormal' -and $l -match 'loop started: pid 42, priority BelowNormal' -and
        @(($l -split "`n") | Where-Object { $_ -match 'gateway ok' }).Count -eq 2
    }
    Check 'the first loop minute is the full check (legacy cleanup, CIM); a clean one makes the next minutes quick' {
        Reset-Fake; Legacy
        $d = NewRun 'loopfirst' $good '{"failures":0,"emergencyRule":"{blk}"}'
        $loop = New-LoopState
        $rc = Invoke-LoopIteration -Dir $d -Loop $loop
        $full = @(CimReads).Count
        $rc -eq 0 -and $full -gt 0 -and (FwState) -eq '{blk}=True' -and -not $loop.NeedFull
    }
    Check 'a healthy loop minute: "gateway ok", no CIM or WMI read, no change, the state file untouched' {
        Reset-Fake
        $d = NewRun 'loopquick' $good '{"failures":0}'
        $before = Get-Content (Join-Path $d 'lan-selfheal.state.json') -Raw
        $loop = New-LoopState; $loop.NeedFull = $false
        $rc = Invoke-LoopIteration -Dir $d -Loop $loop
        $rc -eq 0 -and @(CimReads).Count -eq 0 -and @(Changes).Count -eq 0 -and
        ($script:Fake.Calls -contains 'Read-QuickLan LAN') -and ($script:Fake.Calls -contains 'Test-Gateway 192.0.2.1') -and
        (LogOf $d) -match 'gateway ok' -and (Get-Content (Join-Path $d 'lan-selfheal.state.json') -Raw) -eq $before -and
        -not $loop.NeedFull
    }
    Check 'the quick check never pings over another leg (the route starts elsewhere)' {
        Reset-Fake; $script:Fake.RouteSource = '10.70.0.5'
        $d = NewRun 'loopother' $good
        $loop = New-LoopState; $loop.NeedFull = $false
        [void](Invoke-LoopIteration -Dir $d -Loop $loop)
        # one ping: the full check's (its fake route is on the LAN), none from the quick check
        @($script:Fake.Calls | Where-Object { $_ -like 'Test-Gateway*' }).Count -eq 1 -and
        (LogOf $d) -match "quick check: the route to the gateway is not on the LAN adapter \(source address '10.70.0.5'\); full check"
    }
    Check 'the gateway down 3 minutes in the loop: the full check counts 1/3, 2/3, then repairs without a restart of a healthy adapter, never the Dante adapter' {
        Reset-Fake; $script:Fake.PingOk = $false
        $d = NewRun 'loopdown' $good '{"failures":0}'
        $loop = New-LoopState; $loop.NeedFull = $false
        $rcs = foreach ($i in 1..3) { Invoke-LoopIteration -Dir $d -Loop $loop }
        $l = LogOf $d
        (@($rcs) -join ',') -eq '0,0,0' -and $l -match 'quick check: the gateway does not answer; full check' -and
        $l -match 'LAN down 1/3 min' -and $l -match 'LAN down 2/3 min' -and $l -match "repairing LAN adapter 'LAN'" -and
        @(Changes).Count -eq 0 -and $l -match 'Restart: skipped, adapter healthy' -and @(DanteCalls).Count -eq 0 -and
        (StateOf $d).failures -eq 0 -and $loop.NeedFull -eq $false
    }
    Check 'a disabled LAN adapter in the loop: 3 failed minutes, then enabled by the repair' {
        Reset-Fake; $script:Fake.Status = 'Disabled'; $script:Fake.Addresses = @()
        $d = NewRun 'loopdisabled' $good
        $loop = New-LoopState; $loop.NeedFull = $false
        foreach ($i in 1..3) { [void](Invoke-LoopIteration -Dir $d -Loop $loop) }
        (@(Changes) -contains 'Enable-NetAdapter LAN') -and (LogOf $d) -match 'quick check: 0 interfaces named as the LAN adapter'
    }
    Check 'after a failed minute the healthy minute is a full check, which resets the count; then quick again' {
        Reset-Fake; $script:Fake.PingOk = $false
        $d = NewRun 'loopreset' $good
        $loop = New-LoopState; $loop.NeedFull = $false
        [void](Invoke-LoopIteration -Dir $d -Loop $loop)
        $afterFail = $loop.NeedFull
        $script:Fake.PingOk = $true
        [void](Invoke-LoopIteration -Dir $d -Loop $loop)
        $reset = (LogOf $d) -match 'gateway ok \(down count 1 reset\)'
        $script:Fake.Calls.Clear()
        [void](Invoke-LoopIteration -Dir $d -Loop $loop)
        $afterFail -and $reset -and -not $loop.NeedFull -and @(CimReads).Count -eq 0 -and (StateOf $d).failures -eq 0
    }
    Check 'a full check that exits 1 keeps the loop on full checks' {
        Reset-Fake; $script:Fake.DanteIndex = 5
        $d = NewRun 'loopbad' $good
        $loop = New-LoopState
        $rc = Invoke-LoopIteration -Dir $d -Loop $loop
        $rc -eq 1 -and $loop.NeedFull
    }
    Check 'no config in the loop: the full check logs it, nothing is touched' {
        Reset-Fake
        $d = NewRun 'loopnoconf'
        $loop = New-LoopState; $loop.NeedFull = $false
        $rc = Invoke-LoopIteration -Dir $d -Loop $loop
        $rc -eq 0 -and (LogOf $d) -match 'config missing' -and (LogOf $d) -notmatch 'quick check' -and $script:Fake.Calls.Count -eq 0
    }

    # --- install (#312): the per-minute task becomes the loop task
    $exe = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $source = Join-Path $PSScriptRoot '..\lan-selfheal.ps1'
    $taskCalls = { @($script:Fake.Calls | Where-Object { $_ -match 'ScheduledTask ' }) -join ';' }
    Check 'install replaces the per-minute task: stopped, one loop task at start-up with a watchdog, started' {
        Reset-Fake
        $d = NewRun 'install' $good
        $target = Join-Path $d 'lan-selfheal.ps1'
        $script:Fake.Task = Old-Task -Exe $exe -Target $target
        $out = Install-SelfHeal -Dir $d -Source $source
        $t = $script:Fake.Task
        $intervals = @($t.Triggers | ForEach-Object { [string]$_.Repetition.Interval })
        (& $taskCalls) -eq 'Stop-ScheduledTask dstack LAN self-heal;Register-ScheduledTask dstack LAN self-heal;Start-ScheduledTask dstack LAN self-heal' -and
        $t.Actions[0].Arguments -like ('*-File "' + $target + '" -Mode loop') -and
        ($intervals -notcontains 'PT1M') -and ($intervals -contains 'PT5M') -and
        @($t.Triggers | Where-Object { $_.CimClass.CimClassName -eq 'MSFT_TaskBootTrigger' }).Count -eq 1 -and
        $t.Settings.ExecutionTimeLimit -eq 'PT0S' -and $t.Settings.Priority -eq 7 -and $t.Settings.RestartCount -gt 0 -and
        (Test-LoopTaskShape -Task $t -Execute $exe -Argument $t.Actions[0].Arguments) -eq '' -and
        (Test-Path $target) -and "$out" -match 'Mode loop' -and
        (LogOf $d) -match 'install: stopped and replacing the existing task \(triggers: every PT1M, MSFT_TaskBootTrigger\)'
    }
    Check 'install again is idempotent: the same one task, stopped and started again' {
        Reset-Fake
        $d = NewRun 'reinstall' $good
        [void](Install-SelfHeal -Dir $d -Source $source)
        $first = $script:Fake.Task
        $script:Fake.Calls.Clear()
        [void](Install-SelfHeal -Dir $d -Source $source)
        $t = $script:Fake.Task
        (& $taskCalls) -eq 'Stop-ScheduledTask dstack LAN self-heal;Register-ScheduledTask dstack LAN self-heal;Start-ScheduledTask dstack LAN self-heal' -and
        $t.Actions[0].Arguments -eq $first.Actions[0].Arguments -and @($t.Triggers).Count -eq 2
    }
    Check 'a fresh install registers and starts the task without a stop' {
        Reset-Fake
        $d = NewRun 'freshinstall' $good
        [void](Install-SelfHeal -Dir $d -Source $source)
        (& $taskCalls) -eq 'Register-ScheduledTask dstack LAN self-heal;Start-ScheduledTask dstack LAN self-heal'
    }
    Check 'the task shape check refuses the old per-minute task, a time limit and no restart' {
        $target = 'C:\x\lan-selfheal.ps1'
        $arg = '-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{0}" -Mode loop' -f $target
        $old = Old-Task -Exe $exe -Target $target
        $oldAction = (Test-LoopTaskShape -Task $old -Execute $exe -Argument $arg) -like '*not the loop*'
        $old.Actions[0].Arguments = $arg
        $perMinute = (Test-LoopTaskShape -Task $old -Execute $exe -Argument $arg) -like '*every minute*'
        $old.Triggers = @((FakeTrigger 'MSFT_TaskBootTrigger' $null), (FakeTrigger 'MSFT_TaskTimeTrigger' 'PT5M'))
        $limit = (Test-LoopTaskShape -Task $old -Execute $exe -Argument $arg) -like '*time limit*'
        $old.Settings.ExecutionTimeLimit = 'PT0S'
        $restart = (Test-LoopTaskShape -Task $old -Execute $exe -Argument $arg) -like '*restart on failure*'
        $old.Settings.RestartCount = 999
        $oldAction -and $perMinute -and $limit -and $restart -and (Test-LoopTaskShape -Task $old -Execute $exe -Argument $arg) -eq ''
    }
    Check 'install refuses a registered task of the wrong shape: disabled (the watchdog never starts it), not started' {
        Reset-Fake
        $d = NewRun 'badshape' $good
        function New-ScheduledTaskSettingsSet {
            [CmdletBinding()] param([switch]$AllowStartIfOnBatteries, [switch]$DontStopIfGoingOnBatteries, [switch]$StartWhenAvailable,
                [string]$MultipleInstances, [timespan]$ExecutionTimeLimit, [int]$RestartCount, [timespan]$RestartInterval, [int]$Priority = 7)
            [pscustomobject]@{ ExecutionTimeLimit = 'PT72H'; MultipleInstances = $MultipleInstances; Priority = $Priority; RestartCount = $RestartCount }
        }
        (Throws { Install-SelfHeal -Dir $d -Source $source } '*install check*time limit*registered but disabled*') -and
        (& $taskCalls) -eq 'Register-ScheduledTask dstack LAN self-heal;Disable-ScheduledTask dstack LAN self-heal'
    }
    Check 'uninstall stops the running loop, then removes the task' {
        Reset-Fake
        $d = NewRun 'uninstallloop' $good
        [void](Install-SelfHeal -Dir $d -Source $source)
        $script:Fake.Calls.Clear()
        [void](Uninstall-SelfHeal -Dir $d)
        $calls = @($script:Fake.Calls)
        $stop = [array]::IndexOf($calls, 'Stop-ScheduledTask dstack LAN self-heal')
        $firstRead = @(0..($calls.Count - 1) | Where-Object { $calls[$_] -like 'FwRead*' })[0]
        (& $taskCalls) -eq 'Stop-ScheduledTask dstack LAN self-heal;Unregister-ScheduledTask dstack LAN self-heal' -and
        $null -eq $script:Fake.Task -and $stop -ge 0 -and $stop -lt $firstRead   # stopped before the cleanup runs
    }
    Check 'an iteration that throws: an ERROR line, the next minute a full check, the loop goes on' {
        Reset-Fake
        $d = NewRun 'loopthrow' $good
        $script:checks = 0
        function Invoke-Check { param([string]$Dir) $script:checks++; if ($script:checks -eq 1) { throw 'fake failure' }; 0 }
        $p = [pscustomobject]@{ Id = 42; PriorityClass = 'Normal' }
        Invoke-Loop -Dir $d -MaxIterations 2 -IntervalSeconds 0 -Process $p
        # minute 1 (full) threw; minute 2 is a full check again, not a quick one
        $script:checks -eq 2 -and (LogOf $d) -match 'ERROR loop: fake failure' -and -not ($script:Fake.Calls -contains 'Read-QuickLan LAN')
    }
    Check 'a quick fault the full check finds healthy, 3 minutes in a row: one WARN, the count resets on a healthy quick minute' {
        Reset-Fake; $script:Fake.RouteSource = '10.70.0.5'
        $d = NewRun 'loopdisagree' $good
        $loop = New-LoopState; $loop.NeedFull = $false
        foreach ($i in 1..4) { [void](Invoke-LoopIteration -Dir $d -Loop $loop) }
        $warns = @((LogOf $d) -split "`n" | Where-Object { $_ -match 'WARN the quick check found a fault and the full check none, 3 minutes' }).Count
        $script:Fake.RouteSource = '10.0.0.20'
        [void](Invoke-LoopIteration -Dir $d -Loop $loop)
        $warns -eq 1 -and $loop.Disagree -eq 0
    }
    Check 'a healthy quick minute whose log write fails is still healthy (no fall-back to full checks)' {
        Reset-Fake
        $d = NewRun 'lognowrite' $good
        function Write-HealLog { param([string]$Path, [string]$Message) throw 'disk full' }
        $loop = New-LoopState; $loop.NeedFull = $false
        $rc = Invoke-LoopIteration -Dir $d -Loop $loop 2>$null
        $rc -eq 0 -and -not $loop.NeedFull -and @(CimReads).Count -eq 0
    }

    # ------------------------------------------------- the link watch (#465)
    # The runner's own uptime is unknown: every link check runs 60 s after
    # a boot unless it sets $script:FakeUptime.
    $realUptime = ${function:Get-UptimeSeconds}
    $script:FakeUptime = 60
    function Get-UptimeSeconds { $script:FakeUptime }
    function LinkRun { param([string]$Name) $d = Join-Path $tmp $Name; New-Item -ItemType Directory -Path $d | Out-Null; Join-Path $d 'lan-selfheal.log' }
    function LinkLog { param([string]$Log) if (Test-Path -LiteralPath $Log) { Get-Content -LiteralPath $Log -Raw } else { '' } }
    function Restarts { @($script:Fake.Calls | Where-Object { $_ -eq 'Restart-NetAdapter LAN' }).Count }
    Check 'the link fault: under 1 Gbps or half duplex, nothing when the speed is unread' {
        (Get-LinkFault -SpeedBps 2500000000 -FullDuplex $true) -eq '' -and
        (Get-LinkFault -SpeedBps 1000000000 -FullDuplex $true) -eq '' -and
        (Get-LinkFault -SpeedBps 999999999 -FullDuplex $true) -eq 'link at 999 Mbps' -and
        (Get-LinkFault -SpeedBps 100000000 -FullDuplex $true) -eq 'link at 100 Mbps' -and
        (Get-LinkFault -SpeedBps 100000000 -FullDuplex $false) -eq 'link at 100 Mbps, half duplex' -and
        (Get-LinkFault -SpeedBps 2500000000 -FullDuplex $false) -eq 'half duplex' -and
        (Get-LinkFault -SpeedBps 2500000000 -FullDuplex $null) -eq '' -and
        (Get-LinkFault -SpeedBps $null -FullDuplex $false) -eq ''
    }
    Check 'the link speed reads as Get-NetAdapter writes it' {
        (Format-LinkSpeed -Bps 2500000000) -eq '2.5 Gbps' -and (Format-LinkSpeed -Bps 1000000000) -eq '1 Gbps' -and
        (Format-LinkSpeed -Bps 100000000) -eq '100 Mbps' -and (Format-LinkSpeed -Bps 10000000) -eq '10 Mbps' -and
        (Format-LinkSpeed -Bps 2599999999) -eq '2.5 Gbps' -and (Format-LinkSpeed -Bps 10000000000) -eq '10 Gbps' -and
        (Format-LinkSpeed -Bps 999999) -eq '0 Mbps'
    }
    Check 'the link speed is written the same under a comma culture' {
        $was = [System.Threading.Thread]::CurrentThread.CurrentCulture
        try {
            [System.Threading.Thread]::CurrentThread.CurrentCulture = [System.Globalization.CultureInfo]::GetCultureInfo('sk-SK')
            (Format-LinkSpeed -Bps 2500000000) -eq '2.5 Gbps'
        } finally { [System.Threading.Thread]::CurrentThread.CurrentCulture = $was }
    }
    Check 'an up link whose speed reads 0 is not judged and never restarted; one line, then no CIM read a minute' {
        Reset-Fake; $script:Fake.Speed = 0
        $log = LinkRun 'link-zero'
        $st = New-LinkState
        function Read-QuickSpeed { param([string]$Name) $null }
        foreach ($i in 1..3) { Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State $st }
        (Restarts) -eq 0 -and $st.Judged -and
        @($script:Fake.Calls | Where-Object { $_ -eq 'Get-NetAdapter LAN' }).Count -eq 1 -and
        (LinkLog $log) -match "link up on 'LAN', its speed not reported: not judged"
    }
    Check 'the link action: restart once where it may, else a WARN at most every 60 minutes' {
        (Get-LinkAction -Fault '' -CanRestart $true -Restarted $false -SinceWarn $null) -eq 'none' -and
        (Get-LinkAction -Fault 'x' -CanRestart $true -Restarted $false -SinceWarn $null) -eq 'restart' -and
        (Get-LinkAction -Fault 'x' -CanRestart $true -Restarted $true -SinceWarn $null) -eq 'warn' -and
        (Get-LinkAction -Fault 'x' -CanRestart $false -Restarted $false -SinceWarn $null) -eq 'warn' -and
        (Get-LinkAction -Fault 'x' -CanRestart $false -Restarted $false -SinceWarn 59) -eq 'none' -and
        (Get-LinkAction -Fault 'x' -CanRestart $false -Restarted $false -SinceWarn 60) -eq 'warn' -and
        (Get-LinkAction -Fault 'x' -CanRestart $true -Restarted $true -SinceWarn 0) -eq 'none'
    }
    Check 'a good link at the start: one "link ok" line, then only the .NET speed each minute' {
        Reset-Fake
        $log = LinkRun 'link-ok'
        $st = New-LinkState
        function Read-QuickSpeed { param([string]$Name) Note 'Read-QuickSpeed' $Name; 2500000000 }
        Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State $st
        Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State $st
        Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State $st
        $l = LinkLog $log
        $l -match "link ok: 2.5 Gbps full duplex on 'LAN'" -and @(($l -split "`n") | Where-Object { $_ -match 'link' }).Count -eq 1 -and
        @($script:Fake.Calls | Where-Object { $_ -eq 'Get-NetAdapter LAN' }).Count -eq 1 -and (Restarts) -eq 0
    }
    Check 'a link not up yet is not judged; the next minute it is' {
        Reset-Fake; $script:Fake.Status = 'Disconnected'
        $log = LinkRun 'link-notup'
        $st = New-LinkState
        Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State $st
        $before = $st.Judged
        $script:Fake.Status = 'Up'
        Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State $st
        -not $before -and $st.Judged -and (LinkLog $log) -match 'link ok'
    }
    Check 'layout A, 100 Mbps half duplex after a boot: one restart of the LAN adapter, the link before and after logged' {
        Reset-Fake; $script:Fake.Speed = 100000000; $script:Fake.FullDuplex = $false
        $script:Fake.SpeedAfter = 2500000000; $script:Fake.DuplexAfter = $true
        $log = LinkRun 'link-restart'
        $st = New-LinkState
        Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State $st
        $l = LinkLog $log
        (Restarts) -eq 1 -and $st.Restarted -and
        $l -match "WARN link: link at 100 Mbps, half duplex on 'LAN' \(100 Mbps half duplex\); restarting the adapter once" -and
        $l -match "link after the restart: 2.5 Gbps full duplex on 'LAN'" -and
        -not ($script:Fake.Calls -contains 'Restart-NetAdapter Dante70')
    }
    Check 'a link still bad after its restart: a WARN, no second restart, no CIM read until the next WARN is due' {
        Reset-Fake; $script:Fake.Speed = 100000000; $script:Fake.FullDuplex = $true
        $log = LinkRun 'link-stuck'
        $st = New-LinkState
        function Read-QuickSpeed { param([string]$Name) 100000000 }
        Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State $st
        $reads = @($script:Fake.Calls | Where-Object { $_ -eq 'Get-NetAdapter LAN' }).Count
        foreach ($i in 1..59) { Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State $st }
        $quiet = @($script:Fake.Calls | Where-Object { $_ -eq 'Get-NetAdapter LAN' }).Count -eq $reads
        Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State $st   # minute 61: 60 minutes after the WARN
        $l = LinkLog $log
        (Restarts) -eq 1 -and $quiet -and
        $l -match "WARN link after the restart: 100 Mbps full duplex on 'LAN'; no further restart" -and
        $l -match "WARN link: link at 100 Mbps on 'LAN' \(100 Mbps full duplex\); not restarted: its one restart after this boot is used"
    }
    Check 'layout B: a WARN only, the physical adapter carries Dante' {
        Reset-Fake; $script:Fake.Speed = 100000000
        $log = LinkRun 'link-layoutb'
        Invoke-LinkWatch -Config (Read-HealConfig -Json $reverse) -Log $log -State (New-LinkState)
        (Restarts) -eq 0 -and (LinkLog $log) -match 'not restarted: layout B \(lanVlanId 123\)'
    }
    Check 'a virtual VLAN LAN adapter is never restarted for its link (#239)' {
        Reset-Fake; $script:Fake.Speed = 100000000; $script:Fake.LanDesc = 'Realtek Virtual Adapter'
        $log = LinkRun 'link-virtual'
        Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State (New-LinkState)
        (Restarts) -eq 0 -and (LinkLog $log) -match 'not restarted: a virtual VLAN adapter is never restarted'
    }
    Check 'the loop runs the link watch each minute and logs its error without stopping' {
        Reset-Fake; $script:Fake.Speed = 100000000; $script:Fake.FullDuplex = $false
        $script:Fake.SpeedAfter = 2500000000; $script:Fake.DuplexAfter = $true
        $d = NewRun 'link-loop' $good
        $p = [pscustomobject]@{ Id = 42; PriorityClass = 'Normal' }
        Invoke-Loop -Dir $d -MaxIterations 2 -IntervalSeconds 0 -Process $p
        $ok = (Restarts) -eq 1 -and (LogOf $d) -match 'link after the restart: 2.5 Gbps full duplex'
        Reset-Fake
        $d2 = NewRun 'link-loop-err' $good
        function Read-LinkState { param([string]$Name) throw 'fake CIM failure' }
        Invoke-Loop -Dir $d2 -MaxIterations 2 -IntervalSeconds 0 -Process $p
        $l = LogOf $d2
        $ok -and @(($l -split "`n") | Where-Object { $_ -match 'ERROR link watch: fake CIM failure' }).Count -eq 2 -and
        @(($l -split "`n") | Where-Object { $_ -match 'gateway ok' }).Count -eq 2
    }

    Check 'the boot window and the same boot, as numbers' {
        (Test-SameBoot -Saved 1000 -Now 1119) -and -not (Test-SameBoot -Saved 1000 -Now 1120) -and
        (Test-SameBoot -Saved 1119 -Now 1000) -and -not (Test-SameBoot -Saved 1120 -Now 1000) -and
        (Test-LinkRestartAllowed -LayoutA $true -Virtual $false -UptimeSeconds 900 -DoneThisBoot $false) -and
        -not (Test-LinkRestartAllowed -LayoutA $true -Virtual $false -UptimeSeconds 901 -DoneThisBoot $false) -and
        -not (Test-LinkRestartAllowed -LayoutA $true -Virtual $false -UptimeSeconds 60 -DoneThisBoot $true) -and
        -not (Test-LinkRestartAllowed -LayoutA $false -Virtual $false -UptimeSeconds 60 -DoneThisBoot $false) -and
        -not (Test-LinkRestartAllowed -LayoutA $true -Virtual $true -UptimeSeconds 60 -DoneThisBoot $false)
    }
    Check 'the real uptime is a count of seconds since the boot' {
        $u = & $realUptime
        $u -is [long] -and $u -gt 0 -and $u -lt (10L * 365 * 86400)
    }
    Check 'a link that drops during operation (past the boot window): a WARN only, no restart' {
        Reset-Fake; $script:Fake.Speed = 100000000; $script:FakeUptime = 901
        $log = LinkRun 'link-operation'
        try { Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State (New-LinkState) }
        finally { $script:FakeUptime = 60 }
        (Restarts) -eq 0 -and (LinkLog $log) -match 'not restarted: 15 minutes after the boot: a restart is a boot-time repair only'
    }
    Check 'a loop the watchdog starts again in the same boot never restarts a second time (the marker file)' {
        Reset-Fake; $script:Fake.Speed = 100000000
        $log = LinkRun 'link-again'
        Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State (New-LinkState)
        Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State (New-LinkState)
        $marker = Join-Path (Split-Path -Parent $log) 'lan-selfheal.link-boot.txt'
        (Restarts) -eq 1 -and (Test-Path -LiteralPath $marker) -and
        (LinkLog $log) -match 'not restarted: its one restart after this boot is used'
    }
    Check 'a marker from an earlier boot allows this boot its one restart' {
        Reset-Fake; $script:Fake.Speed = 100000000; $script:Fake.SpeedAfter = 2500000000; $script:Fake.DuplexAfter = $true
        $log = LinkRun 'link-newboot'
        $marker = Join-Path (Split-Path -Parent $log) 'lan-selfheal.link-boot.txt'
        Set-Content -LiteralPath $marker -Value '1000'
        Invoke-LinkWatch -Config (Read-HealConfig -Json $good) -Log $log -State (New-LinkState)
        (Restarts) -eq 1 -and [long](Get-Content -LiteralPath $marker -Raw).Trim() -gt 1000
    }
} finally {
    Remove-Item -LiteralPath $tmp -Recurse -Force
}

Write-Host "$($script:passed) passed, $($script:failed) failed"
if ($script:failed -gt 0) { exit 1 }
exit 0
