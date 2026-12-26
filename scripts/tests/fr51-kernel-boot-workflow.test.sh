#!/usr/bin/env bash
# The Image test boots each Android release dispatched on the kernel process, through the
# service, with the kernel built from this commit's hosted configuration and a host that verifies
# the image with the key it was signed with. It waits on the CLI's events, not a sleep, and keeps
# the kernel's console log and Android's log when the boot fails.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
workflow="$root/.github/workflows/test-image.yml"
script="$root/.github/scripts/kernel-boot/boot-android.ps1"
lines="$root/.github/scripts/kernel-boot/kernel-lines.tsv"
linux_script="$root/.github/scripts/kernel-boot/boot-android.sh"
linux_session="$root/.github/scripts/kernel-boot/linux-session.sh"
job() { sed -n "/^  $1:\$/,/^  [a-z0-9-]*:\$/p" "$workflow"; }
kernel="$(job hosted-kernel)"
boot="$(job kernel-boot)"
image="$(job image)"
test -n "$kernel" || { echo "there is no hosted-kernel job"; exit 1; }
test -n "$boot" || { echo "there is no kernel-boot job"; exit 1; }
test -f "$script" || { echo "there is no boot script"; exit 1; }

# The kernel is the hosted one with Android's options, and its configuration is checked against
# what the image needs: dm-verity, dm-bow, the old cpuset controller, and no swap or zram.
# It has no option that is only for a test: the boot is timed on it. The one step that adds one is for a
# run that asks which calls fail (kernel_answers), which is off unless it is chosen.
grep -Fq 'DSX_KERNEL_CONFIG: ${{ github.workspace }}/dsa/kernel/hosted.config' <<<"$kernel"
asked="$(sed -n '/^ *if: inputs\.kernel_answers$/,/^ *$/p' <<<"$kernel")"
if [ "$(grep -Ec 'CONFIG_[A-Z_]*TEST' <<<"$kernel")" != "$(grep -Ec 'CONFIG_[A-Z_]*TEST' <<<"$asked")" ]; then echo "the kernel that boots Android does a test's work"; exit 1; fi
for option in CONFIG_DM_VERITY CONFIG_DM_BOW CONFIG_CPUSETS_V1 CONFIG_EFI_PARTITION CONFIG_HOSTED_SU_GUARD CONFIG_LSM CONFIG_SWAP CONFIG_ZRAM; do
  grep -Fq "$option" <<<"$kernel" || { echo "the kernel job does not check $option"; exit 1; }
done
grep -Fq 'KERNEL_ARTIFACT: hosted-kernel' <<<"$kernel"
# An ARM64 host's kernel is built with the same steps, on an ARM64 runner.
arm_kernel="$(job hosted-kernel-arm64)"
grep -Fq 'runs-on: ubuntu-24.04-arm' <<<"$arm_kernel"
grep -Fq 'DSX_KERNEL_ARCH: arm64' <<<"$arm_kernel"
grep -Fq 'KERNEL_ARTIFACT: hosted-kernel-arm64' <<<"$arm_kernel"
grep -Fq 'steps: *hosted-kernel-steps' <<<"$arm_kernel"

# Every release dispatched, as the image job makes them; each image is kept for it, with
# the public half of the key it was signed with.
grep -Fq "android: \${{ fromJSON(github.event_name == 'workflow_dispatch' && (inputs.android == 'all' && '[\"17\", \"16\"]' || format('[\"{0}\"]', inputs.android)) || '[\"17\", \"16\"]') }}" <<<"$boot"
grep -Fq 'BOOT_IMAGE: "true"' <<<"$image"
grep -Fq "BOOT_IMAGE_ARTIFACT: boot-image-android-\${{ matrix.android }}\${{ matrix.arch == 'arm64' && '-arm64' || '' }}" <<<"$image"
grep -Fq 'subsystems/dsa/target/image/avb-modulus.txt' "$workflow"
grep -Fq "format('boot-image-android-{0}', matrix.android)" <<<"$boot"
grep -Fq 'DSA_AVB_PUBLIC_KEY=$modulus' <<<"$boot"
grep -Eq 'needs: \[image, boot-image, hosted-kernel\]' <<<"$boot"
grep -Fq 'runs-on: windows-latest' <<<"$boot"

# Nothing of an APEX may be in the guest's memory beside the host's pages: neither a whole file
# system the kernel could not show, nor compressed files in one it did.
grep -Fq "'is in memory twice'" "$script"
grep -Fq "the kernel keeps a copy of what is read of .* of /\S+/apex/\S+:" "$script"

# Through the service, with the kernel process set, and the window manager on software Vulkan.
grep -Fq 'kernel_process      = @{ program = $KernelProgram }' "$script"
grep -Fq 'New-Service -Name DsaHost' "$script"
grep -Fq 'register-vulkan-driver.ps1' <<<"$boot"
# Waits on events: Active, then an app's first frame; never a sleep.
grep -Fq 'Invoke-Dsa start --wait --timeout $StartTimeout' "$script"
grep -Fq 'Invoke-Dsa launch $Package --wait-first-frame' "$script"
if grep -Eiq 'Start-Sleep|sleep [0-9]' "$script"; then
  echo "the boot script sleeps instead of waiting for an event"
  exit 1
fi
# A window, closed, the renderer stops, a window: in that order, and the framework started once.
order="$(grep -nF -e 'Invoke-Dsa launch $Package --wait-first-frame' -e '$window.CloseMainWindow()' \
  -e '$renderer.WaitForExit($RestTimeout * 1000)' "$script" | sed -n '1,4p' | cut -d: -f2- | sed 's/^ *//' | cut -c1-24)"
[[ "$order" == 'Invoke-Dsa launch $Packa
if (-not $window -or -no
if (-not $renderer.WaitF
Invoke-Dsa launch $Packa' ]] || { echo "the boot does not open a window again after the renderer rested: $order"; exit 1; }
grep -Fq "'Entered the Android system server!'" "$script"
# What the image needs of the kernel, read from the console log.
for line in 'androidboot.fstab_suffix=dsa_hosted' 'Returning avb_handle with status: Success' \
    "Failed to setup verity for '/odm'" 'Failed to create bow device' 'controller cpuset is not found' \
    'swapon_all' 'failed to create temporary tombstone' 'cppreopts took' '--compilation-reason=first-boot' \
    'is kOatContextOutOfDate'; do
  grep -Fq -- "$line" "$lines" || { echo "the boot scripts do not look for: $line"; exit 1; }
done
grep -Fq 'kernel-lines.tsv' "$script"
grep -Fq 'kernel-lines.tsv' "$linux_script"
# An add-on is installed and Android started again: the kernel mounts the add-on disk's partitions.
grep -Fq 'scripts/translator/download-package.sh "android${{ matrix.android }}" .scratch/kernel-boot/addon' <<<"$boot"
grep -Fq -- '-Addon "$scratch\addon"' <<<"$boot"
grep -Fq 'Invoke-Dsa arm-translation install $Addon' "$script"
grep -Fq '(device (addons\d+)\): mounted' "$script"
# The services that start beside system_server's main thread are looked for after both starts, each
# by its name in the service manager.
services="$root/.github/scripts/kernel-boot/services.sh"
[[ "$(grep -c "^    Test-Services '" "$script")" -eq 2 ]]
[[ "$(grep -c '^    services_are_there "' "$linux_script")" -eq 2 ]]
for name in netstats netpolicy pac_proxy connectivity connectivity_native ipsec servicediscovery \
    vpn_management vcn_management audio wifi wifiscanner wifirtt wifiaware wifip2p ethernet thread_network \
    safety_center app_search healthconnect; do
  grep -Eq "(^there|^    |^with [a-z._]*) ?(.* )?$name( |\$)" "$services" || { echo "nothing looks for $name"; exit 1; }
done
# The logs are kept when the boot fails.
grep -Fq 'name: kernel-boot-logs-android-${{ matrix.android }}' <<<"$boot"
grep -Eq 'if: (failure\(\)|\$\{\{ failure\(\) \|\|)' <<<"$boot"

# The same on Linux: the service with the unit and the profile the package installs, so that it has
# the capabilities of an installed one, and the kernel process, not a VM.
linux="$(job kernel-boot-linux)"
test -n "$linux" || { echo "there is no kernel-boot-linux job"; exit 1; }
# On both processors: no hypervisor is needed there, so the ARM64 runner boots the arm64 image.
grep -Fq 'needs: [image, boot-image, hosted-kernel, hosted-kernel-arm64, graphics-test-apps]' <<<"$linux"
grep -Fq 'arch: [x86_64, arm64]' <<<"$linux"
grep -Fq "runs-on: \${{ matrix.arch == 'arm64' && 'ubuntu-24.04-arm' || 'ubuntu-latest' }}" <<<"$linux"
grep -Fq "format('boot-image-android-{0}-arm64', matrix.android)" <<<"$linux"
grep -Fq 'DSA_AVB_PUBLIC_KEY=' <<<"$linux"
# The ARM64 runner has no Android SDK, so adb is the distribution's there and only there.
adb_step="$(sed -n "/name: Install the distribution's adb/,/^\$/p" <<<"$linux")"
grep -Fq "if: matrix.arch == 'arm64'" <<<"$adb_step"
grep -Fq 'apt-get install -y --no-install-recommends adb' <<<"$adb_step"
grep -Fq 'DSA_ADB=/usr/bin/adb' <<<"$adb_step"
grep -Fq 'adb="${DSA_ADB:-' "$linux_script"
grep -Fq 'boot-android.sh' <<<"$linux"
grep -Fq 'source "$here/linux-session.sh"' "$linux_script"
grep -Fq 'kernel_process: {' "$linux_session"
grep -Fq 'systemd/dsa-hostd.service' "$linux_session"
grep -Fq 'apparmor/dsa-container' "$linux_session"
grep -Fq 'dsa start --wait --timeout "$start_timeout"' "$linux_script"
grep -Fq 'dsa arm-translation install "$addon"' "$linux_script"
grep -Fq 'scripts/translator/download-package.sh' <<<"$linux"
# adb makes its key once Android runs, gets in with it, and has Android trim both of its disks.
grep -Fq 'rm -f ~/.android/adbkey ~/.android/adbkey.pub' <<<"$linux"
grep -Fq 'dsa settings set developer-mode on' "$linux_script"
grep -Fq 'shell sm fstrim' "$linux_script"
grep -Fq 'for disk in /metadata /mnt/vendor/dsa-data' "$linux_script"
# On each host and processor a program as large as system_server crashes, and has to leave its whole
# tombstone in the time tombstoned waits for it. The program says that it crashes on its own, so
# that nobody's rights are needed for it.
probe="$root/subsystems/dsa/guest/crash-probe"
grep -Fq "name: guest-crash-probe\${{ matrix.arch == 'arm64' && '-arm64' || '' }}" <<<"$(job guest-programs)"
grep -Fq "name: guest-crash-probe\${{ matrix.arch == 'arm64' && '-arm64' || '' }}" <<<"$linux"
grep -Fq 'name: guest-crash-probe' <<<"$boot"
grep -Fq -- '--crash-probe .scratch/kernel-boot/crash-probe' <<<"$linux"
grep -Fq -- '-CrashProbe "$scratch\crash-probe"' <<<"$boot"
for one in "$script" "$linux_script"; do
  grep -Fq 'nfr5_the_crash_of_a_process_with_many_threads_leaves_a_whole_tombstone' "$one"
  grep -Fq '/data/local/tmp/tombstone.sh' "$one"
done
grep -Eq '^    crash_with_many_threads$' "$linux_script"
threads="$(sed -nE 's/^#define THREADS ([0-9]+).*/\1/p' "$probe/crash_probe.c")"
grep -Fqx "threads=$((threads + 1))" <(tr -d '\r' < "$probe/tombstone.sh")
# Nor may anything of an APEX be in memory twice there.
grep -Fq 'on erofs, is in memory twice' "$linux_script"
grep -Fq 'the kernel keeps a copy of what is read of .* of /[^ ]+/apex/[^ ]+:' "$linux_script"
# An Android that did not start is the one error: what its logs lack then only follows from it.
grep -Fq 'if [[ $android_runs -eq 0 ]]; then' "$linux_script"
# The desktop is drawn, and each start passes only with a picture of the window with a page in it.
grep -Fq -- '--renderer=pixman' "$linux_session"
for picture in window window-again; do
  grep -Eq "^    picture_of_the_window $picture\$" "$linux_script"
done
grep -Fq 'setup-uv' <<<"$linux"
# A picture is taken when the desktop says a frame of the window was shown, not again and again.
grep -Fq 'WAYLAND_DEBUG=client /usr/lib/dsa/bin/dsa-compositor' "$linux_session"
grep -Fq 'wp_presentation_feedback@[0-9]+\.presented' "$linux_script"
if grep -Ehiq '^[^#]*(sleep [1-9]|SECONDS \+)' "$linux_script" "$linux_session"; then echo "the Linux boot script looks again and again"; exit 1; fi
if grep -hFq 'crosvm' "$linux_script" "$linux_session"; then echo "the Linux boot uses crosvm"; exit 1; fi
echo "kernel process boot workflow: ok"
