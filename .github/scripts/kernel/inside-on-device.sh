#!/usr/bin/env bash
# x_fr33: all that only an ARM64 computer with a hypervisor can show of the kernel's code in its programs'
# compartments, in one run: a PC with Windows on ARM64 (in Git Bash) or a Mac with Apple silicon. The
# hosted runners for ARM64 have no hypervisor, so no run of theirs shows it.
#
#   inside-on-device.sh <kernel out> [<folder for what each step says>]
#
# <kernel out> has a kernel for this host with CONFIG_HOSTED_LOCK_WAIT=y, as the kernel's jobs leave it
# (vmlinux, first.cpio). It installs nothing, and starts nothing that stays. Every step runs, also after
# one that failed, and the end says which did.
set -uo pipefail
if [ $# -lt 1 ] || [ ! -f "$1/vmlinux" ] || [ ! -f "$1/first.cpio" ]; then
  echo "usage: $0 <folder with vmlinux and first.cpio> [<folder for what each step says>]" >&2
  exit 2
fi
out=$(cd "$1" && pwd)
scripts=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$scripts/../../.." && pwd)
said=${2:-$root/.scratch/inside-on-device}
mkdir -p "$said"
said=$(cd "$said" && pwd)
cd "$root/dsx" || exit 2
exe=
case "$(uname -s)" in MINGW* | MSYS*) exe=.exe ;; esac

failed=()
step() {
  local name=$1
  shift
  echo "== $name"
  if "$@" > "$said/$name.txt" 2>&1; then
    echo "   passed"
  else
    failed+=("$name")
    tail -n 25 "$said/$name.txt"
    echo "   FAILED: all it said is in $said/$name.txt"
  fi
}

# Runs a script of the kernel's own programs, with the kernel's code in their compartments.
program=target/debug/dsx-process-kernel$exe
signed() {
  if [ "$(uname -s)" = Darwin ]; then
    codesign --force --sign - --entitlements syscall/tools/hypervisor.entitlements \
      "target/debug/dsx-process-kernel" "target/debug/dsx-process-host"
  fi
}
# timed.sh ends one that hangs with a tool of Windows. On a Mac the host's own alarm does, and the guest's
# processes end with the kernel's.
limit=("$scripts/timed.sh" 300)
if [ "$(uname -s)" = Darwin ]; then
  limit=(perl -e 'alarm shift; exec @ARGV or die "$!"' 300)
fi
runs() {
  local name=$1
  shift
  bash "$scripts/$name.sh" "$out" "$said/$name-said.txt" "${limit[@]}" "$program" --kernel-inside "$@"
}

if ! cargo run -q -p dsx-syscall --example hypervisor; then
  echo "this computer's hypervisor makes no compartments: nothing here can be shown" >&2
  exit 1
fi
# The way in and out on this processor, what a program gets to, and how the counters stand.
step door cargo test -q -p dsx-syscall --test inside_aarch64 -- --nocapture --test-threads=1
grep -a "^counter:" "$said/door.txt" || true
step compartment cargo test -q -p dsx-syscall --no-fail-fast
step process cargo test -q -p dsx-memory -p dsx-process -p dsx-kernel --no-fail-fast
step build cargo build -q -p dsx-process --bins --features settle-dump
step sign signed
step apart runs apart
step children runs children

if [ ${#failed[@]} -ne 0 ]; then
  echo "failed: ${failed[*]}" >&2
  exit 1
fi
echo "the kernel's code runs in the compartments of this computer, and no program got to its memory"
