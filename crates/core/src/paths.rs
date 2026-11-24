//! Where lzshade keeps its own files.

use std::path::PathBuf;

use anyhow::{Context, Result};

/// `$XDG_DATA_HOME/lzshade`, usually `~/.local/share/lzshade`.
pub fn data_dir() -> Result<PathBuf> {
    Ok(dirs::data_dir()
        .context("could not work out the XDG data directory")?
        .join("lzshade"))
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
