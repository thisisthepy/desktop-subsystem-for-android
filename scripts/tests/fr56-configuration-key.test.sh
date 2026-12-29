#!/usr/bin/env bash
# Checks that the installer names the list of the next major version only in
# installed-package.json. That version's setup keeps dsa-hostd.json as it finds it, and its
# service refuses a file with a key it does not know, so with the key in there it never starts.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
build="$root/dsa/host/platform/windows/installer/build.ps1"

fail() {
    echo "fr56 configuration key: $*" >&2
    exit 1
}

line_of() {
    grep -nF -- "$1" "$build" | head -n 1 | cut -d: -f1
}

# fr56_the_kept_configuration_has_no_key_of_the_next_version
grep -q 'config\.update\.next_program_list_url' "$build" \
    && fail "build.ps1 puts next_program_list_url in the configuration an upgrade keeps"
set_at="$(line_of '$package.update.next_program_list_url = $NextProgramListUrl')"
[ -n "$set_at" ] || fail "build.ps1 does not put next_program_list_url in installed-package.json"
# The two files share the update settings, so the key is set once the first is written.
written_at="$(line_of '(Join-Path $stage "dsa-hostd.json")')"
[ -n "$written_at" ] || fail "build.ps1 writes no dsa-hostd.json"
[ "$written_at" -lt "$set_at" ] || fail "next_program_list_url is set before dsa-hostd.json is written"

echo "fr56 configuration key: ok"
