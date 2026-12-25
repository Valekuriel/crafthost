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
# One app icon in every size the desktop asks for. A dock at 2x scaling picks
# 64 or 128, not the scaled 256 bitmap.
ICON_SIZES="16 32 48 64 128 256"

if [ -z "$VERSION" ]; then
    echo "Could not read the package version from Cargo.toml." >&2
    exit 1
fi
if [ ! -x "$BINARY" ]; then
    echo "Build the release binary first: cargo build --release" >&2
    exit 1
fi

for size in $ICON_SIZES; do
    if [ ! -f "$ROOT/assets/crafthost-$size.png" ]; then
        echo "Missing icon source: assets/crafthost-$size.png" >&2
        exit 1
    fi
done

rm -rf "$DIST" "$BUILD"
mkdir -p "$DIST" "$BUILD"

# Debian and Ubuntu. Debian reads a hyphen as the start of the package
# revision, so 0.4.8-beta.1 would sort above the stable 0.4.8 package and a
# stable release would look like a downgrade. A tilde (0.4.8~beta.1) sorts
# below its stable release and still puts beta.2 above beta.1. The published
# file name keeps the full version with the hyphen.
DEB_VERSION="${VERSION/-beta./~beta.}"
DEBROOT="$BUILD/deb"
install -Dm755 "$BINARY" "$DEBROOT/usr/bin/crafthost"
install -Dm644 "$DESKTOP" "$DEBROOT/usr/share/applications/crafthost.desktop"
for size in $ICON_SIZES; do
    install -Dm644 "$ROOT/assets/crafthost-$size.png" \
        "$DEBROOT/usr/share/icons/hicolor/${size}x${size}/apps/crafthost.png"
done
mkdir -p "$DEBROOT/DEBIAN"
cat > "$DEBROOT/DEBIAN/control" <<EOF
Package: crafthost
Version: $DEB_VERSION
Section: games
Priority: optional
Architecture: amd64
Maintainer: Valekuriel
Depends: libc6, libgcc-s1, libx11-6, libx11-xcb1, libxcb1, libxcb-render0, libxcb-shape0, libxcb-xfixes0, libxcb-randr0, libxcb-xkb1, libxkbcommon0, libxkbcommon-x11-0, libxrandr2, libxi6, libxcursor1, libxinerama1, libwayland-client0, libwayland-cursor0, libwayland-egl1, libegl1, libgl1, libvulkan1
Recommends: hicolor-icon-theme
Description: Native desktop Minecraft server manager
 Crafthost creates, runs and manages Minecraft servers on this computer.
 It includes a live console, backups, Java management and a terminal UI.
EOF
# dpkg-deb does not run these by itself. Without the cache refresh a dock can
# keep the old placeholder until the user logs out.
cat > "$DEBROOT/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = "configure" ]; then
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor >/dev/null 2>&1 || true
    fi
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database -q /usr/share/applications >/dev/null 2>&1 || true
    fi
fi
exit 0
EOF
cat > "$DEBROOT/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor >/dev/null 2>&1 || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database -q /usr/share/applications >/dev/null 2>&1 || true
fi
exit 0
EOF
chmod 755 "$DEBROOT/DEBIAN/postinst" "$DEBROOT/DEBIAN/postrm"
dpkg-deb --build --root-owner-group "$DEBROOT" "$DIST/crafthost_${VERSION}_amd64.deb"

# Fedora and openSUSE. rpmbuild adds the shared-library requirements itself.
# RPM does not allow a hyphen in Version. A beta like 0.4.8-beta.1 becomes
# Version 0.4.8 and Release 0.beta.1.1, which rpm orders below the stable
# 0.4.8-1 package. The published file keeps the full version name.
RPM_VERSION="${VERSION%%-*}"
if [ "$RPM_VERSION" != "$VERSION" ]; then
    RPM_RELEASE="0.${VERSION#*-}.1"
else
    RPM_RELEASE="1"
fi
RPMTOP="$BUILD/rpm"
mkdir -p "$RPMTOP/SPECS" "$RPMTOP/BUILD" "$RPMTOP/BUILDROOT" "$RPMTOP/RPMS" "$RPMTOP/SRPMS"
cat > "$RPMTOP/SPECS/crafthost.spec" <<EOF
%global debug_package %{nil}
Name: crafthost
Version: $RPM_VERSION
Release: $RPM_RELEASE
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
EOF
for size in $ICON_SIZES; do
    cat >> "$RPMTOP/SPECS/crafthost.spec" <<EOF
install -Dm644 "$ROOT/assets/crafthost-$size.png" %{buildroot}/usr/share/icons/hicolor/${size}x${size}/apps/crafthost.png
EOF
done
cat >> "$RPMTOP/SPECS/crafthost.spec" <<'EOF'

%post
/usr/bin/gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor >/dev/null 2>&1 || :
/usr/bin/update-desktop-database -q /usr/share/applications >/dev/null 2>&1 || :

%postun
/usr/bin/gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor >/dev/null 2>&1 || :

%files
/usr/bin/crafthost
/usr/share/applications/crafthost.desktop
EOF
for size in $ICON_SIZES; do
    echo "/usr/share/icons/hicolor/${size}x${size}/apps/crafthost.png" \
        >> "$RPMTOP/SPECS/crafthost.spec"
done
rpmbuild -bb --define "_topdir $RPMTOP" "$RPMTOP/SPECS/crafthost.spec"
cp "$RPMTOP/RPMS/x86_64/crafthost-${RPM_VERSION}-${RPM_RELEASE}.x86_64.rpm" \
    "$DIST/crafthost-${VERSION}-1.x86_64.rpm"

# Portable AppImage. AppRun installs the menu entry and every icon size on the
# first run. The root desktop file and icon must keep the name "crafthost".
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications"
install -m755 "$BINARY" "$APPDIR/usr/bin/crafthost"
for size in $ICON_SIZES; do
    install -Dm644 "$ROOT/assets/crafthost-$size.png" \
        "$APPDIR/usr/share/icons/hicolor/${size}x${size}/apps/crafthost.png"
done
install -m644 "$ICON" "$APPDIR/crafthost.png"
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
