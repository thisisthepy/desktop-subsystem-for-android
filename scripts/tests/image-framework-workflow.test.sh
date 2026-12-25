#!/usr/bin/env bash
# The image CI makes its images with the patched framework, as a release does. The published
# framework scales and speeds up the guest's mouse, so on an image without the patches a click
# lands beside the place the host's pointer is at, often outside the app's window.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
workflow="$repo_root/.github/workflows/test-image.yml"
steps="$(sed -n '/steps: &image-steps/,/^  [a-z-]*:$/p' "$workflow")"
step() { sed -n "/- name: $1\$/,/^      - /p" <<<"$steps"; }

download="$(step 'Download the patched framework')"
grep -Fq '.github/scripts/framework/download-framework.sh ${{ matrix.android }} ${{ matrix.arch }} .scratch/framework' <<<"$download" \
  || { echo "the Image test does not take the patched framework"; exit 1; }
if grep -Eq '^ +(if|continue-on-error):' <<<"$download"; then
  echo "some images would be made with the published framework"
  exit 1
fi
# It is made into the image, and the image's cache key names it.
key="$(step "Name the image's inputs")"
grep -Fq 'args+=(--framework .scratch/framework)' <<<"$key" \
  || { echo "the image is made without the patched framework"; exit 1; }
grep -Eq '^ +\.scratch/agent \.scratch/framework$' <<<"$key" \
  || { echo "the image's cache key does not name the framework's files"; exit 1; }

# Only a release made with its framework input off asks for the published framework; one that
# should have the patched one and did not get it is refused.
asks="$(grep -rn -- '--published-framework' "$repo_root/.github" || true)"
[[ "$(wc -l <<<"$asks")" == 1 ]] && grep -Fq "release-image.yml" <<<"$asks" \
  && grep -Fq "\${{ !inputs.framework && '--published-framework' || '' }}" <<<"$asks" \
  || { echo "a workflow makes images without the patched framework: $asks"; exit 1; }

# The script looks for the artifact the Framework build keeps, and stops when there is none.
script="$repo_root/.github/scripts/framework/download-framework.sh"
grep -Fq 'name: framework-${{ matrix.android }}-${{ matrix.arch }}-${{ steps.pins.outputs.version }}' \
  "$repo_root/.github/workflows/framework.yml"
grep -Fq 'name="framework-$android-$arch-$version"' "$script"
fake="$(mktemp -d)"
trap 'rm -rf "$fake"' EXIT
printf '#!/usr/bin/env bash\nexit 0\n' > "$fake/gh"
printf '#!/usr/bin/env bash\necho 17-abc\n' > "$fake/python3"
chmod +x "$fake/gh" "$fake/python3"
if said="$(PATH="$fake:$PATH" GITHUB_REPOSITORY=x/y bash "$script" 17 x86_64 "$fake/out")"; then
  echo "a missing framework does not stop the image"
  exit 1
fi
grep -Fq 'has framework-android17-x86_64-17-abc' <<<"$said"
test ! -e "$fake/out"
echo "image framework workflow: ok"
