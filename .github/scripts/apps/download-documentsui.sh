#!/usr/bin/env bash
# Downloads the image's patched DocumentsUI for one Android version into a folder of default
# apps (make-image.py --default-apps).
#
#   download-documentsui.sh <android major> <out folder> [<part>]
#
# FRAMEWORK_BRANCH, when set, takes only what that branch's Framework build runs made: a release
# sets it to preview, where releases are prepared. Without it the part comes from whichever run
# of this repository made it (.github/scripts/ci/download-prebuilt.sh).
#
# <part> is documentsui (the default) or system-screens: the Framework build keeps the system
# screens (Settings, PermissionController, PackageInstaller, IntentResolver), which a runner of
# their own builds, as default-app-system-screens-android<major>-<lock version>.
#
# DocumentsUI builds only in an Android tree, so the Framework build's services job builds it in
# the tree it already has for services.jar and keeps it as
# default-app-documentsui-android<major>-<lock version>. This takes the artifact of that name
# from the newest Framework build run that has one unexpired, whether or not the
# run's other jobs passed: only DocumentsUI's own build decides that the artifact exists. Needs
# GH_TOKEN and GITHUB_REPOSITORY. The APK's record names the patches it was built with, and
# check-image.py refuses an image whose DocumentsUI was built with other patches than the
# repository's, so a run made before dsa/apps/documentsui changed is caught there.
set -euo pipefail

major="$1"
out="$2"
part="${3:-documentsui}"
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"
android="android$major"
version="$(python3 "$repo_root/dsa/guest/framework/framework_lock.py" version "$android")"
name="default-app-$part-$android-$version"
PREBUILT_BRANCH="${FRAMEWORK_BRANCH:-}" "$repo_root/.github/scripts/ci/download-prebuilt.sh" framework.yml "$name" "$out"
