//! `lzshade install`: d3dcompiler_47, ReShade and gposingway in one go.
//!
//! Running it again is safe: it only replaces what's out of date, so it also
//! works as an update until `lzshade update` exists.

use std::path::PathBuf;

use anyhow::{Result, bail};

use crate::game::{self, FfxivInstall};
use crate::gposingway::{self, PACK_DIRS};
use crate::report::Reporter;
use crate::reshade::{self, Installed};
use crate::state::State;
use crate::{d3dcompiler, fsutil};

#[derive(Debug, Default, Clone)]
pub struct Options {
    /// Reinstall ReShade and gposingway even if they're up to date.
    pub force: bool,
    /// Use this ReShade version instead of the latest on reshade.me.
    pub reshade_version: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Summary {
    pub d3dcompiler: d3dcompiler::Outcome,
    pub reshade_version: String,
    pub reshade_changed: bool,
    pub gposingway_version: String,
    pub gposingway_changed: bool,
    pub files_extracted: usize,
    /// Whether gposingway's ReShade.ini was written (false: an existing one was kept).
    pub wrote_ini: bool,
    /// Where replaced files in the game folder were moved.
    pub backup: Option<PathBuf>,
}

pub fn run(install: &FfxivInstall, options: &Options, reporter: &dyn Reporter) -> Result<Summary> {
    let game_dir = install.game_dir();
    if !install.exe().is_file() {
        bail!(
            "ffxiv_dx11.exe isn't in {}; check the game path",
            game_dir.display()
        );
    }
    if game::is_running() {
        bail!("FFXIV is running; close it before installing");
    }
    let mut state = State::load()?;

    reporter.step("Checking d3dcompiler_47.dll in the Wine prefix");
    let d3dcompiler = d3dcompiler::install(install, reporter)?;
    if let d3dcompiler::Outcome::Installed { backup } = &d3dcompiler {
        state.d3dcompiler_installed = true;
        if backup.is_some() {
            state.d3dcompiler_backup = backup.clone();
        }
        state.save()?;
    }

    reporter.step("Checking the latest ReShade and gposingway versions");
    let reshade_version = match &options.reshade_version {
        Some(version) => version.clone(),
        None => reshade::fetch_latest_version()?,
    };
    let defs = gposingway::fetch_definitions()?;

    let current_reshade = match reshade::installed(&game_dir)? {
        Installed::Reshade { version } => version,
        Installed::Missing | Installed::Other => None,
    };
    let reshade_changed =
        options.force || current_reshade.as_deref() != Some(reshade_version.as_str());
    let gposingway_changed = options.force
        || state.game_dir.as_deref() != Some(game_dir.as_path())
        || state.gposingway_version.as_deref() != Some(defs.version.as_str())
        || !PACK_DIRS.iter().all(|dir| game_dir.join(dir).is_dir());
    let need_ini = game_dir.join("ReShade.ini").symlink_metadata().is_err();

    // Download everything before touching the game folder, so a failed
    // download leaves the current install as it was.
    let reshade_dll = if reshade_changed {
        Some(reshade::fetch_dll(&reshade_version, reporter)?)
    } else {
        None
    };
    let package = if gposingway_changed || need_ini {
        Some(gposingway::fetch_package(&defs, reporter)?)
    } else {
        None
    };

    let mut to_replace = Vec::new();
    if reshade_changed {
        to_replace.push(reshade::DLL_NAME);
    }
    if gposingway_changed {
        to_replace.extend(PACK_DIRS);
    }
    let backup = fsutil::move_aside(&game_dir, &to_replace)?;

    if let Some(dll) = &reshade_dll {
        reporter.step(&format!("Installing ReShade {reshade_version} as dxgi.dll"));
        reshade::install_dll(&game_dir, dll)?;
    }
    state.reshade_version = Some(reshade_version.clone());

    let mut files_extracted = 0;
    let mut wrote_ini = false;
    if let Some(zip) = &package {
        if gposingway_changed {
            files_extracted = gposingway::extract_pack(zip, &game_dir, &defs, reporter)?;
            state.gposingway_version = Some(defs.version.clone());
        }
        wrote_ini = gposingway::write_ini_if_missing(zip, &game_dir)?;
    }

    state.game_dir = Some(game_dir);
    state.save()?;

    Ok(Summary {
        d3dcompiler,
        reshade_version,
        reshade_changed,
        gposingway_version: defs.version,
        gposingway_changed,
        files_extracted,
        wrote_ini,
        backup,
    })
}
