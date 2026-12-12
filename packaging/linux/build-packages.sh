#!/usr/bin/env bash
set -euo pipefail

ROOT=$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -n 1)
BINARY="$ROOT/target/release/crafthost"
ICON="$ROOT/assets/crafthost-256.png"
DESKTOP="$ROOT/packaging/linux/crafthost.desktop"
DIST="$ROOT/dist"
BUILD="$ROOT/build/linux-packages"
APPDIR="$BUILD/Crafthost.AppDir"

if [ -z "$VERSION" ]; then
    echo "Could not read the package version from Cargo.toml." >&2
    exit 1
fi
if [ ! -x "$BINARY" ]; then
    echo "Build the release binary first: cargo build --release" >&2
    exit 1
fi

rm -rf "$DIST" "$BUILD"
mkdir -p "$DIST" "$BUILD"

# Debian and Ubuntu.
DEBROOT="$BUILD/deb"
install -Dm755 "$BINARY" "$DEBROOT/usr/bin/crafthost"
install -Dm644 "$DESKTOP" "$DEBROOT/usr/share/applications/crafthost.desktop"
install -Dm644 "$ICON" "$DEBROOT/usr/share/icons/hicolor/256x256/apps/crafthost.png"
mkdir -p "$DEBROOT/DEBIAN"
cat > "$DEBROOT/DEBIAN/control" <<EOF
Package: crafthost
Version: $VERSION
Section: games
Priority: optional
Architecture: amd64
Maintainer: Valekuriel
Depends: libc6, libgcc-s1, libx11-6, libx11-xcb1, libxcb1, libxcb-render0, libxcb-shape0, libxcb-xfixes0, libxcb-randr0, libxcb-xkb1, libxkbcommon0, libxkbcommon-x11-0, libxrandr2, libxi6, libxcursor1, libxinerama1, libwayland-client0, libwayland-cursor0, libwayland-egl1, libegl1, libgl1, libvulkan1
Description: Native desktop Minecraft server manager
 Crafthost creates, runs and manages Minecraft servers on this computer.
 It includes a live console, backups, Java management and a terminal UI.
EOF
dpkg-deb --build --root-owner-group "$DEBROOT" "$DIST/crafthost_${VERSION}_amd64.deb"

# Fedora and openSUSE. rpmbuild adds the shared-library requirements itself.
RPMTOP="$BUILD/rpm"
mkdir -p "$RPMTOP/SPECS" "$RPMTOP/BUILD" "$RPMTOP/BUILDROOT" "$RPMTOP/RPMS" "$RPMTOP/SRPMS"
cat > "$RPMTOP/SPECS/crafthost.spec" <<EOF
%global debug_package %{nil}
Name: crafthost
Version: $VERSION
Release: 1
Summary: Native desktop Minecraft server manager
License: Proprietary
URL: https://github.com/Valekuriel/crafthost
BuildArch: x86_64
AutoReqProv: yes

%description
Crafthost creates, runs and manages Minecraft servers on this computer.
It includes a live console, backups, Java management and a terminal UI.

%install
rm -rf %{buildroot}
install -Dm755 "$BINARY" %{buildroot}/usr/bin/crafthost
install -Dm644 "$DESKTOP" %{buildroot}/usr/share/applications/crafthost.desktop
install -Dm644 "$ICON" %{buildroot}/usr/share/icons/hicolor/256x256/apps/crafthost.png

%files
/usr/bin/crafthost
/usr/share/applications/crafthost.desktop
/usr/share/icons/hicolor/256x256/apps/crafthost.png
EOF
rpmbuild -bb --define "_topdir $RPMTOP" "$RPMTOP/SPECS/crafthost.spec"
cp "$RPMTOP/RPMS/x86_64/crafthost-${VERSION}-1.x86_64.rpm" \
    "$DIST/crafthost-${VERSION}-1.x86_64.rpm"

# Portable AppImage. AppRun installs the menu entry and icon on first run.
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" \
    "$APPDIR/usr/share/icons/hicolor/256x256/apps"
install -m755 "$BINARY" "$APPDIR/usr/bin/crafthost"
install -m644 "$ICON" "$APPDIR/crafthost.png"
install -m644 "$ICON" "$APPDIR/usr/share/icons/hicolor/256x256/apps/crafthost.png"
install -m644 "$DESKTOP" "$APPDIR/crafthost.desktop"
install -m644 "$DESKTOP" "$APPDIR/usr/share/applications/crafthost.desktop"
install -m755 "$ROOT/packaging/linux/AppRun" "$APPDIR/AppRun"
ln -s crafthost.png "$APPDIR/.DirIcon"

APPIMAGETOOL="${APPIMAGETOOL:-$BUILD/appimagetool-x86_64.AppImage}"
if [ ! -x "$APPIMAGETOOL" ]; then
    curl --fail --location --retry 3 --retry-delay 5 \
        --output "$APPIMAGETOOL" \
        https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
    chmod +x "$APPIMAGETOOL"
fi
APPIMAGE_EXTRACT_AND_RUN=1 ARCH=x86_64 "$APPIMAGETOOL" --no-appstream \
    "$APPDIR" "$DIST/Crafthost-${VERSION}-x86_64.AppImage"

# The release folder is exactly the three packages.
EXPECTED=(
    "crafthost_${VERSION}_amd64.deb"
    "crafthost-${VERSION}-1.x86_64.rpm"
    "Crafthost-${VERSION}-x86_64.AppImage"
)
for file in "${EXPECTED[@]}"; do
    test -f "$DIST/$file" || {
        echo "Missing package: $file" >&2
        exit 1
    }
done
COUNT=$(find "$DIST" -maxdepth 1 -type f | wc -l | tr -d ' ')
if [ "$COUNT" -ne 3 ]; then
    echo "The release folder must contain exactly 3 files, found $COUNT." >&2
    exit 1
fi
sha256sum "$DIST"/*
