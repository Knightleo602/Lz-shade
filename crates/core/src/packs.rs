//! Shader packs that publish releases as zips, like gposingway for FFXIV.
//!
//! Each pack has a file of its own, apart from the games: lzshade ships some
//! (`packs/` in its repository, built into the binary), and more can go in
//! lzshade's packs folder (`~/.config/lzshade/packs/` on Linux) as
//! `<name>.yaml`, where a file with a built-in pack's name replaces it. A
//! game gets the packs its file lists in `packs:`. A pack file can say which
//! games it suits (by exe name, Steam app id or game id), which only
//! suggests it: `lzshade game add` lists it for a game that matches.
//!
//! lzshade knows nothing about any one pack. A pack file has a `check`
//! script that prints the latest release as `version=<v>` and `url=<zip>`
//! (and any `remove=<path>` lines for files in the zip that shouldn't go
//! in), the folders from the zip that go into the game folder (replacing
//! what was there), and files that only go in when the game has none, like a
//! ReShade.ini to start from. lzshade does the rest: downloads each version
//! once into its cache, installs it through a staging folder with a backup,
//! and at game start leaves a download it doesn't have yet to the
//! background.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::backups::{self, Backup};
use crate::game::GameInstall;
use crate::games::{GameConfig, is_valid_id, overlay, required};
use crate::platform::Os;
use crate::report::Reporter;
use crate::reshade::SearchPaths;
use crate::{archive, download, fsutil, hooks, paths};

/// Packs lzshade ships, by name. Each works on Linux and Windows, with a
/// block of settings for each.
pub const BUNDLED: &[(&str, &str)] =
    &[("gposingway", include_str!("../../../packs/gposingway.yaml"))];

/// One pack, as its file describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pack {
    /// How lzshade refers to it, and its cached zips' name: its file's name.
    pub name: String,
    /// Which games it suits, so `lzshade game add` can suggest it.
    pub games: GameMatch,
    /// The script that prints the latest release.
    pub check: String,
    /// Folders at the top of the zip that replace the game folder's.
    pub folders: Vec<String>,
    /// Files in the zip that only go in when the game folder has none.
    pub if_missing: Vec<String>,
    /// The folders that hold the user's own edits (like presets), kept
    /// whole in a backup when replaced. From the others only files the new
    /// release doesn't have are kept.
    pub backup: Vec<String>,
    /// Where ReShade should look for the pack's effects and textures.
    pub search_paths: SearchPaths,
    /// The program and arguments the check script runs with.
    pub shell: Vec<String>,
    pub origin: Origin,
}

/// Which games a pack suits: any game matching one of these. Only a
/// suggestion; a game gets the packs its file lists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameMatch {
    /// Exe file names, ignoring case, like `ffxiv_dx11.exe`.
    #[serde(default)]
    pub exe: Vec<String>,
    /// Steam app ids, for games found through Steam.
    #[serde(default)]
    pub steam: Vec<u32>,
    /// Game ids, for tying a pack to one game.
    #[serde(default)]
    pub id: Vec<String>,
}

impl GameMatch {
    pub fn matches(&self, game: &GameConfig) -> bool {
        self.matches_parts(&game.id, game.exe_name(), game.locate.steam)
    }

    /// [`matches`](Self::matches) for a game known by its id, exe name and
    /// Steam app id.
    pub(crate) fn matches_parts(&self, id: &str, exe_name: &str, steam: Option<u32>) -> bool {
        self.exe
            .iter()
            .any(|exe| exe.eq_ignore_ascii_case(exe_name))
            || steam.is_some_and(|app_id| self.steam.contains(&app_id))
            || self.id.iter().any(|wanted| wanted == id)
    }
}

/// Where a pack's file is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Origin {
    /// Built into lzshade.
    Bundled,
    /// One of the user's own.
    File(PathBuf),
}

impl Origin {
    /// Names it in messages.
    pub fn describe(&self, name: &str) -> String {
        match self {
            Origin::Bundled => format!("lzshade's built-in {name} pack"),
            Origin::File(path) => path.display().to_string(),
        }
    }
}

/// A pack's file as written: settings for every system, then optional
/// `linux:` and `windows:` blocks with the same keys, whose settings win on
/// that system.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPack {
    games: Option<RawGameMatch>,
    check: Option<String>,
    folders: Option<Vec<String>>,
    if_missing: Option<Vec<String>>,
    backup: Option<Vec<String>>,
    search_paths: Option<RawSearchPaths>,
    shell: Option<Vec<String>>,
    linux: Option<Box<RawPack>>,
    windows: Option<Box<RawPack>>,
}

/// `games:` as written, so a system's block can replace one list of it.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGameMatch {
    exe: Option<Vec<String>>,
    steam: Option<Vec<u32>>,
    id: Option<Vec<String>>,
}

/// `search_paths:` as written, so a system's block can replace one list of it.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSearchPaths {
    effects: Option<Vec<String>>,
    textures: Option<Vec<String>>,
}

impl Pack {
    /// Reads a pack's file for the system lzshade runs on. `name` is its
    /// file's name.
    pub fn parse(name: &str, origin: Origin, text: &str) -> Result<Self> {
        Self::parse_for(Os::CURRENT, name, origin, text)
    }

    /// Reads a pack's file as it reads on `os`: its settings with that
    /// system's block laid over them.
    pub fn parse_for(os: Os, name: &str, origin: Origin, text: &str) -> Result<Self> {
        let what = origin.describe(name);
        let raw: RawPack = serde_saphyr::from_str(text)
            .map_err(|err| anyhow::anyhow!("{err}"))
            .with_context(|| format!("reading {what}"))?;
        raw.for_os(os)
            .and_then(|raw| raw.checked(name, origin, os))
            .with_context(|| format!("in {what}"))
    }
}

impl RawPack {
    /// The settings for `os`: its block, if the file has one, laid over the
    /// rest. A value the block sets replaces this one; `games` and
    /// `search_paths` are merged list by list instead.
    fn for_os(mut self, os: Os) -> Result<RawPack> {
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
        let Some(over) = (match os {
            Os::Linux => linux,
            Os::Windows => windows,
        }) else {
            return Ok(self);
        };
        Ok(RawPack {
            games: overlay(self.games, over.games, |base, over| RawGameMatch {
                exe: over.exe.or(base.exe),
                steam: over.steam.or(base.steam),
                id: over.id.or(base.id),
            }),
            check: over.check.or(self.check),
            folders: over.folders.or(self.folders),
            if_missing: over.if_missing.or(self.if_missing),
            backup: over.backup.or(self.backup),
            search_paths: overlay(self.search_paths, over.search_paths, |base, over| {
                RawSearchPaths {
                    effects: over.effects.or(base.effects),
                    textures: over.textures.or(base.textures),
                }
            }),
            shell: over.shell.or(self.shell),
            linux: None,
            windows: None,
        })
    }

    fn checked(self, name: &str, origin: Origin, os: Os) -> Result<Pack> {
        let games = self.games.unwrap_or_default();
        let games = GameMatch {
            exe: games.exe.unwrap_or_default(),
            steam: games.steam.unwrap_or_default(),
            id: games.id.unwrap_or_default(),
        };
        let check = required(self.check, "check", os)?;
        let folders = self.folders.unwrap_or_default();
        let if_missing = self.if_missing.unwrap_or_default();
        let search_paths = self.search_paths.unwrap_or_default();
        let search_paths = SearchPaths {
            effects: search_paths.effects.unwrap_or_default(),
            textures: search_paths.textures.unwrap_or_default(),
        };
        if !is_valid_id(name) {
            bail!(
                "a pack's name (its file's name) should be lower-case letters, digits, '-' and '_', not {name:?}"
            );
        }
        if check.trim().is_empty() {
            bail!("`check` is empty");
        }
        if folders.is_empty() && if_missing.is_empty() {
            bail!("it needs `folders` or `if_missing`, to say what goes into the game folder");
        }
        for folder in &folders {
            let path = Path::new(folder);
            if !archive::is_plain_relative(path) || path.components().count() != 1 {
                bail!("folder {folder:?} should be one folder name at the top of the zip");
            }
        }
        for file in &if_missing {
            if !archive::is_plain_relative(Path::new(file)) {
                bail!("file {file:?} should be a path inside the zip");
            }
        }
        // Without a list, every folder is kept whole, the safe choice.
        let backup = self.backup.unwrap_or_else(|| folders.clone());
        if let Some(folder) = backup.iter().find(|folder| !folders.contains(folder)) {
            bail!("`backup` lists {folder:?}, which isn't one of its `folders`");
        }
        let shell = match self.shell {
            Some(shell)
                if shell
                    .first()
                    .is_none_or(|program| program.trim().is_empty()) =>
            {
                bail!("`shell` needs a program, like [bash, -c]")
            }
            Some(shell) => shell,
            None => os
                .default_shell()
                .iter()
                .map(|arg| (*arg).to_owned())
                .collect(),
        };
        Ok(Pack {
            name: name.to_owned(),
            games,
            check,
            folders,
            if_missing,
            backup,
            search_paths,
            shell,
            origin,
        })
    }
}

/// Packs, and those that couldn't be used.
#[derive(Debug, Clone, Default)]
pub struct Loaded {
    pub packs: Vec<Pack>,
    /// Packs that couldn't be used, by name, with why: a file that can't be
    /// read, or (for a game) a name no pack has.
    pub broken: BTreeMap<String, String>,
}

/// Every pack: the built-in ones, with the user's files added and
/// replacing built-in ones of the same name. A user's file that can't be
/// read only goes into [`Loaded::broken`], so it only affects the games that
/// list it. If it has a built-in pack's name, that pack is left out too,
/// rather than quietly standing in for the user's version.
pub fn all() -> Result<Loaded> {
    load(&paths::packs_dir()?)
}

/// [`all`], with the user's pack files in `dir`.
fn load(dir: &Path) -> Result<Loaded> {
    let mut packs = bundled();
    let mut broken = BTreeMap::new();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries.flatten().collect::<Vec<_>>(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(err) => return Err(err).with_context(|| format!("reading {}", dir.display())),
    };
    for entry in entries {
        let path = entry.path();
        let is_yaml = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| matches!(ext, "yaml" | "yml"));
        let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if !is_yaml || !path.is_file() {
            continue;
        }
        let parsed = fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))
            .and_then(|text| Pack::parse(name, Origin::File(path.clone()), &text));
        match parsed {
            Ok(pack) => packs.push(pack),
            Err(err) => {
                broken.insert(name.to_owned(), format!("{err:#}"));
            }
        }
    }
    packs.retain(|pack| !broken.contains_key(&pack.name));
    Ok(Loaded {
        packs: by_name(packs),
        broken,
    })
}

/// The packs built into lzshade.
fn bundled() -> Vec<Pack> {
    BUNDLED
        .iter()
        .map(|(name, text)| {
            Pack::parse(name, Origin::Bundled, text).expect("lzshade's built-in packs read")
        })
        .collect()
}

/// One pack per name, a later one replacing an earlier one, sorted by name.
fn by_name(packs: Vec<Pack>) -> Vec<Pack> {
    let mut named = BTreeMap::new();
    for pack in packs {
        named.insert(pack.name.clone(), pack);
    }
    named.into_values().collect()
}

/// The packs `game` gets: the ones its file lists, in its order. A listed
/// pack that can't be used goes into [`Loaded::broken`] instead.
pub fn for_game(game: &GameConfig) -> Result<Loaded> {
    Ok(listed(all()?, &game.packs))
}

fn listed(all: Loaded, names: &[String]) -> Loaded {
    let mut packs = Vec::new();
    let mut broken = BTreeMap::new();
    for name in names {
        if let Some(pack) = all.packs.iter().find(|pack| pack.name == *name) {
            packs.push(pack.clone());
        } else if let Some(err) = all.broken.get(name) {
            broken.insert(name.clone(), err.clone());
        } else {
            let known: Vec<&str> = all.packs.iter().map(|pack| pack.name.as_str()).collect();
            broken.insert(
                name.clone(),
                format!(
                    "there's no pack called {name} (lzshade has {})",
                    known.join(", ")
                ),
            );
        }
    }
    Loaded { packs, broken }
}

/// The packs that suit `game`, by name: the ones `lzshade game add` lists
/// in a new game's file.
pub fn suggested(game: &GameConfig) -> Result<Vec<String>> {
    Ok(suggested_from(
        &all()?.packs,
        &game.id,
        game.exe_name(),
        game.locate.steam,
    ))
}

/// [`suggested`] among `packs`, for a game known by its id, exe name and
/// Steam app id.
pub(crate) fn suggested_from(
    packs: &[Pack],
    id: &str,
    exe_name: &str,
    steam: Option<u32>,
) -> Vec<String> {
    packs
        .iter()
        .filter(|pack| pack.games.matches_parts(id, exe_name, steam))
        .map(|pack| pack.name.clone())
        .collect()
}

/// A release a pack's check script printed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub url: String,
    /// Paths inside the pack's folders to leave out, such as files the
    /// pack has retired but still ships.
    pub remove: Vec<PathBuf>,
}

/// Runs the pack's check script for the latest release.
pub fn latest(pack: &Pack, install: &GameInstall) -> Result<Release> {
    let what = pack.origin.describe(&pack.name);
    let output = hooks::run_check(install, &pack.name, &pack.check, &pack.shell, &what)?;
    parse_release(&String::from_utf8_lossy(&output.stdout))
        .with_context(|| format!("{}'s check script in {what}", pack.name))
}

/// The `version=`, `url=` and `remove=` lines a check script printed.
/// Other lines are ignored, and a later version or url wins. A `remove`
/// path may use `\` (as Windows and JSON files write them) or `/`, and one
/// that could reach outside the game folder is dropped.
fn parse_release(stdout: &str) -> Result<Release> {
    let mut version = None;
    let mut url = None;
    let mut remove = Vec::new();
    for line in stdout.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "version" if !value.is_empty() => version = Some(value.to_owned()),
            "url" if !value.is_empty() => url = Some(value.to_owned()),
            "remove" => {
                let path = PathBuf::from(value.replace('\\', "/"));
                if archive::is_plain_relative(&path) {
                    remove.push(path);
                }
            }
            _ => {}
        }
    }
    let (Some(version), Some(url)) = (version, url) else {
        bail!("it should print version=<version> and url=<zip url> lines");
    };
    // The version names the cached zip.
    if !version
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
    {
        bail!("it printed version {version:?}; use letters, digits and . - _ +");
    }
    // Pack zips carry no checksum, so HTTPS is what keeps them from being
    // swapped on the way.
    if !url.starts_with("https://") {
        bail!("it printed url {url:?}; it should be an https:// address");
    }
    Ok(Release {
        version,
        url,
        remove,
    })
}

/// Where a release's zip is cached.
fn zip_path(pack: &Pack, release: &Release) -> Result<PathBuf> {
    Ok(paths::cache_dir()?.join(format!("{}-{}.zip", pack.name, release.version)))
}

/// Whether [`fetch`] would find the release without downloading.
pub fn is_cached(pack: &Pack, release: &Release) -> bool {
    zip_path(pack, release).is_ok_and(|zip| zip.is_file() && archive::open(&zip).is_ok())
}

/// The release's zip, from lzshade's cache or downloaded. Older versions'
/// zips are deleted once the new one is in.
pub fn fetch(pack: &Pack, release: &Release, reporter: &dyn Reporter) -> Result<PathBuf> {
    let zip = zip_path(pack, release)?;
    if is_cached(pack, release) {
        return Ok(zip);
    }
    let cache = paths::cache_dir()?;
    fs::create_dir_all(&cache).with_context(|| format!("creating {}", cache.display()))?;
    reporter.step(&format!("Downloading {} {}", pack.name, release.version));
    download::download_file(&release.url, &zip, reporter)?;
    archive::open(&zip)
        .with_context(|| format!("{} {}'s download isn't a zip", pack.name, release.version))?;

    let others = known_names();
    for entry in fs::read_dir(&cache).with_context(|| format!("listing {}", cache.display()))? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if path != zip && is_zip_of(name, &pack.name, &others) {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(zip)
}

/// Every pack name lzshade knows: the built-in ones and the user's files,
/// readable or not.
fn known_names() -> Vec<String> {
    let mut names: Vec<String> = BUNDLED.iter().map(|(name, _)| (*name).to_owned()).collect();
    if let Ok(entries) = paths::packs_dir().and_then(|dir| Ok(fs::read_dir(dir)?)) {
        names.extend(entries.flatten().filter_map(|entry| {
            let path = entry.path();
            let is_yaml = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| matches!(ext, "yaml" | "yml"));
            is_yaml.then(|| path.file_stem()?.to_str().map(str::to_owned))?
        }));
    }
    names
}

/// Whether `file` in the cache is a zip of the pack called `pack`,
/// `<pack>-<version>.zip`, rather than of another pack whose name starts the
/// same way (`foo-hd-1.0.zip` belongs to `foo-hd`, not `foo`).
fn is_zip_of(file: &str, pack: &str, others: &[String]) -> bool {
    let is_named = |name: &str| {
        file.strip_prefix(name)
            .and_then(|rest| rest.strip_prefix('-'))
            .and_then(|rest| rest.strip_suffix(".zip"))
            .is_some_and(|version| !version.is_empty())
    };
    is_named(pack)
        && !others
            .iter()
            .any(|other| other.len() > pack.len() && is_named(other))
}

/// Extracts the pack's folders from its zip into `dest` (a staging folder),
/// leaving out the release's `remove` paths. Returns how many files went in.
pub fn extract(
    pack: &Pack,
    release: &Release,
    zip: &Path,
    dest: &Path,
    reporter: &dyn Reporter,
) -> Result<usize> {
    reporter.step(&format!("Extracting {}", pack.name));
    let in_folders = |path: &Path| pack.folders.iter().any(|folder| path.starts_with(folder));
    let written = archive::extract(
        zip,
        dest,
        |inner| in_folders(inner).then(|| inner.to_path_buf()),
        reporter,
    )?;
    let mut removed = 0;
    for path in release.remove.iter().filter(|path| in_folders(path)) {
        let target = dest.join(path);
        if target.symlink_metadata().is_ok() {
            removed += fsutil::count_files(&target);
            fsutil::remove_path(&target)?;
        }
    }
    Ok(written.saturating_sub(removed))
}

/// Puts the pack's folders from `staging` into the game folder. The ones
/// in its `backup` list go into `backup` whole first. From the others only
/// files the new release doesn't have (the user's own, or ones the pack has
/// retired) go into `backup`; the rest is left in `staging`, to be deleted
/// with it, since the release has it all.
pub fn swap_in(pack: &Pack, staging: &Path, game_dir: &Path, backup: &mut Backup) -> Result<()> {
    for folder in &pack.folders {
        let old = game_dir.join(folder);
        let new = staging.join(folder);
        let is_folder = old.symlink_metadata().is_ok_and(|meta| meta.is_dir());
        if pack.backup.contains(folder) || (!is_folder && old.symlink_metadata().is_ok()) {
            backup.take_whole(&[folder])?;
        } else if is_folder {
            for file in backups::files_under(&old) {
                if new.join(&file).symlink_metadata().is_err() {
                    backup.take_file(&Path::new(folder).join(&file))?;
                }
            }
            fs::rename(&old, staging.join(format!("replaced-{folder}")))
                .with_context(|| format!("moving the old {folder} out of the way"))?;
        }
        if new.symlink_metadata().is_ok() {
            fs::rename(&new, &old)
                .with_context(|| format!("moving the new {folder} into {}", game_dir.display()))?;
        }
    }
    Ok(())
}

/// Whether all the pack's folders are in the game folder.
pub fn folders_present(pack: &Pack, game_dir: &Path) -> bool {
    pack.folders
        .iter()
        .all(|folder| game_dir.join(folder).is_dir())
}

/// The pack's `if_missing` files the game folder doesn't have.
pub fn missing_files(pack: &Pack, game_dir: &Path) -> Vec<String> {
    pack.if_missing
        .iter()
        .filter(|file| game_dir.join(file).symlink_metadata().is_err())
        .cloned()
        .collect()
}

/// Copies `files` from the zip into the game folder, skipping any that
/// have appeared since. Returns the ones written.
pub fn put_if_missing(zip: &Path, game_dir: &Path, files: &[String]) -> Result<Vec<String>> {
    let mut written = Vec::new();
    for file in files {
        let target = game_dir.join(file);
        if target.symlink_metadata().is_ok() {
            continue;
        }
        let bytes = archive::read_entry(zip, file)?;
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        fsutil::write_atomic(&target, &bytes)?;
        written.push(file.clone());
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(text: &str) -> GameConfig {
        GameConfig::parse("game", Path::new("game.yaml"), text).unwrap()
    }

    fn user_pack(name: &str, text: &str) -> Pack {
        Pack::parse(name, Origin::File(format!("{name}.yaml").into()), text).unwrap()
    }

    #[test]
    fn gposingway_is_suggested_for_ffxiv_however_it_was_added() {
        let from_template = game(crate::games::template("ffxiv").unwrap());
        let from_steam = game("name: FF\nexe: game/FFXIV_DX11.exe\nlocate: {steam: 39210}\n");
        let by_app_only = game("name: FF\nexe: game/other.exe\nlocate: {steam: 39210}\n");
        let by_hand =
            game("name: FF\nexe: game/ffxiv_dx11.exe\nlocate: {install_dir: /g, prefix: /p}\n");
        let suggested = |config: &GameConfig| {
            suggested_from(
                &bundled(),
                &config.id,
                config.exe_name(),
                config.locate.steam,
            )
        };
        for config in [&from_template, &from_steam, &by_app_only, &by_hand] {
            assert_eq!(suggested(config), ["gposingway"], "{}", config.name);
        }
        let relink = game("name: Relink\nexe: relink.exe\nlocate: {steam: 881020}\n");
        assert!(suggested(&relink).is_empty());
    }

    #[test]
    fn a_game_gets_the_packs_it_lists() {
        let mut available = Loaded {
            packs: bundled(),
            ..Loaded::default()
        };
        available
            .broken
            .insert("broken".into(), "reading broken.yaml: bad".into());

        // Exactly the listed packs, in order; a broken file or a name no
        // pack has is reported instead.
        let listed_packs = listed(
            available.clone(),
            &["gposingway".into(), "broken".into(), "missing".into()],
        );
        let names: Vec<&str> = listed_packs.packs.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["gposingway"]);
        assert_eq!(listed_packs.broken["broken"], "reading broken.yaml: bad");
        assert!(
            listed_packs.broken["missing"].contains("no pack called missing"),
            "{:?}",
            listed_packs.broken
        );
        // An empty list gets no packs at all.
        assert!(listed(available, &[]).packs.is_empty());
    }

    /// Runs the built-in gposingway pack's real `check` script against a
    /// saved copy of the file it reads, with the download replaced by a
    /// stand-in that serves the copy, so it needs no network.
    #[test]
    fn gposingways_check_script_reads_a_release() {
        let dir = std::env::temp_dir().join(format!("lzshade-test-check-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let definitions = dir.join("gposingway-definitions.json");
        fs::write(
            &definitions,
            include_str!("../testdata/gposingway-definitions.json"),
        )
        .unwrap();
        let requested = dir.join("requested");
        let pack = bundled()
            .into_iter()
            .find(|pack| pack.name == "gposingway")
            .unwrap();

        let mut command = mocked_check(&pack, &dir);
        command
            .env("LZSHADE_TEST_DEFINITIONS", &definitions)
            .env("LZSHADE_TEST_REQUESTED", &requested)
            // Anything that reached for the network anyway would fail
            // rather than pass.
            .env("https_proxy", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("http_proxy", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .stdin(std::process::Stdio::null());
        let output = command.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let release = parse_release(&stdout).unwrap_or_else(|err| panic!("{err:#}\n{stdout}"));
        assert_eq!(release.version, "9.9.9");
        assert_eq!(release.url, "https://example.com/gposingway-test.zip");
        // Only the retired files, not the optional extras listed after them.
        assert_eq!(
            release.remove,
            [
                PathBuf::from("reshade-shaders/Shaders/Retired.fx"),
                PathBuf::from("reshade-shaders/Shaders/Old/Gone.fx"),
                PathBuf::from("reshade-presets/Dropped"),
            ]
        );
        let url = fs::read_to_string(&requested).unwrap();
        assert!(
            url.trim().starts_with("https://") && url.contains("gposingway-definitions.json"),
            "the script asked for {url:?}"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The pack's check script with `curl` replaced by one that records the
    /// URL it was given and prints the saved copy instead.
    #[cfg(unix)]
    fn mocked_check(pack: &Pack, dir: &Path) -> std::process::Command {
        use std::os::unix::fs::PermissionsExt;

        let bin = dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let curl = bin.join("curl");
        fs::write(
            &curl,
            "#!/bin/sh\n\
             for arg; do url=$arg; done\n\
             printf '%s' \"$url\" > \"$LZSHADE_TEST_REQUESTED\"\n\
             cat \"$LZSHADE_TEST_DEFINITIONS\"\n",
        )
        .unwrap();
        fs::set_permissions(&curl, fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path =
            std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap();

        let (program, args) = pack.shell.split_first().unwrap();
        let mut command = std::process::Command::new(program);
        command.args(args).arg(&pack.check).env("PATH", path);
        command
    }

    /// The pack's check script with `Invoke-WebRequest` replaced by one that
    /// records the URL it was given and returns the saved copy instead.
    /// PowerShell runs a function ahead of a cmdlet of the same name.
    #[cfg(windows)]
    fn mocked_check(pack: &Pack, _dir: &Path) -> std::process::Command {
        const MOCK: &str = "\
function Invoke-WebRequest {
  param([switch]$UseBasicParsing, [int]$TimeoutSec, [Parameter(Position = 0)][string]$Uri)
  Set-Content -LiteralPath $env:LZSHADE_TEST_REQUESTED -Value $Uri -NoNewline
  [pscustomobject]@{
    RawContentStream = [IO.MemoryStream]::new([IO.File]::ReadAllBytes($env:LZSHADE_TEST_DEFINITIONS))
  }
}
";
        let (program, args) = pack.shell.split_first().unwrap();
        let mut command = std::process::Command::new(program);
        command.args(args).arg(format!("{MOCK}{}", pack.check));
        command
    }

    #[test]
    fn a_systems_block_overrides_only_what_it_sets() {
        let text = "\
games: {exe: [g.exe], steam: [1]}
check: echo shared
folders: [shaders]
search_paths: {effects: ['.\\shaders\\**'], textures: ['.\\tex\\**']}
windows:
  check: Write-Output windows
  games: {steam: [2]}
  search_paths: {textures: []}
";
        let linux = Pack::parse_for(Os::Linux, "p", Origin::Bundled, text).unwrap();
        assert_eq!(linux.check, "echo shared");
        assert_eq!(linux.games.steam, [1]);
        assert_eq!(linux.shell, ["sh", "-c"]);

        let windows = Pack::parse_for(Os::Windows, "p", Origin::Bundled, text).unwrap();
        assert_eq!(windows.check, "Write-Output windows");
        // `games` and `search_paths` merge list by list.
        assert_eq!(windows.games.exe, ["g.exe"]);
        assert_eq!(windows.games.steam, [2]);
        assert_eq!(windows.search_paths.effects, [r".\shaders\**"]);
        assert!(windows.search_paths.textures.is_empty());
        assert_eq!(windows.shell[0], "powershell.exe");

        let err = format!(
            "{:#}",
            Pack::parse_for(
                Os::Linux,
                "p",
                Origin::Bundled,
                "games: {exe: [g.exe]}\nfolders: [a]\nwindows: {check: x}\n"
            )
            .unwrap_err()
        );
        assert!(err.contains("`check` is missing"), "{err}");
        let err = format!(
            "{:#}",
            Pack::parse(
                "p",
                Origin::Bundled,
                "games: {exe: [g.exe]}\ncheck: x\nfolders: [a]\nlinux: {chek: y}\n"
            )
            .unwrap_err()
        );
        assert!(err.contains("chek"), "{err}");
    }

    #[test]
    fn built_in_packs_read_on_every_system() {
        for os in Os::ALL {
            for (name, text) in BUNDLED {
                let pack = Pack::parse_for(os, name, Origin::Bundled, text)
                    .unwrap_or_else(|err| panic!("{name} on {}: {err:#}", os.key()));
                assert!(!pack.check.trim().is_empty());
                assert_eq!(pack.shell, os.default_shell());
            }
        }
        let gposingway =
            |os| Pack::parse_for(os, "gposingway", Origin::Bundled, BUNDLED[0].1).unwrap();
        assert!(gposingway(Os::Linux).check.contains("curl"));
        assert!(gposingway(Os::Windows).check.contains("Invoke-WebRequest"));
    }

    #[test]
    fn bundled_gposingway_reads() {
        let gposingway = &bundled()[0];
        assert_eq!(gposingway.name, "gposingway");
        assert_eq!(gposingway.origin, Origin::Bundled);
        assert_eq!(gposingway.folders, ["reshade-shaders", "reshade-presets"]);
        assert_eq!(gposingway.if_missing, ["ReShade.ini"]);
        assert_eq!(gposingway.shell, crate::platform::SHELL);
    }

    #[test]
    fn a_users_pack_replaces_the_built_in_one_and_matches_by_id() {
        let mine = user_pack(
            "gposingway",
            "games: {id: [game]}\ncheck: echo\nfolders: [shaders]\nshell: [bash, -c]\n",
        );
        let extra = user_pack(
            "extra",
            "games: {exe: [relink.exe]}\ncheck: echo\nfolders: [x]\n",
        );
        let mut packs = bundled();
        packs.push(mine.clone());
        packs.push(extra);
        let packs = by_name(packs);
        assert_eq!(packs.len(), 2);
        let gposingway = packs.iter().find(|p| p.name == "gposingway").unwrap();
        assert_eq!(gposingway, &mine);
        assert_eq!(gposingway.shell, ["bash", "-c"]);

        // Now it's suggested for the game with that id, not FFXIV by its exe.
        let named_game = game("name: G\nexe: g.exe\nlocate: {steam: 1}\n");
        assert_eq!(
            suggested_from(&packs, &named_game.id, "g.exe", Some(1)),
            ["gposingway"]
        );
        assert!(suggested_from(&packs, "ffxiv", "ffxiv_dx11.exe", Some(2)).is_empty());
    }

    #[test]
    fn backs_up_only_what_cant_be_downloaded_again() {
        let dir = std::env::temp_dir().join(format!("lzshade-test-swap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let game_dir = dir.join("game");
        let staging = dir.join("game").join(fsutil::STAGING_DIR);
        for (path, text) in [
            ("reshade-shaders/Shaders/Bloom.fx", "old bloom"),
            ("reshade-shaders/Shaders/Mine.fx", "my own shader"),
            ("reshade-presets/Look.ini", "my edits"),
        ] {
            fs::create_dir_all(game_dir.join(path).parent().unwrap()).unwrap();
            fs::write(game_dir.join(path), text).unwrap();
        }
        for path in [
            "reshade-shaders/Shaders/Bloom.fx",
            "reshade-presets/Look.ini",
        ] {
            fs::create_dir_all(staging.join(path).parent().unwrap()).unwrap();
            fs::write(staging.join(path), "new").unwrap();
        }
        let pack = Pack::parse(
            "p",
            Origin::Bundled,
            "games: {exe: [g.exe]}\ncheck: x\nfolders: [reshade-shaders, reshade-presets]\nbackup: [reshade-presets]\n",
        )
        .unwrap();

        let mut backup = Backup::new(&game_dir, "update");
        swap_in(&pack, &staging, &game_dir, &mut backup).unwrap();
        let saved = backup.finish().unwrap().unwrap();

        assert_eq!(
            fs::read_to_string(game_dir.join("reshade-shaders/Shaders/Bloom.fx")).unwrap(),
            "new"
        );
        assert!(!game_dir.join("reshade-shaders/Shaders/Mine.fx").exists());
        assert_eq!(
            fs::read_to_string(saved.join("reshade-presets/Look.ini")).unwrap(),
            "my edits"
        );
        assert_eq!(
            fs::read_to_string(saved.join("reshade-shaders/Shaders/Mine.fx")).unwrap(),
            "my own shader"
        );
        assert!(
            !saved.join("reshade-shaders/Shaders/Bloom.fx").exists(),
            "the release has it"
        );

        // Restoring puts the presets back and merges the user's shader in.
        crate::backups::restore(&game_dir, None).unwrap();
        assert_eq!(
            fs::read_to_string(game_dir.join("reshade-presets/Look.ini")).unwrap(),
            "my edits"
        );
        assert!(game_dir.join("reshade-shaders/Shaders/Mine.fx").is_file());
        assert!(game_dir.join("reshade-shaders/Shaders/Bloom.fx").is_file());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_broken_pack_file_is_reported_not_fatal() {
        let dir = std::env::temp_dir().join(format!("lzshade-test-packs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("gposingway.yaml"),
            "games: {exe: [x.exe]}\ncheck: x\n",
        )
        .unwrap();
        fs::write(
            dir.join("other.yaml"),
            "games: {exe: [x.exe]}\ncheck: x\nfolders: [a]\n",
        )
        .unwrap();
        fs::write(dir.join("notes.txt"), "not a pack").unwrap();

        let loaded = load(&dir).unwrap();
        let names: Vec<&str> = loaded.packs.iter().map(|p| p.name.as_str()).collect();
        // The broken override doesn't fall back to the built-in pack.
        assert_eq!(names, ["other"]);
        assert_eq!(loaded.broken.len(), 1);
        assert!(
            loaded.broken["gposingway"].contains("gposingway.yaml"),
            "{:?}",
            loaded.broken
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_bad_pack_files() {
        let ok = "games: {exe: [g.exe]}\ncheck: x\nfolders: [a]\n";
        assert!(Pack::parse("p", Origin::Bundled, ok).is_ok());
        // `games` only suggests the pack, so a pack can do without it.
        assert!(Pack::parse("p", Origin::Bundled, "check: x\nfolders: [a]\n").is_ok());
        for (name, text, why) in [
            ("My Pack", ok, "lower-case"),
            (
                "p",
                "games: {exe: [g.exe]}\nfolders: [a]\n",
                "`check` is missing",
            ),
            (
                "p",
                "games: {exe: [g.exe]}\ncheck: ''\nfolders: [a]\n",
                "`check` is empty",
            ),
            ("p", "games: {exe: [g.exe]}\ncheck: x\n", "needs `folders`"),
            (
                "p",
                "games: {exe: [g.exe]}\ncheck: x\nfolders: [a/b]\n",
                "one folder name",
            ),
            (
                "p",
                "games: {exe: [g.exe]}\ncheck: x\nif_missing: [../x]\n",
                "inside the zip",
            ),
            (
                "p",
                "games: {exe: [g.exe]}\ncheck: x\nfolders: [a]\nshell: []\n",
                "needs a program",
            ),
            (
                "p",
                "games: {exe: [g.exe], name: [x]}\ncheck: x\nfolders: [a]\n",
                "name",
            ),
            (
                "p",
                "games: {exe: [g.exe]}\ncheck: x\nfolders: [a]\nversion: 1\n",
                "version",
            ),
            (
                "p",
                "games: {exe: [g.exe]}\ncheck: x\nfolders: [a]\nbackup: [b]\n",
                "isn't one of its `folders`",
            ),
        ] {
            let err = format!(
                "{:#}",
                Pack::parse(name, Origin::Bundled, text).unwrap_err()
            );
            assert!(err.contains(why), "{text:?} gave {err}");
        }
    }

    #[test]
    fn tells_apart_packs_with_similar_names() {
        let others = ["foo".to_owned(), "foo-hd".to_owned()];
        assert!(is_zip_of("foo-1.0.zip", "foo", &others));
        assert!(!is_zip_of("foo-hd-1.0.zip", "foo", &others));
        assert!(is_zip_of("foo-hd-1.0.zip", "foo-hd", &others));
        assert!(!is_zip_of("foo-.zip", "foo", &others));
        assert!(!is_zip_of("foobar-1.0.zip", "foo", &others));
        assert!(!is_zip_of("ReShade64-6.8.0-Addon.dll", "foo", &others));
    }

    #[test]
    fn reads_what_check_scripts_print() {
        let release = parse_release(
            "fetching...\nversion=8.3.1\nurl = https://example.com/gposingway.zip\n\
             remove=reshade-shaders\\\\Shaders\\\\old.fx\nremove=presets/Gone\nremove=../escape\n",
        )
        .unwrap();
        assert_eq!(release.version, "8.3.1");
        assert_eq!(release.url, "https://example.com/gposingway.zip");
        assert_eq!(
            release.remove,
            [
                PathBuf::from("reshade-shaders/Shaders/old.fx"),
                PathBuf::from("presets/Gone")
            ]
        );

        for (stdout, why) in [
            ("version=1\n", "should print"),
            ("version=1\nurl=ftp://x/y.zip\n", "https://"),
            ("version=1\nurl=http://x/y.zip\n", "https://"),
            ("version=../../x\nurl=https://x/y.zip\n", "letters, digits"),
        ] {
            let err = format!("{:#}", parse_release(stdout).unwrap_err());
            assert!(err.contains(why), "{stdout:?} gave {err}");
        }
    }
}
