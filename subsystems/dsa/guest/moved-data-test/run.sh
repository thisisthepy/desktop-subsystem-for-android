#!/usr/bin/env bash
# Starts the kernel with the example data that make.sh made, and checks that all of it is there:
#
#   run.sh <dsx-process-kernel> <the kernel> <the folder make.sh made>
set -euo pipefail
# Git Bash hands the command line on as it is: its /moved is the guest's.
export MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*'

here="$(cd "$(dirname "$0")" && pwd)"
said="$3/said.txt"
status=0
# The key is the one the example was made under.
printf '%s' "a data disk key of 32 bytes long" |
  "$here/../../../../.github/scripts/kernel/timed.sh" 120 "$1" --disk-key data \
    --folder "user=$3/user" --memory 96 --first-files "$3/first.cpio" "$2" \
    "rdinit=/moved hosted_disk_writable=data=user/data.img blkdevparts=data:1048576@0(misc),67108864@1048576(metadata),8388608@68157440(userdata)" \
    > "$said" 2>&1 || status=$?
tail -n 24 "$said"
echo "the host process ended with $status (124: it was still running after two minutes)"
if ! grep -q "moved: /data is as it was in the VM" "$said" ||
  ! grep -q "Attempted to kill init! exitcode=0x00000700" "$said"; then
  echo "the data that was moved is not all there" >&2
  exit 1
fi
