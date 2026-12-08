//! Compile the AppKit presentation seam on macOS only, mirroring the daemon's
//! `launch_presence.m` build. Other targets build the pure-Rust carrier and an
//! `Unavailable` surface.
use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/native_surface.m");
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let object = out.join("native_surface.o");
    let arch = match env::var("CARGO_CFG_TARGET_ARCH")
        .expect("target arch")
        .as_str()
    {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        _ => panic!("unsupported macOS mirror surface architecture"),
    };
    let compiled = Command::new("/usr/bin/xcrun")
        .args([
            "--sdk",
            "macosx",
            "clang",
            "-arch",
            arch,
            "-fobjc-arc",
            "-Wall",
            "-Werror",
            "-c",
            "src/native_surface.m",
            "-o",
        ])
        .arg(&object)
        .status()
        .expect("run xcrun clang");
    assert!(compiled.success(), "native_surface.m failed to compile");
    let archived = Command::new("/usr/bin/ar")
        .arg("rcs")
        .arg(out.join("libmgo_mirror_surface.a"))
        .arg(&object)
        .status()
        .expect("run ar");
    assert!(archived.success(), "native_surface archive failed");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=mgo_mirror_surface");
    println!("cargo:rustc-link-lib=framework=AppKit");
    println!("cargo:rustc-link-lib=framework=Foundation");
    println!("cargo:rustc-link-lib=objc");
}
