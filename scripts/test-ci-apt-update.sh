#!/usr/bin/env bash
# Tests scripts/ci-apt-update.sh: it drops only the Microsoft sources, then runs apt-get update,
# and fails when apt-get update fails.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/src"
touch "$tmp/src/microsoft-prod.list" "$tmp/src/microsoft-edge.sources" "$tmp/src/ubuntu.sources"
cat > "$tmp/apt-ok" <<STUB
#!/usr/bin/env bash
echo "\$*" > "$tmp/called"
STUB
printf '#!/usr/bin/env bash\nexit 100\n' > "$tmp/apt-fail"
chmod +x "$tmp/apt-ok" "$tmp/apt-fail"

APT_SOURCES_DIR="$tmp/src" APT_GET="$tmp/apt-ok" "$here/ci-apt-update.sh" > /dev/null
left="$(cd "$tmp/src" && ls)"
[ "$left" = "ubuntu.sources" ] || { echo "FAIL: left '$left', want only ubuntu.sources"; exit 1; }
[ "$(cat "$tmp/called")" = "update" ] || { echo "FAIL: apt-get called with '$(cat "$tmp/called")'"; exit 1; }

# no Microsoft source at all: still updates
rm -f "$tmp/called"
APT_SOURCES_DIR="$tmp/src" APT_GET="$tmp/apt-ok" "$here/ci-apt-update.sh" > /dev/null
[ -f "$tmp/called" ] || { echo "FAIL: no update without a Microsoft source"; exit 1; }

# a failing apt-get update fails the script
if APT_SOURCES_DIR="$tmp/src" APT_GET="$tmp/apt-fail" "$here/ci-apt-update.sh" > /dev/null 2>&1; then
  echo "FAIL: a failed apt-get update passed"; exit 1
fi
echo "ok: ci-apt-update.sh"
