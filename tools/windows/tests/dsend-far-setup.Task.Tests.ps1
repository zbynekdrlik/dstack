# SPDX-License-Identifier: MIT OR Apache-2.0
#
# The REAL Task Scheduler half of tools/windows/dsend-far-setup.ps1's tests
# (dstack #543), run by CI's Windows job (windows-2025, Windows PowerShell
# 5.1) only:
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File tools\windows\tests\dsend-far-setup.Task.Tests.ps1
# dsend-far-setup.Tests.ps1 checks the task's shape against fakes; this
# registers the script's own task for real, under a test name, with a
# harmless program as its action, DISABLED at once (its watchdog never
# fires), reads it back with the real Get-ScheduledTask and checks the same
# shape (Test-DsendFarTaskShape), then unregisters it. It needs the
# ScheduledTasks module, so it never runs on dev1's Linux pwsh.

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\dsend-far-setup.ps1')

$script:TaskName = "dstack-test-dsend-far-$PID"
$exe = Join-Path $env:SystemRoot 'System32\whoami.exe'
$arg = '--bridge b.lan:4791 --iface "Ethernet 2"'
$user = Get-CurrentUserId
$failed = 0
try {
    Register-DsendFarTask -Execute $exe -Argument $arg -UserId $user
    Disable-ScheduledTask -TaskName $script:TaskName | Out-Null
    $t = Get-ScheduledTask -TaskName $script:TaskName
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
    Unregister-ScheduledTask -TaskName $script:TaskName -Confirm:$false -ErrorAction SilentlyContinue
}
if (Get-ScheduledTask -TaskName $script:TaskName -ErrorAction SilentlyContinue) {
    $failed++
    Write-Host 'FAIL the test task is still registered'
}
Write-Host "$failed failed"
if ($failed -gt 0) { exit 1 }
exit 0
