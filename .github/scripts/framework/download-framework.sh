#!/usr/bin/env bash
# Downloads the patched framework for one image into a folder (make-image.py --framework).
#
#   download-framework.sh <android major> <x86_64 or arm64> <out folder>
#
# The artifact is framework-android<major>-<arch>-<lock version>, from the Framework build run
# .github/scripts/ci/download-prebuilt.sh finds: the version names the lock and the patches, so a
# build of other patches never matches. Needs GH_TOKEN and GITHUB_REPOSITORY.
set -euo pipefail

major="$1"
arch="$2"
out="$3"
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
android="android$major"
version="$(python3 "$repo_root/dsa/guest/framework/framework_lock.py" version "$android")"
name="framework-$android-$arch-$version"
"$repo_root/.github/scripts/ci/download-prebuilt.sh" framework.yml "$name" "$out"
cat "$out/framework.json"
