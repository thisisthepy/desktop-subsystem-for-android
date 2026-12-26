#!/usr/bin/env bash
# x_fr33_a_program_that_runs_itself_again_and_again_goes_on and
# x_fr23_children_in_a_row_have_one_process_of_the_hosts_and_nothing_of_each_other: runs a kernel whose
# first program starts many children one after another (dsx/kernel/linux/tests/children.c), with the
# process of a child that ended given to the next one, and counts how often that was so.
#
#   children.sh <kernel out> <file for what it says> <the kernel's program, after what limits its time>...
#
# KERNEL_OPTIONS has more for the kernel's command line.
#
# The kernel's program and that of its guest processes are built with the feature settle-dump: they say
# what became of each process then.
set -euo pipefail
# Git Bash on Windows makes a path of its own of what looks like one, and this one is the guest's.
export MSYS2_ARG_CONV_EXCL="rdinit="
out=$1
said=$2
shift 2

status=0
DSX_PROCESS_AHEAD=take-over "$@" --orders --memory 96 --first-files "$out/first.cpio" "$out/vmlinux" "rdinit=/children${KERNEL_OPTIONS:+ $KERNEL_OPTIONS}" < /dev/null > "$said" 2>&1 || status=$?
cat "$said"
bash "$(dirname "$0")/stands-still.sh" "$said"
bash "$(dirname "$0")/is-inside.sh" "$said" "$@"
echo "the kernel's program ended with $status (124: it was still running when its time was up)"
if ! grep -qaF "children: a program ran itself again and again" "$said"; then
  echo "a program that runs itself again and again did not go on" >&2
  exit 1
fi
if [ "$status" -ne 0 ] || ! grep -qaF "children: each child had only what was its own" "$said"; then
  echo "a child had something of another's, or did not run" >&2
  exit 1
fi
# Of 40 the first is not followed by one, five were ended by a signal and five were another user's. A
# maker on another processor may be so fast that its next child begins before the kernel is done with the
# last one: that child has a new process, so there may be fewer.
kept=$(grep -ac "process ahead .*: empty after" "$said" || true)
used=$(grep -ac "process ahead .*: used after" "$said" || true)
echo "$kept processes were kept for a next child, and $used were there for one"
if [ "$kept" -lt 10 ] || [ "$kept" -gt 29 ] || [ "$used" -lt 10 ]; then
  echo "the children did not run in the process of the one before, or one was kept that may not be" >&2
  exit 1
fi
