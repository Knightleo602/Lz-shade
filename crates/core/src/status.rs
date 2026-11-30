//! A read-only report of what's installed.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::game::GameInstall;
use crate::reshade;
use crate::state::State;
use crate::wine::DllKind;
use crate::{addon, d3dcompiler, packs};

#[derive(Debug, Serialize)]
pub struct Status {
    pub install: GameInstall,
    /// `None` when the game folder isn't there, for example because its
    /// drive isn't mounted.
    pub game: Option<GameDirStatus>,
    /// What's in the prefix's system32; `None` when lzshade doesn't look
    /// after it (no prefix, or the game's file turns it off).
    pub d3dcompiler: Option<DllKind>,
    /// Whether lzshade has a record of installing this game.
    pub installed: bool,
    /// The game file's shader packs, in its order.
    pub packs: Vec<PackStatus>,
    /// Updates keep ReShade on the version it was installed at.
    pub reshade_pinned: bool,
    /// Extra shader repositories, in the order they were added.
    pub repos: Vec<RepoStatus>,
}

#[derive(Debug, Serialize)]
pub struct PackStatus {
    pub name: String,
    /// The version lzshade last installed, if it has.
    pub version: Option<String>,
    /// Whether all its folders are in the game folder.
    pub present: bool,
}

#[derive(Debug, Serialize)]
pub struct RepoStatus {
    pub name: String,
    pub url: String,
    pub branch: Option<String>,
    /// The commit installed, if the repo is installed.
    pub commit: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct GameDirStatus {
    pub exe_found: bool,
    pub reshade: reshade::Installed,
    pub reshade_ini: bool,
    /// Whether lzshade's add-on is in the game folder.
    pub lzshade_addon: bool,
    /// `[LZSHADE] AutoUpdate` in ReShade.ini, if set.
    pub auto_update: Option<bool>,
    /// ReShade add-on files (`*.addon`, `*.addon64`) next to the game.
    pub addons: Vec<String>,
}

pub fn collect(install: GameInstall) -> Result<Status> {
    let game_dir = install.game_dir();
    let game = if game_dir.is_dir() {
        Some(GameDirStatus {
            exe_found: install.exe().is_file(),
            reshade: reshade::installed(&game_dir)?,
            reshade_ini: game_dir.join("ReShade.ini").is_file(),
            lzshade_addon: addon::is_installed(&game_dir),
            auto_update: addon::auto_update(&game_dir)?,
            addons: list_addons(&game_dir)?,
        })
    } else {
        None
    };
    let d3dcompiler = if install.manages_d3dcompiler() {
        Some(d3dcompiler::status(&install).context("checking d3dcompiler_47.dll")?)
    } else {
        None
    };
    let state = State::load(&install.id)?;
    let packs = install
        .packs
        .iter()
        .map(|pack| PackStatus {
            name: pack.name.clone(),
            version: state.packs.get(&pack.name).cloned(),
            present: packs::folders_present(pack, &game_dir),
        })
        .collect();
    let repos = install
        .repos
        .iter()
        .cloned()
        .map(|repo| RepoStatus {
            url: repo.url(),
            commit: state.repos.get(&repo.name).cloned(),
            name: repo.name,
            branch: repo.branch,
        })
        .collect();

    Ok(Status {
        install,
        game,
        d3dcompiler,
        installed: state.game_dir.is_some(),
        packs,
        reshade_pinned: state.reshade_pinned,
        repos,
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
