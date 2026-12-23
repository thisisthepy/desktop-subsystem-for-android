# boot-android.ps1: boots an Android image on the kernel process through the service, as an
# installed DSA does, and checks that the image and the kernel agree. The Image test's
# kernel-boot job runs it on a Windows runner, elevated.
#
#   boot-android.ps1 -Kernel <vmlinux> -KernelProgram <dsa-kernel.exe>
#                    -Programs <folder of dsa-hostd.exe, dsa.exe, dsa-wm.exe, dsa-gfx.exe>
#                    -Image <image folder> -Work <empty folder> [-Package <app>]
#                    [-StartTimeout <seconds>]
#
# The service (dsa-hostd, registered as DsaHost and run as SYSTEM, as the installer registers it)
# boots the image's system disk from its own uncompressed copy, which it makes in the machine's
# kernel-disks folder, and a new user's disk. The window manager runs in this session, as the
# runner's user, with the Vulkan driver the job registered. The script waits for Android to be
# Active (boot completed and the agent connected) and for an app's window to present its first
# frame: the CLI waits on the service's events, and the timeouts are the only bound. Then it
# reads the kernel's console log and Android's log for what the image needs of the kernel.
#
# Everything the boot wrote is in <Work>\logs, which the job keeps when the boot fails.
param(
    [Parameter(Mandatory = $true)][string]$Kernel,
    [Parameter(Mandatory = $true)][string]$KernelProgram,
    [Parameter(Mandatory = $true)][string]$Programs,
    [Parameter(Mandatory = $true)][string]$Image,
    [Parameter(Mandatory = $true)][string]$Work,
    [string]$Package = 'com.android.settings',
    [int]$StartTimeout = 1200
)
$ErrorActionPreference = 'Stop'

foreach ($file in $Kernel, $KernelProgram, (Join-Path $Image 'system.vhdx'), (Join-Path $Image 'image.json')) {
    if (-not (Test-Path -LiteralPath $file)) { throw "$file is missing" }
}
# The service starts dsa-process.exe beside the kernel program for each of Android's processes.
$hostProgram = Join-Path (Split-Path $KernelProgram) 'dsa-process.exe'
if (-not (Test-Path -LiteralPath $hostProgram)) { throw "$hostProgram, the program of Android's processes, is not beside the kernel program" }
$dsa = Join-Path $Programs 'dsa.exe'
$hostd = Join-Path $Programs 'dsa-hostd.exe'
$wm = Join-Path $Programs 'dsa-wm.exe'

$logs = Join-Path $Work 'logs'
New-Item -ItemType Directory -Force $Work, $logs, (Join-Path $Work 'data') | Out-Null
$configPath = Join-Path $Work 'dsa-hostd.json'
# The folder the configuration is in is the machine's DSA folder: its kernel-disks folder holds
# the copy of the system disk. The service's log and the kernel's console log are in logs.
[ordered]@{
    kernel              = $Kernel
    system_image        = (Join-Path $Image 'system.vhdx')
    data_dir            = (Join-Path $Work 'data')
    data_disk_size_gb   = 16
    log_file            = (Join-Path $logs 'dsa-hostd.log')
    # SYSTEM, signed-in users and administrators: the runner's user is the caller.
    pipe_sddl           = 'D:P(A;;GA;;;SY)(A;;GRGW;;;IU)(A;;GRGW;;;BA)'
    # The window manager is started below, in this session, with this job's environment.
    keep_window_manager = $false
    kernel_process      = @{ program = $KernelProgram }
} | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath $configPath -Encoding utf8NoBOM
Get-Content -LiteralPath $configPath

# A plain function, so the CLI's own options (--wait) pass through $args as they are.
function Invoke-Dsa {
    Write-Host "dsa $($args -join ' ')"
    & $dsa @args
    if ($LASTEXITCODE -ne 0) { throw "dsa $($args -join ' ') ended with $LASTEXITCODE" }
}

$problems = [System.Collections.Generic.List[string]]::new()
$wmProcess = $null
$logcatProcess = $null
try {
    New-Service -Name DsaHost -BinaryPathName "`"$hostd`" service `"$configPath`"" -StartupType Manual | Out-Null
    # The service reports Running once its local API listens.
    Start-Service -Name DsaHost
    $wmProcess = Start-Process -FilePath $wm -PassThru
    # Android's log as it comes, from before the boot: the service asks each boot's daemon for it
    # as soon as the daemon connects, so a boot that never completes (a service that aborts and
    # takes zygote with it) still leaves its crash records and tombstone backtraces here. It is
    # read until Android has stopped.
    $logcatProcess = Start-Process -FilePath $dsa -ArgumentList 'logcat', '-b', 'all' -PassThru -NoNewWindow `
        -RedirectStandardOutput (Join-Path $logs 'logcat-stream.txt') `
        -RedirectStandardError (Join-Path $logs 'logcat-stream-errors.txt')

    $started = Get-Date
    Invoke-Dsa start --wait --timeout $StartTimeout
    Write-Host "Android was Active $([int]((Get-Date) - $started).TotalSeconds) s after the start"
    Invoke-Dsa status
    Invoke-Dsa launch $Package --wait-first-frame
    & $dsa logcat -d -b all > (Join-Path $logs 'logcat.txt')
    if ($LASTEXITCODE -ne 0) { $problems.Add("dsa logcat ended with $LASTEXITCODE") }
}
catch {
    $problems.Add("$_")
}
finally {
    & $dsa stop --wait 2>&1 | Write-Host
    # Android has stopped, so its log has nothing more to send.
    if ($logcatProcess) {
        if ($logcatProcess.HasExited) {
            $problems.Add("dsa logcat ended before Android stopped, with $($logcatProcess.ExitCode): see logcat-stream-errors.txt")
        } else {
            Stop-Process -Id $logcatProcess.Id -Force
        }
    }
    Stop-Service -Name DsaHost -ErrorAction SilentlyContinue
    & sc.exe delete DsaHost | Out-Null
    if ($wmProcess -and -not $wmProcess.HasExited) { Stop-Process -Id $wmProcess.Id -Force }
}

# What the image's mount table, init scripts and cgroups need of the kernel, read from what the
# boot printed. The kernel's console log carries first stage init's and init's own lines.
$console = Get-ChildItem -LiteralPath $logs -Filter 'android-*.log' | Select-Object -First 1
if (-not $console) {
    $problems.Add('the kernel wrote no console log')
} else {
    $text = Get-Content -Raw -LiteralPath $console.FullName
    $logcatPath = Join-Path $logs 'logcat.txt'
    $logcat = (@($logcatPath, (Join-Path $logs 'logcat-stream.txt')) |
        Where-Object { Test-Path -LiteralPath $_ } |
        ForEach-Object { Get-Content -Raw -LiteralPath $_ }) -join "`n"
    $required = [ordered]@{
        'androidboot.fstab_suffix=dsa_hosted' = 'the boot did not name the mount table without swap (fstab.dsa_hosted)'
        'Returning avb_handle with status: Success' = 'first stage init did not open verified boot with the host''s vbmeta digest'
    }
    foreach ($line in $required.Keys) {
        if (-not $text.Contains($line)) { $problems.Add($required[$line]) }
    }
    $forbidden = [ordered]@{
        'Failed to read vbmeta partitions'      = 'first stage init found no vbmeta to verify'
        'Failed to open AvbHandle'              = 'verified boot did not open'
        "Failed to setup verity for '/odm'"     = 'odm was not mounted with dm-verity'
        'Failed to create bow device'           = 'the kernel has no dm-bow, so /data cannot keep a checkpoint'
        'Failed to add bow target'              = 'the kernel has no dm-bow, so /data cannot keep a checkpoint'
        'controller cpuset is not found'        = 'the cpuset controller Android mounts is missing'
        'swapon_all'                            = 'init started a swap on the kernel process'
        'zram0'                                 = 'init touched zram on the kernel process'
    }
    foreach ($line in $forbidden.Keys) {
        foreach ($where in @(@{ name = $console.Name; text = $text }, @{ name = 'logcat'; text = $logcat })) {
            if ($where.text.Contains($line)) {
                $problems.Add("$($forbidden[$line]): $($where.name) says '$line'")
            }
        }
    }
    Select-String -LiteralPath $console.FullName -SimpleMatch -Pattern 'avb', 'verity', 'cpuset', 'bow', '/data' |
        Select-Object -First 80 | ForEach-Object { Write-Host $_.Line }
    # The test kernel's walks of PermissionController.apk, read and mapped, in two programs.
    $walks = @(Select-String -LiteralPath $console.FullName -SimpleMatch -Pattern 'hosted mapped apk:')
    $walks | ForEach-Object { Write-Host $_.Line }
    if ($walks.Count -eq 0) { Write-Host 'the kernel said nothing of PermissionController.apk read and mapped' }
}

if ($problems.Count -gt 0) {
    foreach ($problem in $problems) { Write-Host "::error::$problem" }
    exit 1
}
Write-Host 'Android booted on the kernel process with its own mount table, verified, and opened a window'
