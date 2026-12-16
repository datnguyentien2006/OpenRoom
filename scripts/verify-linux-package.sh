#!/usr/bin/env bash
# Verify the Linux packaging artifacts scripts/package-linux.sh produced.
#
# Modes:
#   --dir DIR             full verification of an output directory
#   --dt-needed-file F    guard-only: FAIL if F lists a libpipewire*/libdbus* soname
#   --desktop-file F      key-only: validate a .desktop file's required keys
#   -h | --help
#
# Exit 0 = every check passed; non-zero = the first failing check named on stderr.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)" || exit 1
export LC_ALL=C

# The five Linux backends a full Linux build must report from --version.
REQUIRED_FEATURES=(audio-device audio-pipewire camera-v4l camera-pipewire screen-portal)

fail() { echo "verify-linux-package: FAIL: $*" >&2; exit 1; }
note() { echo "verify-linux-package: $*"; }

mode=""; arg=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    --dir) mode=dir; arg="${2:-}"; shift 2 ;;
    --dir=*) mode=dir; arg="${1#*=}"; shift ;;
    --dt-needed-file) mode=dt; arg="${2:-}"; shift 2 ;;
    --desktop-file) mode=desktop; arg="${2:-}"; shift 2 ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) fail "unknown argument: $1" ;;
  esac
done
[ -n "$mode" ] || fail "no mode given (use --dir, --dt-needed-file or --desktop-file)"

# --- soname -> the Debian package that provides it -----------------------------
# The one table the packager and this verifier share. A hard-linked soname must
# resolve here, and the resolved package must be in the .deb's Depends.
# libpipewire*/libdbus* resolve to nothing: they are dlopen'd, never a hard link.
pkg_for_soname() {
  case "$1" in
    libc.so.6|libm.so.6|libpthread.so.0|libdl.so.2|librt.so.1|libresolv.so.2|libutil.so.1|ld-linux*.so*) echo libc6 ;;
    libgcc_s.so.1)          echo libgcc-s1 ;;
    libstdc++.so.6)         echo libstdc++6 ;;
    libz.so.1)              echo zlib1g ;;
    libasound.so.2)         echo libasound2 ;;
    libxkbcommon.so.0)      echo libxkbcommon0 ;;
    libwayland-client.so.0) echo libwayland-client0 ;;
    libwayland-cursor.so.0) echo libwayland-cursor0 ;;
    libxcb.so.1)            echo libxcb1 ;;
    libX11.so.6)            echo libx11-6 ;;
    libGL.so.1)             echo libgl1 ;;
    libEGL.so.1)            echo libegl1 ;;
    libvulkan.so.1)         echo libvulkan1 ;;
    libssl.so.3|libcrypto.so.3) echo libssl3 ;;
    libpipewire*|libdbus*)  echo "" ;;
    *)                      echo "" ;;
  esac
}

# --- the DT_NEEDED guard: dlopen-only runtimes must not be hard links ----------
check_dt_needed_guard() {
  local f="$1" hit=0 soname
  [ -f "$f" ] || fail "no DT_NEEDED file: $f"
  while IFS= read -r soname; do
    soname="${soname%$'\r'}"
    [ -n "$soname" ] || continue
    case "$soname" in
      libpipewire*|libdbus*)
        echo "  hard DT_NEEDED on $soname" >&2
        hit=1 ;;
    esac
  done < "$f"
  [ "$hit" -eq 0 ] || fail "a dlopen-only runtime is a hard DT_NEEDED link"
  note "DT_NEEDED guard: PASS (no libpipewire/libdbus hard link)"
}

# --- every hard DT_NEEDED must be covered by the .deb's Depends -----------------
# Without this a deb that hard-links libssl/libasound but lists only `libc6`
# would install and then fail to run, yet pass every other check.
check_depends_covers_needed() {
  local needed="$1" depends="$2" soname pkg missing="" d found
  local deps=()
  IFS=',' read -r -a deps <<<"$depends"
  for i in "${!deps[@]}"; do
    d="${deps[$i]}"
    d="${d# }"; d="${d%% *}"          # drop a leading space and any version suffix
    deps[$i]="$d"
  done
  while IFS= read -r soname; do
    soname="${soname%$'\r'}"; [ -n "$soname" ] || continue
    case "$soname" in libpipewire*|libdbus*) continue ;; esac
    pkg="$(pkg_for_soname "$soname")"
    if [ -z "$pkg" ]; then
      missing="$missing  $soname (no package mapped)"
      continue
    fi
    found=0
    for d in "${deps[@]}"; do
      if [ "$d" = "$pkg" ]; then found=1; break; fi
    done
    if [ "$found" -ne 1 ]; then missing="$missing  $soname -> $pkg (absent from Depends)"; fi
  done < "$needed"
  [ -z "$missing" ] || fail "Depends does not cover the binary's hard DT_NEEDED:$missing"
  note "Depends covers every hard DT_NEEDED: PASS"
}

# --- required Desktop Entry keys -----------------------------------------------
check_desktop_file() {
  local f="$1"
  [ -f "$f" ] || fail "missing .desktop: $f"
  grep -q '^\[Desktop Entry\]' "$f" || fail "$f: no [Desktop Entry] section"
  local k
  for k in 'Type=Application' 'Name=' 'Exec=' 'Icon=' 'Categories='; do
    grep -q "^${k}" "$f" || fail "$f: missing required key '${k}'"
  done
  if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$f" || fail "desktop-file-validate rejected $f"
    note "desktop-file-validate: PASS ($f)"
  else
    note "desktop-file-validate: not installed, key checks only ($f)"
  fi
}

# --- assert a packaged binary's --version stamps HEAD and all features ---------
check_version() {
  local bin="$1" head="$2" line sha f
  [ -x "$bin" ] || fail "no executable binary: $bin"
  line="$("$bin" --version 2>&1)"
  line="${line%%$'\n'*}"
  note "  version: $line"
  case "$line" in
    openroom-desktop\ *) : ;;
    *) fail "$bin: unexpected --version line: $line" ;;
  esac
  # build.rs stamps a bare `git rev-parse HEAD` today, so this marker would only
  # appear if build.rs gained one; the check stays so such a marker cannot slip
  # through, and the exact-HEAD comparison below is the real freshness check.
  case "$line" in *-dirty*) fail "$bin: --version reports -dirty (unclean build)" ;; esac
  sha="$(printf '%s' "$line" | sed -n 's/.*(git \([0-9a-fA-F]\{7,40\}\)).*/\1/p')"
  [ -n "$sha" ] || fail "$bin: --version reports no git SHA"
  [ "$sha" = "$head" ] || fail "$bin: git $sha != HEAD $head"
  for f in "${REQUIRED_FEATURES[@]}"; do
    case "$line" in *"$f"*) : ;; *) fail "$bin: --version missing feature tag '$f'" ;; esac
  done
  note "  git + all ${#REQUIRED_FEATURES[@]} feature tags: PASS"
}

# --- guard-only modes -----------------------------------------------------------
if [ "$mode" = dt ]; then
  check_dt_needed_guard "$arg"
  echo "verify-linux-package: PASS (dt-needed guard)"
  exit 0
fi
if [ "$mode" = desktop ]; then
  check_desktop_file "$arg"
  echo "verify-linux-package: PASS (desktop keys)"
  exit 0
fi

# --- full directory verification ------------------------------------------------
DIR="${arg%/}"
[ -d "$DIR" ] || fail "no such output directory: $DIR"
DIR="$(cd "$DIR" && pwd)"

for t in dpkg-deb tar readelf sha256sum python3; do
  command -v "$t" >/dev/null 2>&1 || fail "required tool missing: $t"
done

case "$(uname -m)" in
  x86_64|amd64)  DEB_ARCH=amd64; TAR_ARCH=x86_64 ;;
  aarch64|arm64) DEB_ARCH=arm64; TAR_ARCH=aarch64 ;;
  *) fail "unsupported architecture: $(uname -m)" ;;
esac

head="$(cd "$ROOT" && git rev-parse HEAD)" || fail "cannot read git HEAD"
note "HEAD = $head"
# The binary stamps HEAD, not the working tree; a dirty tree means the artifact
# may carry uncommitted source, so say so instead of implying a clean-source proof.
if [ -n "$(cd "$ROOT" && git status --porcelain)" ]; then
  note "note: the repo tree is dirty; the artifact stamps HEAD but may include uncommitted changes"
fi

cd "$DIR"
[ -f SHA256SUMS ] || fail "no SHA256SUMS in $DIR"

# 1. checksums
sha256sum -c SHA256SUMS >/dev/null || fail "sha256sum -c SHA256SUMS failed"
note "SHA256SUMS: PASS ($(wc -l < SHA256SUMS | tr -d ' ') artifact(s))"

deb="$(ls -1 openroom-desktop_*_"$DEB_ARCH".deb 2>/dev/null | head -1 || true)"
[ -n "$deb" ] || fail "no .deb (openroom-desktop_*_$DEB_ARCH.deb) in $DIR"
tbz="$(ls -1 openroom-desktop-*-linux-"$TAR_ARCH".tar.gz 2>/dev/null | head -1 || true)"
[ -n "$tbz" ] || fail "no portable tarball (openroom-desktop-*-linux-$TAR_ARCH.tar.gz) in $DIR"

# 2. control metadata
pkg="$(dpkg-deb -f "$deb" Package)"
ver="$(dpkg-deb -f "$deb" Version)"
arch="$(dpkg-deb -f "$deb" Architecture)"
depends="$(dpkg-deb -f "$deb" Depends 2>/dev/null || true)"
recommends="$(dpkg-deb -f "$deb" Recommends 2>/dev/null || true)"
[ "$pkg" = "openroom-desktop" ] || fail "control Package=$pkg (want openroom-desktop)"
[ -n "$ver" ] || fail "control Version empty"
[ "$arch" = "$DEB_ARCH" ] || fail "control Architecture=$arch (want $DEB_ARCH)"
case "$depends" in *libpipewire*|*libdbus*) fail "Depends hard-links a dlopen runtime: $depends" ;; esac
case "$recommends" in *libpipewire-0.3-0*) : ;; *) fail "Recommends lacks libpipewire-0.3-0: $recommends" ;; esac
case "$recommends" in *xdg-desktop-portal*) : ;; *) fail "Recommends lacks xdg-desktop-portal: $recommends" ;; esac
note "control: Package=$pkg Version=$ver Architecture=$arch"
note "  Depends:    $depends"
note "  Recommends: $recommends"

# 3. contents + ownership/permissions. Skip symlinks when testing the write bit:
#    `lrwxrwxrwx` has an 11-char mode field whose 9th char is not a file write bit.
deb_contents="$(dpkg-deb --contents "$deb")" || fail "dpkg-deb --contents failed"
for want in './usr/bin/openroom-desktop' './usr/share/applications/openroom-desktop.desktop' './usr/share/icons/hicolor/scalable/apps/openroom-desktop.svg'; do
  grep -qF -- " ${want}" <<<"$deb_contents" || fail "deb missing ${want}"
done
badperm="$(dpkg-deb -c "$deb" | awk 'substr($1,1,1)!="l" && substr($1,9,1)=="w" {print $6}')"
[ -z "$badperm" ] || fail "world-writable entries in deb: $badperm"
nonroot="$(dpkg-deb -c "$deb" | awk '$2!="root/root" {print $2" "$6}' | sort -u)"
[ -z "$nonroot" ] || fail "non-root-owned entries in deb: $nonroot"
note "deb contents/ownership/permissions: PASS"

# 4. extract .deb and .tar.gz, run the packaged binary
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
dpkg-deb -x "$deb" "$TMP/deb" || fail "dpkg-deb -x failed"
debbin="$TMP/deb/usr/bin/openroom-desktop"
mkdir -p "$TMP/tar"
tar -xzf "$tbz" -C "$TMP/tar" || fail "tar extraction failed"
tarbin="$(find "$TMP/tar" -type f -name openroom-desktop -perm -u+x -print -quit)"
[ -n "$tarbin" ] || fail "no executable openroom-desktop inside $tbz"

note "deb binary --version:"
check_version "$debbin" "$head"
note "tarball binary --version:"
check_version "$tarbin" "$head"

# 5. DT_NEEDED guard, Depends coverage, and rpaths on the packaged binary
readelf -d "$debbin" | sed -n 's/.*Shared library: \[\(.*\)\]/\1/p' > "$TMP/dtneeded"
note "DT_NEEDED: $(tr '\n' ' ' < "$TMP/dtneeded")"
check_dt_needed_guard "$TMP/dtneeded"
check_depends_covers_needed "$TMP/dtneeded" "$depends"

rpath="$(readelf -d "$debbin" | sed -n 's/.*\(RUNPATH\|RPATH\).*\[\(.*\)\]/\2/p')"
if [ -n "$rpath" ]; then
  # Allow-list, not a denylist: a system rpath is empty, or only /usr, /lib
  # (and /lib64) entries. Anything else is a baked-in non-system path.
  rp=()
  IFS=':' read -r -a rp <<<"$rpath"
  for e in "${rp[@]}"; do
    case "$e" in /usr/*|/lib|/lib/*|/lib64|/lib64/*) : ;; *) fail "non-system rpath entry: $e (in $rpath)" ;; esac
  done
  note "rpath: $rpath (system only)"
else
  note "rpath: none (system libs only)"
fi

# 6. desktop + icon + AppDir
check_desktop_file "$TMP/deb/usr/share/applications/openroom-desktop.desktop"
check_desktop_file "$DIR/openroom-desktop.AppDir/openroom-desktop.desktop"
svg="$DIR/openroom-desktop.AppDir/openroom-desktop.svg"
[ -f "$svg" ] || svg="$TMP/deb/usr/share/icons/hicolor/scalable/apps/openroom-desktop.svg"
python3 - "$svg" <<'PY' || fail "icon is not well-formed XML: $svg"
import sys, xml.etree.ElementTree as ET
ET.parse(sys.argv[1])
print("verify-linux-package: svg: PASS (" + sys.argv[1] + ")")
PY

[ -x "$DIR/openroom-desktop.AppDir/AppRun" ] || fail "AppDir/AppRun is not executable"
[ -x "$DIR/openroom-desktop.AppDir/usr/bin/openroom-desktop" ] || fail "AppDir/usr/bin/openroom-desktop missing/not executable"
note "AppDir layout: PASS"

echo "verify-linux-package: PASS ($DIR: $deb, $tbz, AppDir)"
exit 0
