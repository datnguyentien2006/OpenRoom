#!/usr/bin/env bash
# Build the Linux distribution artifacts for the OpenRoom desktop client:
# a .deb, a portable tarball, an AppDir and (optionally) an AppImage, plus a
# SHA256SUMS file covering every produced artifact.
#
# Why a bespoke script instead of `cargo-deb`/`cargo-appimage`: the app is a
# native wgpu client whose audio/camera/screen backends reach their system
# services through dlopen at runtime. Its *hard* runtime dependency set is
# therefore small and must be read off the ELF, not guessed. This script derives
# Depends from `readelf -d` DT_NEEDED so the control file stays truthful, and
# keeps PipeWire and the portal in Recommends (D-Bus is likewise dlopen'd but
# needs no package line) because the app starts without them.
#
# Linux-only: it shells out to dpkg-deb/readelf/tar, none of which exist on the
# Windows host, so on a non-Linux host it fails fast with a clear message.
#
# Usage:
#   bash scripts/package-linux.sh [--out-dir DIR] [--skip-build] [--appimage]
#
# No sudo, no network, no downloads. Exit 0 on success.

set -euo pipefail

# Match the other repo scripts: cargo lives in ~/.cargo/bin under WSL.
export PATH="$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:$PATH"
# Stable collation/sort for the reproducible-ish tar and for readelf parsing.
export LC_ALL=C

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
cd "$ROOT"

# Reproducible artifacts. dpkg-deb honours SOURCE_DATE_EPOCH for every member
# it writes, so it is pinned to the commit time here; the tarball below fixes
# its own mtime to epoch 0 and `gzip -n` drops the timestamp, so each archive is
# stable in its own way and two runs on one binary agree byte for byte. A
# caller-set SOURCE_DATE_EPOCH wins; without git the epoch is 0.
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git show -s --format=%ct HEAD 2>/dev/null || echo 0)}"

usage() {
  cat <<'USAGE'
usage: bash scripts/package-linux.sh [--out-dir DIR] [--skip-build] [--appimage]

  --out-dir DIR   where artifacts land (default: target/linux-pkg; gitignored)
  --skip-build    reuse the release binary already under <out-dir>/build
  --appimage      also build an AppImage when appimagetool is on PATH; skipped
                  with a notice otherwise (nothing is ever downloaded)
USAGE
}

OUT_DIR="target/linux-pkg"
SKIP_BUILD=0
DO_APPIMAGE=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --out-dir)    OUT_DIR="${2:?--out-dir needs a directory}"; shift 2 ;;
    --out-dir=*)  OUT_DIR="${1#--out-dir=}"; shift ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    --appimage)   DO_APPIMAGE=1; shift ;;
    -h|--help)    usage; exit 0 ;;
    *) echo "package-linux: unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

# This script cannot do anything useful without dpkg-deb, and the failure mode
# on a Windows/MSYS shell is obscure, so state it plainly.
if ! command -v dpkg-deb >/dev/null 2>&1; then
  echo "package-linux: error: dpkg-deb not found - this script builds Debian" >&2
  echo "                packages and only runs on Linux (WSL2 Ubuntu)." >&2
  exit 1
fi

# --- version + architecture -------------------------------------------------
# Read the version from the workspace manifest; never hardcode it so the two
# cannot drift. `[workspace.package]` is the first table, so the range stops at
# the next `[`.
VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/p' "$ROOT/Cargo.toml" \
  | sed -n 's/^version[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' | head -n1)"
if [ -z "$VERSION" ]; then
  echo "package-linux: error: could not read [workspace.package] version from Cargo.toml" >&2
  exit 1
fi
VERSION="${VERSION#v}"   # Debian versions never carry a leading 'v'

case "$(uname -m)" in
  x86_64|amd64)  DEB_ARCH=amd64; TAR_ARCH=x86_64 ;;
  aarch64|arm64) DEB_ARCH=arm64; TAR_ARCH=aarch64 ;;
  *) echo "package-linux: error: unsupported architecture: $(uname -m)" >&2; exit 1 ;;
esac

ASSETS="$ROOT/packaging/linux"
for a in openroom-desktop.desktop openroom-desktop.svg AppRun README-linux.txt; do
  if [ ! -f "$ASSETS/$a" ]; then
    echo "package-linux: error: missing packaging asset: $ASSETS/$a" >&2
    exit 1
  fi
done

# Normalise OUT_DIR to an absolute path so it can be handed to CARGO_TARGET_DIR
# and referenced after any later `cd`.
mkdir -p "$OUT_DIR"
OUT_DIR="$(cd "$OUT_DIR" && pwd)"

BIN="$OUT_DIR/build/release/openroom-desktop"

# The binary stamps 'git rev-parse HEAD', not the working tree, so an artifact
# built with uncommitted changes still reports a clean HEAD. Say so loudly.
if [ -n "$(git status --porcelain 2>/dev/null)" ]; then
  echo "package-linux: warning: working tree has uncommitted changes; the packaged" >&2
  echo "                binary stamps HEAD but may include them (verify on a clean tree)." >&2
fi

# --- build ------------------------------------------------------------------
if [ "$SKIP_BUILD" -eq 0 ]; then
  # OPENROOM_GIT_SHA must be *unset* so build.rs runs `git rev-parse HEAD` itself; a
  # set-but-empty value would win and stamp an empty SHA into --version.
  unset OPENROOM_GIT_SHA
  CARGO_TARGET_DIR="$OUT_DIR/build" \
    cargo build --release -p openroom-desktop \
      --features audio-device,audio-pipewire,camera-v4l,camera-pipewire,screen-portal
fi

if [ ! -x "$BIN" ]; then
  echo "package-linux: error: $BIN is missing or not executable" >&2
  echo "                (drop --skip-build, or build it first)" >&2
  exit 1
fi

# Capability assertion: a binary that runs but was built without the full
# Linux product feature set is a broken package (a stripped build boots but
# has no real microphone, camera or screen capture). Read what the binary
# itself reports as compiled in and refuse to stage it otherwise.
ver="$("$BIN" --version 2>&1 | head -n1 || true)"
if [ -z "$ver" ]; then
  echo "package-linux: error: could not run $BIN --version: ${ver:-no output}" >&2
  exit 1
fi
echo "package-linux: $ver"
case "$ver" in
  openroom-desktop\ *) ;;
  *)
    echo "package-linux: error: packaged binary lacks the full product feature set: $ver" >&2
    exit 1
    ;;
esac
case "$ver" in
  *"[audio: audio-device,audio-pipewire,"*) ;;
  *)
    echo "package-linux: error: packaged binary lacks the full product feature set: $ver" >&2
    exit 1
    ;;
esac
case "$ver" in
  *"camera: camera-v4l,camera-pipewire,"*) ;;
  *)
    echo "package-linux: error: packaged binary lacks the full product feature set: $ver" >&2
    exit 1
    ;;
esac
case "$ver" in
  *"screen: screen-portal]"*) ;;
  *)
    echo "package-linux: error: packaged binary lacks the full product feature set: $ver" >&2
    exit 1
    ;;
esac

# Staging lives under the system temp dir (an ext4 path) so file modes survive
# into the deb/tar even when OUT_DIR is on a DrvFs mount where chmod is a no-op.
STAGE="$(mktemp -d "${TMPDIR:-/tmp}/openroom-desktop-pkg.XXXXXX")"
cleanup() { rm -rf "$STAGE"; }
trap cleanup EXIT

# --- runtime dependency set, derived from the ELF ---------------------------
# The DT_NEEDED list is the only honest source for Depends: the bespoke binary
# links libc/libgcc/libasound directly and reaches PipeWire, D-Bus and the
# portal through dlopen, so those must never appear in Depends.
NEEDED=""
if command -v readelf >/dev/null 2>&1; then
  NEEDED="$(readelf -d "$BIN" 2>/dev/null | sed -n 's/.*(NEEDED).*\[\([^]]*\)\].*/\1/p')"
else
  echo "package-linux: error: readelf not found - it is required to derive a" >&2
  echo "                truthful Depends from the ELF's DT_NEEDED." >&2
  exit 1
fi

DEPS="libc6"
UNMAPPED=""
add_dep() { case " $DEPS " in *" $1 "*) ;; *) DEPS="$DEPS $1" ;; esac; }

while IFS= read -r so; do
  [ -n "$so" ] || continue
  case "$so" in
    # All of these are provided by libc6 on glibc.
    libc.so.6|libm.so.6|libpthread.so.0|libdl.so.2|librt.so.1|libresolv.so.2|libutil.so.1)
      : ;;
    # The program interpreter is shipped by libc6 as well.
    ld-linux*.so*)     : ;;
    libgcc_s.so.1)     add_dep libgcc-s1 ;;
    libstdc++.so.6)    add_dep libstdc++6 ;;
    # OpenSSL 3: one package provides both sonames.
    libssl.so.3|libcrypto.so.3) add_dep libssl3 ;;
    libz.so.1)         add_dep zlib1g ;;
    libasound.so.2)    add_dep libasound2 ;;
    libxkbcommon.so.0) add_dep libxkbcommon0 ;;
    libwayland-client.so.0) add_dep libwayland-client0 ;;
    libwayland-cursor.so.0) add_dep libwayland-cursor0 ;;
    libxcb.so.1)       add_dep libxcb1 ;;
    libX11.so.6)       add_dep libx11-6 ;;
    libGL.so.1)        add_dep libgl1 ;;
    libEGL.so.1)       add_dep libegl1 ;;
    libvulkan.so.1)    add_dep libvulkan1 ;;
    # Optional/dlopen-able services: a runtime choice, never a hard Depends.
    libpipewire-0.3.so.0|libdbus-1.so.3) : ;;
    # Unknown soname: fail below instead of guessing a Depends entry.
    *) UNMAPPED="$UNMAPPED $so" ;;
  esac
done <<EOF
$NEEDED
EOF

DEPS_CSV="$(printf '%s\n' $DEPS | paste -sd, - | sed 's/,/, /g')"
NEEDED_ONE="$(printf '%s\n' $NEEDED | paste -sd' ' -)"
if [ -n "$UNMAPPED" ]; then
  echo "package-linux: error: unmapped DT_NEEDED sonames - add them to the map so" >&2
  echo "                Depends stays truthful:$UNMAPPED" >&2
  exit 1
fi

# --- .deb staging tree ------------------------------------------------------
PKGROOT="$STAGE/pkgroot"
mkdir -p "$PKGROOT/DEBIAN" \
         "$PKGROOT/usr/bin" \
         "$PKGROOT/usr/share/applications" \
         "$PKGROOT/usr/share/icons/hicolor/scalable/apps"

cp "$BIN" "$PKGROOT/usr/bin/openroom-desktop"
chmod 0755 "$PKGROOT/usr/bin/openroom-desktop"
cp "$ASSETS/openroom-desktop.desktop" "$PKGROOT/usr/share/applications/openroom-desktop.desktop"
chmod 0644 "$PKGROOT/usr/share/applications/openroom-desktop.desktop"
cp "$ASSETS/openroom-desktop.svg" "$PKGROOT/usr/share/icons/hicolor/scalable/apps/openroom-desktop.svg"
chmod 0644 "$PKGROOT/usr/share/icons/hicolor/scalable/apps/openroom-desktop.svg"

INSTALLED_KIB="$(du -sk "$PKGROOT/usr" | cut -f1)"

{
  printf 'Package: openroom-desktop\n'
  printf 'Version: %s\n' "$VERSION"
  printf 'Architecture: %s\n' "$DEB_ARCH"
  printf 'Maintainer: OpenRoom Maintainers <maintainers@openroom.invalid>\n'
  printf 'Installed-Size: %s\n' "$INSTALLED_KIB"
  printf 'Depends: %s\n' "$DEPS_CSV"
  printf 'Recommends: libpipewire-0.3-0, xdg-desktop-portal\n'
  printf 'Section: net\n'
  printf 'Priority: optional\n'
  printf 'Description: OpenRoom desktop client\n'
  printf ' A native, GPU-rendered desktop client for the OpenRoom stack.\n'
  printf ' .\n'
  printf ' The media backends run in-process; PipeWire and the xdg-desktop-portal\n'
  printf ' are reached through dlopen at runtime, so they are Recommends rather\n'
  printf ' than Depends and the app still starts without them.\n'
} > "$PKGROOT/DEBIAN/control"
chmod 0644 "$PKGROOT/DEBIAN/control"

DEB_BASE="openroom-desktop_${VERSION}_${DEB_ARCH}.deb"
dpkg-deb --build --root-owner-group "$PKGROOT" "$OUT_DIR/$DEB_BASE"

# --- portable tarball -------------------------------------------------------
TAR_NAME="openroom-desktop-${VERSION}-linux-${TAR_ARCH}"
TAR_BASE="${TAR_NAME}.tar.gz"
TARROOT="$STAGE/$TAR_NAME"
mkdir -p "$TARROOT"

cp "$BIN" "$TARROOT/openroom-desktop"
chmod 0755 "$TARROOT/openroom-desktop"
cp "$ASSETS/openroom-desktop.desktop" "$TARROOT/openroom-desktop.desktop"
chmod 0644 "$TARROOT/openroom-desktop.desktop"
cp "$ASSETS/openroom-desktop.svg" "$TARROOT/openroom-desktop.svg"
chmod 0644 "$TARROOT/openroom-desktop.svg"
cp "$ASSETS/README-linux.txt" "$TARROOT/README-linux.txt"
chmod 0644 "$TARROOT/README-linux.txt"

# A fixed owner/mtime and `gzip -n` make two runs on the same inputs agree,
# which keeps the SHA256SUMS meaningful. The top-level directory prefix is
# mandatory, so the archive never unpacks loose files into the caller's cwd.
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime='@0' \
    -C "$STAGE" -cf - "$TAR_NAME" | gzip -n > "$OUT_DIR/$TAR_BASE"

# --- AppDir -----------------------------------------------------------------
APPDIR="$OUT_DIR/openroom-desktop.AppDir"
rm -rf "$APPDIR"   # drop a stale tree from an earlier run
mkdir -p "$APPDIR/usr/bin"

cp "$ASSETS/AppRun" "$APPDIR/AppRun"
chmod 0755 "$APPDIR/AppRun"
cp "$ASSETS/openroom-desktop.desktop" "$APPDIR/openroom-desktop.desktop"
chmod 0644 "$APPDIR/openroom-desktop.desktop"
cp "$ASSETS/openroom-desktop.svg" "$APPDIR/openroom-desktop.svg"
chmod 0644 "$APPDIR/openroom-desktop.svg"
cp "$BIN" "$APPDIR/usr/bin/openroom-desktop"
chmod 0755 "$APPDIR/usr/bin/openroom-desktop"

# --- AppImage (optional) ----------------------------------------------------
APPIMAGE_BASE=""
if [ "$DO_APPIMAGE" -eq 1 ]; then
  if command -v appimagetool >/dev/null 2>&1; then
    APPIMAGE_BASE="openroom-desktop-${VERSION}-${TAR_ARCH}.AppImage"
    ARCH="$TAR_ARCH" appimagetool --no-appstream "$APPDIR" "$OUT_DIR/$APPIMAGE_BASE"
  else
    echo "appimage: skipped (appimagetool not on PATH)"
  fi
fi

# --- checksums --------------------------------------------------------------
# Only the file artifacts are listed; the AppDir is a directory and `sha256sum`
# cannot check it. Paths are stored as basenames so `sha256sum -c SHA256SUMS`
# works when the working directory is $OUT_DIR.
ARTIFACTS=("$DEB_BASE" "$TAR_BASE")
if [ -n "$APPIMAGE_BASE" ]; then ARTIFACTS+=("$APPIMAGE_BASE"); fi
( cd "$OUT_DIR" && sha256sum "${ARTIFACTS[@]}" > SHA256SUMS )

# --- summary ----------------------------------------------------------------
echo
echo "package-linux: DT_NEEDED: $NEEDED_ONE"
echo "package-linux: artifacts in $OUT_DIR"
for base in "${ARTIFACTS[@]}"; do
  size="$(du -h "$OUT_DIR/$base" | cut -f1)"
  sha="$(cd "$OUT_DIR" && sha256sum "$base" | cut -d' ' -f1)"
  printf '  %-46s %8s  %s\n' "$base" "$size" "$sha"
done
echo "  $(printf '%-46s %8s' 'openroom-desktop.AppDir/' '(dir)')  (not in SHA256SUMS)"
if [ -n "$APPIMAGE_BASE" ]; then
  echo "  appimage: built"
fi
echo
echo "verify:   cd $OUT_DIR && sha256sum -c SHA256SUMS"
echo "extract:  dpkg-deb -x $OUT_DIR/$DEB_BASE <dir>   |   tar -xzf $OUT_DIR/$TAR_BASE -C <dir>"
