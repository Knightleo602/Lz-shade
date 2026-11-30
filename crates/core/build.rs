//! Builds lzshade's ReShade add-on (`addon/`) with mingw-w64 so it can be
//! embedded in the binary.
//!
//! Without the cross-compiler lzshade still builds, just without the add-on,
//! and `lzshade install` says so. `LZSHADE_ADDON_CXX` picks another compiler.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(lzshade_addon)");
    println!("cargo::rerun-if-env-changed=LZSHADE_ADDON_CXX");

    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let addon = manifest.join("../../addon");
    println!("cargo::rerun-if-changed={}", addon.display());

    let cxx = env::var("LZSHADE_ADDON_CXX").unwrap_or_else(|_| "x86_64-w64-mingw32-g++".into());
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let Some(compiler) = find_program(&cxx) else {
        // A path that never exists makes Cargo run this again on every
        // build, so installing the compiler later is picked up. (Watching
        // the compiler's own path doesn't work: packages install it with
        // an old timestamp, which Cargo takes as unchanged.)
        println!(
            "cargo::rerun-if-changed={}",
            out_dir.join("waiting-for-compiler").display()
        );
        return;
    };
    println!("cargo::rerun-if-changed={}", compiler.display());

    let out = out_dir.join("lzshade.addon64");
    let status = Command::new(&compiler)
        .args(["-std=c++20", "-O2", "-Wall", "-shared", "-s"])
        // Each function and variable in its own section, so the linker can
        // drop whatever nothing uses, from the add-on and the static runtime.
        .args([
            "-ffunction-sections",
            "-fdata-sections",
            "-Wl,--gc-sections",
        ])
        // ReShade's headers use MSVC's novtable, which g++ doesn't know.
        .arg("-Wno-attributes")
        // No mingw runtime DLLs to ship next to the game.
        .args(["-static", "-static-libgcc", "-static-libstdc++"])
        .args([
            "-DNOMINMAX",
            "-DWIN32_LEAN_AND_MEAN",
            "-DUNICODE",
            "-D_UNICODE",
        ])
        .arg("-I")
        .arg(addon.join("compat"))
        .arg("-I")
        .arg(addon.join("third_party/reshade"))
        .arg("-I")
        .arg(addon.join("third_party/imgui"))
        .arg(addon.join("src/lzshade_addon.cpp"))
        // Sockets for talking to lzshade; GDI for the progress window.
        .args(["-lws2_32", "-lgdi32", "-luser32"])
        .arg("-o")
        .arg(&out)
        .status()
        .unwrap_or_else(|err| panic!("running {}: {err}", compiler.display()));
    assert!(status.success(), "building the ReShade add-on failed");
    println!("cargo::rustc-cfg=lzshade_addon");
}

fn find_program(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.components().count() > 1 {
        return path.is_file().then(|| path.to_path_buf());
    }
    env::split_paths(&env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}
