//! `lzshade uninstall`: take out what `lzshade install` put in.
//!
//! By default ReShade's files are moved into the game folder's backup folder,
//! so an uninstall can be undone by hand. With `purge` they're deleted, along
//! with every backup, lzshade's downloads and ReShade's compiled-shader cache.

use std::fs;
use std::path::PathBuf;

use anyhow::{Result, bail};

use crate::backups::{self, Backup};
use crate::d3dcompiler::{self, Removal};
use crate::game::GameInstall;
use crate::hooks::{self, Hook};
use crate::report::Reporter;
use crate::reshade::{self, Installed};
use crate::state::State;
use crate::{addon, fsutil, paths, platform, repos};

/// ReShade's files in the game folder, including ones ReShade writes itself.
/// The game's packs' folders are added to these. Screenshots are
/// deliberately not here.
const GAME_FILES: [&str; 6] = [
    reshade::DLL_NAME,
    addon::FILE_NAME,
    repos::DIR,
    "ReShade.ini",
    "ReShadePreset.ini",
    "ReShade.log",
];

#[derive(Debug, Default, Clone)]
pub struct Options {
    /// Delete instead of moving to a backup, and also delete all backups,
    /// lzshade's data folder and ReShade's shader cache.
    pub purge: bool,
}

/// What an uninstall will touch, worked out before anything changes so the
/// caller can show it and ask first.
#[derive(Debug, Clone)]
pub struct Plan {
    /// Whether lzshade's records show an install in this game folder.
    pub installed_here: bool,
    /// Files and folders to take out of the game folder.
    pub game_files: Vec<PathBuf>,
    /// The game folder has a `dxgi.dll` that isn't ReShade; it's left alone.
    pub foreign_dxgi: bool,
    /// Extra files and folders deleted by a purge.
    pub purge_dirs: Vec<PathBuf>,
    /// lzshade's data folder, removed after a purge if nothing else is in it.
    pub data_dir: Option<PathBuf>,
    /// Other games lzshade has installed, whose sake a purge keeps
    /// lzshade's downloads for.
    pub other_games: Vec<String>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.game_files.is_empty() && self.purge_dirs.is_empty() && !self.installed_here
    }
}

pub fn plan(install: &GameInstall, options: &Options) -> Result<Plan> {
    let game_dir = install.game_dir();
    let state = State::load(&install.id)?;
    let installed_here = state
        .game_dir
        .as_deref()
        .is_some_and(|dir| fsutil::same_path(dir, &game_dir));

    let mut game_files = Vec::new();
    let mut foreign_dxgi = false;
    // Without a record of installing here, these could be someone else's
    // ReShade setup, so they're only touched after an lzshade install.
    if installed_here {
        let mut names: Vec<&str> = GAME_FILES.to_vec();
        for pack in &install.packs {
            for name in pack.folders.iter().chain(&pack.if_missing) {
                if !names.contains(&name.as_str()) {
                    names.push(name);
                }
            }
        }
        for name in names {
            let path = game_dir.join(name);
            if path.symlink_metadata().is_err() {
                continue;
            }
            if name == reshade::DLL_NAME
                && !matches!(reshade::installed(&game_dir)?, Installed::Reshade { .. })
            {
                foreign_dxgi = true;
                continue;
            }
            game_files.push(path);
        }
        // Left behind only by an update that was cut short.
        let staging = game_dir.join(fsutil::STAGING_DIR);
        if staging.symlink_metadata().is_ok() {
            game_files.push(staging);
        }
    }

    let other_games: Vec<String> = State::all()?
        .into_keys()
        .filter(|id| *id != install.id)
        .collect();
    let mut purge_dirs = Vec::new();
    let mut data_dir = None;
    if options.purge {
        purge_dirs.push(game_dir.join(backups::DIR));
        // Downloads, the add-on's copy of lzshade and the other games'
        // records live here, so they only go with the last game. Only
        // lzshade's own entries are deleted: `LZSHADE_DATA_DIR` can point
        // at a folder that holds other things too.
        if other_games.is_empty() {
            let dir = paths::data_dir()?;
            purge_dirs.extend(paths::DATA_ENTRIES.iter().map(|name| dir.join(name)));
            data_dir = Some(dir);
        }
        purge_dirs.extend(platform::reshade_cache_dirs(install.prefix.as_deref()));
        purge_dirs.retain(|dir| dir.symlink_metadata().is_ok());
    }

    Ok(Plan {
        installed_here,
        game_files,
        foreign_dxgi,
        purge_dirs,
        data_dir,
        other_games,
    })
}

/// After a purge, deletes the download lock and lzshade's data folder, the
/// folder only if nothing else is left in it so nothing lzshade didn't make
/// is lost. Call it once the purge has let go of the lock: Windows can't
/// delete a file that's open. Returns whether the folder went.
pub fn remove_data_dir(plan: &Plan) -> bool {
    let Some(dir) = &plan.data_dir else {
        return false;
    };
    if let Ok(lock) = paths::download_lock() {
        let _ = fs::remove_file(lock);
    }
    fs::remove_dir(dir).is_ok()
}

#[derive(Debug, Clone)]
pub struct Summary {
    /// Where the game files went, when they were moved rather than deleted.
    pub moved_to: Option<PathBuf>,
    pub deleted: Vec<PathBuf>,
    pub d3dcompiler: Removal,
}

pub fn run(
    install: &GameInstall,
    plan: &Plan,
    options: &Options,
    reporter: &dyn Reporter,
) -> Result<Summary> {
    if install.is_running() {
        bail!("{} is running; close it before uninstalling", install.name);
    }
    let game_dir = install.game_dir();
    let state = State::load(&install.id)?;
    let mut moved_to = None;
    let mut deleted = Vec::new();

    if !plan.game_files.is_empty() {
        if options.purge {
            reporter.step("Deleting ReShade's files from the game folder");
            for path in &plan.game_files {
                fsutil::remove_path(path)?;
                deleted.push(path.clone());
            }
        } else {
            reporter.step("Moving ReShade's files out of the game folder");
            let names: Vec<&str> = plan
                .game_files
                .iter()
                .filter_map(|path| path.file_name()?.to_str())
                .collect();
            let mut backup = Backup::new(&game_dir, "uninstall");
            backup.take_whole(&names)?;
            moved_to = backup.finish()?;
        }
    }

    // This must run before a purge deletes the data folder holding Wine's copy.
    let d3dcompiler = if plan.installed_here && state.owns_d3dcompiler() {
        reporter.step("Restoring Wine's d3dcompiler_47.dll");
        d3dcompiler::uninstall(
            install,
            state.owns_d3dcompiler(),
            state.d3dcompiler_backup.as_deref(),
        )?
    } else {
        Removal::LeftAlone
    };
    if plan.installed_here {
        State::remove(&install.id)?;
    }

    for dir in &plan.purge_dirs {
        // The install record has gone already, with the game's state.
        if dir.symlink_metadata().is_err() {
            continue;
        }
        reporter.step(&format!("Deleting {}", dir.display()));
        fsutil::remove_path(dir)?;
        deleted.push(dir.clone());
    }

    if plan.installed_here {
        hooks::run(install, Hook::AfterUninstall, &[], reporter)?;
    }

    Ok(Summary {
        moved_to,
        deleted,
        d3dcompiler,
    })
}
