// Gives whatgrew.exe its icon on Windows. MSVC builds use embed-resource (rc.exe). GNU builds
// call windres directly from inside OUT_DIR with relative names, because windres breaks on
// paths that contain spaces.
use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=assets/whatgrew.rc");
    println!("cargo:rerun-if-changed=assets/whatgrew.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        if let Err(e) = embed_resource::compile("assets/whatgrew.rc", embed_resource::NONE).manifest_optional() {
            println!("cargo:warning=no icon embedded: {e}");
        }
        return;
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    for f in ["whatgrew.rc", "whatgrew.ico"] {
        fs::copy(PathBuf::from("assets").join(f), out.join(f)).unwrap();
    }
    let ok = Command::new(env::var("WINDRES").unwrap_or_else(|_| "windres".into()))
        .current_dir(&out)
        .args(["whatgrew.rc", "-O", "coff", "-o", "icon.o"])
        .status()
        .is_ok_and(|s| s.success());
    if ok {
        println!("cargo:rustc-link-arg-bins={}", out.join("icon.o").display());
    } else {
        println!("cargo:warning=windres not found or failed; whatgrew.exe gets no icon");
    }
}
