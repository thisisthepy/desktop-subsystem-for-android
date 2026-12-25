#!/usr/bin/env bash
# The image test takes DocumentsUI, the system screens, the patched framework and the ARM
# translator from the run that built the version this commit asks for, whatever branch that run
# was on: a work branch of preview or of develop has no builds of its own. What a fork or a pull
# request built is never taken.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
workflow="$root/.github/workflows/test-image.yml"
script="$root/.github/scripts/ci/download-prebuilt.sh"
fail() { echo "FAIL: $1" >&2; exit 1; }

if grep -Eq 'PREBUILT_BRANCH|FRAMEWORK_BRANCH|gh run list' "$workflow"; then
  fail "the image test looks for a prebuilt part on a branch, or by a lookup of its own"
fi
grep -Fq 'PREBUILT_PASSED=1 .github/scripts/ci/download-prebuilt.sh translator.yml "$name" .scratch/arm-translation' "$workflow" \
  || fail "the ARM translator is not taken with the shared lookup"
for one in apps/download-documentsui.sh framework/download-framework.sh; do
  grep -Fq 'ci/download-prebuilt.sh" framework.yml "$name" "$out"' "$root/.github/scripts/$one" \
    || fail "$one is not taken with the shared lookup"
done

# The lookup itself, against a repository that answers with $fake/artifacts (artifact, run,
# branch; newest first) and $fake/run-<id> (workflow, event, repository, conclusion).
fake="$(mktemp -d)"
trap 'rm -rf "$fake"' EXIT
cat > "$fake/gh" <<'GH'
#!/usr/bin/env bash
case "$2" in
  */actions/artifacts\?name=part-17-abc*) cat "$FAKE/artifacts" ;;
  */actions/artifacts\?*) ;;
  */zip) echo "$2" ;;
  */actions/runs/*) cat "$FAKE/run-${2##*/}" ;;
  *) exit 1 ;;
esac
GH
printf '#!/usr/bin/env bash\nexit 0\n' > "$fake/unzip"
chmod +x "$fake/gh" "$fake/unzip"
row() { printf '%s\t%s\t%s\n' "$@"; }
run() { printf '%s\t%s\t%s\t%s\n' ".github/workflows/$2" "$3" "$4" "$5" > "$fake/run-$1"; }
# look <branch being tested> [VARIABLE=value]: the run the part is taken from, or "none".
look() {
  local branch="$1" said
  shift
  if said="$(env "$@" FAKE="$fake" PATH="$fake:$PATH" GITHUB_REPOSITORY=us/dsa GITHUB_REF_NAME="$branch" \
               bash "$script" framework.yml "${name:-part-17-abc}" "$fake/out")"; then
    sed -n 's/^run \([0-9]*\) (.*) has it$/\1/p' <<<"$said"
  else
    grep -q '^::error::' <<<"$said" && echo none
  fi
}
is() { [[ "$2" == "$3" ]] || fail "$1: took $2, not $3"; }

run 10 framework.yml workflow_dispatch us/dsa success
run 11 framework.yml workflow_dispatch us/dsa success
row 1 10 preview > "$fake/artifacts"
is "a work branch of preview" "$(look feat/on-preview)" 10
is "preview itself" "$(look preview)" 10
is "the release pull request" "$(look 12/merge)" 10
row 1 11 develop > "$fake/artifacts"
is "a work branch of develop" "$(look feat/on-develop)" 11
is "develop itself" "$(look develop)" 11
name=part-17-other is "a version nobody built" "$(name=part-17-other look feat/on-develop)" none

# The branch's own run comes before a newer one of another branch.
{ row 2 11 develop; row 1 10 feat/x; } > "$fake/artifacts"
is "a branch with a build of its own" "$(look feat/x)" 10
is "another branch" "$(look feat/y)" 11

# What a fork, a pull request or another workflow made is passed over.
run 11 framework.yml workflow_dispatch fork/dsa success
is "a fork's run" "$(look feat/y)" 10
run 11 framework.yml pull_request us/dsa success
is "a pull request's run" "$(look feat/y)" 10
run 11 test.yml workflow_dispatch us/dsa success
is "another workflow's run" "$(look feat/y)" 10
row 2 11 develop > "$fake/artifacts"
is "nothing but another workflow's run" "$(look feat/y)" none

# A release's part comes from its own branch, and one that has to have passed from such a run.
run 11 framework.yml push us/dsa failure
{ row 2 11 develop; row 1 10 preview; } > "$fake/artifacts"
is "a run whose other jobs failed" "$(look feat/y)" 11
is "a part whose run has to pass" "$(look feat/y PREBUILT_PASSED=1)" 10
is "a release" "$(look release PREBUILT_BRANCH=preview)" 10
row 2 11 develop > "$fake/artifacts"
is "a release without a build on its branch" "$(look release PREBUILT_BRANCH=preview)" none
echo "ok: the image test takes its prebuilt parts by their version, from this repository's own runs"
