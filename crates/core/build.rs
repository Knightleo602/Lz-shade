//! Builds lzshade's ReShade add-on (`addon/`) with mingw-w64 so it can be
//! embedded in the binary.
//!
//! Without the cross-compiler lzshade still builds, just without the add-on,
//! and `lzshade install` says so. `LZSHADE_ADDON_CXX` picks another compiler.
//! The add-on gets lzshade's version as a Windows version resource, which
//! ReShade shows in its Add-ons tab, when mingw's `windres` (next to the
//! compiler) is there.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(lzshade_addon)");
    println!("cargo::rustc-check-cfg=cfg(lzshade_addon_version)");
    println!("cargo::rerun-if-env-changed=LZSHADE_ADDON_CXX");

    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let addon = manifest.join("../../addon");
    // What goes into the add-on, not its tests, so editing those doesn't
    // rebuild lzshade.
    for dir in ["src", "compat", "third_party"] {
        println!("cargo::rerun-if-changed={}", addon.join(dir).display());
    }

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
    let version = version_resource(&compiler, &out_dir);
    let mut command = Command::new(&compiler);
    command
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
        // ASLR and DEP, which newer binutils turn on anyway but older ones
        // don't, and no link timestamp, so the same source builds the same
        // add-on.
        .args([
            "-Wl,--dynamicbase,--nxcompat,--high-entropy-va",
            "-Wl,--no-insert-timestamp",
        ])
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
        .arg(addon.join("src/lzshade_addon.cpp"));
    if let Some(resource) = &version {
        command.arg(resource);
    }
    let status = command
        // Sockets for talking to lzshade; GDI for the progress window.
        .args(["-lws2_32", "-lgdi32", "-luser32"])
        .arg("-o")
        .arg(&out)
        .status()
        .unwrap_or_else(|err| panic!("running {}: {err}", compiler.display()));
    assert!(status.success(), "building the ReShade add-on failed");
    println!("cargo::rustc-cfg=lzshade_addon");
    if version.is_some() {
        println!("cargo::rustc-cfg=lzshade_addon_version");
    }
}

/// Compiles a version resource carrying lzshade's version, with the
/// `windres` that comes with the compiler. `None`, with a warning, when
/// there isn't one.
fn version_resource(compiler: &Path, out_dir: &Path) -> Option<PathBuf> {
    let name = compiler.file_name()?.to_str()?;
    let name = name.strip_suffix(".exe").unwrap_or(name);
    let windres_name = match name.strip_suffix("g++") {
        Some(prefix) => format!("{prefix}windres"),
        None => "windres".to_owned(),
    };
    // mingw-w64 builds for Windows name it plain windres, next to the compiler.
    let windres = compiler
        .parent()
        .and_then(|dir| {
            with_exe_suffix(&dir.join(&windres_name))
                .or_else(|| with_exe_suffix(&dir.join("windres")))
        })
        .or_else(|| find_program(&windres_name));
    let Some(windres) = windres else {
        println!(
            "cargo::warning=no {windres_name} found, so the ReShade add-on is built without a version"
        );
        return None;
    };

    let version = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    let mut numbers: Vec<u16> = version
        .split(['.', '-', '+'])
        .take(3)
        .map(|part| part.parse().unwrap_or(0))
        .collect();
    numbers.resize(4, 0);
    let numbers = numbers
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let rc = format!(
        r#"1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 0x2
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "lzshade"
      VALUE "FileDescription", "lzshade's ReShade add-on"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "lzshade"
      VALUE "OriginalFilename", "lzshade.addon64"
      VALUE "ProductName", "lzshade"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    );
    let rc_path = out_dir.join("version.rc");
    let object = out_dir.join("version.o");
    std::fs::write(&rc_path, rc).expect("writing version.rc");
    let built = Command::new(&windres)
        .arg("-i")
        .arg(&rc_path)
        .arg("-o")
        .arg(&object)
        .status()
        .is_ok_and(|status| status.success());
    if !built {
        println!(
            "cargo::warning={} couldn't build the add-on's version resource; building it without one",
            windres.display()
        );
        return None;
    }
    Some(object)
}

fn find_program(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.components().count() > 1 {
        return with_exe_suffix(path);
    }
    env::split_paths(&env::var_os("PATH")?).find_map(|dir| with_exe_suffix(&dir.join(name)))
}

/// `path` if it's a file, or else `path.exe` on Windows, where programs are
/// named that way.
fn with_exe_suffix(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    let suffix = env::consts::EXE_SUFFIX;
    if suffix.is_empty() {
        return None;
    }
    let mut with = path.as_os_str().to_owned();
    with.push(suffix);
    let with = PathBuf::from(with);
    with.is_file().then_some(with)
}
