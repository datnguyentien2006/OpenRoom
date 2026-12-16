# Linux packaging

`scripts/package-linux.sh` builds the Linux distribution artifacts for the
desktop client. It runs on Linux only (it shells out to `dpkg-deb`, `readelf` and
`tar`), makes no network requests and needs no `sudo`.

## What it produces

Everything lands in `target/linux-pkg` (gitignored) unless `--out-dir DIR` says
otherwise. With version `0.1.0` on an x86_64 host, for example:

| Artifact | Name | Notes |
| --- | --- | --- |
| Debian package | `openroom-desktop_0.1.0_amd64.deb` | binary in `/usr/bin`, launcher in `/usr/share/applications`, icon in the hicolor scalable theme |
| Portable tarball | `openroom-desktop-0.1.0-linux-x86_64.tar.gz` | self-contained, unpacks under a single top-level directory |
| AppDir | `openroom-desktop.AppDir/` | `AppRun` at the root, the binary under `usr/bin` |
| AppImage | `openroom-desktop-0.1.0-x86_64.AppImage` | only with `--appimage`, and only when `appimagetool` is on `PATH` |
| Checksums | `SHA256SUMS` | the hashes of the file artifacts above; the AppDir is a directory, so it is not listed |

The version comes from `[workspace.package]` in `Cargo.toml`; the architecture
comes from `uname -m` (`x86_64` becomes an `amd64` deb and an `x86_64` tarball,
`aarch64` becomes `arm64` and `aarch64`). The packaging assets themselves live in
`packaging/linux`: the `.desktop` entry, the SVG icon, `AppRun` and this package's
`README-linux.txt`.

Usage:

```sh
bash scripts/package-linux.sh [--out-dir DIR] [--skip-build] [--appimage]
```

`--skip-build` reuses a release binary already under `<out-dir>/build`. Without
it, the script builds `openroom-desktop` in release mode with the Linux media
backends enabled.

## Verifying a built package

`scripts/verify-linux-package.sh` validates a directory of built artifacts and
exits non-zero if anything is missing or inconsistent:

```sh
bash scripts/verify-linux-package.sh --dir target/linux-pkg
```

## Reproducible output

`package-linux.sh` pins `SOURCE_DATE_EPOCH` to the HEAD commit time (a
caller-set value wins), which fixes the mtimes `dpkg-deb` writes; the tarball
separately pins its members to epoch 0 and `gzip -n` drops the gzip timestamp.
Two runs over the same binary then produce byte-identical artifacts: the same
`SHA256SUMS` and the same file sizes. Without the pin, `dpkg-deb` embeds the
build time and each run hashes differently. This is reproducible on one machine
and one toolchain; cross-machine reproduction is not claimed.

A dirty working tree prints a warning: the binary stamps `git rev-parse HEAD`,
not the working tree, so build the package from a clean commit when the stamped
SHA is meant to identify the exact source.

## Runtime dependencies

The client's hard dependencies are read off the built ELF: the script derives the
`.deb` `Depends:` from `readelf -d` `DT_NEEDED`, so the control file stays
truthful, and the media backends' optional services never appear there.

Two runtime pieces are optional and reached through `dlopen`, so the app starts
without them and degrades gracefully:

- `libpipewire-0.3-0` - the PipeWire camera, the system-audio loopback and the
  XDG-portal screen share.
- `xdg-desktop-portal` - screen share on Wayland.

The `.deb` lists both as `Recommends:`; a tarball or AppDir install does not pull
them in, and you install them yourself if you want those features.

## UNVERIFIED

Installing via `apt install` and the Wayland/GNOME launcher integration
(application menu, icon and `StartupWMClass` grouping) have **not** been
exercised on a native Ubuntu/Debian desktop in this WSL2 venue. Treat them as
unverified until they are tested there.
