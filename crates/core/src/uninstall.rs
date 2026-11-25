//! `lzshade uninstall`: take out what `lzshade install` put in.
//!
//! By default ReShade's files are moved into the game folder's backup folder,
//! so an uninstall can be undone by hand. With `purge` they're deleted, along
//! with every backup, lzshade's downloads and ReShade's compiled-shader cache.

use std::path::PathBuf;

use anyhow::{Result, bail};

use crate::d3dcompiler::{self, Removal};
use crate::game::{self, FfxivInstall};
use crate::report::Reporter;
use crate::reshade::{self, Installed};
use crate::state::State;
use crate::{addon, fsutil, paths, repos};

/// ReShade's files in the game folder, including ones ReShade writes itself.
/// Screenshots are deliberately not here.
const GAME_FILES: [&str; 8] = [
    reshade::DLL_NAME,
    addon::FILE_NAME,
    repos::DIR,
    "reshade-shaders",
    "reshade-presets",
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
    /// Extra folders deleted by a purge.
    pub purge_dirs: Vec<PathBuf>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.game_files.is_empty() && self.purge_dirs.is_empty() && !self.installed_here
    }
}

pub fn plan(install: &FfxivInstall, options: &Options) -> Result<Plan> {
    let game_dir = install.game_dir();
    let state = State::load()?;
    let installed_here = state
        .game_dir
        .as_deref()
        .is_some_and(|dir| fsutil::same_path(dir, &game_dir));

    let mut game_files = Vec::new();
    let mut foreign_dxgi = false;
    // Without a record of installing here, these could be someone else's
    // ReShade setup, so they're only touched after an lzshade install.
    if installed_here {
        for name in GAME_FILES {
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

    let mut purge_dirs = Vec::new();
    if options.purge {
        purge_dirs.push(game_dir.join(fsutil::BACKUP_DIR));
        purge_dirs.push(paths::data_dir()?);
        purge_dirs.extend(shader_cache_dirs(install));
        purge_dirs.retain(|dir| dir.symlink_metadata().is_ok());
    }

    Ok(Plan {
        installed_here,
        game_files,
        foreign_dxgi,
        purge_dirs,
    })
}

#[derive(Debug, Clone)]
pub struct Summary {
    /// Where the game files went, when they were moved rather than deleted.
    pub moved_to: Option<PathBuf>,
    pub deleted: Vec<PathBuf>,
    pub d3dcompiler: Removal,
}

pub fn run(
    install: &FfxivInstall,
    plan: &Plan,
    options: &Options,
    reporter: &dyn Reporter,
) -> Result<Summary> {
    if game::is_running() {
        bail!("FFXIV is running; close it before uninstalling");
    }
    let game_dir = install.game_dir();
    let state = State::load()?;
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
            moved_to = fsutil::move_aside(&game_dir, &names)?;
        }
    }

    // This must run before a purge deletes the data folder holding Wine's copy.
    let d3dcompiler = if plan.installed_here {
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
        State::remove()?;
    }

    for dir in &plan.purge_dirs {
        reporter.step(&format!("Deleting {}", dir.display()));
        fsutil::remove_path(dir)?;
        deleted.push(dir.clone());
    }

    Ok(Summary {
        moved_to,
        deleted,
        d3dcompiler,
    })
}

/// ReShade's compiled-shader cache, `%TEMP%\ReShade`, for each Wine user.
fn shader_cache_dirs(install: &FfxivInstall) -> Vec<PathBuf> {
    let Ok(users) = std::fs::read_dir(install.prefix.join("drive_c/users")) else {
        return Vec::new();
    };
    users
        .flatten()
        .map(|user| user.path().join("AppData/Local/Temp/ReShade"))
        .filter(|dir| dir.is_dir())
        .collect()
}
