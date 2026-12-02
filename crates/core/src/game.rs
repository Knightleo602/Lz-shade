//! Finding a game's install, and on Linux the Wine prefix it runs in, as
//! its file in the games folder says.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::games::{GameConfig, Games, Hooks, IniSetting};
use crate::packs::{self, Pack};
use crate::renderer::{Bitness, GraphicsApi, Renderer};
use crate::repos::Repo;
use crate::state::State;
use crate::{fsutil, hooks, platform, steam, wine};

/// Where the paths of an install came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// Steam's library files (with Proton's prefix, on Linux).
    Steam,
    /// The game file's `locate` script.
    Script,
    /// Paths written in the game's file.
    Config,
    /// `--game-path` and `--prefix`.
    Manual,
}

/// A game's install and Wine prefix, with what its file asks for.
#[derive(Debug, Clone, Serialize)]
pub struct GameInstall {
    /// The id the command line uses, such as `ffxiv`.
    pub id: String,
    pub name: String,
    pub source: Source,
    /// The folder holding the game's exe. ReShade, its ini, shaders and
    /// presets all go here.
    pub game_dir: PathBuf,
    pub exe_name: String,
    /// The graphics API and bitness the game's file sets, if it does. See
    /// [`GameInstall::renderer`].
    #[serde(skip)]
    pub api: Option<GraphicsApi>,
    #[serde(skip)]
    pub bits: Option<Bitness>,
    /// The Wine prefix the game runs in. Always there on Linux, and never
    /// on Windows, where games run as they are.
    pub prefix: Option<PathBuf>,
    /// The game's file in the games folder.
    pub config_file: PathBuf,
    /// Whether the game's file wants the native d3dcompiler_47.dll in the
    /// prefix. See [`GameInstall::manages_d3dcompiler`].
    pub d3dcompiler: bool,
    /// The shader packs the game's file lists, in its order.
    pub packs: Vec<Pack>,
    /// Why listed packs are missing from `packs`: a pack file that couldn't
    /// be read, or a name no pack has.
    pub pack_errors: Vec<String>,
    /// Extra shader repositories, in the file's order.
    pub repos: Vec<Repo>,
    #[serde(skip)]
    pub reshade_ini: Vec<IniSetting>,
    #[serde(skip)]
    pub hooks: Hooks,
    /// The program and arguments the game's scripts run with.
    #[serde(skip)]
    pub shell: Vec<String>,
}

impl GameInstall {
    pub fn game_dir(&self) -> PathBuf {
        self.game_dir.clone()
    }

    pub fn exe(&self) -> PathBuf {
        self.game_dir.join(&self.exe_name)
    }

    /// The prefix's system32, when the game runs in one.
    pub fn system32(&self) -> Option<PathBuf> {
        self.prefix
            .as_ref()
            .map(|prefix| prefix.join("drive_c/windows/system32"))
    }

    /// Whether lzshade looks after d3dcompiler_47 for this game, which uses
    /// `api`: its file asks for it, there's a Wine prefix to put it in
    /// (Windows ships its own), and ReShade compiles shaders with it for
    /// that API.
    pub fn manages_d3dcompiler(&self, api: GraphicsApi) -> bool {
        self.d3dcompiler && self.prefix.is_some() && api.needs_d3dcompiler()
    }

    /// The game's graphics API and bitness: what its file sets, then what
    /// lzshade installed into this game folder before (`state` is the
    /// game's record), then what its exe reads as.
    pub fn renderer(&self, state: &State) -> Result<Renderer> {
        let installed_here = state
            .game_dir
            .as_deref()
            .is_some_and(|dir| fsutil::same_path(dir, &self.game_dir));
        let installed = state.installed_renderer().filter(|_| installed_here);
        Renderer::resolve(self.api, self.bits, installed, &self.exe())
    }

    /// The `WINEDLLOVERRIDES` entry the game needs for Wine to load
    /// ReShade's `dll` from the game folder; `None` when it needs none, or
    /// there's no Wine. See [`wine::reshade_override`].
    pub fn wine_override(&self, dll: &str) -> Option<String> {
        let prefix = self.prefix.as_deref()?;
        // A Steam game on Linux runs under Proton.
        let proton = self.source == Source::Steam || wine::is_proton_prefix(prefix);
        wine::reshade_override(prefix, &self.exe_name, dll, proton)
    }

    /// Whether the game is running.
    pub fn is_running(&self) -> bool {
        platform::is_running(&self.exe_name)
    }

    /// What to do when the prefix doesn't exist yet.
    pub fn prefix_hint(&self) -> String {
        match self.source {
            Source::Steam => "start the game once from Steam so Proton creates its prefix".into(),
            Source::Script => format!(
                "start the game once so its prefix exists, or check the locate script in {}",
                self.config_file.display()
            ),
            Source::Config => format!("check `locate: prefix` in {}", self.config_file.display()),
            Source::Manual => "check the --prefix path".into(),
        }
    }
}

/// Which game, and paths given by the user, which win over anything found.
#[derive(Debug, Default, Clone)]
pub struct Overrides {
    /// The game's id. Without one, a `game_path` lzshade has installed into
    /// picks the game, and otherwise the only game there is.
    pub game: Option<String>,
    pub game_path: Option<PathBuf>,
    pub prefix: Option<PathBuf>,
}

/// The id of the game the overrides point at.
pub fn selected_id(games: &Games, overrides: &Overrides) -> Result<String> {
    if let Some(id) = &overrides.game {
        return Ok(id.clone());
    }
    if let Some(path) = &overrides.game_path
        && let Some(id) = game_for_dir(games, path)?
    {
        return Ok(id);
    }
    match games.ids().as_slice() {
        [id] => Ok((*id).to_owned()),
        [] => bail!(
            "lzshade isn't looking after any games yet; add one with `lzshade game add \
             --game-path <folder>` or `lzshade game add --steam <app>`"
        ),
        ids => bail!(
            "lzshade looks after several games ({}); pick one with --game <id>, or set LZSHADE_GAME",
            ids.join(", ")
        ),
    }
}

/// Finds the selected game's install, applying any overrides.
///
/// This doesn't check that the game folder exists, because it can live on a
/// drive that isn't mounted right now.
pub fn detect(overrides: &Overrides) -> Result<GameInstall> {
    let games = Games::load()?;
    let id = selected_id(&games, overrides)?;
    detect_game(games.get(&id)?, overrides)
}

/// Finds one game's install, applying any overrides.
pub fn detect_game(config: &GameConfig, overrides: &Overrides) -> Result<GameInstall> {
    let given_dir = overrides
        .game_path
        .as_deref()
        .map(|path| normalize_game_dir(path, config));

    let shell = config.shell.clone().unwrap_or_else(|| {
        platform::SHELL
            .iter()
            .map(|arg| (*arg).to_owned())
            .collect()
    });

    let (source, game_dir, prefix) = match (given_dir, &overrides.prefix) {
        (Some(game_dir), Some(prefix)) => (Source::Manual, game_dir, Some(prefix.clone())),
        // Without Wine there's no prefix to find, so the folder is enough.
        (Some(game_dir), None) if !platform::GAMES_RUN_IN_WINE => (Source::Manual, game_dir, None),
        (given_dir, given_prefix) => {
            let found = locate(config, &shell)?;
            let game_dir = given_dir.unwrap_or_else(|| config.game_dir_in(&found.install_dir));
            let prefix = given_prefix
                .clone()
                .or_else(|| config.locate.prefix.clone())
                .or(found.prefix);
            if platform::GAMES_RUN_IN_WINE && prefix.is_none() {
                bail!(
                    "the locate script in {} didn't print a prefix=<path> line",
                    config.file.display()
                );
            }
            (found.source, game_dir, prefix)
        }
    };
    // Games on Windows don't run in a Wine prefix, whatever was given.
    let prefix = prefix.filter(|_| platform::GAMES_RUN_IN_WINE);

    let packs::Loaded { packs, broken } = packs::for_game(config)?;
    let pack_errors = broken.into_values().collect();

    Ok(GameInstall {
        id: config.id.clone(),
        name: config.name.clone(),
        source,
        game_dir,
        exe_name: config.exe_name().to_owned(),
        api: config.api,
        bits: config.bits,
        prefix,
        config_file: config.file.clone(),
        d3dcompiler: config.d3dcompiler,
        packs,
        pack_errors,
        repos: config.repos.clone(),
        reshade_ini: config.reshade_ini.clone(),
        hooks: config.hooks.clone(),
        shell,
    })
}

/// What a game file's `locate` found.
struct Located {
    source: Source,
    install_dir: PathBuf,
    prefix: Option<PathBuf>,
}

fn locate(config: &GameConfig, shell: &[String]) -> Result<Located> {
    let locate = &config.locate;
    if let Some(app_id) = locate.steam {
        let Some(game) = steam::find(app_id) else {
            bail!(
                "Steam doesn't list {} (app {app_id}) as installed; pass --game-path and --prefix",
                config.name
            );
        };
        return Ok(Located {
            source: Source::Steam,
            prefix: game.prefix(),
            install_dir: game.install_dir,
        });
    }
    if let Some(install_dir) = &locate.install_dir {
        return Ok(Located {
            source: Source::Config,
            install_dir: install_dir.clone(),
            prefix: None,
        });
    }
    let script = locate
        .script
        .as_deref()
        .context("the game's file has no way to locate it")?;
    let output = hooks::run_locate(script, shell, &config.file)?;
    let (install_dir, prefix) = parse_located(&String::from_utf8_lossy(&output.stdout));
    let install_dir = install_dir.with_context(|| {
        format!(
            "the locate script in {} didn't print an install_dir=<path> line",
            config.file.display()
        )
    })?;
    Ok(Located {
        source: Source::Script,
        install_dir,
        prefix,
    })
}

/// The `install_dir=` and `prefix=` lines a locate script printed. Other
/// lines are ignored, and a later line wins.
fn parse_located(stdout: &str) -> (Option<PathBuf>, Option<PathBuf>) {
    let mut install_dir = None;
    let mut prefix = None;
    for line in stdout.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "install_dir" => install_dir = Some(PathBuf::from(value)),
            "prefix" => prefix = Some(PathBuf::from(value)),
            _ => {}
        }
    }
    (install_dir, prefix)
}

/// Accepts either the folder holding the exe or the game's install folder.
fn normalize_game_dir(path: &Path, config: &GameConfig) -> PathBuf {
    if path.join(config.exe_name()).is_file() {
        path.to_path_buf()
    } else {
        config.game_dir_in(path)
    }
}

/// The game lzshade installed into `path`, if any. The add-on only knows
/// the folder it's in, so this is how its update finds its game.
fn game_for_dir(games: &Games, path: &Path) -> Result<Option<String>> {
    let records = State::all()?;
    Ok(games
        .games
        .values()
        .find(|config| {
            records
                .get(&config.id)
                .and_then(|state| state.game_dir.as_deref())
                .is_some_and(|dir| {
                    fsutil::same_path(dir, path)
                        || fsutil::same_path(dir, &normalize_game_dir(path, config))
                })
        })
        .map(|config| config.id.clone()))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn config(text: &str) -> GameConfig {
        GameConfig::parse("test", Path::new("/config/test.yaml"), text).unwrap()
    }

    #[test]
    fn reads_what_locate_scripts_print() {
        let (dir, prefix) = parse_located(
            "checking...\ninstall_dir=/games/FINAL FANTASY XIV Online\nprefix = /pfx \nnoise=1\n",
        );
        assert_eq!(
            dir.as_deref(),
            Some(Path::new("/games/FINAL FANTASY XIV Online"))
        );
        assert_eq!(prefix.as_deref(), Some(Path::new("/pfx")));
        assert_eq!(parse_located("install_dir=\n"), (None, None));
    }

    #[test]
    #[cfg(unix)]
    fn locates_with_a_script() {
        let game = config(
            "name: G\nexe: bin/g.exe\nlocate:\n  script: |\n    echo install_dir=/games/g\n    echo prefix=/pfx\n",
        );
        let install = detect_game(&game, &Overrides::default()).unwrap();
        assert_eq!(install.source, Source::Script);
        assert_eq!(install.game_dir, Path::new("/games/g/bin"));
        assert_eq!(install.prefix.as_deref(), Some(Path::new("/pfx")));
        assert_eq!(install.exe(), Path::new("/games/g/bin/g.exe"));

        let failing = config("name: G\nexe: g.exe\nlocate:\n  script: echo nope >&2; exit 3\n");
        let err = format!(
            "{:#}",
            detect_game(&failing, &Overrides::default()).unwrap_err()
        );
        assert!(err.contains("nope"), "{err}");
    }

    #[test]
    fn paths_in_the_file_and_overrides() {
        let game =
            config("name: G\nexe: g.exe\nlocate:\n  install_dir: /games/g\n  prefix: /pfx\n");
        let install = detect_game(&game, &Overrides::default()).unwrap();
        assert_eq!(install.source, Source::Config);
        assert_eq!(install.game_dir, Path::new("/games/g"));

        let overrides = Overrides {
            game: None,
            game_path: Some("/elsewhere".into()),
            prefix: Some("/other-pfx".into()),
        };
        let install = detect_game(&game, &overrides).unwrap();
        assert_eq!(install.source, Source::Manual);
        assert_eq!(install.game_dir, Path::new("/elsewhere"));
        if platform::GAMES_RUN_IN_WINE {
            assert_eq!(install.prefix.as_deref(), Some(Path::new("/other-pfx")));
            assert_eq!(
                install.system32().as_deref(),
                Some(Path::new("/other-pfx/drive_c/windows/system32"))
            );
        } else {
            // Games on Windows don't run in a prefix, whatever was given.
            assert_eq!(install.prefix, None);
        }
    }

    #[test]
    fn game_paths_can_be_either_folder() {
        let game = config("name: G\nexe: game/g.exe\nlocate: {steam: 1}\n");
        let root =
            std::env::temp_dir().join(format!("lzshade-test-gamedir-{}", std::process::id()));
        let dir = root.join("game");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("g.exe"), "").unwrap();
        assert_eq!(normalize_game_dir(&root, &game), dir);
        assert_eq!(normalize_game_dir(&dir, &game), dir);
        fs::remove_dir_all(&root).unwrap();
    }
}
