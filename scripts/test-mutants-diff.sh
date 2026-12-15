#!/usr/bin/env bash
# Tests for scripts/mutants-diff.sh (run by CI's version-rules job): a throwaway repo with a main
# line, an unrelated "camera-box" history merged under cambox/, and a vstack edit on each side.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
md="$here/mutants-diff.sh"
fails=0
tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
g() { git -c user.name=t -c user.email=t@t -c init.defaultBranch=main "$@"; }
g init -q
mkdir lib && printf 'fn a() {}\n' > lib/a.rs && g add -A && g commit -qm base
base="$(git rev-parse HEAD)"
g checkout -q --orphan import
g rm -rqf . && mkdir -p cambox/src && printf 'fn imported() {}\n' > cambox/src/x.rs
g add -A && g commit -qm import
import="$(git rev-parse HEAD)"
g checkout -q main
g merge -q --allow-unrelated-histories -m merge import
printf 'fn imported() { changed() }\n' > cambox/src/x.rs
printf 'fn a() { changed() }\n' > lib/a.rs
g commit -qam "vstack edits"

check() { # check <name> <condition-exit>
  if [ "$2" -eq 0 ]; then echo "ok: $1"; else echo "FAIL: $1"; fails=$((fails+1)); fi
}
out="$(MUTANTS_DIFF_IMPORT="$import" "$md" "$base")"
check "the vstack edit outside cambox/ is in the diff" "$(grep -q '^+fn a() { changed() }' <<<"$out"; echo $?)"
check "the edit to an imported file is in the diff" "$(grep -q '^+fn imported() { changed() }' <<<"$out"; echo $?)"
check "the imported code itself is not a new line" "$(grep -q '^+fn imported() {}' <<<"$out" && echo 1 || echo 0)"
check "the imported file is not diffed as a new file" "$(grep -q '^new file mode' <<<"$out" && echo 1 || echo 0)"

# Once the base holds the import, the diff is the plain base...HEAD.
merged="$(git rev-parse HEAD~1)"
out="$(MUTANTS_DIFF_IMPORT="$import" "$md" "$merged")"
check "after the import, a plain diff" "$([ "$out" = "$(git diff "$merged"...HEAD)" ] && echo 0 || echo 1)"

# A HEAD without the import is refused, never mutated vacuously.
g checkout -q "$base"
rc=0; MUTANTS_DIFF_IMPORT="$import" "$md" "$base" >/dev/null 2>&1 || rc=$?
check "a HEAD without the import fails" "$([ "$rc" -ne 0 ] && echo 0 || echo 1)"

[ "$fails" -eq 0 ] || { echo "$fails failure(s)"; exit 1; }
echo "all mutants-diff tests passed"
