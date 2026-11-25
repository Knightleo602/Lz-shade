//! What lzshade has installed, so updates and uninstall know what they own.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::paths;

#[derive(Debug, Default, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct State {
    /// The game folder lzshade installed into.
    pub game_dir: Option<PathBuf>,
    pub reshade_version: Option<String>,
    /// `reshade_version` was asked for by number, so updates keep it rather
    /// than moving to the latest.
    pub reshade_pinned: bool,
    pub gposingway_version: Option<String>,
    /// Whether lzshade put the native d3dcompiler_47.dll into the prefix, as
    /// opposed to finding one already there.
    pub d3dcompiler_installed: bool,
    /// Where Wine's original d3dcompiler_47.dll was backed up, for uninstall.
    pub d3dcompiler_backup: Option<PathBuf>,
    /// The Wine prefix lzshade installed d3dcompiler_47.dll into.
    pub prefix: Option<PathBuf>,
    /// Extra shader repositories installed, by name, with their commit.
    pub repos: BTreeMap<String, String>,
}

impl State {
    /// Whether lzshade installed the native d3dcompiler_47.dll. State files
    /// from before `d3dcompiler_installed` existed only recorded the backup.
    pub fn owns_d3dcompiler(&self) -> bool {
        self.d3dcompiler_installed || self.d3dcompiler_backup.is_some()
    }

    /// Deletes the state file, as after an uninstall.
    pub fn remove() -> Result<()> {
        let path = paths::state_file()?;
        match fs::remove_file(&path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                Err(err).with_context(|| format!("removing {}", path.display()))
            }
            _ => Ok(()),
        }
    }

    /// Loads the state file, or an empty state if lzshade hasn't installed anything.
    pub fn load() -> Result<Self> {
        let path = paths::state_file()?;
        match fs::read_to_string(&path) {
            Ok(text) => {
                serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Writes the state file, replacing it in one step so a crash can't leave half a file.
    pub fn save(&self) -> Result<()> {
        let path = paths::state_file()?;
        let dir = path.parent().context("state file has no parent folder")?;
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(self)?)
            .with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    }
}
