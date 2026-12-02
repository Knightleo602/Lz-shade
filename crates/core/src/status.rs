//! A read-only report of what's installed.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::game::GameInstall;
use crate::renderer::{Bitness, Renderer};
use crate::reshade;
use crate::state::State;
use crate::wine::DllKind;
use crate::{addon, d3dcompiler, fsutil, packs};

#[derive(Debug, Serialize)]
pub struct Status {
    pub install: GameInstall,
    /// The game's graphics API and bitness, and where each came from;
    /// `None` when they couldn't be worked out, as `renderer_error` says.
    pub renderer: Option<Renderer>,
    pub renderer_error: Option<String>,
    /// ReShade's DLL name in the game folder: what lzshade installed it
    /// as, or else what an install would use. `None` for an API lzshade
    /// doesn't install ReShade for.
    pub reshade_dll: Option<String>,
    /// `None` when the game folder isn't there, for example because its
    /// drive isn't mounted.
    pub game: Option<GameDirStatus>,
    /// What's in the prefix folder the game loads d3dcompiler_47.dll from;
    /// `None` when lzshade doesn't look after it (no prefix, an API that
    /// doesn't use it, or the game's file turns it off).
    pub d3dcompiler: Option<DllKind>,
    /// The `WINEDLLOVERRIDES` entry the game needs for Wine to load
    /// ReShade's DLL, if it needs one.
    pub wine_override: Option<String>,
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
    /// ReShade add-on files (`*.addon`, `*.addon32`, `*.addon64`) next to
    /// the game.
    pub addons: Vec<String>,
}

pub fn collect(install: GameInstall) -> Result<Status> {
    let game_dir = install.game_dir();
    let state = State::load(&install.id)?;
    let installed_here = state.reshade_version.is_some()
        && state
            .game_dir
            .as_deref()
            .is_some_and(|dir| fsutil::same_path(dir, &game_dir));
    let (renderer, renderer_error) = match install.renderer(&state) {
        Ok(renderer) => (Some(renderer), None),
        Err(err) => (None, Some(format!("{err:#}"))),
    };
    let reshade_dll = if installed_here {
        state.reshade_dll_name().map(str::to_owned)
    } else {
        renderer
            .as_ref()
            .and_then(|renderer| renderer.api.reshade_dll())
            .map(str::to_owned)
    };
    let bits = renderer
        .as_ref()
        .map(|renderer| renderer.bits)
        .or(state.bits)
        .unwrap_or(Bitness::Bits64);

    let game = if game_dir.is_dir() {
        Some(GameDirStatus {
            exe_found: install.exe().is_file(),
            reshade: match &reshade_dll {
                Some(dll) => reshade::installed(&game_dir, dll)?,
                None => reshade::Installed::Missing,
            },
            reshade_ini: game_dir.join("ReShade.ini").is_file(),
            lzshade_addon: addon::is_installed(&game_dir, bits),
            auto_update: addon::auto_update(&game_dir)?,
            addons: list_addons(&game_dir)?,
        })
    } else {
        None
    };
    let d3dcompiler = match &renderer {
        Some(renderer) if install.manages_d3dcompiler(renderer.api) => Some(
            d3dcompiler::status(&install, renderer.bits).context("checking d3dcompiler_47.dll")?,
        ),
        _ => None,
    };
    let wine_override = reshade_dll
        .as_deref()
        .and_then(|dll| install.wine_override(dll));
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
        renderer,
        renderer_error,
        reshade_dll,
        game,
        d3dcompiler,
        wine_override,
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
        if [".addon", ".addon32", ".addon64"]
            .iter()
            .any(|extension| lower.ends_with(extension))
        {
            addons.push(name);
        }
    }
    addons.sort();
    Ok(addons)
}
