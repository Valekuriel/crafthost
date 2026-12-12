fn main() {
    println!("cargo:rerun-if-changed=assets/crafthost.ico");
    println!("cargo:rerun-if-changed=build.rs");

    #[cfg(windows)]
    {
        let version = std::env::var("CARGO_PKG_VERSION").expect("cargo package version");
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/crafthost.ico");
        // Windows Firewall and Explorer show ProductName and FileDescription.
        // Keep both the brand, not the package tagline, so the prompt says
        // Crafthost and not "Native desktop manager for Minecraft servers".
        resource.set("ProductName", "Crafthost");
        resource.set("CompanyName", "LittleNightmareServices");
        resource.set("FileDescription", "Crafthost");
        resource.set("OriginalFilename", "crafthost.exe");
        resource.set("InternalName", "crafthost");
        resource.set(
            "LegalCopyright",
            "Copyright (c) 2026 LittleNightmareServices",
        );
        resource.set("ProductVersion", &version);
        resource.set("FileVersion", &version);
        resource
            .compile()
            .expect("embed the Crafthost icon and version resource");
    }
}
