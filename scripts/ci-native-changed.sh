#!/usr/bin/env bash
# Decides whether a native provider publish (publish-llama-cpp/-izwi/-mrs.yml)
# should build. These builds take up to three and a half hours (the CUDA
# variants compile their kernels from scratch), so they run nightly instead of
# on every push.
#
# - Tag pushes (releases) and manual runs always build.
# - A scheduled run builds only when one of the given paths changed since the
#   commit of this workflow's last successful run on the branch it runs on
#   (scheduled runs use the default branch). Without such a run, or when that
#   commit is no longer in the history, it builds.
#
# A run that skipped also counts as successful. That is fine: it only skips when
# nothing changed since the previous successful run, so comparing against
# either commit gives the same answer.
#
# Usage: ci-native-changed.sh <workflow-file> <path>...
# Env:   EVENT_NAME (github.event_name), GITHUB_REF_NAME (github.ref_name),
#        GITHUB_REPOSITORY, GH_TOKEN, GITHUB_OUTPUT (defaults to stdout locally)
set -euo pipefail

workflow=$1
shift
out=${GITHUB_OUTPUT:-/dev/stdout}

decide() { # build reason
  echo "build=$1" >>"$out"
  echo "$2"
}

if [[ ${EVENT_NAME:-} != schedule ]]; then
  decide true "Event '${EVENT_NAME:-unknown}': always build."
  exit 0
fi

last=$(gh run list --repo "$GITHUB_REPOSITORY" --workflow "$workflow" --branch "${GITHUB_REF_NAME:-HEAD}" \
  --status success --limit 1 --json headSha --jq '.[0].headSha // empty')

if [[ -z $last ]]; then
  decide true "No successful run of $workflow on ${GITHUB_REF_NAME:-HEAD} yet: build."
elif ! git cat-file -e "${last}^{commit}" 2>/dev/null; then
  decide true "Last built commit $last is not in the history: build."
elif git diff --quiet "$last" HEAD -- "$@"; then
  decide false "Nothing under the provider's paths changed since $last: skip."
else
  decide true "Changed since $last:"
  git diff --stat "$last" HEAD -- "$@" | tail -n 25
fi
