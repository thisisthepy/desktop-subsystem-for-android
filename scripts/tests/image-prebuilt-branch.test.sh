#!/usr/bin/env bash
# The image test takes DocumentsUI, the system screens and the ARM translator from builds of the
# branch it tests: preview's patches differ from develop's, and a build of the other branch has
# no artifact of the version this commit asks for.
set -euo pipefail

workflow="$(cd "$(dirname "$0")/../.." && pwd)/.github/workflows/test-image.yml"
fail() { echo "FAIL: $1" >&2; exit 1; }

grep -Fq "PREBUILT_BRANCH: \${{ (github.event_name == 'pull_request' || github.ref_name == 'preview' || github.ref_name == 'release') && 'preview' || 'develop' }}" "$workflow" \
  || fail "the image test does not choose the branch its prebuilt parts come from"
grep -Fq 'FRAMEWORK_BRANCH: ${{ env.PREBUILT_BRANCH }}' "$workflow" \
  || fail "DocumentsUI and the system screens do not come from the tested branch's Framework build"
grep -Fq -- '--workflow translator.yml --branch "$PREBUILT_BRANCH"' "$workflow" \
  || fail "the ARM translator does not come from the tested branch's Translator build"
echo "ok: the image test takes its prebuilt parts from the branch it tests"
