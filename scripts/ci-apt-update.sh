#!/usr/bin/env bash
# `apt-get update` for vstack's CI jobs, without the runner image's Microsoft package source.
# packages.microsoft.com answered 403 ("no longer signed") on 15.12.2026 and failed whole jobs
# three times; no vstack job installs anything from it. Run as root (sudo).
# APT_SOURCES_DIR and APT_GET exist for scripts/test-ci-apt-update.sh.
set -euo pipefail

dir="${APT_SOURCES_DIR:-/etc/apt/sources.list.d}"
apt_get="${APT_GET:-apt-get}"

shopt -s nullglob
for f in "$dir"/*microsoft*; do
  echo "ci-apt-update: removing $f"
  rm -f -- "$f"
done
"$apt_get" update
