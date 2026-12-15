#!/usr/bin/env bash
# vstack#72: the C-vs-Rust parity tests of cambox/ read the vendored libobs / DistroAV C that stays
# in camera-box (it goes to the obs project), and three of them also read the rig scripts that mirror
# the same constants (they stay in camera-box / go to dcontroller). They read these files from
# camera-box's freeze commit, fetched here into cambox/ (gitignored, never committed), locally and
# in CI:
#   scripts/fetch-cambox-vendor.sh   fetch them unless cambox/ already holds that commit's copy
# Only these paths of that one commit are fetched (a shallow, blob-filtered, sparse checkout).
set -euo pipefail

repo="https://github.com/zbynekdrlik/camera-box.git"
commit="50571bddc2292a9adf342e7a5919b0ec80685e88"
# Each path is read by an imported test; .gitignore lists the same ones.
paths=(
  vendor/
  scripts/genlock_lock_decision.py
  scripts/launch-obs-genlock.sh
  scripts/lib/marker-decodability-preflight.sh
  scripts/obs-guarded-launch.ps1
  scripts/rig-health-audit.py
)

root="$(cd "$(dirname "$0")/.." && pwd)"
cambox="$root/cambox"
stamp="$cambox/vendor/.camera-box-commit"

have=0
if [ -f "$stamp" ] && [ "$(cat "$stamp")" = "$commit" ]; then
  have=1
  for p in "${paths[@]}"; do
    [ -e "$cambox/$p" ] || have=0
  done
fi
if [ "$have" = 1 ]; then
  echo "cambox/ holds camera-box@${commit}'s vendor/ and scripts already"
  exit 0
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

git -C "$work" init -q
git -C "$work" remote add origin "$repo"
git -C "$work" sparse-checkout set --no-cone "${paths[@]/#//}"
git -C "$work" fetch -q --depth 1 --filter=blob:none origin "$commit"
git -C "$work" checkout -q FETCH_HEAD
got="$(git -C "$work" rev-parse HEAD)"
if [ "$got" != "$commit" ]; then
  echo "fetched ${got}, expected ${commit}" >&2
  exit 1
fi
for p in "${paths[@]}"; do
  if [ ! -e "$work/$p" ]; then
    echo "camera-box@${commit} has no ${p}" >&2
    exit 1
  fi
done

rm -rf "$cambox/vendor"
mv "$work/vendor" "$cambox/vendor"
for p in "${paths[@]}"; do
  case "$p" in
    vendor/) ;;
    *)
      mkdir -p "$(dirname "$cambox/$p")"
      cp "$work/$p" "$cambox/$p"
      ;;
  esac
done
echo "$commit" > "$stamp"
echo "cambox/vendor and ${#paths[@]} paths <- camera-box@${commit} ($(du -sh "$cambox/vendor" | cut -f1))"
