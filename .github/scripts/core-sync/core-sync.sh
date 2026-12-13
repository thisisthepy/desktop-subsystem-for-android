#!/usr/bin/env bash
# Carries the shared core (dsx/) and AGENTS.md from this repository to its peer.
#
# DSA (desktop-subsystem-for-android) and DSX (desktop-subsystem-for-everything) both
# carry dsx/ and AGENTS.md and keep them identical. Each changes them through its own pull
# requests; this script takes the commits in BEFORE..AFTER that touched those paths and
# replays them, limited to those paths, on a branch of the peer's develop. Commits that
# already came from the peer carry a Core-Sync-From trailer and are skipped, so a change
# never echoes back.
#
# Usage: core-sync.sh BEFORE AFTER PEER_DIR SELF_NAME
#   PEER_DIR   a clone of the peer with develop checked out
#   SELF_NAME  dsa or dsx, written into the trailer
# It prints the branch it made, or nothing when there is nothing to carry. A commit that
# does not apply stops the replay; the commits that did apply stay on the branch and the
# rest are listed on stderr, with exit status 2.
set -euo pipefail

before="$1" after="$2" peer="$3" self="$4"
paths=(dsx AGENTS.md)

if [[ -z "$before" || "$before" =~ ^0+$ ]] || ! git cat-file -e "$before^{commit}" 2>/dev/null; then
  before="$(git rev-parse "$after^")"
fi

commits=()
while read -r c; do
  [[ -z "$c" ]] && continue
  if git log -1 --format=%B "$c" | grep -q '^Core-Sync-From: '; then continue; fi
  commits+=("$c")
done < <(git log --reverse --no-merges --format=%H "$before..$after" -- "${paths[@]}")

(( ${#commits[@]} )) || exit 0

branch="core-sync/$self-$(git rev-parse --short=12 "$after")"
git -C "$peer" switch -q -c "$branch"
start="$(git -C "$peer" rev-parse HEAD)"
failed=()
for c in "${commits[@]}"; do
  if (( ${#failed[@]} )); then failed+=("$c"); continue; fi
  head="$(git -C "$peer" rev-parse HEAD)"
  if git format-patch -1 --stdout "$c" -- "${paths[@]}" | git -C "$peer" am -3 --empty=drop -q; then
    if [[ "$(git -C "$peer" rev-parse HEAD)" != "$head" ]]; then
      git -C "$peer" commit -q --amend --no-edit --trailer "Core-Sync-From: $self@$c"
    fi
  else
    git -C "$peer" am --abort
    failed+=("$c")
  fi
done

if [[ "$(git -C "$peer" rev-parse HEAD)" != "$start" ]]; then
  echo "$branch"
fi
if (( ${#failed[@]} )); then
  printf 'did not apply on the peer, resolve by hand: %s\n' "${failed[@]}" >&2
  exit 2
fi
