//! Embeds the app icon and version details into the Windows executable. Other platforms take the
//! icon from their bundle (see `[package.metadata.packager]` in Cargo.toml) and the window icon.

fn main() {
    println!("cargo:rerun-if-changed=assets/icons/icon.ico");
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=crates");
    println!("cargo:rerun-if-changed=assets");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=Cargo.lock");
    println!("cargo:rerun-if-env-changed=KALEIDO_RELEASE_BUILD");
    if std::env::var("KALEIDO_RELEASE_BUILD").as_deref() != Ok("true") {
        let id = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_millis();
        println!("cargo:rustc-env=KALEIDO_BUILD_ID={id:x}");
    }
    // The release asset for this build is named after its target triple (see the release workflow).
    println!("cargo:rustc-env=KALEIDO_TARGET={}", std::env::var("TARGET").unwrap());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icons/icon.ico")
            .set("ProductName", "Kaleido")
            .set("FileDescription", "Kaleido Kubernetes IDE");
        res.compile().expect("embedding the Windows icon");
    }
}
