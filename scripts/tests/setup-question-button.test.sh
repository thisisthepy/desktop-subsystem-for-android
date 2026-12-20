#!/usr/bin/env bash
# Fails if the installer test answers setup's virtualization question with a button id that
# setup does not give "Install without turning on".
#
# The installer test presses that button with the task dialog's own message (TDM_CLICK_BUTTON),
# which names the button by its id, so the id in .github/scripts/installer/setup-ui.ps1 and the
# one in setup's VirtualizationQuestion.cs must be the same number. A different one would leave
# the question unanswered and the test waiting until its timeout.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

setup_id="$(sed -n 's/.*const int InstallWithoutId = \([0-9]*\);.*/\1/p' \
  subsystems/dsa/host/platform/windows/installer/setup-ui/VirtualizationQuestion.cs)"
test_id="$(sed -n 's/^\$script:InstallWithoutTurningOnId = \([0-9]*\)\r\{0,1\}$/\1/p' \
  .github/scripts/installer/setup-ui.ps1)"

if [[ -z "$setup_id" || -z "$test_id" ]]; then
  echo "could not read the button's id: setup says '$setup_id', the installer test says '$test_id'" >&2
  exit 1
fi
if [[ "$setup_id" != "$test_id" ]]; then
  echo "setup gives 'Install without turning on' the id $setup_id, but the installer test presses $test_id" >&2
  exit 1
fi
echo "the installer test presses setup's 'Install without turning on' (id $setup_id)"
