//! What lzshade has installed, so updates and uninstall know what they own.
//!
//! `state.json` keeps one record per game, by id.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::renderer::{Bitness, GraphicsApi};
use crate::{fsutil, paths};

/// What lzshade installed for one game.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct State {
    /// The game folder lzshade installed into.
    pub game_dir: Option<PathBuf>,
    pub reshade_version: Option<String>,
    /// `reshade_version` was asked for by number, so updates keep it rather
    /// than moving to the latest.
    pub reshade_pinned: bool,
    /// The name ReShade's DLL went into the game folder under, which says
    /// the graphics API it was for. See [`State::reshade_dll_name`].
    pub reshade_dll: Option<String>,
    /// Whether ReShade (and lzshade's add-on) went in as 32 or 64-bit.
    pub bits: Option<Bitness>,
    /// Shader packs installed, by name, with their version.
    pub packs: BTreeMap<String, String>,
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

/// The whole state file.
#[derive(Debug, Default, Deserialize, Serialize)]
struct StateFile {
    #[serde(default)]
    games: BTreeMap<String, State>,
}

impl State {
    /// The name ReShade's DLL went into the game folder under, if it's one
    /// ReShade uses: the record is only trusted to pick a file in the game
    /// folder that ReShade uses.
    pub fn reshade_dll_name(&self) -> Option<&str> {
        self.reshade_dll
            .as_deref()
            .filter(|name| GraphicsApi::from_reshade_dll(name).is_some())
    }

    /// The graphics API and bitness ReShade was installed for, if it was.
    pub fn installed_renderer(&self) -> Option<(GraphicsApi, Bitness)> {
        self.reshade_version.as_ref()?;
        let api = GraphicsApi::from_reshade_dll(self.reshade_dll_name()?)?;
        Some((api, self.bits?))
    }

    /// The record for `game`, or an empty one if lzshade hasn't installed it.
    pub fn load(game: &str) -> Result<Self> {
        Ok(load_file()?.games.remove(game).unwrap_or_default())
    }

    /// Every game's record, by id.
    pub fn all() -> Result<BTreeMap<String, Self>> {
        Ok(load_file()?.games)
    }

    /// Writes the record for `game`, keeping the other games' records.
    pub fn save(&self, game: &str) -> Result<()> {
        let mut file = load_file()?;
        file.games.insert(game.to_owned(), self.clone());
        save_file(&file)
    }

    /// Deletes the record for `game`, as after an uninstall, and the file
    /// once no game has one.
    pub fn remove(game: &str) -> Result<()> {
        let mut file = load_file()?;
        if file.games.remove(game).is_none() {
            return Ok(());
        }
        if !file.games.is_empty() {
            return save_file(&file);
        }
        let path = paths::state_file()?;
        match fs::remove_file(&path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                Err(err).with_context(|| format!("removing {}", path.display()))
            }
            _ => Ok(()),
        }
    }
}

fn load_file() -> Result<StateFile> {
    let path = paths::state_file()?;
    match fs::read_to_string(&path) {
        Ok(text) => parse(&text).with_context(|| format!("parsing {}", path.display())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(StateFile::default()),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

fn parse(text: &str) -> Result<StateFile> {
    Ok(serde_json::from_str(text)?)
}

/// Replaces the file in one step so a crash can't leave half of it.
fn save_file(file: &StateFile) -> Result<()> {
    let path = paths::state_file()?;
    let dir = path.parent().context("state file has no parent folder")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    fsutil::write_atomic(&path, serde_json::to_string_pretty(file)?.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_records_per_game() {
        let file = parse(
            r#"{"games": {
              "ffxiv": {"reshade_version": "6.8.0"},
              "relink": {"reshade_version": "6.7.3", "reshade_pinned": true}
            }}"#,
        )
        .unwrap();
        assert_eq!(file.games.len(), 2);
        assert!(file.games["relink"].reshade_pinned);
    }

    #[test]
    fn records_what_reshade_went_in_as() {
        let state = State {
            reshade_version: Some("6.8.0".into()),
            reshade_dll: Some("d3d9.dll".into()),
            bits: Some(Bitness::Bits32),
            ..State::default()
        };
        let mut file = StateFile::default();
        file.games.insert("old-game".into(), state.clone());
        let text = serde_json::to_string(&file).unwrap();
        assert!(text.contains(r#""reshade_dll":"d3d9.dll""#), "{text}");
        assert!(text.contains(r#""bits":32"#), "{text}");
        let read = parse(&text).unwrap();
        assert_eq!(read.games["old-game"], state);
        assert_eq!(
            state.installed_renderer(),
            Some((GraphicsApi::D3d9, Bitness::Bits32))
        );
        // Nothing installed yet, nothing to keep.
        assert_eq!(State::default().installed_renderer(), None);
    }

    #[test]
    fn an_empty_record_is_no_record() {
        assert!(parse("{}").unwrap().games.is_empty());
    }
}
