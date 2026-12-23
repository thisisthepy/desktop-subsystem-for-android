# Checks the pure functions of subsystems/dsa/host/platform/windows/tools/measure.ps1.
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

. (Join-Path $PSScriptRoot '../../subsystems/dsa/host/platform/windows/tools/measure.ps1') -FunctionsOnly

$failures = 0
function Check([string]$Name, $Actual, $Expected) {
    if ($Actual -ne $Expected) {
        Write-Host "FAIL $Name`: got $Actual, expected $Expected"
        $script:failures++
    } else {
        Write-Host "ok   $Name"
    }
}

# nfr3: CPU time over wall time, as a share of one logical core.
Check 'nfr3_one_cpu_second_in_ten_minutes_is_a_sixth_of_a_percent' (Get-CorePercent 10 11 600) 0.167
Check 'nfr3_no_time_has_no_percentage' (Get-CorePercent 1 2 0) $null

# nfr1: the dozing total counts each page of the user's Android once, anonymous memory and
# file pages apart, from what each process counts in `dsa memory`.
$memory = [pscustomobject]@{
    guest = [pscustomobject]@{ total_pss_kb = 512000 }
    host = @(
        # The kernel: 300000 KiB of its own, 40000 of library pages it counts first, 60000
        # that its processes and the window manager count.
        [pscustomobject]@{ role = 'vm'; pid = 10; working_set_kb = 400000; mapped_kb = 40000; section_kb = 60000 }
        [pscustomobject]@{ role = 'vm'; pid = 11; working_set_kb = 200000; mapped_kb = 0; section_kb = 80000 }
        [pscustomobject]@{ role = 'window manager'; pid = 12; working_set_kb = 50000; mapped_kb = 10000; section_kb = 20000 }
        [pscustomobject]@{ role = 'service'; pid = 13; working_set_kb = 30000; mapped_kb = 0; section_kb = 10000 }
    )
}
$summary = Get-IdleMemorySummary $memory
Check 'nfr1_the_guests_anonymous_memory_counts_each_page_once' $summary.guest_anon_mib 410.2
Check 'nfr1_the_guests_file_pages_are_apart' $summary.guest_file_mib 39.1
Check 'nfr1_the_companion_processes_count_what_no_guest_process_counts' $summary.companions_anon_mib 39.1
Check 'nfr1_the_real_ram_is_anonymous_memory_and_file_pages_once' $summary.real_ram_mib 498
Check 'nfr1_the_idle_limit_is_100_mib' $summary.real_ram_limit_mib 100
Check 'nfr1_over_100_mib_is_not_under_the_limit' $summary.under_limit $false
Check 'nfr1_with_the_guest_and_the_service_listed_the_figure_is_complete' $summary.complete $true
Check 'nfr1_the_guest_pss_is_reported' $summary.guest_total_pss_mib 500

$small = [pscustomobject]@{ guest = $null; host = @(
    [pscustomobject]@{ role = 'vm'; pid = 10; working_set_kb = 60000; mapped_kb = 20000; section_kb = 0 }
    [pscustomobject]@{ role = 'service'; pid = 13; working_set_kb = 10000; mapped_kb = 0; section_kb = 0 }
) }
Check 'nfr1_under_100_mib_is_under_the_limit' (Get-IdleMemorySummary $small).under_limit $true

$noService = Get-IdleMemorySummary ([pscustomobject]@{ guest = $null; host = @([pscustomobject]@{ role = 'vm'; pid = 10; working_set_kb = 100000 }) })
Check 'nfr1_without_the_service_the_figure_is_incomplete' $noService.complete $false
$none = Get-IdleMemorySummary ([pscustomobject]@{ guest = $null; host = @([pscustomobject]@{ role = 'service'; pid = 13; working_set_kb = 1000 }) })
Check 'nfr1_without_the_guest_the_figure_is_incomplete' $none.complete $false

# nfr3: the guest's CPU time is its kernel's and every process's since the first reading.
$cpu = Get-GuestCpuDelta @{ 10 = 5.0; 11 = 1.0; 12 = 2.0 } @{ 10 = 6.0; 11 = 1.5; 20 = 0.25 }
Check 'nfr3_the_guests_cpu_is_each_processs_time_since_the_first_reading' $cpu.seconds 1.75
Check 'nfr3_a_guest_process_that_ended_is_counted_apart' $cpu.ended 1

# nfr4: the median of the repeated launches.
Check 'nfr4_the_median_of_an_odd_count_is_the_middle' (Get-Median @(900, 300, 500)) 500
Check 'nfr4_the_median_of_an_even_count_is_the_mean_of_the_middle_two' (Get-Median @(100, 400, 200, 300)) 250

# nfr4: a launch is timed to its first frame as the window says it, shown when known.
$frame = Get-FirstFrameSummary ([pscustomobject]@{ request_ms = 12.0; first_frame_ms = 845.3; first_shown_ms = 861.0 }) 900.4
Check 'nfr4_the_first_frame_shown_is_what_the_user_sees' $frame.seen_ms 861.0
Check 'nfr4_the_first_frame_presented_is_kept' $frame.first_frame_ms 845.3
Check 'nfr4_the_whole_command_is_rounded' $frame.command_ms 900
$unshown = Get-FirstFrameSummary ([pscustomobject]@{ request_ms = 12.0; first_frame_ms = 845.3; first_shown_ms = $null }) 900
Check 'nfr4_without_a_shown_time_the_presented_time_stands_in' $unshown.seen_ms 845.3

# fr5: the host clock in ms, as the DSA processes log it.
Check 'fr5_the_host_clock_is_ticks_over_frequency_in_ms' (ConvertTo-HostMs 25000000 10000000) 2500
Check 'fr5_no_ticks_is_zero' (ConvertTo-HostMs 0 10000000) 0

# fr5: the click numbers input-trace.py printed.
$trace = '{"clicks":[{"task":"7","host":1000.0,"first_frame":40.0,"first_visible_change":90.0,"next_screen":null}],"first_frame":{"count":1,"median":40.0,"p90":40.0},"first_visible_change":{"count":1,"median":90.0,"p90":90.0},"next_screen":null,"displayed":null}' | ConvertFrom-Json
$clicks = Get-ClickSummary $trace
Check 'fr5_each_press_is_counted' $clicks.presses 1
Check 'fr5_the_first_frame_median_is_reported' $clicks.first_frame.median_ms 40.0
Check 'fr5_the_first_visible_change_median_is_reported' $clicks.first_visible_change.median_ms 90.0
Check 'fr5_a_number_no_press_had_is_null' $clicks.next_screen $null
Check 'fr5_each_press_keeps_its_visible_change' $clicks.clicks[0].first_visible_change_ms 90.0
if ($failures) {
    Write-Host "$failures checks failed"
    exit 1
}
