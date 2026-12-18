# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Tests of tools/windows/dante-leg.ps1 (dstack #264), run by CI's Windows job
# under Windows PowerShell 5.1:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File tools\windows\tests\dante-leg.Tests.ps1
# A plain assert script, not Pester (see lan-selfheal.Tests.ps1). Exits 1 if
# any check fails.
#
# Three parts: the complement arithmetic (pure); install, reinstall, check and
# uninstall against fake firewall and QoS cmdlets (functions of the same name
# win over the cmdlets); and the group created for real on the runner's
# adapter, but DISABLED and under a test group name, and the mDNS cap (#288)
# under a test policy name, read back with the real cmdlets (the shapes the
# firewall and QoS give back), then removed. The one-leg modes (mdns-cap,
# mdns-cap-check, mdns-cap-remove; #288) run against fakes that throw on any
# firewall cmdlet, and for real against the QoS store. The real part needs an
# elevated shell, which the CI runner is; elsewhere it fails, never skips.
# The port sets themselves are checked against the code by
# crates/dstack/tests/dante_leg.rs.

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\dante-leg.ps1')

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
function Same {
    param([object[]]$Got, [object[]]$Want)
    (@($Got) -join ';') -eq (@($Want) -join ';')
}

# ------------------------------------------------------------ the arithmetic
Check 'the TCP exception leaves ssh and the MCP open, as the dstack155 rule did' {
    Same (Get-PortComplement -Ports @('22', '8092')) @('1-21', '23-8091', '8093-65535')
}
Check 'TCP in leaves ssh, the MCP and dsync''s status port 8898 open; TCP out only ssh and the MCP (#264)' {
    $rules = @(Get-DanteLegRules)
    $in = @($rules | Where-Object { $_.DisplayName -eq "$($script:Group): TCP in" })[0]
    $out = @($rules | Where-Object { $_.DisplayName -eq "$($script:Group): TCP out" })[0]
    (Same $in.LocalPort @('1-21', '23-8091', '8093-8897', '8899-65535')) -and
    (Same $out.RemotePort @('1-21', '23-8091', '8093-65535'))
}
Check 'UDP out: every port but Dante''s (no DHCP: the leg is static, svchost blocked), whatever the address (a group is no pass: SSDP, LLMNR) (#609)' {
    $r = @(Get-DanteLegRules | Where-Object { $_.DisplayName -eq "$($script:Group): UDP out" })[0]
    $r.Direction -eq 'Outbound' -and $r.Protocol -eq 'UDP' -and
    (Same $r.RemotePort @('1-318', '321-4320', '4322-4439', '4487-5352', '5354-8699', '8709-8799',
            '8832-14335', '14592-29799', '31880-65535')) -and
    (Same $r.LocalPort (Get-PortComplement -Ports $script:DanteUdpPorts)) -and -not $r.Contains('RemoteAddress')
}
Check 'UDP out from a Dante port: only to an asker''s ephemeral port 32768-65535 or a Dante port (#610 review)' {
    $r = @(Get-DanteLegRules | Where-Object { $_.DisplayName -eq "$($script:Group): UDP out, from Dante's ports" })[0]
    $r.Direction -eq 'Outbound' -and $r.Protocol -eq 'UDP' -and
    (Same $r.LocalPort $script:DanteUdpPorts) -and
    (Same $r.RemotePort @('1-318', '321-4320', '4322-4439', '4487-5352', '5354-8699', '8709-8799',
            '8832-14335', '14592-29799', '31880-32767')) -and -not $r.Contains('RemoteAddress')
}
Check 'the Dante UDP ports complement covers every other port' {
    Same (Get-PortComplement -Ports $script:DanteUdpPorts) @(
        '1-318', '321-4320', '4322-4439', '4487-5352', '5354-8699', '8709-8799', '8832-14335',
        '14592-29799', '31880-65535')
}
Check 'overlapping and unsorted ranges merge, and the ends 1 and 65535 are kept' {
    (Same (Get-PortComplement -Ports @('10-20', '1', '15-30', '65535')) @('2-9', '31-65534')) -and
    (Same (Get-PortComplement -Ports @('2-65534')) @('1', '65535'))
}
Check 'adjacent ranges leave no gap between them' {
    Same (Get-PortComplement -Ports @('100-199', '200-300')) @('1-99', '301-65535')
}
Check 'a bad port or range is refused' {
    (Throws { Get-PortComplement -Ports @('0') } '*not a port*') -and
    (Throws { Get-PortComplement -Ports @('65536') } '*not a port*') -and
    (Throws { Get-PortComplement -Ports @('20-10') } '*ends before*') -and
    (Throws { Get-PortComplement -Ports @('1-2-3') } '*not a range*')
}
Check 'the Dante groups complement is every other IPv4 address' {
    Same (Get-AddressComplement -Ranges $script:DanteGroups) @(
        '0.0.0.0-223.255.255.255', '224.0.1.0-224.0.1.128', '224.0.1.133-238.255.255.255',
        '240.0.0.0-255.255.255.255')
}
Check 'IPv4 numbers convert both ways at the ends' {
    ((ConvertTo-IPv4Number '255.255.255.255') -eq 4294967295) -and
    ((ConvertFrom-IPv4Number 4294967295) -eq '255.255.255.255') -and
    ((ConvertFrom-IPv4Number (ConvertTo-IPv4Number '224.0.1.129')) -eq '224.0.1.129')
}
Check 'the group is twelve Block rules: TCP in and out, UDP in twice, UDP out twice, the mDNS hosts both ways' {
    $rules = Get-DanteLegRules
    $names = @($rules | ForEach-Object { $_.DisplayName })
    $rules.Count -eq 12 -and @($names | Select-Object -Unique).Count -eq 12 -and
    @($rules | Where-Object { $_.Contains('Program') }).Count -eq 6 -and
    @($rules | Where-Object { $_.Protocol -eq 'UDP' -and $_.Direction -eq 'Inbound' -and $_.Contains('LocalAddress') }).Count -eq 2
}
Check 'UDP in: every port but Dante''s and the ephemeral ones, from anywhere' {
    $r = @(Get-DanteLegRules | Where-Object { $_.DisplayName -like '*: UDP in' })[0]
    (Same $r.LocalPort @('1-318', '321-4320', '4322-4439', '4487-5352', '5354-8699', '8709-8799',
            '8832-14335', '14592-29799', '31880-49151')) -and -not $r.Contains('RemotePort')
}
Check 'UDP in on the ephemeral ports: from anything but remote port 5353' {
    $r = @(Get-DanteLegRules | Where-Object { $_.DisplayName -like '*ephemeral ports' })[0]
    (Same $r.LocalPort @('49152-65535')) -and (Same $r.RemotePort @('1-5352', '5354-65535'))
}

# --------------------------------------------------- the fake firewall
function Reset-Fake {
    $script:Store = New-Object System.Collections.ArrayList
    $script:Adapters = @('Dante70', 'LAN')
    $script:ProfilesOff = @()
    $script:FailAt = 0
    $script:Made = 0
    $script:Qos = New-Object System.Collections.ArrayList
    $script:PacerOff = @()
    $script:NoPacer = @()
    $script:QosRefused = $false
    $script:NoFirewall = $false
    # Routes (#627): the Dante leg 192.0.2.26/24 on-link, the LAN's default
    # route via 198.51.100.1 (documentation addresses, no site data).
    $script:Routes = New-Object System.Collections.ArrayList
    foreach ($store in 'ActiveStore', 'PersistentStore') {
        if ($store -eq 'ActiveStore') {
            [void]$script:Routes.Add((Fake-Route '192.0.2.0/24' 7 'Dante70' '0.0.0.0' $store))
        }
        [void]$script:Routes.Add((Fake-Route '0.0.0.0/0' 4 'LAN' '198.51.100.1' $store))
    }
    $script:Order = New-Object System.Collections.ArrayList
    $script:RouteRefused = $false
    $script:RouteHalf = $false
}
function Fake-Route {
    param($Prefix, $Index, $Alias, $NextHop, $Store, $InterfaceMetric = 25)
    [pscustomobject]@{
        DestinationPrefix = $Prefix; InterfaceIndex = $Index; InterfaceAlias = $Alias
        NextHop = $NextHop; RouteMetric = 0; InterfaceMetric = $InterfaceMetric; Store = $Store
    }
}
function Get-NetRoute {
    param($AddressFamily, [string]$DestinationPrefix, [string]$PolicyStore, $ErrorAction)
    @($script:Routes | Where-Object { $_.DestinationPrefix -eq $DestinationPrefix -and $_.Store -eq $PolicyStore })
}
# As Windows 11 does (read 18.12.2026): no -PolicyStore makes the route in
# both stores, ActiveStore only the active one, PersistentStore alone is
# refused.
function New-NetRoute {
    param($AddressFamily, $DestinationPrefix, $InterfaceIndex, $NextHop, $PolicyStore)
    if ($script:RouteRefused) { throw 'refused by the fake' }
    # A call that makes the active route, then is refused the persistent one.
    if ($script:RouteHalf -and -not $PolicyStore) {
        $alias = @($script:Routes | Where-Object { $_.InterfaceIndex -eq $InterfaceIndex })[0].InterfaceAlias
        [void]$script:Routes.Add((Fake-Route $DestinationPrefix $InterfaceIndex $alias $NextHop 'ActiveStore'))
        throw 'persistent refused by the fake'
    }
    if ($PolicyStore -eq 'PersistentStore') { throw 'Invalid parameter PolicyStore PersistentStore' }
    $alias = @($script:Routes | Where-Object { $_.InterfaceIndex -eq $InterfaceIndex })[0].InterfaceAlias
    $stores = if ($PolicyStore) { @($PolicyStore) } else { @('ActiveStore', 'PersistentStore') }
    foreach ($st in $stores) {
        [void]$script:Order.Add("route $DestinationPrefix $st")
        $r = Fake-Route $DestinationPrefix $InterfaceIndex $alias $NextHop $st
        [void]$script:Routes.Add($r)
        $r
    }
}
function Remove-NetRoute {
    param([Parameter(ValueFromPipeline)]$InputObject, [bool]$Confirm)
    process {
        if ($Confirm) { throw 'Remove-NetRoute would ask' }
        $script:Routes.Remove($InputObject)
    }
}
# The active store's longest prefix match, as Windows picks for an unbound
# socket: the IP address object first, then the route.
function Find-NetRoute {
    param([string]$RemoteIPAddress, $ErrorAction)
    $n = ConvertTo-IPv4Number -Text $RemoteIPAddress
    $best = $null
    foreach ($r in @($script:Routes | Where-Object { $_.Store -eq 'ActiveStore' })) {
        $net, $len = $r.DestinationPrefix -split '/'
        $size = [math]::Pow(2, 32 - [int]$len)
        $lo = [math]::Floor((ConvertTo-IPv4Number -Text $net) / $size) * $size
        if ($n -ge $lo -and $n -lt $lo + $size) {
            if ($null -eq $best -or [int]$len -gt [int](($best.DestinationPrefix -split '/')[1])) { $best = $r }
        }
    }
    [pscustomobject]@{ IPAddress = '192.0.2.26'; InterfaceAlias = 'Dante70' }
    if ($null -ne $best) { $best }
}
function Get-NetIPAddress {
    param([string]$InterfaceAlias, $AddressFamily, $ErrorAction)
    if ($InterfaceAlias -eq 'Dante70') { [pscustomobject]@{ IPAddress = '192.0.2.26'; PrefixLength = 24 } }
}
# The one-leg modes (#288) must call no firewall cmdlet: with the flag set,
# every fake firewall cmdlet throws.
function Assert-FirewallAllowed {
    if ($script:NoFirewall) { throw 'a firewall cmdlet was called' }
}
function Get-NetQosPolicy {
    param([string]$Name, $ErrorAction)
    @($script:Qos | Where-Object { $_.Name -eq $Name })
}
function New-NetQosPolicy {
    param($Name, $IPProtocolMatchCondition, $IPDstPrefixMatchCondition, $IPDstPortMatchCondition,
        $ThrottleRateActionBitsPerSecond, $NetworkProfile)
    if ($script:QosRefused) { throw 'refused by the fake' }
    # The real cmdlet gives a /32 prefix back as the bare address.
    $p = [pscustomobject]@{
        Name = $Name; IPProtocolMatchCondition = $IPProtocolMatchCondition
        IPDstPrefixMatchCondition = ($IPDstPrefixMatchCondition -replace '/32$', '')
        IPDstPortStartMatchCondition = $IPDstPortMatchCondition; IPDstPortEndMatchCondition = $IPDstPortMatchCondition
        ThrottleRateAction = $ThrottleRateActionBitsPerSecond; NetworkProfile = $NetworkProfile
    }
    [void]$script:Qos.Add($p)
    $p
}
function Remove-NetQosPolicy {
    param([string]$Name, [bool]$Confirm)
    if ($Confirm) { throw 'Remove-NetQosPolicy would ask' }
    @($script:Qos | Where-Object { $_.Name -eq $Name }) | ForEach-Object { $script:Qos.Remove($_) }
}
function Get-NetAdapterBinding {
    param([string]$Name, [string]$ComponentID, $ErrorAction)
    if ($ComponentID -ne 'ms_pacer') { throw "binding '$ComponentID' asked, not ms_pacer" }
    if ($script:Adapters -contains $Name -and -not ($script:NoPacer -contains $Name)) {
        [pscustomobject]@{ Name = $Name; ComponentID = $ComponentID; Enabled = -not ($script:PacerOff -contains $Name) }
    }
}
function Get-NetAdapter {
    $script:Adapters | ForEach-Object { [pscustomobject]@{ Name = $_ } }
}
function Get-NetFirewallProfile {
    param([string]$PolicyStore)
    Assert-FirewallAllowed
    if ($PolicyStore -ne 'ActiveStore') { throw "the profiles read from '$PolicyStore', not the active store" }
    'Domain', 'Private', 'Public' | ForEach-Object {
        [pscustomobject]@{ Name = $_; Enabled = if ($script:ProfilesOff -contains $_) { 'False' } else { 'True' } }
    }
}
function New-NetFirewallRule {
    param($DisplayName, $Direction, $Protocol, $LocalPort, $RemotePort, $LocalAddress, $RemoteAddress, $Program,
        $Group, $Action, $Enabled, $Profile, $InterfaceAlias)
    Assert-FirewallAllowed
    if ($null -ne $script:Order) { [void]$script:Order.Add("rule $DisplayName") }
    if ($script:FailAt -gt 0 -and $script:Made + 1 -eq $script:FailAt) { throw 'refused by the fake' }
    $script:Made++
    $or = { param($v) if ($null -eq $v) { 'Any' } else { $v } }
    $rule = [pscustomobject]@{
        Name = [guid]::NewGuid().ToString(); DisplayName = $DisplayName; Group = $Group
        Direction = $Direction; Action = $Action; Enabled = "$Enabled"; Protocol = $Protocol
        LocalPort = (& $or $LocalPort); RemotePort = (& $or $RemotePort)
        LocalAddress = (& $or $LocalAddress); RemoteAddress = (& $or $RemoteAddress)
        Program = (& $or $Program); InterfaceAlias = @($InterfaceAlias)
    }
    [void]$script:Store.Add($rule)
    $rule
}
function Get-NetFirewallRule {
    param([string]$Group, $ErrorAction)
    Assert-FirewallAllowed
    @($script:Store | Where-Object { $_.Group -eq $Group })
}
function Remove-NetFirewallRule {
    param([Parameter(ValueFromPipeline)]$InputObject)
    process { Assert-FirewallAllowed; $script:Store.Remove($InputObject) }
}
function Get-NetFirewallPortFilter {
    param([Parameter(ValueFromPipeline)]$InputObject)
    process { Assert-FirewallAllowed; [pscustomobject]@{ Protocol = $InputObject.Protocol; LocalPort = $InputObject.LocalPort; RemotePort = $InputObject.RemotePort } }
}
function Get-NetFirewallAddressFilter {
    param([Parameter(ValueFromPipeline)]$InputObject)
    process { Assert-FirewallAllowed; [pscustomobject]@{ LocalAddress = $InputObject.LocalAddress; RemoteAddress = $InputObject.RemoteAddress } }
}
function Get-NetFirewallApplicationFilter {
    param([Parameter(ValueFromPipeline)]$InputObject)
    process { Assert-FirewallAllowed; [pscustomobject]@{ Program = $InputObject.Program } }
}
function Get-NetFirewallInterfaceFilter {
    param([Parameter(ValueFromPipeline)]$InputObject)
    process { Assert-FirewallAllowed; [pscustomobject]@{ InterfaceAlias = $InputObject.InterfaceAlias } }
}
function Old-Rule {
    param([string]$Group, [string]$Name)
    [void]$script:Store.Add([pscustomobject]@{
            Name = [guid]::NewGuid().ToString(); DisplayName = $Name; Group = $Group; Direction = 'Inbound'; Action = 'Block'; Enabled = 'True'
            Protocol = 'TCP'; LocalPort = 'Any'; RemotePort = 'Any'; LocalAddress = 'Any'; RemoteAddress = 'Any'; Program = 'Any'
            InterfaceAlias = @('Dante70')
        })
}
function Last { param([object[]]$Out) [int](@($Out) | Select-Object -Last 1) }

Reset-Fake
Check 'install creates the twelve rules on the Dante adapter and reads them back' {
    $out = Install-DanteLeg -Interface 'Dante70'
    (Last $out) -eq 0 -and $script:Store.Count -eq 12 -and
    @($script:Store | Where-Object { (@($_.InterfaceAlias) -join ',') -ne 'Dante70' -or $_.Action -ne 'Block' }).Count -eq 0
}
Check 'a second install replaces the group: still twelve rules, check passes' {
    $out = Install-DanteLeg -Interface 'Dante70'
    (Last $out) -eq 0 -and $script:Store.Count -eq 12 -and (Last (Test-DanteLeg -Interface 'Dante70')) -eq 0
}
Check '-RemoveGroup removes the per-box group and leaves other groups' {
    Old-Rule -Group 'dstack155' -Name 'old tcp in'
    Old-Rule -Group 'dstack155' -Name 'old obs'
    Old-Rule -Group 'someone else' -Name 'theirs'
    $out = Install-DanteLeg -Interface 'Dante70' -Remove @('dstack155')
    (Last $out) -eq 0 -and @($script:Store | Where-Object { $_.Group -eq 'dstack155' }).Count -eq 0 -and
    @($script:Store | Where-Object { $_.Group -eq 'someone else' }).Count -eq 1 -and
    (@($out) -join "`n") -match "removed group 'dstack155' \(2 rules\)"
}
Check 'check fails on a changed port list, naming the rule' {
    $r = $script:Store | Where-Object { $_.DisplayName -eq "$($script:Group): UDP in" }
    $r.LocalPort = @('1-318')
    $out = Test-DanteLeg -Interface 'Dante70'
    (Last $out) -eq 1 -and (@($out) -join "`n") -match 'UDP in'': reads'
}
Check 'check fails on a disabled rule, an extra rule and another adapter' {
    [void](Install-DanteLeg -Interface 'Dante70')
    ($script:Store | Where-Object { $_.DisplayName -eq "$($script:Group): TCP in" }).Enabled = 'False'
    $disabled = Last (Test-DanteLeg -Interface 'Dante70')
    [void](Install-DanteLeg -Interface 'Dante70')
    Old-Rule -Group $script:Group -Name 'stray'
    $extra = Last (Test-DanteLeg -Interface 'Dante70')
    [void](Install-DanteLeg -Interface 'Dante70')
    $other = Last (Test-DanteLeg -Interface 'LAN')
    $disabled -eq 1 -and $extra -eq 1 -and $other -eq 1
}
Check 'install creates one mDNS cap: UDP to 224.0.0.251:5353 at 200 kbit/s on every profile' {
    Reset-Fake
    $out = Install-DanteLeg -Interface 'Dante70'
    $again = Install-DanteLeg -Interface 'Dante70'
    $p = @($script:Qos)
    (Last $out) -eq 0 -and (Last $again) -eq 0 -and $p.Count -eq 1 -and $p[0].Name -eq 'dstack Dante leg mDNS cap' -and
    $p[0].IPProtocolMatchCondition -eq 'UDP' -and $p[0].IPDstPrefixMatchCondition -eq '224.0.0.251' -and
    $p[0].IPDstPortStartMatchCondition -eq 5353 -and $p[0].ThrottleRateAction -eq 200000 -and
    $p[0].NetworkProfile -eq 'All' -and (@($out) -join "`n") -match 'mDNS cap.*224\.0\.0\.251:5353 at 200000 bit/s'
}
Check 'check fails on a missing cap, a changed rate and a second cap of the name, naming it' {
    Reset-Fake
    [void](Install-DanteLeg -Interface 'Dante70')
    $script:Qos.Clear()
    $missing = Test-DanteLeg -Interface 'Dante70'
    [void](Install-DanteLeg -Interface 'Dante70')
    $script:Qos[0].ThrottleRateAction = 10000000
    $rate = Test-DanteLeg -Interface 'Dante70'
    [void](Install-DanteLeg -Interface 'Dante70')
    [void]$script:Qos.Add($script:Qos[0])
    $two = Last (Test-DanteLeg -Interface 'Dante70')
    [void](Install-DanteLeg -Interface 'Dante70')
    (Last $missing) -eq 1 -and (@($missing) -join "`n") -match "mDNS cap.*: 0 QoS policies" -and
    (Last $rate) -eq 1 -and (@($rate) -join "`n") -match "rate=10000000\|.*not '.*rate=200000\|" -and
    $two -eq 1 -and (Last (Test-DanteLeg -Interface 'Dante70')) -eq 0
}
Check 'the QoS Packet Scheduler off on the Dante adapter fails the install and the check' {
    $script:PacerOff = @('Dante70')
    $out = Install-DanteLeg -Interface 'Dante70'
    $check = Test-DanteLeg -Interface 'Dante70'
    $script:PacerOff = @('LAN')
    $lanOff = Last (Test-DanteLeg -Interface 'Dante70')
    $script:PacerOff = @()
    $script:NoPacer = @('Dante70')
    $none = Last (Test-DanteLeg -Interface 'Dante70')
    $script:NoPacer = @()
    (Last $out) -eq 1 -and (Last $check) -eq 1 -and $lanOff -eq 0 -and $none -eq 0 -and
    (@($check) -join "`n") -match "ms_pacer\) is off on 'Dante70'"
}
Check 'a refused mDNS cap fails the install before the firewall group changes' {
    Reset-Fake
    [void](Install-DanteLeg -Interface 'Dante70')
    $names = @($script:Store | ForEach-Object { $_.Name }) -join ','
    $script:QosRefused = $true
    $threw = Throws { Install-DanteLeg -Interface 'Dante70' } "*mDNS cap 'dstack Dante leg mDNS cap' was not created*"
    $script:QosRefused = $false
    $threw -and (@($script:Store | ForEach-Object { $_.Name }) -join ',') -eq $names
}
Check 'a firewall profile that is off fails the install and the check, the rules stay' {
    $script:ProfilesOff = @('Public')
    $out = Install-DanteLeg -Interface 'Dante70'
    $check = Test-DanteLeg -Interface 'Dante70'
    $script:ProfilesOff = @()
    (Last $out) -eq 1 -and (Last $check) -eq 1 -and @(Get-NetFirewallRule -Group $script:Group).Count -eq 12 -and
    (@($out) -join "`n") -match "profile 'Public' is off"
}
Check 'no adapter, one not there, or a wildcard name is refused before anything changes' {
    $before = $script:Store.Count
    (Throws { Install-DanteLeg -Interface '' } '*-InterfaceAlias <the Dante adapter> is required*') -and
    (Throws { Test-DanteLeg -Interface '' } '*-InterfaceAlias <the Dante adapter> is required*') -and
    (Throws { Install-DanteLeg -Interface 'Nope' } "*no network adapter named 'Nope'*") -and
    (Throws { Install-DanteLeg -Interface 'Dante*' } '*wildcard*') -and
    (Throws { Install-DanteLeg -Interface 'Dante[7]0' } '*wildcard*') -and
    $script:Store.Count -eq $before
}
Check 'a rule refused part way leaves the earlier group and the per-box group as they were' {
    Reset-Fake
    [void](Install-DanteLeg -Interface 'Dante70')
    Old-Rule -Group 'dstack155' -Name 'old tcp in'
    $names = @($script:Store | ForEach-Object { $_.Name }) -join ','
    $script:Made = 0; $script:FailAt = 4
    $threw = Throws { Install-DanteLeg -Interface 'Dante70' -Remove @('dstack155') } '*not created*rules are as before*'
    $script:FailAt = 0
    $threw -and (@($script:Store | ForEach-Object { $_.Name }) -join ',') -eq $names
}
Check 'uninstall removes only the group and the mDNS cap' {
    Old-Rule -Group 'someone else' -Name 'theirs 2'
    [void](New-NetQosPolicy -Name 'someone else''s policy')
    $n = @($script:Store | Where-Object { $_.Group -ne $script:Group }).Count
    $capsBefore = @(Get-NetQosPolicy -Name $script:MdnsCap).Count
    $out = Uninstall-DanteLeg
    (Last $out) -eq 0 -and $script:Store.Count -eq $n -and $capsBefore -eq 1 -and
    ((@($script:Qos | ForEach-Object { $_.Name }) -join ',') -eq 'someone else''s policy')
}

# ------------------------- host routes to the Dante-only PCs (#627)
# The owner's ruling of 18.12.2026: the leg carries only Dante; what this PC
# starts toward a Dante-only PC goes through the router.
# Always an array (the comma keeps one route from unrolling to a scalar,
# whose .Count Windows PowerShell 5.1 refuses under StrictMode).
function Routes-To {
    param([string]$Address, [string]$Store)
    , @($script:Routes | Where-Object { $_.DestinationPrefix -eq "$Address/32" -and $_.Store -eq $Store })
}
Check 'install -Via: one host route per address via the LAN gateway in both stores, made before the group' {
    Reset-Fake
    $out = Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30', '192.0.2.32')
    $ok = (Last $out) -eq 0
    foreach ($a in '192.0.2.30', '192.0.2.32') {
        foreach ($st in 'ActiveStore', 'PersistentStore') {
            $r = Routes-To $a $st
            $ok = $ok -and $r.Count -eq 1 -and $r[0].InterfaceAlias -eq 'LAN' -and $r[0].NextHop -eq '198.51.100.1'
        }
    }
    $firstRule = [array]::IndexOf(@($script:Order), @($script:Order | Where-Object { $_ -like 'rule *' })[0])
    $lastRoute = [array]::LastIndexOf(@($script:Order), @($script:Order | Where-Object { $_ -like 'route *' })[-1])
    $ok -and $lastRoute -lt $firstRule -and (@($out) -join "`n") -match '2 host routes via the LAN'
}
Check 'a second install -Via adds nothing, and check -Via passes' {
    $out = Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30', '192.0.2.32')
    (Last $out) -eq 0 -and $script:Routes.Count -eq 7 -and
    (Last (Test-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30', '192.0.2.32'))) -eq 0
}
Check 'check -Via fails on a missing persistent route, naming it, and on an address with no route' {
    $script:Routes.Remove((Routes-To '192.0.2.32' 'PersistentStore')[0])
    $missing = Test-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30', '192.0.2.32')
    $none = Test-DanteLeg -Interface 'Dante70' -Via @('192.0.2.50')
    (Last $missing) -eq 1 -and (@($missing) -join "`n") -match 'host route 192\.0\.2\.32/32 \(PersistentStore\): 0 routes' -and
    (Last $none) -eq 1 -and (@($none) -join "`n") -match "an unbound connection to 192\.0\.2\.50 leaves by 'Dante70', not the LAN's 'LAN'"
}
Check 'install -Via replaces a host route by another adapter or gateway' {
    Reset-Fake
    [void]$script:Routes.Add((Fake-Route '192.0.2.30/32' 7 'Dante70' '0.0.0.0' 'ActiveStore'))
    [void]$script:Routes.Add((Fake-Route '192.0.2.30/32' 4 'LAN' '198.51.100.9' 'PersistentStore'))
    $out = Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30')
    $a = Routes-To '192.0.2.30' 'ActiveStore'
    $p = Routes-To '192.0.2.30' 'PersistentStore'
    (Last $out) -eq 0 -and $a.Count -eq 1 -and $a[0].InterfaceAlias -eq 'LAN' -and
    $p.Count -eq 1 -and $p[0].NextHop -eq '198.51.100.1'
}
Check 'a bad, foreign-subnet or own -Via address is refused before any route or rule changes' {
    Reset-Fake
    $bad = Throws { Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.300') } "*not an IPv4 address*"
    $short = Throws { Install-DanteLeg -Interface 'Dante70' -Via @('3') } "*not an IPv4 address*"
    $off = Throws { Install-DanteLeg -Interface 'Dante70' -Via @('198.51.100.20') } "*not on the subnet of 'Dante70'*"
    $own = Throws { Test-DanteLeg -Interface 'Dante70' -Via @('192.0.2.26') } "*the Dante leg's own address*"
    $bad -and $short -and $off -and $own -and $script:Routes.Count -eq 3 -and $script:Store.Count -eq 0
}
Check 'install -Via with no LAN default route throws naming -ViaRouter, before the group' {
    Reset-Fake
    @($script:Routes | Where-Object { $_.DestinationPrefix -eq '0.0.0.0/0' }) | ForEach-Object { $script:Routes.Remove($_) }
    (Throws { Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30') } "*no IPv4 default route outside 'Dante70': -ViaRouter*") -and
    $script:Store.Count -eq 0
}
Check 'install -Via makes a missing persistent route again with the active one, never the persistent alone' {
    Reset-Fake
    [void](Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30'))
    $script:Routes.Remove((Routes-To '192.0.2.30' 'PersistentStore')[0])
    $out = Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30')
    (Last $out) -eq 0 -and (Routes-To '192.0.2.30' 'ActiveStore').Count -eq 1 -and
    (Routes-To '192.0.2.30' 'PersistentStore').Count -eq 1 -and (@($out) -join "`n") -match '\(active and persistent\)'
}
Check 'install -Via makes a missing active route alone when the persistent one is there' {
    $script:Routes.Remove((Routes-To '192.0.2.30' 'ActiveStore')[0])
    $out = Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30')
    (Last $out) -eq 0 -and (Routes-To '192.0.2.30' 'ActiveStore').Count -eq 1 -and
    (Routes-To '192.0.2.30' 'PersistentStore').Count -eq 1 -and (@($out) -join "`n") -match 'active; persistent was there'
}
Check 'a refused host route changes no route: the other gateway''s route stays, no group is made' {
    Reset-Fake
    [void]$script:Routes.Add((Fake-Route '192.0.2.30/32' 4 'LAN' '198.51.100.9' 'ActiveStore'))
    $script:RouteRefused = $true
    $threw = Throws { Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30') } '*refused by the fake*'
    $threw -and (Routes-To '192.0.2.30' 'ActiveStore').Count -eq 1 -and
    (Routes-To '192.0.2.30' 'ActiveStore')[0].NextHop -eq '198.51.100.9' -and $script:Store.Count -eq 0
}
Check 'a call that makes only the active route leaves no route of ours' {
    Reset-Fake
    $script:RouteHalf = $true
    $threw = Throws { Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30') } '*not made (persistent refused by the fake); no route of ours is left*'
    $threw -and (Routes-To '192.0.2.30' 'ActiveStore').Count -eq 0 -and (Routes-To '192.0.2.30' 'PersistentStore').Count -eq 0 -and
    $script:Store.Count -eq 0
}
Check 'a lost persistent route refused half way leaves the active one as it was' {
    Reset-Fake
    [void](Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30'))
    $script:Routes.Remove((Routes-To '192.0.2.30' 'PersistentStore')[0])
    $script:RouteHalf = $true
    $threw = Throws { Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30') } '*not made persistent (persistent refused by the fake); the active one is as before*'
    $threw -and (Routes-To '192.0.2.30' 'ActiveStore').Count -eq 1 -and (Routes-To '192.0.2.30' 'PersistentStore').Count -eq 0
}
Check 'two LAN default routes with the same total metric are refused, naming both' {
    Reset-Fake
    [void]$script:Routes.Add((Fake-Route '0.0.0.0/0' 9 'LAN2' '203.0.113.1' 'ActiveStore'))
    Throws { Get-LanRoute -Interface 'Dante70' } "*same metric (*on 'LAN'*on 'LAN2'*"
}
Check 'the LAN route is the lowest route plus interface metric, never the Dante leg''s' {
    Reset-Fake
    [void]$script:Routes.Add((Fake-Route '0.0.0.0/0' 9 'LAN2' '203.0.113.1' 'ActiveStore' 5))
    [void]$script:Routes.Add((Fake-Route '0.0.0.0/0' 7 'Dante70' '192.0.2.1' 'ActiveStore' 1))
    (Get-LanRoute -Interface 'Dante70').InterfaceAlias -eq 'LAN2'
}
Check 'no -Via: install and check touch no route' {
    Reset-Fake
    $out = Install-DanteLeg -Interface 'Dante70'
    (Last $out) -eq 0 -and $script:Routes.Count -eq 3 -and (Last (Test-DanteLeg -Interface 'Dante70')) -eq 0
}
Check 'uninstall -Via removes our host routes from both stores, leaves and names one by another gateway' {
    Reset-Fake
    [void](Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30'))
    [void]$script:Routes.Add((Fake-Route '192.0.2.31/32' 4 'LAN' '198.51.100.9' 'PersistentStore'))
    $out = Uninstall-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30', '192.0.2.31')
    $text = @($out) -join "`n"
    (Last $out) -eq 0 -and $script:Routes.Count -eq 4 -and $text -match 'removed 2 host routes to 192\.0\.2\.30, 192\.0\.2\.31' -and
    $text -match "left a host route 192\.0\.2\.31/32 via 198\.51\.100\.9 on 'LAN' \(PersistentStore\)"
}
Check 'uninstall -Via without -InterfaceAlias removes nothing, not even the group' {
    Reset-Fake
    [void](Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30'))
    (Throws { Uninstall-DanteLeg -Via @('192.0.2.30') } '*-InterfaceAlias <Dante adapter> is required with -ViaRouter*') -and
    $script:Store.Count -eq 12 -and $script:Routes.Count -eq 5
}
Check 'uninstall -Via with no LAN route removes the group and leaves the routes, naming why' {
    Reset-Fake
    [void](Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30'))
    @($script:Routes | Where-Object { $_.DestinationPrefix -eq '0.0.0.0/0' }) | ForEach-Object { $script:Routes.Remove($_) }
    $out = Uninstall-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30')
    (Last $out) -eq 0 -and $script:Store.Count -eq 0 -and $script:Routes.Count -eq 3 -and
    (@($out) -join "`n") -match 'left the host routes to 192\.0\.2\.30: no IPv4 default route outside'
}
Check 'uninstall with a bad -Via token removes nothing, not even the group' {
    Reset-Fake
    [void](Install-DanteLeg -Interface 'Dante70' -Via @('192.0.2.30'))
    (Throws { Uninstall-DanteLeg -Via @('192.0.2.30', '') } "*not an IPv4 address: ''*") -and
    $script:Store.Count -eq 12 -and $script:Routes.Count -eq 5
}

# ------------------------------- the one-leg PC's cap alone (#288)
Check 'mdns-cap: the cap alone, twice gives one, no firewall cmdlet called' {
    Reset-Fake
    Old-Rule -Group 'someone else' -Name 'theirs'
    $script:NoFirewall = $true
    $out = Install-MdnsCapOnly -Interface 'Dante70'
    $again = Install-MdnsCapOnly -Interface 'Dante70'
    $check = Test-MdnsCapOnly -Interface 'Dante70'
    $script:NoFirewall = $false
    $p = @($script:Qos)
    (Last $out) -eq 0 -and (Last $again) -eq 0 -and (Last $check) -eq 0 -and $p.Count -eq 1 -and
    $p[0].Name -eq 'dstack Dante leg mDNS cap' -and $p[0].IPDstPrefixMatchCondition -eq '224.0.0.251' -and
    $p[0].IPDstPortStartMatchCondition -eq 5353 -and $p[0].ThrottleRateAction -eq 200000 -and
    $script:Store.Count -eq 1 -and $script:Made -eq 0 -and
    (@($out) -join "`n") -match 'mDNS cap.*224\.0\.0\.251:5353 at 200000 bit/s' -and
    (@($out) -join "`n") -match "cap alone for 'Dante70'"
}
Check 'mdns-cap-check fails on a missing or changed cap and on ms_pacer off, not on no binding' {
    Reset-Fake
    $script:NoFirewall = $true
    $missing = Test-MdnsCapOnly -Interface 'Dante70'
    [void](Install-MdnsCapOnly -Interface 'Dante70')
    $script:Qos[0].ThrottleRateAction = 10000000
    $rate = Test-MdnsCapOnly -Interface 'Dante70'
    [void](Install-MdnsCapOnly -Interface 'Dante70')
    $script:PacerOff = @('Dante70')
    $install = Install-MdnsCapOnly -Interface 'Dante70'
    $pacer = Test-MdnsCapOnly -Interface 'Dante70'
    $script:PacerOff = @()
    $script:NoPacer = @('Dante70')
    $vlan = Last (Test-MdnsCapOnly -Interface 'Dante70')
    $script:NoFirewall = $false
    (Last $missing) -eq 1 -and (@($missing) -join "`n") -match 'mDNS cap.*: 0 QoS policies' -and
    (Last $rate) -eq 1 -and (@($rate) -join "`n") -match 'rate=10000000\|' -and
    (Last $install) -eq 1 -and (Last $pacer) -eq 1 -and (@($pacer) -join "`n") -match "ms_pacer\) is off on 'Dante70'" -and
    $vlan -eq 0
}
Check 'mdns-cap-remove removes the cap only, twice is fine, no firewall cmdlet called' {
    Reset-Fake
    [void](Install-DanteLeg -Interface 'Dante70')
    [void](New-NetQosPolicy -Name 'someone else''s policy')
    $rules = $script:Store.Count
    $script:NoFirewall = $true
    $out = Uninstall-MdnsCapOnly
    $again = Uninstall-MdnsCapOnly
    $script:NoFirewall = $false
    (Last $out) -eq 0 -and (Last $again) -eq 0 -and $rules -eq 12 -and $script:Store.Count -eq 12 -and
    ((@($script:Qos | ForEach-Object { $_.Name }) -join ',') -eq 'someone else''s policy') -and
    (@($out) -join "`n") -match "removed the mDNS cap.*\(1 policies\)" -and
    (@($again) -join "`n") -match '\(0 policies\)'
}
Check 'mdns-cap: no adapter, one not there or a wildcard is refused before the cap changes' {
    Reset-Fake
    $script:NoFirewall = $true
    $ok = (Throws { Install-MdnsCapOnly -Interface '' } '*-InterfaceAlias <the Dante adapter> is required*') -and
    (Throws { Test-MdnsCapOnly -Interface '' } '*-InterfaceAlias <the Dante adapter> is required*') -and
    (Throws { Install-MdnsCapOnly -Interface 'Nope' } "*no network adapter named 'Nope'*") -and
    (Throws { Install-MdnsCapOnly -Interface 'Dante*' } '*wildcard*')
    $script:NoFirewall = $false
    $ok -and $script:Qos.Count -eq 0
}
Check 'the fake firewall refuses a call while the one-leg flag is set (the guard works)' {
    Reset-Fake
    $script:NoFirewall = $true
    $threw = Throws { Install-DanteLeg -Interface 'Dante70' } '*a firewall cmdlet was called*'
    $script:NoFirewall = $false
    $threw
}

# ------------------------------------------- the real firewall, disabled
foreach ($f in 'Get-NetAdapter', 'Get-NetFirewallProfile', 'New-NetFirewallRule', 'Get-NetFirewallRule',
    'Remove-NetFirewallRule', 'Get-NetFirewallPortFilter', 'Get-NetFirewallAddressFilter',
    'Get-NetFirewallApplicationFilter', 'Get-NetFirewallInterfaceFilter', 'Get-NetQosPolicy',
    'New-NetQosPolicy', 'Remove-NetQosPolicy', 'Get-NetAdapterBinding', 'Get-NetRoute', 'New-NetRoute',
    'Remove-NetRoute', 'Find-NetRoute', 'Get-NetIPAddress') {
    Remove-Item -Path "Function:\$f"
}
$script:Group = "dstack-test-dante-leg-$PID"
$script:MdnsCap = "dstack-test-mdns-cap-$PID"
# Set by the first real check once it found the runner's adapter.
$script:RunnerAlias = ''
try {
    Check 'the real firewall reads the group back as created (disabled, on the runner adapter)' {
        # An alias the firewall binds: a connected IPv4 interface. The first
        # physical adapter that is Up can be one the IP stack (and so the
        # firewall) does not know on some runner images ("The specified
        # interface was not found on the system", main CI of v0.6.117).
        # The tool also wants a visible adapter of that name (Assert-Adapter).
        $up = @(Get-NetAdapter | Where-Object { $_.Status -eq 'Up' } | ForEach-Object { $_.Name })
        $found = @(Get-NetIPInterface -AddressFamily IPv4 -ConnectionState Connected |
            Where-Object { $_.InterfaceAlias -notlike 'Loopback*' -and $up -contains $_.InterfaceAlias })
        if ($found.Count -eq 0) { throw 'no connected IPv4 interface on the runner' }
        $alias = $found[0].InterfaceAlias
        $script:RunnerAlias = $alias
        $out = Install-DanteLeg -Interface $alias -Enabled 'False'
        $problems = @(Get-GroupProblems -Interface $alias -Enabled 'False') + @(Get-MdnsCapProblems)
        foreach ($line in @($out) + $problems) { Write-Host "     $line" }
        $problems.Count -eq 0 -and @(Get-NetFirewallRule -Group $script:Group).Count -eq 12 -and
        @(Get-NetQosPolicy -Name $script:MdnsCap).Count -eq 1 -and
        @(Get-NetFirewallRule -Group $script:Group | Where-Object { "$($_.Enabled)" -ne 'False' }).Count -eq 0
    }
    Check 'the real route store: a host route via the LAN gateway in both stores, checked, then removed (#627)' {
        # 192.0.2.77 (documentation range): the runner has no Dante leg, so
        # an adapter name that is none puts every default route on the LAN.
        $lan = Get-LanRoute -Interface 'no-such-dante-leg'
        try {
            $made = @(Install-ViaRouter -Interface 'no-such-dante-leg' -Addresses @('192.0.2.77'))
            $stores = @('ActiveStore', 'PersistentStore' | ForEach-Object {
                    @(Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '192.0.2.77/32' -PolicyStore $_ -ErrorAction SilentlyContinue).Count })
            $problems = @(Get-ViaRouterProblems -Interface 'no-such-dante-leg' -Addresses @('192.0.2.77'))
            foreach ($line in $made + $problems) { Write-Host "     $line" }
            $again = @(Install-ViaRouter -Interface 'no-such-dante-leg' -Addresses @('192.0.2.77'))
        } finally {
            $gone = @(Remove-ViaRouter -Interface 'no-such-dante-leg' -Addresses @('192.0.2.77'))
        }
        $lan.NextHop -match '^\d+\.\d+\.\d+\.\d+$' -and $made.Count -eq 1 -and (Same $stores @(1, 1)) -and
        $problems.Count -eq 0 -and $again.Count -eq 0 -and (Same $gone @('removed 2 host routes to 192.0.2.77')) -and
        @(Get-NetRoute -DestinationPrefix '192.0.2.77/32' -ErrorAction SilentlyContinue).Count -eq 0
    }
    Check 'the real QoS store: a changed cap is found, uninstall removes the cap' {
        Set-NetQosPolicy -Name $script:MdnsCap -ThrottleRateActionBitsPerSecond 400000 -Confirm:$false
        $changed = @(Get-MdnsCapProblems)
        $out = Uninstall-DanteLeg
        $changed.Count -eq 1 -and $changed[0] -match 'rate=400000' -and (Last $out) -eq 0 -and
        @(Get-NetQosPolicy -Name $script:MdnsCap -ErrorAction SilentlyContinue).Count -eq 0
    }
    Check 'the real QoS store: the one-leg cap alone installs, reads back and goes, no rule made' {
        $alias = $script:RunnerAlias
        if ($alias -eq '') { throw 'no runner adapter: the first real check did not find one' }
        $out = Install-MdnsCapOnly -Interface $alias
        $again = Install-MdnsCapOnly -Interface $alias
        $problems = @(Get-MdnsCapProblems)
        # The runner adapter's own ms_pacer binding decides the exit code.
        $pacer = [int](@(Get-PacerProblems -Interface $alias).Count -gt 0)
        $check = Test-MdnsCapOnly -Interface $alias
        $caps = @(Get-NetQosPolicy -Name $script:MdnsCap -ErrorAction SilentlyContinue).Count
        foreach ($line in @($out) + @($check) + $problems) { Write-Host "     $line" }
        $removed = Uninstall-MdnsCapOnly
        $problems.Count -eq 0 -and $caps -eq 1 -and (Last $out) -eq $pacer -and (Last $again) -eq $pacer -and
        (Last $check) -eq $pacer -and (Last $removed) -eq 0 -and
        @(Get-NetQosPolicy -Name $script:MdnsCap -ErrorAction SilentlyContinue).Count -eq 0 -and
        @(Get-NetFirewallRule -Group $script:Group -ErrorAction SilentlyContinue).Count -eq 0
    }
} finally {
    Get-NetFirewallRule -Group $script:Group -ErrorAction SilentlyContinue | Remove-NetFirewallRule
    if (@(Get-NetQosPolicy -Name $script:MdnsCap -ErrorAction SilentlyContinue).Count -gt 0) {
        Remove-NetQosPolicy -Name $script:MdnsCap -Confirm:$false
    }
}
Check 'the test group and the test cap are gone from the runner' {
    @(Get-NetFirewallRule -Group $script:Group -ErrorAction SilentlyContinue).Count -eq 0 -and
    @(Get-NetQosPolicy -Name $script:MdnsCap -ErrorAction SilentlyContinue).Count -eq 0
}

Write-Host "$($script:passed) passed, $($script:failed) failed"
if ($script:failed -gt 0) { exit 1 }
exit 0
