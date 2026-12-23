#!/usr/bin/env bash
# enter.sh "<timeout command>" <enter example> <kernel image>: the checks of a kernel entered in
# a host process, for the runners whose jobs share them. The timeout command is `timeout 120`
# on Linux and `timed.sh 120` on Windows, which says where each thread is when it stops one.
#
# Told to start a program it does not have, the kernel goes through its whole start, looks for
# a disk with one, has none, panics and halts with the code of a panic (2). Every processor of
# the runner is one of the kernel's, up to 64, and told to have two it has two. With nothing
# said it gets to starting its own /init. In memory that begins at a wrong place it refuses to
# start (astray.sh).
set -u
timed=$1
enter=$2
kernel=$3
said="${RUNNER_TEMP:-.}/kernel.txt"

status=0
$timed "$enter" "$kernel" "rdinit=/none" > "$said" 2>&1 || status=$?
cat "$said"
echo "the host process ended with $status (124: it was still running after two minutes)"
if [ "$(head -n 1 "$said" | tr -d '\r')" != "hosted: the kernel is in the host process" ]; then
  echo "the kernel did not print its first line" >&2
  exit 1
fi
if ! grep -q "Kernel panic - not syncing: VFS: Unable to mount root fs" "$said"; then
  echo "the kernel did not get as far as looking for its first program" >&2
  exit 1
fi
cpus=$(nproc)
if [ "$cpus" -gt 64 ]; then cpus=64; fi
if ! grep -q "smp: Brought up 1 node, $cpus CPU" "$said"; then
  echo "the kernel did not bring up all $cpus processors" >&2
  exit 1
fi
if [ "$status" != 2 ]; then
  echo "the kernel did not end after its panic" >&2
  exit 1
fi

$timed "$enter" "$kernel" "rdinit=/none nr_cpus=2" > "$said" 2>&1 || true
if ! grep -q "smp: Brought up 1 node, 2 CPU" "$said"; then
  tail -n 20 "$said"
  echo "the kernel did not start with the two processors it was told to have" >&2
  exit 1
fi

status=0
$timed "$enter" "$kernel" > "$said" 2>&1 || status=$?
tail -n 12 "$said"
echo "the host process ended with $status (124: it was still running after two minutes)"
if ! grep -q "Run /init as init process" "$said"; then
  echo "the kernel did not get to starting its first program" >&2
  exit 1
fi

bash "$(dirname "$0")/astray.sh" "$timed" "$enter" "$kernel"
