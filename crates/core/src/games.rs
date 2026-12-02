//! The games lzshade looks after: one YAML file each in
//! `~/.config/lzshade/games/`, named after the game's id.
//!
//! A game's file says how to find the game (through Steam, at fixed paths, or
//! by running a script), which exe ReShade goes next to, and anything
//! particular to that game: extra shader repositories, ReShade.ini settings,
//! and hooks run around updates and as the game starts. Shader packs (like
//! gposingway for FFXIV) have files of their own and find their games
//! themselves; see [`crate::packs`]. Nothing about any one game is built
//! into lzshade itself; FFXIV's file ships as a template (`games/ffxiv.yaml`)
//! that `lzshade game add ffxiv` copies, and other games are added from Steam
//! or written by hand.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::platform::{self, Os};
use crate::renderer::{Bitness, GraphicsApi};
use crate::repos::Repo;
use crate::state::State;
use crate::{fsutil, paths, pe};

/// Ready-made game files that `lzshade game add <id>` starts from, by id.
/// Each works on Linux and Windows, with a block of settings for each.
pub const TEMPLATES: &[(&str, &str)] = &[("ffxiv", include_str!("../../../games/ffxiv.yaml"))];

/// The ready-made file for `id`, if lzshade ships one.
pub fn template(id: &str) -> Option<&'static str> {
    TEMPLATES
        .iter()
        .find(|(name, _)| *name == id)
        .map(|(_, text)| *text)
}

/// One game lzshade looks after, as its file describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameConfig {
    /// The game's id: its file's name, and what `--game` takes.
    pub id: String,
    /// The file it came from.
    pub file: PathBuf,
    /// What lzshade calls it in messages.
    pub name: String,
    /// The game's exe, relative to its install folder. ReShade goes next to it.
    pub exe: PathBuf,
    /// The graphics API and bitness the file sets, if it does. What it
    /// leaves out is read from the exe (see [`crate::renderer`]).
    pub api: Option<GraphicsApi>,
    pub bits: Option<Bitness>,
    pub locate: Locate,
    /// Whether to put the native d3dcompiler_47.dll into the Wine prefix.
    pub d3dcompiler: bool,
    /// The shader packs this game gets, by name, in the file's order.
    pub packs: Vec<String>,
    /// Extra shader repositories, in the file's order.
    pub repos: Vec<Repo>,
    /// ReShade.ini settings to fill in when they're missing.
    pub reshade_ini: Vec<IniSetting>,
    pub hooks: Hooks,
    /// The program and arguments the scripts run with, the script going
    /// last; `None` for the platform's own (`sh -c`, or PowerShell).
    pub shell: Option<Vec<String>>,
    /// The `repos:` list comes from this system's block, which `lzshade
    /// repo` doesn't edit.
    pub(crate) repos_in_os_block: bool,
}

/// How lzshade finds a game's install folder and Wine prefix. A file uses
/// one of `steam`, `install_dir` and `script`. On Linux `prefix` goes with
/// `install_dir`, and with the others it replaces the prefix they find; on
/// Windows there's no prefix.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Locate {
    /// A Steam app id: the folder comes from Steam's library files, and on
    /// Linux the prefix is Proton's.
    pub steam: Option<u32>,
    /// The install folder, for a game outside Steam.
    pub install_dir: Option<PathBuf>,
    /// The Wine prefix the game runs in.
    pub prefix: Option<PathBuf>,
    /// A shell script that prints `install_dir=<path>` and `prefix=<path>`
    /// lines, for launchers that keep these in their own config.
    pub script: Option<String>,
}

/// Scripts a game's file can run, each in the game folder with the file's
/// `shell` (`sh -c` on Linux, PowerShell on Windows, by default).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hooks {
    /// Before an install or update changes the game's files. Failing stops it.
    pub before_update: Option<String>,
    /// After an install or update has changed the game's files.
    pub after_update: Option<String>,
    /// Each time the game starts, after lzshade's own update and before
    /// ReShade loads any shaders. The game waits for it.
    pub on_launch: Option<String>,
    /// After `lzshade uninstall`.
    pub after_uninstall: Option<String>,
}

impl Hooks {
    /// `over`'s hooks laid over these, one by one.
    fn overlaid(self, over: Hooks) -> Hooks {
        Hooks {
            before_update: over.before_update.or(self.before_update),
            after_update: over.after_update.or(self.after_update),
            on_launch: over.on_launch.or(self.on_launch),
            after_uninstall: over.after_uninstall.or(self.after_uninstall),
        }
    }
}

/// One ReShade.ini setting from a game's file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IniSetting {
    pub section: String,
    pub key: String,
    pub value: String,
}

impl GameConfig {
    /// The exe's file name, which is also the name its process runs under.
    pub fn exe_name(&self) -> &str {
        self.exe
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
    }

    /// The folder holding the exe, for the game installed in `install_dir`.
    pub fn game_dir_in(&self, install_dir: &Path) -> PathBuf {
        match self.exe.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => install_dir.join(dir),
            _ => install_dir.to_path_buf(),
        }
    }

    /// Parses a game's file for the system lzshade runs on. `id` and `file`
    /// are where it came from.
    pub fn parse(id: &str, file: &Path, text: &str) -> Result<Self> {
        Self::parse_for(Os::CURRENT, id, file, text)
    }

    /// Parses a game's file as it reads on `os`: its settings with that
    /// system's block laid over them.
    pub fn parse_for(os: Os, id: &str, file: &Path, text: &str) -> Result<Self> {
        let raw: RawConfig = serde_saphyr::from_str(text)
            .map_err(|err| anyhow::anyhow!("{err}"))
            .with_context(|| format!("reading {}", file.display()))?;
        raw.for_os(os)
            .and_then(|(raw, repos_in_os_block)| raw.into_config(id, file, os, repos_in_os_block))
            .with_context(|| format!("in {}", file.display()))
    }
}

/// A game's file as written: settings for every system, then optional
/// `linux:` and `windows:` blocks with the same keys, whose settings win on
/// that system. Unknown keys are refused, so a misspelt one isn't silently
/// ignored, in either block.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    name: Option<String>,
    exe: Option<PathBuf>,
    api: Option<GraphicsApi>,
    bits: Option<Bitness>,
    locate: Option<Locate>,
    d3dcompiler: Option<bool>,
    packs: Option<Vec<String>>,
    /// From when packs picked their own games; replaced by `packs`. Only
    /// read to move a file over (see [`upgrade_file`]).
    skip_packs: Option<Vec<String>>,
    repos: Option<Vec<RepoEntry>>,
    reshade_ini: Option<BTreeMap<String, BTreeMap<String, Scalar>>>,
    hooks: Option<Hooks>,
    shell: Option<Vec<String>>,
    linux: Option<Box<RawConfig>>,
    windows: Option<Box<RawConfig>>,
}

/// `over` laid over `base`: `merge` combines them when both are set,
/// otherwise whichever is set wins.
pub(crate) fn overlay<T>(
    base: Option<T>,
    over: Option<T>,
    merge: impl FnOnce(T, T) -> T,
) -> Option<T> {
    match (base, over) {
        (Some(base), Some(over)) => Some(merge(base, over)),
        (base, over) => over.or(base),
    }
}

/// A setting a file has to have, at the top or in this system's block.
pub(crate) fn required<T>(value: Option<T>, key: &str, os: Os) -> Result<T> {
    value.with_context(|| {
        format!(
            "`{key}` is missing; set it at the top of the file, or in a `{}:` block",
            os.key()
        )
    })
}

/// A repo in a game's file: `owner/repo` (or a GitHub URL), or that as
/// `url` with a `name` and `branch`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RepoEntry {
    Url(String),
    Full {
        url: String,
        name: Option<String>,
        branch: Option<String>,
    },
}

/// An ini value, which YAML may read as a number or a boolean.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Scalar {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
}

impl Scalar {
    fn to_ini(&self) -> String {
        match self {
            // ReShade writes booleans as 1 and 0.
            Scalar::Bool(value) => if *value { "1" } else { "0" }.to_owned(),
            Scalar::Int(value) => value.to_string(),
            Scalar::Float(value) => value.to_string(),
            Scalar::Text(value) => value.clone(),
        }
    }
}

impl RawConfig {
    /// The settings for `os`: its block, if the file has one, laid over the
    /// rest. Also says whether that block set `repos`.
    fn for_os(mut self, os: Os) -> Result<(RawConfig, bool)> {
        let linux = self.linux.take();
        let windows = self.windows.take();
        for (key, block) in [("linux", &linux), ("windows", &windows)] {
            if block
                .as_ref()
                .is_some_and(|block| block.linux.is_some() || block.windows.is_some())
            {
                bail!("`{key}:` can't hold another `linux:` or `windows:` block");
            }
        }
        let block = match os {
            Os::Linux => linux,
            Os::Windows => windows,
        };
        Ok(match block {
            Some(block) => {
                let repos = block.repos.is_some();
                (self.overlaid(*block), repos)
            }
            None => (self, false),
        })
    }

    /// These settings with `over`'s laid on top. A value `over` sets
    /// replaces this one; `locate`, `hooks` and `reshade_ini` are merged key
    /// by key instead, so a block only needs what differs.
    fn overlaid(self, over: RawConfig) -> RawConfig {
        RawConfig {
            name: over.name.or(self.name),
            exe: over.exe.or(self.exe),
            api: over.api.or(self.api),
            bits: over.bits.or(self.bits),
            locate: overlay(self.locate, over.locate, Locate::overlaid),
            d3dcompiler: over.d3dcompiler.or(self.d3dcompiler),
            packs: over.packs.or(self.packs),
            skip_packs: over.skip_packs.or(self.skip_packs),
            repos: over.repos.or(self.repos),
            reshade_ini: overlay(self.reshade_ini, over.reshade_ini, |mut base, over| {
                for (section, keys) in over {
                    base.entry(section).or_default().extend(keys);
                }
                base
            }),
            hooks: overlay(self.hooks, over.hooks, Hooks::overlaid),
            shell: over.shell.or(self.shell),
            linux: None,
            windows: None,
        }
    }

    fn into_config(
        self,
        id: &str,
        file: &Path,
        os: Os,
        repos_in_os_block: bool,
    ) -> Result<GameConfig> {
        let name = required(self.name, "name", os)?;
        let exe = required(self.exe, "exe", os)?;
        let locate = required(self.locate, "locate", os)?;
        if name.trim().is_empty() {
            bail!("`name` is empty");
        }
        let escapes = exe.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        });
        if escapes || exe.file_name().is_none() {
            bail!(
                "`exe` should be the exe's path inside the game's folder, like game/game.exe, not {}",
                exe.display()
            );
        }
        let locate = locate.checked(os)?;
        if self.skip_packs.is_some() {
            bail!(
                "`skip_packs` is gone: a game's file lists the packs it gets in `packs:`, \
                 so drop `skip_packs` and leave those packs out of `packs:`"
            );
        }
        let packs = self.packs.unwrap_or_default();
        for (index, pack) in packs.iter().enumerate() {
            if !is_valid_id(pack) {
                bail!("{pack:?} in `packs` isn't a pack name");
            }
            if packs[..index].contains(pack) {
                bail!("`packs` lists {pack} twice");
            }
        }
        if self.shell.as_ref().is_some_and(|shell| {
            shell
                .first()
                .is_none_or(|program| program.trim().is_empty())
        }) {
            bail!("`shell` needs a program, like [bash, -c]");
        }

        let mut repos: Vec<Repo> = Vec::new();
        for entry in self.repos.unwrap_or_default() {
            let repo = match entry {
                RepoEntry::Url(url) => Repo::new(&url, None, None)?,
                RepoEntry::Full { url, name, branch } => {
                    Repo::new(&url, name.as_deref(), branch.as_deref())?
                }
            };
            if repos.iter().any(|other| other.name == repo.name) {
                bail!(
                    "two repos are called {}; give one a different `name`",
                    repo.name
                );
            }
            repos.push(repo);
        }

        let reshade_ini = self
            .reshade_ini
            .unwrap_or_default()
            .into_iter()
            .flat_map(|(section, keys)| {
                keys.into_iter().map(move |(key, value)| IniSetting {
                    section: section.clone(),
                    key,
                    value: value.to_ini(),
                })
            })
            .collect();

        Ok(GameConfig {
            id: id.to_owned(),
            file: file.to_path_buf(),
            name,
            exe,
            api: self.api,
            bits: self.bits,
            locate,
            d3dcompiler: self.d3dcompiler.unwrap_or(true),
            packs,
            repos,
            reshade_ini,
            hooks: self.hooks.unwrap_or_default(),
            shell: self.shell,
            repos_in_os_block,
        })
    }
}

impl Locate {
    /// `over` laid over these settings. A way of finding the game in `over`
    /// replaces all of these, `prefix` included, since a prefix belongs to
    /// the way it goes with; otherwise `over` can only set the `prefix`.
    fn overlaid(self, over: Locate) -> Locate {
        if over.steam.is_some() || over.install_dir.is_some() || over.script.is_some() {
            over
        } else {
            Locate {
                prefix: over.prefix.or(self.prefix),
                ..self
            }
        }
    }

    /// Checks that it uses exactly one way, and expands `~` in its paths.
    fn checked(self, os: Os) -> Result<Self> {
        let ways = [
            self.steam.is_some(),
            self.install_dir.is_some(),
            self.script.is_some(),
        ];
        match ways.iter().filter(|&&way| way).count() {
            1 => {}
            0 => bail!("`locate` needs one of `steam`, `install_dir` or `script`"),
            _ => bail!("`locate` takes only one of `steam`, `install_dir` or `script`"),
        }
        // On Linux the game runs in a Wine prefix, which a fixed folder
        // can't find by itself.
        if os == Os::Linux && self.install_dir.is_some() && self.prefix.is_none() {
            bail!("`locate` has an `install_dir` but no `prefix`");
        }
        Ok(Locate {
            install_dir: self.install_dir.map(|dir| expand_home(&dir)),
            // Games on Windows don't run in a Wine prefix.
            prefix: self
                .prefix
                .filter(|_| os == Os::Linux)
                .map(|dir| expand_home(&dir)),
            ..self
        })
    }

    /// How the game is found, for messages.
    pub fn describe(&self) -> String {
        if let Some(app_id) = self.steam {
            format!("Steam app {app_id}")
        } else if let Some(dir) = &self.install_dir {
            dir.display().to_string()
        } else {
            "script".to_owned()
        }
    }
}

/// `~/x` as a path in the home folder.
fn expand_home(path: &Path) -> PathBuf {
    match (path.strip_prefix("~"), dirs::home_dir()) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => path.to_path_buf(),
    }
}

/// Every game lzshade looks after, by id. A file that can't be read is kept
/// as its error, so one broken file only stops commands for that game.
#[derive(Debug, Clone, Default)]
pub struct Games {
    pub games: BTreeMap<String, GameConfig>,
    pub broken: BTreeMap<String, String>,
}

impl Games {
    /// Reads every game's file, moving older settings files over first.
    pub fn load() -> Result<Self> {
        let dir = paths::games_dir()?;
        if !dir.exists() {
            migrate(&dir)?;
            // Everything just written lists its packs already.
            mark_packs_listed(&dir);
        }
        // Files from before game files listed their packs get a list once,
        // on the first read after upgrading; one written later without a
        // list is left as it is.
        let mut packs_to_list = (!dir.join(PACKS_LISTED_MARKER).exists())
            .then(|| crate::packs::all().ok().map(|loaded| loaded.packs));
        let mut all_listed = true;
        let mut changed_any = false;
        let mut games = Games::default();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(games),
            Err(err) => return Err(err).with_context(|| format!("reading {}", dir.display())),
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(id) = game_file_id(&path) else {
                continue;
            };
            if !is_valid_id(id) {
                games.broken.insert(
                    id.to_owned(),
                    format!(
                        "{} isn't a usable game id; rename the file using lower-case letters, digits, '-' and '_'",
                        path.display()
                    ),
                );
                continue;
            }
            let loaded = fs::read_to_string(&path)
                .with_context(|| format!("reading {}", path.display()))
                .map(|text| {
                    let upgrade = upgrade_file(id, &path, text, packs_to_list.as_mut());
                    all_listed &= upgrade.complete;
                    changed_any |= upgrade.saved;
                    upgrade.text
                })
                .and_then(|text| GameConfig::parse(id, &path, &text));
            match loaded {
                Ok(config) => {
                    games.games.insert(id.to_owned(), config);
                }
                Err(err) => {
                    games.broken.insert(id.to_owned(), format!("{err:#}"));
                }
            }
        }
        if packs_to_list.is_some() && all_listed {
            mark_packs_listed(&dir);
        }
        if changed_any {
            // The copy of lzshade the add-on runs at game start may be an
            // older one that can't read the upgraded files; it gets this
            // one, as `install` and `update` would give it.
            let _ = crate::addon::refresh_helper();
        }
        Ok(games)
    }

    pub fn get(&self, id: &str) -> Result<&GameConfig> {
        if let Some(config) = self.games.get(id) {
            return Ok(config);
        }
        if let Some(err) = self.broken.get(id) {
            bail!("{err}");
        }
        bail!("lzshade doesn't know a game called {id:?}; `lzshade game list` shows them")
    }

    /// Every id, readable or not.
    pub fn ids(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self
            .games
            .keys()
            .chain(self.broken.keys())
            .map(String::as_str)
            .collect();
        ids.sort_unstable();
        ids
    }
}

/// The id of a `<id>.yaml` (or `.yml`) file.
fn game_file_id(path: &Path) -> Option<&str> {
    let extension = path.extension()?.to_str()?;
    if !matches!(extension, "yaml" | "yml") || !path.is_file() {
        return None;
    }
    path.file_stem()?.to_str()
}

/// Where the file for `id` goes.
pub fn file_path(id: &str) -> Result<PathBuf> {
    Ok(paths::games_dir()?.join(format!("{id}.yaml")))
}

/// Saves a new game's file. It's read back first, so a broken file is
/// never written.
pub fn create(id: &str, text: &str) -> Result<GameConfig> {
    if !is_valid_id(id) {
        bail!("{id:?} can't be a game id; use up to 32 lower-case letters, digits, '-' and '_'");
    }
    let path = file_path(id)?;
    let games = Games::load()?;
    if let Ok(existing) = games.get(id) {
        bail!(
            "there's already a game called {id} ({}, in {})",
            existing.name,
            existing.file.display()
        );
    }
    if games.broken.contains_key(id) || path.exists() {
        bail!("{} already exists", path.display());
    }
    let config = GameConfig::parse(id, &path, text)?;
    let dir = path.parent().context("games folder has no parent")?;
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    fsutil::write_atomic(&path, text.as_bytes())?;
    Ok(config)
}

/// Deletes a game's file.
pub fn remove(config: &GameConfig) -> Result<()> {
    fs::remove_file(&config.file).with_context(|| format!("removing {}", config.file.display()))
}

/// Replaces the `repos:` list in a game's file, keeping the rest of the
/// file (comments and all) as it is.
pub fn set_repos(config: &GameConfig, repos: &[Repo]) -> Result<()> {
    if config.repos_in_os_block {
        bail!(
            "{} sets `repos` in its `{}:` block; edit that list by hand",
            config.file.display(),
            Os::CURRENT.key()
        );
    }
    let text = fs::read_to_string(&config.file)
        .with_context(|| format!("reading {}", config.file.display()))?;
    let updated = replace_top_level(&text, "repos", &repos_yaml(repos));
    let check = GameConfig::parse(&config.id, &config.file, &updated);
    match check {
        Ok(check) if check.repos == repos => {}
        _ => bail!(
            "couldn't update the repos in {}; edit its `repos:` list by hand",
            config.file.display()
        ),
    }
    fsutil::write_atomic(&config.file, updated.as_bytes())
}

/// Marks a games folder whose files list their packs, so the one-time move
/// from packs picking their own games isn't repeated.
const PACKS_LISTED_MARKER: &str = ".packs-listed";

fn mark_packs_listed(dir: &Path) {
    // Without the marker the move is only tried again, which is harmless.
    let _ = fs::write(dir.join(PACKS_LISTED_MARKER), "");
}

/// A comment FFXIV's file from older versions has, which pointed at
/// `skip_packs`.
const OLD_FFXIV_PACKS_COMMENT: &str = "\
# gposingway's shaders and presets come from lzshade's built-in gposingway
# pack, which knows FFXIV by its exe; `skip_packs: [gposingway]` turns it
# off for this game.

";

/// What [`upgrade_file`] did.
struct Upgrade {
    text: String,
    /// The file on disk was changed.
    saved: bool,
    /// Nothing is left to try again: a needed `packs:` list was written.
    complete: bool,
}

/// Brings a game file from an older lzshade up to date, saving it if that
/// changed anything, and returns the up-to-date text even when saving
/// failed (it's tried again next time):
///
/// - `gposingway: true`, from before packs had files of their own, becomes
///   `packs: [gposingway]`, and `false` becomes `packs: []`.
/// - With `packs` (the one-time move, after upgrading: `Some(None)` when
///   the pack files couldn't be read), a file without a `packs:` key, from
///   when packs picked their own games, gets one naming the packs it was
///   getting: each pack that suits the game, less any in its `skip_packs`,
///   which goes.
///
/// A result that doesn't read back as a game file is never saved.
fn upgrade_file(
    id: &str,
    path: &Path,
    text: String,
    packs: Option<&mut Option<Vec<crate::packs::Pack>>>,
) -> Upgrade {
    let mut upgraded = text.clone();
    if let Some(line) = upgraded
        .lines()
        .find(|line| line.starts_with("gposingway:"))
    {
        let on = matches!(
            line["gposingway:".len()..]
                .split('#')
                .next()
                .unwrap_or_default()
                .trim(),
            "true" | "yes" | "on"
        );
        let block = if on {
            "packs: [gposingway]\n"
        } else {
            "packs: []\n"
        };
        upgraded = replace_top_level(&upgraded, "gposingway", block);
    }
    let mut complete = true;
    if let Some(packs) = packs
        && !has_packs_key(&upgraded)
    {
        match packs
            .as_deref()
            .and_then(|available| list_packs(id, &upgraded, available))
        {
            Some(listed) => upgraded = listed,
            None => complete = false,
        }
    }
    if upgraded == text {
        return Upgrade {
            text,
            saved: false,
            complete,
        };
    }
    if GameConfig::parse(id, path, &upgraded).is_err() {
        return Upgrade {
            text,
            saved: false,
            complete: false,
        };
    }
    // Through a symlink to the file it points at, so a link kept in a
    // dotfiles folder stays a link.
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let saved = fsutil::write_atomic(&target, upgraded.as_bytes()).is_ok();
    Upgrade {
        text: upgraded,
        saved,
        complete: complete && saved,
    }
}

/// Whether the file has a `packs` key, at the top or in a system's block,
/// even an empty one. A file that can't be read counts as having one, so
/// it's left alone.
fn has_packs_key(text: &str) -> bool {
    let Ok(value) = serde_saphyr::from_str::<serde_json::Value>(text) else {
        return true;
    };
    let has = |value: &serde_json::Value| {
        value
            .as_object()
            .is_some_and(|map| map.contains_key("packs"))
    };
    has(&value)
        || ["linux", "windows"]
            .iter()
            .any(|key| value.get(key).is_some_and(has))
}

/// `text` with a `packs:` list naming the packs the game was getting, chosen
/// among `available`. `None` when the file can't be read well enough to
/// tell which, or the result wouldn't read back with that list.
fn list_packs(id: &str, text: &str, available: &[crate::packs::Pack]) -> Option<String> {
    let raw: RawConfig = serde_saphyr::from_str(text).ok()?;
    let (raw, _) = raw.for_os(Os::CURRENT).ok()?;
    let exe = raw.exe.as_deref()?.file_name()?.to_str()?.to_owned();
    let steam = raw.locate.as_ref().and_then(|locate| locate.steam);
    let skipped = raw.skip_packs.unwrap_or_default();
    let names: Vec<String> = crate::packs::suggested_from(available, id, &exe, steam)
        .into_iter()
        .filter(|name| !skipped.contains(name))
        .collect();
    let listed = with_packs_list(&text.replace(OLD_FFXIV_PACKS_COMMENT, ""), &names);
    let check = GameConfig::parse(id, Path::new(""), &listed).ok()?;
    (check.packs == names).then_some(listed)
}

/// `names` as a YAML list on one line.
fn yaml_list(names: &[String]) -> String {
    let items: Vec<String> = names.iter().map(|name| yaml_str(name)).collect();
    format!("[{}]", items.join(", "))
}

/// The `packs:` line lzshade writes, with its comment.
fn packs_block(names: &[String]) -> String {
    format!(
        "# Shader packs this game gets, by name.\npacks: {}\n",
        yaml_list(names)
    )
}

/// `text` with a top-level `packs:` list: in place of `skip_packs` if the
/// file has it, otherwise just before its `repos:` (or first system block)
/// and the comments above that, otherwise at the end.
fn with_packs_list(text: &str, names: &[String]) -> String {
    let block = packs_block(names);
    let lines: Vec<&str> = text.lines().collect();
    if block_range(&lines, "skip_packs").is_some() {
        return replace_top_level(text, "skip_packs", &block);
    }
    let Some(mut at) = ["repos", "linux", "windows"]
        .iter()
        .filter_map(|key| block_range(&lines, key).map(|(start, _)| start))
        .min()
    else {
        return replace_top_level(text, "packs", &block);
    };
    while at > 0 && lines[at - 1].starts_with('#') {
        at -= 1;
    }
    let mut out: Vec<&str> = lines[..at].to_vec();
    out.extend(block.lines());
    out.push("");
    out.extend(&lines[at..]);
    let mut out = out.join("\n");
    out.push('\n');
    out
}

/// Where the top-level `key:` block is in `lines`: from the key's line up
/// to (not including) the next line that starts at the left edge and isn't
/// a list item (YAML lets those sit at the key's own indent). Blank lines
/// before what follows stay with what follows.
fn block_range(lines: &[&str], key: &str) -> Option<(usize, usize)> {
    let is_key = |line: &str| {
        line.strip_prefix(key)
            .is_some_and(|rest| rest.starts_with(':'))
    };
    let start = lines.iter().position(|line| is_key(line))?;
    let mut end = start + 1;
    while end < lines.len() {
        let line = lines[end];
        let continues = line.trim().is_empty()
            || line.starts_with([' ', '\t'])
            || (line.starts_with('-') && !line.starts_with("---"));
        if !continues {
            break;
        }
        end += 1;
    }
    while end > start + 1 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    Some((start, end))
}

/// `text` with the top-level `key:` and everything indented under it (or
/// listed under it) replaced by `block`, or with `block` added at the end
/// if there's no such key.
fn replace_top_level(text: &str, key: &str, block: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let Some((start, end)) = block_range(&lines, key) else {
        if block.is_empty() {
            return text.to_owned();
        }
        let mut out = text.trim_end().to_owned();
        out.push_str("\n\n");
        out.push_str(block);
        return out;
    };
    let mut out: Vec<&str> = lines[..start].to_vec();
    out.extend(block.trim_end().lines());
    out.extend(&lines[end..]);
    let mut out = out.join("\n");
    out.push('\n');
    out
}

/// The `repos:` list as YAML.
fn repos_yaml(repos: &[Repo]) -> String {
    if repos.is_empty() {
        return "repos: []\n".to_owned();
    }
    let mut out = String::from("repos:\n");
    for repo in repos {
        let short = format!("{}/{}", repo.owner, repo.repo);
        let default_name = Repo::new(&short, None, None)
            .map(|plain| plain.name)
            .unwrap_or_default();
        if repo.name == default_name && repo.branch.is_none() {
            out.push_str(&format!("  - {}\n", yaml_str(&short)));
            continue;
        }
        out.push_str(&format!("  - url: {}\n", yaml_str(&short)));
        if repo.name != default_name {
            out.push_str(&format!("    name: {}\n", yaml_str(&repo.name)));
        }
        if let Some(branch) = &repo.branch {
            out.push_str(&format!("    branch: {}\n", yaml_str(branch)));
        }
    }
    out
}

/// `value` as a YAML scalar: as it is when that's safe, quoted otherwise.
pub fn yaml_str(value: &str) -> String {
    let plain = value
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ' '))
        && !value.ends_with(' ')
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "~"
        )
        && value.parse::<f64>().is_err();
    if plain {
        value.to_owned()
    } else {
        // A JSON string is also a valid YAML double-quoted string.
        serde_json::to_string(value).unwrap_or_default()
    }
}

/// The help at the end of every game file lzshade writes.
const MORE_SETTINGS: &str = "\
# More that can go in a game's file (see lzshade's README):
#
# api: d3d9             # the graphics API: dxgi (Direct3D 10-12), d3d9, opengl
#                       # or vulkan (default: what it was installed for, or
#                       # else what the exe imports)
# bits: 32              # 32 or 64 (default: the same way)
#
# d3dcompiler: false    # Linux only: leave the Wine prefix's d3dcompiler_47.dll
#                       # alone
#
# reshade_ini:          # ReShade.ini settings, filled in when missing
#   GENERAL:
#     PerformanceMode: 1
#
# hooks:                # scripts, run in the game folder
#   before_update: ...  # before lzshade changes the game's files
#   after_update: ...   # after it has
#   on_launch: ...      # each game start, before ReShade loads shaders
#   after_uninstall: ...
#
# shell: [bash, -c]     # what runs the scripts, instead of sh -c (Linux)
#                       # or PowerShell (Windows)
#
# linux:                # settings that replace the ones above on Linux;
#   hooks:              # maps like hooks merge key by key
#     on_launch: ...
# windows:              # the same, on Windows
#   shell: [cmd, /C]
";

/// Where a game being added is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    /// Installed through Steam, with this app id.
    Steam(u32),
    /// In a folder the user named, and on Linux the Wine prefix it runs in.
    Folder {
        install_dir: PathBuf,
        prefix: Option<PathBuf>,
    },
}

impl Location {
    /// The comment and `locate:` settings for it, as lines indented by
    /// `indent` spaces.
    fn locate_lines(&self, indent: usize) -> Vec<String> {
        let pad = " ".repeat(indent);
        let path = |path: &Path| yaml_str(&path.to_string_lossy());
        let mut lines = Vec::new();
        match self {
            Location::Steam(app_id) => {
                lines.push(format!(
                    "{pad}# Found through Steam (`lzshade game add --steam`)."
                ));
                if platform::GAMES_RUN_IN_WINE {
                    lines.push(format!(
                        "{pad}# The Wine prefix is Proton's, which exists once the game has"
                    ));
                    lines.push(format!("{pad}# been started from Steam."));
                }
                lines.push(format!("{pad}locate:"));
                lines.push(format!("{pad}  steam: {app_id}"));
            }
            Location::Folder {
                install_dir,
                prefix,
            } => {
                lines.push(format!(
                    "{pad}# Where the game is on this system (`lzshade game add --game-path`)."
                ));
                lines.push(format!("{pad}locate:"));
                lines.push(format!("{pad}  install_dir: {}", path(install_dir)));
                if let Some(prefix) = prefix {
                    lines.push(format!("{pad}  prefix: {}", path(prefix)));
                }
            }
        }
        lines
    }
}

/// The file for a game lzshade has no ready-made file for, found at
/// `location`, getting `packs` and `repos`. A Steam game is found through
/// Steam on every system; a folder only means something on this one, so it
/// goes in this system's block. `api` and `bits` are written only when
/// given, so that otherwise lzshade reads them from the exe.
pub fn new_file(
    name: &str,
    exe: &Path,
    location: &Location,
    packs: &[String],
    repos: &[Repo],
    api: Option<GraphicsApi>,
    bits: Option<Bitness>,
) -> String {
    let exe = exe.to_string_lossy().replace('\\', "/");
    let mut text = format!(
        "# lzshade's settings for {name}.\n\
         #\n\
         # lzshade reads every .yaml file in this folder, one per game, and the\n\
         # file's name is the game's id (`lzshade --game <id> ...`).\n\
         \n\
         name: {}\n\
         \n\
         # The game's exe, relative to its folder. ReShade goes next to it.\n\
         exe: {}\n\
         \n",
        yaml_str(name),
        yaml_str(&exe),
    );
    if api.is_some() || bits.is_some() {
        text.push_str(
            "# Its graphics API and whether it's 32 or 64-bit, which lzshade would\n\
             # otherwise read from the exe.\n",
        );
        if let Some(api) = api {
            text.push_str(&format!("api: {}\n", api.key()));
        }
        if let Some(bits) = bits {
            text.push_str(&format!("bits: {}\n", u32::from(bits)));
        }
        text.push('\n');
    }
    if let Location::Steam(_) = location {
        for line in location.locate_lines(0) {
            text.push_str(&line);
            text.push('\n');
        }
        text.push('\n');
    }
    text.push_str(&packs_block(packs));
    text.push('\n');
    text.push_str("# Shader repositories from GitHub; `lzshade repo add` adds to this.\n");
    text.push_str(&repos_yaml(repos));
    text.push('\n');
    if let Location::Folder { .. } = location {
        text.push_str(&format!("{}:\n", Os::CURRENT.key()));
        for line in location.locate_lines(2) {
            text.push_str(&line);
            text.push('\n');
        }
        text.push('\n');
    }
    text.push_str(MORE_SETTINGS);
    text
}

/// A ready-made game file with `os`'s `locate:` set to `location`, so the
/// game's own settings apply to a copy lzshade can't find by itself. The
/// other system's block is left as it is. The comments right above the old
/// `locate:` go with it, since they describe it.
pub fn with_location(text: &str, os: Os, location: &Location) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let entry = location.locate_lines(2);
    let indent = |line: &str| line.len() - line.trim_start().len();
    let mut out: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
    match block_range(&lines, os.key()) {
        None => {
            while out.last().is_some_and(|line| line.trim().is_empty()) {
                out.pop();
            }
            out.push(String::new());
            out.push(format!("{}:", os.key()));
            out.extend(entry);
        }
        Some((start, end)) => {
            let child = (start + 1..end).find(|&at| {
                indent(lines[at]) == 2 && lines[at].trim_start().starts_with("locate:")
            });
            match child {
                Some(at) => {
                    let mut child_end = at + 1;
                    while child_end < end
                        && (lines[child_end].trim().is_empty() || indent(lines[child_end]) > 2)
                    {
                        child_end += 1;
                    }
                    while child_end > at + 1 && lines[child_end - 1].trim().is_empty() {
                        child_end -= 1;
                    }
                    let mut from = at;
                    while from > start + 1
                        && indent(lines[from - 1]) == 2
                        && lines[from - 1].trim_start().starts_with('#')
                    {
                        from -= 1;
                    }
                    out.splice(from..child_end, entry);
                }
                None => {
                    out.splice(start + 1..start + 1, entry);
                }
            }
        }
    }
    let mut out = out.join("\n");
    out.push('\n');
    out
}

/// A game id made from its name, like `granblue-fantasy-relink` from
/// "Granblue Fantasy: Relink", for when none was given. `None` if the name
/// has nothing to make one from.
pub fn id_from_name(name: &str) -> Option<String> {
    let mut id = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            id.push(c.to_ascii_lowercase());
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    id.truncate(32);
    let id = id.trim_end_matches('-').to_owned();
    is_valid_id(&id).then_some(id)
}

/// The Wine prefix a folder is in: the nearest folder above it holding
/// `drive_c` and Wine's `system.reg`. Lutris, Bottles and Proton keep games
/// inside their prefix's `drive_c`, so their folder says which prefix it is.
pub fn prefix_around(dir: &Path) -> Option<PathBuf> {
    dir.ancestors()
        .find(|ancestor| ancestor.join("drive_c").is_dir() && ancestor.join("system.reg").is_file())
        .map(Path::to_path_buf)
}

/// The install folder for a game whose exe is at `exe` (relative to it),
/// given either that folder or the one holding the exe.
pub fn install_dir_for(path: &Path, exe: &Path) -> Result<PathBuf> {
    if path.join(exe).is_file() {
        return Ok(path.to_path_buf());
    }
    let mut dir = path.to_path_buf();
    if let Some(exe_dir) = exe.parent() {
        for component in exe_dir.components().rev() {
            // Windows' folder names ignore case; the check below that the
            // exe is really there keeps this safe on Linux too.
            if !dir
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(component.as_os_str()))
            {
                break;
            }
            dir.pop();
        }
    }
    if dir.join(exe).is_file() {
        return Ok(dir);
    }
    bail!(
        "{} isn't in {}; pass the folder the game is installed in",
        exe.display(),
        path.display()
    )
}

/// The shader set a game added from Steam starts with: ReShade's standard
/// effects and the headers other effects include, the same set ReShade's own
/// installer picks by default.
pub fn standard_repos() -> Vec<Repo> {
    vec![
        Repo::new("crosire/reshade-shaders", None, None)
            .expect("the standard shader repository is a valid GitHub repository"),
    ]
}

/// Moves settings from before game files existed into them, once: the
/// `games.json` of the first multi-game lzshade, or before that FFXIV's
/// `repos.json` and its install record. Afterwards the games folder exists,
/// so this doesn't run again.
///
/// The old files stay where they are: the copy of lzshade the add-on runs
/// at game start may still be an older one that reads them, until the next
/// `install` or `update` refreshes it.
fn migrate(dir: &Path) -> Result<()> {
    #[derive(Deserialize)]
    struct OldGames {
        #[serde(default)]
        games: BTreeMap<String, OldGame>,
    }
    #[derive(Deserialize)]
    struct OldGame {
        name: String,
        launcher: OldLauncher,
        exe: PathBuf,
        #[serde(default)]
        repos: Vec<Repo>,
    }
    #[derive(Deserialize)]
    #[serde(tag = "type", rename_all = "kebab-case")]
    enum OldLauncher {
        Xivlauncher,
        Steam { app_id: u32 },
    }
    #[derive(Deserialize)]
    struct OldRepos {
        #[serde(default)]
        repos: Vec<Repo>,
    }
    /// The only game lzshade looked after before games.json.
    const FIRST_GAME: &str = "ffxiv";
    let ffxiv = || template(FIRST_GAME).expect("lzshade ships FFXIV's file");

    let games_json = paths::legacy_games_file()?;
    let repos_json = paths::repos_file()?;
    let mut files: Vec<(String, String)> = Vec::new();
    if let Some(text) = read_if_exists(&games_json)? {
        let old: OldGames = serde_json::from_str(&text)
            .with_context(|| format!("parsing {}", games_json.display()))?;
        for (id, game) in old.games {
            let text = match game.launcher {
                OldLauncher::Xivlauncher => {
                    replace_top_level(ffxiv(), "repos", &repos_yaml(&game.repos))
                }
                OldLauncher::Steam { app_id } => {
                    // Back then, every pack that suited the game applied.
                    let exe_name = game
                        .exe
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or_default();
                    let packs = crate::packs::all()
                        .map(|loaded| {
                            crate::packs::suggested_from(&loaded.packs, &id, exe_name, Some(app_id))
                        })
                        .unwrap_or_default();
                    new_file(
                        &game.name,
                        &game.exe,
                        &Location::Steam(app_id),
                        &packs,
                        &game.repos,
                        None,
                        None,
                    )
                }
            };
            files.push((id, text));
        }
    } else if let Some(text) = read_if_exists(&repos_json)? {
        let old: OldRepos = serde_json::from_str(&text)
            .with_context(|| format!("parsing {}", repos_json.display()))?;
        files.push((
            FIRST_GAME.to_owned(),
            replace_top_level(ffxiv(), "repos", &repos_yaml(&old.repos)),
        ));
    } else if State::load(FIRST_GAME)?.game_dir.is_some() {
        files.push((FIRST_GAME.to_owned(), ffxiv().to_owned()));
    }

    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    for (id, text) in &files {
        // The id becomes a file name, so an odd one in an old games.json is
        // skipped rather than allowed to put a file outside the games
        // folder. games.json itself stays, so nothing is lost.
        if !is_valid_id(id) {
            continue;
        }
        let path = dir.join(format!("{id}.yaml"));
        GameConfig::parse(id, &path, text)
            .with_context(|| format!("moving {id}'s settings to {}", path.display()))?;
        fsutil::write_atomic(&path, text.as_bytes())?;
    }
    Ok(())
}

fn read_if_exists(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

/// Game ids go on the command line and into file names, so only plain ones.
pub fn is_valid_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

/// An exe found in a game's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExeCandidate {
    /// Relative to the install folder.
    pub path: PathBuf,
    /// The graphics API it imports.
    pub api: GraphicsApi,
    pub bits: Bitness,
}

impl ExeCandidate {
    /// Reads the exe at `full`, `relative` to the install folder. `None`
    /// when it isn't a Windows program.
    fn read(full: &Path, relative: &Path) -> Option<Self> {
        let imports = pe::imports(full).ok()?;
        Some(ExeCandidate {
            path: relative.to_path_buf(),
            api: GraphicsApi::of(&imports),
            bits: pe::bitness(full).ok()?,
        })
    }

    /// Whether lzshade can install ReShade for the API it imports.
    fn is_supported(&self) -> bool {
        self.api.reshade_dll().is_some()
    }
}

/// How deep under the install folder to look for the exe. Unreal Engine
/// games keep theirs at `<Project>/Binaries/Win64`.
const EXE_SEARCH_DEPTH: usize = 4;

/// Exes that come with games but aren't them.
fn is_helper_exe(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "crash",
        "launcher",
        "unins",
        "redist",
        "setup",
        "helper",
        "update",
        "report",
        "dxwebsetup",
        "vc_",
        "easyanticheat",
        "battleye",
    ]
    .iter()
    .any(|part| name.contains(part))
}

/// Every exe under the install folder that could be the game, with the
/// graphics API it imports and its bitness.
pub fn exe_candidates(install_dir: &Path) -> Vec<ExeCandidate> {
    let mut found = Vec::new();
    let mut dirs = vec![(install_dir.to_path_buf(), 0)];
    while let Some((dir, depth)) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if depth < EXE_SEARCH_DEPTH {
                    dirs.push((path, depth + 1));
                }
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if !kind.is_file()
                || !name.to_ascii_lowercase().ends_with(".exe")
                || is_helper_exe(&name)
            {
                continue;
            }
            let Ok(relative) = path.strip_prefix(install_dir) else {
                continue;
            };
            found.extend(ExeCandidate::read(&path, relative));
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// Picks the game's exe in its install folder: the one that imports
/// Direct3D 10–12, if exactly one does, or else the one that imports another
/// graphics API lzshade installs ReShade for (Direct3D 9 or OpenGL), if
/// exactly one does. Launchers and tools next to a game often use those.
pub fn find_exe(install_dir: &Path) -> Result<ExeCandidate> {
    let candidates = exe_candidates(install_dir);
    let supported: Vec<&ExeCandidate> =
        candidates.iter().filter(|exe| exe.is_supported()).collect();
    let dxgi: Vec<&ExeCandidate> = supported
        .iter()
        .copied()
        .filter(|exe| exe.api == GraphicsApi::Dxgi)
        .collect();
    let picks = if dxgi.len() == 1 { dxgi } else { supported };
    match picks.as_slice() {
        [exe] => Ok((*exe).clone()),
        [] if candidates.is_empty() => bail!(
            "found no .exe in {}; pass --exe with the game's exe",
            install_dir.display()
        ),
        [] => bail!(
            "none of the exes in {} use Direct3D 9–12 or OpenGL directly:\n{}\npass --exe \
             with the game's exe, and --api if it loads its graphics API some other way",
            install_dir.display(),
            list(&candidates)
        ),
        _ => bail!(
            "more than one exe in {} could be the game:\n{}\npass --exe with the right one",
            install_dir.display(),
            list(&candidates)
        ),
    }
}

fn list(candidates: &[ExeCandidate]) -> String {
    candidates
        .iter()
        .map(|exe| {
            format!(
                "  {} ({}, {})",
                exe.path.display(),
                exe.api.describe(),
                exe.bits.describe()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Checks an exe given with `--exe` or a ready-made file: that it's there,
/// inside the install folder, and a Windows program. Returns it relative to
/// the install folder, with the graphics API it imports and its bitness;
/// whether lzshade supports that API is the caller's to check, since the
/// user can say the game uses another.
pub fn check_exe(install_dir: &Path, exe: &Path) -> Result<ExeCandidate> {
    let full = if exe.is_absolute() {
        exe.to_path_buf()
    } else {
        install_dir.join(exe)
    };
    if !full.is_file() {
        bail!("{} doesn't exist", full.display());
    }
    let relative = full
        .canonicalize()
        .ok()
        .and_then(|full| {
            let base = install_dir.canonicalize().ok()?;
            full.strip_prefix(base).ok().map(Path::to_path_buf)
        })
        .with_context(|| {
            format!(
                "{} isn't inside the game's folder, {}",
                full.display(),
                install_dir.display()
            )
        })?;
    ExeCandidate::read(&full, &relative)
        .with_context(|| format!("{} isn't a Windows program", full.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<GameConfig> {
        GameConfig::parse("test", Path::new("test.yaml"), text)
    }

    fn parse_on(os: Os, text: &str) -> Result<GameConfig> {
        GameConfig::parse_for(os, "test", Path::new("test.yaml"), text)
    }

    const PER_SYSTEM: &str = "\
name: G
exe: bin/g.exe
locate:
  steam: 1
repos: [a/shared]
reshade_ini:
  GENERAL: {A: 1, B: 2}
hooks:
  before_update: echo before
  on_launch: echo launch

linux:
  locate:
    prefix: /pfx
  reshade_ini:
    GENERAL: {B: 3}
    INPUT: {KeyOverlay: '36,0,0,0'}
  hooks:
    on_launch: echo linux launch

windows:
  exe: bin/g-win.exe
  locate:
    install_dir: C:/Games/g
  repos: []
  shell: [cmd, /C]
";

    #[test]
    fn a_systems_block_overrides_only_what_it_sets() {
        let linux = parse_on(Os::Linux, PER_SYSTEM).unwrap();
        assert_eq!(linux.exe, Path::new("bin/g.exe"));
        // The way stays Steam; the block only adds a prefix.
        assert_eq!(linux.locate.steam, Some(1));
        assert_eq!(linux.locate.prefix.as_deref(), Some(Path::new("/pfx")));
        assert_eq!(linux.repos.len(), 1);
        assert!(!linux.repos_in_os_block);
        // Maps merge key by key.
        assert_eq!(linux.hooks.before_update.as_deref(), Some("echo before"));
        assert_eq!(linux.hooks.on_launch.as_deref(), Some("echo linux launch"));
        let ini: Vec<(&str, &str, &str)> = linux
            .reshade_ini
            .iter()
            .map(|s| (s.section.as_str(), s.key.as_str(), s.value.as_str()))
            .collect();
        assert_eq!(
            ini,
            [
                ("GENERAL", "A", "1"),
                ("GENERAL", "B", "3"),
                ("INPUT", "KeyOverlay", "36,0,0,0")
            ]
        );
        assert_eq!(linux.shell, None);

        let windows = parse_on(Os::Windows, PER_SYSTEM).unwrap();
        assert_eq!(windows.exe, Path::new("bin/g-win.exe"));
        // A different way replaces Steam rather than adding a second one.
        assert_eq!(windows.locate.steam, None);
        assert_eq!(
            windows.locate.install_dir.as_deref(),
            Some(Path::new("C:/Games/g"))
        );
        assert!(windows.repos.is_empty());
        assert!(windows.repos_in_os_block);
        assert_eq!(windows.hooks.on_launch.as_deref(), Some("echo launch"));
        assert_eq!(
            windows.shell.as_deref(),
            Some(&["cmd".to_owned(), "/C".to_owned()][..])
        );
    }

    #[test]
    fn a_prefix_goes_with_its_way_of_finding_the_game() {
        let text = "name: G\nexe: g.exe\nlocate: {install_dir: /g, prefix: /pfx}\n\
                    windows:\n  locate: {install_dir: 'C:/G'}\n\
                    linux:\n  locate: {prefix: /other-pfx}\n";
        // A block's own way brings no prefix from the top.
        let windows = parse_on(Os::Windows, text).unwrap();
        assert_eq!(windows.locate.prefix, None);
        // A block with only a prefix keeps the top's way.
        let linux = parse_on(Os::Linux, text).unwrap();
        assert_eq!(linux.locate.install_dir.as_deref(), Some(Path::new("/g")));
        assert_eq!(
            linux.locate.prefix.as_deref(),
            Some(Path::new("/other-pfx"))
        );
        // Windows never uses a prefix, even one set at the top.
        let plain = "name: G\nexe: g.exe\nlocate: {install_dir: /g, prefix: /pfx}\n";
        assert_eq!(parse_on(Os::Windows, plain).unwrap().locate.prefix, None);
    }

    #[test]
    fn settings_can_live_only_in_a_systems_block() {
        let text = "linux:\n  name: G\n  exe: g.exe\n  locate: {steam: 1}\n";
        assert_eq!(parse_on(Os::Linux, text).unwrap().name, "G");
        let err = format!("{:#}", parse_on(Os::Windows, text).unwrap_err());
        assert!(err.contains("`name` is missing"), "{err}");
        assert!(err.contains("`windows:` block"), "{err}");
    }

    #[test]
    fn checks_both_systems_blocks_for_typos() {
        let base = "name: G\nexe: g.exe\nlocate: {steam: 1}\n";
        for block in ["linux", "windows"] {
            let err = format!(
                "{:#}",
                parse(&format!("{base}{block}:\n  exee: x.exe\n")).unwrap_err()
            );
            assert!(err.contains("exee"), "{block}: {err}");
        }
        let err = format!(
            "{:#}",
            parse(&format!("{base}linux:\n  windows:\n    exe: x.exe\n")).unwrap_err()
        );
        assert!(err.contains("can't hold another"), "{err}");
    }

    #[test]
    fn repo_commands_leave_a_systems_list_alone() {
        let config = parse_on(
            Os::CURRENT,
            &format!(
                "name: G\nexe: g.exe\nlocate: {{steam: 1}}\n{}:\n  repos: [a/b]\n",
                Os::CURRENT.key()
            ),
        )
        .unwrap();
        assert!(config.repos_in_os_block);
        let err = format!("{:#}", set_repos(&config, &[]).unwrap_err());
        assert!(err.contains("block"), "{err}");
    }

    #[test]
    fn api_and_bits_merge_with_systems_blocks() {
        let base = "name: G\nexe: g.exe\nlocate: {steam: 1}\n";
        let plain = parse(base).unwrap();
        assert_eq!((plain.api, plain.bits), (None, None));

        let text =
            format!("{base}api: d3d9\nlinux:\n  bits: 32\nwindows:\n  api: opengl\n  bits: 64\n");
        let linux = parse_on(Os::Linux, &text).unwrap();
        assert_eq!(
            (linux.api, linux.bits),
            (Some(GraphicsApi::D3d9), Some(Bitness::Bits32))
        );
        let windows = parse_on(Os::Windows, &text).unwrap();
        assert_eq!(
            (windows.api, windows.bits),
            (Some(GraphicsApi::OpenGl), Some(Bitness::Bits64))
        );

        for (extra, why) in [
            ("api: d3d11\n", "d3d11"),
            ("api: unknown\n", "unknown"),
            ("bits: 16\n", "32 or 64"),
            ("linux:\n  bits: 128\n", "32 or 64"),
        ] {
            let err = format!("{:#}", parse(&format!("{base}{extra}")).unwrap_err());
            assert!(err.contains(why), "{extra:?} gave {err}");
        }
    }

    #[test]
    fn new_files_write_api_and_bits_only_when_given() {
        let steam = Location::Steam(1);
        let detected = new_file("G", Path::new("g.exe"), &steam, &[], &[], None, None);
        assert!(!detected.contains("\napi:"), "{detected}");
        let config = parse(&detected).unwrap();
        assert_eq!((config.api, config.bits), (None, None));

        let given = new_file(
            "G",
            Path::new("g.exe"),
            &steam,
            &[],
            &[],
            Some(GraphicsApi::OpenGl),
            Some(Bitness::Bits32),
        );
        assert!(given.contains("\napi: opengl\nbits: 32\n"), "{given}");
        let config = parse(&given).unwrap();
        assert_eq!(
            (config.api, config.bits),
            (Some(GraphicsApi::OpenGl), Some(Bitness::Bits32))
        );
    }

    #[test]
    fn picks_the_exe_of_any_api_reshade_supports() {
        use crate::pe::tests::fake_exe;
        let root = std::env::temp_dir().join(format!("lzshade-test-pick-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("bin")).unwrap();
        let write = |path: &str, bits, imports: &[&str]| {
            fs::write(root.join(path), fake_exe(bits, imports, &[])).unwrap()
        };
        write(
            "bin/Game.exe",
            Bitness::Bits32,
            &["kernel32.dll", "d3d9.dll"],
        );
        write("tool.exe", Bitness::Bits64, &["kernel32.dll"]);
        let found = find_exe(&root).unwrap();
        assert_eq!(found.path, Path::new("bin/Game.exe"));
        assert_eq!(
            (found.api, found.bits),
            (GraphicsApi::D3d9, Bitness::Bits32)
        );

        // Next to a Direct3D 10–12 exe, one using Direct3D 9 or OpenGL is
        // taken for a launcher or tool.
        write("Viewer.exe", Bitness::Bits64, &["opengl32.dll"]);
        write("bin/Game.exe", Bitness::Bits64, &["d3d11.dll"]);
        assert_eq!(find_exe(&root).unwrap().path, Path::new("bin/Game.exe"));
        // Without one, two others are too many to choose from.
        write("bin/Game.exe", Bitness::Bits32, &["d3d9.dll"]);
        let err = format!("{:#}", find_exe(&root).unwrap_err());
        assert!(err.contains("more than one exe"), "{err}");
        fs::remove_file(root.join("Viewer.exe")).unwrap();

        // A Vulkan exe isn't one lzshade can install for, so it's no pick.
        write("bin/Game.exe", Bitness::Bits64, &["vulkan-1.dll"]);
        let err = format!("{:#}", find_exe(&root).unwrap_err());
        assert!(err.contains("Game.exe (Vulkan, 64-bit)"), "{err}");
        let checked = check_exe(&root, Path::new("bin/Game.exe")).unwrap();
        assert_eq!(checked.api, GraphicsApi::Vulkan);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn checks_ids() {
        for good in ["ffxiv", "relink", "gbf-relink", "game_2", "7days"] {
            assert!(is_valid_id(good), "{good:?} should be fine");
        }
        for bad in [
            "",
            "Relink",
            "-x",
            "_x",
            "a b",
            "a/b",
            "../x",
            &"x".repeat(33),
        ] {
            assert!(!is_valid_id(bad), "{bad:?} should be refused");
        }
    }

    #[test]
    fn ffxiv_template_reads() {
        let ffxiv = parse(template("ffxiv").unwrap()).unwrap();
        assert_eq!(ffxiv.exe_name(), "ffxiv_dx11.exe");
        assert_eq!(
            ffxiv.game_dir_in(Path::new("/games/FFXIV")),
            Path::new("/games/FFXIV/game")
        );
        assert_eq!(ffxiv.packs, ["gposingway"]);
        assert!(ffxiv.d3dcompiler);
        assert!(ffxiv.locate.script.is_some());
        assert!(ffxiv.repos.is_empty());

        // One file for both systems, each with its own locate script.
        let text = template("ffxiv").unwrap();
        let linux = parse_on(Os::Linux, text).unwrap();
        let windows = parse_on(Os::Windows, text).unwrap();
        let script = |config: &GameConfig| config.locate.script.clone().unwrap();
        assert!(script(&linux).contains("launcher.ini"));
        assert!(script(&windows).contains("launcherConfigV3.json"));
        assert_eq!(linux.exe, windows.exe);
    }

    #[test]
    fn reads_every_setting() {
        let config = parse(
            r#"
name: Some Game
exe: Binaries/Win64/Game.exe
locate:
  install_dir: ~/Games/some-game
  prefix: ~/Games/some-game/pfx
d3dcompiler: false
repos:
  - crosire/reshade-shaders
  - url: https://github.com/CeeJayDK/SweetFX
    name: sfx
    branch: master
reshade_ini:
  GENERAL:
    PerformanceMode: true
    PreprocessorDefinitions: RESHADE_DEPTH_INPUT_IS_REVERSED=1
  DEPTH:
    DepthCopyAtClearIndex: 2
hooks:
  on_launch: echo hi
"#,
        )
        .unwrap();
        let home = dirs::home_dir().unwrap();
        assert_eq!(config.name, "Some Game");
        assert_eq!(config.exe_name(), "Game.exe");
        assert_eq!(
            config.locate.install_dir.as_deref(),
            Some(home.join("Games/some-game").as_path())
        );
        assert!(!config.d3dcompiler);
        assert!(config.packs.is_empty());
        assert_eq!(config.repos[0].name, "reshade-shaders");
        assert_eq!(config.repos[1].name, "sfx");
        assert_eq!(config.repos[1].branch.as_deref(), Some("master"));
        let ini: Vec<_> = config
            .reshade_ini
            .iter()
            .map(|s| format!("{}.{}={}", s.section, s.key, s.value))
            .collect();
        assert_eq!(
            ini,
            [
                "DEPTH.DepthCopyAtClearIndex=2",
                "GENERAL.PerformanceMode=1",
                "GENERAL.PreprocessorDefinitions=RESHADE_DEPTH_INPUT_IS_REVERSED=1",
            ]
        );
        assert_eq!(config.hooks.on_launch.as_deref(), Some("echo hi"));
    }

    #[test]
    fn refuses_mistakes() {
        let base = "name: G\nexe: g.exe\n";
        for (extra, why) in [
            ("locate: {}\n", "one of"),
            ("locate: {steam: 1, script: x}\n", "only one"),
            ("locate: {steam: 1}\ngposingwya: true\n", "gposingwya"),
            ("locate: {steam: 1}\nhooks: {on_start: x}\n", "on_start"),
            ("locate: {steam: 1}\nrepos: [gitlab.com/a/b]\n", "GitHub"),
            ("locate: {steam: 1}\nrepos: [a/b, c/b]\n", "two repos"),
        ] {
            let err = format!("{:#}", parse(&format!("{base}{extra}")).unwrap_err());
            assert!(err.contains(why), "{extra:?} gave {err:?}");
        }
        if platform::GAMES_RUN_IN_WINE {
            let err = format!(
                "{:#}",
                parse(&format!("{base}locate: {{install_dir: /g}}\n")).unwrap_err()
            );
            assert!(err.contains("no `prefix`"), "{err}");
        }
        let err = format!(
            "{:#}",
            parse(&format!("{base}locate: {{steam: 1}}\nshell: []\n")).unwrap_err()
        );
        assert!(err.contains("needs a program"), "{err}");
        let err = format!(
            "{:#}",
            parse(if cfg!(windows) {
                "name: G\nexe: 'C:/abs/g.exe'\nlocate: {steam: 1}\n"
            } else {
                "name: G\nexe: /abs/g.exe\nlocate: {steam: 1}\n"
            })
            .unwrap_err()
        );
        assert!(err.contains("inside the game's folder"), "{err}");
        let err = format!(
            "{:#}",
            parse("name: G\nexe: ../../elsewhere/g.exe\nlocate: {steam: 1}\n").unwrap_err()
        );
        assert!(err.contains("inside the game's folder"), "{err}");
    }

    #[test]
    fn game_files_list_their_packs() {
        let base = "name: G\nexe: g.exe\nlocate: {steam: 1}\n";
        let config = parse(&format!("{base}packs: [gposingway, extra]\n")).unwrap();
        assert_eq!(config.packs, ["gposingway", "extra"]);
        for (extra, why) in [
            ("skip_packs: [gposingway]\n", "`skip_packs` is gone"),
            ("packs: [a, a]\n", "twice"),
            ("packs: ['My Pack']\n", "isn't a pack name"),
        ] {
            let err = format!("{:#}", parse(&format!("{base}{extra}")).unwrap_err());
            assert!(err.contains(why), "{extra:?} gave {err}");
        }
        // A system's block can give that system its own list.
        let text = format!("{base}packs: [a]\nwindows:\n  packs: [b]\n");
        assert_eq!(parse_on(Os::Linux, &text).unwrap().packs, ["a"]);
        assert_eq!(parse_on(Os::Windows, &text).unwrap().packs, ["b"]);
    }

    #[test]
    fn upgrades_the_old_gposingway_switch() {
        let dir = std::env::temp_dir().join(format!("lzshade-test-upgrade-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ffxiv.yaml");
        let old = "name: FFXIV\nexe: game/ffxiv_dx11.exe\nlocate: {steam: 39210}\n\n\
                   # gposingway's shaders and presets, made for FFXIV's GPose.\n\
                   gposingway: true\n\n# Shader repos.\nrepos: []\n";
        let upgrade = upgrade_file("ffxiv", &path, old.to_owned(), None);
        assert!(upgrade.saved && upgrade.complete);
        let upgraded = upgrade.text;
        assert_eq!(
            upgraded,
            "name: FFXIV\nexe: game/ffxiv_dx11.exe\nlocate: {steam: 39210}\n\n\
             # gposingway's shaders and presets, made for FFXIV's GPose.\n\
             packs: [gposingway]\n\n# Shader repos.\nrepos: []\n"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), upgraded);
        assert_eq!(parse(&upgraded).unwrap().packs, ["gposingway"]);

        let off = upgrade_file("ffxiv", &path, old.replace("true", "false"), None).text;
        assert!(parse(&off).unwrap().packs.is_empty());
        assert!(off.contains("packs: []"), "{off}");
        let unchanged = "name: G\n".to_owned();
        let upgrade = upgrade_file("g", &path, unchanged.clone(), Some(&mut Some(Vec::new())));
        assert_eq!(upgrade.text, unchanged);
        assert!(
            !upgrade.saved && !upgrade.complete,
            "a file that doesn't read isn't counted as done"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn moving_to_pack_lists_never_breaks_a_file() {
        let dir =
            std::env::temp_dir().join(format!("lzshade-test-packs-key-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("g.yaml");
        let suits = crate::packs::Pack::parse(
            "suits",
            crate::packs::Origin::Bundled,
            "games: {exe: [g.exe]}\ncheck: x\nfolders: [f]\n",
        )
        .unwrap();
        let mut available = Some(vec![suits]);
        let base = "name: G\nexe: g.exe\nlocate: {steam: 1}\n";

        // An empty `packs:` (every pack commented out) is a list, and stays.
        for empty in [
            "packs:\n  # - suits\n",
            "packs: ~\n",
            "linux:\n  packs: []\n",
        ] {
            let text = format!("{base}{empty}repos: []\n");
            fs::write(&path, &text).unwrap();
            let upgrade = upgrade_file("g", &path, text.clone(), Some(&mut available));
            assert!(!upgrade.saved && upgrade.complete, "{empty:?}");
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
        }

        // A layout the text edit can't handle is left as it is, to be fixed
        // by hand, rather than saved broken.
        let odd = format!("{base}skip_packs: [\n  other\n]\nrepos: []\n");
        fs::write(&path, &odd).unwrap();
        let upgrade = upgrade_file("g", &path, odd.clone(), Some(&mut available));
        assert!(!upgrade.saved && !upgrade.complete);
        assert_eq!(fs::read_to_string(&path).unwrap(), odd);

        // Written through a symlink, which stays one.
        #[cfg(unix)]
        {
            let real = dir.join("real.yaml");
            let text = format!("{base}repos: []\n");
            fs::write(&real, &text).unwrap();
            let link = dir.join("link.yaml");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let upgrade = upgrade_file("g", &link, text, Some(&mut available));
            assert!(upgrade.saved);
            assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
            assert!(
                fs::read_to_string(&real)
                    .unwrap()
                    .contains("packs: [suits]")
            );
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn lists_the_packs_a_game_was_getting() {
        let pack = |name: &str, games: &str| {
            crate::packs::Pack::parse(
                name,
                crate::packs::Origin::Bundled,
                &format!("games: {games}\ncheck: x\nfolders: [f]\n"),
            )
            .unwrap()
        };
        let available = [
            pack("by-exe", "{exe: [G.EXE]}"),
            pack("by-steam", "{steam: [7]}"),
            pack("by-id", "{id: [mine]}"),
            pack("skipped", "{exe: [g.exe]}"),
            pack("elsewhere", "{exe: [other.exe]}"),
        ];

        // From when packs picked their own games: it gets what matched,
        // less what it skipped, in place of `skip_packs`.
        let old = "name: G\nexe: bin/g.exe\nlocate: {steam: 7}\nskip_packs: [skipped]\n\n\
                   # Shader repos.\nrepos: []\n";
        let listed = list_packs("mine", old, &available).unwrap();
        assert_eq!(
            listed,
            "name: G\nexe: bin/g.exe\nlocate: {steam: 7}\n\
             # Shader packs this game gets, by name.\n\
             packs: [by-exe, by-steam, by-id]\n\n\
             # Shader repos.\nrepos: []\n"
        );
        assert_eq!(
            parse_on(Os::CURRENT, &listed).unwrap().packs,
            ["by-exe", "by-steam", "by-id"]
        );

        // Without `skip_packs`, the list goes above `repos:` and its comment.
        let old = "name: G\nexe: g.exe\nlocate: {steam: 1}\n\n# Shader repos.\nrepos: []\n";
        let listed = list_packs("other", old, &available).unwrap();
        assert!(
            listed.contains("packs: [by-exe, skipped]\n\n# Shader repos.\nrepos: []\n"),
            "{listed}"
        );

        // FFXIV's old comment about `skip_packs` goes with it.
        let old = format!(
            "name: G\nexe: g.exe\nlocate: {{steam: 1}}\n\n{OLD_FFXIV_PACKS_COMMENT}repos: []\n"
        );
        let listed = list_packs("other", &old, &available).unwrap();
        assert!(!listed.contains("skip_packs"), "{listed}");

        // A file with a `packs` key anywhere, even an empty one, has a list.
        assert!(has_packs_key("name: G\nlinux:\n  packs: []\n"));
        assert!(has_packs_key("name: G\npacks:\n"));
        assert!(!has_packs_key("name: G\nrepos: []\n"));
    }

    #[test]
    fn makes_ids_from_names() {
        assert_eq!(
            id_from_name("Granblue Fantasy: Relink").as_deref(),
            Some("granblue-fantasy-relink")
        );
        assert_eq!(
            id_from_name("FINAL FANTASY XIV - A Realm Reborn").as_deref(),
            Some("final-fantasy-xiv-a-realm-reborn")
        );
        assert_eq!(
            id_from_name("  Nier:Automata™ ").as_deref(),
            Some("nier-automata")
        );
        // Cut to 32 characters, without a dash at the end.
        assert_eq!(
            id_from_name("The Elder Scrolls V: Skyrim Special Edition").as_deref(),
            Some("the-elder-scrolls-v-skyrim-speci")
        );
        assert_eq!(id_from_name("★★★"), None);
    }

    #[test]
    fn puts_a_place_into_one_systems_block() {
        let folder = Location::Folder {
            install_dir: "/games/FINAL FANTASY XIV".into(),
            prefix: Some("/games/pfx".into()),
        };
        let ffxiv = template("ffxiv").unwrap();
        let text = with_location(ffxiv, Os::Linux, &folder);
        let linux = parse_on(Os::Linux, &text).unwrap();
        assert_eq!(
            linux.locate.install_dir.as_deref(),
            Some(Path::new("/games/FINAL FANTASY XIV"))
        );
        assert_eq!(
            linux.locate.prefix.as_deref(),
            Some(Path::new("/games/pfx"))
        );
        assert_eq!(linux.locate.script, None);
        assert_eq!(linux.packs, ["gposingway"]);
        // The old locate's comment went with it; Windows keeps its script.
        assert!(!text.contains("XIVLauncher.Core keeps"), "{text}");
        let windows = parse_on(Os::Windows, &text).unwrap();
        assert!(
            windows
                .locate
                .script
                .unwrap()
                .contains("launcherConfigV3.json")
        );

        let steam = with_location(ffxiv, Os::Windows, &Location::Steam(39210));
        assert_eq!(
            parse_on(Os::Windows, &steam).unwrap().locate.steam,
            Some(39210)
        );
        assert!(parse_on(Os::Linux, &steam).unwrap().locate.script.is_some());

        // A file without the system's block, or with one but no locate.
        let plain = "name: G\nexe: g.exe\nlocate: {steam: 1}\n";
        let added = with_location(plain, Os::Linux, &folder);
        assert!(added.ends_with("\nlinux:\n  # Where the game is on this system (`lzshade game add --game-path`).\n  locate:\n    install_dir: \"/games/FINAL FANTASY XIV\"\n    prefix: \"/games/pfx\"\n"), "{added}");
        let blocked = format!("{plain}linux:\n  shell: [bash, -c]\n");
        let added = parse_on(Os::Linux, &with_location(&blocked, Os::Linux, &folder)).unwrap();
        assert_eq!(added.locate.steam, None);
        assert_eq!(added.shell.unwrap(), ["bash", "-c"]);
    }

    #[test]
    fn a_folders_file_says_where_on_this_system_only() {
        let folder = Location::Folder {
            install_dir: "/games/g".into(),
            prefix: Some("/games/pfx".into()),
        };
        let text = new_file("G", Path::new("bin/g.exe"), &folder, &[], &[], None, None);
        let here = parse_on(Os::CURRENT, &text).unwrap();
        assert_eq!(
            here.locate.install_dir.as_deref(),
            Some(Path::new("/games/g"))
        );
        let elsewhere = match Os::CURRENT {
            Os::Linux => Os::Windows,
            Os::Windows => Os::Linux,
        };
        let err = format!("{:#}", parse_on(elsewhere, &text).unwrap_err());
        assert!(err.contains("`locate` is missing"), "{err}");
    }

    #[test]
    fn finds_the_prefix_and_install_folder_around_a_game() {
        let root = std::env::temp_dir().join(format!("lzshade-test-place-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let prefix = root.join("pfx");
        let game = prefix.join("drive_c/Games/Some Game");
        fs::create_dir_all(game.join("game")).unwrap();
        fs::write(prefix.join("system.reg"), "").unwrap();
        fs::write(game.join("game/g.exe"), "").unwrap();

        assert_eq!(prefix_around(&game.join("game")), Some(prefix.clone()));
        assert_eq!(prefix_around(&root), None);

        let exe = Path::new("game/g.exe");
        assert_eq!(install_dir_for(&game, exe).unwrap(), game);
        assert_eq!(install_dir_for(&game.join("game"), exe).unwrap(), game);
        assert!(install_dir_for(&root, exe).is_err());
        // Folder names compare ignoring case, as Windows does.
        assert_eq!(
            install_dir_for(&game.join("game"), Path::new("GAME/g.exe")).is_ok(),
            game.join("GAME/g.exe").is_file()
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn steam_files_read_back() {
        let text = new_file(
            "Granblue Fantasy: Relink",
            Path::new("granblue_fantasy_relink.exe"),
            &Location::Steam(881020),
            &["some-pack".to_owned()],
            &standard_repos(),
            None,
            None,
        );
        let config = parse(&text).unwrap();
        assert_eq!(config.name, "Granblue Fantasy: Relink");
        assert_eq!(config.locate.steam, Some(881020));
        assert_eq!(config.packs, ["some-pack"]);
        assert_eq!(config.repos, standard_repos());
        assert!(text.contains("# hooks:"));
    }

    #[test]
    fn replaces_only_the_repos_list() {
        let text = "\
# top comment
name: G
repos:
  # a comment in the list
  - a/b
- c/d

# about hooks
hooks:
  on_launch: echo
";
        let out = replace_top_level(text, "repos", "repos:\n  - x/y\n");
        assert_eq!(
            out,
            "# top comment\nname: G\nrepos:\n  - x/y\n\n# about hooks\nhooks:\n  on_launch: echo\n"
        );
        let added = replace_top_level("name: G\n", "repos", "repos: []\n");
        assert_eq!(added, "name: G\n\nrepos: []\n");
    }

    #[test]
    fn repo_lists_round_trip() {
        let repos = vec![
            Repo::new("crosire/reshade-shaders", None, None).unwrap(),
            Repo::new("CeeJayDK/SweetFX", Some("sfx"), None).unwrap(),
            Repo::new("a/b", None, Some("dev")).unwrap(),
        ];
        let text = format!(
            "name: G\nexe: g.exe\nlocate: {{steam: 1}}\n{}",
            repos_yaml(&repos)
        );
        assert_eq!(parse(&text).unwrap().repos, repos);
    }

    #[test]
    fn quotes_only_when_needed() {
        assert_eq!(
            yaml_str("crosire/reshade-shaders"),
            "crosire/reshade-shaders"
        );
        assert_eq!(
            yaml_str("Granblue Fantasy: Relink"),
            "\"Granblue Fantasy: Relink\""
        );
        assert_eq!(yaml_str("yes"), "\"yes\"");
        assert_eq!(yaml_str("1.5"), "\"1.5\"");
        assert_eq!(yaml_str("#x"), "\"#x\"");
    }

    #[test]
    fn skips_helper_exes() {
        assert!(is_helper_exe("UnityCrashHandler64.exe"));
        assert!(is_helper_exe("CrashReportClient.exe"));
        assert!(is_helper_exe("unins000.exe"));
        assert!(!is_helper_exe("granblue_fantasy_relink.exe"));
        assert!(!is_helper_exe("ffxiv_dx11.exe"));
    }
}
