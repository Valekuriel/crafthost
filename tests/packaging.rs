//! The Linux packages must ship the icon under the shared theme, name it in the
//! desktop entry, and refresh the caches that the dock reads.
//!
//! These checks read the real packaging files, so a package change that drops a
//! size or an icon name fails here before a release is built.

use std::fs;
use std::path::{Path, PathBuf};

const ICON_SIZES: [u32; 6] = [16, 32, 48, 64, 128, 256];

fn project(path: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path))
        .unwrap_or_else(|error| panic!("{path}: {error}"))
}

#[test]
fn android_and_panel_version_metadata_use_the_cargo_version() {
    let version = env!("CARGO_PKG_VERSION");
    let cargo = project("Cargo.toml");
    assert!(
        cargo.contains(&format!("version = \"{version}\"")),
        "Cargo.toml must declare the running version once"
    );

    // The Android crate inherits the workspace version instead of keeping a
    // second copy.
    let native = project("android/native/Cargo.toml");
    assert!(native.contains("version.workspace = true"), "{native}");

    // Gradle reads the same root Cargo.toml and derives the versionCode.
    let gradle = project("android/app/build.gradle.kts");
    assert!(gradle.contains("File(rootProject.projectDir, \"../Cargo.toml\")"));
    assert!(gradle.contains("versionName = cargoVersion"), "{gradle}");
    assert!(
        gradle.contains("versionCode = androidVersionCode"),
        "{gradle}"
    );
    assert!(
        gradle
            .contains("val versionBase = versionMinor * 1000 + versionMajor * 100 + versionPatch"),
        "Gradle must keep the shared version base for Android version codes"
    );
    assert!(
        gradle.contains("versionBase * 100 + betaNumber"),
        "beta builds must use the beta rank in their Android version code"
    );
    assert!(
        gradle.contains("versionBase * 100 + 90 + buildCounter"),
        "stable builds must stay ahead of every beta of the same version"
    );

    // The panel binary prints the shared Rust constant too.
    let panel = project("src/bin/crafthost-panel.rs");
    assert!(panel.contains("crafthost::version::VERSION"), "{panel}");
    assert!(!panel.contains("CARGO_PKG_VERSION"), "{panel}");
}

#[test]
fn every_icon_size_has_a_square_png() {
    for size in ICON_SIZES {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!("assets/crafthost-{size}.png"));
        let bytes = fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        assert_eq!(
            &bytes[..8],
            b"\x89PNG\r\n\x1a\n",
            "{} is not a PNG",
            path.display()
        );
        let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
        let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
        assert_eq!(
            (width, height),
            (size, size),
            "{} has the wrong size",
            path.display()
        );
    }
}

#[test]
fn the_packages_install_every_icon_size_in_the_shared_theme() {
    let script = project("packaging/linux/build-packages.sh");
    assert!(
        script.contains("ICON_SIZES=\"16 32 48 64 128 256\""),
        "the package build must name every size"
    );
    let themed = script
        .matches("hicolor/${size}x${size}/apps/crafthost.png")
        .count();
    // The deb install, the rpm install, the rpm %files list and the AppImage.
    assert!(
        themed >= 4,
        "only {themed} icon install or list lines use the theme path"
    );
    assert!(
        script.contains("assets/crafthost-$size.png"),
        "each size must come from its own PNG"
    );
}

#[test]
fn the_deb_and_rpm_refresh_the_icon_and_desktop_caches() {
    let script = project("packaging/linux/build-packages.sh");
    assert!(
        script.contains("DEBIAN/postinst"),
        "the deb needs a postinst"
    );
    assert!(script.contains("DEBIAN/postrm"), "the deb needs a postrm");
    assert!(script.contains("%post\n"), "the rpm needs a post scriptlet");
    assert!(
        script.contains("%postun\n"),
        "the rpm needs a postun scriptlet"
    );
    let refreshes = script.matches("gtk-update-icon-cache").count();
    assert!(
        refreshes >= 4,
        "only {refreshes} icon cache refreshes exist"
    );
    assert!(script.contains("update-desktop-database"));
    assert!(
        script.contains("dpkg-deb --build"),
        "the deb must still be built after the new control files"
    );
}

#[test]
fn the_rpm_lists_the_icons_it_installs() {
    let script = project("packaging/linux/build-packages.sh");
    let files = script
        .split("%files")
        .nth(1)
        .expect("the rpm spec must have a %files section");
    assert!(
        files.contains("hicolor/${size}x${size}/apps/crafthost.png"),
        "every installed icon must be listed: {files}"
    );
    assert!(files.contains("/usr/share/applications/crafthost.desktop"));
}

#[test]
fn the_desktop_entry_matches_the_window_app_id() {
    let desktop = project("packaging/linux/crafthost.desktop");
    let app_id = crafthost::window::APP_ID;
    assert_eq!(app_id, "crafthost");
    assert!(desktop.contains(&format!("Icon={app_id}\n")), "{desktop}");
    assert!(
        desktop.contains(&format!("StartupWMClass={app_id}\n")),
        "{desktop}"
    );
    assert!(desktop.contains("Exec=crafthost\n"), "{desktop}");
    assert!(desktop.contains("Terminal=false\n"), "{desktop}");
    assert!(desktop.contains("StartupNotify=true\n"), "{desktop}");
}

#[test]
fn the_appimage_keeps_the_matching_names_and_installs_every_size() {
    let script = project("packaging/linux/build-packages.sh");
    let apprun = project("packaging/linux/AppRun");
    assert!(script.contains("$APPDIR/crafthost.desktop"));
    assert!(script.contains("$APPDIR/crafthost.png"));
    assert!(script.contains("ln -s crafthost.png"));
    // The AppImage root names must match the Icon= value, not the file name.
    assert!(apprun.contains("Icon=crafthost"));
    assert!(apprun.contains("StartupWMClass=crafthost"));
    assert!(apprun.contains("for size in 16 32 48 64 128 256"));
    assert!(apprun.contains("icons/hicolor/${size}x${size}/apps"));
    assert!(apprun.contains("exec \"$HERE/usr/bin/crafthost\" \"$@\""));
}
