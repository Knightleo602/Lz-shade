//! Builds lzshade's ReShade add-on (`addon/`) with mingw-w64 so it can be
//! embedded in the binary: `lzshade.addon64` for 64-bit games and
//! `lzshade.addon32` for 32-bit ones, each with its own cross-compiler.
//!
//! Without a compiler lzshade still builds, just without that add-on, and
//! `lzshade install` says so. `LZSHADE_ADDON_CXX` and `LZSHADE_ADDON32_CXX`
//! pick other compilers. The add-on gets lzshade's version as a Windows
//! version resource, which ReShade shows in its Add-ons tab, when mingw's
//! `windres` (next to the compiler) is there.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One build of the add-on.
struct Addon {
    file: &'static str,
    /// The variable that picks another compiler, and the default one.
    compiler_var: &'static str,
    default_compiler: &'static str,
    /// Set for lzshade's code when this add-on is built, and when it has a
    /// version resource.
    cfg: &'static str,
    version_cfg: &'static str,
    /// Whether lzshade needs this one: the 64-bit add-on is the one every
    /// build is expected to have; the 32-bit one is extra (Windows' mingw-w64
    /// is often 64-bit only).
    required: bool,
    is_64_bit: bool,
}

const ADDONS: [Addon; 2] = [
    Addon {
        file: "lzshade.addon64",
        compiler_var: "LZSHADE_ADDON_CXX",
        default_compiler: "x86_64-w64-mingw32-g++",
        cfg: "lzshade_addon",
        version_cfg: "lzshade_addon_version",
        required: true,
        is_64_bit: true,
    },
    Addon {
        file: "lzshade.addon32",
        compiler_var: "LZSHADE_ADDON32_CXX",
        default_compiler: "i686-w64-mingw32-g++",
        cfg: "lzshade_addon32",
        version_cfg: "lzshade_addon32_version",
        required: false,
        is_64_bit: false,
    },
];

fn main() {
    for addon in &ADDONS {
        println!("cargo::rustc-check-cfg=cfg({})", addon.cfg);
        println!("cargo::rustc-check-cfg=cfg({})", addon.version_cfg);
        println!("cargo::rerun-if-env-changed={}", addon.compiler_var);
    }

    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let source = manifest.join("../../addon");
    // What goes into the add-on, not its tests, so editing those doesn't
    // rebuild lzshade.
    for dir in ["src", "compat", "third_party"] {
        println!("cargo::rerun-if-changed={}", source.join(dir).display());
    }
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    for addon in &ADDONS {
        build(addon, &source, &out_dir);
    }
}

fn build(addon: &Addon, source: &Path, out_dir: &Path) {
    let cxx = env::var(addon.compiler_var).unwrap_or_else(|_| addon.default_compiler.into());
    let Some(compiler) = find_program(&cxx) else {
        wait_for_compiler(addon, &cxx, out_dir);
        return;
    };
    println!("cargo::rerun-if-changed={}", compiler.display());

    let out = out_dir.join(addon.file);
    let version = version_resource(&compiler, out_dir, addon.file);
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
        .args(["-Wl,--dynamicbase,--nxcompat", "-Wl,--no-insert-timestamp"]);
    if addon.is_64_bit {
        // 64-bit addresses for ASLR; the 32-bit linker doesn't take it.
        command.arg("-Wl,--high-entropy-va");
    }
    command
        .args([
            "-DNOMINMAX",
            "-DWIN32_LEAN_AND_MEAN",
            "-DUNICODE",
            "-D_UNICODE",
        ])
        .arg("-I")
        .arg(source.join("compat"))
        .arg("-I")
        .arg(source.join("third_party/reshade"))
        .arg("-I")
        .arg(source.join("third_party/imgui"))
        .arg(source.join("src/lzshade_addon.cpp"));
    if let Some(resource) = &version {
        command.arg(resource);
    }
    let status = command
        // Sockets for talking to lzshade; GDI for the progress window.
        .args(["-lws2_32", "-lgdi32", "-luser32"])
        .arg("-o")
        .arg(&out)
        .status();
    let failure = match status {
        Ok(status) if status.success() => None,
        Ok(status) => Some(status.to_string()),
        Err(err) => Some(err.to_string()),
    };
    if let Some(why) = failure {
        assert!(
            !addon.required,
            "building the ReShade add-on ({}) with {} failed: {why}",
            addon.file,
            compiler.display()
        );
        // A 32-bit compiler without its 32-bit libraries, say: lzshade is
        // still useful without this one.
        println!(
            "cargo::warning=building {} with {} failed ({why}), so lzshade is built without it",
            addon.file,
            compiler.display()
        );
        return;
    }
    println!("cargo::rustc-cfg={}", addon.cfg);
    if version.is_some() {
        println!("cargo::rustc-cfg={}", addon.version_cfg);
    }
}

/// Has Cargo run this again once `addon`'s compiler, `cxx`, is installed.
///
/// Watching the compiler's own path doesn't work: packages install it with
/// an old timestamp, which Cargo takes as unchanged. For the 64-bit add-on a
/// path that never exists makes Cargo run this on every build, which also
/// rebuilds lzshade each time. The optional 32-bit one isn't worth that, nor
/// watching the folders in `PATH`, which change for other reasons too
/// (`cargo install` writes to one): a new `PATH` or compiler variable picks
/// it up, and so does `cargo clean -p lzshade-core`.
fn wait_for_compiler(addon: &Addon, cxx: &str, out_dir: &Path) {
    if addon.required {
        println!(
            "cargo::rerun-if-changed={}",
            out_dir.join("waiting-for-compiler").display()
        );
    } else {
        println!("cargo::rerun-if-env-changed=PATH");
        println!(
            "cargo::warning=no {cxx} found, so lzshade is built without {}; once it's \
             installed, `cargo clean -p lzshade-core` builds it in",
            addon.file
        );
    }
}

/// Compiles a version resource carrying lzshade's version for the add-on
/// `file`, with the `windres` that comes with the compiler. `None`, with a
/// warning, when there isn't one.
fn version_resource(compiler: &Path, out_dir: &Path, file: &str) -> Option<PathBuf> {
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
        println!("cargo::warning=no {windres_name} found, so {file} is built without a version");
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
      VALUE "OriginalFilename", "{file}"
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
    let rc_path = out_dir.join(format!("{file}.rc"));
    let object = out_dir.join(format!("{file}.res.o"));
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
            "cargo::warning={} couldn't build {file}'s version resource; building it without one",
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
