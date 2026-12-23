<#
.SYNOPSIS
Measures the signed-in user's Android on this PC: idle memory, memory returned after a stop,
idle CPU, how long an app's window takes to show its first frame, and how long a click takes
to show.

.DESCRIPTION
Run it from a PowerShell 7 prompt as the user whose Android is measured. Some numbers need
an elevated prompt: only an administrator may read the service's memory. What cannot be read
is printed as such, never guessed.

Memory is counted as `dsa memory` reports it: every page of the user's Android once. A page
only one process has counts for it; a page several of them share (memory the kernel lends,
program and library files) counts once, not in every working set that holds it. Each figure
is split into anonymous memory and file pages, which the host can drop and read again.

Each part prints its numbers and the environment they were taken in (RAM, CPU, Windows
build), so they can be recorded as they are. -Json prints the same as one JSON object.

  -Part memory   Waits until Android is Dozing and has run -SettleMinutes (10) since it
                 started, then reads `dsa memory`: the guest's total PSS, the memory of
                 Android's kernel and processes, the window processes and the service. The
                 total real RAM is compared with the idle limit: under 100 MiB with no app
                 open.
  -Part cpu      Samples the CPU time of Android's kernel and processes and of the DSA
                 processes for -CpuMinutes (10) while Android is Dozing, as a percentage of
                 one logical core.
  -Part window   For each -Package, with Android Dozing: the time from the launch request
                 to the app's new window presenting its first frame and to that frame being
                 shown on the screen, as `dsa launch --wait-first-frame` reads them from the
                 window. With -Cold, it also stops Android first and measures the start to
                 Active, then the launch, and their sum.
  -Part click    Opens the first -Package and presses at -TapX, -TapY (Android display
                 pixels in its task) -Repeat times with `dsa tap`, which sends the press
                 through the local API: the mouse never moves and no other window gets
                 input. Then reads the input trace with scripts/input-trace.py and reports,
                 for each press, the time to the first app frame, to the first visible change
                 around the press point, and to the next screen. The input trace must be on
                 (`dsa settings set input-trace on` as an administrator, then reopen the
                 app). With -Relaunch the app is stopped and opened again before each press,
                 so a press that opens another screen is measured from the same screen.
  -Part return   Opens each -Package, stops Android, and measures how long its kernel and
                 every one of its processes take to end, which gives their memory back to
                 the host, and how much came back.
  -Part open     Opens the first -Package, leaves it untouched for a minute, then reads
                 `dsa memory` (with the guest kernel's breakdown) and each DSA process's
                 private working set. The total, each page once, is recorded; with an app
                 open there is no fixed limit.
  -Part close    Opens the first -Package, closes its window, and reads the memory of
                 Android's kernel and processes every second for 30 seconds: how much went
                 back to the host, and how fast.
  -Part grow     Reads the service log's "memory:" lines and the guest's total memory while
                 each -Package is opened in turn, then closed: whether Android's memory grew when the
                 guest ran short and shrank back once it was calm. Needs an elevated prompt
                 to read the service log.
  -Part all      memory, cpu, window and return, in that order (the default).

.EXAMPLE
pwsh -File measure.ps1 -Part memory
pwsh -File measure.ps1 -Part window -Package com.android.settings -Cold
pwsh -File measure.ps1 -Part click -Package com.android.settings -TapX 300 -TapY 400 -Repeat 10 -Relaunch
#>
[CmdletBinding()]
param(
    [ValidateSet('all', 'memory', 'cpu', 'window', 'return', 'open', 'close', 'click', 'grow')]
    [string]$Part = 'all',
    [string]$Dsa = 'dsa',
    [string[]]$Package = @('com.android.settings'),
    [double]$SettleMinutes = 10,
    [double]$CpuMinutes = 10,
    [int]$Repeat = 3,
    [switch]$Cold,
    [double]$ReturnTimeoutSeconds = 120,
    [switch]$Json,
    # Where -Part click presses, in Android display pixels from the task's top left corner.
    [int]$TapX = 200,
    [int]$TapY = 300,
    # How long -Part click leaves between presses, in milliseconds.
    [int]$TapGapMs = 2000,
    [switch]$Relaunch,
    # The input trace merge tool -Part click runs.
    [string]$InputTrace = (Join-Path $PSScriptRoot '../../../../../../scripts/input-trace.py'),
    # Defines the functions and returns, for the tests.
    [switch]$FunctionsOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# The idle memory requirement: with no app open, every DSA process together (the service, the
# kernel's process, Android's processes, the window manager, the renderer and the app windows)
# holds less than this much real RAM, each page once, in MiB.
$IdleRealRamLimitMib = 100

function ConvertTo-Mib([double]$Kb) { [math]::Round($Kb / 1024, 1) }

# The CPU used between two samples as a percentage of one logical core.
function Get-CorePercent([double]$CpuSecondsBefore, [double]$CpuSecondsAfter, [double]$WallSeconds) {
    if ($WallSeconds -le 0) { return $null }
    [math]::Round(($CpuSecondsAfter - $CpuSecondsBefore) / $WallSeconds * 100, 3)
}

# A process's figure in KiB from `dsa memory --json`, 0 when an older service does not give it.
function Get-HostKb($Process, [string]$Name) {
    $field = $Process.PSObject.Properties[$Name]
    if ($null -ne $field -and $null -ne $field.Value) { [double]$field.Value } else { 0.0 }
}

# What `dsa memory --json` reports, each page once: for the guest (its kernel and its
# processes) and for every process of the user's Android, the anonymous memory (each process's
# working set without the file pages it counts and without what another process counts) and
# the file pages.
function Get-SharedOnce($Memory) {
    $summary = [ordered]@{
        guest_anon_kb = 0.0; guest_file_kb = 0.0; anon_kb = 0.0; file_kb = 0.0
        guest_found = $false; service_listed = $false; guest_pids = @()
    }
    foreach ($p in @($Memory.host)) {
        $file = Get-HostKb $p 'mapped_kb'
        $anon = [math]::Max(0.0, [double]$p.working_set_kb - $file - (Get-HostKb $p 'section_kb'))
        $summary.anon_kb += $anon
        $summary.file_kb += $file
        if ($p.role -eq 'vm') {
            $summary.guest_found = $true
            $summary.guest_anon_kb += $anon
            $summary.guest_file_kb += $file
            $summary.guest_pids += [int]$p.pid
        }
        if ($p.role -eq 'service') { $summary.service_listed = $true }
    }
    $summary
}

# The idle memory figures from what `dsa memory --json` reports: every DSA process's memory,
# each page once, as anonymous memory and file pages, against the idle limit. The figure is
# complete only when the report lists both Android's processes and the service.
function Get-IdleMemorySummary($Memory) {
    $once = Get-SharedOnce $Memory
    $totalKb = $once.anon_kb + $once.file_kb
    $guestPssKb = if ($Memory.guest) { [double]$Memory.guest.total_pss_kb } else { $null }
    [ordered]@{
        guest_total_pss_mib = if ($null -ne $guestPssKb) { ConvertTo-Mib $guestPssKb } else { $null }
        guest_anon_mib = if ($once.guest_found) { ConvertTo-Mib $once.guest_anon_kb } else { $null }
        guest_file_mib = if ($once.guest_found) { ConvertTo-Mib $once.guest_file_kb } else { $null }
        companions_anon_mib = ConvertTo-Mib ($once.anon_kb - $once.guest_anon_kb)
        anon_mib = ConvertTo-Mib $once.anon_kb
        file_mib = ConvertTo-Mib $once.file_kb
        real_ram_mib = ConvertTo-Mib $totalKb
        real_ram_limit_mib = $IdleRealRamLimitMib
        complete = $once.guest_found -and $once.service_listed
        under_limit = (ConvertTo-Mib $totalKb) -lt $IdleRealRamLimitMib
    }
}

# The CPU seconds Android's kernel and processes used between two readings (process ID to its
# CPU seconds so far): each process's time since the first reading, all of it for one that
# started since. A process that ended in between is in neither total, so it is counted apart.
function Get-GuestCpuDelta([hashtable]$Before, [hashtable]$After) {
    $seconds = 0.0
    foreach ($id in $After.Keys) {
        $from = if ($Before.ContainsKey($id)) { $Before[$id] } else { 0.0 }
        $seconds += [math]::Max(0.0, $After[$id] - $from)
    }
    $ended = @($Before.Keys | Where-Object { -not $After.ContainsKey($_) }).Count
    [ordered]@{ seconds = $seconds; ended = $ended }
}

# The middle of a list of numbers.
function Get-Median([double[]]$Values) {
    if ($Values.Count -eq 0) { return $null }
    $sorted = $Values | Sort-Object
    $mid = [int][math]::Floor($sorted.Count / 2)
    if ($sorted.Count % 2) { return $sorted[$mid] }
    ($sorted[$mid - 1] + $sorted[$mid]) / 2
}

# The host's monotonic clock in milliseconds, as every DSA process logs it: the performance
# counter's ticks over its frequency.
function ConvertTo-HostMs([long]$Ticks, [long]$Frequency) {
    if ($Ticks -le 0 -or $Frequency -le 0) { return 0.0 }
    [double]([decimal]$Ticks * 1000 / [decimal]$Frequency)
}

# What `dsa launch --wait-first-frame --json` printed, as one launch's numbers. The shown
# time stands in for the first frame when it is known, since that is when the user sees it.
function Get-FirstFrameSummary($Frame, [double]$CommandMs) {
    [ordered]@{
        request_ms = $Frame.request_ms
        first_frame_ms = $Frame.first_frame_ms
        first_shown_ms = $Frame.first_shown_ms
        seen_ms = if ($null -ne $Frame.first_shown_ms) { $Frame.first_shown_ms } else { $Frame.first_frame_ms }
        command_ms = [math]::Round($CommandMs)
    }
}

# The click numbers scripts/input-trace.py --json printed: each press's three times and the
# median and 90th percentile of each.
function Get-ClickSummary($Trace) {
    $pick = { param($name) if ($Trace.$name) { [ordered]@{ count = $Trace.$name.count; median_ms = $Trace.$name.median; p90_ms = $Trace.$name.p90 } } else { $null } }
    [ordered]@{
        presses = @($Trace.clicks).Count
        first_frame = & $pick 'first_frame'
        first_visible_change = & $pick 'first_visible_change'
        next_screen = & $pick 'next_screen'
        clicks = @($Trace.clicks | ForEach-Object {
            [ordered]@{ first_frame_ms = $_.first_frame; first_visible_change_ms = $_.first_visible_change; next_screen_ms = $_.next_screen }
        })
    }
}

if ($FunctionsOnly) { return }

function Invoke-Dsa {
    $output = & $Dsa @args 2>&1
    if ($LASTEXITCODE -ne 0) { throw "dsa $($args -join ' ') failed: $output" }
    ($output | Where-Object { $_ -is [string] }) -join "`n"
}

function Get-DsaJson { Invoke-Dsa @args --json | ConvertFrom-Json }

function Get-State { (Get-DsaJson status).state }

function Get-Environment {
    $os = Get-CimInstance Win32_OperatingSystem
    $cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
    [ordered]@{
        ram_gib = [math]::Round($os.TotalVisibleMemorySize / 1MB, 1)
        cpu = $cpu.Name.Trim()
        logical_cores = [Environment]::ProcessorCount
        windows_build = "$($os.Version) ($($os.Caption))"
        elevated = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
            [Security.Principal.WindowsBuiltInRole]::Administrator)
        taken_at = (Get-Date).ToString('s')
    }
}

function Wait-State([string]$State, [double]$TimeoutSeconds) {
    $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
    while ((Get-Date) -lt $deadline) {
        if ((Get-State) -eq $State) { return $true }
        Start-Sleep -Milliseconds 500
    }
    $false
}

# Every window of the user's Android apps: the processes run from %LOCALAPPDATA%\DSA\apps.
function Get-AppWindowProcesses([string]$PackageName = '*') {
    $root = Join-Path $env:LOCALAPPDATA 'DSA\apps'
    Get-Process | Where-Object {
        try { $_.Path -and $_.Path -like (Join-Path $root "$PackageName\*") } catch { $false }
    }
}

function Wait-Dozing {
    if ((Get-State) -eq 'Stopped') {
        Write-Host 'starting Android'
        Invoke-Dsa start --wait | Out-Null
    }
    foreach ($process in Get-AppWindowProcesses) {
        Write-Host "closing $($process.ProcessName)"
        $null = $process.CloseMainWindow()
    }
    Write-Host 'waiting for Android to be Dozing'
    if (-not (Wait-State 'Dozing' 600)) { throw "Android did not reach Dozing in 10 minutes (it is $(Get-State))" }
}

function Get-ProcessSafe([int]$Id) {
    try { Get-Process -Id $Id } catch { $null }
}

function Get-ServiceProcess {
    try { Get-Process -Name 'dsa-hostd' | Select-Object -First 1 } catch { $null }
}

# Android's kernel and processes: the processes named as they are installed in the session of
# the kernel `$KernelPid`, which `dsa memory` named. Listing them asks nothing of the service.
function Get-GuestProcesses([int]$KernelPid) {
    $kernel = Get-ProcessSafe $KernelPid
    if (-not $kernel) { return @() }
    @(Get-Process -Name 'dsa-kernel', 'dsa-process' -ErrorAction SilentlyContinue |
        Where-Object { $_.SessionId -eq $kernel.SessionId })
}

# The kernel's process among the guest's processes `dsa memory` listed.
function Get-KernelPid($Memory) {
    foreach ($id in (Get-SharedOnce $Memory).guest_pids) {
        $p = Get-ProcessSafe $id
        if ($p -and $p.ProcessName -eq 'dsa-kernel') { return $id }
    }
    $null
}

# The CPU seconds used so far by each of Android's kernel and processes (process ID to seconds),
# with whether every one of them could be read, and by the DSA processes on the host.
function Get-CpuSeconds($KernelPid) {
    $guest = @{}
    $guestReadable = $null -ne $KernelPid
    if ($KernelPid) {
        foreach ($p in Get-GuestProcesses $KernelPid) {
            if ($null -eq $p.TotalProcessorTime) { $guestReadable = $false; continue }
            $guest[$p.Id] = $p.TotalProcessorTime.TotalSeconds
        }
    }
    $hostSeconds = 0.0
    $readable = $true
    $companions = @(Get-AppWindowProcesses) + @(Get-Process -Name 'dsa-wm', 'dsa-gfx', 'dsa-app-window' -ErrorAction SilentlyContinue)
    $service = Get-ServiceProcess
    if ($service) { $companions += $service }
    foreach ($p in $companions) {
        if ($null -eq $p.TotalProcessorTime) { $readable = $false; continue }
        $hostSeconds += $p.TotalProcessorTime.TotalSeconds
    }
    if (-not $service -or $null -eq $service.TotalProcessorTime) { $readable = $false }
    [ordered]@{ guest = $guest; guest_complete = $guestReadable; companions = $hostSeconds; companions_complete = $readable }
}

function Measure-IdleMemory {
    Wait-Dozing
    # The memory is read once Android has run long enough to settle.
    # The kernel's process started with Android; when its start time cannot be read, the whole
    # settling time is waited.
    $waitSeconds = $SettleMinutes * 60
    $kernelPid = Get-KernelPid (Get-DsaJson memory)
    $kernel = if ($kernelPid) { Get-ProcessSafe $kernelPid } else { $null }
    $startTime = if ($kernel) { try { $kernel.StartTime } catch { $null } } else { $null }
    if ($startTime) { $waitSeconds = [math]::Max(0, $SettleMinutes * 60 - ((Get-Date) - $startTime).TotalSeconds) }
    if ($waitSeconds -gt 0) {
        Write-Host "waiting $([math]::Round($waitSeconds / 60, 1)) minutes for Android to settle"
        Start-Sleep -Seconds $waitSeconds
    }
    $state = Get-State
    $memory = Get-DsaJson memory
    $summary = Get-IdleMemorySummary $memory
    $summary['state'] = $state
    $summary
}

function Measure-IdleCpu {
    Wait-Dozing
    $kernelPid = Get-KernelPid (Get-DsaJson memory)
    $before = Get-CpuSeconds $kernelPid
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $notDozing = 0
    $samples = 0
    Write-Host "sampling the CPU for $CpuMinutes minutes"
    while ($clock.Elapsed.TotalMinutes -lt $CpuMinutes) {
        Start-Sleep -Seconds 10
        $samples++
        if ((Get-State) -ne 'Dozing') { $notDozing++ }
    }
    $after = Get-CpuSeconds $kernelPid
    $wall = $clock.Elapsed.TotalSeconds
    $guest = Get-GuestCpuDelta $before.guest $after.guest
    $guestComplete = $before.guest_complete -and $after.guest_complete -and $guest.ended -eq 0
    $guestPercent = if ($before.guest_complete -and $after.guest_complete) { Get-CorePercent 0 $guest.seconds $wall } else { $null }
    $hostPercent = Get-CorePercent $before.companions $after.companions $wall
    [ordered]@{
        minutes = [math]::Round($wall / 60, 1)
        guest_percent_of_one_core = $guestPercent
        guest_processes_ended = $guest.ended
        companions_percent_of_one_core = $hostPercent
        total_percent_of_one_core = if ($null -ne $guestPercent) { $guestPercent + $hostPercent } else { $null }
        complete = $guestComplete -and $after.companions_complete
        samples_not_dozing = "$notDozing of $samples"
    }
}

# Launches the app and waits for its new window's first frame, then closes the window.
function Measure-WindowShow([string]$PackageName) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $frame = Get-DsaJson launch $PackageName --wait-first-frame --timeout 60
    $summary = Get-FirstFrameSummary $frame $clock.Elapsed.TotalMilliseconds
    $summary['state_after'] = Get-State
    foreach ($process in Get-AppWindowProcesses $PackageName) { $null = $process.CloseMainWindow() }
    $summary
}

function Measure-Windows {
    $results = [ordered]@{}
    foreach ($name in $Package) {
        $warm = @()
        $runs = @()
        for ($i = 0; $i -lt $Repeat; $i++) {
            Wait-Dozing
            $run = Measure-WindowShow $name
            $runs += $run
            $warm += [double]$run.seen_ms
        }
        $entry = [ordered]@{
            from_dozing = $runs
            from_dozing_first_frame_shown_ms = $warm
            from_dozing_median_ms = Get-Median $warm
        }
        if ($Cold) {
            Write-Host 'stopping Android for a cold start'
            Invoke-Dsa stop --wait | Out-Null
            $clock = [Diagnostics.Stopwatch]::StartNew()
            Invoke-Dsa start --wait | Out-Null
            $toActive = $clock.Elapsed.TotalMilliseconds
            $entry['cold_start_to_active_ms'] = [math]::Round($toActive)
            $cold = Measure-WindowShow $name
            $entry['cold_launch'] = $cold
            $entry['cold_start_to_first_frame_shown_ms'] = [math]::Round($toActive + $cold.seen_ms)
        }
        $results[$name] = $entry
    }
    $results
}

function Get-AvailableMib { [math]::Round((Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory / 1KB, 1) }

function Measure-MemoryReturn {
    if ((Get-State) -eq 'Stopped') { Invoke-Dsa start --wait | Out-Null }
    foreach ($name in $Package) {
        Invoke-Dsa launch $name | Out-Null
        Start-Sleep -Seconds 5
    }
    $memory = Get-DsaJson memory
    $once = Get-SharedOnce $memory
    $kernelPid = Get-KernelPid $memory
    $guest = if ($kernelPid) { @(Get-GuestProcesses $kernelPid) } else { @() }
    $availableBefore = Get-AvailableMib
    $clock = [Diagnostics.Stopwatch]::StartNew()
    Invoke-Dsa stop --wait | Out-Null
    $stopped = $clock.Elapsed.TotalMilliseconds
    # Waits for the kernel and every one of its processes to end, as Windows says each ends.
    $gone = $null
    if ($guest.Count) {
        $left = [math]::Max(0, $ReturnTimeoutSeconds - $clock.Elapsed.TotalSeconds)
        try {
            Wait-Process -InputObject $guest -Timeout ([int][math]::Ceiling($left)) -ErrorAction Stop
            $gone = $clock.Elapsed.TotalMilliseconds
        } catch { }
    }
    Start-Sleep -Seconds 2
    [ordered]@{
        apps_opened = $Package.Count
        guest_processes_before = $guest.Count
        guest_anon_before_mib = if ($once.guest_found) { ConvertTo-Mib $once.guest_anon_kb } else { $null }
        guest_file_before_mib = if ($once.guest_found) { ConvertTo-Mib $once.guest_file_kb } else { $null }
        stop_ms = [math]::Round($stopped)
        guest_processes_gone_ms = if ($null -ne $gone) { [math]::Round($gone) } else { $null }
        host_available_before_mib = $availableBefore
        host_available_after_mib = Get-AvailableMib
        returned = $null -ne $gone
    }
}

# The private working set of a process in KiB, or $null when it cannot be read.
function Get-PrivateWorkingSetKb([int]$Id) {
    try {
        $sample = Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter "IDProcess=$Id"
        if ($sample) { return [double]$sample.WorkingSetPrivate / 1KB }
    } catch { }
    $null
}

function Measure-OpenApp {
    if ((Get-State) -eq 'Stopped') { Invoke-Dsa start --wait | Out-Null }
    $name = $Package[0]
    Invoke-Dsa launch $name | Out-Null
    Write-Host "waiting a minute with $name open"
    Start-Sleep -Seconds 60
    $memory = Get-DsaJson memory
    $processes = @()
    $ids = @(@($memory.host) | ForEach-Object { [int]$_.pid })
    $service = Get-ServiceProcess
    if ($service) { $ids += $service.Id }
    $totalKb = 0.0
    $complete = $true
    foreach ($id in $ids) {
        $kb = Get-PrivateWorkingSetKb $id
        if ($null -eq $kb) { $complete = $false } else { $totalKb += $kb }
        $role = (@($memory.host) | Where-Object { $_.pid -eq $id } | Select-Object -First 1).role
        if (-not $role) { $role = 'service' }
        $processes += [ordered]@{ role = $role; pid = $id; private_working_set_mib = if ($null -ne $kb) { ConvertTo-Mib $kb } else { $null } }
    }
    $once = Get-SharedOnce $memory
    [ordered]@{
        package = $name
        state = Get-State
        processes = $processes
        sum_of_private_working_sets_mib = ConvertTo-Mib $totalKb
        anon_mib = ConvertTo-Mib $once.anon_kb
        file_mib = ConvertTo-Mib $once.file_kb
        total_mib = ConvertTo-Mib ($once.anon_kb + $once.file_kb)
        complete = $complete
        guest_kernel = if ($memory.guest) { $memory.guest.kernel } else { $null }
    }
}

function Measure-CloseApp {
    if ((Get-State) -eq 'Stopped') { Invoke-Dsa start --wait | Out-Null }
    $name = $Package[0]
    Invoke-Dsa launch $name | Out-Null
    Start-Sleep -Seconds 20
    # The guest's anonymous memory, each page once, as `dsa memory` reports it.
    $read = { $once = Get-SharedOnce (Get-DsaJson memory); if ($once.guest_found) { ConvertTo-Mib $once.guest_anon_kb } else { $null } }
    $before = & $read
    foreach ($process in Get-AppWindowProcesses $name) { $null = $process.CloseMainWindow() }
    $samples = @()
    for ($i = 1; $i -le 30; $i++) {
        Start-Sleep -Seconds 1
        $samples += & $read
    }
    [ordered]@{
        package = $name
        guest_anon_before_mib = $before
        guest_anon_each_second_mib = $samples
        returned_mib = if ($null -ne $before -and $samples.Count) { [math]::Round($before - ($samples | Measure-Object -Minimum).Minimum, 1) } else { $null }
    }
}

function Measure-Click {
    if ((Get-State) -eq 'Stopped') { Invoke-Dsa start --wait | Out-Null }
    $settings = Get-DsaJson settings
    $traceOn = if ($settings.PSObject.Properties['input_trace']) { $settings.input_trace } else { $settings.settings.input_trace }
    if (-not $traceOn) {
        throw 'the input trace is off: run `dsa settings set input-trace on` as an administrator, close the app''s windows, and measure again'
    }
    if (-not (Test-Path $InputTrace)) { throw "scripts/input-trace.py is not at $InputTrace; pass -InputTrace" }
    $name = $Package[0]
    $after = ConvertTo-HostMs ([Diagnostics.Stopwatch]::GetTimestamp()) ([Diagnostics.Stopwatch]::Frequency)
    $traced = 0
    for ($i = 0; $i -lt $Repeat; $i++) {
        if ($i -eq 0 -or $Relaunch) {
            if ($Relaunch) { Invoke-Dsa stop-app $name | Out-Null; Start-Sleep -Seconds 2 }
            if (-not (Get-AppWindowProcesses $name | Where-Object { $_.MainWindowHandle -ne 0 })) {
                Get-DsaJson launch $name --wait-first-frame --timeout 60 | Out-Null
            }
            # The app settles after its first frame before it is pressed.
            Start-Sleep -Seconds 3
        }
        $tap = Get-DsaJson tap $name $TapX $TapY
        if ($tap.traced) { $traced++ }
        Start-Sleep -Milliseconds $TapGapMs
    }
    $output = & uv run $InputTrace --json --after $after.ToString([Globalization.CultureInfo]::InvariantCulture) 2>$null
    if ($LASTEXITCODE -ne 0) { throw "input-trace.py failed: $output" }
    $summary = Get-ClickSummary (($output | Where-Object { $_ -is [string] }) -join "`n" | ConvertFrom-Json)
    $summary['package'] = $name
    $summary['point'] = "$TapX,$TapY"
    $summary['presses_traced_by_the_window'] = "$traced of $Repeat"
    $summary
}

# The service's "memory:" log lines written since $Since.
function Get-MemoryLogLines([datetime]$Since) {
    $log = Join-Path $env:ProgramData 'DSA\logs\dsa-hostd.log'
    try {
        Get-Content $log -ErrorAction Stop | Where-Object { $_ -match 'memory: ' } | Where-Object {
            $stamp = $null
            if ($_ -match '^(\S+)') { [datetime]::TryParse($Matches[1], [ref]$stamp) | Out-Null }
            -not $stamp -or $stamp -ge $Since
        }
    } catch { @("the service log could not be read: $_") }
}

function Measure-Growth {
    if ((Get-State) -eq 'Stopped') { Invoke-Dsa start --wait | Out-Null }
    $since = Get-Date
    $samples = @()
    $sample = {
        param($Step)
        $memory = Get-DsaJson memory
        $once = Get-SharedOnce $memory
        [ordered]@{
            step = $Step
            guest_total_mib = if ($memory.guest) { ConvertTo-Mib $memory.guest.mem_total_kb } else { $null }
            guest_available_mib = if ($memory.guest) { ConvertTo-Mib $memory.guest.mem_available_kb } else { $null }
            guest_anon_mib = if ($once.guest_found) { ConvertTo-Mib $once.guest_anon_kb } else { $null }
            guest_file_mib = if ($once.guest_found) { ConvertTo-Mib $once.guest_file_kb } else { $null }
        }
    }
    $samples += & $sample 'start'
    foreach ($name in $Package) {
        Invoke-Dsa launch $name | Out-Null
        Start-Sleep -Seconds 20
        $samples += & $sample "opened $name"
    }
    foreach ($process in Get-AppWindowProcesses) { $null = $process.CloseMainWindow() }
    Start-Sleep -Seconds 90
    $samples += & $sample 'closed all, 90 s later'
    [ordered]@{ samples = $samples; log = @(Get-MemoryLogLines $since) }
}

$report = [ordered]@{ environment = Get-Environment }
if ($Part -eq 'open') { $report['open_app'] = Measure-OpenApp }
if ($Part -eq 'close') { $report['close_app'] = Measure-CloseApp }
if ($Part -eq 'click') { $report['click'] = Measure-Click }
if ($Part -eq 'grow') { $report['grow'] = Measure-Growth }
if ($Part -in 'all', 'memory') { $report['idle_memory'] = Measure-IdleMemory }
if ($Part -in 'all', 'cpu') { $report['idle_cpu'] = Measure-IdleCpu }
if ($Part -in 'all', 'window') { $report['window_show'] = Measure-Windows }
if ($Part -in 'all', 'return') { $report['memory_return'] = Measure-MemoryReturn }

if ($Json) {
    $report | ConvertTo-Json -Depth 6
} else {
    foreach ($key in $report.Keys) {
        Write-Output "== $key"
        Write-Output ($report[$key] | ConvertTo-Json -Depth 5)
    }
}
