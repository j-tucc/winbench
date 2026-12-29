//! Puts winbench.manifest into the program for Windows.

fn main() {
    println!("cargo:rerun-if-changed=winbench.manifest");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        let folder = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_owned());
        println!("cargo:rustc-link-arg-bin=winbench=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bin=winbench=/MANIFESTINPUT:{folder}\\winbench.manifest");
    }
}
