# SPDX-License-Identifier: MIT OR Apache-2.0
#
# One-step setup of a far notebook (dstack #543, docs/windows-box.md "dsend
# in far mode on a notebook"): a PC with no Dante leg (Wi-Fi) sends its
# audio with `dsend --bridge <host:port>` to a far bridge that dcontroller
# hosts. Run it once, as the logged-on user (no elevation), from Windows
# PowerShell:
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File dsend-far-setup.ps1 -Bridge <host:port> [-Tag vX.Y.Z] [-Output <name>]
#
# What it does, in this order (a step that fails stops the run, exit 1):
#   1. Downloads dsend, dtray and dtray-cli of the tag from the GitHub release
#      with their .sha256 files and checks each hash, and that the
#      downloaded dtray-cli --version names the tag. Nothing running is
#      touched before all of that holds.
#   2. Disables and stops the `dsend-far` task (disabled, its watchdog cannot
#      start dsend again while the files are replaced), stops the dsend.exe
#      running from the folder or with --bridge on its command line (an older
#      far dsend elsewhere; a Dante-mode dsend is left alone) and every
#      dtray.exe (dtray is the one tray of the PC: an older copy elsewhere is
#      replaced by this one), then puts the three binaries into
#      %LOCALAPPDATA%\Programs\dstack under their plain names (dtray-cli's
#      --autostart looks for dtray.exe beside it): each one in place is
#      renamed aside to <name>.old first (a program that still runs cannot
#      be replaced, but can be renamed) and removed once nothing holds it. A run that fails after the
#      task was disabled enables it again.
#   3. `dtray-cli --autostart on` (the HKCU Run entry), then starts dtray in
#      this session.
#   4. Picks dsend's arguments (read first, before step 1, so a bridge name
#      that does not resolve stops nothing): --bridge, --output when -Output
#      is given, and --iface <alias> when the bridge is reached through a
#      virtual adapter (a VPN such as Tailscale, also a full tunnel that
#      carries the default route) or another interface than the default
#      route's: with it dsend waits at logon until that interface has its
#      address, instead of binding the Wi-Fi address when it starts before
#      the VPN is up (it keeps a held address: it would stay on the Wi-Fi
#      address, which the bridge refuses). A VPN address (100.64.0.0/10)
#      reached through a hardware interface, or no route at all, is a WARN:
#      the VPN is down, run the setup again once it is up.
#   5. Registers the `dsend-far` task: dsend.exe run directly (never through
#      cmd: closing a cmd window killed dsend with 0xC000013A on 8.12.2026),
#      as this user, Interactive (WASAPI loopback needs the user's audio
#      session), at logon AND by a watchdog trigger every minute with no end,
#      MultipleInstances IgnoreNew: while dsend runs the watchdog starts
#      nothing, a dsend that ended is started again within a minute (Task
#      Scheduler's restart-on-failure covers only a start that failed, never
#      an action that ran and ended). On battery too
#      (-AllowStartIfOnBatteries -DontStopIfGoingOnBatteries; a far
#      notebook's dsend stopped on battery, 7.12.2026), no time limit,
#      restart on a failed start every minute. The task is read back: one of
#      another shape is disabled and the run fails.
#   6. Starts the task, prints this PC's far line from `dtray-cli --print`
#      (about 30 s) for the user, and judges dsend's own far status
#      (%LOCALAPPDATA%\dstack\dsend\<name>.far.json, what dtray shows): exit 0
#      when it is fresh and `ok` (capturing, datagrams sent in the last
#      second, no send error), exit 1 otherwise (the setup stays in place;
#      the status line says why). That proves dsend sends; whether the
#      bridge plays it is read on the bridge (dcontroller).
# A re-run is an update (or a repair): the same steps, over what is there.
#
# -Tag defaults to the release this copy came from (the release job writes
# it in); the repo's copy has none and needs -Tag. -Output names the
# Windows output to capture (part of its name, as dsend's --output); without
# it dsend captures its own output (drivers/dsend-audio, "Speakers (dsend)")
# when installed, else the system's default.
#
# The bridge side (dcontroller's far bridge for this PC's name and
# address) is made by dcontroller; this script never touches it.

[CmdletBinding()]
param(
    [string]$Bridge = '',
    [string]$Tag = '',
    [string]$Output = '',
    [string]$Folder = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

$script:Repo = 'zbynekdrlik/dstack'
# The release job (.github/workflows/release.yml, far-setup) writes the tag
# here; the repo's copy keeps the marker.
$script:DefaultTag = '__DSTACK_TAG__'
$script:TaskName = 'dsend-far'
$script:Bins = @('dsend', 'dtray', 'dtray-cli')
$script:WatchdogMinutes = 1
# dsend's far status older than this is a stopped sender (dtray's STALE_MS).
$script:StaleMs = 5000
# dstack_endpoint::cli::NAME_MAX, and dsend's suffix.
$script:NameMax = 31
$script:Suffix = '-dsend'
$script:SetupExit = 1
$script:TaskDisabled = $false

# ---------------------------------------------------------------- pure parts

function Test-BridgeArg {
    # '' when $Bridge is host:port (a name or an address, port 1-65535).
    param([string]$Bridge)
    if ([string]::IsNullOrWhiteSpace($Bridge)) { return 'no -Bridge given (host:port of the far bridge, from dcontroller)' }
    if ($Bridge -notmatch '^([A-Za-z0-9][A-Za-z0-9.\-]*):([0-9]{1,5})$') {
        return "-Bridge '$Bridge' is not host:port"
    }
    $port = [int]$Matches[2]
    if ($port -lt 1 -or $port -gt 65535) { return "-Bridge '$Bridge': the port must be 1 to 65535" }
    ''
}

function Resolve-SetupTag {
    # -Tag, else the release's own tag written into this copy; vX.Y.Z only.
    param([string]$Tag, [string]$Default)
    $t = $Tag
    if ([string]::IsNullOrWhiteSpace($t)) {
        if ([string]::IsNullOrWhiteSpace($Default) -or $Default -eq ('__DSTACK' + '_TAG__')) {
            throw 'this copy names no release: give -Tag vX.Y.Z (or run the copy from the release)'
        }
        $t = $Default
    }
    if ($t -notmatch '^v[0-9]+\.[0-9]+\.[0-9]+$') { throw "the tag '$t' is not vX.Y.Z" }
    $t
}

function Get-AssetName {
    param([string]$Bin, [string]$Tag)
    "$Bin-$Tag-windows-x86_64.exe"
}

function Get-AssetUrl {
    param([string]$Tag, [string]$Name)
    "https://github.com/$($script:Repo)/releases/download/$Tag/$Name"
}

function Read-Sha256Line {
    # The hash of a sha256sum line ("<hash>  <name>" or "<hash> *<name>"),
    # lower case; the line must name the file.
    param([string]$Text, [string]$Name)
    $line = @(($Text -split "`n") | Where-Object { $_.Trim() -ne '' })
    if ($line.Count -lt 1 -or $line[0].Trim() -notmatch '^([0-9A-Fa-f]{64}) [ *](.+)$') {
        throw "the sha256 file of $Name is not a sha256sum line"
    }
    if ($Matches[2].Trim() -ne $Name) { throw "the sha256 file names '$($Matches[2].Trim())', not $Name" }
    $Matches[1].ToLowerInvariant()
}

function Get-DsendName {
    # dsend's device name on this PC, as dstack_endpoint::cli::default_name
    # makes it: every character but an ASCII letter or digit a '-', the
    # '-'s at both ends trimmed, at most NameMax with the suffix, 'pc' when
    # nothing is left.
    param([string]$ComputerName)
    $clean = -join ($ComputerName.ToCharArray() | ForEach-Object {
            if ("$_" -cmatch '^[A-Za-z0-9]$') { $_ } else { '-' }
        })
    $short = $clean.Trim('-')
    $room = $script:NameMax - $script:Suffix.Length
    if ($short.Length -gt $room) { $short = $short.Substring(0, $room) }
    $short = $short.TrimEnd('-')
    if ($short -eq '') { $short = 'pc' }
    "$short$($script:Suffix)"
}

function Get-IfaceChoice {
    # The interface dsend is pinned to: the bridge's route's, when it is a
    # virtual adapter (a VPN such as Tailscale, also one that carries the
    # default route: a full tunnel or an exit node) or not the default
    # route's; '' for a bridge on the default route's hardware interface
    # (the LAN: dsend follows the route to the bridge by itself) or with no
    # route to it.
    param([string]$BridgeAlias, [string]$DefaultAlias, [bool]$BridgeVirtual)
    if ([string]::IsNullOrWhiteSpace($BridgeAlias)) { return '' }
    if ($BridgeVirtual) { return $BridgeAlias }
    if ([string]::IsNullOrWhiteSpace($DefaultAlias) -or $BridgeAlias -eq $DefaultAlias) { return '' }
    $BridgeAlias
}

function Get-RouteNote {
    # A WARN about the route to the bridge, '' when there is none to say: no
    # route at all, or a VPN address (100.64.0.0/10, Tailscale's) reached
    # through a hardware interface (the VPN is down: nothing gets pinned).
    param([string]$Address, [string]$BridgeAlias, [bool]$BridgeVirtual)
    if ([string]::IsNullOrWhiteSpace($BridgeAlias)) {
        return "no route to the bridge $Address now: is its network or VPN up? Run the setup again once it is"
    }
    $o = @($Address.Split('.') | ForEach-Object { [int]$_ })
    if (-not $BridgeVirtual -and $o.Count -eq 4 -and $o[0] -eq 100 -and $o[1] -ge 64 -and $o[1] -le 127) {
        return "the bridge $Address is a VPN address (100.64.0.0/10) but is reached through the hardware interface '$BridgeAlias': is the VPN down? Start it and run the setup again"
    }
    ''
}

function Format-DsendArguments {
    # dsend's command line in the task: the bridge, --iface when pinned,
    # and --output only when named (without it dsend captures its own
    # output, else the default).
    param([string]$Bridge, [string]$Output, [string]$Iface = '')
    $a = "--bridge $Bridge"
    foreach ($pair in @(@('--iface', $Iface, '-Iface'), @('--output', $Output, '-Output'))) {
        if (-not [string]::IsNullOrWhiteSpace($pair[1])) {
            if ($pair[1].Contains('"')) { throw "$($pair[2]) '$($pair[1])' holds a quote" }
            $a += " $($pair[0]) `"$($pair[1])`""
        }
    }
    $a
}

function Select-FarLine {
    # This PC's far line from `dtray-cli --print` (case aside), or $null.
    param([string[]]$Lines, [string]$Name)
    $head = "${Name}: far "
    foreach ($l in @($Lines)) {
        if ($null -ne $l -and $l.StartsWith($head, [StringComparison]::OrdinalIgnoreCase)) { return $l }
    }
    $null
}

function Get-ProofProblem {
    # '' when dsend's far status ($Status, its .far.json read) shows a
    # sender that sends at $NowMs: fresh (dtray's 5 s) and `ok` (capturing,
    # datagrams sent in the last second, no send error, nothing
    # unavailable); else why not, with dsend's own line.
    param($Status, [long]$NowMs)
    if ($null -eq $Status) { return "no far status of this PC's dsend" }
    $age = $NowMs - [long]$Status.unix_ms
    if ($age -gt $script:StaleMs) { return "the far sender is stopped (its status is $([math]::Floor($age / 1000)) s old)" }
    if ([string]$Status.state -ne 'ok') { return "the far sender does not send: $($Status.line)" }
    ''
}

function Select-FarProcesses {
    # What a (re)install stops: a dsend running from the folder or with
    # --bridge on its command line (a far dsend, here or elsewhere), and
    # every dtray. A Dante-mode dsend elsewhere is left alone.
    param($Processes, [string]$Folder)
    $own = [IO.Path]::Combine($Folder, 'dsend.exe')
    @(@($Processes) | Where-Object { $null -ne $_ } | Where-Object {
            $_.Name -eq 'dtray.exe' -or
            ($_.Name -eq 'dsend.exe' -and ($_.Path -eq $own -or ([string]$_.CommandLine) -match '(^|\s)--bridge(\s|$)'))
        })
}

function Test-DsendFarTaskShape {
    # What the registered task must be, '' when it is (the header's step 5).
    param([Parameter(Mandatory)]$Task, [Parameter(Mandatory)][string]$Execute,
        [Parameter(Mandatory)][string]$Argument, [Parameter(Mandatory)][string]$UserId)
    $acts = @($Task.Actions)
    if ($acts.Count -ne 1 -or $acts[0].Execute -ne $Execute -or $acts[0].Arguments -ne $Argument) {
        return "the task's action is not '$Execute $Argument'"
    }
    # Task Scheduler may read the user back without its domain: by name.
    $runsAs = ([string]$Task.Principal.UserId -split '\\')[-1]
    if ($runsAs -ine ($UserId -split '\\')[-1]) { return "the task runs as '$($Task.Principal.UserId)', not $UserId" }
    if ([string]$Task.Principal.LogonType -ne 'Interactive') { return "the task's logon type is $($Task.Principal.LogonType), not Interactive" }
    $triggers = @($Task.Triggers)
    $logon = @($triggers | Where-Object { $_.CimClass.CimClassName -eq 'MSFT_TaskLogonTrigger' })
    if ($logon.Count -ne 1) { return "$($logon.Count) logon triggers (need 1)" }
    $want = 'PT{0}M' -f $script:WatchdogMinutes
    $dog = @($triggers | Where-Object { $_.Repetition -and $_.Repetition.Interval -eq $want -and [string]::IsNullOrEmpty($_.Repetition.Duration) })
    if ($dog.Count -ne 1 -or $triggers.Count -ne 2) {
        return "no watchdog trigger repeating every $($script:WatchdogMinutes) min without end (beside the logon trigger)"
    }
    $s = $Task.Settings
    # An update registers over the task it disabled: the new one must be on.
    if ([string]$s.Enabled -ne 'True') { return 'the task is disabled' }
    if ([string]$s.DisallowStartIfOnBatteries -ne 'False' -or [string]$s.StopIfGoingOnBatteries -ne 'False') {
        return 'the task does not run on battery'
    }
    if ([string]$s.ExecutionTimeLimit -ne 'PT0S') { return "the task has a time limit ($($s.ExecutionTimeLimit))" }
    if ([string]$s.MultipleInstances -ne 'IgnoreNew') { return "MultipleInstances is $($s.MultipleInstances), not IgnoreNew" }
    if ([int]$s.RestartCount -lt 1 -or [string]$s.RestartInterval -ne $want) { return 'no restart on a failed start every minute' }
    ''
}

# --------------------------------------------------------- side-effect layer

function Save-Url {
    param([string]$Url, [string]$Path)
    # Windows PowerShell 5.1's progress bar slows a download many times.
    $ProgressPreference = 'SilentlyContinue'
    Invoke-WebRequest -UseBasicParsing -Uri $Url -OutFile $Path
}

function Get-CurrentUserId {
    [Security.Principal.WindowsIdentity]::GetCurrent().Name
}

function Get-NowMs {
    [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
}

function Read-Processes {
    # dsend and dtray processes: name, id, path, command line.
    @(Get-CimInstance -ClassName Win32_Process -Filter "Name='dsend.exe' OR Name='dtray.exe'" | ForEach-Object {
            [pscustomobject]@{ Name = $_.Name; Id = $_.ProcessId; Path = $_.ExecutablePath; CommandLine = $_.CommandLine }
        })
}

function Stop-FarProcess {
    param($Process)
    Stop-Process -Id $Process.Id -Force -ErrorAction SilentlyContinue
    Wait-Process -Id $Process.Id -Timeout 10 -ErrorAction SilentlyContinue
}

function Start-Dtray {
    param([string]$Folder)
    Start-Process -FilePath (Join-Path $Folder 'dtray.exe') | Out-Null
}

function Invoke-DtrayCli {
    # dtray-cli's exit code and lines (stdout and stderr; a native stderr
    # line is an ErrorRecord in Windows PowerShell, read as its text). A
    # dtray-cli that is not there, or did not start, throws.
    param([string]$Folder, [string[]]$Arguments)
    $exe = Join-Path $Folder 'dtray-cli.exe'
    if (-not (Test-Path -LiteralPath $exe)) { throw "no $exe" }
    $global:LASTEXITCODE = -1
    $ErrorActionPreference = 'Continue'
    $lines = @(& $exe @Arguments 2>&1 | ForEach-Object { "$_" })
    if ($global:LASTEXITCODE -eq -1) { throw "$exe did not run: $($lines -join ' ')" }
    @{ Exit = $global:LASTEXITCODE; Lines = $lines }
}

function Read-RouteAlias {
    # The interface alias Windows sends to $Address through, '' when none.
    param([string]$Address)
    $r = @(Find-NetRoute -RemoteIPAddress $Address -ErrorAction SilentlyContinue | Where-Object { $_.InterfaceAlias })
    if ($r.Count -eq 0) { return '' }
    [string]$r[0].InterfaceAlias
}

function Read-AdapterVirtual {
    # Whether the adapter $Alias is virtual (a VPN's: Wintun, WireGuard,
    # TAP); $false for a hardware adapter or one Get-NetAdapter does not
    # list.
    param([string]$Alias)
    $a = @(Get-NetAdapter -InterfaceAlias $Alias -ErrorAction SilentlyContinue)
    if ($a.Count -eq 0) { return $false }
    -not [bool]$a[0].HardwareInterface
}

function Resolve-BridgeAddress {
    # The bridge host's IPv4 address (an address as it is, a name looked up).
    param([string]$BridgeHost)
    $ip = $null
    if ([Net.IPAddress]::TryParse($BridgeHost, [ref]$ip)) { return $ip.ToString() }
    $v4 = @([Net.Dns]::GetHostAddresses($BridgeHost) | Where-Object { $_.AddressFamily -eq 'InterNetwork' })
    if ($v4.Count -eq 0) { throw "the bridge's name $BridgeHost has no IPv4 address" }
    $v4[0].ToString()
}

function Read-FarStatus {
    # dsend's far status (what dtray reads), $null when there is none.
    param([string]$Name)
    $path = Join-Path $env:LOCALAPPDATA "dstack\dsend\$Name.far.json"
    if (-not (Test-Path -LiteralPath $path)) { return $null }
    Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
}

function Register-DsendFarTask {
    param([string]$Execute, [string]$Argument, [string]$UserId)
    $action = New-ScheduledTaskAction -Execute $Execute -Argument $Argument
    $logon = New-ScheduledTaskTrigger -AtLogOn -User $UserId
    $watchdog = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Minutes $script:WatchdogMinutes)
    $principal = New-ScheduledTaskPrincipal -UserId $UserId -LogonType Interactive -RunLevel Limited
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -MultipleInstances IgnoreNew -ExecutionTimeLimit ([TimeSpan]::Zero) `
        -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes $script:WatchdogMinutes)
    Register-ScheduledTask -TaskName $script:TaskName -Action $action -Trigger @($logon, $watchdog) `
        -Principal $principal -Settings $settings -Force | Out-Null
}

function Write-Step {
    param([string]$Text)
    Write-Host $Text
}

# ---------------------------------------------------------------- the run

function Install-Binary {
    # Puts the checked $From at $To. A program that still runs from $To
    # (marek-nb, 9.12.2026: a dsend in rundown, listed with no path, so not
    # stopped and not waited for) cannot be replaced ("Cannot create a file
    # when that file already exists.") but can be renamed: the one in place
    # goes aside to <name>.old (a unique name when an older .old is still
    # held), the new one moves in, and the old one is removed when nothing
    # holds it any more, else at the next run.
    param([string]$From, [string]$To)
    $folder = Split-Path -Parent $To
    $leaf = Split-Path -Leaf $To
    foreach ($old in @(Get-ChildItem -LiteralPath $folder -Filter "$leaf.*old" -File -ErrorAction SilentlyContinue)) {
        try { Remove-Item -LiteralPath $old.FullName -Force -ErrorAction Stop; Write-Step "removed the old $($old.Name)" }
        catch { Write-Step "kept the old $($old.Name) (still in use; removed at the next run)" }
    }
    $aside = $null
    if (Test-Path -LiteralPath $To) {
        $aside = "$To.old"
        if (Test-Path -LiteralPath $aside) { $aside = "$To.$([DateTime]::UtcNow.Ticks).old" }
        Move-Item -LiteralPath $To -Destination $aside
    }
    try {
        Move-Item -LiteralPath $From -Destination $To
    } catch {
        if ($aside) { Move-Item -LiteralPath $aside -Destination $To -ErrorAction SilentlyContinue }
        throw
    }
    if ($aside) {
        try { Remove-Item -LiteralPath $aside -Force -ErrorAction Stop }
        catch { Write-Step "the old $leaf still runs: kept as $(Split-Path -Leaf $aside), removed at the next run" }
    }
}

function Install-FarBinaries {
    # Steps 1 and 2: all three downloaded and checked into
    # <folder>\.download, then what runs is stopped and the binaries are
    # moved into place. $script:TaskDisabled says whether the task was
    # disabled here (the run enables it again when it fails before the new
    # one is registered).
    param([string]$Tag, [string]$Folder)
    $staging = Join-Path $Folder '.download'
    if (Test-Path -LiteralPath $staging) { Remove-Item -LiteralPath $staging -Recurse -Force }
    New-Item -ItemType Directory -Path $staging -Force | Out-Null
    foreach ($bin in $script:Bins) {
        $name = Get-AssetName -Bin $bin -Tag $Tag
        $file = Join-Path $staging "$bin.exe"
        $shaFile = Join-Path $staging "$bin.exe.sha256"
        Save-Url -Url (Get-AssetUrl -Tag $Tag -Name $name) -Path $file
        Save-Url -Url (Get-AssetUrl -Tag $Tag -Name "$name.sha256") -Path $shaFile
        $want = Read-Sha256Line -Text ([IO.File]::ReadAllText($shaFile)) -Name $name
        $got = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($got -ne $want) { throw "the sha256 of $name is $got, the release says ${want}: not installed" }
        Write-Step "checked $name (sha256 $got)"
    }
    $version = Invoke-DtrayCli -Folder $staging -Arguments @('--version')
    $want = "dtray $($Tag.Substring(1))"
    if ($version.Exit -ne 0 -or @($version.Lines) -notcontains $want) {
        throw "dtray-cli --version says '$(@($version.Lines) -join ' ')', not $want ($Tag): not installed"
    }
    if (Get-ScheduledTask -TaskName $script:TaskName -ErrorAction SilentlyContinue) {
        Disable-ScheduledTask -TaskName $script:TaskName | Out-Null
        $script:TaskDisabled = $true
        Stop-ScheduledTask -TaskName $script:TaskName | Out-Null
        Write-Step "disabled and stopped the task $($script:TaskName)"
    }
    foreach ($p in @(Select-FarProcesses -Processes (Read-Processes) -Folder $Folder)) {
        Stop-FarProcess -Process $p
        Write-Step "stopped $($p.Path)"
    }
    foreach ($bin in $script:Bins) {
        Install-Binary -From (Join-Path $staging "$bin.exe") -To (Join-Path $Folder "$bin.exe")
    }
    Remove-Item -LiteralPath $staging -Recurse -Force
    Write-Step "installed dsend.exe, dtray.exe and dtray-cli.exe $Tag in $Folder"
}

function Invoke-FarSetup {
    # The whole setup (the header's steps). Sets $script:SetupExit: 0 when
    # dsend's far status proves it sends, else 1; a failed step throws.
    param([string]$Bridge, [string]$Tag, [string]$Output = '', [string]$Folder = '',
        [string]$ComputerName = $env:COMPUTERNAME)
    $script:SetupExit = 1
    $problem = Test-BridgeArg $Bridge
    if ($problem) { throw $problem }
    $t = Resolve-SetupTag -Tag $Tag -Default $script:DefaultTag
    [void](Format-DsendArguments -Bridge $Bridge -Output $Output)
    if ([string]::IsNullOrWhiteSpace($Folder)) { $Folder = Join-Path $env:LOCALAPPDATA 'Programs\dstack' }
    Write-Step "dstack $t far setup: bridge $Bridge, folder $Folder"

    # The route to the bridge, before anything is touched (a name that does
    # not resolve fails here, with nothing stopped).
    $address = Resolve-BridgeAddress ($Bridge -split ':')[0]
    $viaBridge = Read-RouteAlias $address
    $virtual = if ($viaBridge) { Read-AdapterVirtual $viaBridge } else { $false }
    $viaDefault = Read-RouteAlias '192.0.2.1'
    $kind = if ($virtual) { 'virtual' } else { 'hardware' }
    Write-Step "the bridge ($address) is reached through '$viaBridge' ($kind), the default route through '$viaDefault'"
    $note = Get-RouteNote -Address $address -BridgeAlias $viaBridge -BridgeVirtual $virtual
    if ($note) { Write-Step "WARN: $note" }
    $iface = Get-IfaceChoice -BridgeAlias $viaBridge -DefaultAlias $viaDefault -BridgeVirtual $virtual
    if ($iface) { Write-Step "dsend gets --iface `"$iface`": at logon it waits for that interface's address" }
    $arguments = Format-DsendArguments -Bridge $Bridge -Output $Output -Iface $iface
    New-Item -ItemType Directory -Path $Folder -Force | Out-Null

    $registered = $false
    $script:TaskDisabled = $false
    try {
        Install-FarBinaries -Tag $t -Folder $Folder

        $auto = Invoke-DtrayCli -Folder $Folder -Arguments @('--autostart', 'on')
        if ($auto.Exit -ne 0) { throw "dtray-cli --autostart on failed (exit $($auto.Exit)): $(@($auto.Lines) -join ' ')" }
        Start-Dtray -Folder $Folder
        Write-Step 'dtray: autostart on, started'

        $exe = Join-Path $Folder 'dsend.exe'
        $user = Get-CurrentUserId
        Register-DsendFarTask -Execute $exe -Argument $arguments -UserId $user
        $registered = $true
        $shape = Test-DsendFarTaskShape -Task (Get-ScheduledTask -TaskName $script:TaskName) -Execute $exe -Argument $arguments -UserId $user
        if ($shape) {
            Disable-ScheduledTask -TaskName $script:TaskName | Out-Null
            throw "the task $($script:TaskName) reads back wrong: $shape (registered but disabled)"
        }
        Start-ScheduledTask -TaskName $script:TaskName | Out-Null
        Write-Step "the task $($script:TaskName) runs '$exe $arguments' as $user (at logon, a watchdog every minute, on battery too); started"
    } catch {
        # The old task, disabled for the update, runs again; a new one that
        # read back wrong stays disabled.
        if ($script:TaskDisabled -and -not $registered) {
            Enable-ScheduledTask -TaskName $script:TaskName | Out-Null
            Write-Step "enabled the task $($script:TaskName) again"
        }
        throw
    }

    Write-Step 'reading dtray-cli --print (about 30 s) ...'
    $name = Get-DsendName $ComputerName
    $print = Invoke-DtrayCli -Folder $Folder -Arguments @('--print')
    $line = Select-FarLine -Lines $print.Lines -Name $name
    if ($null -ne $line) { Write-Step $line } else { Write-Step "dtray shows no far line of $name" }
    $problem = Get-ProofProblem -Status (Read-FarStatus $name) -NowMs (Get-NowMs)
    if ($problem) {
        Write-Step "FAIL: $problem; the setup is in place (dsend's log: %LOCALAPPDATA%\dstack\dsend\$name.log)"
        $script:SetupExit = 1
        return
    }
    Write-Step "OK: $name sends to the far bridge $Bridge (whether the bridge plays it is read on the bridge)"
    $script:SetupExit = 0
}

# ---------------------------------------------------------------------- main

# Dot-sourced (the tests): define the functions only.
if ($MyInvocation.InvocationName -ne '.') {
    # Windows PowerShell 5.1 may not offer TLS 1.2 by default; GitHub needs it.
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    Invoke-FarSetup -Bridge $Bridge -Tag $Tag -Output $Output -Folder $Folder
    exit $script:SetupExit
}
