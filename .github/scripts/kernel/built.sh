#!/usr/bin/env bash
# built.sh <folder> <name>... -- <what cargo is to do>: has cargo build, and copies the programs of those
# names (a program's, a test's or an example's) into the folder, each under its own name.
#
# Cargo says itself where it put each. Where that is under target/ is its own matter: it has not been the
# same in all of its versions, and a test's file has a hash in its name.
set -euo pipefail
folder=$1
shift
names=()
while [ "$1" != -- ]; do
  names+=("$1")
  shift
done
shift

# One line for each thing built: its name, a tab, and the program's file. A library has none.
tab=$(printf '\t')
built=$(cargo "$@" --message-format=json-render-diagnostics |
  sed -n 's/^{"reason":"compiler-artifact".*"target":{[^}]*"name":"\([^"]*\)".*"executable":"\([^"]*\)".*/\1'"$tab"'\2/p')

mkdir -p "$folder"
for name in "${names[@]}"; do
  file=$(printf '%s\n' "$built" | sed -n "s/^$name$tab//p" | tail -n 1)
  # A path on Windows has its backslashes twice, as JSON writes them.
  file=${file//\\\\//}
  if [ ! -f "$file" ]; then
    echo "cargo $* built no program $name; what it built:" >&2
    printf '%s\n' "$built" >&2
    exit 1
  fi
  case $file in
    *.exe) cp "$file" "$folder/$name.exe" ;;
    *) cp "$file" "$folder/$name" ;;
  esac
done
