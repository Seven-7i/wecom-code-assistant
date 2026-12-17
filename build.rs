fn main() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("windows.manifest");
    let resource =
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("assistant.rc");
    let version = [
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
        "0",
    ]
    .join(",");
    std::fs::write(
        &resource,
        include_str!("assets/assistant.rc")
            .replace("APP_VERSION_PARTS", &version)
            .replace("APP_VERSION_TEXT", env!("CARGO_PKG_VERSION")),
    )
    .expect("failed to generate Windows version resources");
    println!("cargo:rerun-if-changed=windows.manifest");
    println!("cargo:rerun-if-changed=assets/assistant.rc");
    println!("cargo:rerun-if-changed=assets/assistant.ico");
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    embed_resource::compile(&resource, embed_resource::ParamsIncludeDirs(["assets"]))
        .manifest_required()
        .expect("failed to embed Windows application resources");
}
