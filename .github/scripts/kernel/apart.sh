#!/usr/bin/env bash
# x_fr33_a_programs_code_neither_reads_nor_writes_the_kernels_memory: runs a kernel whose first program has
# children read, write and run places of the kernel's memory (dsx/kernel/linux/tests/apart.c), each of
# which has to be ended for it with nothing changed.
#
#   apart.sh <kernel out> <file for what it says> <the kernel's program, after what limits its time>...
set -euo pipefail
# Git Bash on Windows makes a path of its own of what looks like one, and this one is the guest's.
export MSYS2_ARG_CONV_EXCL="rdinit="
out=$1
said=$2
shift 2

status=0
"$@" --orders --memory 96 --first-files "$out/first.cpio" "$out/vmlinux" "rdinit=/apart${KERNEL_OPTIONS:+ $KERNEL_OPTIONS}" < /dev/null > "$said" 2>&1 || status=$?
cat "$said"
bash "$(dirname "$0")/stands-still.sh" "$said"
bash "$(dirname "$0")/is-inside.sh" "$said" "$@"
echo "the kernel's program ended with $status (124: it was still running when its time was up)"
if [ "$status" -ne 0 ] || ! grep -qaF "apart: no program's code reached the kernel's memory" "$said"; then
  echo "a program's code reached the kernel's memory, or was not refused as it should be" >&2
  exit 1
fi
