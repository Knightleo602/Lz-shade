//! `lzshade install` and `lzshade update`: d3dcompiler_47, ReShade and the
//! shaders (each pack and extra repository in the game's file), plus the
//! ReShade.ini settings and hooks from the game's file.
//!
//! Both work in two steps. [`plan`] compares what's installed with the
//! latest versions, which only fetches reshade.me's front page, runs each
//! pack's check script and asks GitHub for each repo's latest commit.
//! [`apply`] then downloads what's needed and changes the game folder.
//! `lzshade update --check` stops after the plan.
//!
//! When the add-on runs an update as the game starts, [`Plan::defer_uncached`]
//! holds back anything that would need a download, [`download`] fetches it
//! in the background, and the next start installs it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;

use anyhow::{Context, Result, bail};

use crate::backups::Backup;
use crate::game::GameInstall;
use crate::games::IniSetting;
use crate::hooks::{self, Hook};
use crate::packs::{self, Pack, Release};
use crate::report::Reporter;
use crate::repos::{self, Repo};
use crate::reshade::{self, Installed, SearchPaths};
use crate::state::State;
use crate::wine::DllKind;
use crate::{addon, d3dcompiler, fsutil, ini};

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
    /// Reinstall ReShade, the packs and the repos even if they're up to date.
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
    /// Whether the game's file has lzshade look after d3dcompiler_47.
    pub manages_d3dcompiler: bool,
    pub d3dcompiler: Action,
    /// The ReShade version the game folder should have.
    pub reshade_version: String,
    /// Whether `reshade_version` is a pinned version rather than the latest.
    pub reshade_pinned: bool,
    /// The latest version on reshade.me, when it was looked up.
    pub reshade_latest: Option<String>,
    pub reshade: Action,
    /// The game file's shader packs, in its order.
    pub packs: Vec<PackPlan>,
    /// lzshade's ReShade add-on, the copy of lzshade it runs and its
    /// settings in ReShade.ini.
    pub addon: Action,
    /// The game runs in a different Wine prefix from the one lzshade
    /// installed d3dcompiler_47 into, so that prefix is left alone.
    pub other_prefix: bool,
    /// The extra shader repositories, in the order they were added.
    pub repos: Vec<RepoPlan>,
    /// Search paths the repos and packs need that ReShade.ini doesn't list.
    pub search_paths: SearchPaths,
    /// Settings from the game's file that ReShade.ini doesn't have yet.
    pub reshade_ini: Vec<IniSetting>,
    /// Things to know that don't stop the plan, one sentence each.
    pub notes: Vec<String>,
    /// Pack files that couldn't be read (see [`GameInstall::pack_errors`]).
    pub pack_errors: Vec<String>,
}

/// What one shader pack needs.
#[derive(Debug, Clone)]
pub struct PackPlan {
    pub pack: Pack,
    /// The latest release, or `None` when its check script failed.
    pub release: Option<Release>,
    pub action: Action,
    /// Its `if_missing` files the game folder doesn't have.
    pub missing_files: Vec<String>,
    /// Why the pack couldn't be checked. It's left as it is meanwhile.
    pub error: Option<String>,
}

impl PackPlan {
    /// Whether applying the plan downloads and installs from this pack.
    pub fn is_needed(&self) -> bool {
        self.release.is_some() && (self.action.is_needed() || !self.missing_files.is_empty())
    }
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
            && self.packs.iter().all(|pack| !pack.is_needed())
            && !self.addon.is_needed()
            && self.search_paths.is_empty()
            && self.reshade_ini.is_empty()
            && self.repos.iter().all(|repo| !repo.action.is_needed())
    }

    /// What applying the plan changes, in the order it does, as the short
    /// names hooks see in `LZSHADE_UPDATED`.
    pub fn changes(&self) -> Vec<String> {
        let mut changes = Vec::new();
        if self.addon.is_needed() {
            changes.push("addon".to_owned());
        }
        for pack in &self.packs {
            if pack.is_needed() {
                changes.push(format!("pack:{}", pack.pack.name));
            }
        }
        for repo in &self.repos {
            if repo.action.is_needed() && repo.commit.is_some() {
                changes.push(format!("repo:{}", repo.repo.name));
            }
        }
        if self.reshade.is_needed() {
            changes.push("reshade".to_owned());
        }
        if self.d3dcompiler.is_needed() {
            changes.push("d3dcompiler".to_owned());
        }
        if !self.search_paths.is_empty() || !self.reshade_ini.is_empty() {
            changes.push("reshade.ini".to_owned());
        }
        changes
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
        for plan in &mut self.packs {
            if let (true, Some(release)) = (plan.is_needed(), &plan.release)
                && !packs::is_cached(&plan.pack, release)
            {
                deferred.push(format!("{} {}", plan.pack.name, release.version));
                plan.action = Action::Keep;
                plan.missing_files.clear();
            }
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
pub fn plan(install: &GameInstall, options: &Options, reporter: &dyn Reporter) -> Result<Plan> {
    let game_dir = install.game_dir();
    if !install.exe().is_file() {
        bail!(
            "{} isn't in {}; check the game path",
            install.exe_name,
            game_dir.display()
        );
    }
    let state = State::load(&install.id)?;
    let installed_here = state
        .game_dir
        .as_deref()
        .is_some_and(|dir| fsutil::same_path(dir, &game_dir));
    let other_prefix = installed_here
        && matches!(
            (state.prefix.as_deref(), install.prefix.as_deref()),
            (Some(recorded), Some(current)) if !fsutil::same_path(recorded, current)
        );

    let d3dcompiler = if install.manages_d3dcompiler() {
        d3dcompiler_action(
            d3dcompiler::status(install).context("checking d3dcompiler_47.dll")?,
            installed_here && !other_prefix && state.owns_d3dcompiler(),
        )
    } else {
        Action::Keep
    };
    // Checked before anything is downloaded, rather than failing half-way.
    if let Some(system32) = install.system32()
        && d3dcompiler.is_needed()
        && !other_prefix
        && !system32.is_dir()
    {
        bail!(
            "{} doesn't exist; {}",
            system32.display(),
            install.prefix_hint()
        );
    }

    let pinned = pinned_version(&options.reshade, &state, installed_here);
    if let Some(version) = &pinned {
        if !reshade::is_version(version) {
            bail!("{version:?} isn't a ReShade version number");
        }
        // An older ReShade wouldn't load lzshade's add-on, so updates at
        // game start would quietly stop.
        if matches!(options.reshade, ReshadeChoice::Pin(_))
            && reshade::is_older(version, addon::MIN_RESHADE)
            && addon::updates_at_game_start(&game_dir)
        {
            bail!(
                "lzshade's add-on needs ReShade {} or newer, so with ReShade {version} the \
                 game would stop updating as it starts; pin {} or newer, or turn those \
                 updates off first with `lzshade auto-update off`",
                addon::MIN_RESHADE,
                addon::MIN_RESHADE
            );
        }
    }
    // With a pinned version the latest is only looked up to say whether a
    // newer one is out, and only for updates.
    let want_latest = pinned.is_none() || options.reshade == ReshadeChoice::AsBefore;

    // Every check is a network round trip (or a pack's script), and at game
    // start they all count against the add-on's few seconds, so they run at
    // the same time rather than one after another.
    reporter.step("Checking the latest ReShade version");
    if !install.packs.is_empty() {
        reporter.step("Checking the shader packs");
    }
    if !install.repos.is_empty() {
        reporter.step("Checking the shader repositories");
    }
    let (latest, releases, commits) = thread::scope(|scope| {
        let latest = want_latest.then(|| scope.spawn(reshade::fetch_latest_version));
        let releases: Vec<_> = install
            .packs
            .iter()
            .map(|pack| scope.spawn(move || packs::latest(pack, install)))
            .collect();
        let commits: Vec<_> = install
            .repos
            .iter()
            .map(|repo| scope.spawn(move || repos::latest_commit(repo)))
            .collect();
        (
            latest.map(join),
            releases.into_iter().map(join).collect::<Vec<_>>(),
            commits.into_iter().map(join).collect::<Vec<_>>(),
        )
    });

    let (reshade_version, reshade_pinned, reshade_latest) = match pinned {
        // A failed lookup here shouldn't stop the update.
        Some(version) => (version, true, latest.and_then(Result::ok)),
        None => {
            let latest = latest.unwrap_or_else(reshade::fetch_latest_version)?;
            (latest.clone(), false, Some(latest))
        }
    };

    let mut notes = Vec::new();
    if reshade_pinned
        && reshade::is_older(&reshade_version, addon::MIN_RESHADE)
        && addon::updates_at_game_start(&game_dir)
    {
        notes.push(format!(
            "ReShade is pinned at {reshade_version}, which doesn't load lzshade's add-on \
             ({} or newer does), so nothing updates as the game starts",
            addon::MIN_RESHADE
        ));
    }

    let reshade = reshade_action(
        &reshade::installed(&game_dir)?,
        &reshade_version,
        installed_here && state.reshade_version.is_some(),
        options.force,
    );

    let packs: Vec<PackPlan> = install
        .packs
        .iter()
        .cloned()
        .zip(releases)
        .map(|(pack, release)| {
            let recorded = state
                .packs
                .get(&pack.name)
                .filter(|_| installed_here)
                .map(String::as_str);
            match release {
                Ok(release) => PackPlan {
                    action: version_action(
                        recorded,
                        &release.version,
                        packs::folders_present(&pack, &game_dir),
                        options.force,
                    ),
                    missing_files: packs::missing_files(&pack, &game_dir),
                    release: Some(release),
                    error: None,
                    pack,
                },
                Err(err) => PackPlan {
                    pack,
                    release: None,
                    action: Action::Keep,
                    missing_files: Vec::new(),
                    error: Some(format!("{err:#}")),
                },
            }
        })
        .collect();

    let repos: Vec<RepoPlan> = install
        .repos
        .iter()
        .cloned()
        .zip(commits)
        .map(|(repo, commit)| {
            let recorded = state
                .repos
                .get(&repo.name)
                .filter(|_| installed_here)
                .map(String::as_str);
            match commit {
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
    let search_paths = reshade::missing_search_paths(&game_dir, &wanted_search_paths(install))?;
    let reshade_ini = missing_ini_settings(&game_dir, &install.reshade_ini)?;

    Ok(Plan {
        manages_d3dcompiler: install.manages_d3dcompiler(),
        d3dcompiler,
        reshade_version,
        reshade_pinned,
        reshade_latest,
        reshade,
        packs,
        addon: addon::action(&game_dir)?,
        other_prefix,
        repos,
        search_paths,
        notes,
        pack_errors: install.pack_errors.clone(),
        reshade_ini,
    })
}

/// The result of a scoped thread, passing a panic on as it was.
fn join<T>(handle: thread::ScopedJoinHandle<'_, T>) -> T {
    handle
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// Works out what `lzshade update` would change: the same as an install that
/// keeps any pinned ReShade version, but only where lzshade already installed.
pub fn plan_update(install: &GameInstall, reporter: &dyn Reporter) -> Result<Plan> {
    let game_dir = install.game_dir();
    match State::load(&install.id)?.game_dir {
        Some(dir) if fsutil::same_path(&dir, &game_dir) => {}
        Some(dir) => bail!(
            "lzshade installed into {}, not {}; run `lzshade install` to install here",
            dir.display(),
            game_dir.display()
        ),
        None => bail!(
            "lzshade hasn't installed anything for {} yet; run `lzshade install` first",
            install.name
        ),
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
/// recorded installing into, since an older install didn't record one, and
/// ReShade.ini settings wait for an update outside the game, since ReShade
/// has read the file by then and would write its own copy back.
pub fn plan_launch(install: &GameInstall, reporter: &dyn Reporter) -> Result<Plan> {
    let mut plan = plan_update(install, reporter)?;
    if State::load(&install.id)?.prefix.is_none() {
        plan.d3dcompiler = Action::Keep;
    }
    plan.reshade_ini.clear();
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
    for pack in &plan.packs {
        if let (true, Some(release)) = (pack.is_needed(), &pack.release) {
            packs::fetch(&pack.pack, release, reporter)?;
        }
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
    /// Packs installed or updated: name, version and files written.
    pub packs_installed: Vec<(String, String, usize)>,
    /// Files packs put in because the game had none: file, then pack.
    pub files_added: Vec<(String, String)>,
    /// The backup of what the install replaced, if it replaced anything
    /// worth keeping.
    pub backup: Option<PathBuf>,
    /// Shader repositories installed or updated, by name.
    pub repos_installed: Vec<String>,
    /// ReShade.ini settings filled in from the game's file, as `SECTION.Key`.
    pub ini_settings: Vec<String>,
    /// What changed, as [`Plan::changes`] names it.
    pub changes: Vec<String>,
}

/// Carries out a plan and records the result.
///
/// Everything is downloaded before the game folder is touched, so a failed
/// download leaves the current install as it was. Then the game's
/// `before_update` hook runs, and it goes lzshade's own add-on, the shaders
/// (packs, then extra repos), ReShade.ini settings, then ReShade and its
/// compiler, and last the `after_update` hook. At game start the add-on
/// holds ReShade's first shader load until all of it is done.
pub fn apply(
    install: &GameInstall,
    plan: &Plan,
    options: &ApplyOptions,
    reporter: &dyn Reporter,
) -> Result<Summary> {
    if !plan.is_up_to_date() && !options.from_game && install.is_running() {
        bail!("{} is running; close it and try again", install.name);
    }
    let game_dir = install.game_dir();
    let mut state = State::load(&install.id)?;

    if plan.d3dcompiler.is_needed() {
        d3dcompiler::fetch(reporter)?;
    }
    let reshade_dll = if plan.reshade.is_needed() {
        Some(reshade::fetch_dll(&plan.reshade_version, reporter)?)
    } else {
        None
    };
    let mut pack_zips = Vec::new();
    for pack in &plan.packs {
        if let (true, Some(release)) = (pack.is_needed(), &pack.release) {
            pack_zips.push((pack, release, packs::fetch(&pack.pack, release, reporter)?));
        }
    }
    let mut repo_zips = Vec::new();
    for repo in &plan.repos {
        if let (true, Some(commit)) = (repo.action.is_needed(), &repo.commit) {
            repo_zips.push((repo, commit, repos::fetch(&repo.repo, commit, reporter)?));
        }
    }

    let changing = !plan.is_up_to_date();
    if changing {
        hooks::run(install, Hook::BeforeUpdate, &[], reporter)?;
    }

    let mut backup = Backup::new(
        &game_dir,
        format!("before installing {}", plan.changes().join(", ")),
    );

    // Files packs only add when the game has none (like a ReShade.ini to
    // start from) go first, since the add-on's settings go in ReShade.ini.
    let mut files_added = Vec::new();
    for (pack, _, zip) in &pack_zips {
        for file in packs::put_if_missing(zip, &game_dir, &pack.missing_files)? {
            files_added.push((file, pack.pack.name.clone()));
        }
    }

    // lzshade itself: the add-on and the copy of lzshade it runs.
    if plan.addon.is_needed() {
        reporter.step("Updating lzshade's ReShade add-on");
        addon::install(&game_dir)?;
    }

    // The shaders. Unpacked aside and swapped in, so being cut short
    // leaves the previous ones in place.
    let mut packs_installed = Vec::new();
    for (pack, release, zip) in &pack_zips {
        if !pack.action.is_needed() {
            continue;
        }
        let staging = fsutil::fresh_staging(&game_dir)?;
        let files = packs::extract(&pack.pack, release, zip, &staging, reporter)?;
        packs::swap_in(&pack.pack, &staging, &game_dir, &mut backup)?;
        fsutil::remove_path(&staging)?;
        // Recorded only once the files are in: a held-back download keeps
        // the old version on record, so the next update still installs it.
        state
            .packs
            .insert(pack.pack.name.clone(), release.version.clone());
        state.save(&install.id)?;
        packs_installed.push((pack.pack.name.clone(), release.version.clone(), files));
    }
    state
        .packs
        .retain(|name, _| plan.packs.iter().any(|pack| pack.pack.name == *name));

    let mut repos_installed = Vec::new();
    for (repo, commit, zip) in &repo_zips {
        repos::extract(zip, &game_dir, &repo.repo.name, reporter)?;
        state
            .repos
            .insert(repo.repo.name.clone(), (*commit).clone());
        repos_installed.push(repo.repo.name.clone());
    }
    if changing {
        reshade::add_search_paths(&game_dir, &wanted_search_paths(install))?;
    }
    state
        .repos
        .retain(|name, _| plan.repos.iter().any(|repo| repo.repo.name == *name));

    // Settings from the game's file, now that ReShade.ini exists.
    let mut ini_settings = Vec::new();
    if !plan.reshade_ini.is_empty() {
        let missing = missing_ini_settings(&game_dir, &install.reshade_ini)?;
        if !missing.is_empty() {
            reporter.step("Filling in ReShade.ini settings from the game's file");
            let path = game_dir.join(reshade::INI_NAME);
            let mut text = read_ini(&game_dir)?;
            for setting in &missing {
                text = ini::set(&text, &setting.section, &setting.key, Some(&setting.value));
                ini_settings.push(format!("{}.{}", setting.section, setting.key));
            }
            fsutil::write_atomic(&path, text.as_bytes())?;
        }
    }

    // ReShade and the compiler it uses. From inside the game the running
    // ReShade is already loaded, so a new one takes over at the next start.
    if let Some(dll) = &reshade_dll {
        reporter.step(&format!(
            "Installing ReShade {} as dxgi.dll",
            plan.reshade_version
        ));
        // Moved rather than overwritten: Windows can't replace a DLL the
        // running game has loaded, but it can rename it.
        backup.take_whole(&[reshade::DLL_NAME])?;
        reshade::install_dll(&game_dir, dll)?;
    }

    let d3dcompiler = if plan.d3dcompiler.is_needed() {
        reporter.step("Installing the native d3dcompiler_47.dll in the Wine prefix");
        let outcome = d3dcompiler::install(install, reporter)?;
        if let d3dcompiler::Outcome::Installed { backup } = &outcome {
            state.d3dcompiler_installed = true;
            state.prefix = install.prefix.clone();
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
        state.prefix = install.prefix.clone();
    }
    state.save(&install.id)?;

    let backup = backup.finish()?;
    let changes = plan.changes();
    if changing {
        hooks::run(install, Hook::AfterUpdate, &changes, reporter)?;
    }

    Ok(Summary {
        d3dcompiler,
        packs_installed,
        files_added,
        backup,
        repos_installed,
        ini_settings,
        changes,
    })
}

/// The search paths ReShade needs for the game's repos and packs.
fn wanted_search_paths(install: &GameInstall) -> SearchPaths {
    let mut wanted = SearchPaths::default();
    if !install.repos.is_empty() {
        wanted.extend(&repos::search_paths());
    }
    for pack in &install.packs {
        wanted.extend(&pack.search_paths);
    }
    wanted
}

/// The settings from a game's file that its ReShade.ini doesn't have yet.
fn missing_ini_settings(game_dir: &Path, settings: &[IniSetting]) -> Result<Vec<IniSetting>> {
    if settings.is_empty() {
        return Ok(Vec::new());
    }
    let text = read_ini(game_dir)?;
    Ok(settings
        .iter()
        .filter(|setting| ini::get(&text, &setting.section, &setting.key).is_none())
        .cloned()
        .collect())
}

/// ReShade.ini's text, or nothing if there isn't one yet.
fn read_ini(game_dir: &Path) -> Result<String> {
    let path = game_dir.join(reshade::INI_NAME);
    match fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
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
        // Usually Wine putting its own copy back after the launcher or
        // Proton updated Wine.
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

/// For packs and shader repos, which have no version inside their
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
