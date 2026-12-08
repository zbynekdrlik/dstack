# SPDX-License-Identifier: MIT OR Apache-2.0
#
# The REAL Task Scheduler half of tools/windows/dsend-far-setup.ps1's tests
# (dstack #543), run by CI's Windows job (windows-2025, Windows PowerShell
# 5.1) only:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File tools\windows\tests\dsend-far-setup.Task.Tests.ps1
# dsend-far-setup.Tests.ps1 checks the task's shape against fakes; this
# registers the script's own task for real, under a test name, with a
# harmless program as its action, the way an update does (registered,
# disabled, registered again), reads it back with the real
# Get-ScheduledTask and checks the same shape (Test-DsendFarTaskShape,
# enabled included), then disables and unregisters it within seconds (its
# watchdog's first start is a minute away). The real route readers
# (Find-NetRoute, Get-NetAdapter) are read on the runner too. It needs the
# ScheduledTasks module, so it never runs on dev1's Linux pwsh.

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\dsend-far-setup.ps1')

$script:TaskName = "dstack-test-dsend-far-$PID"
$exe = Join-Path $env:SystemRoot 'System32\whoami.exe'
$arg = '--bridge b.lan:4791 --iface "Ethernet 2"'
$user = Get-CurrentUserId
$failed = 0
try {
    # The update path: registered, disabled (as the setup does before it
    # replaces the files), registered again: the new task must be enabled.
    Register-DsendFarTask -Execute $exe -Argument $arg -UserId $user
    Disable-ScheduledTask -TaskName $script:TaskName | Out-Null
    Register-DsendFarTask -Execute $exe -Argument $arg -UserId $user
    $t = Get-ScheduledTask -TaskName $script:TaskName
    Write-Host "read back: state $($t.State), enabled $($t.Settings.Enabled)"
    Write-Host "read back: user '$($t.Principal.UserId)', logon type $($t.Principal.LogonType)"
    foreach ($tr in @($t.Triggers)) {
        Write-Host "  trigger $($tr.CimClass.CimClassName): every '$($tr.Repetition.Interval)', for '$($tr.Repetition.Duration)'"
    }
    $s = $t.Settings
    Write-Host "  settings: DisallowStartIfOnBatteries $($s.DisallowStartIfOnBatteries), StopIfGoingOnBatteries $($s.StopIfGoingOnBatteries), ExecutionTimeLimit $($s.ExecutionTimeLimit), MultipleInstances $($s.MultipleInstances), RestartCount $($s.RestartCount), RestartInterval $($s.RestartInterval)"
    $shape = Test-DsendFarTaskShape -Task $t -Execute $exe -Argument $arg -UserId $user
    if ($shape -eq '') { Write-Host 'ok   the real task reads back in the far sender''s shape' }
    else { $failed++; Write-Host "FAIL the real task reads back wrong: $shape" }
} catch {
    $failed++
    Write-Host "FAIL the real task (threw: $($_.Exception.Message))"
} finally {
    Disable-ScheduledTask -TaskName $script:TaskName -ErrorAction SilentlyContinue | Out-Null
    Unregister-ScheduledTask -TaskName $script:TaskName -Confirm:$false -ErrorAction SilentlyContinue
}
# The real route readers (Find-NetRoute, Get-NetAdapter) on the runner.
try {
    $default = Read-RouteAlias '192.0.2.1'
    $adapters = @(Get-NetAdapter | ForEach-Object { $_.Name })
    $virtual = Read-AdapterVirtual $default
    $none = Read-AdapterVirtual 'no-such-adapter-dstack-test'
    Write-Host "default route through '$default' (virtual $virtual); adapters: $($adapters -join ', ')"
    if ($default -ne '' -and $adapters -contains $default -and $virtual -is [bool] -and $none -eq $false) {
        Write-Host 'ok   the real route readers name an adapter of the PC'
    } else { $failed++; Write-Host 'FAIL the real route readers' }
} catch {
    $failed++
    Write-Host "FAIL the real route readers (threw: $($_.Exception.Message))"
}
if (Get-ScheduledTask -TaskName $script:TaskName -ErrorAction SilentlyContinue) {
    $failed++
    Write-Host 'FAIL the test task is still registered'
}
Write-Host "$failed failed"
if ($failed -gt 0) { exit 1 }
exit 0
