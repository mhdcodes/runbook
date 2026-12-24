#!/usr/bin/env bash
# Builds dist/runbook-amd64.deb and dist/runbook-x86_64.AppImage, and the latest-linux.yml the
# AppImage's update check reads.
#
#   scripts/package.sh [version]     the version is Cargo.toml's unless given
#
# Needs dpkg-deb, mksquashfs and, for the AppImage, its runtime: the file `runtime-x86_64` from
# https://github.com/AppImage/type2-runtime/releases, named by APPIMAGE_RUNTIME. Without that
# only the .deb is built.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"
# shellcheck source=../env.sh
source ./env.sh

version="${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}"
RUNBOOK_VERSION="$version" cargo build --release --locked

dist="$root/dist"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
chmod 755 "$work"
mkdir -p "$dist"
rm -f "$dist/runbook-amd64.deb" "$dist/runbook-x86_64.AppImage" "$dist/latest-linux.yml"

# What both have: the app, its entry in the launcher, and its icon.
install_files() {
  install -Dm755 target/release/runbook "$1/usr/bin/runbook"
  install -Dm644 packaging/codes.mhd.runbook.desktop "$1/usr/share/applications/codes.mhd.runbook.desktop"
  install -Dm644 packaging/icon.png "$1/usr/share/icons/hicolor/512x512/apps/codes.mhd.runbook.png"
  install -Dm644 packaging/icon.svg "$1/usr/share/icons/hicolor/scalable/apps/codes.mhd.runbook.svg"
}

# The oldest C library it runs with: the build machine's symbols decide.
glibc="$(objdump -T target/release/runbook | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1)"

deb="$work/deb"
install_files "$deb"
install -Dm644 LICENSE "$deb/usr/share/doc/runbook/copyright"
mkdir -p "$deb/DEBIAN"
cat > "$deb/DEBIAN/control" <<CONTROL
Package: runbook
Version: $version
Section: devel
Priority: optional
Architecture: amd64
Maintainer: MHD
Installed-Size: $(du -ks "$deb/usr" | cut -f1)
Depends: libc6 (>= ${glibc#GLIBC_}), libgcc-s1, libxcb1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libfontconfig1, libvulkan1 | libegl1, xdg-utils
Recommends: mesa-vulkan-drivers, xdg-desktop-portal
Homepage: https://runbook.mhd.codes
Description: Markdown notes with shell cells you can run
 Markdown notes with shell cells you can run, one bash session per runbook.
CONTROL
dpkg-deb --root-owner-group -Zxz --build "$deb" "$dist/runbook-amd64.deb"

runtime="${APPIMAGE_RUNTIME:-}"
if [ -z "$runtime" ]; then
  echo "APPIMAGE_RUNTIME isn't set: no AppImage built." >&2
  exit 0
fi

app="$work/AppDir"
install_files "$app"
cp "$app/usr/share/applications/codes.mhd.runbook.desktop" "$app/usr/share/icons/hicolor/512x512/apps/codes.mhd.runbook.png" "$app/"
ln -s codes.mhd.runbook.png "$app/.DirIcon"
ln -s usr/bin/runbook "$app/AppRun"
# Few systems lack these, but the app can't start without them.
for library in libxkbcommon.so.0 libxkbcommon-x11.so.0 libxcb-xkb.so.1; do
  path="$(ldd target/release/runbook | awk -v name="$library" '$1 == name { print $3 }')"
  if [ -n "$path" ]; then install -Dm644 "$path" "$app/usr/lib/$library"; fi
done
mksquashfs "$app" "$work/app.squashfs" -root-owned -noappend -comp zstd -quiet -no-progress
appimage="$dist/runbook-x86_64.AppImage"
cat "$runtime" "$work/app.squashfs" > "$appimage"
chmod 755 "$appimage"

cat > "$dist/latest-linux.yml" <<RELEASE
version: $version
path: runbook-x86_64.AppImage
sha512: $(openssl dgst -sha512 -binary "$appimage" | base64 -w0)
releaseDate: '$(date -u +%Y-%m-%dT%H:%M:%S.000Z)'
RELEASE
echo "Built $version in $dist"
