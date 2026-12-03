//! `lzshade uninstall`: take out what `lzshade install` put in.
//!
//! By default ReShade's files are moved into the game folder's backup folder,
//! so an uninstall can be undone by hand. With `purge` they're deleted, along
//! with every backup, lzshade's downloads and ReShade's compiled-shader cache.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use crate::backups::{self, Backup};
use crate::d3dcompiler::{self, Removal};
use crate::game::GameInstall;
use crate::hooks::{self, Hook};
use crate::packs::Pack;
use crate::report::Reporter;
use crate::reshade::{self, Installed};
use crate::state::State;
use crate::{addon, fsutil, paths, platform, repos};

/// ReShade's files in the game folder, including ones ReShade writes itself,
/// after its DLL (under the name lzshade recorded) and lzshade's add-ons.
/// The game's packs' folders are added to these. Screenshots are
/// deliberately not here.
const GAME_FILES: [&str; 4] = [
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
    /// The game folder has a DLL under ReShade's recorded name (like
    /// `dxgi.dll`) that isn't ReShade; it's left alone.
    pub foreign_dll: Option<String>,
    /// Extra files and folders deleted by a purge.
    pub purge_dirs: Vec<PathBuf>,
    /// Folders a purge would delete but keeps, since they hold files lzshade
    /// didn't put there.
    pub kept_dirs: Vec<PathBuf>,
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

    // Without a record of installing here, these could be someone else's
    // ReShade setup, so they're only touched after an lzshade install.
    let (game_files, foreign_dll) = if installed_here {
        game_files(&game_dir, &state, &install.packs)?
    } else {
        (Vec::new(), None)
    };

    let other_games: Vec<String> = State::all()?
        .into_keys()
        .filter(|id| *id != install.id)
        .collect();
    let mut purge_dirs = Vec::new();
    let mut kept_dirs = Vec::new();
    let mut data_dir = None;
    if options.purge {
        purge_dirs.push(game_dir.join(backups::DIR));
        // Downloads, the add-on's copy of lzshade and the other games'
        // records live here, so they only go with the last game. Only
        // lzshade's own entries are deleted: `LZSHADE_DATA_DIR` can point
        // at a folder that holds other things too, even its own `bin`.
        if other_games.is_empty() {
            let dir = paths::data_dir()?;
            for name in paths::DATA_ENTRIES {
                let path = dir.join(name);
                if holds_only_lzshade_files(&path) {
                    purge_dirs.push(path);
                } else {
                    kept_dirs.push(path);
                }
            }
            data_dir = Some(dir);
        }
        purge_dirs.extend(platform::reshade_cache_dirs(install.prefix.as_deref()));
        purge_dirs.retain(|dir| dir.symlink_metadata().is_ok());
    }

    Ok(Plan {
        installed_here,
        game_files,
        foreign_dll,
        purge_dirs,
        kept_dirs,
        data_dir,
        other_games,
    })
}

/// What an uninstall takes out of `game_dir` for a game whose install
/// record is `state` and which gets `packs`: ReShade's DLL under the name
/// it was installed as, either of lzshade's add-ons, ReShade's own files and
/// the packs' folders and files. Also says when the DLL under ReShade's
/// name isn't ReShade, which is left alone.
fn game_files(
    game_dir: &Path,
    state: &State,
    packs: &[Pack],
) -> Result<(Vec<PathBuf>, Option<String>)> {
    let reshade_dll = state.reshade_dll_name();
    let mut names: Vec<&str> = reshade_dll.into_iter().collect();
    names.extend(addon::FILE_NAMES);
    names.extend(addon::OLD_FILE_NAMES);
    names.extend(GAME_FILES);
    for pack in packs {
        for name in pack.folders.iter().chain(&pack.if_missing) {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
    }
    let mut files = Vec::new();
    let mut foreign_dll = None;
    for name in names {
        let path = game_dir.join(name);
        if path.symlink_metadata().is_err() {
            continue;
        }
        if Some(name) == reshade_dll
            && !matches!(
                reshade::installed(game_dir, name)?,
                Installed::Reshade { .. }
            )
        {
            foreign_dll = Some(name.to_owned());
            continue;
        }
        files.push(path);
    }
    // Left behind only by an update that was cut short.
    let staging = game_dir.join(fsutil::STAGING_DIR);
    if staging.symlink_metadata().is_ok() {
        files.push(staging);
    }
    Ok((files, foreign_dll))
}

/// Whether one of [`paths::DATA_ENTRIES`] holds only what lzshade puts
/// there: for `bin`, its copy of itself; for `cache`, downloads, with
/// GitHub repos' in `repos`; for `backups`, a folder per game of Wine DLLs.
fn holds_only_lzshade_files(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    if !path.is_dir() {
        return !matches!(name, Some("bin" | "cache" | "backups" | "locks"));
    }
    match name {
        Some("bin") => every_entry(path, |_, name, is_dir| {
            !is_dir && name == platform::BINARY_NAME
        }),
        Some("cache") => every_entry(path, |path, name, is_dir| {
            if is_dir {
                name == "repos"
                    && every_entry(path, |_, name, is_dir| !is_dir && name.ends_with(".zip"))
            } else {
                is_download(name)
            }
        }),
        Some("backups") => every_entry(path, |path, _, is_dir| {
            is_dir && every_entry(path, |_, name, is_dir| !is_dir && name.ends_with(".wine"))
        }),
        Some("locks") => every_entry(path, |_, name, is_dir| !is_dir && name.ends_with(".lock")),
        _ => false,
    }
}

/// Whether `ours(path, name, is_dir)` holds for everything in `dir`, the
/// name without the suffix of a download or write lzshade didn't finish.
fn every_entry(dir: &Path, ours: impl Fn(&Path, &str, bool) -> bool) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries.into_iter().all(|entry| {
        let Ok(entry) = entry else {
            return false;
        };
        let Ok(kind) = entry.file_type() else {
            return false;
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return false;
        };
        let name = [".part", ".lzshade-tmp", ".old"]
            .iter()
            .find_map(|suffix| name.strip_suffix(suffix))
            .unwrap_or(name);
        ours(&entry.path(), name, kind.is_dir())
    })
}

/// The names lzshade's downloads have in its cache: zips (packs, and
/// Firefox for its d3dcompiler_47), the d3dcompiler_47 DLL, and ReShade's
/// DLLs and installers.
fn is_download(name: &str) -> bool {
    name.ends_with(".zip")
        || name == d3dcompiler::DLL_NAME
        || (name.starts_with("ReShade") && (name.ends_with(".dll") || name.ends_with(".exe")))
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
    let d3dcompiler = if plan.installed_here && state.d3dcompiler_installed {
        reporter.step("Restoring Wine's d3dcompiler_47.dll");
        d3dcompiler::uninstall(
            install,
            state.d3dcompiler_installed,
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

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::pe::Bitness;
    use crate::pe::tests::fake_dll;

    fn names(files: &[PathBuf]) -> Vec<String> {
        files
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn takes_out_the_dll_it_recorded_and_leaves_others() {
        let game =
            std::env::temp_dir().join(format!("lzshade-test-uninstall-{}", std::process::id()));
        let _ = fs::remove_dir_all(&game);
        fs::create_dir_all(&game).unwrap();
        let reshade = fake_dll("ReShade", "6.8.0", Bitness::Bits32);
        fs::write(game.join("d3d9.dll"), &reshade).unwrap();
        // DXVK's, say: not ReShade, and not the name lzshade recorded.
        fs::write(
            game.join("dxgi.dll"),
            fake_dll("DXVK", "2.6", Bitness::Bits32),
        )
        .unwrap();
        fs::write(game.join("lzshade.addon32"), "add-on").unwrap();
        fs::write(game.join("ReShade.ini"), "").unwrap();

        let d3d9 = State {
            reshade_version: Some("6.8.0".into()),
            reshade_dll: Some("d3d9.dll".into()),
            bits: Some(Bitness::Bits32),
            ..State::default()
        };
        let (files, foreign) = game_files(&game, &d3d9, &[]).unwrap();
        assert_eq!(
            names(&files),
            ["d3d9.dll", "lzshade.addon32", "ReShade.ini"]
        );
        assert_eq!(foreign, None);

        // A dxgi.dll that isn't ReShade stays, even where lzshade installed
        // ReShade as dxgi.dll.
        let dxgi = State {
            reshade_dll: Some("dxgi.dll".into()),
            ..d3d9
        };
        let (files, foreign) = game_files(&game, &dxgi, &[]).unwrap();
        assert_eq!(names(&files), ["lzshade.addon32", "ReShade.ini"]);
        assert_eq!(foreign.as_deref(), Some("dxgi.dll"));
        fs::remove_dir_all(&game).unwrap();
    }

    #[test]
    fn a_purge_only_takes_folders_holding_nothing_but_lzshades_files() {
        let dir = std::env::temp_dir().join(format!("lzshade-test-purge-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let write = |name: &str| {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        };
        write(&format!("bin/{}", platform::BINARY_NAME));
        write(&format!("bin/{}.old", platform::BINARY_NAME));
        write("cache/ReShade64-6.7.3-Addon.dll");
        write("cache/d3dcompiler_47.dll");
        write("cache/gposingway-8.3.1.zip");
        write("cache/sweetfx-2.0.zip.part");
        write("cache/repos/fxshaders-0123456789abcdef0123456789abcdef01234567.zip");
        write("backups/ffxiv/d3dcompiler_47.dll.wine");
        write("locks/ffxiv.lock");
        let ours = |name: &str| holds_only_lzshade_files(&dir.join(name));
        assert!(ours("bin") && ours("cache") && ours("backups") && ours("locks"));
        assert!(ours("state.json") && ours("missing"));

        write("bin/my-tool");
        write("cache/browser/index");
        write("backups/photos.tar");
        write("locks/notes.txt");
        assert!(!ours("bin") && !ours("cache") && !ours("backups") && !ours("locks"));
        let _ = fs::remove_dir_all(&dir);
    }
}
