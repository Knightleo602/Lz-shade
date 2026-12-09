//! Finding a game's install, and on Linux the Wine prefix it runs in, as
//! its file in the games folder says.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::games::{GameConfig, Games, Hooks, IniSetting, LocateStep};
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
            let needs_prefix = platform::GAMES_RUN_IN_WINE && given_prefix.is_none();
            let found = locate(config, &shell, needs_prefix)?;
            let game_dir = given_dir.unwrap_or_else(|| config.game_dir_in(&found.install_dir));
            let prefix = given_prefix.clone().or(found.prefix);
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

fn locate(config: &GameConfig, shell: &[String], needs_prefix: bool) -> Result<Located> {
    if let [step] = config.locate.steps.as_slice() {
        return locate_step(config, step, shell, needs_prefix, true);
    }
    let mut fallback: Option<Located> = None;
    let mut errors: Vec<String> = Vec::new();
    for step in &config.locate.steps {
        match locate_step(config, step, shell, needs_prefix, false) {
            Ok(found) => {
                let exe = config
                    .game_dir_in(&found.install_dir)
                    .join(config.exe_name());
                if exe.is_file() {
                    return Ok(found);
                }
                if fallback.is_none() {
                    fallback = Some(found);
                }
            }
            Err(err) => errors.push(format!("{err:#}")),
        }
    }
    if let Some(found) = fallback {
        return Ok(found);
    }
    let hint = if platform::GAMES_RUN_IN_WINE {
        "pass --game-path and --prefix, or set `locate: install_dir` and `prefix` in the file"
    } else {
        "pass --game-path, or set `locate: install_dir` in the file"
    };
    let tried = errors
        .into_iter()
        .map(|err| format!("  - {err}"))
        .collect::<Vec<_>>()
        .join("\n");
    bail!(
        "couldn't locate {} using {}:\n{tried}\n{hint}",
        config.name,
        config.file.display()
    )
}

fn locate_step(
    config: &GameConfig,
    step: &LocateStep,
    shell: &[String],
    needs_prefix: bool,
    single: bool,
) -> Result<Located> {
    let mut found = if let Some(app_id) = step.steam {
        let Some(game) = steam::find(app_id) else {
            if single {
                let hint = if platform::GAMES_RUN_IN_WINE {
                    "pass --game-path and --prefix"
                } else {
                    "pass --game-path"
                };
                bail!(
                    "Steam doesn't list {} (app {app_id}) as installed; {hint}",
                    config.name
                );
            }
            bail!(
                "Steam doesn't list {} (app {app_id}) as installed",
                config.name
            );
        };
        Located {
            source: Source::Steam,
            prefix: game.prefix(),
            install_dir: game.install_dir,
        }
    } else if let Some(install_dir) = &step.install_dir {
        Located {
            source: Source::Config,
            install_dir: install_dir.clone(),
            prefix: None,
        }
    } else {
        let script = step
            .script
            .as_deref()
            .context("the game's file has no way to locate it")?;
        let output = hooks::run_locate(script, shell, &config.file, single)?;
        let (install_dir, prefix) = parse_located(&String::from_utf8_lossy(&output.stdout));
        let install_dir = install_dir.with_context(|| {
            format!(
                "the locate script in {} didn't print an install_dir=<path> line",
                config.file.display()
            )
        })?;
        Located {
            source: Source::Script,
            install_dir,
            prefix,
        }
    };
    if let Some(prefix) = &step.prefix {
        found.prefix = Some(prefix.clone());
    }
    if needs_prefix && found.prefix.is_none() {
        bail!(
            "the locate script in {} didn't print a prefix=<path> line",
            config.file.display()
        );
    }
    Ok(found)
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

    #[test]
    fn tries_locate_steps_in_order_and_prefers_an_existing_exe() {
        let root = std::env::temp_dir().join(format!("lzshade-test-locate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let second = root.join("second");
        fs::create_dir_all(second.join("game")).unwrap();
        fs::write(second.join("game/g.exe"), "").unwrap();

        // First step returns a stale path (exe missing), so the later step with
        // an existing exe wins.
        let stale = root.join("stale");
        let yaml = format!(
            "name: G\nexe: game/g.exe\nlocate:\n  - install_dir: {}\n    prefix: /pfx-stale\n  - install_dir: {}\n    prefix: /pfx2\n",
            crate::games::yaml_str(&stale.to_string_lossy()),
            crate::games::yaml_str(&second.to_string_lossy()),
        );
        let install = detect_game(&config(&yaml), &Overrides::default()).unwrap();
        assert_eq!(install.source, Source::Config);
        assert_eq!(install.game_dir, second.join("game"));
        if platform::GAMES_RUN_IN_WINE {
            assert_eq!(install.prefix.as_deref(), Some(Path::new("/pfx2")));
        } else {
            assert_eq!(install.prefix, None);
        }

        // When no step has an existing exe (unmounted drive), the first found wins.
        let other_missing = root.join("other-missing");
        let yaml = format!(
            "name: G\nexe: game/g.exe\nlocate:\n  - install_dir: {}\n    prefix: /pfx-unmounted\n  - install_dir: {}\n    prefix: /pfx-other\n",
            crate::games::yaml_str(&stale.to_string_lossy()),
            crate::games::yaml_str(&other_missing.to_string_lossy()),
        );
        let install = detect_game(&config(&yaml), &Overrides::default()).unwrap();
        assert_eq!(install.game_dir, stale.join("game"));
        if platform::GAMES_RUN_IN_WINE {
            assert_eq!(install.prefix.as_deref(), Some(Path::new("/pfx-unmounted")));
        }

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn multi_step_scripts_handle_failures_and_prefix_requirements() {
        let root =
            std::env::temp_dir().join(format!("lzshade-test-locate-unix-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let second = root.join("second");
        fs::create_dir_all(second.join("game")).unwrap();
        fs::write(second.join("game/g.exe"), "").unwrap();

        // First step fails, second step finds the game.
        let yaml = format!(
            "name: G\nexe: game/g.exe\nlocate:\n  - script: echo no-xl >&2; exit 1\n  - install_dir: {}\n    prefix: /pfx2\n",
            second.display()
        );
        let install = detect_game(&config(&yaml), &Overrides::default()).unwrap();
        assert_eq!(install.source, Source::Config);
        assert_eq!(install.game_dir, second.join("game"));
        assert_eq!(install.prefix.as_deref(), Some(Path::new("/pfx2")));

        // A script that omits `prefix=` fails when Linux needs one and falls
        // through to the next step; supplying `--prefix` or step `prefix:` lets
        // it succeed.
        let missing_pfx = config(&format!(
            "name: G\nexe: game/g.exe\nlocate:\n  - script: echo install_dir={}\n  - install_dir: {}\n    prefix: /pfx2\n",
            second.display(),
            second.display()
        ));
        let install = detect_game(&missing_pfx, &Overrides::default()).unwrap();
        assert_eq!(install.source, Source::Config);
        assert_eq!(install.prefix.as_deref(), Some(Path::new("/pfx2")));

        let with_cli_prefix = detect_game(
            &missing_pfx,
            &Overrides {
                prefix: Some("/cli-pfx".into()),
                ..Overrides::default()
            },
        )
        .unwrap();
        assert_eq!(with_cli_prefix.source, Source::Script);
        assert_eq!(
            with_cli_prefix.prefix.as_deref(),
            Some(Path::new("/cli-pfx"))
        );

        let with_step_prefix = config(&format!(
            "name: G\nexe: game/g.exe\nlocate:\n  - script: echo install_dir={}\n    prefix: /step-pfx\n  - install_dir: {}\n    prefix: /pfx2\n",
            second.display(),
            second.display()
        ));
        let install = detect_game(&with_step_prefix, &Overrides::default()).unwrap();
        assert_eq!(install.source, Source::Script);
        assert_eq!(install.prefix.as_deref(), Some(Path::new("/step-pfx")));

        // When every step fails, all reasons appear in the error.
        let failing = config(
            "name: G\nexe: g.exe\nlocate:\n  - script: echo first-miss >&2; exit 1\n  - script: echo second-miss >&2; exit 1\n",
        );
        let err = format!(
            "{:#}",
            detect_game(&failing, &Overrides::default()).unwrap_err()
        );
        assert!(err.contains("first-miss"), "{err}");
        assert!(err.contains("second-miss"), "{err}");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn ffxiv_linux_locate_scripts_find_xlcore_and_standalone_installs() {
        use std::process::Command;

        let ffxiv = GameConfig::parse_for(
            platform::Os::Linux,
            "ffxiv",
            Path::new("ffxiv.yaml"),
            crate::games::template("ffxiv").unwrap(),
        )
        .unwrap();
        let xl_script = ffxiv.locate.steps[0].script.as_deref().unwrap();
        let standalone_script = ffxiv.locate.steps[3].script.as_deref().unwrap();

        let run = |script: &str, home: &Path, wineprefix: Option<&str>| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script])
                .env("HOME", home)
                .env_remove("WINEPREFIX");
            if let Some(pfx) = wineprefix {
                cmd.env("WINEPREFIX", pfx);
            }
            let out = cmd.output().unwrap();
            (
                out.status.success(),
                parse_located(&String::from_utf8_lossy(&out.stdout)),
            )
        };

        let make_exe = |install_dir: &Path| {
            fs::create_dir_all(install_dir.join("game")).unwrap();
            fs::write(install_dir.join("game/ffxiv_dx11.exe"), "").unwrap();
        };

        let base =
            std::env::temp_dir().join(format!("lzshade-test-ffxiv-scripts-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        // 1. XIVLauncher.Core native with custom GamePath.
        let home = base.join("xl-native");
        let custom = home.join("my-ffxiv");
        make_exe(&custom);
        fs::create_dir_all(home.join(".xlcore")).unwrap();
        fs::write(
            home.join(".xlcore/launcher.ini"),
            format!("GamePath = {} \r\n", custom.display()),
        )
        .unwrap();
        let (ok, (dir, pfx)) = run(xl_script, &home, None);
        assert!(ok);
        assert_eq!(dir.as_deref(), Some(custom.as_path()));
        assert_eq!(
            pfx.as_deref(),
            Some(home.join(".xlcore/wineprefix").as_path())
        );

        // 2. Stale native launcher.ini + working Flatpak XIVLauncher -> picks Flatpak.
        let home = base.join("xl-flatpak");
        let flatpak = home.join(".var/app/dev.goats.xivlauncher/data/xlcore");
        make_exe(&flatpak.join("ffxiv"));
        fs::create_dir_all(home.join(".xlcore")).unwrap();
        fs::write(home.join(".xlcore/launcher.ini"), "GamePath=/missing\n").unwrap();
        fs::create_dir_all(&flatpak).unwrap();
        fs::write(flatpak.join("launcher.ini"), "IsAutologin=false\n").unwrap();
        let (ok, (dir, pfx)) = run(xl_script, &home, None);
        assert!(ok);
        assert_eq!(dir.as_deref(), Some(flatpak.join("ffxiv").as_path()));
        assert_eq!(pfx.as_deref(), Some(flatpak.join("wineprefix").as_path()));

        // 3. Unmounted XIVLauncher GamePath still returns its configured path as fallback.
        let home = base.join("xl-unmounted");
        fs::create_dir_all(home.join(".xlcore")).unwrap();
        fs::write(
            home.join(".xlcore/launcher.ini"),
            "GamePath=/mnt/unmounted/ffxiv\n",
        )
        .unwrap();
        let (ok, (dir, pfx)) = run(xl_script, &home, None);
        assert!(ok);
        assert_eq!(dir.as_deref(), Some(Path::new("/mnt/unmounted/ffxiv")));
        assert_eq!(
            pfx.as_deref(),
            Some(home.join(".xlcore/wineprefix").as_path())
        );

        // 4. Steam Flatpak and Snap XLM folders.
        for (case, rel_xlm) in [
            (
                "xl-steam-flatpak",
                ".var/app/com.valvesoftware.Steam/.xlcore",
            ),
            ("xl-steam-snap", "snap/steam/common/.xlcore"),
        ] {
            let home = base.join(case);
            let xlm = home.join(rel_xlm);
            make_exe(&xlm.join("ffxiv"));
            fs::create_dir_all(&xlm).unwrap();
            fs::write(xlm.join("launcher.ini"), "").unwrap();
            let (ok, (dir, pfx)) = run(xl_script, &home, None);
            assert!(ok, "{case}");
            assert_eq!(dir.as_deref(), Some(xlm.join("ffxiv").as_path()), "{case}");
            assert_eq!(
                pfx.as_deref(),
                Some(xlm.join("wineprefix").as_path()),
                "{case}"
            );
        }

        // 5. Lutris YAML: custom absolute path, relative drive_c exe, and
        //    check_prefix fallback when exe doesn't point at boot/game.
        let home = base.join("lutris-yml");
        let lutris_pfx = home.join("custom-pfx");
        let lutris_game = home.join("custom-ffxiv");
        make_exe(&lutris_game);
        fs::create_dir_all(home.join(".config/lutris/games")).unwrap();
        fs::write(
            home.join(".config/lutris/games/ffxiv-123.yml"),
            format!(
                "game:\n  arch: win64\n  exe: '{}/boot/ffxivboot.exe'\n  prefix: ~/custom-pfx\nsystem:\n  prefix: /wrong\n",
                lutris_game.display()
            ),
        )
        .unwrap();
        let (ok, (dir, pfx)) = run(standalone_script, &home, None);
        assert!(ok);
        assert_eq!(dir.as_deref(), Some(lutris_game.as_path()));
        assert_eq!(pfx.as_deref(), Some(lutris_pfx.as_path()));

        let home = base.join("lutris-relative");
        let lutris_pfx = home.join("rel-pfx");
        let lutris_game = lutris_pfx.join("drive_c/Custom/FFXIV");
        make_exe(&lutris_game);
        fs::create_dir_all(home.join(".config/lutris/games")).unwrap();
        fs::write(
            home.join(".config/lutris/games/ffxiv-rel.yml"),
            format!(
                "game:\n  exe: drive_c/Custom/FFXIV/boot/ffxivboot.exe\n  prefix: {}\n",
                lutris_pfx.display()
            ),
        )
        .unwrap();
        let (ok, (dir, pfx)) = run(standalone_script, &home, None);
        assert!(ok);
        assert_eq!(dir.as_deref(), Some(lutris_game.as_path()));
        assert_eq!(pfx.as_deref(), Some(lutris_pfx.as_path()));

        let home = base.join("lutris-fallback");
        let lutris_pfx = home.join("fb-pfx");
        let lutris_game = lutris_pfx
            .join("drive_c/Program Files (x86)/SquareEnix/FINAL FANTASY XIV - A Realm Reborn");
        make_exe(&lutris_game);
        fs::create_dir_all(home.join(".config/lutris/games")).unwrap();
        fs::write(
            home.join(".config/lutris/games/ffxiv-fb.yml"),
            format!(
                "game:\n  exe: /nonexistent/ffxivboot.exe\n  prefix: {}\n",
                lutris_pfx.display()
            ),
        )
        .unwrap();
        let (ok, (dir, pfx)) = run(standalone_script, &home, None);
        assert!(ok);
        assert_eq!(dir.as_deref(), Some(lutris_game.as_path()));
        assert_eq!(pfx.as_deref(), Some(lutris_pfx.as_path()));

        // 6. Official standalone in ~/.wine, WINEPREFIX (with trailing slash),
        //    ~/Games, Bottles, Heroic Proton, and non-Steam Proton.
        for (case, rel_pfx, use_env) in [
            ("wine-default", ".wine", false),
            ("wine-env", "env-pfx", true),
            ("games-dir", "Games/final-fantasy-xiv-online", false),
            ("bottles", ".local/share/bottles/bottles/FFXIV", false),
            (
                "bottles-flatpak",
                ".var/app/com.usebottles.bottles/data/bottles/bottles/FFXIV",
                false,
            ),
            (
                "heroic-proton",
                "Games/Heroic/Prefixes/default/FFXIV/pfx",
                false,
            ),
            (
                "steam-nonsteam",
                ".local/share/Steam/steamapps/compatdata/2948102934/pfx",
                false,
            ),
        ] {
            let home = base.join(case);
            let pfx_dir = home.join(rel_pfx);
            let game_root = pfx_dir
                .join("drive_c/Program Files (x86)/SquareEnix/FINAL FANTASY XIV - A Realm Reborn");
            make_exe(&game_root);
            let env_val = use_env.then(|| format!("{}/", pfx_dir.display()));
            let (ok, (dir, pfx)) = run(standalone_script, &home, env_val.as_deref());
            assert!(ok, "{case} should find standalone install");
            assert_eq!(dir.as_deref(), Some(game_root.as_path()), "{case}");
            assert_eq!(pfx.as_deref(), Some(pfx_dir.as_path()), "{case}");
        }

        // 7. Empty home fails both scripts cleanly.
        let empty = base.join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(!run(xl_script, &empty, None).0);
        assert!(!run(standalone_script, &empty, None).0);

        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn ffxiv_windows_locate_scripts_find_xivlauncher_and_standalone_installs() {
        use std::process::Command;

        let ffxiv = GameConfig::parse_for(
            platform::Os::Windows,
            "ffxiv",
            Path::new("ffxiv.yaml"),
            crate::games::template("ffxiv").unwrap(),
        )
        .unwrap();
        let xl_script = ffxiv.locate.steps[0].script.as_deref().unwrap();
        let standalone_script = ffxiv.locate.steps[3].script.as_deref().unwrap();

        let make_exe = |install_dir: &Path| {
            fs::create_dir_all(install_dir.join("game")).unwrap();
            fs::write(install_dir.join("game\\ffxiv_dx11.exe"), "").unwrap();
        };

        let run_ps = |script: &str, envs: &[(&str, &str)]| {
            let (program, args) = platform::SHELL.split_first().unwrap();
            let mut cmd = Command::new(program);
            cmd.args(args).arg(script);
            for (k, v) in envs {
                cmd.env(k, v);
            }
            let out = cmd.output().unwrap();
            (
                out.status.success(),
                parse_located(&String::from_utf8_lossy(&out.stdout)),
                String::from_utf8_lossy(&out.stderr).into_owned(),
            )
        };

        let base = std::env::temp_dir().join(format!(
            "lzshade-test-ffxiv-win-scripts-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);

        // 1. XIVLauncher launcherConfigV3.json with non-ASCII UTF-8 path.
        let appdata = base.join("appdata");
        let xl_game = base.join("Café\\FFXIV");
        make_exe(&xl_game);
        fs::create_dir_all(appdata.join("XIVLauncher")).unwrap();
        let cfg_json = serde_json::json!({ "GamePath": xl_game.to_string_lossy() });
        fs::write(
            appdata.join("XIVLauncher\\launcherConfigV3.json"),
            cfg_json.to_string(),
        )
        .unwrap();
        let (ok, (dir, _), err) = run_ps(xl_script, &[("APPDATA", &appdata.to_string_lossy())]);
        assert!(ok, "{err}");
        assert_eq!(dir.as_deref(), Some(xl_game.as_path()));

        // Mock Get-ItemProperty to feed controlled Uninstall entries from JSON.
        const REG_MOCK: &str = "\
function Get-ItemProperty {
  [CmdletBinding()]
  param([Parameter(Position = 0)][string[]]$Path)
  if ($env:LZSHADE_TEST_REG_JSON -and (Test-Path -LiteralPath $env:LZSHADE_TEST_REG_JSON)) {
    Get-Content -Raw -LiteralPath $env:LZSHADE_TEST_REG_JSON -Encoding UTF8 | ConvertFrom-Json
  }
}
";
        let mocked_standalone = format!("{REG_MOCK}{standalone_script}");
        let empty_pf = base.join("empty-pf");
        fs::create_dir_all(&empty_pf).unwrap();

        // 2. Quoted InstallLocation pointing at parent SquareEnix folder (with non-ASCII).
        let sqex_parent = base.join("Café\\SquareEnix");
        let reg_game = sqex_parent.join("FINAL FANTASY XIV - A Realm Reborn");
        make_exe(&reg_game);
        let reg_file = base.join("reg-quoted.json");
        fs::write(
            &reg_file,
            serde_json::json!([{
                "DisplayName": "FINAL FANTASY XIV ONLINE",
                "InstallLocation": format!("\"{}\"", sqex_parent.display()),
            }])
            .to_string(),
        )
        .unwrap();
        let (ok, (dir, _), err) = run_ps(
            &mocked_standalone,
            &[
                ("ProgramFiles(x86)", &empty_pf.to_string_lossy()),
                ("ProgramFiles", &empty_pf.to_string_lossy()),
                ("LZSHADE_TEST_REG_JSON", &reg_file.to_string_lossy()),
            ],
        );
        assert!(ok, "{err}");
        assert_eq!(dir.as_deref(), Some(reg_game.as_path()));

        // 3. DisplayIcon with comma in parent folder and trailing ,0 icon index
        //    (after a malformed entry that must not break discovery).
        let comma_game = base.join("MMO, RPG\\FFXIV");
        make_exe(&comma_game);
        let reg_file = base.join("reg-icon.json");
        fs::write(
            &reg_file,
            serde_json::json!([
                {
                    "DisplayName": "FINAL FANTASY XIV Broken",
                    "DisplayIcon": "bad|path\\ffxivboot.exe,0",
                },
                {
                    "DisplayName": "FINAL FANTASY XIV - A Realm Reborn",
                    "DisplayIcon": format!("\"{}\\boot\\ffxivboot.exe\",0", comma_game.display()),
                }
            ])
            .to_string(),
        )
        .unwrap();
        let (ok, (dir, _), err) = run_ps(
            &mocked_standalone,
            &[
                ("ProgramFiles(x86)", &empty_pf.to_string_lossy()),
                ("ProgramFiles", &empty_pf.to_string_lossy()),
                ("LZSHADE_TEST_REG_JSON", &reg_file.to_string_lossy()),
            ],
        );
        assert!(ok, "{err}");
        assert_eq!(dir.as_deref(), Some(comma_game.as_path()));

        // 4. Default ProgramFiles(x86) fallback when registry has no match.
        let pf86 = base.join("pf86");
        let pf_game = pf86.join("SquareEnix\\FINAL FANTASY XIV - A Realm Reborn");
        make_exe(&pf_game);
        let reg_file = base.join("reg-empty.json");
        fs::write(&reg_file, "[]").unwrap();
        let (ok, (dir, _), err) = run_ps(
            &mocked_standalone,
            &[
                ("ProgramFiles(x86)", &pf86.to_string_lossy()),
                ("ProgramFiles", &empty_pf.to_string_lossy()),
                ("LZSHADE_TEST_REG_JSON", &reg_file.to_string_lossy()),
            ],
        );
        assert!(ok, "{err}");
        assert_eq!(dir.as_deref(), Some(pf_game.as_path()));

        // 5. Empty environment fails both scripts cleanly without stray errors.
        let (ok, _, _) = run_ps(xl_script, &[("APPDATA", &empty_pf.to_string_lossy())]);
        assert!(!ok);
        let (ok, _, err) = run_ps(
            &mocked_standalone,
            &[
                ("ProgramFiles(x86)", &empty_pf.to_string_lossy()),
                ("ProgramFiles", &empty_pf.to_string_lossy()),
                ("LZSHADE_TEST_REG_JSON", &reg_file.to_string_lossy()),
            ],
        );
        assert!(!ok);
        assert!(
            err.contains("no official standalone install found"),
            "{err}"
        );

        fs::remove_dir_all(&base).unwrap();
    }
}
