//! The native `d3dcompiler_47.dll` ReShade needs to compile shaders on D3D11.
//!
//! The native DLL goes into the prefix's system32 rather than the game
//! folder, so `WINEDLLOVERRIDES` can be left alone; that's what XIVLauncher's
//! developers recommend, and it works the same in a Proton prefix. Wine may
//! put its own copy back when the launcher or Proton updates it, so this is
//! checked on every update, not just at install.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::download;
use crate::fsutil;
use crate::game::GameInstall;
use crate::paths;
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

/// What's in the prefix's system32 right now. Anything but `Native` needs
/// fixing. Without a prefix (on Windows) it's the system's own, so `Native`.
pub fn status(install: &GameInstall) -> io::Result<DllKind> {
    match install.system32() {
        Some(system32) => wine::dll_kind(&system32.join(DLL_NAME)),
        None => Ok(DllKind::Native),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// A native DLL was already there, so it was left alone.
    AlreadyNative,
    /// Installed the native DLL. `backup` holds Wine's copy, if there was one.
    Installed { backup: Option<PathBuf> },
}

/// Puts the native DLL into the prefix's system32, unless a native one is
/// already there.
pub fn install(install: &GameInstall, reporter: &dyn Reporter) -> Result<Outcome> {
    let Some(system32) = install.system32() else {
        return Ok(Outcome::AlreadyNative);
    };
    if !system32.is_dir() {
        bail!(
            "{} doesn't exist; {}",
            system32.display(),
            install.prefix_hint()
        );
    }
    let target = system32.join(DLL_NAME);
    let kind = wine::dll_kind(&target).with_context(|| format!("reading {}", target.display()))?;
    if kind == DllKind::Native {
        return Ok(Outcome::AlreadyNative);
    }

    let dll = fetch(reporter)?;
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

/// Undoes [`install`]: puts Wine's copy back, or removes lzshade's if the
/// prefix had none. Only acts when `owned` (lzshade installed it) and the
/// file is still exactly lzshade's DLL.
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

/// Whether [`fetch`] would find the DLL without downloading.
pub fn is_cached() -> bool {
    matches!(cached_dll(), Ok(Some(_)))
}

fn cached_dll() -> Result<Option<Vec<u8>>> {
    let bytes = fs::read(paths::cache_dir()?.join(DLL_NAME)).ok();
    Ok(bytes.filter(|bytes| download::sha256_bytes(bytes) == DLL_SHA256))
}

/// The DLL from lzshade's cache, downloading and checking it first if needed.
pub fn fetch(reporter: &dyn Reporter) -> Result<Vec<u8>> {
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
