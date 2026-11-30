//! Finding a game's install and the Wine prefix it runs in, as its file in
//! the games folder says.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::games::{GameConfig, Games, Hooks, IniSetting};
use crate::repos::Repo;
use crate::state::State;
use crate::{fsutil, hooks, steam};

/// Where the paths of an install came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    /// Steam's library files, with Proton's prefix.
    Steam,
    /// The game file's `locate` script.
    Script,
    /// Paths written in the game's file.
    Config,
    /// `--game-path` and `--prefix`.
    Manual,
}

/// A game's install and its Wine prefix, with what its file asks for.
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
    pub prefix: PathBuf,
    /// The game's file in the games folder.
    pub config_file: PathBuf,
    /// Whether the native d3dcompiler_47.dll goes into the prefix.
    pub d3dcompiler: bool,
    /// Whether the gposingway pack goes in.
    pub gposingway: bool,
    /// Extra shader repositories, in the file's order.
    pub repos: Vec<Repo>,
    #[serde(skip)]
    pub reshade_ini: Vec<IniSetting>,
    #[serde(skip)]
    pub hooks: Hooks,
}

impl GameInstall {
    pub fn game_dir(&self) -> PathBuf {
        self.game_dir.clone()
    }

    pub fn exe(&self) -> PathBuf {
        self.game_dir.join(&self.exe_name)
    }

    pub fn system32(&self) -> PathBuf {
        self.prefix.join("drive_c/windows/system32")
    }

    /// Whether the game is running.
    pub fn is_running(&self) -> bool {
        is_running(&self.exe_name)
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
            "lzshade isn't looking after any games yet; add one with `lzshade game add ffxiv` \
             or `lzshade game add <id> --steam <app>`"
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

    let (source, game_dir, prefix) = match (given_dir, &overrides.prefix) {
        (Some(game_dir), Some(prefix)) => (Source::Manual, game_dir, prefix.clone()),
        (given_dir, given_prefix) => {
            let found = locate(config)?;
            let game_dir = given_dir.unwrap_or_else(|| config.game_dir_in(&found.install_dir));
            let prefix = given_prefix
                .clone()
                .or_else(|| config.locate.prefix.clone())
                .or(found.prefix)
                .with_context(|| {
                    format!(
                        "the locate script in {} didn't print a prefix=<path> line",
                        config.file.display()
                    )
                })?;
            (found.source, game_dir, prefix)
        }
    };

    Ok(GameInstall {
        id: config.id.clone(),
        name: config.name.clone(),
        source,
        game_dir,
        exe_name: config.exe_name().to_owned(),
        prefix,
        config_file: config.file.clone(),
        d3dcompiler: config.d3dcompiler,
        gposingway: config.gposingway,
        repos: config.repos.clone(),
        reshade_ini: config.reshade_ini.clone(),
        hooks: config.hooks.clone(),
    })
}

/// What a game file's `locate` found.
struct Located {
    source: Source,
    install_dir: PathBuf,
    prefix: Option<PathBuf>,
}

fn locate(config: &GameConfig) -> Result<Located> {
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
            prefix: Some(game.prefix()),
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
    let output = hooks::run_locate(script, &config.file)?;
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

/// Linux keeps the first 15 bytes of a process's name in `/proc/<pid>/comm`.
const COMM_LEN: usize = 15;

/// Whether a process running `exe_name` exists.
///
/// Wine names each process after its exe and makes `argv[0]` the Windows
/// path, so the game shows up under its exe's name in either. Only those two
/// are checked: a shell or editor that merely mentions the name in its
/// arguments doesn't count.
pub fn is_running(exe_name: &str) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        if !name
            .to_str()
            .is_some_and(|pid| pid.bytes().all(|b| b.is_ascii_digit()))
        {
            return false;
        }
        let comm = fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
        let cmdline = fs::read(entry.path().join("cmdline")).unwrap_or_default();
        is_game_process(exe_name, &comm, &cmdline)
    })
}

/// Checks a process's `/proc/<pid>/comm` and `/proc/<pid>/cmdline`.
fn is_game_process(exe_name: &str, comm: &str, cmdline: &[u8]) -> bool {
    if exe_name.is_empty() {
        return false;
    }
    let comm = comm.trim_end();
    let short = &exe_name.as_bytes()[..exe_name.len().min(COMM_LEN)];
    if !comm.is_empty() && comm.as_bytes().eq_ignore_ascii_case(short) {
        return true;
    }
    let argv0 = cmdline.split(|&b| b == 0).next().unwrap_or_default();
    let file_name = argv0
        .rsplit(|&b| b == b'\\' || b == b'/')
        .next()
        .unwrap_or_default();
    file_name.eq_ignore_ascii_case(exe_name.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> GameConfig {
        GameConfig::parse("test", Path::new("/config/test.yaml"), text).unwrap()
    }

    #[test]
    fn spots_the_game_process() {
        let exe = "ffxiv_dx11.exe";
        // How Wine presents the game.
        assert!(is_game_process(exe, "ffxiv_dx11.exe\n", b""));
        assert!(is_game_process(
            exe,
            "",
            b"C:\\Program Files\\FFXIV\\game\\ffxiv_dx11.exe\0DEV.TestSID=x\0"
        ));
        assert!(is_game_process(
            exe,
            "",
            b"/mnt/games/game/FFXIV_DX11.EXE\0"
        ));
        // Things that only mention it.
        assert!(!is_game_process(
            exe,
            "zsh\n",
            b"/usr/bin/zsh\0-c\0touch game/ffxiv_dx11.exe\0"
        ));
        assert!(!is_game_process(
            exe,
            "start.exe\n",
            b"start.exe\0/exec\0ffxiv_dx11.exe\0"
        ));
        assert!(!is_game_process(exe, "", b""));
    }

    #[test]
    fn matches_long_names_cut_short_in_comm() {
        let relink = "granblue_fantasy_relink.exe";
        assert!(is_game_process(relink, "granblue_fantas\n", b""));
        assert!(is_game_process(
            relink,
            "",
            b"Z:\\mnt\\games\\Granblue Fantasy Relink\\granblue_fantasy_relink.exe\0"
        ));
        assert!(!is_game_process(relink, "granblue\n", b""));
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
    fn locates_with_a_script() {
        let game = config(
            "name: G\nexe: bin/g.exe\nlocate:\n  script: |\n    echo install_dir=/games/g\n    echo prefix=/pfx\n",
        );
        let install = detect_game(&game, &Overrides::default()).unwrap();
        assert_eq!(install.source, Source::Script);
        assert_eq!(install.game_dir, Path::new("/games/g/bin"));
        assert_eq!(install.prefix, Path::new("/pfx"));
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
        assert_eq!(install.prefix, Path::new("/other-pfx"));
        assert_eq!(
            install.system32(),
            Path::new("/other-pfx/drive_c/windows/system32")
        );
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
