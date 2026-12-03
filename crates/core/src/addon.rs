//! lzshade's ReShade add-on, which updates ReShade and the shaders each time
//! the game starts.
//!
//! ReShade loads `lzshade.addon64` (or for a 32-bit game `lzshade.addon32`)
//! from the game folder whichever launcher started the game. The add-on reads its settings from the `[LZSHADE]`
//! section of ReShade.ini, starts lzshade (the Linux binary through Wine,
//! which can run Linux programs, or `lzshade.exe` on Windows) and holds
//! ReShade's first shader load until it finishes, so the shaders that load
//! are the updated ones.
//!
//! The add-on runs a copy of lzshade kept in lzshade's data folder, so
//! rebuilding or moving the lzshade binary doesn't break it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::install::Action;
use crate::pe::Bitness;
use crate::{fsutil, ini, paths, platform};

/// Both add-ons' file names. 64-bit ReShade loads `*.addon64` and 32-bit
/// ReShade `*.addon32` (and either loads `*.addon`, which lzshade doesn't
/// use, since each build only works in one).
pub const FILE_NAMES: [&str; 2] = ["lzshade.addon64", "lzshade.addon32"];
/// Left behind briefly on Windows when replacing a loaded add-on from inside
/// the running game; ReShade ignores this extension.
pub const OLD_FILE_NAMES: [&str; 2] = ["lzshade.addon64.old", "lzshade.addon32.old"];

/// The add-on's file name for a game of `bits`.
pub fn file_name(bits: Bitness) -> &'static str {
    match bits {
        Bitness::Bits64 => FILE_NAMES[0],
        Bitness::Bits32 => FILE_NAMES[1],
    }
}

/// The add-on for a game of `bits`, if this lzshade was built with it.
pub fn embedded(bits: Bitness) -> Option<&'static [u8]> {
    match bits {
        Bitness::Bits64 => EMBEDDED,
        Bitness::Bits32 => EMBEDDED32,
    }
}

/// The other bitness's add-on, left from before the game's bitness changed.
fn other_file_name(bits: Bitness) -> &'static str {
    match bits {
        Bitness::Bits64 => file_name(Bitness::Bits32),
        Bitness::Bits32 => file_name(Bitness::Bits64),
    }
}
/// The oldest ReShade that loads the add-on: it's built against ReShade
/// 6.8's add-on API (version 20), and older ReShades refuse newer add-ons.
pub const MIN_RESHADE: &str = "6.8.0";
pub const SECTION: &str = "LZSHADE";
/// `1` or `0`: whether the add-on runs an update as the game starts.
pub const AUTO_UPDATE_KEY: &str = "AutoUpdate";
/// The path of the lzshade binary the add-on starts: a Linux path, run
/// through Wine, or a Windows one.
pub const COMMAND_KEY: &str = "Command";

const INI_NAME: &str = "ReShade.ini";

/// The add-on, built from `addon/` when a mingw-w64 compiler was found at
/// build time.
#[cfg(lzshade_addon)]
pub const EMBEDDED: Option<&[u8]> =
    Some(include_bytes!(concat!(env!("OUT_DIR"), "/lzshade.addon64")));
#[cfg(not(lzshade_addon))]
pub const EMBEDDED: Option<&[u8]> = None;

/// The 32-bit add-on, which 32-bit ReShade loads, built when a 32-bit
/// mingw-w64 compiler was found at build time.
#[cfg(lzshade_addon32)]
pub const EMBEDDED32: Option<&[u8]> =
    Some(include_bytes!(concat!(env!("OUT_DIR"), "/lzshade.addon32")));
#[cfg(not(lzshade_addon32))]
pub const EMBEDDED32: Option<&[u8]> = None;

/// Where the copy of lzshade that the add-on runs is kept.
pub fn helper_path() -> Result<PathBuf> {
    Ok(paths::bin_dir()?.join(platform::BINARY_NAME))
}

/// What the add-on for a game of `bits`, its copy of lzshade and its
/// settings in a game folder need. Always `Keep` when this lzshade was built
/// without that add-on.
pub fn action(game_dir: &Path, bits: Bitness) -> Result<Action> {
    let Some(addon) = embedded(bits) else {
        return Ok(Action::Keep);
    };
    let path = game_dir.join(file_name(bits));
    let installed = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Action::Install),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    let helper = helper_path()?;
    let ini = read_ini(game_dir)?;
    let current = installed == addon
        && !game_dir.join(other_file_name(bits)).exists()
        && helper_is_current(&helper)?
        && ini::get(&ini, SECTION, COMMAND_KEY) == helper.to_str()
        && ini::get(&ini, SECTION, AUTO_UPDATE_KEY).is_some();
    Ok(if current {
        Action::Keep
    } else {
        Action::Change { from: None }
    })
}

/// Puts the add-on for a game of `bits` into the game folder, refreshes the
/// copy of lzshade it runs and points ReShade.ini at that copy. Turns
/// auto-update on unless it was turned off before. The other bitness's
/// add-on, from before the game's bitness changed, is deleted: it's
/// lzshade's own, and ReShade wouldn't load it.
pub fn install(game_dir: &Path, bits: Bitness) -> Result<()> {
    let Some(addon) = embedded(bits) else {
        return Ok(());
    };
    let path = game_dir.join(file_name(bits));
    if fs::read(&path).ok().as_deref() != Some(addon) {
        replace_loaded(&path, addon)?;
    } else {
        let _ = fs::remove_file(old_path(&path));
    }
    let other = game_dir.join(other_file_name(bits));
    if other.exists() {
        fs::remove_file(&other).with_context(|| format!("removing {}", other.display()))?;
    }
    let _ = fs::remove_file(old_path(&other));

    let helper = helper_path()?;
    if !helper_is_current(&helper)? {
        copy_self_to(&helper)?;
    } else {
        let _ = fs::remove_file(old_path(&helper));
    }

    let mut ini = read_ini(game_dir)?;
    let command = helper
        .to_str()
        .context("lzshade's data folder path isn't valid UTF-8")?;
    ini = ini::set(&ini, SECTION, COMMAND_KEY, Some(command));
    if ini::get(&ini, SECTION, AUTO_UPDATE_KEY).is_none() {
        ini = ini::set(&ini, SECTION, AUTO_UPDATE_KEY, Some("1"));
    }
    write_ini(game_dir, &ini)
}

/// Best-effort removal of `.old` binaries left over from replacing a loaded
/// add-on or helper on Windows.
pub fn cleanup_old(game_dir: &Path) {
    for name in OLD_FILE_NAMES {
        let _ = fs::remove_file(game_dir.join(name));
    }
    if let Ok(helper) = helper_path() {
        let _ = fs::remove_file(old_path(&helper));
    }
}

/// Whether updates at game start would need the add-on to load: lzshade
/// was built with the one for `bits`, and they aren't turned off (they're
/// on by default).
pub fn updates_at_game_start(game_dir: &Path, bits: Bitness) -> bool {
    embedded(bits).is_some() && auto_update(game_dir).ok().flatten() != Some(false)
}

/// Whether updates run as the game starts, or `None` without the setting.
pub fn auto_update(game_dir: &Path) -> Result<Option<bool>> {
    let ini = read_ini(game_dir)?;
    Ok(ini::get(&ini, SECTION, AUTO_UPDATE_KEY).map(is_true))
}

/// Turns updating as the game starts on or off.
pub fn set_auto_update(game_dir: &Path, on: bool) -> Result<()> {
    let ini = read_ini(game_dir)?;
    let value = if on { "1" } else { "0" };
    write_ini(
        game_dir,
        &ini::set(&ini, SECTION, AUTO_UPDATE_KEY, Some(value)),
    )
}

/// Whether the add-on for a game of `bits` is in the game folder.
pub fn is_installed(game_dir: &Path, bits: Bitness) -> bool {
    game_dir.join(file_name(bits)).is_file()
}

/// ReShade writes booleans as `1` and `0`; accept the obvious spellings.
fn is_true(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Whether `helper` holds the same lzshade as the one running now.
fn helper_is_current(helper: &Path) -> Result<bool> {
    let exe = std::env::current_exe().context("finding the lzshade binary")?;
    if same_file(&exe, helper) {
        return Ok(true);
    }
    let Ok(installed) = fs::read(helper) else {
        return Ok(false);
    };
    let running = fs::read(&exe).with_context(|| format!("reading {}", exe.display()))?;
    Ok(installed == running)
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn copy_self_to(helper: &Path) -> Result<()> {
    let exe = std::env::current_exe().context("finding the lzshade binary")?;
    let bytes = fs::read(&exe).with_context(|| format!("reading {}", exe.display()))?;
    let dir = helper
        .parent()
        .context("helper path has no parent folder")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    replace_loaded(helper, &bytes)?;
    platform::make_executable(helper)
}

/// Replaces a DLL or executable that may be loaded by a running process on
/// Windows. Windows refuses to overwrite a mapped image, but allows renaming
/// it out of the way; any leftover `.old` copy is removed on a later run.
fn replace_loaded(path: &Path, bytes: &[u8]) -> Result<()> {
    let old = old_path(path);
    let _ = fs::remove_file(&old);
    let moved = if path.symlink_metadata().is_ok() {
        fs::rename(path, &old).with_context(|| format!("moving {} aside", path.display()))?;
        true
    } else {
        false
    };
    if let Err(err) = fsutil::write_atomic(path, bytes) {
        if moved {
            let _ = fs::rename(&old, path);
        }
        return Err(err);
    }
    if moved {
        let _ = fs::remove_file(&old);
    }
    Ok(())
}

fn old_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".old");
    PathBuf::from(name)
}

/// ReShade.ini's text, or nothing if it doesn't exist yet.
fn read_ini(game_dir: &Path) -> Result<String> {
    let path = game_dir.join(INI_NAME);
    match fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

fn write_ini(game_dir: &Path, text: &str) -> Result<()> {
    fsutil::write_atomic(&game_dir.join(INI_NAME), text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(lzshade_addon_version, lzshade_addon32_version))]
    fn assert_carries_lzshades_version(addon: &[u8]) {
        assert_eq!(
            crate::pe::version_string(addon, "ProductVersion").as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(
            crate::pe::version_string(addon, "ProductName").as_deref(),
            Some("lzshade")
        );
    }

    #[test]
    #[cfg(lzshade_addon_version)]
    fn the_add_on_carries_lzshades_version() {
        assert_carries_lzshades_version(EMBEDDED.unwrap());
    }

    #[test]
    #[cfg(lzshade_addon32_version)]
    fn the_32_bit_add_on_carries_lzshades_version() {
        assert_carries_lzshades_version(EMBEDDED32.unwrap());
    }

    #[test]
    fn names_the_add_on_for_each_bitness() {
        assert_eq!(file_name(Bitness::Bits64), "lzshade.addon64");
        assert_eq!(file_name(Bitness::Bits32), "lzshade.addon32");
        assert_eq!(other_file_name(Bitness::Bits32), "lzshade.addon64");
    }

    #[test]
    #[cfg(all(lzshade_addon, lzshade_addon32))]
    fn embeds_each_bitness_as_its_own_build() {
        for bits in [Bitness::Bits32, Bitness::Bits64] {
            assert_eq!(crate::pe::bitness_of(embedded(bits).unwrap()), Some(bits));
        }
    }

    #[test]
    fn reads_reshade_booleans() {
        assert!(is_true("1"));
        assert!(is_true(" True"));
        assert!(!is_true("0"));
        assert!(!is_true(""));
    }

    #[test]
    fn replaces_existing_binary_via_old_path() {
        let dir =
            std::env::temp_dir().join(format!("lzshade-test-addon-replace-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join(FILE_NAMES[0]);
        let stale = dir.join(OLD_FILE_NAMES[0]);
        fs::write(&target, b"old-binary").unwrap();
        fs::write(&stale, b"stale-binary").unwrap();

        replace_loaded(&target, b"new-binary").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new-binary");
        assert!(!stale.exists());

        fs::remove_dir_all(&dir).unwrap();
    }
}
