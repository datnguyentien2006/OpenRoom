#!/usr/bin/env bash
# Open a plain text field in Chromium under WSLg, so a Windows IME can be tried
# against a browser that has no TSF integration of its own. If the browser is
# missing, fetch Chrome for Testing plus the two NSS libraries it needs into
# $HOME/chrome, user-local: `apt-get download` and `dpkg-deb -x`, no sudo, no
# system package installed.
#
# Usage: bash scripts/wslg-ime-venue.sh
set -euo pipefail

CHROME_DIR="$HOME/chrome"
CHROME="$CHROME_DIR/chrome-linux64/chrome"
SYSROOT="$CHROME_DIR/sysroot"
LIBDIR="$SYSROOT/usr/lib/x86_64-linux-gnu"

if [[ ! -x "$CHROME" ]]; then
  mkdir -p "$CHROME_DIR"
  url=$(curl -fsSL https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json |
    python3 -c 'import json,sys; d=json.load(sys.stdin); print([x["url"] for x in d["channels"]["Stable"]["downloads"]["chrome"] if x["platform"]=="linux64"][0])')
  curl -fL --retry 2 -o "$CHROME_DIR/chrome-linux64.zip" "$url"
  unzip -q -o "$CHROME_DIR/chrome-linux64.zip" -d "$CHROME_DIR"
fi

if [[ ! -e "$LIBDIR/libnspr4.so" ]]; then
  mkdir -p "$CHROME_DIR/debs"
  (cd "$CHROME_DIR/debs" && apt-get download libnspr4 libnss3)
  for deb in "$CHROME_DIR"/debs/*.deb; do dpkg-deb -x "$deb" "$SYSROOT"; done
fi

exec env LD_LIBRARY_PATH="$LIBDIR" "$CHROME" --no-sandbox --new-window \
  'data:text/html,<meta charset=utf-8><title>IME test</title><body style="font:32px sans-serif"><p>Type Telex / VNI here</p><input autofocus style="width:90%25;font:inherit">'
