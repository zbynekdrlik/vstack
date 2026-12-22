#!/usr/bin/env bash
# vstack#72: ffmpeg + ffprobe for cambox's tests (the recorded-file analysis path spawns them to get
# gray8 rawvideo frames; tests/it/recording_decode.rs drives it). As camera-box's ci.yml did at
# 50571bddc2: a static build, not `apt-get install ffmpeg` (87 packages from an often throttled
# mirror stalled CI there), from camera-box's own mirror release (BtbN prunes dated builds after
# about two weeks), checked by sha256. Installs into /usr/local/bin (CI runners only).
set -euo pipefail

url="https://github.com/zbynekdrlik/camera-box/releases/download/ci-assets-ffmpeg-20260825/ffmpeg-N-126264-g007cd1fd43-linux64-gpl.tar.xz"
sha256="aa86544042631a525b03d1b732614d705f74ca971efdb73f298d75e50288ed3e"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
curl -fsSL --retry 3 --retry-delay 5 "$url" -o "$work/ffmpeg.tar.xz"
echo "${sha256}  ${work}/ffmpeg.tar.xz" | sha256sum -c -
mkdir -p "$work/ff"
tar xf "$work/ffmpeg.tar.xz" -C "$work/ff" --strip-components=1
sudo install "$work/ff/bin/ffmpeg" "$work/ff/bin/ffprobe" /usr/local/bin/
ffmpeg -version | head -1
