#[cfg(windows)]
fn main() {
    println!("cargo:rerun-if-changed=assets/crafthost.ico");
    println!("cargo:rerun-if-changed=build.rs");

    // build.rs runs on the host. Cross builds (for example the Android APK on
    // Windows) must not try to embed a Windows resource into a non-Windows
    // target. On non-Windows hosts the winresource crate is not a build
    // dependency at all, so the Windows code is compiled only on Windows.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let version = std::env::var("CARGO_PKG_VERSION").expect("cargo package version");
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/crafthost.ico");
        // Windows Firewall and Explorer show ProductName and FileDescription.
        // Keep both the brand, not the package tagline, so the prompt says
        // Crafthost and not "Native desktop manager for Minecraft servers".
        resource.set("ProductName", "Crafthost");
        resource.set("CompanyName", "Valekuriel");
        resource.set("FileDescription", "Crafthost");
        resource.set("OriginalFilename", "crafthost.exe");
        resource.set("InternalName", "crafthost");
        resource.set("LegalCopyright", "Copyright (c) 2026 Valekuriel");
        resource.set("ProductVersion", &version);
        resource.set("FileVersion", &version);
        resource
            .compile()
            .expect("embed the Crafthost icon and version resource");
    }
}

#[cfg(not(windows))]
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
}
