#!/usr/bin/env bash
# vstack#131: vendor/pixelforge is the crate pixelforge as published on crates.io, plus the one change
# in vendor/pixelforge.patch, and nothing else (vendor/PIXELFORGE.md).
#   scripts/pixelforge-copy.sh check    fail unless the copy in this checkout is exactly that (CI)
#   scripts/pixelforge-copy.sh write    make the copy anew from the package and the patch
#   scripts/pixelforge-copy.sh patch    write the patch anew from the copy, after a wanted edit
set -euo pipefail

version="0.16.0"
# the package's, as crates.io's index and Cargo.lock had it
sha256="c18b0b4f9aea0273b778e5d9d02242a979a4db469689b9313b33fd1f0992b96f"

root="$(cd "$(dirname "$0")/.." && pwd)"
copy="$root/vendor/pixelforge"
patch="$root/vendor/pixelforge.patch"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl -fsSL --retry 5 --retry-all-errors -o "$work/crate" \
  "https://static.crates.io/crates/pixelforge/pixelforge-${version}.crate"
echo "$sha256  $work/crate" | sha256sum --check --quiet
mkdir "$work/a"
tar -xzf "$work/crate" -C "$work/a" --strip-components=1

patched() {
  cp -a "$work/a" "$work/patched"
  patch -d "$work/patched" -p1 --fuzz=0 --no-backup-if-mismatch --quiet < "$patch"
}

case "${1:-}" in
  check)
    patched
    if ! diff -r "$work/patched" "$copy"; then
      echo "vendor/pixelforge is not pixelforge ${version} with vendor/pixelforge.patch" >&2
      exit 1
    fi
    echo "vendor/pixelforge is pixelforge ${version} with vendor/pixelforge.patch"
    ;;
  write)
    patched
    rm -rf "$copy"
    mv "$work/patched" "$copy"
    ;;
  patch)
    cp -a "$copy" "$work/b"
    # exit 1 = there are changes
    status=0
    (cd "$work" && git diff --no-index --no-prefix a b) > "$work/patch" || status=$?
    if [ "$status" -ne 1 ]; then
      echo "no changes, or git diff failed (${status})" >&2
      exit 1
    fi
    cp "$work/patch" "$patch"
    ;;
  *)
    echo "usage: $0 check|write|patch" >&2
    exit 2
    ;;
esac
