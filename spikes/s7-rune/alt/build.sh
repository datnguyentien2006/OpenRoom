#!/usr/bin/env bash
# Build the S7 alt-spikes (Leptos CSR + Dioxus web) for wasm32, measure the
# payload exactly as the Rune spike was measured (post-wasm-bindgen *.wasm, raw
# and gzip -9), and assemble each into a servable dir with app.js/app_bg.wasm so
# alt-smoke.mjs can drive it.
#
#   wsl -d Ubuntu-24.04 -- bash spikes/s7-rune/alt/build.sh
#   node spikes/s7-rune/alt/alt-smoke.mjs target/s7/alt/leptos leptos   # Windows node
set -uo pipefail
export PATH="$HOME/.cargo/bin:$PATH"
alt="$(cd "$(dirname "$0")" && pwd)"
root=/mnt/c/Zoom-Rust/target/s7/alt
mkdir -p "$root"

build() {
  local name="$1" cand="$2"
  local dir="$alt/$name" out="$root/$name" target="wasm32-unknown-unknown"
  echo "################ $name ################"
  cd "$dir" || return 1
  local t0=$SECONDS
  "$HOME/.cargo/bin/cargo" build --release --target "$target" --offline 2>&1 | tail -4
  local rc=${PIPESTATUS[0]}
  echo "cargo build rc=$rc elapsed=$((SECONDS-t0))s"
  local wasm="$dir/target/$target/release/$cand.wasm"
  [[ $rc -eq 0 && -f $wasm ]] || { echo "$name: no wasm ($wasm)"; return 1; }
  rm -rf "$out"; mkdir -p "$out"
  # Rune's own web-build.sh strips the wasm `name` section on release builds
  # (`$dev || $names || bindgen+=(--remove-name-section)`), and the Rune
  # baseline in docs/perf/s7-rune.md was built that way, so these builds must
  # strip it too or the comparison inflates the alt payloads.
  "$HOME/.cargo/bin/wasm-bindgen" --target web --out-dir "$out" --out-name app --no-typescript --remove-name-section "$wasm" 2>&1 | tail -2
  python3 - "$out/app_bg.wasm" "$wasm" <<'PY'
import gzip, pathlib, sys
post, raw = sys.argv[1], sys.argv[2]
pb, rb = pathlib.Path(post).read_bytes(), pathlib.Path(raw).read_bytes()
print(f"  cargo wasm    {len(rb):,} B raw")
print(f"  bindgen wasm  {len(pb):,} B raw, {len(gzip.compress(pb,9,mtime=0)):,} B gzip")
PY
  cp "$dir/index.html" "$out/index.html"
}

build leptos s7_alt_leptos
build dioxus s7_alt_dioxus
echo "done"
