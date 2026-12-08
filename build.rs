fn main() {
    println!("cargo:rerun-if-changed=assets/crafthost.ico");
    println!("cargo:rerun-if-changed=build.rs");

    #[cfg(windows)]
    {
        let version = std::env::var("CARGO_PKG_VERSION").expect("cargo package version");
        let description =
            std::env::var("CARGO_PKG_DESCRIPTION").expect("cargo package description");
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("assets/crafthost.ico");
        resource.set("ProductName", "Crafthost");
        resource.set("CompanyName", "Valekuriel");
        resource.set("FileDescription", &description);
        resource.set("OriginalFilename", "crafthost.exe");
        resource.set("InternalName", "crafthost");
        resource.set("LegalCopyright", "Valekuriel");
        resource.set("ProductVersion", &version);
        resource.set("FileVersion", &version);
        resource
            .compile()
            .expect("embed the Crafthost icon and version resource");
    }
}
