//! Where lzshade keeps its own files.

use std::path::PathBuf;

use anyhow::{Context, Result};

/// `$XDG_DATA_HOME/lzshade`, usually `~/.local/share/lzshade`.
///
/// `LZSHADE_DATA_DIR` overrides it, which keeps experiments and tests away
/// from the real state and cache.
pub fn data_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("LZSHADE_DATA_DIR").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    // ~/.local/share on Linux; %LOCALAPPDATA% on Windows, since downloads
    // are large and shouldn't roam.
    Ok(dirs::data_local_dir()
        .context("could not work out the data directory")?
        .join("lzshade"))
}

/// `$XDG_CONFIG_HOME/lzshade`, usually `~/.config/lzshade`, for settings the
/// user chose. `LZSHADE_CONFIG_DIR` overrides it.
pub fn config_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("LZSHADE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(dirs::config_dir()
        .context("could not work out the XDG config directory")?
        .join("lzshade"))
}

/// Shader packs of the user's own, one `<name>.yaml` file each, alongside
/// the ones built into lzshade.
pub fn packs_dir() -> Result<PathBuf> {
    Ok(config_dir()?.join("packs"))
}

/// The games lzshade looks after, one `<id>.yaml` file each.
pub fn games_dir() -> Result<PathBuf> {
    Ok(config_dir()?.join("games"))
}

/// Every game in one file, from before the games folder. Read once and
/// moved into it.
pub fn legacy_games_file() -> Result<PathBuf> {
    Ok(config_dir()?.join("games.json"))
}

/// The only game's extra shader repositories, from before games.json. Read
/// once and moved into the games folder.
pub fn repos_file() -> Result<PathBuf> {
    Ok(config_dir()?.join("repos.json"))
}

/// Downloaded installers and packages.
pub fn cache_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("cache"))
}

/// Copies of files lzshade replaced, so it can roll back or uninstall.
pub fn backup_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("backups"))
}

/// Record of what lzshade installed, for every game.
pub fn state_file() -> Result<PathBuf> {
    Ok(data_dir()?.join("state.json"))
}

/// The copy of lzshade the add-on runs.
pub fn bin_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("bin"))
}

/// What the background download prints.
pub fn download_log() -> Result<PathBuf> {
    Ok(data_dir()?.join("download.log"))
}

/// Held while a download into the cache runs, so two never write the same
/// file at once.
pub fn download_lock() -> Result<PathBuf> {
    Ok(data_dir()?.join("download.lock"))
}

/// Names lzshade creates in [`data_dir`], so `uninstall --purge` deletes
/// those and never anything else that happens to share the folder. (The
/// download lock is left to the end, since the purge holds it.)
pub const DATA_ENTRIES: &[&str] = &[
    "cache",
    "backups",
    "bin",
    "state.json",
    "state.json.tmp",
    "state.json.lzshade-tmp",
    "download.log",
];
