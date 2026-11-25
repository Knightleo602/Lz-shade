//! `lzshade install` and `lzshade update`: d3dcompiler_47, ReShade and gposingway.
//!
//! Both work in two steps. [`plan`] compares what's installed with the
//! latest versions, which only fetches reshade.me's front page and
//! gposingway's definitions file. [`apply`] then downloads what's needed and
//! changes the game folder. `lzshade update --check` stops after the plan.
//!
//! When the add-on runs an update as the game starts, [`Plan::defer_uncached`]
//! holds back anything that would need a download, [`download`] fetches it
//! in the background, and the next start installs it.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};

use crate::game::{self, FfxivInstall};
use crate::gposingway::{self, Definitions, PACK_DIRS};
use crate::report::Reporter;
use crate::repos::{self, Repo};
use crate::reshade::{self, Installed};
use crate::state::State;
use crate::wine::DllKind;
use crate::{addon, d3dcompiler, fsutil};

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
    /// lzshade's ReShade add-on, the copy of lzshade it runs and its
    /// settings in ReShade.ini.
    pub addon: Action,
    /// The game runs in a different Wine prefix from the one lzshade
    /// installed d3dcompiler_47 into, so that prefix is left alone.
    pub other_prefix: bool,
    /// The extra shader repositories, in the order they were added.
    pub repos: Vec<RepoPlan>,
    /// ReShade.ini's search paths don't include the repos' folder yet.
    pub repo_search_paths: bool,
    defs: Definitions,
}

/// What one extra shader repository needs.
#[derive(Debug, Clone)]
pub struct RepoPlan {
    pub repo: Repo,
    /// The commit to install, or `None` when GitHub couldn't be asked.
    pub commit: Option<String>,
    pub action: Action,
    /// Why the repo couldn't be checked. It's left as it is meanwhile.
    pub error: Option<String>,
}

impl Plan {
    pub fn is_up_to_date(&self) -> bool {
        !self.d3dcompiler.is_needed()
            && !self.reshade.is_needed()
            && !self.gposingway.is_needed()
            && !self.write_ini
            && !self.addon.is_needed()
            && !self.repo_search_paths
            && self.repos.iter().all(|repo| !repo.action.is_needed())
    }

    /// Holds back every part whose download isn't in lzshade's cache yet,
    /// and names what was held back. What's left installs without
    /// downloading anything.
    pub fn defer_uncached(&mut self) -> Vec<String> {
        let mut deferred = Vec::new();
        if self.d3dcompiler.is_needed() && !d3dcompiler::is_cached() {
            self.d3dcompiler = Action::Keep;
            deferred.push("d3dcompiler_47".to_owned());
        }
        if self.reshade.is_needed() && !reshade::is_cached(&self.reshade_version) {
            self.reshade = Action::Keep;
            deferred.push(format!("ReShade {}", self.reshade_version));
        }
        if (self.gposingway.is_needed() || self.write_ini)
            && !gposingway::is_package_cached(&self.defs)
        {
            self.gposingway = Action::Keep;
            self.write_ini = false;
            deferred.push(format!("gposingway {}", self.gposingway_version));
        }
        for plan in &mut self.repos {
            if let (true, Some(commit)) = (plan.action.is_needed(), &plan.commit)
                && !repos::is_cached(&plan.repo, commit)
            {
                plan.action = Action::Keep;
                deferred.push(plan.repo.name.clone());
            }
        }
        deferred
    }
}

#[derive(Debug, Default, Clone)]
pub struct ApplyOptions {
    /// Called from inside the starting game by lzshade's add-on, so the
    /// running game is expected. ReShade hasn't read the shaders yet, and a
    /// replaced dxgi.dll is used from the next start.
    pub from_game: bool,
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
    let installed_here = state
        .game_dir
        .as_deref()
        .is_some_and(|dir| fsutil::same_path(dir, &game_dir));
    let other_prefix = installed_here
        && state
            .prefix
            .as_deref()
            .is_some_and(|prefix| !fsutil::same_path(prefix, &install.prefix));

    let d3dcompiler = d3dcompiler_action(
        d3dcompiler::status(install).context("checking d3dcompiler_47.dll")?,
        installed_here && !other_prefix && state.owns_d3dcompiler(),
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
    let gposingway = version_action(
        state
            .gposingway_version
            .as_deref()
            .filter(|_| installed_here),
        &defs.version,
        PACK_DIRS.iter().all(|dir| game_dir.join(dir).is_dir()),
        options.force,
    );
    let write_ini = game_dir.join("ReShade.ini").symlink_metadata().is_err();

    let config = repos::Config::load()?;
    if !config.repos.is_empty() {
        reporter.step("Checking the shader repositories");
    }
    let repos: Vec<RepoPlan> = config
        .repos
        .into_iter()
        .map(|repo| {
            let recorded = state
                .repos
                .get(&repo.name)
                .filter(|_| installed_here)
                .map(String::as_str);
            match repos::latest_commit(&repo) {
                Ok(commit) => RepoPlan {
                    action: version_action(
                        recorded,
                        &commit,
                        repos::is_present(&game_dir, &repo.name),
                        options.force,
                    ),
                    commit: Some(commit),
                    error: None,
                    repo,
                },
                Err(err) => RepoPlan {
                    repo,
                    commit: None,
                    action: Action::Keep,
                    error: Some(format!("{err:#}")),
                },
            }
        })
        .collect();
    let repo_search_paths = !repos.is_empty() && !repos::has_search_paths(&game_dir)?;

    Ok(Plan {
        d3dcompiler,
        reshade_version,
        reshade_pinned,
        reshade_latest,
        reshade,
        gposingway_version: defs.version.clone(),
        gposingway,
        write_ini,
        addon: addon::action(&game_dir)?,
        other_prefix,
        repos,
        repo_search_paths,
        defs,
    })
}

/// Works out what `lzshade update` would change: the same as an install that
/// keeps any pinned ReShade version, but only where lzshade already installed.
pub fn plan_update(install: &FfxivInstall, reporter: &dyn Reporter) -> Result<Plan> {
    let game_dir = install.game_dir();
    match State::load()?.game_dir {
        Some(dir) if fsutil::same_path(&dir, &game_dir) => {}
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
    let mut plan = plan(install, &options, reporter)?;
    // Updates only look after the prefix lzshade installed into; another
    // one (say Proton's, when the game starts from Steam's own launcher)
    // is left as it is.
    if plan.other_prefix {
        plan.d3dcompiler = Action::Keep;
    }
    Ok(plan)
}

/// Works out what the add-on's update at game start would change. Like
/// [`plan_update`], but d3dcompiler_47 is only touched in the prefix lzshade
/// recorded installing into, since an older install didn't record one.
pub fn plan_launch(install: &FfxivInstall, reporter: &dyn Reporter) -> Result<Plan> {
    let mut plan = plan_update(install, reporter)?;
    if State::load()?.prefix.is_none() {
        plan.d3dcompiler = Action::Keep;
    }
    Ok(plan)
}

/// Downloads everything `plan` needs into lzshade's cache without touching
/// the game, so a later [`apply`] needs no downloads.
pub fn download(plan: &Plan, reporter: &dyn Reporter) -> Result<()> {
    if plan.d3dcompiler.is_needed() {
        d3dcompiler::fetch(reporter)?;
    }
    if plan.reshade.is_needed() {
        reshade::fetch_dll(&plan.reshade_version, reporter)?;
    }
    if plan.gposingway.is_needed() || plan.write_ini {
        gposingway::fetch_package(&plan.defs, reporter)?;
    }
    for repo in &plan.repos {
        if let (true, Some(commit)) = (repo.action.is_needed(), &repo.commit) {
            repos::fetch(&repo.repo, commit, reporter)?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct Summary {
    pub d3dcompiler: d3dcompiler::Outcome,
    pub files_extracted: usize,
    /// Whether gposingway's ReShade.ini was written (false: an existing one was kept).
    pub wrote_ini: bool,
    /// Where replaced files in the game folder were moved.
    pub backup: Option<PathBuf>,
    /// Shader repositories installed or updated, by name.
    pub repos_installed: Vec<String>,
}

/// Carries out a plan and records the result.
///
/// Everything is downloaded before the game folder is touched, so a failed
/// download leaves the current install as it was. Then it goes lzshade's
/// own add-on, the shaders (gposingway, then extra repos), then ReShade and
/// its compiler; at game start the add-on holds ReShade's first shader load
/// until all of it is done.
pub fn apply(
    install: &FfxivInstall,
    plan: &Plan,
    options: &ApplyOptions,
    reporter: &dyn Reporter,
) -> Result<Summary> {
    if !plan.is_up_to_date() && !options.from_game && game::is_running() {
        bail!("FFXIV is running; close it and try again");
    }
    let game_dir = install.game_dir();
    let mut state = State::load()?;

    if plan.d3dcompiler.is_needed() {
        d3dcompiler::fetch(reporter)?;
    }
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
    let mut repo_zips = Vec::new();
    for repo in &plan.repos {
        if let (true, Some(commit)) = (repo.action.is_needed(), &repo.commit) {
            repo_zips.push((repo, commit, repos::fetch(&repo.repo, commit, reporter)?));
        }
    }

    let mut backup = None;

    // ReShade.ini first, since the add-on's settings go in it.
    let mut wrote_ini = false;
    if let (true, Some(zip)) = (plan.write_ini, &package) {
        wrote_ini = gposingway::write_ini_if_missing(zip, &game_dir)?;
    }

    // lzshade itself: the add-on and the copy of lzshade it runs.
    if plan.addon.is_needed() {
        reporter.step("Updating lzshade's ReShade add-on");
        addon::install(&game_dir)?;
    }

    // The shaders. Unpacked aside and swapped in, so being cut short
    // leaves the previous ones in place.
    let mut files_extracted = 0;
    if let (true, Some(zip)) = (plan.gposingway.is_needed(), &package) {
        let staging = fsutil::fresh_staging(&game_dir)?;
        files_extracted = gposingway::extract_pack(zip, &staging, &plan.defs, reporter)?;
        fsutil::swap_in(&staging, &game_dir, &PACK_DIRS, &mut backup)?;
        fsutil::remove_path(&staging)?;
        // Recorded only once the files are in: a held-back download keeps
        // the old version on record, so the next update still installs it.
        state.gposingway_version = Some(plan.gposingway_version.clone());
        state.save()?;
    }

    let mut repos_installed = Vec::new();
    for (repo, commit, zip) in &repo_zips {
        repos::extract(zip, &game_dir, &repo.repo.name, reporter)?;
        state
            .repos
            .insert(repo.repo.name.clone(), (*commit).clone());
        repos_installed.push(repo.repo.name.clone());
    }
    if plan.repo_search_paths || !repos_installed.is_empty() {
        repos::add_search_paths(&game_dir)?;
    }
    state
        .repos
        .retain(|name, _| plan.repos.iter().any(|repo| repo.repo.name == *name));

    // ReShade and the compiler it uses. From inside the game the running
    // ReShade is already loaded, so a new one takes over at the next start.
    if let Some(dll) = &reshade_dll {
        reporter.step(&format!(
            "Installing ReShade {} as dxgi.dll",
            plan.reshade_version
        ));
        fsutil::move_aside_into(&game_dir, &[reshade::DLL_NAME], &mut backup)?;
        reshade::install_dll(&game_dir, dll)?;
    }

    let d3dcompiler = if plan.d3dcompiler.is_needed() {
        reporter.step("Installing the native d3dcompiler_47.dll in the Wine prefix");
        let outcome = d3dcompiler::install(install, reporter)?;
        if let d3dcompiler::Outcome::Installed { backup } = &outcome {
            state.d3dcompiler_installed = true;
            state.prefix = Some(install.prefix.clone());
            if backup.is_some() {
                state.d3dcompiler_backup = backup.clone();
            }
        }
        outcome
    } else {
        d3dcompiler::Outcome::AlreadyNative
    };

    state.game_dir = Some(game_dir);
    state.reshade_version = Some(plan.reshade_version.clone());
    state.reshade_pinned = plan.reshade_pinned;
    // From inside the game, the prefix could be one lzshade never set up.
    if state.prefix.is_none() && !options.from_game {
        state.prefix = Some(install.prefix.clone());
    }
    state.save()?;

    Ok(Summary {
        d3dcompiler,
        files_extracted,
        wrote_ini,
        backup,
        repos_installed,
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

/// For gposingway and shader repos, which have no version inside their
/// files. `recorded`: the version lzshade last installed into this game
/// folder.
fn version_action(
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
    fn version_actions() {
        assert_eq!(version_action(None, "8.3.1", true, false), Action::Install);
        assert_eq!(
            version_action(Some("8.3.0"), "8.3.1", true, false),
            Action::Change {
                from: Some("8.3.0".into())
            }
        );
        assert_eq!(
            version_action(Some("8.3.1"), "8.3.1", false, false),
            Action::Repair
        );
        assert_eq!(
            version_action(Some("8.3.1"), "8.3.1", true, true),
            Action::Reinstall
        );
        assert_eq!(
            version_action(Some("8.3.1"), "8.3.1", true, false),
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
