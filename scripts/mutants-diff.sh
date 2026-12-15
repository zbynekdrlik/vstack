#!/usr/bin/env bash
# The diff the mutation gate mutates (vstack#6): the change from BASE to HEAD.
#   scripts/mutants-diff.sh <base>   prints the unified diff on stdout
# vstack#72: cambox/ came in by one merge of camera-box's crate at its freeze (the merge's second
# parent, IMPORT below). That code is camera-box's, byte for byte; while BASE does not contain it
# yet, cambox/ is diffed against the imported tree, so only what vstack changed in it is mutated.
# Once main has the import, every diff is the plain BASE...HEAD.
set -euo pipefail

base="${1:?usage: mutants-diff.sh <base>}"
import="${MUTANTS_DIFF_IMPORT:-e4191ff5fc33eb786a72e2f397c6bc1acc856764}"

if git merge-base --is-ancestor "$import" "$base" 2>/dev/null; then
  git diff "$base"...HEAD
elif git merge-base --is-ancestor "$import" HEAD; then
  git diff "$base"...HEAD -- . ':(exclude)cambox'
  git diff "$import" HEAD -- cambox
else
  echo "HEAD does not contain the cambox import ${import}" >&2
  exit 1
fi
