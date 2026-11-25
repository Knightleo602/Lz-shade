//! `lzshade install` and `lzshade update`: d3dcompiler_47, ReShade and gposingway.
//!
//! Both work in two steps. [`plan`] compares what's installed with the
//! latest versions, which only fetches reshade.me's front page and
//! gposingway's definitions file. [`apply`] then downloads what's needed and
//! changes the game folder. `lzshade update --check` stops after the plan.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};

use crate::game::{self, FfxivInstall};
use crate::gposingway::{self, Definitions, PACK_DIRS};
use crate::report::Reporter;
use crate::reshade::{self, Installed};
use crate::state::State;
use crate::wine::DllKind;
use crate::{d3dcompiler, fsutil};

/// Which ReShade version to install.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum ReshadeChoice {
    /// The latest on reshade.me.
    #[default]
    Latest,
    /// This version. Updates stay on it until an install without a version.
    Pin(String),
    /// What the last install chose: its pinned version, or else the latest.
    AsBefore,
}

#[derive(Debug, Default, Clone)]
pub struct Options {
    /// Reinstall ReShade and gposingway even if they're up to date.
    pub force: bool,
    pub reshade: ReshadeChoice,
}

/// What one part of the install needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Nothing: it's up to date.
    Keep,
    /// lzshade hasn't installed it yet.
    Install,
    /// Another version is installed. `from` is `None` when it can't be read.
    Change { from: Option<String> },
    /// lzshade installed it, but it has since gone missing or been replaced.
    Repair,
    /// It's up to date, but a reinstall was asked for.
    Reinstall,
}

impl Action {
    pub fn is_needed(&self) -> bool {
        *self != Action::Keep
    }
}

/// What an install or update will do, worked out before anything is
/// downloaded or changed.
#[derive(Debug, Clone)]
pub struct Plan {
    pub d3dcompiler: Action,
    /// The ReShade version the game folder should have.
    pub reshade_version: String,
    /// Whether `reshade_version` is a pinned version rather than the latest.
    pub reshade_pinned: bool,
    /// The latest version on reshade.me, when it was looked up.
    pub reshade_latest: Option<String>,
    pub reshade: Action,
    pub gposingway_version: String,
    pub gposingway: Action,
    /// There's no ReShade.ini, so gposingway's will be written.
    pub write_ini: bool,
    defs: Definitions,
}

impl Plan {
    pub fn is_up_to_date(&self) -> bool {
        !self.d3dcompiler.is_needed()
            && !self.reshade.is_needed()
            && !self.gposingway.is_needed()
            && !self.write_ini
    }
}

/// Works out what an install with `options` would change.
pub fn plan(install: &FfxivInstall, options: &Options, reporter: &dyn Reporter) -> Result<Plan> {
    let game_dir = install.game_dir();
    if !install.exe().is_file() {
        bail!(
            "ffxiv_dx11.exe isn't in {}; check the game path",
            game_dir.display()
        );
    }
    let state = State::load()?;
    let installed_here = state.game_dir.as_deref() == Some(game_dir.as_path());

    let d3dcompiler = d3dcompiler_action(
        d3dcompiler::status(install).context("checking d3dcompiler_47.dll")?,
        installed_here && state.owns_d3dcompiler(),
    );

    reporter.step("Checking the latest ReShade and gposingway versions");
    let (reshade_version, reshade_pinned, reshade_latest) =
        match pinned_version(&options.reshade, &state, installed_here) {
            Some(version) => {
                if !reshade::is_version(&version) {
                    bail!("{version:?} isn't a ReShade version number");
                }
                // Only to say whether a newer one is out, so a failure here
                // shouldn't stop the update.
                let latest = (options.reshade == ReshadeChoice::AsBefore)
                    .then(|| reshade::fetch_latest_version().ok())
                    .flatten();
                (version, true, latest)
            }
            None => {
                let latest = reshade::fetch_latest_version()?;
                (latest.clone(), false, Some(latest))
            }
        };
    let defs = gposingway::fetch_definitions()?;

    let reshade = reshade_action(
        &reshade::installed(&game_dir)?,
        &reshade_version,
        installed_here && state.reshade_version.is_some(),
        options.force,
    );
    let gposingway = gposingway_action(
        state
            .gposingway_version
            .as_deref()
            .filter(|_| installed_here),
        &defs.version,
        PACK_DIRS.iter().all(|dir| game_dir.join(dir).is_dir()),
        options.force,
    );
    let write_ini = game_dir.join("ReShade.ini").symlink_metadata().is_err();

    Ok(Plan {
        d3dcompiler,
        reshade_version,
        reshade_pinned,
        reshade_latest,
        reshade,
        gposingway_version: defs.version.clone(),
        gposingway,
        write_ini,
        defs,
    })
}

/// Works out what `lzshade update` would change: the same as an install that
/// keeps any pinned ReShade version, but only where lzshade already installed.
pub fn plan_update(install: &FfxivInstall, reporter: &dyn Reporter) -> Result<Plan> {
    let game_dir = install.game_dir();
    match State::load()?.game_dir {
        Some(dir) if dir == game_dir => {}
        Some(dir) => bail!(
            "lzshade installed into {}, not {}; run `lzshade install` to install here",
            dir.display(),
            game_dir.display()
        ),
        None => bail!("lzshade hasn't installed anything yet; run `lzshade install` first"),
    }
    let options = Options {
        force: false,
        reshade: ReshadeChoice::AsBefore,
    };
    plan(install, &options, reporter)
}

#[derive(Debug, Clone)]
pub struct Summary {
    pub d3dcompiler: d3dcompiler::Outcome,
    pub files_extracted: usize,
    /// Whether gposingway's ReShade.ini was written (false: an existing one was kept).
    pub wrote_ini: bool,
    /// Where replaced files in the game folder were moved.
    pub backup: Option<PathBuf>,
}

/// Carries out a plan and records the result.
///
/// Everything is downloaded before the game folder is touched, so a failed
/// download leaves the current install as it was.
pub fn apply(install: &FfxivInstall, plan: &Plan, reporter: &dyn Reporter) -> Result<Summary> {
    if !plan.is_up_to_date() && game::is_running() {
        bail!("FFXIV is running; close it and try again");
    }
    let game_dir = install.game_dir();
    let mut state = State::load()?;

    let d3dcompiler = if plan.d3dcompiler.is_needed() {
        reporter.step("Installing the native d3dcompiler_47.dll in the Wine prefix");
        let outcome = d3dcompiler::install(install, reporter)?;
        if let d3dcompiler::Outcome::Installed { backup } = &outcome {
            state.d3dcompiler_installed = true;
            if backup.is_some() {
                state.d3dcompiler_backup = backup.clone();
            }
            state.save()?;
        }
        outcome
    } else {
        d3dcompiler::Outcome::AlreadyNative
    };

    let reshade_dll = if plan.reshade.is_needed() {
        Some(reshade::fetch_dll(&plan.reshade_version, reporter)?)
    } else {
        None
    };
    let package = if plan.gposingway.is_needed() || plan.write_ini {
        Some(gposingway::fetch_package(&plan.defs, reporter)?)
    } else {
        None
    };

    let mut to_replace = Vec::new();
    if plan.reshade.is_needed() {
        to_replace.push(reshade::DLL_NAME);
    }
    if plan.gposingway.is_needed() {
        to_replace.extend(PACK_DIRS);
    }
    let backup = fsutil::move_aside(&game_dir, &to_replace)?;

    if let Some(dll) = &reshade_dll {
        reporter.step(&format!(
            "Installing ReShade {} as dxgi.dll",
            plan.reshade_version
        ));
        reshade::install_dll(&game_dir, dll)?;
    }

    let mut files_extracted = 0;
    let mut wrote_ini = false;
    if let Some(zip) = &package {
        if plan.gposingway.is_needed() {
            files_extracted = gposingway::extract_pack(zip, &game_dir, &plan.defs, reporter)?;
        }
        if plan.write_ini {
            wrote_ini = gposingway::write_ini_if_missing(zip, &game_dir)?;
        }
    }

    state.game_dir = Some(game_dir);
    state.reshade_version = Some(plan.reshade_version.clone());
    state.reshade_pinned = plan.reshade_pinned;
    state.gposingway_version = Some(plan.gposingway_version.clone());
    state.save()?;

    Ok(Summary {
        d3dcompiler,
        files_extracted,
        wrote_ini,
        backup,
    })
}

/// The ReShade version to stay on, or `None` to take the latest.
fn pinned_version(choice: &ReshadeChoice, state: &State, installed_here: bool) -> Option<String> {
    match choice {
        ReshadeChoice::Latest => None,
        ReshadeChoice::Pin(version) => Some(version.clone()),
        ReshadeChoice::AsBefore => state
            .reshade_version
            .clone()
            .filter(|_| installed_here && state.reshade_pinned),
    }
}

/// `owned`: lzshade installed the native DLL into this prefix before.
fn d3dcompiler_action(found: DllKind, owned: bool) -> Action {
    match (found, owned) {
        (DllKind::Native, _) => Action::Keep,
        // Usually Wine putting its own copy back after XIVLauncher updated it.
        (_, true) => Action::Repair,
        (_, false) => Action::Install,
    }
}

/// `installed_before`: lzshade's records show it installed ReShade here.
fn reshade_action(found: &Installed, target: &str, installed_before: bool, force: bool) -> Action {
    match found {
        Installed::Reshade {
            version: Some(version),
        } if version == target => {
            if force {
                Action::Reinstall
            } else {
                Action::Keep
            }
        }
        Installed::Reshade { version } => Action::Change {
            from: version.clone(),
        },
        Installed::Missing | Installed::Other if installed_before => Action::Repair,
        Installed::Missing | Installed::Other => Action::Install,
    }
}

/// `recorded`: the version lzshade last installed into this game folder.
fn gposingway_action(
    recorded: Option<&str>,
    latest: &str,
    files_present: bool,
    force: bool,
) -> Action {
    match recorded {
        None => Action::Install,
        Some(version) if version != latest => Action::Change {
            from: Some(version.to_owned()),
        },
        Some(_) if !files_present => Action::Repair,
        Some(_) if force => Action::Reinstall,
        Some(_) => Action::Keep,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reshade(version: &str) -> Installed {
        Installed::Reshade {
            version: Some(version.to_owned()),
        }
    }

    #[test]
    fn reshade_actions() {
        assert_eq!(
            reshade_action(&reshade("6.8.0"), "6.8.0", true, false),
            Action::Keep
        );
        assert_eq!(
            reshade_action(&reshade("6.8.0"), "6.8.0", true, true),
            Action::Reinstall
        );
        assert_eq!(
            reshade_action(&reshade("6.7.3"), "6.8.0", true, false),
            Action::Change {
                from: Some("6.7.3".into())
            }
        );
        assert_eq!(
            reshade_action(&Installed::Reshade { version: None }, "6.8.0", false, false),
            Action::Change { from: None }
        );
        assert_eq!(
            reshade_action(&Installed::Missing, "6.8.0", true, false),
            Action::Repair
        );
        assert_eq!(
            reshade_action(&Installed::Other, "6.8.0", true, false),
            Action::Repair
        );
        assert_eq!(
            reshade_action(&Installed::Missing, "6.8.0", false, false),
            Action::Install
        );
    }

    #[test]
    fn gposingway_actions() {
        assert_eq!(
            gposingway_action(None, "8.3.1", true, false),
            Action::Install
        );
        assert_eq!(
            gposingway_action(Some("8.3.0"), "8.3.1", true, false),
            Action::Change {
                from: Some("8.3.0".into())
            }
        );
        assert_eq!(
            gposingway_action(Some("8.3.1"), "8.3.1", false, false),
            Action::Repair
        );
        assert_eq!(
            gposingway_action(Some("8.3.1"), "8.3.1", true, true),
            Action::Reinstall
        );
        assert_eq!(
            gposingway_action(Some("8.3.1"), "8.3.1", true, false),
            Action::Keep
        );
    }

    #[test]
    fn d3dcompiler_actions() {
        assert_eq!(d3dcompiler_action(DllKind::Native, true), Action::Keep);
        assert_eq!(
            d3dcompiler_action(DllKind::WineBuiltin, true),
            Action::Repair
        );
        assert_eq!(d3dcompiler_action(DllKind::Missing, true), Action::Repair);
        assert_eq!(
            d3dcompiler_action(DllKind::WinePlaceholder, false),
            Action::Install
        );
    }

    #[test]
    fn updates_keep_a_pinned_version() {
        let pinned = State {
            reshade_version: Some("6.7.3".into()),
            reshade_pinned: true,
            ..State::default()
        };
        let unpinned = State {
            reshade_pinned: false,
            ..pinned.clone()
        };
        let as_before = ReshadeChoice::AsBefore;

        assert_eq!(
            pinned_version(&as_before, &pinned, true).as_deref(),
            Some("6.7.3")
        );
        assert_eq!(pinned_version(&as_before, &unpinned, true), None);
        // A record for another game folder doesn't count.
        assert_eq!(pinned_version(&as_before, &pinned, false), None);
        // An install without a version goes back to the latest.
        assert_eq!(pinned_version(&ReshadeChoice::Latest, &pinned, true), None);
        assert_eq!(
            pinned_version(&ReshadeChoice::Pin("6.6.2".into()), &unpinned, true).as_deref(),
            Some("6.6.2")
        );
    }
}
