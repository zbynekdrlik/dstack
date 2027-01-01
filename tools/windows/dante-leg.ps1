# SPDX-License-Identifier: MIT OR Apache-2.0
#
# The generic Dante-leg filter for a Windows PC (dstack #264,
# docs/two-networks.md): one firewall rule group, "dstack Dante leg", bound to
# the PC's Dante adapter only, identical on every PC and never edited per
# device or per direction. Every device of ours binds fixed ports from its slot
# inside the dstack flow range below, so the group names no device.
#
# The firewall stays on with default Allow in and out on every profile. An
# explicit Block rule beats every Allow rule on Windows, so the group is Block
# rules for everything that is not Dante on the Dante adapter (the complement
# of the sets below), never Allow rules:
#   - TCP in, except local 22 (ssh) and 8092 (the remoteos MCP) (owner,
#     13.11.2026, #239) and 8898 (dsync's status, read by dsync's node watch
#     on dev1 from every node: dsync#179, #264); TCP out, except to remote 22
#     and 8092 (an admin host reaching another PC), never to 8898 (served
#     here, never asked of another PC). A reply on an accepted connection is
#     not filtered: the firewall is stateful.
#   - UDP in, except to Dante's ports (Audinate's published ones and the
#     dstack flow range) and to Dante's multicast groups; on the OS's
#     ephemeral ports (49152-65535) only from remote port 5353 (the unicast
#     mDNS answers to a query sent to the group).
#   - UDP out, except to Dante's ports; from a Dante port also to an
#     asker's ephemeral port 32768-65535 (our devices' answers), and from
#     an audio port to any port (its receiver names it, #744). Two rules
#     (dstack #609: only Dante traffic on the Dante VLAN, both directions).
#   - UDP in and out of Windows' own services' host and Bonjour's mDNS host
#     (svchost.exe: mDNS, LLMNR, SSDP, WS-Discovery, the DHCP client;
#     mDNSResponder.exe), so no non-Dante service announces or answers on the
#     Dante leg. The Dante leg's address is static (docs/two-networks.md).
# IGMP and ICMP are not filtered (no rule names them).
#
# The leg carries only Dante, with no per-protocol exception (owner,
# 18.12.2026, #627). Everything else between this PC and a Dante-only PC (one
# whose only address is on the Dante VLAN: the FOH PC, mbc, dsg) goes through
# the router. A Dante-only PC's address is on-link on the Dante leg, so what
# this PC starts toward it (MIDI, OSC, a web UI) would leave by the leg and be
# dropped there. -ViaRouter names those PCs' addresses (site data, never in
# this file): install keeps one host route to each, <address>/32 via the
# LAN's gateway, in the active and the persistent store, before the group is
# made; check fails when one is missing, or when an unbound connection to the
# address would still leave by the leg. A socket bound to the Dante address
# keeps the leg (strong host send): Dante itself never takes these routes.
#
# The host's own mDNS out is capped (dstack #288): Windows Firewall cannot
# limit a rate, so a QoS policy, "dstack Dante leg mDNS cap", throttles UDP to
# 224.0.0.251:5353 to 200 kbit/s, so no program on the PC floods the Dante
# VLAN even with no switch cap. Unlike Linux's cap (50 datagrams/s, dropped
# past a burst of 200, on the Dante leg only) it counts bits and queues:
# about 50 datagrams/s of 500 bytes, 250/s of small queries (100 bytes on the
# wire), and a sender past it waits instead of losing datagrams. A QoS policy
# has no adapter condition: the cap holds on every adapter (only the Dante
# leg carries much mDNS on our PCs). The QoS
# Packet Scheduler (ms_pacer) applies it: the check fails when the Dante
# adapter has that binding switched off. A Realtek Virtual Adapter (a VLAN
# leg) has no such binding; the base adapter's applies the cap there
# (measured 14.11.2026: 600 datagrams through such a leg left at 46/s under a
# 200 kbit/s policy, against all at once without it).
#
# Modes (from an elevated Windows PowerShell 5.1):
#   dante-leg.ps1 -InterfaceAlias <Dante adapter> [-RemoveGroup dstack155]
#       install: the group and the mDNS cap are removed and created again
#       (idempotent), every rule and the cap read back; -RemoveGroup also
#       removes a PC's earlier per-box group
#   dante-leg.ps1 -Mode check -InterfaceAlias <Dante adapter>
#       exit 0 when the group and the cap on the PC are exactly this script's,
#       else 1
#   dante-leg.ps1 -Mode uninstall [-InterfaceAlias <Dante adapter> -ViaRouter <address>,...]
#       (-InterfaceAlias is required with -ViaRouter)
#       removes the group and the cap, and the host routes to the addresses
#       via the LAN's gateway (one by another gateway stays, named)
#   -ViaRouter <address>,... (install and check): the Dante-only PCs'
#       addresses on the Dante leg's subnet; their host routes via the LAN
#       are installed (first) and checked with the group
# The script never changes the firewall profiles; a profile that is off is
# reported (exit 1): the group does nothing there.
#
# The cap alone, for a one-leg PC (#288): a PC whose one adapter is both its
# Dante leg and its LAN (a Dante-subnet address with the gateway) cannot take
# the group, whose Block rules would cut its LAN. These modes create, check
# or remove only the QoS policy above; they never create, change, read or
# remove a firewall rule (the firewall profiles are not read either):
#   dante-leg.ps1 -Mode mdns-cap -InterfaceAlias <the one adapter>
#       the cap removed and created again (idempotent) and read back; the
#       adapter's QoS Packet Scheduler binding is checked
#   dante-leg.ps1 -Mode mdns-cap-check -InterfaceAlias <the one adapter>
#       exit 0 when the cap is exactly this script's and the binding is on
#   dante-leg.ps1 -Mode mdns-cap-remove
#       removes the cap only (on a PC with the group, use uninstall)
#
# The 5353 rule (dstack #612, owner 18.12.2026: only approved programs on
# the Dante leg). The group above opens UDP 5353 on the leg to every
# program, and a program that binds the leg's address can announce there
# (resolume-snv: an NDI runtime started before the LAN's lease). A group of
# its own, "dstack Dante leg mDNS hub" (the leg group's rule count, read by
# songplayer's environment gate and dstack's leg check, stays), holds four
# Block rules on the Dante adapter, UDP to and from port 5353 in and out,
# each with a LocalUser SDDL that excepts the PC's mDNS hub (the dmdns
# service, every dstack device's records and lookups since v0.6.301) and
# Audinate's mDNS service (DanteDiscovery: Dante Controller's and DVS's
# discovery) by their service SIDs: every other program is refused 5353 on
# the leg.
#   dante-leg.ps1 -Mode mdns-hub -InterfaceAlias <Dante adapter>
#       refuses, changing nothing, unless the dmdns service runs with an
#       unrestricted service SID (dmdns service install sets it) and
#       dtray-cli --print (%ProgramFiles%\dstack, or -DtrayCli <path>)
#       lists at least one device, every device line ending "mDNS via
#       service" (a device on its own mDNS would be cut off the network);
#       then it sets each other excepted service's SID type unrestricted
#       where it is not, and restarts that service (a running service
#       carries its SID only from its next start; a type set by hand
#       needs that restart by hand), and the group is removed and
#       created again, read back
#   dante-leg.ps1 -Mode mdns-hub-check -InterfaceAlias <Dante adapter>
#       exit 0 when the group is exactly this script's for the services
#       installed now, the same conditions hold and every excepted
#       service's SID type is unrestricted
#   dante-leg.ps1 -Mode mdns-hub-remove
#       removes that group only (uninstall removes it too)
#
# The sets are read by crates/dstack/tests/it/dante_leg.rs, which checks them
# against the ports the code binds: change both together.

[CmdletBinding()]
param(
    [ValidateSet('install', 'check', 'uninstall', 'mdns-cap', 'mdns-cap-check', 'mdns-cap-remove',
        'mdns-hub', 'mdns-hub-check', 'mdns-hub-remove')]
    [string]$Mode = 'install',
    [string]$InterfaceAlias = '',
    [string[]]$RemoveGroup = @(),
    [string[]]$ViaRouter = @(),
    # dtray-cli for the 5353 rule's gate, when not in %ProgramFiles%\dstack.
    [string]$DtrayCli = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

$script:Group = 'dstack Dante leg'
# The QoS policy capping the host's own mDNS out (dstack #288).
$script:MdnsCap = 'dstack Dante leg mDNS cap'
$script:MdnsGroup = '224.0.0.251'
$script:MdnsPort = 5353
# 50 datagrams/s of about 500 bytes.
$script:MdnsCapBitsPerSecond = 200000

# Dante's ports and the dstack flow range: PTP 319/320, multicast audio 4321,
# every slot's ARC 4440-4471 and flow control 4455-4486 (Audinate's 4440,
# 4444, 4455 inside), mDNS 5353, the info ports 8700-8708 (8702/8708
# groups), every slot's CMC 8800-8831, Audinate's unicast audio 14336-14591
# (Dante Virtual Soundcard), and the dstack flow range (slot k: RX
# 29800+64k..+31, TX the next 32, and its resend port 31848+k, dstack #524).
$script:DanteUdpPorts = @('319-320', '4321', '4440-4486', '5353', '8700-8708', '8800-8831', '14336-14591', '29800-31879')
# The ranges of these that unicast audio is sent from: Dante Virtual
# Soundcard's and our devices' flow range (whole, with the RX ports our
# keepalives leave from, and the resend ports). Each is written exactly as in
# DanteUdpPorts: the rule below leaves them out by their text. The receiver names the port an
# audio flow goes to, and no upper end of that is known: a Yamaha card names
# one two higher at each new subscription (dstack #744).
$script:AudioUdpPorts = @('14336-14591', '29800-31879')
# Dante's multicast groups: link-local, PTP's 224.0.1.129-132, multicast audio.
$script:DanteGroups = @('224.0.0.0-224.0.0.255', '224.0.1.129-224.0.1.132', '239.0.0.0-239.255.255.255')
# Remote access on the Dante address (owner, 13.11.2026, #239).
$script:RemoteTcpPorts = @('22', '8092')
# Served on this PC, never asked of another (TCP in only, #264): dsync's
# status, read by dsync's node watch on dev1 (dsync#179).
$script:InboundTcpPorts = @('8898')
# The OS's ephemeral ports, and the remote port whose UDP may reach them
# unasked: a device's unicast mDNS answer to a query sent to the group.
$script:EphemeralPorts = @('49152-65535')
$script:MdnsSourcePorts = @('5353')
# An asker's ephemeral port (Linux 32768-60999, Windows 49152-65535): our
# devices' answers from a Dante port go there (dstack #609).
$script:AskerPorts = @('32768-65535')
# Non-Dante programs that announce or answer on every adapter.
$script:MdnsPrograms = @(
    '%SystemRoot%\System32\svchost.exe',
    '%ProgramFiles%\Bonjour\mDNSResponder.exe',
    '%ProgramFiles(x86)%\Bonjour\mDNSResponder.exe'
)
# The 5353 rule's group (dstack #612) and the services it excepts by their
# service SIDs: the PC's mDNS hub, which must run, and Audinate's mDNS
# service, excepted when installed.
$script:HubGroup = 'dstack Dante leg mDNS hub'
$script:HubService = 'dmdns'
$script:MdnsServices = @('dmdns', 'DanteDiscovery')
# dtray's console twin: each device line ends with how its mDNS runs.
# Not named as the parameter: that is the same script-scope variable, and the
# default would replace what the caller gave.
$script:DtrayExe = "$env:ProgramFiles\dstack\dtray-cli.exe"

# ---------------------------------------------------------------- pure layer

# '<a>-<b>' or '<a>' as two numbers.
function ConvertTo-Span {
    param([Parameter(Mandatory)][string]$Text, [Parameter(Mandatory)][scriptblock]$Parse)
    $parts = $Text -split '-'
    if ($parts.Count -gt 2) { throw "not a range: '$Text'" }
    $first = & $Parse $parts[0]
    $last = if ($parts.Count -eq 2) { & $Parse $parts[1] } else { $first }
    if ($last -lt $first) { throw "a range that ends before it starts: '$Text'" }
    , @($first, $last)
}

# The spans of $Lo..$Hi not in $Taken (sorted, merged), as [first, last] pairs.
function Get-Gaps {
    param([Parameter(Mandatory)][object[]]$Taken, [double]$Lo, [double]$Hi)
    $sorted = @($Taken | Sort-Object { $_[0] })
    $gaps = New-Object System.Collections.ArrayList
    $next = $Lo
    foreach ($span in $sorted) {
        if ($span[0] -gt $next) { [void]$gaps.Add(@($next, ($span[0] - 1))) }
        if ($span[1] + 1 -gt $next) { $next = $span[1] + 1 }
    }
    if ($next -le $Hi) { [void]$gaps.Add(@($next, $Hi)) }
    # Each pair as one object (a bare array would be unrolled into its ends).
    foreach ($gap in $gaps.ToArray()) { , $gap }
}

# The ports 1-65535 not in $Ports (each '<n>' or '<a>-<b>'), as the firewall's
# LocalPort/RemotePort list.
function Get-PortComplement {
    param([Parameter(Mandatory)][string[]]$Ports)
    $parse = { param($t) $n = [int]$t; if ($n -lt 1 -or $n -gt 65535) { throw "not a port: '$t'" }; [double]$n }
    $taken = @($Ports | ForEach-Object { , (ConvertTo-Span -Text $_ -Parse $parse) })
    @(Get-Gaps -Taken $taken -Lo 1 -Hi 65535 | ForEach-Object {
            if ($_[0] -eq $_[1]) { '{0}' -f [int]$_[0] } else { '{0}-{1}' -f [int]$_[0], [int]$_[1] }
        })
}

function ConvertTo-IPv4Number {
    param([Parameter(Mandatory)][string]$Text)
    $ip = [System.Net.IPAddress]::Parse($Text)
    $b = $ip.GetAddressBytes()
    if ($b.Count -ne 4) { throw "not an IPv4 address: '$Text'" }
    [double]$b[0] * 16777216 + [double]$b[1] * 65536 + [double]$b[2] * 256 + [double]$b[3]
}

function ConvertFrom-IPv4Number {
    param([double]$Number)
    $n = [uint64]$Number
    '{0}.{1}.{2}.{3}' -f (($n -shr 24) -band 255), (($n -shr 16) -band 255), (($n -shr 8) -band 255), ($n -band 255)
}

# The IPv4 addresses not in $Ranges (each '<a>-<b>' or one address), as the
# firewall's LocalAddress list.
function Get-AddressComplement {
    param([Parameter(Mandatory)][string[]]$Ranges)
    $parse = { param($t) ConvertTo-IPv4Number -Text $t }
    $taken = @($Ranges | ForEach-Object { , (ConvertTo-Span -Text $_ -Parse $parse) })
    @(Get-Gaps -Taken $taken -Lo 0 -Hi 4294967295 | ForEach-Object {
            '{0}-{1}' -f (ConvertFrom-IPv4Number $_[0]), (ConvertFrom-IPv4Number $_[1])
        })
}

# The group's rules, each a hashtable of New-NetFirewallRule's parameters
# (without the adapter, the group and the action, which every rule shares).
function Get-DanteLegRules {
    $rules = New-Object System.Collections.ArrayList
    [void]$rules.Add([ordered]@{
            DisplayName = "$($script:Group): TCP in"
            Direction   = 'Inbound'; Protocol = 'TCP'
            LocalPort   = Get-PortComplement -Ports (@($script:RemoteTcpPorts) + @($script:InboundTcpPorts))
        })
    [void]$rules.Add([ordered]@{
            DisplayName = "$($script:Group): TCP out"
            Direction   = 'Outbound'; Protocol = 'TCP'
            RemotePort  = Get-PortComplement -Ports $script:RemoteTcpPorts
        })
    # The rules' conditions are ANDed, so two: every port but Dante's and
    # the ephemeral ones from anywhere, the ephemeral ones from anything but
    # remote port 5353.
    [void]$rules.Add([ordered]@{
            DisplayName  = "$($script:Group): UDP in"
            Direction    = 'Inbound'; Protocol = 'UDP'
            LocalPort    = Get-PortComplement -Ports (@($script:DanteUdpPorts) + @($script:EphemeralPorts))
            LocalAddress = Get-AddressComplement -Ranges $script:DanteGroups
        })
    [void]$rules.Add([ordered]@{
            DisplayName  = "$($script:Group): UDP in, ephemeral ports"
            Direction    = 'Inbound'; Protocol = 'UDP'
            LocalPort    = $script:EphemeralPorts
            RemotePort   = Get-PortComplement -Ports $script:MdnsSourcePorts
            LocalAddress = Get-AddressComplement -Ranges $script:DanteGroups
        })
    # UDP out is an allow list too (dstack #609, owner 15.12.2026: only
    # Dante traffic on the Dante VLAN): every remote port but Dante's,
    # whatever the address (a group is no pass by itself: SSDP, LLMNR,
    # WS-Discovery to their groups are blocked; every Dante group flow uses
    # a Dante port). No DHCP exception: a Windows leg is static, and the
    # DHCP client (svchost.exe, from local port 68) is blocked on the leg by
    # both the svchost program rule (Block, UDP in and out) and this rule. A reply to a datagram that came in (an
    # ARC or info answer to Dante Controller's ephemeral port, a unicast
    # mDNS answer) belongs to the inbound flow and passes (stateful).
    # Two rules, as Linux's `dport @dante_udp` or `sport @dante_udp dport
    # 32768-65535`: from a non-Dante local port, every remote port but
    # Dante's; from a Dante port, also an asker's ephemeral port
    # (32768-65535, both OSes' ranges: our devices' answers) passes. The
    # audio ports are in neither rule: what leaves from them goes to the port
    # its receiver named, whatever it is (#744; Windows would drop it without
    # a word). Linux keeps the groups out of this; here a program bound to an
    # audio port could reach one, which would take a thirteenth rule (the
    # group's rules are counted by others); `dleg` decides who may send.
    [void]$rules.Add([ordered]@{
            DisplayName = "$($script:Group): UDP out"
            Direction   = 'Outbound'; Protocol = 'UDP'
            LocalPort   = Get-PortComplement -Ports $script:DanteUdpPorts
            RemotePort  = Get-PortComplement -Ports $script:DanteUdpPorts
        })
    [void]$rules.Add([ordered]@{
            DisplayName = "$($script:Group): UDP out, from Dante's ports"
            Direction   = 'Outbound'; Protocol = 'UDP'
            LocalPort   = @($script:DanteUdpPorts | Where-Object { $_ -notin $script:AudioUdpPorts })
            RemotePort  = Get-PortComplement -Ports (@($script:DanteUdpPorts) + @($script:AskerPorts))
        })
    foreach ($program in $script:MdnsPrograms) {
        $leaf = Split-Path -Leaf $program
        $where = if ($program -like '*(x86)*') { ' (x86)' } else { '' }
        foreach ($dir in 'Inbound', 'Outbound') {
            [void]$rules.Add([ordered]@{
                    DisplayName = "$($script:Group): $leaf$where UDP $($dir.ToLower())"
                    Direction   = $dir; Protocol = 'UDP'
                    Program     = $program
                })
        }
    }
    $rules.ToArray()
}

# The mDNS cap: New-NetQosPolicy's parameters.
function Get-MdnsCapPolicy {
    [ordered]@{
        Name                            = $script:MdnsCap
        IPProtocolMatchCondition        = 'UDP'
        IPDstPrefixMatchCondition       = "$($script:MdnsGroup)/32"
        IPDstPortMatchCondition         = $script:MdnsPort
        ThrottleRateActionBitsPerSecond = $script:MdnsCapBitsPerSecond
        NetworkProfile                  = 'All'
    }
}

# What the cap must read back as (Get-NetQosPolicy's fields), one line.
function Format-QosShape {
    param([string]$Protocol, [string]$DstPrefix, [string]$PortStart, [string]$PortEnd, [string]$Rate, [string]$NetProfile)
    'proto={0}|dst={1}|ports={2}-{3}|rate={4}|profile={5}' -f $Protocol, $DstPrefix, $PortStart, $PortEnd, $Rate, $NetProfile
}

function Get-ExpectedQosShape {
    # Get-NetQosPolicy gives a /32 prefix back as the bare address.
    Format-QosShape -Protocol 'UDP' -DstPrefix $script:MdnsGroup -PortStart "$($script:MdnsPort)" `
        -PortEnd "$($script:MdnsPort)" -Rate "$($script:MdnsCapBitsPerSecond)" -NetProfile 'All'
}

# What a rule on the PC must read back as: its filters, in the form
# Get-NetFirewall*Filter gives them, as one comparable line.
function Format-RuleShape {
    param(
        [string]$Direction, [string]$Protocol, [object]$LocalPort, [object]$RemotePort,
        [object]$LocalAddress, [object]$RemoteAddress, [string]$Program, [string]$Interface
    )
    $list = { param($v) if ($null -eq $v -or "$v" -eq '' -or "$v" -eq 'Any') { 'Any' } else { (@($v) | ForEach-Object { "$_" }) -join ',' } }
    '{0}|{1}|lp={2}|rp={3}|la={4}|ra={5}|prog={6}|if={7}' -f $Direction, $Protocol, (& $list $LocalPort),
    (& $list $RemotePort), (& $list $LocalAddress), (& $list $RemoteAddress), (& $list $Program), $Interface
}

function Get-ExpectedShape {
    param([Parameter(Mandatory)]$Rule, [Parameter(Mandatory)][string]$Interface)
    $get = { param($k) if ($Rule.Contains($k)) { $Rule[$k] } else { $null } }
    Format-RuleShape -Direction $Rule.Direction -Protocol $Rule.Protocol -LocalPort (& $get 'LocalPort') `
        -RemotePort (& $get 'RemotePort') -LocalAddress (& $get 'LocalAddress') `
        -RemoteAddress (& $get 'RemoteAddress') -Program (& $get 'Program') `
        -Interface $Interface
}

# ------------------------------------------------------------------ the PC

# The rule on the PC as a shape line (Format-RuleShape).
function Get-InstalledShape {
    param([Parameter(Mandatory)]$Installed)
    $port = $Installed | Get-NetFirewallPortFilter
    $addr = $Installed | Get-NetFirewallAddressFilter
    $app = $Installed | Get-NetFirewallApplicationFilter
    $if = $Installed | Get-NetFirewallInterfaceFilter
    Format-RuleShape -Direction "$($Installed.Direction)" -Protocol "$($port.Protocol)" `
        -LocalPort $port.LocalPort -RemotePort $port.RemotePort -LocalAddress $addr.LocalAddress `
        -RemoteAddress $addr.RemoteAddress `
        -Program $app.Program -Interface ((@($if.InterfaceAlias) | ForEach-Object { "$_" }) -join ',')
}

# Problems with the group on the PC against Get-DanteLegRules, one line each
# (none: the group is this script's). Every rule must read back enabled
# ($Enabled 'True'; the tests install a disabled copy on a CI runner).
function Get-GroupProblems {
    param([Parameter(Mandatory)][string]$Interface, [string]$Enabled = 'True')
    $problems = New-Object System.Collections.ArrayList
    $installed = @(Get-NetFirewallRule -Group $script:Group -ErrorAction SilentlyContinue)
    $wanted = Get-DanteLegRules
    if ($installed.Count -ne $wanted.Count) {
        [void]$problems.Add("the group holds $($installed.Count) rules, not $($wanted.Count)")
    }
    foreach ($rule in $wanted) {
        $found = @($installed | Where-Object { $_.DisplayName -eq $rule.DisplayName })
        if ($found.Count -ne 1) {
            [void]$problems.Add("'$($rule.DisplayName)': $($found.Count) rules with that name")
            continue
        }
        $r = $found[0]
        if ("$($r.Enabled)" -ne $Enabled -or "$($r.Action)" -ne 'Block') {
            [void]$problems.Add("'$($rule.DisplayName)': enabled $($r.Enabled), action $($r.Action)")
        }
        $want = Get-ExpectedShape -Rule $rule -Interface $Interface
        $have = Get-InstalledShape -Installed $r
        if ($have -ne $want) {
            [void]$problems.Add("'$($rule.DisplayName)': reads '$have', not '$want'")
        }
    }
    $problems.ToArray()
}

# Problems with the mDNS cap on the PC, one line each (none: it is this
# script's).
function Get-MdnsCapProblems {
    $found = @(Get-NetQosPolicy -Name $script:MdnsCap -ErrorAction SilentlyContinue)
    if ($found.Count -ne 1) { return @("the mDNS cap '$($script:MdnsCap)': $($found.Count) QoS policies with that name") }
    $p = $found[0]
    $have = Format-QosShape -Protocol "$($p.IPProtocolMatchCondition)" -DstPrefix "$($p.IPDstPrefixMatchCondition)" `
        -PortStart "$($p.IPDstPortStartMatchCondition)" -PortEnd "$($p.IPDstPortEndMatchCondition)" `
        -Rate "$($p.ThrottleRateAction)" -NetProfile "$($p.NetworkProfile)"
    $want = Get-ExpectedQosShape
    if ($have -ne $want) { return @("the mDNS cap '$($script:MdnsCap)': reads '$have', not '$want'") }
    @()
}

# The QoS Packet Scheduler switched off on the Dante adapter: the cap does
# nothing there. No binding at all (a VLAN adapter) is no problem: the base
# adapter's scheduler applies it.
function Get-PacerProblems {
    param([Parameter(Mandatory)][string]$Interface)
    $off = @(Get-NetAdapterBinding -Name $Interface -ComponentID ms_pacer -ErrorAction SilentlyContinue |
        Where-Object { "$($_.Enabled)" -ne 'True' })
    if ($off.Count -gt 0) {
        return @("the QoS Packet Scheduler (ms_pacer) is off on '$Interface': the mDNS cap does nothing there")
    }
    @()
}

# Creates the mDNS cap again (an earlier one of that name removed first).
function Install-MdnsCap {
    $old = @(Get-NetQosPolicy -Name $script:MdnsCap -ErrorAction SilentlyContinue)
    if ($old.Count -gt 0) { Remove-NetQosPolicy -Name $script:MdnsCap -Confirm:$false }
    $params = Get-MdnsCapPolicy
    try {
        [void](New-NetQosPolicy @params)
    } catch {
        throw "the mDNS cap '$($script:MdnsCap)' was not created ($($_.Exception.Message))"
    }
    "mDNS cap '$($script:MdnsCap)': UDP to $($script:MdnsGroup):$($script:MdnsPort) at $($script:MdnsCapBitsPerSecond) bit/s"
}

# A firewall profile that is off, one line each: the group does nothing there.
function Get-ProfileProblems {
    @(Get-NetFirewallProfile -PolicyStore ActiveStore | Where-Object { "$($_.Enabled)" -ne 'True' } | ForEach-Object {
            "the firewall profile '$($_.Name)' is off: the group does nothing there"
        })
}

function Assert-Adapter {
    param([string]$Interface)
    if ($Interface -eq '') { throw '-InterfaceAlias <the Dante adapter> is required' }
    # The cmdlets read * ? [ as wildcards: such a name could match several.
    if ($Interface -match '[\*\?\[\]]') { throw "an adapter name with a wildcard character: '$Interface'" }
    $adapter = @(Get-NetAdapter | Where-Object { $_.Name -eq $Interface })
    if ($adapter.Count -ne 1) { throw "no network adapter named '$Interface'" }
}

# The LAN's IPv4 default route: the one Windows takes, the lowest route plus
# interface metric, on an adapter other than the Dante leg (#627). Ties sort by
# interface index and gateway, so the order is the same on every run
# (Sort-Object is not stable in Windows PowerShell 5.1). Throws
# when there is none: a host route via the router needs the LAN's gateway.
function Get-LanRoute {
    param([string]$Interface = '')
    $routes = @(Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' -PolicyStore ActiveStore -ErrorAction SilentlyContinue |
            Where-Object { $_.InterfaceAlias -ne $Interface -and $_.NextHop -ne '0.0.0.0' } |
            Sort-Object { [int]$_.RouteMetric + [int]$_.InterfaceMetric }, InterfaceIndex, NextHop)
    if ($routes.Count -eq 0) { throw "no IPv4 default route outside '$Interface': -ViaRouter needs the LAN's gateway" }
    $total = { param($r) [int]$r.RouteMetric + [int]$r.InterfaceMetric }
    if ($routes.Count -gt 1 -and (& $total $routes[0]) -eq (& $total $routes[1]) -and
        ($routes[0].InterfaceIndex -ne $routes[1].InterfaceIndex -or $routes[0].NextHop -ne $routes[1].NextHop)) {
        throw "two IPv4 default routes outside '$Interface' have the same metric ($($routes[0].NextHop) on '$($routes[0].InterfaceAlias)', $($routes[1].NextHop) on '$($routes[1].InterfaceAlias)'): -ViaRouter cannot tell which one Windows takes"
    }
    $routes[0]
}

# Refuses a -ViaRouter token that is not a dotted IPv4 address (four
# numbers 0-255), before anything is changed or removed.
function Assert-IPv4Text {
    param([string[]]$Addresses = @())
    foreach ($a in @($Addresses)) {
        $parts = @("$a" -split '\.')
        $bad = $parts.Count -ne 4 -or @($parts | Where-Object { $_ -notmatch '^\d{1,3}$' -or [int]$_ -gt 255 }).Count -gt 0
        if ($bad) { throw "-ViaRouter: not an IPv4 address: '$a'" }
    }
}

# Refuses -ViaRouter addresses that are not dotted IPv4, are the leg's own,
# or lie outside the Dante leg's subnet (a route to them would change
# nothing there). Nothing is changed before this passes.
function Assert-ViaRouter {
    param([Parameter(Mandatory)][string]$Interface, [string[]]$Addresses = @())
    if (@($Addresses).Count -eq 0) { return }
    Assert-IPv4Text -Addresses $Addresses
    $legs = @(Get-NetIPAddress -InterfaceAlias $Interface -AddressFamily IPv4 -ErrorAction SilentlyContinue)
    foreach ($a in @($Addresses)) {
        $n = ConvertTo-IPv4Number -Text $a
        $on = $false
        foreach ($leg in $legs) {
            if ($leg.IPAddress -eq $a) { throw "-ViaRouter: '$a' is the Dante leg's own address" }
            $size = [math]::Pow(2, 32 - [int]$leg.PrefixLength)
            $net = [math]::Floor((ConvertTo-IPv4Number -Text $leg.IPAddress) / $size) * $size
            if ($n -ge $net -and $n -lt $net + $size) { $on = $true }
        }
        if (-not $on) { throw "-ViaRouter: '$a' is not on the subnet of '$Interface'" }
    }
}

# The host routes <address>/32 of one store, split into ours (via the LAN's
# gateway on its adapter) and the others.
function Get-HostRoutes {
    param([Parameter(Mandatory)][string]$Address, [Parameter(Mandatory)][string]$Store, [Parameter(Mandatory)]$Lan)
    $have = @(Get-NetRoute -AddressFamily IPv4 -DestinationPrefix "$Address/32" -PolicyStore $Store -ErrorAction SilentlyContinue)
    $isOurs = { param($r) $r.InterfaceIndex -eq $Lan.InterfaceIndex -and $r.NextHop -eq $Lan.NextHop }
    [pscustomobject]@{
        All    = $have
        Ours   = @($have | Where-Object { & $isOurs $_ })
        Others = @($have | Where-Object { -not (& $isOurs $_) })
    }
}

# Keeps one host route <address>/32 via the LAN's gateway in the active and
# the persistent store for each address. Ours is made first, then a route of
# that prefix by another adapter or gateway is removed, so a refused route
# changes nothing. Windows makes a persistent route only together with the
# active one (New-NetRoute without -PolicyStore; `-PolicyStore
# PersistentStore` alone is "Invalid parameter", read on Windows 11
# 18.12.2026), so a missing persistent one is made again with both.
# Output: report lines.
function Install-ViaRouter {
    param([Parameter(Mandatory)][string]$Interface, [string[]]$Addresses = @())
    if (@($Addresses).Count -eq 0) { return }
    $lan = Get-LanRoute -Interface $Interface
    foreach ($a in @($Addresses)) {
        $act = Get-HostRoutes -Address $a -Store 'ActiveStore' -Lan $lan
        $per = Get-HostRoutes -Address $a -Store 'PersistentStore' -Lan $lan
        $how = @{ AddressFamily = 'IPv4'; DestinationPrefix = "$a/32"; InterfaceIndex = $lan.InterfaceIndex; NextHop = $lan.NextHop }
        if ($per.Ours.Count -eq 0) {
            $hadActive = $act.Ours.Count -gt 0
            if ($hadActive) { $act.Ours | Remove-NetRoute -Confirm:$false }
            try { [void](New-NetRoute @how) }
            catch {
                # A refused call may have made one store's route: none of it
                # stays, and an active route that was there comes back.
                $why = $_.Exception.Message
                foreach ($store in 'ActiveStore', 'PersistentStore') {
                    (Get-HostRoutes -Address $a -Store $store -Lan $lan).Ours | Remove-NetRoute -Confirm:$false
                }
                if ($hadActive) {
                    [void](New-NetRoute @how -PolicyStore ActiveStore)
                    throw "the host route to $a was not made persistent ($why); the active one is as before"
                }
                throw "the host route to $a was not made ($why); no route of ours is left"
            }
            "host route $a/32 via $($lan.NextHop) on '$($lan.InterfaceAlias)' (active and persistent)"
        } elseif ($act.Ours.Count -eq 0) {
            [void](New-NetRoute @how -PolicyStore ActiveStore)
            "host route $a/32 via $($lan.NextHop) on '$($lan.InterfaceAlias)' (active; persistent was there)"
        }
        foreach ($r in @($act.Others) + @($per.Others)) {
            $r | Remove-NetRoute -Confirm:$false
            "removed a host route $a/32 via $($r.NextHop) on '$($r.InterfaceAlias)'"
        }
    }
}

# What differs from one host route per address via the LAN's gateway in both
# stores, and whether an unbound connection to each would leave by the LAN:
# one line per problem, none when all hold.
function Get-ViaRouterProblems {
    param([Parameter(Mandatory)][string]$Interface, [string[]]$Addresses = @())
    if (@($Addresses).Count -eq 0) { return }
    $lan = Get-LanRoute -Interface $Interface
    foreach ($a in @($Addresses)) {
        foreach ($store in 'ActiveStore', 'PersistentStore') {
            $h = Get-HostRoutes -Address $a -Store $store -Lan $lan
            if ($h.All.Count -ne 1 -or $h.Ours.Count -ne 1) {
                "host route $a/32 ($store): $($h.All.Count) routes, $($h.Ours.Count) via $($lan.NextHop) on '$($lan.InterfaceAlias)'; not exactly one via the LAN"
            }
        }
        $chosen = @(Find-NetRoute -RemoteIPAddress $a -ErrorAction SilentlyContinue |
                Where-Object { $_.PSObject.Properties['DestinationPrefix'] })
        $by = if ($chosen.Count -gt 0) { $chosen[0].InterfaceAlias } else { '(no route)' }
        if ($by -ne $lan.InterfaceAlias) {
            "an unbound connection to $a leaves by '$by', not the LAN's '$($lan.InterfaceAlias)'"
        }
    }
}

# Removes the host routes to the addresses via the LAN's gateway from both
# stores (none there is no error); a route of that prefix by another adapter
# or gateway is not ours and stays, named. Output: report lines.
function Remove-ViaRouter {
    param([string]$Interface = '', [string[]]$Addresses = @())
    if (@($Addresses).Count -eq 0) { return }
    Assert-IPv4Text -Addresses $Addresses
    # No LAN gateway: no route can be told ours, so none is removed.
    try { $lan = Get-LanRoute -Interface $Interface }
    catch { return "left the host routes to $(@($Addresses) -join ', '): $($_.Exception.Message)" }
    $n = 0
    foreach ($a in @($Addresses)) {
        foreach ($store in 'ActiveStore', 'PersistentStore') {
            $h = Get-HostRoutes -Address $a -Store $store -Lan $lan
            foreach ($r in $h.Ours) { $r | Remove-NetRoute -Confirm:$false; $n++ }
            foreach ($r in $h.Others) { "left a host route $a/32 via $($r.NextHop) on '$($r.InterfaceAlias)' ($store): not via the LAN's gateway" }
        }
    }
    "removed $n host routes to $(@($Addresses) -join ', ')"
}

# The report lines of $Problems and the exit code last: 0 when there are none.
function Write-Outcome {
    param([object[]]$Problems, [Parameter(Mandatory)][string]$Done)
    $all = @($Problems | Where-Object { $null -ne $_ })
    foreach ($p in $all) { "ERROR $p" }
    if ($all.Count -gt 0) { return 1 }
    $Done
    0
}

# Creates the mDNS cap again, then the group on $Interface, then removes the
# rules it held before and the groups $Remove, then reads both back. The new rules exist before any old
# one goes, so a failure part way leaves the old filter in place (the rules
# made so far are removed again). Output: report lines, the exit code last.
function Install-DanteLeg {
    # Not Mandatory: an empty name reaches Assert-Adapter, which names the switch.
    param([string]$Interface = '', [string[]]$Remove = @(), [string]$Enabled = 'True', [string[]]$Via = @())
    Assert-Adapter -Interface $Interface
    Assert-ViaRouter -Interface $Interface -Addresses $Via
    # The routes first (#627): what this PC starts toward a Dante-only PC
    # leaves by the LAN before the group blocks it on the leg.
    Install-ViaRouter -Interface $Interface -Addresses $Via
    # The cap first: a refused cap leaves the firewall group as it was.
    Install-MdnsCap
    $before = @(Get-NetFirewallRule -Group $script:Group -ErrorAction SilentlyContinue)
    $made = New-Object System.Collections.ArrayList
    try {
        foreach ($rule in Get-DanteLegRules) {
            $params = @{}
            foreach ($k in $rule.Keys) { $params[$k] = $rule[$k] }
            $new = New-NetFirewallRule @params -Group $script:Group -Action Block -Enabled $Enabled `
                -Profile Any -InterfaceAlias $Interface
            [void]$made.Add($new)
        }
    } catch {
        foreach ($r in $made) { $r | Remove-NetFirewallRule }
        throw "the group was not created ($($_.Exception.Message)); the PC's rules are as before"
    }
    if ($before.Count -gt 0) {
        $before | Remove-NetFirewallRule
        "replaced the group's $($before.Count) earlier rules"
    }
    foreach ($old in @($Remove)) {
        $rules = @(Get-NetFirewallRule -Group $old -ErrorAction SilentlyContinue)
        if ($rules.Count -gt 0) {
            $rules | Remove-NetFirewallRule
            "removed group '$old' ($($rules.Count) rules)"
        }
    }
    $problems = @(Get-GroupProblems -Interface $Interface -Enabled $Enabled) + @(Get-MdnsCapProblems) +
    @(Get-PacerProblems -Interface $Interface) + @(Get-ProfileProblems) +
    @(Get-ViaRouterProblems -Interface $Interface -Addresses $Via)
    Write-Outcome -Problems $problems -Done "installed group '$($script:Group)' on '$Interface' ($(@(Get-DanteLegRules).Count) rules), the mDNS cap and $(@($Via).Count) host routes via the LAN, read back"
}

# Whether the group on the PC is exactly the script's: report lines, the
# exit code last.
function Test-DanteLeg {
    param([string]$Interface = '', [string[]]$Via = @())
    Assert-Adapter -Interface $Interface
    Assert-ViaRouter -Interface $Interface -Addresses $Via
    $problems = @(Get-GroupProblems -Interface $Interface) + @(Get-MdnsCapProblems) +
    @(Get-PacerProblems -Interface $Interface) + @(Get-ProfileProblems) +
    @(Get-ViaRouterProblems -Interface $Interface -Addresses $Via)
    Write-Outcome -Problems $problems -Done "group '$($script:Group)' on '$Interface', the mDNS cap and $(@($Via).Count) host routes via the LAN: as this script installs them"
}

# Removes the mDNS cap (none there is no error): one report line.
function Remove-MdnsCap {
    $caps = @(Get-NetQosPolicy -Name $script:MdnsCap -ErrorAction SilentlyContinue)
    if ($caps.Count -gt 0) { Remove-NetQosPolicy -Name $script:MdnsCap -Confirm:$false }
    "removed the mDNS cap '$($script:MdnsCap)' ($($caps.Count) policies)"
}

function Uninstall-DanteLeg {
    param([string]$Interface = '', [string[]]$Via = @())
    # Checked first: a bad token or a missing adapter name removes nothing
    # (without it the LAN's route could be the Dante leg's own).
    Assert-IPv4Text -Addresses $Via
    if (@($Via).Count -gt 0 -and $Interface -eq '') { throw '-InterfaceAlias <Dante adapter> is required with -ViaRouter' }
    $rules = @(Get-NetFirewallRule -Group $script:Group -ErrorAction SilentlyContinue)
    if ($rules.Count -gt 0) { $rules | Remove-NetFirewallRule }
    "removed group '$($script:Group)' ($($rules.Count) rules)"
    Remove-HubGroup
    Remove-MdnsCap
    Remove-ViaRouter -Interface $Interface -Addresses $Via
    0
}

# The one-leg PC's cap alone (#288): no firewall cmdlet is called. Output:
# report lines, the exit code last.
function Install-MdnsCapOnly {
    param([string]$Interface = '')
    Assert-Adapter -Interface $Interface
    Install-MdnsCap
    $problems = @(Get-MdnsCapProblems) + @(Get-PacerProblems -Interface $Interface)
    Write-Outcome -Problems $problems -Done "installed the mDNS cap alone for '$Interface', read back (no firewall rule touched)"
}

function Test-MdnsCapOnly {
    param([string]$Interface = '')
    Assert-Adapter -Interface $Interface
    $problems = @(Get-MdnsCapProblems) + @(Get-PacerProblems -Interface $Interface)
    Write-Outcome -Problems $problems -Done "the mDNS cap for '$Interface': as this script installs it"
}

function Uninstall-MdnsCapOnly {
    Remove-MdnsCap
    0
}

# ------------------------------------------- the 5353 rule (dstack #612)

# The 5353 rules' LocalUser SDDL: a deny ACE per excepted service SID first
# (an access check stops at the first ACE that matches), then Everyone. A
# Block rule applies to a socket whose owner the SDDL grants: every program
# but those services.
function Get-HubSddl {
    param([string[]]$Sids = @())
    'O:LSD:' + ((@($Sids) | ForEach-Object { "(D;;CC;;;$_)" }) -join '') + '(A;;CC;;;WD)'
}

# The 5353 rules (New-NetFirewallRule's parameters but the LocalUser): UDP
# to and from port 5353, in and out.
function Get-HubRules {
    $port = @("$($script:MdnsPort)")
    @(
        [ordered]@{ DisplayName = "$($script:HubGroup): UDP out to 5353"; Direction = 'Outbound'; Protocol = 'UDP'; RemotePort = $port },
        [ordered]@{ DisplayName = "$($script:HubGroup): UDP out from 5353"; Direction = 'Outbound'; Protocol = 'UDP'; LocalPort = $port },
        [ordered]@{ DisplayName = "$($script:HubGroup): UDP in to 5353"; Direction = 'Inbound'; Protocol = 'UDP'; LocalPort = $port },
        [ordered]@{ DisplayName = "$($script:HubGroup): UDP in from 5353"; Direction = 'Inbound'; Protocol = 'UDP'; RemotePort = $port }
    )
}

# Problems with dtray's view of the PC's devices (dtray-cli --print's
# lines), one line each: none listed, or one whose mDNS does not go through
# the hub (on its own mDNS it would be cut off the network), whose status
# is unreadable or that is expected and not running (how its mDNS will run
# is not known).
function Get-DtrayViewProblems {
    param([string[]]$Lines = @())
    $all = @($Lines | Where-Object { $null -ne $_ } | ForEach-Object { "$_".TrimEnd() })
    $problems = New-Object System.Collections.ArrayList
    $devices = @($all | Where-Object { $_ -match '^[^:]+: clock ' })
    foreach ($line in $devices) {
        $name = ($line -split ':', 2)[0]
        if ($line -match '; mDNS via (\S+)$') {
            if ($Matches[1] -ne 'service') {
                [void]$problems.Add("the device '$name' has its mDNS '$($Matches[1])', not through the hub: it moves there within 10 s of dmdns running, an app older than v1.0.5 only at a restart")
            }
        } else {
            [void]$problems.Add("the device '$name' does not say how its mDNS runs (a dstack before v0.6.299): update it")
        }
    }
    foreach ($line in @($all | Where-Object { $_ -match '^[^:]+: (status unreadable|expected, not running)' })) {
        [void]$problems.Add("'$line': how its mDNS runs is not known")
    }
    if ($devices.Count -eq 0) {
        [void]$problems.Add('dtray lists no device on this PC: start its Dante apps, so their mDNS is seen going through the hub')
    }
    $problems.ToArray()
}

# The 5353 rule's shape on the PC: Format-RuleShape and its LocalUser.
function Get-ExpectedHubShape {
    param([Parameter(Mandatory)]$Rule, [Parameter(Mandatory)][string]$Interface, [Parameter(Mandatory)][string]$Sddl)
    (Get-ExpectedShape -Rule $Rule -Interface $Interface) + "|lu=$Sddl"
}

function Get-InstalledHubShape {
    param([Parameter(Mandatory)]$Installed)
    $sec = $Installed | Get-NetFirewallSecurityFilter
    (Get-InstalledShape -Installed $Installed) + "|lu=$($sec.LocalUser)"
}

# A service's SID (NT SERVICE\<name>).
function Get-ServiceSid {
    param([Parameter(Mandatory)][string]$Name)
    $account = New-Object System.Security.Principal.NTAccount("NT SERVICE\$Name")
    $account.Translate([System.Security.Principal.SecurityIdentifier]).Value
}

# The excepted services installed on the PC, in $script:MdnsServices' order.
function Get-HubServices {
    @($script:MdnsServices | Where-Object { @(Get-Service -Name $_ -ErrorAction SilentlyContinue).Count -gt 0 })
}

# Problems with the excepted services, one line each: the hub not installed,
# not running or without an unrestricted service SID (its sockets would not
# carry it, so the rule would refuse it too: dmdns service install sets
# it). Another excepted service without one is a problem for the check
# only (-ForInstall leaves it out): the install sets it and restarts the
# service (Update-ExceptedServices).
function Get-HubServiceProblems {
    param([switch]$ForInstall)
    $problems = New-Object System.Collections.ArrayList
    $hub = @(Get-Service -Name $script:HubService -ErrorAction SilentlyContinue)
    if ($hub.Count -eq 0) {
        [void]$problems.Add("the mDNS hub service '$($script:HubService)' is not installed (dmdns service install)")
    } elseif ("$($hub[0].Status)" -ne 'Running') {
        [void]$problems.Add("the mDNS hub service '$($script:HubService)' is $($hub[0].Status), not Running")
    }
    foreach ($name in @(Get-HubServices)) {
        if ($ForInstall -and $name -ne $script:HubService) { continue }
        if (-not (Test-SidUnrestricted -Name $name)) {
            if ($name -eq $script:HubService) {
                [void]$problems.Add("the mDNS hub service '$name' has no unrestricted service SID: run dmdns service install again")
            } else {
                [void]$problems.Add("the service '$name' has no unrestricted service SID: run -Mode mdns-hub again (it sets it and restarts $name)")
            }
        }
    }
    $problems.ToArray()
}

# Whether a service's SID type is unrestricted (1) in its configuration.
function Test-SidUnrestricted {
    param([Parameter(Mandatory)][string]$Name)
    $key = "HKLM:\SYSTEM\CurrentControlSet\Services\$Name"
    $type = Get-ItemProperty -Path $key -Name ServiceSidType -ErrorAction SilentlyContinue
    $null -ne $type -and [int]$type.ServiceSidType -eq 1
}

# sc.exe sidtype <name> unrestricted (its exit code checked).
function Invoke-ScSidType {
    param([Parameter(Mandatory)][string]$Name)
    $out = & sc.exe sidtype $Name unrestricted 2>&1
    if ($LASTEXITCODE -ne 0) { throw "sc.exe sidtype $Name unrestricted failed ($LASTEXITCODE): $out" }
}

# Each excepted service but the hub whose SID type is not unrestricted: set
# it, then restart the service (a running service's token carries its
# service SID only from its next start; without the restart the rule would
# refuse it too). One already unrestricted is left running: a restart of
# DanteDiscovery drops DVS's and Dante Controller's mDNS for its seconds.
# A type set by hand needs that restart by hand. One report line each.
function Update-ExceptedServices {
    foreach ($name in @(Get-HubServices | Where-Object { $_ -ne $script:HubService })) {
        if (Test-SidUnrestricted -Name $name) { continue }
        Invoke-ScSidType -Name $name
        Restart-Service -Name $name -Force
        "set the service '$name' SID type unrestricted and restarted it"
    }
}

# dtray-cli --print's stdout lines. Its log lines go to stderr, dropped:
# under 'Stop' Windows PowerShell 5.1 would end the script at the first
# one (a redirected native stderr line is an error record there).
function Get-DtrayLines {
    $ErrorActionPreference = 'Continue'
    @(& $script:DtrayExe --print 2>$null | ForEach-Object { "$_" })
}

# The gate's dtray part: dtray-cli installed, and its view's problems.
function Get-DtrayProblems {
    if (-not (Test-Path -LiteralPath $script:DtrayExe)) {
        return @("dtray-cli is not at '$($script:DtrayExe)': install dtray with it, or pass -DtrayCli <path>")
    }
    @(Get-DtrayViewProblems -Lines @(Get-DtrayLines))
}

# Problems with the 5353 rule's group on the PC against Get-HubRules for
# $Sddl, one line each.
function Get-HubGroupProblems {
    param([Parameter(Mandatory)][string]$Interface, [Parameter(Mandatory)][string]$Sddl, [string]$Enabled = 'True')
    $problems = New-Object System.Collections.ArrayList
    $installed = @(Get-NetFirewallRule -Group $script:HubGroup -ErrorAction SilentlyContinue)
    $wanted = @(Get-HubRules)
    if ($installed.Count -ne $wanted.Count) {
        [void]$problems.Add("the group '$($script:HubGroup)' holds $($installed.Count) rules, not $($wanted.Count)")
    }
    foreach ($rule in $wanted) {
        $found = @($installed | Where-Object { $_.DisplayName -eq $rule.DisplayName })
        if ($found.Count -ne 1) {
            [void]$problems.Add("'$($rule.DisplayName)': $($found.Count) rules with that name")
            continue
        }
        $r = $found[0]
        if ("$($r.Enabled)" -ne $Enabled -or "$($r.Action)" -ne 'Block') {
            [void]$problems.Add("'$($rule.DisplayName)': enabled $($r.Enabled), action $($r.Action)")
        }
        $want = Get-ExpectedHubShape -Rule $rule -Interface $Interface -Sddl $Sddl
        $have = Get-InstalledHubShape -Installed $r
        if ($have -ne $want) {
            [void]$problems.Add("'$($rule.DisplayName)': reads '$have', not '$want'")
        }
    }
    $problems.ToArray()
}

# Removes the 5353 rule's group (none there is no error): one report line.
function Remove-HubGroup {
    $rules = @(Get-NetFirewallRule -Group $script:HubGroup -ErrorAction SilentlyContinue)
    if ($rules.Count -gt 0) { $rules | Remove-NetFirewallRule }
    "removed group '$($script:HubGroup)' ($($rules.Count) rules)"
}

# The 5353 rule: refused (nothing changed) unless the hub runs with its
# service SID and dtray sees every device through the hub; then the other
# excepted services set and restarted (Update-ExceptedServices), and the
# group created again on $Interface and read back. The new rules exist
# before the old ones go. Output: report lines, the exit code last.
function Install-MdnsHub {
    param([string]$Interface = '', [string]$Enabled = 'True')
    Assert-Adapter -Interface $Interface
    $gate = @(Get-HubServiceProblems -ForInstall) + @(Get-DtrayProblems)
    if ($gate.Count -gt 0) {
        foreach ($p in $gate) { "ERROR $p" }
        "the 5353 rule was not installed: nothing changed"
        return 1
    }
    Update-ExceptedServices
    $services = @(Get-HubServices)
    $sddl = Get-HubSddl -Sids @($services | ForEach-Object { Get-ServiceSid -Name $_ })
    $before = @(Get-NetFirewallRule -Group $script:HubGroup -ErrorAction SilentlyContinue)
    $made = New-Object System.Collections.ArrayList
    try {
        foreach ($rule in Get-HubRules) {
            $params = @{}
            foreach ($k in $rule.Keys) { $params[$k] = $rule[$k] }
            $new = New-NetFirewallRule @params -Group $script:HubGroup -Action Block -Enabled $Enabled `
                -Profile Any -InterfaceAlias $Interface -LocalUser $sddl
            [void]$made.Add($new)
        }
    } catch {
        foreach ($r in $made) { $r | Remove-NetFirewallRule }
        throw "the group '$($script:HubGroup)' was not created ($($_.Exception.Message)); the PC's rules are as before"
    }
    if ($before.Count -gt 0) {
        $before | Remove-NetFirewallRule
        "replaced the group's $($before.Count) earlier rules"
    }
    $problems = @(Get-HubGroupProblems -Interface $Interface -Sddl $sddl -Enabled $Enabled) + @(Get-ProfileProblems)
    Write-Outcome -Problems $problems -Done "installed group '$($script:HubGroup)' on '$Interface' ($(@(Get-HubRules).Count) rules): UDP 5353 on the leg for $($services -join ' and ') only, read back"
}

# Whether the 5353 rule on the PC is exactly the script's for the services
# installed now, and its conditions still hold: report lines, the exit code
# last.
function Test-MdnsHub {
    param([string]$Interface = '')
    Assert-Adapter -Interface $Interface
    $services = @(Get-HubServices)
    $sddl = Get-HubSddl -Sids @($services | ForEach-Object { Get-ServiceSid -Name $_ })
    $problems = @(Get-HubGroupProblems -Interface $Interface -Sddl $sddl) + @(Get-HubServiceProblems) +
    @(Get-DtrayProblems) + @(Get-ProfileProblems)
    Write-Outcome -Problems $problems -Done "group '$($script:HubGroup)' on '$Interface': UDP 5353 on the leg for $($services -join ' and ') only, as this script installs it"
}

function Uninstall-MdnsHub {
    Remove-HubGroup
    0
}

# ---------------------------------------------------------------------- main

# Dot-sourced (the tests): define the functions only.
if ($MyInvocation.InvocationName -ne '.') {
    if ($DtrayCli -ne '') { $script:DtrayExe = $DtrayCli }
    $out = switch ($Mode) {
        'install' { Install-DanteLeg -Interface $InterfaceAlias -Remove $RemoveGroup -Via $ViaRouter }
        'check' { Test-DanteLeg -Interface $InterfaceAlias -Via $ViaRouter }
        'uninstall' { Uninstall-DanteLeg -Interface $InterfaceAlias -Via $ViaRouter }
        'mdns-cap' { Install-MdnsCapOnly -Interface $InterfaceAlias }
        'mdns-cap-check' { Test-MdnsCapOnly -Interface $InterfaceAlias }
        'mdns-cap-remove' { Uninstall-MdnsCapOnly }
        'mdns-hub' { Install-MdnsHub -Interface $InterfaceAlias }
        'mdns-hub-check' { Test-MdnsHub -Interface $InterfaceAlias }
        'mdns-hub-remove' { Uninstall-MdnsHub }
    }
    # Only the last value is the exit code; the lines before it are the report.
    $lines = @($out)
    $lines | Select-Object -SkipLast 1 | ForEach-Object { Write-Output $_ }
    exit [int]($lines | Select-Object -Last 1)
}
