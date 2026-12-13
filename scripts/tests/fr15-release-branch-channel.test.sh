#!/usr/bin/env bash
# fr15_the_release_branch_decides_the_channel
#
# The release workflows decide what they may publish from the branch they run on: release
# below 1.0 publishes pre-releases, release from 1.0 stable or pre-release as chosen, preview
# pre-releases only, and main, develop, any other branch or a tag fails before anything is
# built or published. A release's tag names the commit the run built. release and main have
# no planning documents, so nothing the release runs may need them.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
decide="$root/.github/scripts/release/release-branch-channel.sh"
tagcheck="$root/.github/scripts/release/check-release-tag.sh"
image="$root/.github/workflows/release-image.yml"
site="$root/.github/workflows/release-site.yml"
sync="$root/.github/scripts/release/sync-release.sh"

fail() {
    echo "fr15 release branch: $*" >&2
    exit 1
}
refused() { ! bash "$decide" "$@" >/dev/null 2>&1; }
reason() { bash "$decide" "$@" 2>&1 >/dev/null || true; }

# release: below 1.0 a pre-release, from 1.0 as chosen.
[[ "$(bash "$decide" refs/heads/release 0.1.10 prerelease)" == prerelease ]] \
    || fail "release does not publish 0.1.10 as a pre-release"
refused refs/heads/release 0.9.0 stable || fail "release published 0.9.0 as stable"
[[ "$(bash "$decide" refs/heads/release 1.0.0 stable)" == stable ]] \
    || fail "release does not publish 1.0.0 as stable"
[[ "$(bash "$decide" refs/heads/release 1.2.0 prerelease)" == prerelease ]] \
    || fail "release does not publish 1.2.0 as a pre-release"

# preview: pre-releases only, at any version.
[[ "$(bash "$decide" refs/heads/preview 0.1.10 prerelease)" == prerelease ]] \
    || fail "preview does not publish 0.1.10 as a pre-release"
[[ "$(bash "$decide" refs/heads/preview 1.2.1 prerelease)" == prerelease ]] \
    || fail "preview does not publish 1.2.1 as a pre-release"
refused refs/heads/preview 1.2.0 stable || fail "preview published 1.2.0 as stable"
[[ "$(reason refs/heads/preview 1.2.0 stable)" == *"preview publishes pre-releases only"* ]] \
    || fail "refusing stable on preview does not say why"
refused refs/heads/preview v1 prerelease || fail "preview accepted a version that is not numbers"

# main, develop, any other branch, a tag or a pull request ref: refused with the reason, with
# or without a version.
for ref in refs/heads/main refs/heads/develop refs/heads/feat/release-branch-channel \
    refs/tags/v0.1.10 refs/pull/12/merge; do
    refused "$ref" 0.1.10 prerelease || fail "$ref published a release"
    refused "$ref" 1.0.0 stable || fail "$ref published a stable release"
    refused "$ref" || fail "$ref was accepted for a release without a channel"
    [[ -n "$(reason "$ref")" ]] || fail "refusing $ref gives no reason"
done
[[ "$(reason refs/heads/main)" == *"branch main"* ]] || fail "refusing main does not name it"
[[ "$(reason refs/heads/develop)" == *"branch develop"* ]] || fail "refusing develop does not name it"
[[ "$(reason refs/heads/feat/x)" == *"branch feat/x"* ]] || fail "refusing a branch does not name it"
[[ "$(reason refs/tags/v0.1.10)" == *"tag v0.1.10"* ]] || fail "refusing a tag does not name it"
[[ "$(bash "$decide" refs/heads/release)" == release ]] || fail "release is refused for the images"
[[ "$(bash "$decide" refs/heads/preview)" == preview ]] || fail "preview is refused for the images"

# fr15_development_builds_run_from_preview_and_develop
# A Development build publishes nothing, so preview and develop both make one; main, release,
# another branch, a tag or a pull request ref is refused with the reason.
[[ "$(bash "$decide" --development refs/heads/preview)" == preview ]] \
    || fail "a Development build of preview is refused"
[[ "$(bash "$decide" --development refs/heads/develop)" == develop ]] \
    || fail "a Development build of develop is refused"
for ref in refs/heads/main refs/heads/release refs/heads/feat/x refs/tags/v0.1.10 refs/pull/12/merge; do
    refused --development "$ref" || fail "a Development build of $ref was accepted"
    [[ -n "$(reason --development "$ref")" ]] || fail "refusing a Development build of $ref gives no reason"
done
[[ "$(reason --development refs/heads/main)" == *"branch main"* ]] \
    || fail "refusing a Development build of main does not name it"
# develop still publishes nothing.
refused refs/heads/develop 1.2.1 prerelease || fail "develop published a pre-release"
grep -Fq 'release-branch-channel.sh --development "$REF")"' "$image" \
    || fail "the image release does not check a Development build's branch"
for dev in "$root/.github/workflows/dev-build.yml" "$root/.github/workflows/dev-build-arm64.yml"; do
    grep -Fq 'release-branch-channel.sh --development "$REF"' "$dev" \
        || fail "$(basename "$dev") does not check its branch for a Development build"
    if grep -Fq 'refs/heads/preview ]]' "$dev"; then
        fail "$(basename "$dev") still makes Development builds from preview only"
    fi
done

# A release takes the prebuilt translator, framework and DocumentsUI from runs on preview,
# where it is prepared; a Development build from runs on the branch it builds.
prebuilt="PREBUILT_BRANCH: \${{ inputs.dev_build && github.ref_name || 'preview' }}"
grep -Fq "$prebuilt" "$image" || fail "the image release does not choose the prebuilt parts' branch"
grep -Fq -- '--workflow translator.yml --branch "$PREBUILT_BRANCH"' "$image" \
    || fail "the image release takes the translator from a fixed branch"
grep -Fq -- '--workflow framework.yml --branch "$PREBUILT_BRANCH"' "$image" \
    || fail "the image release takes the framework from a fixed branch"
if grep -Eq -- '--branch (develop|preview)' "$image"; then
    fail "the image release takes a prebuilt part from a fixed branch"
fi
grep -Fq "FRAMEWORK_BRANCH: \${{ inputs.dev_build && github.ref_name || 'preview' }}" "$image" \
    || fail "the image release takes DocumentsUI from another branch than its own or preview"
grep -Fq -- '--branch "${GITHUB_REF_NAME:-preview}"' "$root/.github/scripts/release/dev-build-plan.sh" \
    || fail "a Development build compares with the last Development build of another branch"

# The release sync turns preview, not develop, into the release branch and its pull request
# into main.
syncflow="$root/.github/workflows/release-sync.yml"
grep -Fq 'branches: [preview]' "$syncflow" || fail "the release sync does not start on a push to preview"
if grep -Fq 'branches: [develop]' "$syncflow"; then
    fail "the release sync still starts on a push to develop"
fi
grep -Fq 'sync-release.sh --write --source preview' "$syncflow" \
    || fail "the release sync does not take its content from preview"
grep -Fq 'source_branch="preview"' "$sync" || fail "the release sync script does not default to preview"

# The site is published by hand only, never on a push.
if sed -n '/^on:/,/^[a-z]/p' "$site" | grep -Eq '^  (push|pull_request|schedule):'; then
    fail "the site release starts on its own; it is published by hand from release or preview"
fi

# The image release decides first, and every job waits for that decision.
grep -Fq '.github/scripts/release/release-branch-channel.sh "$REF" "$VERSION" "$REQUESTED"' "$image" \
    || fail "the image release does not decide the installer's channel from the branch"
grep -Fq '.github/scripts/release/release-branch-channel.sh "$REF")"' "$image" \
    || fail "the image release does not check the branch when it publishes images only"
grep -Fq 'REF: ${{ github.ref }}' "$image" || fail "the image release does not pass the ref it runs on"
jobs="$(sed -n 's/^  \([a-z0-9-]*\):\r\{0,1\}$/\1/p' "$image")"
[[ "$(head -n 1 <<<"$jobs")" == channel ]] || fail "the branch check is not the first job"
for job in $jobs; do
    [[ "$job" == channel ]] && continue
    # The job's own lines, up to the next job.
    body="$(awk -v job="$job" '
        $0 ~ "^  " job ":\r?$" { on = 1; next }
        on && /^  [a-z0-9-]+:\r?$/ { exit }
        on { print }' "$image")"
    needs="$(grep -m 1 '^    needs:' <<<"$body" || true)"
    [[ -n "$needs" ]] || fail "the job $job does not wait for the branch check"
    # A job that needs only other jobs waits for the check through them.
    if [[ "$needs" != *channel* ]]; then
        for dep in $(sed 's/^    needs: *//; s/[][,]/ /g' <<<"$needs"); do
            grep -qx "$dep" <<<"$jobs" || fail "the job $job needs $dep, which is not a job"
        done
    fi
done
grep -Fq "needs.channel.result == 'success'" "$image" \
    || fail "the installer does not wait for the channel decision"

# The site, which carries the package repositories, refuses other branches before building.
grep -Fq '.github/scripts/release/release-branch-channel.sh "$REF"' "$site" \
    || fail "the site release does not check the branch"

# Every release's tag names the commit this run built.
grep -Fq 'check-release-tag.sh "$tag" "$GITHUB_SHA"' "$image" || fail "the image tag is not checked"
grep -Fq 'check-release-tag.sh "v$version" $env:GITHUB_SHA' "$image" \
    || fail "the installer tag is not checked"
grep -Fq 'gh release create "$tag" "${files[@]}" --target "$GITHUB_SHA"' "$image" \
    || fail "the image release is not created at the commit built"
grep -Fq -- '--target $env:GITHUB_SHA' "$image" || fail "the installer release is not created at the commit built"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin"
# A stand-in gh that serves tags from files: $TAGS/<tag> holds "<type> <sha>", and
# $TAGS/objects/<sha> the commit an annotated tag object names.
cat > "$work/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == api ]] || { echo "unexpected gh $*" >&2; exit 1; }
path="$2"
case "$path" in
    repos/*/git/ref/tags/*)
        tag="${path##*/git/ref/tags/}"
        [[ -f "$TAGS/$tag" ]] || { echo "gh: Not Found (HTTP 404)" >&2; exit 1; }
        cat "$TAGS/$tag"
        ;;
    repos/*/git/tags/*)
        cat "$TAGS/objects/${path##*/git/tags/}"
        ;;
    *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
EOF
chmod +x "$work/bin/gh"
export TAGS="$work/tags" GITHUB_REPOSITORY=thisisthepy/desktop-subsystem-for-android
mkdir -p "$TAGS/objects"
built=1111111111111111111111111111111111111111
other=2222222222222222222222222222222222222222
tagcheck() { PATH="$work/bin:$PATH" bash "$tagcheck" "$@" >/dev/null 2>&1; }

tagcheck v0.1.11 "$built" || fail "a new tag was refused"
echo "commit $built" > "$TAGS/v0.1.11"
tagcheck v0.1.11 "$built" || fail "a tag at the commit built was refused"
echo "commit $other" > "$TAGS/v0.1.11"
! tagcheck v0.1.11 "$built" || fail "a tag at another commit was accepted"
echo "tag 3333333333333333333333333333333333333333" > "$TAGS/v0.1.12"
echo "$other" > "$TAGS/objects/3333333333333333333333333333333333333333"
! tagcheck v0.1.12 "$built" || fail "an annotated tag at another commit was accepted"
echo "$built" > "$TAGS/objects/3333333333333333333333333333333333333333"
tagcheck v0.1.12 "$built" || fail "an annotated tag at the commit built was refused"

# release and main have no planning documents. The release sync keeps .github/ and dsa/, and what the
# release workflows run does not name the documents it strips.
for file in "$decide" "$tagcheck" "$root/.github/scripts/release/release-channel.sh" \
    "$root/.github/scripts/release/publish-program-list.sh" \
    "$root/.github/scripts/release/build-linux-repo.sh" "$image" "$site" \
    "$root/.github/workflows/release-linux-repo.yml"; do
    if grep -nE '(^|[^a-z/])(PROJECT|AGENTS|CLAUDE)\.md|docs/[A-Za-z0-9_-]+\.md' "$file" \
        | grep -v '^[0-9]*: *#' >/dev/null; then
        fail "$(basename "$file") needs a document that release does not have"
    fi
done
grep -Fq 'for path in PROJECT.md AGENTS.md CLAUDE.md; do' "$sync" \
    || fail "the release sync strips other root files than expected; check what release keeps"
if grep -Eq 'private_paths\+=\("(\.github|dsa|scripts)' "$sync"; then
    fail "the release sync strips what the release workflows run"
fi

echo "fr15 release branch: ok"
