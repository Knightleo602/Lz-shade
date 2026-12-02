//! `lzshade game add|remove|list`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use lzshade_core::game::{self, Overrides};
use lzshade_core::games::{self, ExeCandidate, GameConfig, Games, Location};
use lzshade_core::platform::{self, Os};
use lzshade_core::renderer::{Bitness, GraphicsApi};
use lzshade_core::state::State;
use lzshade_core::steam::{self, SteamGame};
use lzshade_core::{fsutil, packs};

use crate::cli::{ApiArg, BitsArg, GameCommand};
use crate::output::{command_for, describe_renderer, renderer_notes, row};

pub fn run(command: GameCommand, overrides: &Overrides) -> Result<()> {
    match command {
        GameCommand::Add {
            id,
            steam,
            exe,
            name,
            api,
            bits,
        } => add(
            id.as_deref(),
            steam.as_deref(),
            exe,
            name,
            Settings {
                api: api.map(graphics_api),
                bits: bits.map(bitness),
            },
            overrides,
        ),
        GameCommand::Remove { id } => remove(&id),
        GameCommand::List => list(),
    }
}

fn graphics_api(api: ApiArg) -> GraphicsApi {
    match api {
        ApiArg::Dxgi => GraphicsApi::Dxgi,
        ApiArg::D3d9 => GraphicsApi::D3d9,
        ApiArg::Opengl => GraphicsApi::OpenGl,
        ApiArg::Vulkan => GraphicsApi::Vulkan,
    }
}

fn bitness(bits: BitsArg) -> Bitness {
    match bits {
        BitsArg::Bits32 => Bitness::Bits32,
        BitsArg::Bits64 => Bitness::Bits64,
    }
}

/// `--api` and `--bits`, written into a new game's file when given.
struct Settings {
    api: Option<GraphicsApi>,
    bits: Option<Bitness>,
}

/// A game being added at a place lzshade was told about.
struct Found {
    location: Location,
    /// Its exe, relative to its install folder, with the API it imports.
    exe: ExeCandidate,
    name: String,
    steam: Option<SteamGame>,
}

/// `game add`: needs an id lzshade ships a file for, or a place (a folder
/// or a Steam game), or both, which puts that game's file at that place.
fn add(
    id: Option<&str>,
    steam: Option<&str>,
    exe: Option<PathBuf>,
    name: Option<String>,
    settings: Settings,
    overrides: &Overrides,
) -> Result<()> {
    let folder = overrides.game_path.as_deref();
    if folder.is_some() && steam.is_some() {
        bail!("pass --game-path or --steam, not both");
    }
    if overrides.prefix.is_some() && folder.is_none() {
        bail!("--prefix goes with --game-path");
    }
    let template = match id {
        Some(id) => games::template(id)
            .map(|text| {
                Ok::<_, anyhow::Error>((text, GameConfig::parse(id, &games::file_path(id)?, text)?))
            })
            .transpose()?,
        None => None,
    };
    let describes_game =
        exe.is_some() || name.is_some() || settings.api.is_some() || settings.bits.is_some();
    if let (Some(id), Some(_), true) = (id, &template, describes_game) {
        bail!(
            "{id}'s ready-made file describes the game already; change its exe, name, `api:` \
             or `bits:` in the file once it's added"
        );
    }
    if folder.is_none() && steam.is_none() && describes_game {
        bail!("--exe, --name, --api and --bits go with --game-path or --steam");
    }
    let template_exe = template.as_ref().map(|(_, config)| config.exe.clone());

    let found = match (folder, steam) {
        (Some(folder), _) => {
            in_folder(folder, overrides.prefix.as_deref(), template_exe, exe, name)?
        }
        (None, Some(query)) => on_steam(query, template_exe, exe, name)?,
        (None, None) => {
            let Some(id) = id else {
                bail!(
                    "say which game: an id lzshade has a file for ({}), --game-path <folder>, \
                     or --steam <app>",
                    shipped().join(", ")
                );
            };
            return add_from_template(id);
        }
    };

    // Nothing could be installed for it, so it isn't added.
    if let Some(why) = settings.api.unwrap_or(found.exe.api).refusal() {
        bail!("{why}");
    }

    let id = match id {
        Some(id) => id.to_owned(),
        None => games::id_from_name(&found.name).with_context(|| {
            format!(
                "couldn't make an id from {:?}; pass one, like `lzshade game add mygame ...`",
                found.name
            )
        })?,
    };
    let text = match &template {
        Some((text, _)) => {
            let text = games::with_location(text, Os::CURRENT, &found.location);
            let placed = GameConfig::parse(&id, &games::file_path(&id)?, &text)?;
            let expected = match &found.location {
                Location::Steam(app_id) => placed.locate.steam == Some(*app_id),
                Location::Folder { install_dir, .. } => {
                    placed.locate.install_dir.as_deref() == Some(install_dir.as_path())
                }
            };
            if !expected {
                bail!("couldn't write where the game is into {id}'s file; add it without the id");
            }
            text
        }
        None => {
            // The file lists the packs that suit the game. A game that gets
            // one starts on that alone: packs like gposingway bring
            // ReShade's standard effects, and the repo would load them a
            // second time.
            let draft = games::new_file(
                &found.name,
                &found.exe.path,
                &found.location,
                &[],
                &[],
                None,
                None,
            );
            let suggested =
                packs::suggested(&GameConfig::parse(&id, &games::file_path(&id)?, &draft)?)?;
            let repos = if suggested.is_empty() {
                games::standard_repos()
            } else {
                Vec::new()
            };
            games::new_file(
                &found.name,
                &found.exe.path,
                &found.location,
                &suggested,
                &repos,
                settings.api,
                settings.bits,
            )
        }
    };
    let config = games::create(&id, &text)?;

    println!("Added {} as {id}.", config.name);
    describe_new(&config, found.steam.as_ref());
    Ok(())
}

/// The ids lzshade ships a file for.
fn shipped() -> Vec<&'static str> {
    games::TEMPLATES.iter().map(|(name, _)| *name).collect()
}

/// `game add <id>`: copies the file lzshade ships for that game.
fn add_from_template(id: &str) -> Result<()> {
    let Some(text) = games::template(id) else {
        bail!(
            "lzshade has no ready-made file for {id:?} (it has: {}); add it with \
             --game-path <folder> or --steam <app>, or write {} yourself",
            shipped().join(", "),
            games::file_path(id)?.display()
        );
    };
    let config = games::create(id, text)?;
    println!("Added {} as {id}.", config.name);
    describe_new(&config, None);
    Ok(())
}

/// A game in a folder: its exe is the ready-made file's (`template_exe`),
/// `--exe`, or found by the graphics API it imports. On Linux its Wine
/// prefix is `--prefix`, or the one the folder is in.
fn in_folder(
    folder: &Path,
    prefix: Option<&Path>,
    template_exe: Option<PathBuf>,
    exe: Option<PathBuf>,
    name: Option<String>,
) -> Result<Found> {
    let folder =
        std::path::absolute(folder).with_context(|| format!("reading {}", folder.display()))?;
    if !folder.is_dir() {
        bail!("{} isn't a folder", folder.display());
    }
    let (install_dir, exe) = match (exe, template_exe) {
        (Some(exe), _) => (folder.clone(), games::check_exe(&folder, &exe)?),
        (None, Some(exe)) => {
            let dir = games::install_dir_for(&folder, &exe)?;
            let checked = games::check_exe(&dir, &exe)?;
            (dir, checked)
        }
        (None, None) => (folder.clone(), games::find_exe(&folder)?),
    };

    let prefix = if platform::GAMES_RUN_IN_WINE {
        let prefix = match prefix {
            Some(prefix) => std::path::absolute(prefix)
                .with_context(|| format!("reading {}", prefix.display()))?,
            None => games::prefix_around(&install_dir).with_context(|| {
                format!(
                    "couldn't tell which Wine prefix {} runs in; pass --prefix <folder> \
                     (the folder holding drive_c)",
                    install_dir.display()
                )
            })?,
        };
        if !prefix.join("drive_c").is_dir() {
            bail!(
                "{} isn't a Wine prefix: it has no drive_c folder",
                prefix.display()
            );
        }
        Some(prefix)
    } else {
        if prefix.is_some() {
            bail!("games on Windows don't run in a Wine prefix; leave out --prefix");
        }
        None
    };

    let games = Games::load()?;
    if let Some(other) = games.games.values().find(|config| {
        config
            .locate
            .install_dir
            .as_deref()
            .is_some_and(|dir| fsutil::same_path(dir, &install_dir))
    }) {
        bail!("{} is already added as {}", install_dir.display(), other.id);
    }
    let name = name.unwrap_or_else(|| {
        install_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    Ok(Found {
        location: Location::Folder {
            install_dir,
            prefix,
        },
        exe,
        name,
        steam: None,
    })
}

/// A Steam game: its exe is the ready-made file's (`template_exe`), `--exe`,
/// or found by the graphics API it imports.
fn on_steam(
    query: &str,
    template_exe: Option<PathBuf>,
    exe: Option<PathBuf>,
    name: Option<String>,
) -> Result<Found> {
    let game = find_steam_game(query)?;
    let games = Games::load()?;
    if let Some(other) = games
        .games
        .values()
        .find(|config| config.locate.steam == Some(game.app_id))
    {
        bail!("{} is already added as {}", game.name, other.id);
    }
    let exe = match exe.or(template_exe) {
        Some(exe) => games::check_exe(&game.install_dir, &exe)?,
        None => games::find_exe(&game.install_dir)?,
    };
    Ok(Found {
        location: Location::Steam(game.app_id),
        exe,
        name: name.unwrap_or_else(|| game.name.clone()),
        steam: Some(game),
    })
}

fn find_steam_game(query: &str) -> Result<SteamGame> {
    let found = steam::search(query);
    match found.as_slice() {
        [game] => Ok(game.clone()),
        [] => bail!("Steam lists no installed game matching {query:?}"),
        many => bail!(
            "more than one installed game matches {query:?}:\n{}\npass its app id instead",
            many.iter()
                .map(|game| format!("  {:<10}{}", game.app_id, game.name))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    }
}

/// What a newly added game's file says, and where it found the game.
fn describe_new(config: &GameConfig, steam_game: Option<&SteamGame>) {
    row("settings", &config.file.display().to_string());
    if let Some(game) = steam_game {
        row("steam app", &game.app_id.to_string());
    }
    match game::detect_game(config, &Overrides::default()) {
        Ok(install) => {
            row("game folder", &install.game_dir.display().to_string());
            row("exe", &install.exe_name);
            match install.renderer(&State::default()) {
                Ok(renderer) => {
                    row("graphics API", &describe_renderer(&renderer));
                    for note in renderer_notes(&renderer) {
                        row("note", &note);
                    }
                }
                Err(err) => row("graphics API", &format!("couldn't tell: {err:#}")),
            }
            if let Some(prefix) = &install.prefix {
                row(
                    "wine prefix",
                    &if prefix.is_dir() {
                        prefix.display().to_string()
                    } else {
                        format!(
                            "{} (not there yet; {})",
                            prefix.display(),
                            install.prefix_hint()
                        )
                    },
                );
            }
        }
        Err(err) => row("game folder", &format!("not found yet: {err:#}")),
    }
    match packs::for_game(config) {
        Ok(found) => {
            for pack in found.packs {
                row("shaders", &format!("{} (pack)", pack.name));
            }
            for error in found.broken.values() {
                row("pack", &format!("can't be used: {error}"));
            }
        }
        Err(err) => row("packs", &format!("couldn't be read: {err:#}")),
    }
    for repo in &config.repos {
        row("shaders", &format!("{} ({})", repo.name, repo.url()));
    }
    println!();
    println!(
        "`{}` installs ReShade. The settings file is where hooks, ReShade.ini \
         settings and more go.",
        command_for(&config.id, "install")
    );
}

/// `game remove <id>`.
fn remove(id: &str) -> Result<()> {
    let games = Games::load()?;
    let config = games.get(id)?;
    if State::load(id)?.game_dir.is_some() {
        bail!(
            "lzshade has installed ReShade into {id}; run `{}` first",
            command_for(id, "uninstall")
        );
    }
    games::remove(config)?;
    println!(
        "Removed {} ({id}) and its file, {}.",
        config.name,
        config.file.display()
    );
    Ok(())
}

/// `game list`.
fn list() -> Result<()> {
    let games = Games::load()?;
    if games.ids().is_empty() {
        println!(
            "lzshade isn't looking after any games yet. `lzshade game add --steam <app>` adds \
             a Steam game, and `lzshade game add --game-path <folder>` a game in a folder."
        );
        return Ok(());
    }
    let records = State::all()?;
    for config in games.games.values() {
        let installed = match records.get(&config.id) {
            Some(state) if state.game_dir.is_some() => format!(
                "ReShade {} installed",
                state
                    .reshade_version
                    .as_deref()
                    .unwrap_or("(unknown version)")
            ),
            _ => "not installed".to_owned(),
        };
        row(
            &config.id,
            &format!(
                "{} ({}): {installed}",
                config.name,
                config.locate.describe()
            ),
        );
        row("", &config.file.display().to_string());
    }
    for (id, err) in &games.broken {
        row(id, &format!("can't be read: {err}"));
    }
    Ok(())
}
