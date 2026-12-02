//! The native `d3dcompiler_47.dll` ReShade needs to compile shaders for
//! Direct3D 9 to 12 (OpenGL and Vulkan don't use it).
//!
//! The native DLL goes into the prefix's system folder rather than the game
//! folder, so `WINEDLLOVERRIDES` can be left alone; that's what XIVLauncher's
//! developers recommend, and it works the same in a Proton prefix. Wine may
//! put its own copy back when the launcher or Proton updates it, so this is
//! checked on every update, not just at install.
//!
//! A 64-bit game loads it from `system32`. A 32-bit game loads the 32-bit
//! DLL from `syswow64` in a 64-bit prefix, or from `system32` in a 32-bit
//! one. lzshade only installs the 64-bit DLL so far (see [`fetch`]).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::download;
use crate::fsutil;
use crate::game::GameInstall;
use crate::paths;
use crate::pe::Bitness;
use crate::report::Reporter;
use crate::state::State;
use crate::wine::{self, DllKind};

pub const DLL_NAME: &str = "d3dcompiler_47.dll";

/// Microsoft's DLL, as shipped inside Firefox 62.0.3.
///
/// winetricks and reshade-linux.sh take it from the Firefox installer, which
/// needs 7z to unpack. Mozilla's plain zip of the same build holds a
/// byte-identical copy (checked against the installer winetricks verifies),
/// so lzshade uses the zip and pins both hashes.
pub const FIREFOX_ZIP_URL: &str = "https://archive.mozilla.org/pub/firefox/candidates/62.0.3-candidates/build1/win64/en-US/firefox-62.0.3.zip";
pub const FIREFOX_ZIP_SHA256: &str =
    "95f8e42880f3015ee3214275adf3ed1395506a4dc32dc3beb2a11c6158d18090";
const DLL_IN_ZIP: &str = "firefox/d3dcompiler_47.dll";
pub const DLL_SHA256: &str = "0427b16ffb7d2f6f2d611cc9f0520f42c70bcbfbdc2fc0d47e8735fd1c79a308";

/// The prefix folder a game of `bits` loads d3dcompiler_47.dll from, or
/// `None` without a prefix (on Windows).
pub fn dir(install: &GameInstall, bits: Bitness) -> Option<PathBuf> {
    let system32 = install.system32()?;
    match bits {
        Bitness::Bits64 => Some(system32),
        Bitness::Bits32 => {
            let syswow64 = system32.with_file_name("syswow64");
            Some(if syswow64.is_dir() {
                syswow64
            } else {
                system32
            })
        }
    }
}

/// What's in the prefix folder a game of `bits` loads the DLL from. Anything
/// but `Native` needs fixing. Without a prefix (on Windows) it's the
/// system's own, so `Native`.
pub fn status(install: &GameInstall, bits: Bitness) -> io::Result<DllKind> {
    match dir(install, bits) {
        Some(dir) => wine::dll_kind(&dir.join(DLL_NAME)),
        None => Ok(DllKind::Native),
    }
}

/// Whether lzshade can download and install the DLL for `bits`.
pub fn can_install(bits: Bitness) -> bool {
    bits == Bitness::Bits64
}

/// Why a 32-bit game's DLL, needed in `dir`, is the user's to put there,
/// and how. `config_file` is the game's file.
pub fn no_32_bit_download(dir: &Path, config_file: &Path) -> String {
    format!(
        "ReShade needs Microsoft's 32-bit d3dcompiler_47.dll in {} to compile shaders for \
         this 32-bit game, and lzshade can't install that one yet. Put it there yourself \
         (winetricks or protontricks `d3dcompiler_47` does), or set `d3dcompiler: false` in \
         {} to go on without it",
        dir.display(),
        config_file.display()
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// A native DLL was already there, so it was left alone.
    AlreadyNative,
    /// Installed the native DLL. `backup` holds Wine's copy, if there was one.
    Installed { backup: Option<PathBuf> },
}

/// Puts the native DLL for `bits` into the prefix, unless a native one is
/// already there.
pub fn install(install: &GameInstall, bits: Bitness, reporter: &dyn Reporter) -> Result<Outcome> {
    let Some(dir) = dir(install, bits) else {
        return Ok(Outcome::AlreadyNative);
    };
    if !dir.is_dir() {
        bail!("{} doesn't exist; {}", dir.display(), install.prefix_hint());
    }
    let target = dir.join(DLL_NAME);
    let kind = wine::dll_kind(&target).with_context(|| format!("reading {}", target.display()))?;
    if kind == DllKind::Native {
        return Ok(Outcome::AlreadyNative);
    }

    let dll = fetch(bits, reporter)?;
    let backup = match kind {
        DllKind::Missing => None,
        _ => Some(back_up_wine_copy(&target, &backup_path(&install.id)?)?),
    };
    fsutil::write_atomic(&target, &dll)?;
    Ok(Outcome::Installed { backup })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    /// Wine's own copy is back in place.
    RestoredWine,
    /// There was no DLL before lzshade, so lzshade's copy was deleted.
    Removed,
    /// Left as it is: lzshade didn't install it, or something has replaced it since.
    LeftAlone,
    /// Left as it is because the backup of Wine's copy has gone missing.
    BackupMissing,
}

/// Undoes [`install`] of the 64-bit DLL, the only one lzshade installs:
/// puts Wine's copy back, or removes lzshade's if the prefix had none. Only
/// acts when `owned` (lzshade installed it) and the file is still exactly
/// lzshade's DLL.
pub fn uninstall(install: &GameInstall, owned: bool, backup: Option<&Path>) -> Result<Removal> {
    let (true, Some(system32)) = (owned, install.system32()) else {
        return Ok(Removal::LeftAlone);
    };
    let target = system32.join(DLL_NAME);
    let bytes = match fs::read(&target) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Removal::LeftAlone),
        Err(err) => return Err(err).with_context(|| format!("reading {}", target.display())),
    };
    if download::sha256_bytes(&bytes) != DLL_SHA256 {
        return Ok(Removal::LeftAlone);
    }

    match backup {
        Some(backup) if backup.is_file() => {
            let original =
                fs::read(backup).with_context(|| format!("reading {}", backup.display()))?;
            fsutil::write_atomic(&target, &original)?;
            fs::remove_file(backup).with_context(|| format!("removing {}", backup.display()))?;
            Ok(Removal::RestoredWine)
        }
        Some(_) => Ok(Removal::BackupMissing),
        None => {
            fs::remove_file(&target).with_context(|| format!("removing {}", target.display()))?;
            Ok(Removal::Removed)
        }
    }
}

/// Whether [`fetch`] would find the DLL for `bits` without downloading.
pub fn is_cached(bits: Bitness) -> bool {
    can_install(bits) && matches!(cached_dll(), Ok(Some(_)))
}

fn cached_dll() -> Result<Option<Vec<u8>>> {
    let bytes = fs::read(paths::cache_dir()?.join(DLL_NAME)).ok();
    Ok(bytes.filter(|bytes| download::sha256_bytes(bytes) == DLL_SHA256))
}

/// The DLL for `bits` from lzshade's cache, downloading and checking it
/// first if needed.
///
/// Only the 64-bit DLL so far. The 32-bit one would come the same way from
/// Mozilla's win32 zip of the same build
/// (`.../62.0.3-candidates/build1/win32/en-US/firefox-62.0.3.zip`), but only
/// once its hashes are pinned from a real download, as the 64-bit ones are.
pub fn fetch(bits: Bitness, reporter: &dyn Reporter) -> Result<Vec<u8>> {
    if !can_install(bits) {
        bail!(
            "lzshade can't install the 32-bit d3dcompiler_47.dll yet; put it into the \
             prefix's syswow64 folder yourself (winetricks or protontricks `d3dcompiler_47` \
             does)"
        );
    }
    if let Some(bytes) = cached_dll()? {
        return Ok(bytes);
    }
    let cache = paths::cache_dir()?;
    let cached = cache.join(DLL_NAME);

    reporter.step("Downloading d3dcompiler_47.dll (inside Firefox 62.0.3, 59 MB)");
    let zip = cache.join("firefox-62.0.3.zip");
    download::download_file(FIREFOX_ZIP_URL, &zip, reporter)?;
    let actual = download::sha256_file(&zip)?;
    if actual != FIREFOX_ZIP_SHA256 {
        let _ = fs::remove_file(&zip);
        bail!("the Firefox download has the wrong checksum ({actual}), so it wasn't used");
    }
    let bytes = crate::archive::read_entry(&zip, DLL_IN_ZIP)?;
    if download::sha256_bytes(&bytes) != DLL_SHA256 {
        bail!("{DLL_IN_ZIP} in the Firefox zip has the wrong checksum");
    }
    fsutil::write_atomic(&cached, &bytes)?;
    // Only the DLL is needed; don't keep 59 MB of Firefox around.
    fs::remove_file(&zip).with_context(|| format!("removing {}", zip.display()))?;
    Ok(bytes)
}

/// Where a game's copy of Wine's DLL is saved: one per game, since each
/// prefix has its own Wine build. A backup lzshade recorded somewhere else
/// before, and still has, stays where it is.
fn backup_path(game: &str) -> Result<PathBuf> {
    if let Some(recorded) = State::load(game)?.d3dcompiler_backup
        && recorded.is_file()
    {
        return Ok(recorded);
    }
    Ok(paths::backup_dir()?
        .join(game)
        .join(format!("{DLL_NAME}.wine")))
}

/// Saves Wine's own copy once. Later runs keep that first backup, since by
/// then system32 may hold lzshade's native copy.
fn back_up_wine_copy(target: &Path, backup: &Path) -> Result<PathBuf> {
    if !backup.exists() {
        let dir = backup
            .parent()
            .context("backup path has no parent folder")?;
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        fs::copy(target, backup)
            .with_context(|| format!("backing up {} to {}", target.display(), backup.display()))?;
    }
    Ok(backup.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::Source;
    use crate::games::Hooks;

    fn install_in(prefix: Option<&Path>) -> GameInstall {
        GameInstall {
            id: "test".into(),
            name: "Test".into(),
            source: Source::Manual,
            game_dir: PathBuf::from("/nonexistent"),
            exe_name: "test.exe".into(),
            api: None,
            bits: None,
            prefix: prefix.map(Path::to_path_buf),
            config_file: PathBuf::from("test.yaml"),
            d3dcompiler: true,
            packs: Vec::new(),
            pack_errors: Vec::new(),
            repos: Vec::new(),
            reshade_ini: Vec::new(),
            hooks: Hooks::default(),
            shell: Vec::new(),
        }
    }

    #[test]
    fn finds_the_folder_each_bitness_loads_it_from() {
        let prefix = std::env::temp_dir().join(format!("lzshade-test-d3dc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&prefix);
        let windows = prefix.join("drive_c/windows");
        fs::create_dir_all(windows.join("system32")).unwrap();
        let install = install_in(Some(&prefix));
        // A 32-bit prefix has only system32, holding 32-bit DLLs.
        assert_eq!(
            dir(&install, Bitness::Bits32),
            Some(windows.join("system32"))
        );
        fs::create_dir_all(windows.join("syswow64")).unwrap();
        assert_eq!(
            dir(&install, Bitness::Bits32),
            Some(windows.join("syswow64"))
        );
        assert_eq!(
            dir(&install, Bitness::Bits64),
            Some(windows.join("system32"))
        );
        assert_eq!(dir(&install_in(None), Bitness::Bits32), None);
        fs::remove_dir_all(&prefix).unwrap();
    }

    struct Quiet;
    impl Reporter for Quiet {
        fn step(&self, _message: &str) {}
    }

    #[test]
    fn installs_only_the_64_bit_dll() {
        assert!(can_install(Bitness::Bits64));
        assert!(!can_install(Bitness::Bits32));
        assert!(!is_cached(Bitness::Bits32));
        // Refused before looking in the cache or downloading anything.
        let err = fetch(Bitness::Bits32, &Quiet).unwrap_err();
        assert!(err.to_string().contains("32-bit"), "{err}");
    }
}
