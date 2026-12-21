#!/usr/bin/env bash
# The Image test boots each Android release dispatched on the kernel process, through the
# service, with the kernel built from this commit's hosted configuration and a host that verifies
# the image with the key it was signed with. It waits on the CLI's events, not a sleep, and keeps
# the kernel's console log and Android's log when the boot fails.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
workflow="$root/.github/workflows/test-image.yml"
script="$root/.github/scripts/kernel-boot/boot-android.ps1"
job() { sed -n "/^  $1:\$/,/^  [a-z-]*:\$/p" "$workflow"; }
kernel="$(job hosted-kernel)"
boot="$(job kernel-boot)"
image="$(job image)"
test -n "$kernel" || { echo "there is no hosted-kernel job"; exit 1; }
test -n "$boot" || { echo "there is no kernel-boot job"; exit 1; }
test -f "$script" || { echo "there is no boot script"; exit 1; }

# The kernel is the hosted one with Android's options, and its configuration is checked against
# what the image needs: dm-verity, dm-bow, the old cpuset controller, and no swap or zram.
# The test kernel adds its own checks to those options, never others.
grep -Fq 'DSX_KERNEL_CONFIG: ${{ github.workspace }}/.scratch/kernel-core/hosted-test.config' <<<"$kernel"
grep -Fq '{ cat dsa/kernel/hosted.config; echo; echo CONFIG_HOSTED_TEST_MAPPED_APK=y; } > "$DSX_KERNEL_CONFIG"' <<<"$kernel"
for option in CONFIG_DM_VERITY CONFIG_DM_BOW CONFIG_CPUSETS_V1 CONFIG_SWAP CONFIG_ZRAM; do
  grep -Fq "$option" <<<"$kernel" || { echo "the kernel job does not check $option"; exit 1; }
done
grep -Fq 'name: hosted-kernel' <<<"$kernel"

# Every release dispatched, as the image job makes them; each x86_64 image is kept for it, with
# the public half of the key it was signed with.
grep -Fq "android: \${{ fromJSON(github.event_name == 'workflow_dispatch' && (inputs.android == 'all' && '[\"17\", \"16\"]' || format('[\"{0}\"]', inputs.android)) || '[\"17\", \"16\"]') }}" <<<"$boot"
grep -Fq "BOOT_IMAGE: \${{ matrix.arch == 'x86_64' && 'true' || 'false' }}" <<<"$image"
grep -Fq 'BOOT_IMAGE_ARTIFACT: boot-image-android-${{ matrix.android }}' <<<"$image"
grep -Fq 'subsystems/dsa/target/image/avb-modulus.txt' "$workflow"
grep -Fq "format('boot-image-android-{0}', matrix.android)" <<<"$boot"
grep -Fq 'DSA_AVB_PUBLIC_KEY=$modulus' <<<"$boot"
grep -Eq 'needs: \[image, boot-image, hosted-kernel\]' <<<"$boot"
grep -Fq 'runs-on: windows-latest' <<<"$boot"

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
# What the image needs of the kernel, read from the console log.
for line in 'androidboot.fstab_suffix=dsa_hosted' 'Returning avb_handle with status: Success' \
    "Failed to setup verity for '/odm'" 'Failed to create bow device' 'controller cpuset is not found' \
    'swapon_all'; do
  grep -Fq -- "$line" "$script" || { echo "the boot script does not look for: $line"; exit 1; }
done
# The logs are kept when the boot fails.
grep -Fq 'name: kernel-boot-logs-android-${{ matrix.android }}' <<<"$boot"
grep -Fq 'if: failure()' <<<"$boot"
echo "kernel process boot workflow: ok"
