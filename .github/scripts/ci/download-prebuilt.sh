#!/usr/bin/env bash
# Downloads one artifact that a prebuilt part's own workflow keeps (the Framework build, the
# Translator build) into a folder.
#
#   download-prebuilt.sh <workflow file> <artifact name> <out folder>
#
# The artifact's name carries the version of the lock and the patches it was built from, so it is
# looked up by that name in every run of the repository: a work branch takes what its base branch
# built. A run of the branch being tested comes first, since a branch may change how the part is
# built too, which the version does not name; then the newest.
#
# A run counts only when it is the named workflow's, of this repository's own code (not a fork's),
# and started by hand or by a push, never by a pull request: only someone who may write to the
# repository can start such a run.
#
# PREBUILT_BRANCH, when set, takes runs of that branch only: a release takes what was built on the
# branch it is prepared on. PREBUILT_PASSED=1 takes only runs that passed; without it a run whose
# other jobs failed or still run counts too, as the artifact exists only when its own job passed.
# Needs GH_TOKEN and GITHUB_REPOSITORY.
set -euo pipefail

workflow="$1"
name="$2"
out="$3"
repo="$GITHUB_REPOSITORY"
only="${PREBUILT_BRANCH:-}"
own="${GITHUB_REF_NAME:-}"

echo "looking for $name"
found="$(gh api "repos/$repo/actions/artifacts?name=$name&per_page=100" \
           --jq '.artifacts | sort_by(.created_at) | reverse | .[] | select(.expired | not)
                 | [.id, .workflow_run.id, .workflow_run.head_branch] | @tsv' | tr -d '\r')"
ordered="$(awk -F'\t' -v own="$own" '$3 == own' <<<"$found"; awk -F'\t' -v own="$own" '$3 != own' <<<"$found")"
while IFS=$'\t' read -r id run branch; do
  [[ -n "$id" ]] || continue
  [[ -z "$only" || "$branch" == "$only" ]] || continue
  IFS=$'\t' read -r path event source conclusion < <(gh api "repos/$repo/actions/runs/$run" \
    --jq '[.path, .event, .head_repository.full_name // "-", .conclusion // "-"] | @tsv' | tr -d '\r')
  if [[ "${path%%@*}" != ".github/workflows/$workflow" || "$source" != "$repo" ]] \
     || [[ "$event" != workflow_dispatch && "$event" != push ]]; then
    echo "run $run has it, but it is not a run of $workflow that this repository started ($path, $event, $source)"
    continue
  fi
  if [[ "${PREBUILT_PASSED:-}" == 1 && "$conclusion" != success ]]; then
    echo "run $run has it, but it did not pass"
    continue
  fi
  echo "run $run ($branch) has it"
  mkdir -p "$out"
  # Through the artifact API, which serves the artifact while the run's other jobs still go.
  zip="$(mktemp)"
  gh api "repos/$repo/actions/artifacts/$id/zip" > "$zip"
  unzip -q -o "$zip" -d "$out"
  rm "$zip"
  ls -l "$out"
  exit 0
done <<<"$ordered"
echo "::error::No run of $workflow${only:+ on $only} has $name, the part this commit's lock and patches make. Run that workflow on ${only:-this branch or the one it is based on}, then this one."
exit 1
