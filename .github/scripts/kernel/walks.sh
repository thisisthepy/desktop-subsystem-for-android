#!/usr/bin/env bash
# x_nfr7_new_memory_that_comes_in_runs_is_as_any_other_and_grows_by_no_more_than_a_quarter: runs a kernel
# whose first program writes much new memory in order and here and there, forks, takes parts of it away and
# rests (dsx/kernel/linux/tests/walks.c).
#
#   walks.sh <kernel out> <file for what it says> <the kernel's program, after what limits its time>...
set -euo pipefail
# Git Bash on Windows makes a path of its own of what looks like one, and this one is the guest's.
export MSYS2_ARG_CONV_EXCL="rdinit="
out=$1
said=$2
shift 2

status=0
"$@" --orders --memory 512 --first-files "$out/first.cpio" "$out/vmlinux" "rdinit=/walks" < /dev/null > "$said" 2>&1 || status=$?
cat "$said"
bash "$(dirname "$0")/stands-still.sh" "$said"
echo "the kernel's program ended with $status (124: it was still running when its time was up)"
if [ "$status" -ne 0 ] || ! grep -qaF "walks: memory that came in runs is as any other" "$said"; then
  echo "memory that came in runs is not as any other, or there was more of it than there may be" >&2
  exit 1
fi
