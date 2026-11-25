//! A read-only report of what's installed.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::d3dcompiler;
use crate::game::FfxivInstall;
use crate::reshade;
use crate::state::State;
use crate::wine::DllKind;

#[derive(Debug, Serialize)]
pub struct Status {
    pub install: FfxivInstall,
    /// `None` when the game folder isn't there, for example because its
    /// drive isn't mounted.
    pub game: Option<GameDirStatus>,
    pub d3dcompiler: DllKind,
    /// The gposingway version lzshade last installed.
    pub gposingway_version: Option<String>,
    /// Updates keep ReShade on the version it was installed at.
    pub reshade_pinned: bool,
}

#[derive(Debug, Serialize)]
pub struct GameDirStatus {
    pub exe_found: bool,
    pub reshade: reshade::Installed,
    pub reshade_ini: bool,
    pub shaders_dir: bool,
    pub presets_dir: bool,
    /// ReShade add-on files (`*.addon`, `*.addon64`) next to the game.
    pub addons: Vec<String>,
}

pub fn collect(install: FfxivInstall) -> Result<Status> {
    let game_dir = install.game_dir();
    let game = if game_dir.is_dir() {
        Some(GameDirStatus {
            exe_found: install.exe().is_file(),
            reshade: reshade::installed(&game_dir)?,
            reshade_ini: game_dir.join("ReShade.ini").is_file(),
            shaders_dir: game_dir.join("reshade-shaders").is_dir(),
            presets_dir: game_dir.join("reshade-presets").is_dir(),
            addons: list_addons(&game_dir)?,
        })
    } else {
        None
    };
    let d3dcompiler = d3dcompiler::status(&install).context("checking d3dcompiler_47.dll")?;
    let state = State::load()?;

    Ok(Status {
        install,
        game,
        d3dcompiler,
        gposingway_version: state.gposingway_version,
        reshade_pinned: state.reshade_pinned,
    })
}

fn list_addons(game_dir: &Path) -> Result<Vec<String>> {
    let mut addons = Vec::new();
    for entry in
        fs::read_dir(game_dir).with_context(|| format!("listing {}", game_dir.display()))?
    {
        let name = entry?.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".addon") || lower.ends_with(".addon64") {
            addons.push(name);
        }
    }
    addons.sort();
    Ok(addons)
}
