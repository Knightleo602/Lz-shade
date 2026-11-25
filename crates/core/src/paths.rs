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
    Ok(dirs::data_dir()
        .context("could not work out the XDG data directory")?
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

/// The extra shader repositories to install.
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

/// Record of what lzshade installed.
pub fn state_file() -> Result<PathBuf> {
    Ok(data_dir()?.join("state.json"))
}
