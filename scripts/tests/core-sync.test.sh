#!/usr/bin/env bash
# The core sync carries only dsx/ and AGENTS.md, keeps the author, adds the trailer, and
# does not send back what came from the peer.
set -euo pipefail
script="$(cd "$(dirname "$0")/../.." && pwd)/.github/scripts/core-sync/core-sync.sh"
work="$(mktemp -d)"; trap 'rm -rf "$work"' EXIT
cfg=(-c user.name=t -c user.email=t@t)

git init -q -b develop "$work/self"; cd "$work/self"
echo a > AGENTS.md; echo x > other.txt; git add -A; git "${cfg[@]}" commit -q -m base
git clone -q "$work/self" "$work/peer"; git -C "$work/peer" config user.name bot; git -C "$work/peer" config user.email b@b
base="$(git rev-parse HEAD)"
mkdir dsx; echo core > dsx/a.rs; echo y > other.txt; git add -A
git -c user.name=Author -c user.email=a@a commit -q -m "Change the core"
echo b > AGENTS.md; git add -A; git "${cfg[@]}" commit -q -m "Echo" -m "Core-Sync-From: dsx@1234"

branch="$("$script" "$base" HEAD "$work/peer" dsa)"
[[ "$branch" == core-sync/from-dsa ]] || { echo "fail: no branch"; exit 1; }
cd "$work/peer"
[[ "$(cat dsx/a.rs)" == core ]] || { echo "fail: core not carried"; exit 1; }
[[ "$(cat other.txt)" == x ]] || { echo "fail: a path outside the core was carried"; exit 1; }
[[ "$(cat AGENTS.md)" == a ]] || { echo "fail: a synced commit echoed back"; exit 1; }
[[ "$(git log -1 --format=%an)" == Author ]] || { echo "fail: author lost"; exit 1; }
git log -1 --format=%B | grep -q "^Core-Sync-From: dsa@" || { echo "fail: no trailer"; exit 1; }
echo "ok    core sync carries the core, keeps the author and does not echo"
