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

use crate::backups::{self, Backup};
use crate::game::{GameInstall, Source};
use crate::games::IniSetting;
use crate::hooks::{self, Hook};
use crate::packs::{self, Pack, Release};
use crate::pe::Bitness;
use crate::renderer::{GraphicsApi, Renderer};
use crate::report::Reporter;
use crate::repos::{self, Repo};
use crate::reshade::{self, Installed, SearchPaths};
use crate::state::State;
use crate::wine::DllKind;
use crate::{addon, d3dcompiler, fsutil, ini, paths};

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
    /// The game's graphics API and bitness, and where each came from.
    pub renderer: Renderer,
    /// Whether lzshade looks after d3dcompiler_47 for the game (see
    /// [`GameInstall::manages_d3dcompiler`]).
    pub manages_d3dcompiler: bool,
    pub d3dcompiler: Action,
    /// The name ReShade goes into the game folder under, for its API.
    pub reshade_dll: &'static str,
    /// What's at `reshade_dll` in the game folder now.
    pub reshade_found: Installed,
    /// ReShade's DLL from an install for another API, under that API's name,
    /// which this one moves into the backup. (A DLL there that isn't
    /// ReShade any more is left alone.)
    pub old_reshade_dll: Option<String>,
    /// The `WINEDLLOVERRIDES` entry the game needs for Wine to load ReShade
    /// (see [`GameInstall::wine_override`]).
    pub wine_override: Option<String>,
    /// The game is found through Steam, whose launch options are where
    /// `wine_override` goes.
    pub steam: bool,
    /// The ReShade version the game folder should have.
    pub reshade_version: String,
    /// Whether `reshade_version` is a pinned version rather than the latest.
    pub reshade_pinned: bool,
    /// The latest version on reshade.me, when it was looked up.
    pub reshade_latest: Option<String>,
    /// Why reshade.me couldn't be checked on an update. ReShade is left as it
    /// is meanwhile.
    pub reshade_error: Option<String>,
    /// Set by [`Plan::defer_uncached`] when a ReShade update was held back for
    /// background download, so `apply` leaves the recorded version alone.
    pub reshade_deferred: bool,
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
    /// Listed packs that can't be used (see [`GameInstall::pack_errors`]).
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
            && !self.reshade_changes()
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
        if self.reshade_changes() {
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

    /// Whether ReShade's DLL changes: a new one goes in, or one for another
    /// API comes out.
    pub fn reshade_changes(&self) -> bool {
        self.reshade.is_needed() || self.old_reshade_dll.is_some()
    }

    /// Holds back every part whose download isn't in lzshade's cache yet,
    /// and names what was held back. What's left installs without
    /// downloading anything.
    pub fn defer_uncached(&mut self) -> Vec<String> {
        let bits = self.renderer.bits;
        let mut deferred = Vec::new();
        if self.d3dcompiler.is_needed() && !d3dcompiler::is_cached(bits) {
            self.d3dcompiler = Action::Keep;
            deferred.push("d3dcompiler_47".to_owned());
        }
        if self.reshade.is_needed() && !reshade::is_cached(&self.reshade_version, bits) {
            // The old DLL stays until the new one can take its place.
            self.reshade = Action::Keep;
            self.reshade_deferred = true;
            self.old_reshade_dll = None;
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
    /// replaced ReShade DLL is used from the next start.
    pub from_game: bool,
}

/// Holds an exclusive lock while a game's install or update is changing
/// files, so two runs never collide in `.lzshade-staging` or `state.json`.
#[derive(Debug)]
pub struct UpdateLock(#[allow(dead_code)] fs::File);

/// Acquires the per-game update lock without blocking. Returns `None` if
/// another lzshade process is already updating `game_id`.
pub fn try_lock(game_id: &str) -> Result<Option<UpdateLock>> {
    try_lock_in(&paths::locks_dir()?, game_id)
}

fn try_lock_in(dir: &Path, game_id: &str) -> Result<Option<UpdateLock>> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(format!("{game_id}.lock"));
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(UpdateLock(file))),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(err)) => {
            Err(err).with_context(|| format!("locking {}", path.display()))
        }
    }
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

    let renderer = install.renderer(&state)?;
    let bits = renderer.bits;
    // Refuses an API lzshade can't install ReShade for (Vulkan).
    let reshade_dll = renderer.reshade_dll()?;

    // The record of an earlier install only counts for the DLL it was under.
    let installed_before = installed_here && state.reshade_version.is_some();
    let same_dll = state
        .reshade_dll_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(reshade_dll));
    let reshade_found = reshade::installed(&game_dir, reshade_dll)?;
    // Another mod's DLL (DXVK's, say) where ReShade would go stays unless
    // asked: even moved to the backup, the game could stop working without
    // it. Where lzshade's own ReShade was, an update puts it back.
    if reshade_found == Installed::Other && !(installed_before && same_dll) && !options.force {
        bail!(
            "{} in {} isn't ReShade, so lzshade leaves it alone; `lzshade install --force` \
             moves it into {} and puts ReShade in its place",
            reshade_dll,
            game_dir.display(),
            backups::DIR
        );
    }

    let manages_d3dcompiler = install.manages_d3dcompiler(renderer.api);
    let mut notes = Vec::new();
    let mut d3dcompiler = if manages_d3dcompiler {
        d3dcompiler_action(
            d3dcompiler::status(install, bits).context("checking d3dcompiler_47.dll")?,
            // lzshade records the 64-bit DLL only, the one it installs.
            bits == Bitness::Bits64
                && installed_here
                && !other_prefix
                && state.d3dcompiler_installed,
        )
    } else {
        Action::Keep
    };
    // Checked before anything is downloaded, rather than failing half-way.
    if let Some(dir) = d3dcompiler::dir(install, bits)
        && d3dcompiler.is_needed()
        && !other_prefix
    {
        if !dir.is_dir() {
            bail!("{} doesn't exist; {}", dir.display(), install.prefix_hint());
        }
        if !d3dcompiler::can_install(bits) {
            let why = d3dcompiler::no_32_bit_download(&dir, &install.config_file);
            // An install stops here; an update (Wine having reset the DLL,
            // say) carries on with everything else.
            if options.reshade != ReshadeChoice::AsBefore {
                bail!(why);
            }
            d3dcompiler = Action::Keep;
            notes.push(format!("{why}."));
        }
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
            && addon::updates_at_game_start(&game_dir, bits)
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

    let (reshade_version, reshade_pinned, reshade_latest, reshade_error) = match pinned {
        // A failed lookup here shouldn't stop the update.
        Some(version) => (version, true, latest.and_then(Result::ok), None),
        None => match latest.unwrap_or_else(reshade::fetch_latest_version) {
            Ok(latest) => (latest.clone(), false, Some(latest), None),
            Err(err) if options.reshade == ReshadeChoice::AsBefore => {
                let current = match &reshade_found {
                    Installed::Reshade {
                        version: Some(v), ..
                    } => Some(v.clone()),
                    _ => state.reshade_version.clone().filter(|_| installed_here),
                };
                let Some(current) = current else {
                    return Err(err);
                };
                (current, false, None, Some(format!("{err:#}")))
            }
            Err(err) => return Err(err),
        },
    };

    if reshade_pinned
        && reshade::is_older(&reshade_version, addon::MIN_RESHADE)
        && addon::updates_at_game_start(&game_dir, bits)
    {
        notes.push(format!(
            "ReShade is pinned at {reshade_version}, which doesn't load lzshade's add-on \
             ({} or newer does), so nothing updates as the game starts",
            addon::MIN_RESHADE
        ));
    }

    let reshade = if reshade_error.is_some() {
        Action::Keep
    } else {
        reshade_action(
            &reshade_found,
            &reshade_version,
            bits,
            installed_before && same_dll,
            options.force,
        )
    };
    let old_reshade_dll = if reshade_error.is_some() {
        None
    } else {
        match state.reshade_dll_name() {
            Some(recorded) if installed_before => {
                old_reshade_dll(&game_dir, recorded, reshade_dll)?
            }
            _ => None,
        }
    };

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
    let search_paths =
        reshade::missing_search_paths(&game_dir, &wanted_search_paths(install, renderer.api))?;
    let reshade_ini = missing_ini_settings(&game_dir, &install.reshade_ini)?;

    Ok(Plan {
        manages_d3dcompiler,
        d3dcompiler,
        reshade_dll,
        reshade_found,
        old_reshade_dll,
        wine_override: install.wine_override(reshade_dll),
        steam: install.source == Source::Steam,
        reshade_version,
        reshade_pinned,
        reshade_latest,
        reshade_error,
        reshade_deferred: false,
        reshade,
        packs,
        addon: addon::action(&game_dir, bits)?,
        renderer,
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
    let bits = plan.renderer.bits;
    if plan.d3dcompiler.is_needed() {
        d3dcompiler::fetch(bits, reporter)?;
    }
    if plan.reshade.is_needed() {
        reshade::fetch_dll(&plan.reshade_version, bits, reporter)?;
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
    let Some(lock) = try_lock(&install.id)? else {
        bail!(
            "another lzshade update is already running for {}; wait for it to finish",
            install.name
        );
    };
    apply_locked(install, plan, options, &lock, reporter)
}

/// Like [`apply`], for callers that already hold the game's [`UpdateLock`].
pub fn apply_locked(
    install: &GameInstall,
    plan: &Plan,
    options: &ApplyOptions,
    _lock: &UpdateLock,
    reporter: &dyn Reporter,
) -> Result<Summary> {
    if !plan.is_up_to_date() && !options.from_game && install.is_running() {
        bail!("{} is running; close it and try again", install.name);
    }
    let game_dir = install.game_dir();
    let mut state = State::load(&install.id)?;
    let bits = plan.renderer.bits;

    if plan.d3dcompiler.is_needed() {
        d3dcompiler::fetch(bits, reporter)?;
    }
    let reshade_dll = if plan.reshade.is_needed() {
        Some(reshade::fetch_dll(&plan.reshade_version, bits, reporter)?)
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
        // Downloads can take minutes; make sure the game wasn't started meanwhile.
        if !options.from_game && install.is_running() {
            bail!("{} is running; close it and try again", install.name);
        }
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
        addon::install(&game_dir, bits)?;
    } else {
        addon::cleanup_old(&game_dir);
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

    let mut repos_installed = Vec::new();
    for (repo, commit, zip) in &repo_zips {
        repos::extract(zip, &game_dir, &repo.repo.name, reporter)?;
        state
            .repos
            .insert(repo.repo.name.clone(), (*commit).clone());
        repos_installed.push(repo.repo.name.clone());
    }
    if changing {
        reshade::add_search_paths(&game_dir, &wanted_search_paths(install, plan.renderer.api))?;
    }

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
    // DLLs are moved rather than overwritten: Windows can't replace a DLL
    // the running game has loaded, but it can rename it.
    if let Some(dll) = &reshade_dll {
        reporter.step(&format!(
            "Installing ReShade {} as {}",
            plan.reshade_version, plan.reshade_dll
        ));
        backup.take_whole(&[plan.reshade_dll])?;
        reshade::install_dll(&game_dir, plan.reshade_dll, dll)?;
    }
    // ReShade for the API the game used before.
    if let Some(old) = &plan.old_reshade_dll {
        reporter.step(&format!(
            "Taking out ReShade's {old}, for another graphics API"
        ));
        backup.take_whole(&[old])?;
    }

    let d3dcompiler = if plan.d3dcompiler.is_needed() {
        reporter.step("Installing the native d3dcompiler_47.dll in the Wine prefix");
        // Only ever the 64-bit DLL, which is what the record below is for:
        // fetching the 32-bit one fails before anything changes.
        let outcome = d3dcompiler::install(install, bits, reporter)?;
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

    finalize_state(
        &mut state,
        plan,
        game_dir,
        install.prefix.as_deref(),
        options.from_game,
    );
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

/// Updates the recorded state at the end of [`apply_locked`].
///
/// Leaves a deferred or unchecked ReShade's recorded version (and pin) alone,
/// and skips pruning `state.packs` when any pack file couldn't be read, so a
/// broken pack YAML doesn't erase that pack's installed version.
fn finalize_state(
    state: &mut State,
    plan: &Plan,
    game_dir: PathBuf,
    prefix: Option<&Path>,
    from_game: bool,
) {
    if plan.pack_errors.is_empty() {
        state
            .packs
            .retain(|name, _| plan.packs.iter().any(|pack| pack.pack.name == *name));
    }
    state
        .repos
        .retain(|name, _| plan.repos.iter().any(|repo| repo.repo.name == *name));
    state.game_dir = Some(game_dir);
    // The API and bitness are recorded with ReShade's DLL once it's in
    // place under the plan's name. A download held back for the next start
    // leaves the earlier DLL, and so the earlier record.
    let in_place =
        plan.reshade_changes() || matches!(plan.reshade_found, Installed::Reshade { .. });
    if in_place || state.reshade_version.is_none() {
        state.reshade_dll = Some(plan.reshade_dll.to_owned());
        state.bits = Some(plan.renderer.bits);
    }
    if !plan.reshade_deferred && plan.reshade_error.is_none() {
        state.reshade_version = Some(plan.reshade_version.clone());
        state.reshade_pinned = plan.reshade_pinned;
    }
    // From inside the game, the prefix could be one lzshade never set up.
    if state.prefix.is_none() && !from_game {
        state.prefix = prefix.map(Path::to_path_buf);
    }
}

/// The search paths ReShade needs for the game's repos and packs, for a
/// game using `api`.
fn wanted_search_paths(install: &GameInstall, api: GraphicsApi) -> SearchPaths {
    let mut wanted = SearchPaths::default();
    if !install.repos.is_empty() {
        wanted.extend(&repos::search_paths(&install.game_dir(), api));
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

/// `found` is what's at ReShade's DLL name, which should be ReShade
/// `target` for a game of `bits`. `installed_before`: lzshade's records show
/// it installed ReShade here, under that name.
fn reshade_action(
    found: &Installed,
    target: &str,
    bits: Bitness,
    installed_before: bool,
    force: bool,
) -> Action {
    match found {
        Installed::Reshade {
            version: Some(version),
            bits: found_bits,
        } if version == target && found_bits.is_none_or(|found| found == bits) => {
            if force {
                Action::Reinstall
            } else {
                Action::Keep
            }
        }
        Installed::Reshade { version, .. } => Action::Change {
            from: version.clone(),
        },
        Installed::Missing | Installed::Other if installed_before => Action::Repair,
        Installed::Missing | Installed::Other => Action::Install,
    }
}

/// ReShade's DLL from an earlier install under `recorded`, when it's for
/// another API than the `new` name: the new install takes it out. A DLL
/// there that isn't ReShade any more is someone else's, and stays.
fn old_reshade_dll(game_dir: &Path, recorded: &str, new: &str) -> Result<Option<String>> {
    if recorded.eq_ignore_ascii_case(new) {
        return Ok(None);
    }
    Ok(matches!(
        reshade::installed(game_dir, recorded)?,
        Installed::Reshade { .. }
    )
    .then(|| recorded.to_owned()))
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

    const B64: Bitness = Bitness::Bits64;
    const B32: Bitness = Bitness::Bits32;

    fn reshade(version: &str) -> Installed {
        Installed::Reshade {
            version: Some(version.to_owned()),
            bits: Some(B64),
        }
    }

    #[test]
    fn reshade_actions() {
        assert_eq!(
            reshade_action(&reshade("6.8.0"), "6.8.0", B64, true, false),
            Action::Keep
        );
        assert_eq!(
            reshade_action(&reshade("6.8.0"), "6.8.0", B64, true, true),
            Action::Reinstall
        );
        assert_eq!(
            reshade_action(&reshade("6.7.3"), "6.8.0", B64, true, false),
            Action::Change {
                from: Some("6.7.3".into())
            }
        );
        assert_eq!(
            reshade_action(
                &Installed::Reshade {
                    version: None,
                    bits: None
                },
                "6.8.0",
                B64,
                false,
                false
            ),
            Action::Change { from: None }
        );
        assert_eq!(
            reshade_action(&Installed::Missing, "6.8.0", B64, true, false),
            Action::Repair
        );
        assert_eq!(
            reshade_action(&Installed::Other, "6.8.0", B64, true, false),
            Action::Repair
        );
        assert_eq!(
            reshade_action(&Installed::Missing, "6.8.0", B64, false, false),
            Action::Install
        );
    }

    #[test]
    fn a_dll_of_the_other_bitness_is_replaced() {
        // The same version, but the game is 32-bit now.
        assert_eq!(
            reshade_action(&reshade("6.8.0"), "6.8.0", B32, true, false),
            Action::Change {
                from: Some("6.8.0".into())
            }
        );
        // A DLL whose bitness can't be read is taken at its version.
        let unreadable = Installed::Reshade {
            version: Some("6.8.0".into()),
            bits: None,
        };
        assert_eq!(
            reshade_action(&unreadable, "6.8.0", B32, true, false),
            Action::Keep
        );
    }

    #[test]
    fn takes_out_reshade_for_the_api_before() {
        use crate::pe::tests::fake_dll;
        let game =
            std::env::temp_dir().join(format!("lzshade-test-old-dll-{}", std::process::id()));
        let _ = fs::remove_dir_all(&game);
        fs::create_dir_all(&game).unwrap();
        let old = |recorded: &str, new: &str| old_reshade_dll(&game, recorded, new).unwrap();
        // Nothing there.
        assert_eq!(old("dxgi.dll", "d3d9.dll"), None);
        fs::write(game.join("dxgi.dll"), fake_dll("ReShade", "6.8.0", B64)).unwrap();
        assert_eq!(old("dxgi.dll", "d3d9.dll").as_deref(), Some("dxgi.dll"));
        // The same name is replaced in place, not taken out.
        assert_eq!(old("dxgi.dll", "dxgi.dll"), None);
        // Something else has taken ReShade's place since: left alone.
        fs::write(game.join("dxgi.dll"), fake_dll("DXVK", "2.6", B64)).unwrap();
        assert_eq!(old("dxgi.dll", "opengl32.dll"), None);
        fs::remove_dir_all(&game).unwrap();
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

    fn sample_plan(version: &str, pinned: bool, action: Action) -> Plan {
        use crate::renderer::Origin;
        Plan {
            renderer: Renderer {
                api: GraphicsApi::Dxgi,
                api_from: Origin::File,
                bits: B64,
                bits_from: Origin::File,
                exe_api: None,
                exe_bits: None,
            },
            manages_d3dcompiler: false,
            d3dcompiler: Action::Keep,
            reshade_dll: "dxgi.dll",
            reshade_found: reshade("6.8.0"),
            old_reshade_dll: None,
            wine_override: None,
            steam: false,
            reshade_version: version.into(),
            reshade_pinned: pinned,
            reshade_latest: Some(version.into()),
            reshade_error: None,
            reshade_deferred: false,
            reshade: action,
            packs: Vec::new(),
            addon: Action::Keep,
            other_prefix: false,
            repos: Vec::new(),
            search_paths: SearchPaths::default(),
            reshade_ini: Vec::new(),
            notes: Vec::new(),
            pack_errors: Vec::new(),
        }
    }

    #[test]
    fn deferred_reshade_keeps_recorded_version_and_pin() {
        let mut state = State {
            game_dir: Some("/game".into()),
            reshade_version: Some("6.8.0".into()),
            reshade_pinned: true,
            ..State::default()
        };
        let mut plan = sample_plan(
            "99.99.99",
            false,
            Action::Change {
                from: Some("6.8.0".into()),
            },
        );
        let deferred = plan.defer_uncached();
        assert_eq!(deferred, ["ReShade 99.99.99"]);
        assert!(plan.reshade_deferred);
        assert_eq!(plan.reshade, Action::Keep);

        finalize_state(&mut state, &plan, "/game".into(), None, true);
        assert_eq!(state.reshade_version.as_deref(), Some("6.8.0"));
        assert!(state.reshade_pinned);
    }

    #[test]
    fn unchecked_reshade_keeps_recorded_version() {
        let mut state = State {
            game_dir: Some("/game".into()),
            reshade_version: Some("6.8.0".into()),
            reshade_pinned: false,
            ..State::default()
        };
        let mut plan = sample_plan("6.8.0", false, Action::Keep);
        plan.reshade_error = Some("connection refused".into());
        finalize_state(&mut state, &plan, "/game".into(), None, false);
        assert_eq!(state.reshade_version.as_deref(), Some("6.8.0"));
        assert!(!state.reshade_pinned);
    }

    #[test]
    fn broken_pack_file_keeps_its_record() {
        let mut state = State {
            game_dir: Some("/game".into()),
            reshade_version: Some("6.8.0".into()),
            ..State::default()
        };
        state.packs.insert("gposingway".into(), "8.3.1".into());

        let mut plan = sample_plan("6.8.0", false, Action::Keep);
        plan.pack_errors.push("gposingway.yaml: bad yaml".into());
        finalize_state(&mut state, &plan, "/game".into(), None, false);
        assert_eq!(
            state.packs.get("gposingway").map(String::as_str),
            Some("8.3.1")
        );

        // Once there are no broken pack files, removed packs are pruned.
        plan.pack_errors.clear();
        finalize_state(&mut state, &plan, "/game".into(), None, false);
        assert!(state.packs.is_empty());
    }

    #[test]
    fn per_game_lock_blocks_second_holder() {
        let dir = std::env::temp_dir().join(format!("lzshade-test-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let first = try_lock_in(&dir, "ffxiv").unwrap();
        assert!(first.is_some());
        assert!(try_lock_in(&dir, "ffxiv").unwrap().is_none());
        assert!(try_lock_in(&dir, "relink").unwrap().is_some());
        drop(first);
        assert!(try_lock_in(&dir, "ffxiv").unwrap().is_some());
        fs::remove_dir_all(&dir).unwrap();
    }
}
