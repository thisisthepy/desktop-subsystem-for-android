#!/usr/bin/env bash
# Runs `apt-get update` without the runner image's Microsoft package source.
#
# The ubuntu runner images ship packages.microsoft.com as an apt source. Its
# release file is sometimes no longer signed, which makes every `apt-get update`
# fail with 403 even though no job here installs anything from that source.
# The source files are removed (both the one-line `.list` form and the deb822
# `.sources` form), so an update fails only when a source we use is broken.
#
# Usage: apt-update.sh [apt-get update options]
set -euo pipefail

for file in /etc/apt/sources.list.d/*.list /etc/apt/sources.list.d/*.sources; do
  [ -e "$file" ] || continue
  if grep -q 'packages\.microsoft\.com' "$file"; then
    sudo rm -f "$file"
  fi
done
if [ -f /etc/apt/sources.list ] && grep -q 'packages\.microsoft\.com' /etc/apt/sources.list; then
  sudo sed -i '/packages\.microsoft\.com/d' /etc/apt/sources.list
fi

exec sudo apt-get update "$@"
