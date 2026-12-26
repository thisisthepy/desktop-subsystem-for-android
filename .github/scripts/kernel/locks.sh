#!/usr/bin/env bash
# locks.sh <how to run> <the program that runs a kernel> <the kernel> <folder for what it says>: a
# kernel whose waiters for a lock sleep on the host (tests/lock-tests.config) keeps its locks.
#
# Each start runs the kernel's own tests of its locks' calls and the test of this architecture, and
# then the kernel's torture of one kind of lock for 20 s, which ends the kernel and says how it went.
# There is no first program: the kernel waits (rootdelay) until the torture is over.
#
# A branch that changes lock_wait.c or __switch_to() has this pass (`core_kernel` of "Checks") before it is
# merged.
set -eu
timed=$1
program=$2
kernel=$3
out=$4
here=$(cd "$(dirname "$0")" && pwd)

failed() {
  echo "$1" >&2
  grep -a "torture\|hosted_locks\|testcases\|unexpected" "$said" | tail -n 40 >&2 || true
  tail -n 24 "$said" >&2
  exit 1
}

for kind in spin_lock spin_lock_irq rw_lock rw_lock_irq mutex_lock rwsem_lock; do
  said="$out/locks-$kind.txt"
  status=0
  # What $timed is made of are words of its own.
  $timed 180 "$program" --memory 1024 "$kernel" "rdinit=/none rootdelay=60 locktorture.torture_type=$kind locktorture.shutdown_secs=20 locktorture.stat_interval=10" < /dev/null > "$said" 2>&1 || status=$?
  echo "$kind: the host process ended with $status (124: it was still running after three minutes)"
  bash "$here/stands-still.sh" "$said"
  grep -a "hosted_locks: " "$said" || true
  grep -aq "hosted_locks: PASSED" "$said" || failed "the kernel's locks did not keep all but one out"
  # Without the kernel's prover of locks the wrong uses among the cases are not found, as it says.
  grep -aq "testcases failed, as expected\|testcases passed" "$said" || failed "the calls of the kernel's locks failed its own test"
  grep -aq "$kind-torture:.*End of test: SUCCESS" "$said" || failed "the kernel's torture of $kind failed"
  ! grep -aq "BUG:\|WARNING:\|!!!" "$said" || failed "the kernel found something wrong"
done
