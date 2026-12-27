fn main() {
    winresource::WindowsResource::new()
        .set_icon("logo.ico")
        .set("ProductName", "Lumen")
        .set("FileDescription", "Lumen")
        .set("OriginalFilename", "lumen.exe")
        .compile()
        .expect("icon");
    println!("cargo:rerun-if-changed=logo.ico");
    let manifest = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("app.manifest");
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
    println!("cargo:rerun-if-changed=app.manifest");
}
