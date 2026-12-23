#!/usr/bin/env bash
# Fails if this version holds code that moves a VM user's data into the shape it uses.
#
# The last version with a VM does that move, before this one is installed, and removes the VM's
# disk itself. Such code here would make this version know that disk for good, for users who all
# have moved. Two things only that move needs give it away: replaying what an ext4 journal holds
# and replaying a VHDX's log. Reading an image's own VHDX, and refusing one with a log, is not it.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

# Lists what gives the move away in the files git knows of below the folders given.
# - the question whether an ext4 journal has to be replayed, and the VHDX its log is replayed on
# - the signature of an entry in a VHDX's log
# - the names the move has, or had, where it is
moves() {
    git grep -n -I -i -E 'needs_replay|struct Replayed|"loge"|v2_carry|carry_for_v2|data_migration' -- \
        "$@" ':!*test_image.rs' ':!**/tests/**' ':!**/tests.rs' || true
}

hits="$(moves '*.rs' '*.kt' '*.java' '*.cs' '*.swift' '*.c' '*.cpp' '*.h' '*.py')"
if [[ -n "$hits" ]]; then
    echo "error: this version does not move a VM user's data; that belongs to the last version with a VM" >&2
    echo "$hits" >&2
    exit 1
fi
echo "ok    no code that moves a VM user's data"
