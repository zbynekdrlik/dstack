# SPDX-License-Identifier: MIT OR Apache-2.0
#
# LAN self-heal for a one-NIC Windows PC with a Dante VLAN (dstack #239).
#
# The PC's one NIC carries both legs, in one of two layouts
# (docs/two-networks.md):
#   A. the LAN untagged on the physical (parent) adapter, Dante on a VLAN
#      adapter on the Dante VLAN (lanVlanId 0): the standard at SNV (owner,
#      16.11.2026, network#4), every PC;
#   B. Dante untagged on the physical adapter, the LAN on a VLAN adapter on
#      VLAN N (lanVlanId N): RETIRED (the same decision; it was a dasio
#      host's). No PC is set up in it any more; the script still repairs a PC
#      not yet moved to layout A.
# If the LAN leg dies (a vendor VLAN tool rewrote an adapter, IPv4 got
# unbound, the adapter was disabled), a headless PC loses everything it does on
# the LAN (remote desktop, NDI, web UIs, updates); only ssh and the MCP stay
# reachable on the Dante address (docs/two-networks.md). This script, run as SYSTEM by
# a scheduled task as one long-lived loop, checks the LAN leg once a minute (an
# IPv4 lease on the LAN adapter, the gateway's route through it, the gateway's
# answer); after the
# configured number of consecutive failed minutes it puts the LAN adapter
# back: enabled, its VLAN ID the config's lanVlanId (set only through the
# driver's "VLAN ID" property; without one the mismatch it reads is logged and
# nothing is guessed), IPv4 bound, DHCP on (a usable static address is kept,
# #592), and a restart of the adapter.
#
# In layout A the restart also restarts the Dante VLAN adapter on top of it (a
# few seconds of Dante, a new MAC). So it runs when a step changed something,
# or when the LAN adapter holds no lease (at most once per RestartGapMinutes);
# an adapter with a usable address is never restarted for a fault past the
# PC (a router outage), since 0.6.240 (#465).
#
# A virtual VLAN adapter (a "Realtek Virtual Adapter", the LAN in layout B) is
# NEVER disabled, enabled or restarted: Disable-NetAdapter on one (driver
# 10.4.1117.2020) bugchecked a PC (#239), and Restart-NetAdapter is a disable
# plus an enable. On such a LAN adapter the repair sets only the VLAN ID (with
# -NoRestart), the IPv4 binding and DHCP, then renews its DHCP lease; the
# skipped restart is logged, and a disabled one is reported, never enabled.
#
# 0.6.109 also had an emergency path that opened TCP on the Dante adapter while
# the LAN was down. It is gone (#239: ssh and the MCP are always reachable
# there now). A config that still carries its keys (emergencySource,
# emergencyPort, danteBlockRule) is accepted and the keys are logged as
# ignored. Every full check (the loop's first minute, every minute after a
# failed quick check, a manual run) also undoes anything that path may have left: the
# dstack155 rule it disabled (by the state file's emergencyRule, and by the
# config's danteBlockRule) is enabled again FIRST, and only then are the
# "dstack emergency" rules removed.
#
# It works only from C:\ProgramData\dstack\lan-selfheal.json and never acts
# without it. It never touches the Dante adapter: every repair step names the
# LAN adapter, a guard refuses any step aimed at the Dante adapter, and no
# repair runs unless both adapters resolve, by exact name, to two different
# interfaces.
#
# One loop, not a process a minute (#312): a new powershell.exe each minute
# imported the NetAdapter/NetTCPIP modules and ran CIM queries (~1.6 s CPU,
# ~0.5 s more in WmiPrvSE, measured on iem-snv), and that stall made a
# small-margin audio pump on the same PC wake late. The task now starts one
# process at boot, at BelowNormal priority, that sleeps 60 s between checks.
# A healthy minute costs only .NET reads (the adapter's status and IPv4
# addresses, the route's source address, one ping): no CIM, no WMI. Only a
# failed quick check runs the full check (the CIM reads, the down-counter, the
# repair, the legacy cleanup), unchanged.
#
# The link watch (#465): the loop also judges the LAN adapter's negotiated
# link (under 1 Gbps or half duplex is a fault) when it starts and then from
# a .NET speed read each minute; in layout A, within the first 15 minutes
# after a boot, it restarts the adapter once per boot and logs the link
# before and after; a fault later, during operation, is only logged (see
# Invoke-LinkWatch).
#
# Modes:
#   lan-selfheal.ps1                  one full check (a manual run)
#   lan-selfheal.ps1 -Mode loop       the long-lived checker the task runs
#   lan-selfheal.ps1 -Mode install    copy to C:\ProgramData\dstack, register the task (an
#                                     existing per-minute task is replaced) and start it
#   lan-selfheal.ps1 -Mode uninstall  stop and remove the task (config and log stay)
#
# Config (JSON, site data, never in the repo):
#   { "lanAdapter": "<LAN adapter name>", "gateway": "<LAN gateway IPv4>",
#     "danteAdapter": "<Dante adapter name>", "thresholdMinutes": 3,
#     "lanVlanId": 0,                     # required: 0 = the LAN untagged on the
#                                         # parent adapter, N = the LAN on a VLAN
#                                         # adapter on VLAN N (1-4094)
#     "vlanDisplayName": "VLAN ID" }      # optional, the driver's display name

[CmdletBinding()]
param(
    [ValidateSet('run', 'loop', 'install', 'uninstall')]
    [string]$Mode = 'run',
    [string]$Dir = 'C:\ProgramData\dstack'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

$script:TaskName = 'dstack LAN self-heal'
$script:LogMaxBytes = 1MB
$script:RestartGapMinutes = 30
# The loop (#312): one check a minute; the task's watchdog trigger restarts a
# dead loop (IgnoreNew: no process while the loop runs).
$script:LoopSeconds = 60
$script:WatchdogMinutes = 5
# Quick faults the full check then finds healthy, in a row, before one WARN:
# such a PC runs the CIM reads every minute again (the #312 stall).
$script:DisagreeWarnMinutes = 3
# The 0.6.109 emergency path, removed in 0.6.111 (#239): what a run cleans up.
$script:LegacyKeys = @('emergencySource', 'emergencyPort', 'danteBlockRule')
$script:LegacyRuleNames = @('dstack-emergency-block-others', 'dstack-emergency-block-source-ports')

# ---------------------------------------------------------------- pure layer

function Read-HealConfig {
    # Parses and validates the config text. Throws on anything unusable.
    param([Parameter(Mandatory)][string]$Json)
    $c = $Json | ConvertFrom-Json
    foreach ($k in 'lanAdapter', 'gateway', 'danteAdapter') {
        if (-not ($c.PSObject.Properties.Name -contains $k) -or
            [string]::IsNullOrWhiteSpace([string]$c.$k)) {
            throw "config: '$k' is missing or empty"
        }
    }
    foreach ($k in 'lanAdapter', 'danteAdapter') {
        # The NetAdapter cmdlets read -Name as a wildcard: a name with * ? [ ]
        # could match the Dante adapter too.
        if ([System.Management.Automation.WildcardPattern]::ContainsWildcardCharacters([string]$c.$k)) {
            throw "config: '$k' ('$($c.$k)') holds a wildcard character (* ? [ ]); rename the adapter"
        }
    }
    $ip = $null
    if (-not [System.Net.IPAddress]::TryParse([string]$c.gateway, [ref]$ip) -or
        $ip.AddressFamily -ne [System.Net.Sockets.AddressFamily]::InterNetwork) {
        throw "config: 'gateway' is not an IPv4 address: '$($c.gateway)'"
    }
    $threshold = 3
    if ($c.PSObject.Properties.Name -contains 'thresholdMinutes') {
        $threshold = [int]$c.thresholdMinutes
    }
    if ($threshold -lt 1) { throw "config: 'thresholdMinutes' must be 1 or more, not $threshold" }
    # The LAN adapter's VLAN: no default, a wrong guess breaks the LAN (#239).
    if (-not ($c.PSObject.Properties.Name -contains 'lanVlanId')) {
        throw ("config: 'lanVlanId' is missing: 0 for a LAN untagged on the parent adapter, " +
            'N for a LAN on a VLAN adapter on VLAN N')
    }
    $v = $c.lanVlanId
    if (-not ($v -is [int] -or $v -is [long]) -or $v -lt 0 -or $v -gt 4094) {
        throw "config: 'lanVlanId' must be a whole number from 0 to 4094, not '$v'"
    }
    $vlanName = 'VLAN ID'
    if ($c.PSObject.Properties.Name -contains 'vlanDisplayName' -and
        -not [string]::IsNullOrWhiteSpace([string]$c.vlanDisplayName)) {
        $vlanName = [string]$c.vlanDisplayName
    }
    # The removed emergency path's keys: accepted, ignored, logged (#239).
    $ignored = @($script:LegacyKeys | Where-Object { $c.PSObject.Properties.Name -contains $_ })
    $legacyRule = $null
    if ($c.PSObject.Properties.Name -contains 'danteBlockRule' -and
        -not [string]::IsNullOrWhiteSpace([string]$c.danteBlockRule)) {
        $legacyRule = ([string]$c.danteBlockRule).Trim()
    }
    $cfg = [pscustomobject]@{
        IgnoredKeys      = $ignored
        LegacyBlockRule  = $legacyRule
        LanAdapter       = ([string]$c.lanAdapter).Trim()
        Gateway          = [string]$c.gateway
        DanteAdapter     = ([string]$c.danteAdapter).Trim()
        ThresholdMinutes = $threshold
        LanVlanId        = [int]$v
        VlanDisplayName  = $vlanName
    }
    if ($cfg.LanAdapter -ieq $cfg.DanteAdapter) {
        throw "config: 'lanAdapter' and 'danteAdapter' are the same adapter ('$($cfg.LanAdapter)')"
    }
    $cfg
}

function Get-NextState {
    # The down-counter: a healthy leg resets it; a failed minute adds one;
    # reaching the threshold asks for a repair and starts the count again, so
    # a LAN still dead after a repair is repaired again a threshold later.
    param(
        [Parameter(Mandatory)][int]$Failures,
        [Parameter(Mandatory)][bool]$GatewayOk,
        [Parameter(Mandatory)][int]$Threshold
    )
    if ($GatewayOk) {
        return [pscustomobject]@{ Failures = 0; Heal = $false; Previous = $Failures }
    }
    $n = $Failures + 1
    if ($n -ge $Threshold) {
        return [pscustomobject]@{ Failures = 0; Heal = $true; Previous = $Failures }
    }
    [pscustomobject]@{ Failures = $n; Heal = $false; Previous = $Failures }
}

function Test-UsableIPv4 {
    # A DHCP lease or static address, not link-local (APIPA, 169.254/16).
    param([AllowNull()][AllowEmptyCollection()][string[]]$Addresses)
    @($Addresses | Where-Object { $_ -and $_ -notlike '169.254.*' }).Count -gt 0
}

function Get-LegFault {
    # Why the LAN leg is down, or '' when it is healthy. The gateway's answer
    # counts only when the LAN adapter holds a usable address and the route
    # to the gateway goes out of the LAN adapter: a reply over another leg
    # proves nothing (docs/two-networks.md, the safe VLAN procedure).
    param(
        [AllowNull()][AllowEmptyCollection()][string[]]$Addresses,
        [int]$RouteIfIndex,
        [Parameter(Mandatory)][int]$LanIfIndex,
        [bool]$PingOk
    )
    if (-not (Test-UsableIPv4 -Addresses $Addresses)) { return 'no usable IPv4 address on the LAN adapter' }
    if ($RouteIfIndex -ne $LanIfIndex) { return "the route to the gateway is not on the LAN adapter (ifIndex $RouteIfIndex, LAN $LanIfIndex)" }
    if (-not $PingOk) { return 'the gateway does not answer' }
    ''
}

function Get-RestartDecision {
    # The restart drops Dante for a few seconds (the VLAN adapter restarts
    # with its parent): do it when a step changed something. An adapter
    # that holds a usable address is never restarted otherwise (songplayer's
    # review, 29.11.2026, #465): the fault is past the PC (a router outage),
    # a restart cannot fix it, and in layout A it would take a working Dante
    # leg down mid-event. Without a lease (a DHCP server outage), at most
    # once per gap.
    param(
        [Parameter(Mandatory)][bool]$Changed,
        [Parameter(Mandatory)][bool]$HasLease,   # only for the log line
        [Parameter(Mandatory)][double]$MinutesSinceRestart,   # negative: never restarted
        [Parameter(Mandatory)][int]$GapMinutes
    )
    if ($Changed) { return [pscustomobject]@{ Restart = $true; Why = 'a step changed the adapter' } }
    if ($HasLease) {
        return [pscustomobject]@{ Restart = $false; Why = 'adapter healthy with a usable address: the fault is past the PC, never restarted for it (in layout A a restart drops Dante)' }
    }
    $state = if ($HasLease) { 'adapter healthy' } else { 'adapter without a usable IPv4 address' }
    if ($MinutesSinceRestart -lt 0 -or $MinutesSinceRestart -ge $GapMinutes) {
        return [pscustomobject]@{ Restart = $true; Why = "$state, no restart in the last $GapMinutes min" }
    }
    [pscustomobject]@{ Restart = $false; Why = ("$state, last restart {0:N0} min ago (gap $GapMinutes min)" -f $MinutesSinceRestart) }
}

function Test-VlanNeedsSet {
    # True when the VLAN ID read from the LAN adapter is not the configured
    # one. Empty reads as 0 (untagged); anything not a number differs.
    param(
        [AllowNull()][AllowEmptyString()][string]$Value,
        [Parameter(Mandatory)][int]$Expected
    )
    $current = 0
    if (-not [string]::IsNullOrWhiteSpace($Value) -and -not [int]::TryParse($Value.Trim(), [ref]$current)) {
        return $true
    }
    $current -ne $Expected
}

function Assert-NotDanteTarget {
    param(
        [Parameter(Mandatory)][string]$Target,
        [Parameter(Mandatory)][string]$DanteAdapter
    )
    if ($Target.Trim() -ieq $DanteAdapter.Trim()) {
        throw "refused: '$Target' is the Dante adapter; the self-heal never touches it"
    }
}

function Test-VirtualVlanAdapter {
    # True when an adapter's InterfaceDescription marks it as a virtual VLAN
    # adapter: a "Realtek Virtual Adapter" (the Realtek diagnostic utility's
    # VLAN adapter, '... #2' and so on) or any adapter that names a VLAN or a
    # virtual adapter of a vendor's teaming/VLAN service (Intel ANS). Such an
    # adapter is never disabled, enabled or restarted (#239: a bugcheck).
    param([AllowNull()][AllowEmptyString()][string]$InterfaceDescription)
    if ([string]::IsNullOrWhiteSpace($InterfaceDescription)) { return $false }
    $InterfaceDescription -match '(?i)\bvirtual adapter\b|\bVLAN\b'
}

function Get-AdapterDescription {
    # An adapter object's InterfaceDescription, '' when it has none.
    param($Adapter)
    if ($null -ne $Adapter -and $Adapter.PSObject.Properties.Name -contains 'InterfaceDescription') {
        return [string]$Adapter.InterfaceDescription
    }
    ''
}

function Assert-NotVirtualTarget {
    # The last guard before Enable-/Restart-NetAdapter: refuses a virtual VLAN
    # adapter, read fresh by its name, and fails closed on an adapter whose
    # description cannot be read.
    param([Parameter(Mandatory)]$Adapter, [Parameter(Mandatory)][string]$Verb)
    $desc = Get-AdapterDescription -Adapter $Adapter
    if ([string]::IsNullOrWhiteSpace($desc)) {
        throw "refused: '$($Adapter.Name)' has no readable description, so it may be a virtual VLAN adapter; the self-heal never ${Verb}s one (#239)"
    }
    if (Test-VirtualVlanAdapter -InterfaceDescription $desc) {
        throw "refused: '$($Adapter.Name)' is a virtual VLAN adapter ('$desc'); the self-heal never ${Verb}s one (it bugchecked a PC, #239)"
    }
}

function Get-RepairPlan {
    # The ordered repair steps, each aimed at the LAN adapter only. A virtual
    # VLAN adapter gets no Enable and no Restart: a DHCP renew instead.
    param(
        [Parameter(Mandatory)][string]$LanAdapter,
        [Parameter(Mandatory)][string]$DanteAdapter,
        [switch]$LanIsVirtual
    )
    $actions = if ($LanIsVirtual) { 'VlanId', 'BindIPv4', 'Dhcp', 'Renew' } else { 'Enable', 'VlanId', 'BindIPv4', 'Dhcp', 'Restart' }
    $steps = foreach ($a in $actions) {
        [pscustomobject]@{ Action = $a; Target = $LanAdapter }
    }
    foreach ($s in $steps) { Assert-NotDanteTarget -Target $s.Target -DanteAdapter $DanteAdapter }
    $steps
}

function Test-AceGrantsWrite {
    # True when an allow ACE's mask lets its holder change the directory or
    # a file in it: write/append data or attributes, delete (also of
    # children), change permissions, take ownership, or a generic write/all.
    param([Parameter(Mandatory)][long]$Rights)
    $write = 0x2 -bor 0x4 -bor 0x10 -bor 0x100 -bor 0x40 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor 0x40000000 -bor 0x10000000
    ($Rights -band $write) -ne 0
}

function Test-LogNeedsRotation {
    # The log rotates once it reaches the size limit (one old file kept, .1).
    param([Parameter(Mandatory)][long]$Size, [Parameter(Mandatory)][long]$Max)
    $Size -ge $Max
}

function Read-HealState {
    # The state file's text to { Failures, LastRestart (UTC) }; a missing file
    # counts from zero (a broken one throws; the caller logs it).
    param([AllowNull()][AllowEmptyString()][string]$Json)
    $s = [pscustomobject]@{ Failures = 0; LastRestart = $null; LegacyRule = $null }
    if ([string]::IsNullOrWhiteSpace($Json)) { return $s }
    $o = $Json | ConvertFrom-Json
    if ($o.PSObject.Properties.Name -contains 'failures') { $s.Failures = [int]$o.failures }
    # The dstack155 rule 0.6.109's emergency path disabled (#239).
    if ($o.PSObject.Properties.Name -contains 'emergencyRule' -and $o.emergencyRule) { $s.LegacyRule = [string]$o.emergencyRule }
    if ($o.PSObject.Properties.Name -contains 'lastRestart' -and $o.lastRestart) {
        $s.LastRestart = [datetime]::Parse([string]$o.lastRestart, [Globalization.CultureInfo]::InvariantCulture,
            [Globalization.DateTimeStyles]::RoundtripKind).ToUniversalTime()
    }
    $s
}

function Get-QuickFault {
    # The loop's quick check (#312), from .NET reads only: why the LAN leg
    # looks down, or '' when it looks healthy. The same conditions as
    # Get-LegFault, with the route read as the source address the route to the
    # gateway takes (it is the LAN's when it is one of the LAN adapter's
    # addresses). A fault here only sends the minute to the full check.
    param(
        [Parameter(Mandatory)][int]$Count,
        [Parameter(Mandatory)][bool]$Up,
        [AllowNull()][AllowEmptyCollection()][string[]]$Addresses,
        [AllowNull()][AllowEmptyString()][string]$RouteSource,
        [bool]$PingOk
    )
    if ($Count -ne 1) { return "$Count interfaces named as the LAN adapter (need exactly 1)" }
    if (-not $Up) { return 'the LAN adapter is not up' }
    if (-not (Test-UsableIPv4 -Addresses $Addresses)) { return 'no usable IPv4 address on the LAN adapter' }
    if ([string]::IsNullOrEmpty($RouteSource) -or @($Addresses) -notcontains $RouteSource) {
        return "the route to the gateway is not on the LAN adapter (source address '$RouteSource')"
    }
    if (-not $PingOk) { return 'the gateway does not answer' }
    ''
}

function Test-LoopTaskShape {
    # What the registered task must be (#312), '' when it is: SYSTEM, the
    # loop's command line, started at boot, a watchdog trigger every
    # WatchdogMinutes with no end, no per-minute trigger, no time limit,
    # IgnoreNew (the watchdog never starts a second loop), restart on
    # failure, BelowNormal priority (7).
    param([Parameter(Mandatory)]$Task, [Parameter(Mandatory)][string]$Execute, [Parameter(Mandatory)][string]$Argument)
    if ([string]$Task.Principal.UserId -notmatch 'SYSTEM$') { return "the task runs as '$($Task.Principal.UserId)', not SYSTEM" }
    $acts = @($Task.Actions)
    if ($acts.Count -ne 1 -or $acts[0].Execute -ne $Execute -or $acts[0].Arguments -ne $Argument) {
        return 'the task action is not the loop (-Mode loop)'
    }
    $triggers = @($Task.Triggers)
    $perMinute = @($triggers | Where-Object { $_.Repetition -and $_.Repetition.Interval -eq 'PT1M' })
    if ($perMinute.Count -gt 0) { return 'a trigger still starts the task every minute' }
    $boot = @($triggers | Where-Object { $_.CimClass.CimClassName -eq 'MSFT_TaskBootTrigger' })
    if ($boot.Count -ne 1) { return "$($boot.Count) start-up triggers (need 1)" }
    $want = 'PT{0}M' -f $script:WatchdogMinutes
    $dog = @($triggers | Where-Object { $_.Repetition -and $_.Repetition.Interval -eq $want })
    if ($dog.Count -ne 1 -or -not [string]::IsNullOrEmpty($dog[0].Repetition.Duration)) {
        return "no watchdog trigger repeating every $($script:WatchdogMinutes) min without end"
    }
    if ($triggers.Count -ne 2) { return "$($triggers.Count) triggers (need the start-up one and the watchdog)" }
    $s = $Task.Settings
    if ([string]$s.ExecutionTimeLimit -ne 'PT0S') { return "the task has a time limit ($($s.ExecutionTimeLimit)): the loop would be stopped" }
    if ([string]$s.MultipleInstances -ne 'IgnoreNew') { return "MultipleInstances is $($s.MultipleInstances), not IgnoreNew" }
    if ([int]$s.Priority -ne 7) { return "the task priority is $($s.Priority), not 7 (BelowNormal)" }
    if ([int]$s.RestartCount -lt 1) { return 'no restart on failure' }
    ''
}

# --------------------------------------------------------- side-effect layer

function Write-HealLog {
    param([Parameter(Mandatory)][string]$Path, [Parameter(Mandatory)][string]$Message)
    if ((Test-Path -LiteralPath $Path) -and
        (Test-LogNeedsRotation -Size (Get-Item -LiteralPath $Path).Length -Max $script:LogMaxBytes)) {
        Move-Item -LiteralPath $Path -Destination "$Path.1" -Force
    }
    $line = '{0} {1}' -f (Get-Date).ToString('yyyy-MM-ddTHH:mm:sszzz'), $Message
    Add-Content -LiteralPath $Path -Value $line -Encoding UTF8
}

function Save-HealState {
    param([Parameter(Mandatory)][string]$Path, [Parameter(Mandatory)][int]$Failures, $LastRestart, $LegacyRule)
    $lr = $null
    if ($null -ne $LastRestart) { $lr = ([datetime]$LastRestart).ToUniversalTime().ToString('o') }
    $o = @{ failures = $Failures; lastRestart = $lr }
    # Kept until the rule is enabled again, so a later run still finds it.
    if ($LegacyRule) { $o.emergencyRule = [string]$LegacyRule }
    $bytes = [System.Text.Encoding]::ASCII.GetBytes(($o | ConvertTo-Json -Compress))
    # Written whole to a temporary file, flushed to the disk, then swapped in:
    # a crash mid-write (the bugcheck on dasio's test PC left NUL bytes, #239) leaves the
    # old file or the new one. A file that is unreadable all the same is
    # logged by Invoke-Check, which counts from 0. ([NullString]: a $null
    # string argument reaches .NET as "" and Replace refuses it.)
    $tmp = "$Path.tmp"
    $fs = New-Object System.IO.FileStream($tmp, [System.IO.FileMode]::Create, [System.IO.FileAccess]::Write,
        [System.IO.FileShare]::None, 4096, [System.IO.FileOptions]::WriteThrough)
    try { $fs.Write($bytes, 0, $bytes.Length); $fs.Flush($true) } finally { $fs.Dispose() }
    if (Test-Path -LiteralPath $Path) { [System.IO.File]::Replace($tmp, $Path, [NullString]::Value) }
    else { [System.IO.File]::Move($tmp, $Path) }
}

function Resolve-HealAdapters {
    # Both adapters by exact name. Fails closed when the LAN name is not
    # exactly one adapter, or when the Dante name is several adapters or the
    # LAN adapter's own interface. A missing Dante adapter (a vendor tool
    # removed it, or it hides while its parent is disabled) does not block
    # the repair: the LAN target is already one exact, wildcard-free name.
    param([Parameter(Mandatory)]$Config)
    $all = @(Get-NetAdapter -IncludeHidden)
    $lan = @($all | Where-Object { $_.Name -eq $Config.LanAdapter })
    $dante = @($all | Where-Object { $_.Name -eq $Config.DanteAdapter })
    if ($lan.Count -ne 1) { throw "refused: $($lan.Count) adapters named '$($Config.LanAdapter)' (need exactly 1)" }
    if ($dante.Count -gt 1) { throw "refused: $($dante.Count) adapters named '$($Config.DanteAdapter)' (need at most 1)" }
    if ($dante.Count -eq 1 -and $lan[0].ifIndex -eq $dante[0].ifIndex) {
        throw "refused: '$($Config.LanAdapter)' is the Dante adapter's interface (ifIndex $($lan[0].ifIndex))"
    }
    $d = $null
    if ($dante.Count -eq 1) { $d = $dante[0] }
    [pscustomobject]@{ Lan = $lan[0]; Dante = $d }
}

function Get-LanIPv4 {
    param([Parameter(Mandatory)][int]$IfIndex)
    @(Get-NetIPAddress -InterfaceIndex $IfIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue |
        ForEach-Object { [string]$_.IPAddress })
}

function Test-Gateway {
    # Three pings, one second each: any answer counts.
    param([Parameter(Mandatory)][string]$Address)
    $p = New-Object System.Net.NetworkInformation.Ping
    try {
        for ($i = 0; $i -lt 3; $i++) {
            try {
                if ($p.Send($Address, 1000).Status -eq 'Success') { return $true }
            } catch [System.Net.NetworkInformation.PingException] {
                # no route: a failed try, not an error
            }
        }
        $false
    } finally { $p.Dispose() }
}

function Get-LanLegFault {
    # Reads the LAN leg's state and returns its fault ('' = healthy).
    param([Parameter(Mandatory)]$Config, [Parameter(Mandatory)]$Adapters)
    $lanIndex = [int]$Adapters.Lan.ifIndex
    $addresses = Get-LanIPv4 -IfIndex $lanIndex
    $routeIndex = -1
    $route = @(Find-NetRoute -RemoteIPAddress $Config.Gateway -ErrorAction SilentlyContinue |
        Where-Object { $_.PSObject.Properties.Name -contains 'InterfaceIndex' })
    if ($route.Count -gt 0) { $routeIndex = [int]$route[0].InterfaceIndex }
    $ping = $false
    if ((Test-UsableIPv4 -Addresses $addresses) -and $routeIndex -eq $lanIndex) {
        $ping = Test-Gateway -Address $Config.Gateway
    }
    Get-LegFault -Addresses $addresses -RouteIfIndex $routeIndex -LanIfIndex $lanIndex -PingOk $ping
}

function Invoke-RepairStep {
    # Applies one of the first four steps if it is needed. Returns
    # { Changed; Text } for the log. The restart is decided by the caller.
    param(
        [Parameter(Mandatory)]$Step,
        [Parameter(Mandatory)]$Config
    )
    Assert-NotDanteTarget -Target $Step.Target -DanteAdapter $Config.DanteAdapter
    $name = $Step.Target
    switch ($Step.Action) {
        'Enable' {
            $a = Get-NetAdapter -Name $name
            if ($a.Status -eq 'Disabled') {
                Assert-NotVirtualTarget -Adapter $a -Verb 'enable'
                Enable-NetAdapter -Name $name -Confirm:$false
                return [pscustomobject]@{ Changed = $true; Text = 'enabled the adapter (was Disabled)' }
            }
            return [pscustomobject]@{ Changed = $false; Text = "adapter enabled already ($($a.Status))" }
        }
        'VlanId' {
            # The LAN adapter gets exactly the configured VLAN ID, and only
            # through its own driver's VLAN property.
            $want = [int]$Config.LanVlanId
            $p = Get-NetAdapterAdvancedProperty -Name $name |
                Where-Object { $_.DisplayName -eq $Config.VlanDisplayName } | Select-Object -First 1
            if ($null -eq $p) {
                # The VLAN lives elsewhere (another tool, a parent's setting):
                # report what the adapter reads, never guess a fix.
                $a = Get-NetAdapter -Name $name
                $read = ''
                if ($a.PSObject.Properties.Name -contains 'VlanID') { $read = [string]$a.VlanID }
                $none = "no '$($Config.VlanDisplayName)' property on the driver"
                if (Test-VlanNeedsSet -Value $read -Expected $want) {
                    return [pscustomobject]@{ Changed = $false; Text = "WARN VLAN mismatch: $none; the adapter reads '$read', the config expects $want; not changed (no guess)" }
                }
                return [pscustomobject]@{ Changed = $false; Text = "${none}; the adapter reads VLAN $want as configured: nothing to set" }
            }
            $value = [string]($p.RegistryValue -join ',')
            if (Test-VlanNeedsSet -Value $value -Expected $want) {
                Set-NetAdapterAdvancedProperty -Name $name -RegistryKeyword $p.RegistryKeyword -RegistryValue ([string]$want) -NoRestart
                return [pscustomobject]@{ Changed = $true; Text = "set $($p.RegistryKeyword) from '$value' to $want" }
            }
            return [pscustomobject]@{ Changed = $false; Text = "$($p.RegistryKeyword) is '$value' already (VLAN $want)" }
        }
        'BindIPv4' {
            $b = Get-NetAdapterBinding -Name $name -ComponentID ms_tcpip
            if (-not $b.Enabled) {
                Enable-NetAdapterBinding -Name $name -ComponentID ms_tcpip
                return [pscustomobject]@{ Changed = $true; Text = 'bound IPv4 (ms_tcpip was unbound)' }
            }
            return [pscustomobject]@{ Changed = $false; Text = 'IPv4 bound already' }
        }
        'Dhcp' {
            # Right after IPv4 is bound again its interface takes a moment to appear.
            $i = $null
            for ($t = 0; $t -lt 10 -and $null -eq $i; $t++) {
                $i = Get-NetIPInterface -InterfaceAlias $name -AddressFamily IPv4 -ErrorAction SilentlyContinue
                if ($null -eq $i) { Start-Sleep -Seconds 1 }
            }
            if ($null -eq $i) { throw "no IPv4 interface on '$name' after 10 s" }
            if ($i.Dhcp -ne 'Enabled') {
                # A usable static address (any origin but a lease, not APIPA) is
                # the PC's own setting (resolume-pp's LAN, #592): never turned
                # into DHCP. Only a static setting with no usable address left
                # (none, or APIPA) is broken and gets DHCP.
                $idx = [int](Get-NetAdapter -Name $name).ifIndex
                # The active store may list no address while the adapter is
                # Disconnected (a cable out, a PC being moved); the persistent
                # store keeps the static configuration (songplayer, #592).
                $static = @(@(Get-NetIPAddress -InterfaceIndex $idx -AddressFamily IPv4 -ErrorAction SilentlyContinue |
                        Where-Object { [string]$_.PrefixOrigin -ne 'Dhcp' }) +
                    @(Get-NetIPAddress -InterfaceIndex $idx -AddressFamily IPv4 -PolicyStore PersistentStore -ErrorAction SilentlyContinue) |
                    ForEach-Object { [string]$_.IPAddress } | Select-Object -Unique)
                if (Test-UsableIPv4 -Addresses $static) {
                    return [pscustomobject]@{ Changed = $false; Text = "DHCP off, the adapter holds a static address ($($static -join ', ')): kept, never turned into DHCP (#592)" }
                }
                Set-NetIPInterface -InterfaceAlias $name -AddressFamily IPv4 -Dhcp Enabled
                return [pscustomobject]@{ Changed = $true; Text = "turned DHCP on (was $($i.Dhcp))" }
            }
            return [pscustomobject]@{ Changed = $false; Text = 'DHCP on already' }
        }
        'Restart' {
            Assert-NotVirtualTarget -Adapter (Get-NetAdapter -Name $name) -Verb 'restart'
            Restart-NetAdapter -Name $name -Confirm:$false
            return [pscustomobject]@{ Changed = $true; Text = 'restarted the adapter' }
        }
        'Renew' {
            # A virtual VLAN adapter's kick instead of a restart: a DHCP renew
            # of this adapter only, found by its interface index.
            # DHCP still off here means the Dhcp step kept a static address
            # (#592): no lease to renew, nothing to do.
            $i = Get-NetIPInterface -InterfaceAlias $name -AddressFamily IPv4 -ErrorAction SilentlyContinue
            if ($null -ne $i -and $i.Dhcp -ne 'Enabled') {
                return [pscustomobject]@{ Changed = $false; Text = 'skipped, DHCP is off (a static address is kept): no lease to renew' }
            }
            $idx = [int](Get-NetAdapter -Name $name).ifIndex
            $c = @(Get-CimInstance -ClassName Win32_NetworkAdapterConfiguration -Filter "InterfaceIndex = $idx")
            if ($c.Count -ne 1) { throw "$($c.Count) adapter configurations for interface index $idx (need exactly 1)" }
            $rv = [int](Invoke-CimMethod -InputObject $c[0] -MethodName RenewDHCPLease).ReturnValue
            # 0 = done, 1 = done, a reboot completes it; anything else failed.
            if ($rv -ne 0 -and $rv -ne 1) { throw "RenewDHCPLease returned $rv" }
            return [pscustomobject]@{ Changed = $true; Text = "renewed the DHCP lease (interface index $idx, code $rv)" }
        }
        default { throw "unknown repair step '$($Step.Action)'" }
    }
}

function Invoke-Repair {
    # The repair after the threshold. Returns the exit code; updates
    # $State.LastRestart when it restarts.
    param([Parameter(Mandatory)]$Config, [Parameter(Mandatory)]$State, [Parameter(Mandatory)][string]$Log)
    try {
        $adapters = Resolve-HealAdapters -Config $Config
        $desc = Get-AdapterDescription -Adapter $adapters.Lan
        # An unreadable description fails closed: repaired as a virtual one.
        $unknown = [string]::IsNullOrWhiteSpace($desc)
        $virtual = $unknown -or (Test-VirtualVlanAdapter -InterfaceDescription $desc)
        $plan = @(Get-RepairPlan -LanAdapter $Config.LanAdapter -DanteAdapter $Config.DanteAdapter -LanIsVirtual:$virtual)
    } catch {
        Write-HealLog -Path $Log -Message "ERROR $($_.Exception.Message): no repair"
        return 1
    }
    $code = 0
    $changed = $false
    if ($virtual) {
        # Never cycled (#239). A disabled one cannot be repaired from here.
        if ($unknown) {
            Write-HealLog -Path $Log -Message "  WARN the LAN adapter's description is unreadable: repaired as a virtual VLAN adapter (no enable, no restart)"
        }
        Write-HealLog -Path $Log -Message "  Restart: skipped, the LAN adapter is a virtual VLAN adapter ('$desc'): never disabled, enabled or restarted (#239); a DHCP renew instead"
        if ([string]$adapters.Lan.Status -eq 'Disabled') {
            Write-HealLog -Path $Log -Message "  Enable: WARN the LAN adapter is Disabled and is a virtual VLAN adapter: not enabled (enabling or disabling one bugchecked a PC); enable it by hand"
            $code = 1
        }
    }
    foreach ($step in $plan) {
        try {
            if ($step.Action -eq 'Restart') {
                $since = -1.0
                if ($null -ne $State.LastRestart) { $since = ([datetime]::UtcNow - [datetime]$State.LastRestart).TotalMinutes }
                $lease = Test-UsableIPv4 -Addresses (Get-LanIPv4 -IfIndex ([int]$adapters.Lan.ifIndex))
                $d = Get-RestartDecision -Changed $changed -HasLease $lease -MinutesSinceRestart $since -GapMinutes $script:RestartGapMinutes
                if (-not $d.Restart) {
                    Write-HealLog -Path $Log -Message "  Restart: skipped, $($d.Why)"
                    continue
                }
                $r = Invoke-RepairStep -Step $step -Config $Config
                $State.LastRestart = [datetime]::UtcNow
                Write-HealLog -Path $Log -Message "  Restart: $($r.Text) ($($d.Why))"
                continue
            }
            $r = Invoke-RepairStep -Step $step -Config $Config
            if ($r.Changed) { $changed = $true }
            Write-HealLog -Path $Log -Message "  $($step.Action): $($r.Text)"
            if ($virtual -and $step.Action -eq 'VlanId' -and $r.Changed) {
                # Written with -NoRestart: a driver applies it when the adapter
                # re-initializes, which the self-heal never does to this one.
                Write-HealLog -Path $Log -Message "  WARN the VLAN ID was written to a virtual VLAN adapter and may apply only when it re-initializes, which the self-heal never does: reboot the PC if the LAN stays down"
                $code = 1
            }
        } catch {
            # One failed step does not stop the rest; the run exits non-zero.
            Write-HealLog -Path $Log -Message "  $($step.Action): ERROR $($_.Exception.Message)"
            $changed = $true
            $code = 1
        }
    }
    $code
}

function Test-RuleEnabled {
    param($Rule)
    $null -ne $Rule -and [string]$Rule.Enabled -eq 'True'
}

function Repair-LegacyEmergency {
    # Undoes what 0.6.109's emergency path may have left (#239): the dstack155
    # rule it disabled is enabled again FIRST (found by the state file's rule
    # id and by the config's danteBlockRule display name), then the two
    # "dstack emergency" Block rules are removed. If a rule does not come back
    # on, the emergency rules stay (they only block) and the state keeps the
    # rule id for the next run. Returns 0, or 1 after an ERROR line.
    param([Parameter(Mandatory)]$State, [Parameter(Mandatory)][string]$Log, $LegacyBlockRule)
    $ok = $true
    $rules = @()
    if ($State.LegacyRule) {
        $r = @(Get-NetFirewallRule -Name $State.LegacyRule -ErrorAction SilentlyContinue)
        if ($r.Count -eq 0) {
            Write-HealLog -Path $Log -Message "WARN legacy emergency path: rule '$($State.LegacyRule)' from the state file no longer exists; forgotten"
        }
        $rules += $r
    }
    # By the config's name only while an emergency rule is on (the old path
    # ran): a broad rule someone disabled for another reason stays as it is.
    $emergencyOn = @($script:LegacyRuleNames | Where-Object {
            Test-RuleEnabled -Rule @(Get-NetFirewallRule -Name $_ -ErrorAction SilentlyContinue)[0] })
    if ($LegacyBlockRule -and $emergencyOn.Count -gt 0) {
        $rules += @(Get-NetFirewallRule -DisplayName $LegacyBlockRule -ErrorAction SilentlyContinue |
            Where-Object { $_.DisplayName -eq $LegacyBlockRule })
    }
    $seen = @{}
    foreach ($r in $rules) {
        if ($seen.ContainsKey([string]$r.Name)) { continue }
        $seen[[string]$r.Name] = $true
        if (Test-RuleEnabled -Rule $r) { continue }
        try {
            Enable-NetFirewallRule -Name $r.Name | Out-Null
            if (-not (Test-RuleEnabled -Rule @(Get-NetFirewallRule -Name $r.Name -ErrorAction SilentlyContinue)[0])) {
                throw 'it reads back disabled'
            }
            Write-HealLog -Path $Log -Message "legacy emergency path: enabled '$($r.DisplayName)' again (left disabled by 0.6.109)"
        } catch {
            Write-HealLog -Path $Log -Message "ERROR legacy emergency path: '$($r.DisplayName)' not enabled again: $($_.Exception.Message); emergency rules kept"
            $ok = $false
        }
    }
    if (-not $ok) { return 1 }
    $State.LegacyRule = $null
    foreach ($name in $script:LegacyRuleNames) {
        if (@(Get-NetFirewallRule -Name $name -ErrorAction SilentlyContinue).Count -eq 0) { continue }
        try {
            Remove-NetFirewallRule -Name $name | Out-Null
            Write-HealLog -Path $Log -Message "legacy emergency path: removed rule '$name'"
        } catch {
            Write-HealLog -Path $Log -Message "ERROR legacy emergency path: rule '$name' not removed: $($_.Exception.Message)"
            $ok = $false
        }
    }
    if ($ok) { 0 } else { 1 }
}

function Write-IgnoredKeys {
    param([Parameter(Mandatory)]$Config, [Parameter(Mandatory)][string]$Log)
    if (@($Config.IgnoredKeys).Count -gt 0) {
        Write-HealLog -Path $Log -Message ("config: {0} ignored (the emergency path was removed in 0.6.111, #239: ssh and the MCP are reachable on the Dante address); remove them" -f
            ((@($Config.IgnoredKeys) | ForEach-Object { "'$_'" }) -join ', '))
    }
}

function Invoke-Check {
    param([Parameter(Mandatory)][string]$Dir)
    $configPath = Join-Path $Dir 'lan-selfheal.json'
    $statePath = Join-Path $Dir 'lan-selfheal.state.json'
    $log = Join-Path $Dir 'lan-selfheal.log'
    if (-not (Test-Path -LiteralPath $configPath)) {
        # Never act without the PC's own config.
        if (Test-Path -LiteralPath $Dir) { Write-HealLog -Path $log -Message "config missing ($configPath): nothing done" }
        return 0
    }
    try {
        $cfg = Read-HealConfig -Json (Get-Content -LiteralPath $configPath -Raw)
        $state = Read-HealState -Json $null
        if (Test-Path -LiteralPath $statePath) {
            try { $state = Read-HealState -Json (Get-Content -LiteralPath $statePath -Raw) }
            catch { Write-HealLog -Path $log -Message "state file unreadable, counting from 0: $($_.Exception.Message)" }
        }
        Write-IgnoredKeys -Config $cfg -Log $log
        # Before the LAN check, LAN up or down: a dstack155 rule left
        # disabled is never left so (#239). Its failure never stops the heal.
        try {
            $legacyCode = Repair-LegacyEmergency -State $state -Log $log -LegacyBlockRule $cfg.LegacyBlockRule | Select-Object -Last 1
        } catch {
            Write-HealLog -Path $log -Message "ERROR legacy emergency path: $($_.Exception.Message)"
            $legacyCode = 1
        }
        $adapters = Resolve-HealAdapters -Config $cfg
        if ($null -eq $adapters.Dante) {
            Write-HealLog -Path $log -Message "WARN no adapter named '$($cfg.DanteAdapter)': the LAN adapter is checked by its exact name"
        }
        $fault = Get-LanLegFault -Config $cfg -Adapters $adapters
        $next = Get-NextState -Failures $state.Failures -GatewayOk ($fault -eq '') -Threshold $cfg.ThresholdMinutes
        $code = 0
        if ($fault -eq '') {
            $note = if ($next.Previous -gt 0) { " (down count $($next.Previous) reset)" } else { '' }
            Write-HealLog -Path $log -Message "gateway ok$note"
        } elseif (-not $next.Heal) {
            Write-HealLog -Path $log -Message "LAN down $($next.Failures)/$($cfg.ThresholdMinutes) min: $fault"
        } else {
            Write-HealLog -Path $log -Message ("LAN down {0}/{0} min: {1}; repairing LAN adapter '{2}' (Dante adapter '{3}' untouched)" -f $cfg.ThresholdMinutes, $fault, $cfg.LanAdapter, $cfg.DanteAdapter)
            $code = Invoke-Repair -Config $cfg -State $state -Log $log
            Write-HealLog -Path $log -Message "repair done (exit $code)"
        }
        if ([int]$legacyCode -ne 0) { $code = 1 }
        try { Save-HealState -Path $statePath -Failures $next.Failures -LastRestart $state.LastRestart -LegacyRule $state.LegacyRule }
        catch {
            Write-HealLog -Path $log -Message "ERROR state not saved: $($_.Exception.Message)"
            $code = 1
        }
        return $code
    } catch {
        # Anything unexpected before a repair: one log line, exit 1.
        try { Write-HealLog -Path $log -Message "ERROR $($_.Exception.Message): nothing done" } catch { Write-Error -ErrorAction Continue "lan-selfheal: log not writable: $($_.Exception.Message)" }
        return 1
    }
}

function Read-QuickLan {
    # The LAN adapter by exact name from .NET (no CIM): how many interfaces
    # carry the name, whether it is up, its IPv4 addresses. A disabled adapter
    # is not listed (count 0).
    param([Parameter(Mandatory)][string]$Name)
    $nic = @([System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces() | Where-Object { $_.Name -eq $Name })
    if ($nic.Count -ne 1) { return [pscustomobject]@{ Count = $nic.Count; Up = $false; Addresses = @() } }
    $v4 = [System.Net.Sockets.AddressFamily]::InterNetwork
    $addresses = @($nic[0].GetIPProperties().UnicastAddresses |
        Where-Object { $_.Address.AddressFamily -eq $v4 } | ForEach-Object { $_.Address.ToString() })
    [pscustomobject]@{
        Count     = 1
        Up        = ($nic[0].OperationalStatus -eq [System.Net.NetworkInformation.OperationalStatus]::Up)
        Addresses = $addresses
    }
}

function Get-RouteSourceAddress {
    # The source address Windows picks for the gateway: a UDP socket's
    # connect only looks the route up, it sends nothing. '' with no route.
    param([Parameter(Mandatory)][string]$Gateway)
    $sock = New-Object System.Net.Sockets.Socket([System.Net.Sockets.AddressFamily]::InterNetwork,
        [System.Net.Sockets.SocketType]::Dgram, [System.Net.Sockets.ProtocolType]::Udp)
    try {
        $sock.Connect([System.Net.IPAddress]::Parse($Gateway), 9)
        return ([System.Net.IPEndPoint]$sock.LocalEndPoint).Address.ToString()
    } catch {
        # no route to the gateway: a fault, which the full check reads again
        return ''
    } finally { $sock.Dispose() }
}

function Get-QuickLegFault {
    # The quick check of one minute: .NET reads and at most one ping burst.
    param([Parameter(Mandatory)]$Config)
    $lan = Read-QuickLan -Name $Config.LanAdapter
    $source = ''
    $ping = $false
    if ($lan.Count -eq 1 -and $lan.Up -and (Test-UsableIPv4 -Addresses $lan.Addresses)) {
        $source = Get-RouteSourceAddress -Gateway $Config.Gateway
        if ($source -and @($lan.Addresses) -contains $source) { $ping = Test-Gateway -Address $Config.Gateway }
    }
    Get-QuickFault -Count $lan.Count -Up $lan.Up -Addresses $lan.Addresses -RouteSource $source -PingOk $ping
}

# ------------------------------------------------- the link watch (#465)
# After a boot a USB NIC can come up at 100 Mbps half duplex against a
# switch port at 100 Mbps full (resolume-pp, 28.11.2026 13:43: SongPlayer's
# Dante audio reached dsg late, 13988-31594 rx_late a minute, until a manual
# adapter restart 17 min later). The loop reads the LAN adapter's link once
# when it starts (one Get-NetAdapter, the CIM read) and then only its .NET
# speed each minute; a link under 1 Gbps or at half duplex is logged, and in
# layout A (the LAN is the physical adapter) within the first 15 minutes
# after a boot restarted once per boot, with the link before and after in
# the log; later only logged. A virtual VLAN adapter and the
# Dante adapter are never restarted (#239); layout B gets the WARN only.

$script:LinkFloorBps = 1000000000
$script:LinkWarnEveryMinutes = 60
$script:LinkUpWaitSeconds = 30
# The restart is a boot-time repair only (songplayer's review, 29.11): within
# the first LinkBootWindowSeconds after the boot, once per boot (a marker
# file keeps the boot's time, so a loop the watchdog starts again cannot
# repeat it). A link that drops later, during operation, is only logged:
# a restart then would take the Dante VLAN adapter down mid-event.
$script:LinkBootWindowSeconds = 900
# Two reads of the boot's time (now less the uptime) within this many
# seconds are the same boot.
$script:LinkBootSlackSeconds = 120

function Format-LinkSpeed {
    # A link speed in bits/s as Get-NetAdapter's LinkSpeed writes it, from
    # whole numbers only (a double's -f would write the PC's culture, '2,5'),
    # rounded down: 999999999 is never written as 1000 Mbps.
    param([Parameter(Mandatory)][long]$Bps)
    if ($Bps -ge 1000000000) {
        $tenths = [long][math]::Floor($Bps / 100000000)
        $whole = [long][math]::Floor($tenths / 10)
        if ($tenths % 10 -eq 0) { return "$whole Gbps" }
        return "$whole.$($tenths % 10) Gbps"
    }
    "$([long][math]::Floor($Bps / 1000000)) Mbps"
}

function Get-LinkFault {
    # Why the negotiated link is not good enough, '' when it is or when it
    # cannot be judged (no speed read). Speed under LinkFloorBps or a half
    # duplex link (FullDuplex false; $null = not read, not judged).
    param([AllowNull()]$SpeedBps, [AllowNull()]$FullDuplex)
    if ($null -eq $SpeedBps) { return '' }
    $faults = @()
    if ([long]$SpeedBps -lt $script:LinkFloorBps) { $faults += "link at $(Format-LinkSpeed -Bps ([long]$SpeedBps))" }
    if ($FullDuplex -eq $false) { $faults += 'half duplex' }
    $faults -join ', '
}

function Get-LinkAction {
    # What the watch does about a link fault: 'none', 'restart' (once a loop
    # process, only where it may) or 'warn' (at most every
    # LinkWarnEveryMinutes; $SinceWarn $null = never warned).
    param(
        [AllowEmptyString()][string]$Fault,
        [bool]$CanRestart,
        [bool]$Restarted,
        [AllowNull()]$SinceWarn
    )
    if ($Fault -eq '') { return 'none' }
    if ($CanRestart -and -not $Restarted) { return 'restart' }
    if ($null -eq $SinceWarn -or [int]$SinceWarn -ge $script:LinkWarnEveryMinutes) { return 'warn' }
    'none'
}

function Test-SameBoot {
    # Whether two boot times (unix s) are the same boot.
    param([Parameter(Mandatory)][long]$Saved, [Parameter(Mandatory)][long]$Now)
    [math]::Abs($Now - $Saved) -lt $script:LinkBootSlackSeconds
}

function Test-LinkRestartAllowed {
    # The restart's conditions: layout A (the LAN is the physical adapter),
    # not a virtual VLAN adapter (#239), within the boot window, and not
    # done yet in this boot.
    param([bool]$LayoutA, [bool]$Virtual, [long]$UptimeSeconds, [bool]$DoneThisBoot)
    $LayoutA -and -not $Virtual -and ($UptimeSeconds -le $script:LinkBootWindowSeconds) -and -not $DoneThisBoot
}

function Get-UptimeSeconds {
    # Seconds since the boot: the performance counter starts at the boot.
    [long]([System.Diagnostics.Stopwatch]::GetTimestamp() / [System.Diagnostics.Stopwatch]::Frequency)
}

function Read-LinkBoot {
    # The boot (unix s) whose one restart is used, $null when none is kept.
    param([Parameter(Mandatory)][string]$Path)
    if (-not (Test-Path -LiteralPath $Path)) { return $null }
    $t = (Get-Content -LiteralPath $Path -Raw).Trim()
    $v = 0L
    if ([long]::TryParse($t, [ref]$v)) { return $v }
    $null
}

function New-LinkState {
    # Judged: the CIM read judged an up link once since the loop started.
    # Restarted: the one restart of this loop process is used. Minute: the
    # watch's minute count; WarnMinute: the minute of the last WARN.
    [pscustomobject]@{ Judged = $false; Restarted = $false; Minute = 0; WarnMinute = $null }
}

function Read-QuickSpeed {
    # The LAN adapter's link speed from .NET (no CIM), bits/s; $null when
    # the name is not exactly one interface or the interface is not up.
    param([Parameter(Mandatory)][string]$Name)
    $nic = @([System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces() | Where-Object { $_.Name -eq $Name })
    if ($nic.Count -ne 1 -or $nic[0].OperationalStatus -ne [System.Net.NetworkInformation.OperationalStatus]::Up) { return $null }
    [long]$nic[0].Speed
}

function Get-AdapterProp {
    # An adapter object's property, $null when it has none (StrictMode).
    param($Adapter, [Parameter(Mandatory)][string]$Name)
    if ($null -ne $Adapter -and $Adapter.PSObject.Properties.Name -contains $Name) { return $Adapter.$Name }
    $null
}

function Read-LinkState {
    # The LAN adapter's link from Get-NetAdapter (the CIM read): its object,
    # whether it is up, its speed in bits/s and its duplex ($null: not read).
    param([Parameter(Mandatory)][string]$Name)
    $a = Get-NetAdapter -Name $Name
    $speed = Get-AdapterProp -Adapter $a -Name 'Speed'
    $full = Get-AdapterProp -Adapter $a -Name 'FullDuplex'
    [pscustomobject]@{
        Adapter    = $a
        Up         = ([string](Get-AdapterProp -Adapter $a -Name 'Status')) -eq 'Up'
        # 0 is a speed the driver did not report: unread, never "0 Mbps".
        SpeedBps   = $(if ($null -ne $speed -and [long]$speed -gt 0) { [long]$speed } else { $null })
        FullDuplex = $(if ($null -ne $full) { [bool]$full } else { $null })
    }
}

function Format-Link {
    # The link as one log phrase.
    param([Parameter(Mandatory)]$Link)
    if (-not $Link.Up) { return 'not up' }
    $speed = if ($null -ne $Link.SpeedBps) { Format-LinkSpeed -Bps $Link.SpeedBps } else { 'speed unread' }
    $duplex = if ($null -eq $Link.FullDuplex) { 'duplex unread' } elseif ($Link.FullDuplex) { 'full duplex' } else { 'half duplex' }
    "$speed $duplex"
}

function Invoke-LinkWatch {
    # One minute of the link watch, after the leg's minute. A healthy minute
    # after the first judgement reads only .NET; the CIM read runs while the
    # link is not judged yet (the first minutes after a boot) or when the
    # .NET speed is under the floor.
    param([Parameter(Mandatory)]$Config, [Parameter(Mandatory)][string]$Log, [Parameter(Mandatory)]$State)
    $State.Minute++
    if ($State.Judged) {
        $quick = Read-QuickSpeed -Name $Config.LanAdapter
        if ($null -eq $quick -or $quick -ge $script:LinkFloorBps) { return }
        # A fault already warned about: no CIM read until the next WARN is
        # due (#312's budget holds on a bad link too).
        if ($null -ne $State.WarnMinute -and ($State.Minute - $State.WarnMinute) -lt $script:LinkWarnEveryMinutes) { return }
    }
    $link = Read-LinkState -Name $Config.LanAdapter
    if (-not $link.Up) { return }   # judged once it is up
    $first = -not $State.Judged
    $State.Judged = $true
    if ($null -eq $link.SpeedBps) {
        # Up with no speed read: logged once, then the .NET speed watches
        # (no CIM read a minute, #312).
        if ($first) { Write-HealLog -Path $Log -Message "link up on '$($Config.LanAdapter)', its speed not reported: not judged" }
        return
    }
    $fault = Get-LinkFault -SpeedBps $link.SpeedBps -FullDuplex $link.FullDuplex
    if ($fault -eq '') {
        if ($first) { Write-HealLog -Path $Log -Message "link ok: $(Format-Link -Link $link) on '$($Config.LanAdapter)'" }
        return
    }
    $virtual = Test-VirtualVlanAdapter -InterfaceDescription (Get-AdapterDescription -Adapter $link.Adapter)
    $uptime = Get-UptimeSeconds
    $boot = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds() - $uptime
    $marker = Join-Path (Split-Path -Parent $Log) 'lan-selfheal.link-boot.txt'
    $saved = Read-LinkBoot -Path $marker
    $done = $State.Restarted -or ($null -ne $saved -and (Test-SameBoot -Saved $saved -Now $boot))
    $can = Test-LinkRestartAllowed -LayoutA ($Config.LanVlanId -eq 0) -Virtual $virtual -UptimeSeconds $uptime -DoneThisBoot $done
    $since = if ($null -eq $State.WarnMinute) { $null } else { $State.Minute - $State.WarnMinute }
    switch (Get-LinkAction -Fault $fault -CanRestart $can -Restarted $done -SinceWarn $since) {
        'restart' {
            $State.Restarted = $true
            Set-Content -LiteralPath $marker -Value ([string]$boot) -Encoding ASCII
            Write-HealLog -Path $Log -Message ("WARN link: $fault on '$($Config.LanAdapter)' ($(Format-Link -Link $link)); " +
                'restarting the adapter once (#465)')
            Assert-NotDanteTarget -Target $Config.LanAdapter -DanteAdapter $Config.DanteAdapter
            Assert-NotVirtualTarget -Adapter $link.Adapter -Verb 'restart'
            Restart-NetAdapter -Name $Config.LanAdapter -Confirm:$false
            $after = Read-LinkState -Name $Config.LanAdapter
            for ($i = 0; -not $after.Up -and $i -lt $script:LinkUpWaitSeconds; $i++) {
                Start-Sleep -Seconds 1
                $after = Read-LinkState -Name $Config.LanAdapter
            }
            $left = Get-LinkFault -SpeedBps $after.SpeedBps -FullDuplex $after.FullDuplex
            if ($after.Up -and $left -eq '') {
                Write-HealLog -Path $Log -Message "link after the restart: $(Format-Link -Link $after) on '$($Config.LanAdapter)'"
            } else {
                $State.WarnMinute = $State.Minute
                Write-HealLog -Path $Log -Message ("WARN link after the restart: $(Format-Link -Link $after) on '$($Config.LanAdapter)'; " +
                    'no further restart: check the cable, the switch port and the port speed (#465)')
            }
        }
        'warn' {
            $State.WarnMinute = $State.Minute
            $why = if ($done) { 'its one restart after this boot is used' }
            elseif ($virtual) { 'a virtual VLAN adapter is never restarted' }
            elseif ($Config.LanVlanId -ne 0) { "layout B (lanVlanId $($Config.LanVlanId)): the physical adapter carries Dante" }
            else { "$([long]($uptime / 60)) minutes after the boot: a restart is a boot-time repair only (the first $($script:LinkBootWindowSeconds / 60) minutes), never during operation" }
            Write-HealLog -Path $Log -Message "WARN link: $fault on '$($Config.LanAdapter)' ($(Format-Link -Link $link)); not restarted: $why (#465)"
        }
    }
}

function New-LoopState {
    # NeedFull: the next minute runs the full check. True at the start (the
    # legacy cleanup, the Dante-adapter warning and Resolve-HealAdapters'
    # refusals run once per loop start, then only on a failed quick check: a
    # healthy minute reads no adapter list, so it raises none of them).
    # Disagree: quick faults in a row that the full check found healthy.
    [pscustomobject]@{ NeedFull = $true; Disagree = 0 }
}

function Invoke-LoopIteration {
    # One minute of the loop (#312). A healthy quick check logs "gateway ok"
    # and touches nothing else; anything else runs Invoke-Check unchanged
    # (the CIM reads, the down-counter, the repair). After a full check that
    # was not clean (exit 1, or a down count above 0) the next minute is a
    # full check too, so the count runs and resets exactly as before.
    # Returns the minute's exit code.
    param([Parameter(Mandatory)][string]$Dir, [Parameter(Mandatory)]$Loop)
    $configPath = Join-Path $Dir 'lan-selfheal.json'
    $statePath = Join-Path $Dir 'lan-selfheal.state.json'
    $log = Join-Path $Dir 'lan-selfheal.log'
    if (-not $Loop.NeedFull -and (Test-Path -LiteralPath $configPath)) {
        try {
            $quick = Get-QuickLegFault -Config (Read-HealConfig -Json (Get-Content -LiteralPath $configPath -Raw))
        } catch {
            $quick = "quick check failed: $($_.Exception.Message)"
        }
        if ($quick -eq '') {
            $Loop.Disagree = 0
            # A log that cannot be written must not turn healthy minutes into
            # full checks: the leg is fine, so the minute is.
            try { Write-HealLog -Path $log -Message 'gateway ok' }
            catch { Write-Error -ErrorAction Continue "lan-selfheal: log not writable: $($_.Exception.Message)" }
            return 0
        }
        Write-HealLog -Path $log -Message "quick check: ${quick}; full check"
    }
    $wasQuick = -not $Loop.NeedFull
    $code = [int](Invoke-Check -Dir $Dir | Select-Object -Last 1)
    $failures = 0
    if (Test-Path -LiteralPath $statePath) {
        try { $failures = (Read-HealState -Json (Get-Content -LiteralPath $statePath -Raw)).Failures }
        catch { $failures = 1 }
    }
    $Loop.NeedFull = ($code -ne 0) -or ($failures -gt 0)
    if ($wasQuick -and -not $Loop.NeedFull -and (Test-Path -LiteralPath $configPath)) {
        # The quick check saw a fault, the full check none: logged once when
        # it keeps happening (each such minute runs the CIM reads).
        $Loop.Disagree++
        if ($Loop.Disagree -eq $script:DisagreeWarnMinutes) {
            Write-HealLog -Path $log -Message ("WARN the quick check found a fault and the full check none, $($script:DisagreeWarnMinutes) " +
                "minutes in a row: each such minute runs the CIM reads again (#312); check that .NET lists the LAN adapter " +
                "under its config name (NetworkInterface.Name) with its IPv4 address")
        }
    } elseif (-not $Loop.NeedFull) {
        $Loop.Disagree = 0
    }
    $code
}

function Set-LoopPriority {
    # BelowNormal: the loop's CPU never preempts an audio thread (#312).
    param([Parameter(Mandatory)]$Process)
    $Process.PriorityClass = [System.Diagnostics.ProcessPriorityClass]::BelowNormal
}

function Invoke-Loop {
    # The task's long-lived checker (#312): one check every LoopSeconds, for
    # ever (MaxIterations 0). An iteration's error is logged and the next
    # minute is a full check; the loop itself never stops on one.
    param(
        [Parameter(Mandatory)][string]$Dir,
        [int]$MaxIterations = 0,
        [int]$IntervalSeconds = $script:LoopSeconds,
        $Process = [System.Diagnostics.Process]::GetCurrentProcess()
    )
    $log = Join-Path $Dir 'lan-selfheal.log'
    Set-LoopPriority -Process $Process
    if (Test-Path -LiteralPath $Dir) {
        Write-HealLog -Path $log -Message "loop started: pid $($Process.Id), priority $($Process.PriorityClass), a check every $IntervalSeconds s"
    }
    $loop = New-LoopState
    $link = New-LinkState
    $configPath = Join-Path $Dir 'lan-selfheal.json'
    $n = 0
    while ($MaxIterations -le 0 -or $n -lt $MaxIterations) {
        try {
            [void](Invoke-LoopIteration -Dir $Dir -Loop $loop)
        } catch {
            $loop.NeedFull = $true
            try { Write-HealLog -Path $log -Message "ERROR loop: $($_.Exception.Message)" }
            catch { Write-Error -ErrorAction Continue "lan-selfheal: log not writable: $($_.Exception.Message)" }
        }
        # The link watch (#465): its own error never stops the leg's loop.
        if (Test-Path -LiteralPath $configPath) {
            try {
                Invoke-LinkWatch -Config (Read-HealConfig -Json (Get-Content -LiteralPath $configPath -Raw)) -Log $log -State $link
            } catch {
                try { Write-HealLog -Path $log -Message "ERROR link watch: $($_.Exception.Message)" }
                catch { Write-Error -ErrorAction Continue "lan-selfheal: log not writable: $($_.Exception.Message)" }
            }
        }
        $n++
        if ($MaxIterations -le 0 -or $n -lt $MaxIterations) { Start-Sleep -Seconds $IntervalSeconds }
    }
}

function Set-AdminOnlyAcl {
    # A script SYSTEM runs must not be writable by anyone else: owner
    # Administrators, inheritance reset, SYSTEM and Administrators full,
    # Users read; then read the ACL back and refuse anything else that writes.
    param([Parameter(Mandatory)][string]$Path)
    if ((Get-Item -LiteralPath $Path -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "refused: $Path is a junction or link; remove it and create a plain directory"
    }
    $icacls = Join-Path $env:SystemRoot 'System32\icacls.exe'
    & $icacls $Path /setowner '*S-1-5-32-544' /T /C /Q | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "icacls /setowner on $Path failed ($LASTEXITCODE)" }
    & $icacls $Path /reset /T /C /Q | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "icacls /reset on $Path failed ($LASTEXITCODE)" }
    & $icacls $Path /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' '*S-1-5-32-545:(OI)(CI)RX' /Q | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "icacls /grant on $Path failed ($LASTEXITCODE)" }
    $allowed = 'S-1-5-18', 'S-1-5-32-544'
    foreach ($item in @(Get-Item -LiteralPath $Path) + @(Get-ChildItem -LiteralPath $Path -Recurse -Force)) {
        $acl = Get-Acl -LiteralPath $item.FullName
        $owner = $acl.GetOwner([System.Security.Principal.SecurityIdentifier]).Value
        if ($allowed -notcontains $owner) { throw "ACL check: $($item.FullName) is owned by $($acl.Owner)" }
        foreach ($ace in $acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])) {
            if ($ace.AccessControlType -eq 'Allow' -and (Test-AceGrantsWrite -Rights ([long]$ace.FileSystemRights)) -and
                $allowed -notcontains $ace.IdentityReference.Value) {
                throw "ACL check: $($ace.IdentityReference.Value) may write $($item.FullName)"
            }
        }
    }
}

function Install-SelfHeal {
    param([Parameter(Mandatory)][string]$Dir, [Parameter(Mandatory)][string]$Source)
    $configPath = Join-Path $Dir 'lan-selfheal.json'
    if (-not (Test-Path -LiteralPath $configPath)) { throw "no config at ${configPath}, write it first" }
    $cfg = Read-HealConfig -Json (Get-Content -LiteralPath $configPath -Raw)
    $adapters = Resolve-HealAdapters -Config $cfg
    Set-AdminOnlyAcl -Path $Dir
    Write-IgnoredKeys -Config $cfg -Log (Join-Path $Dir 'lan-selfheal.log')
    $target = Join-Path $Dir 'lan-selfheal.ps1'
    if ((Resolve-Path -LiteralPath $Source).Path -ne $target) {
        Copy-Item -LiteralPath $Source -Destination $target -Force
        Set-AdminOnlyAcl -Path $Dir
    }
    $exe = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $arg = '-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "{0}" -Mode loop' -f $target
    $action = New-ScheduledTaskAction -Execute $exe -Argument $arg
    # One loop from boot (#312), no per-minute start. Restart-on-failure covers
    # a start that fails; the watchdog trigger covers a loop that died later
    # (IgnoreNew: while the loop runs it starts nothing).
    $boot = New-ScheduledTaskTrigger -AtStartup
    $watchdog = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Minutes $script:WatchdogMinutes)
    $principal = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -StartWhenAvailable -MultipleInstances IgnoreNew -ExecutionTimeLimit ([TimeSpan]::Zero) `
        -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -Priority 7
    # An installed task (the per-minute one before #312, or a running loop of
    # an older copy) is stopped first, then replaced by name: one task, the
    # new script loaded.
    $old = Get-ScheduledTask -TaskName $script:TaskName -ErrorAction SilentlyContinue
    if ($old) {
        $was = @($old.Triggers | ForEach-Object {
                if ($_.Repetition -and $_.Repetition.Interval) { "every $($_.Repetition.Interval)" } else { [string]$_.CimClass.CimClassName } }) -join ', '
        Stop-ScheduledTask -TaskName $script:TaskName
        Write-HealLog -Path (Join-Path $Dir 'lan-selfheal.log') -Message "install: stopped and replacing the existing task (triggers: $was)"
    }
    Register-ScheduledTask -TaskName $script:TaskName -Action $action -Trigger @($boot, $watchdog) `
        -Principal $principal -Settings $settings -Force | Out-Null
    # Read back what was registered.
    $problem = Test-LoopTaskShape -Task (Get-ScheduledTask -TaskName $script:TaskName) -Execute $exe -Argument $arg
    if ($problem) {
        # Registered but wrong: disabled, so its watchdog never starts it.
        Disable-ScheduledTask -TaskName $script:TaskName | Out-Null
        throw "install check: $problem (the task is registered but disabled; fix and install again)"
    }
    Start-ScheduledTask -TaskName $script:TaskName
    $desc = Get-AdapterDescription -Adapter $adapters.Lan
    $kind = if ([string]::IsNullOrWhiteSpace($desc)) { 'no readable description: its repair never restarts it, it renews DHCP' }
        elseif (Test-VirtualVlanAdapter -InterfaceDescription $desc) { "a virtual VLAN adapter ('$desc'): its repair never restarts it, it renews DHCP" }
        else { "'$desc': its repair may restart it" }
    Write-HealLog -Path (Join-Path $Dir 'lan-selfheal.log') -Message "installed: task '$($script:TaskName)' as SYSTEM, one loop from start-up (a check every $($script:LoopSeconds) s, BelowNormal, watchdog every $($script:WatchdogMinutes) min), started now, script $target, LAN adapter '$($cfg.LanAdapter)' on VLAN $($cfg.LanVlanId) (0 = untagged), $kind"
    "installed '$($script:TaskName)' ($target, -Mode loop, started)"
}

function Uninstall-SelfHeal {
    param([Parameter(Mandatory)][string]$Dir)
    $log = Join-Path $Dir 'lan-selfheal.log'
    $task = Get-ScheduledTask -TaskName $script:TaskName -ErrorAction SilentlyContinue
    # The loop first (#312): it must not write the state file during the cleanup.
    if ($task) { Stop-ScheduledTask -TaskName $script:TaskName }
    if (Test-Path -LiteralPath $Dir) {
        # The task never runs again: undo a left-over emergency path now (#239).
        $state = Read-HealState -Json $null
        $statePath = Join-Path $Dir 'lan-selfheal.state.json'
        if (Test-Path -LiteralPath $statePath) {
            try { $state = Read-HealState -Json (Get-Content -LiteralPath $statePath -Raw) } catch { Write-HealLog -Path $log -Message "uninstall: state file unreadable: $($_.Exception.Message)" }
        }
        $legacy = $null
        $configPath = Join-Path $Dir 'lan-selfheal.json'
        if (Test-Path -LiteralPath $configPath) {
            try { $legacy = (Read-HealConfig -Json (Get-Content -LiteralPath $configPath -Raw)).LegacyBlockRule }
            catch { Write-HealLog -Path $log -Message "uninstall: config unreadable: $($_.Exception.Message)" }
        }
        $rc = Repair-LegacyEmergency -State $state -Log $log -LegacyBlockRule $legacy | Select-Object -Last 1
        if ([int]$rc -ne 0) { throw "uninstall refused: a dstack155 rule left disabled by 0.6.109 did not come back on (see $log)" }
        if (Test-Path -LiteralPath $statePath) {
            Save-HealState -Path $statePath -Failures $state.Failures -LastRestart $state.LastRestart -LegacyRule $state.LegacyRule
        }
    }
    if ($task) { Unregister-ScheduledTask -TaskName $script:TaskName -Confirm:$false }
    if (Test-Path -LiteralPath $Dir) {
        Write-HealLog -Path (Join-Path $Dir 'lan-selfheal.log') -Message "uninstalled: task '$($script:TaskName)' removed"
    }
    "removed '$($script:TaskName)' (config and log kept in $Dir)"
}

# ---------------------------------------------------------------------- main

# Dot-sourced (the tests): define the functions only.
if ($MyInvocation.InvocationName -ne '.') {
    switch ($Mode) {
        'run' {
            # Only the last value is the exit code (a cmdlet's stray output must not become it).
            $rc = Invoke-Check -Dir $Dir
            $code = [int]($rc | Select-Object -Last 1)
            exit $code
        }
        'loop' {
            Invoke-Loop -Dir $Dir
            exit 1   # never reached: the loop runs until the task is stopped
        }
        'install' { Install-SelfHeal -Dir $Dir -Source $PSCommandPath }
        'uninstall' { Uninstall-SelfHeal -Dir $Dir }
    }
}
