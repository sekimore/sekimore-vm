#!/usr/bin/env bash
# Fails unless the commit being released ($GITHUB_SHA) is on main. Anyone who can push a tag
# could otherwise have a commit from any branch signed. Needs the full history (fetch-depth 0).
set -euo pipefail
sha=${GITHUB_SHA:?}
git rev-parse --verify --quiet origin/main >/dev/null || { echo "ERROR: origin/main is not fetched" >&2; exit 1; }
if ! git merge-base --is-ancestor "$sha" origin/main; then
  echo "ERROR: $sha (${GITHUB_REF_NAME:-?}) is not on main; tag a commit on main" >&2
  exit 1
fi
echo "$sha is on main"
