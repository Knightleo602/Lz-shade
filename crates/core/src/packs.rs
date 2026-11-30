//! Shader packs that publish releases as zips, like gposingway for FFXIV.
//!
//! Each pack has a file of its own, apart from the games: lzshade ships some
//! (`packs/` in its repository, built into the binary), and more can go in
//! `~/.config/lzshade/packs/<name>.yaml`, where a file with a built-in
//! pack's name replaces it. A pack file says which games it's for (by exe
//! name, Steam app id or game id), so every game it matches gets it however
//! the game was added; a game's file can turn one off with `skip_packs`.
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

use crate::game::GameInstall;
use crate::games::{GameConfig, is_valid_id};
use crate::report::Reporter;
use crate::{archive, download, fsutil, hooks, paths, platform};

/// Packs lzshade ships, by name. Their scripts are shell on Linux and
/// PowerShell on Windows, so each platform has its own.
#[cfg(not(windows))]
pub const BUNDLED: &[(&str, &str)] =
    &[("gposingway", include_str!("../../../packs/gposingway.yaml"))];
#[cfg(windows)]
pub const BUNDLED: &[(&str, &str)] = &[(
    "gposingway",
    include_str!("../../../packs/windows/gposingway.yaml"),
)];

/// One pack, as its file describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pack {
    /// How lzshade refers to it, and its cached zips' name: its file's name.
    pub name: String,
    /// Which games get it.
    pub games: GameMatch,
    /// The script that prints the latest release.
    pub check: String,
    /// Folders at the top of the zip that replace the game folder's.
    pub folders: Vec<String>,
    /// Files in the zip that only go in when the game folder has none.
    pub if_missing: Vec<String>,
    /// The program and arguments the check script runs with.
    pub shell: Vec<String>,
    pub origin: Origin,
}

/// Which games a pack is for: any game matching one of these.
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
        self.exe
            .iter()
            .any(|exe| exe.eq_ignore_ascii_case(game.exe_name()))
            || game
                .locate
                .steam
                .is_some_and(|app_id| self.steam.contains(&app_id))
            || self.id.contains(&game.id)
    }

    fn is_empty(&self) -> bool {
        self.exe.is_empty() && self.steam.is_empty() && self.id.is_empty()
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

/// A pack's file as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPack {
    games: GameMatch,
    check: String,
    #[serde(default)]
    folders: Vec<String>,
    #[serde(default)]
    if_missing: Vec<String>,
    shell: Option<Vec<String>>,
}

impl Pack {
    /// Reads a pack's file. `name` is its file's name.
    pub fn parse(name: &str, origin: Origin, text: &str) -> Result<Self> {
        let what = origin.describe(name);
        let raw: RawPack = serde_saphyr::from_str(text)
            .map_err(|err| anyhow::anyhow!("{err}"))
            .with_context(|| format!("reading {what}"))?;
        raw.checked(name, origin)
            .with_context(|| format!("in {what}"))
    }
}

impl RawPack {
    fn checked(self, name: &str, origin: Origin) -> Result<Pack> {
        if !is_valid_id(name) {
            bail!(
                "a pack's name (its file's name) should be lower-case letters, digits, '-' and '_', not {name:?}"
            );
        }
        if self.games.is_empty() {
            bail!("`games` needs an `exe`, `steam` or `id` to say which games get the pack");
        }
        if self.check.trim().is_empty() {
            bail!("`check` is empty");
        }
        if self.folders.is_empty() && self.if_missing.is_empty() {
            bail!("it needs `folders` or `if_missing`, to say what goes into the game folder");
        }
        for folder in &self.folders {
            let path = Path::new(folder);
            if !archive::is_plain_relative(path) || path.components().count() != 1 {
                bail!("folder {folder:?} should be one folder name at the top of the zip");
            }
        }
        for file in &self.if_missing {
            if !archive::is_plain_relative(Path::new(file)) {
                bail!("file {file:?} should be a path inside the zip");
            }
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
            None => platform::SHELL
                .iter()
                .map(|arg| (*arg).to_owned())
                .collect(),
        };
        Ok(Pack {
            name: name.to_owned(),
            games: self.games,
            check: self.check,
            folders: self.folders,
            if_missing: self.if_missing,
            shell,
            origin,
        })
    }
}

/// Every pack: the built-in ones, with the user's files added and
/// replacing built-in ones of the same name. A user's file that can't be
/// read is an error, since lzshade can't tell which games it was for.
pub fn all() -> Result<Vec<Pack>> {
    let mut packs = bundled();
    let dir = paths::packs_dir()?;
    let entries = match fs::read_dir(&dir) {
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
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        packs.push(Pack::parse(name, Origin::File(path.clone()), &text)?);
    }
    Ok(by_name(packs))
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

/// The packs `game` gets: every pack matching it, less the ones its file
/// skips.
pub fn for_game(game: &GameConfig) -> Result<Vec<Pack>> {
    Ok(matching(all()?, game))
}

fn matching(packs: Vec<Pack>, game: &GameConfig) -> Vec<Pack> {
    packs
        .into_iter()
        .filter(|pack| pack.games.matches(game) && !game.skip_packs.contains(&pack.name))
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
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        bail!("it printed url {url:?}, which isn't a web address");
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

    let prefix = format!("{}-", pack.name);
    for entry in fs::read_dir(&cache).with_context(|| format!("listing {}", cache.display()))? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.starts_with(&prefix) && name.ends_with(".zip") && path != zip {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(zip)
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
    fn gposingway_finds_ffxiv_however_it_was_added() {
        let from_template = game(crate::games::template("ffxiv").unwrap());
        let from_steam = game("name: FF\nexe: game/FFXIV_DX11.exe\nlocate: {steam: 39210}\n");
        let by_app_only = game("name: FF\nexe: game/other.exe\nlocate: {steam: 39210}\n");
        let by_hand =
            game("name: FF\nexe: game/ffxiv_dx11.exe\nlocate: {install_dir: /g, prefix: /p}\n");
        for config in [&from_template, &from_steam, &by_app_only, &by_hand] {
            let names: Vec<String> = matching(bundled(), config)
                .into_iter()
                .map(|p| p.name)
                .collect();
            assert_eq!(names, ["gposingway"], "{}", config.name);
        }
        let relink = game("name: Relink\nexe: relink.exe\nlocate: {steam: 881020}\n");
        assert!(matching(bundled(), &relink).is_empty());

        let skipping = game(
            "name: FF\nexe: game/ffxiv_dx11.exe\nlocate: {steam: 39210}\nskip_packs: [gposingway]\n",
        );
        assert!(matching(bundled(), &skipping).is_empty());
    }

    #[test]
    fn bundled_gposingway_reads() {
        let gposingway = &bundled()[0];
        assert_eq!(gposingway.name, "gposingway");
        assert_eq!(gposingway.origin, Origin::Bundled);
        assert_eq!(gposingway.folders, ["reshade-shaders", "reshade-presets"]);
        assert_eq!(gposingway.if_missing, ["ReShade.ini"]);
        assert_eq!(gposingway.shell, platform::SHELL);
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

        // Now only the game with that id gets it, not FFXIV by its exe.
        let named_game = game("name: G\nexe: g.exe\nlocate: {steam: 1}\n");
        assert_eq!(matching(packs.clone(), &named_game).len(), 1);
        let ffxiv = game("name: FF\nexe: game/ffxiv_dx11.exe\nlocate: {steam: 2}\n");
        let ffxiv = GameConfig {
            id: "ffxiv".into(),
            ..ffxiv
        };
        assert!(matching(packs, &ffxiv).is_empty());
    }

    #[test]
    fn refuses_bad_pack_files() {
        let ok = "games: {exe: [g.exe]}\ncheck: x\nfolders: [a]\n";
        assert!(Pack::parse("p", Origin::Bundled, ok).is_ok());
        for (name, text, why) in [
            ("My Pack", ok, "lower-case"),
            (
                "p",
                "games: {}\ncheck: x\nfolders: [a]\n",
                "`exe`, `steam` or `id`",
            ),
            ("p", "check: x\nfolders: [a]\n", "games"),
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
        ] {
            let err = format!(
                "{:#}",
                Pack::parse(name, Origin::Bundled, text).unwrap_err()
            );
            assert!(err.contains(why), "{text:?} gave {err}");
        }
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
            ("version=1\nurl=ftp://x/y.zip\n", "web address"),
            ("version=../../x\nurl=https://x/y.zip\n", "letters, digits"),
        ] {
            let err = format!("{:#}", parse_release(stdout).unwrap_err());
            assert!(err.contains(why), "{stdout:?} gave {err}");
        }
    }
}
