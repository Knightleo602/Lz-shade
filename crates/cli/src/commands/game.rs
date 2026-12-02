//! `lzshade game add|remove|list`.

use anyhow::{Result, bail};
use lzshade_core::game::{self, Overrides};
use lzshade_core::games::{self, GameConfig, Games, GraphicsApi};
use lzshade_core::packs;
use lzshade_core::state::State;
use lzshade_core::steam::{self, SteamGame};

use crate::cli::GameCommand;
use crate::output::{command_for, row};

pub fn run(command: GameCommand) -> Result<()> {
    match command {
        GameCommand::Add {
            id,
            steam: Some(query),
            exe,
            name,
        } => add_from_steam(&id, &query, exe, name.as_deref()),
        GameCommand::Add {
            id, steam: None, ..
        } => add_from_template(&id),
        GameCommand::Remove { id } => remove(&id),
        GameCommand::List => list(),
    }
}

/// `game add <id>`: copies the file lzshade ships for that game.
fn add_from_template(id: &str) -> Result<()> {
    let Some(text) = games::template(id) else {
        let shipped: Vec<&str> = games::TEMPLATES.iter().map(|(name, _)| *name).collect();
        bail!(
            "lzshade has no ready-made file for {id:?} (it has: {}); pass --steam <app> to add \
             a Steam game, or write {} yourself",
            shipped.join(", "),
            games::file_path(id)?.display()
        );
    };
    let config = games::create(id, text)?;
    println!("Added {} as {id}.", config.name);
    describe_new(&config, None);
    Ok(())
}

/// `game add <id> --steam <app>`: writes a file for a Steam game.
fn add_from_steam(
    id: &str,
    query: &str,
    exe: Option<std::path::PathBuf>,
    name: Option<&str>,
) -> Result<()> {
    let game = find_steam_game(query)?;
    let games = Games::load()?;
    if let Some(other) = games
        .games
        .values()
        .find(|config| config.locate.steam == Some(game.app_id))
    {
        bail!("{} is already added as {}", game.name, other.id);
    }
    let (exe, api) = match exe {
        Some(exe) => games::check_exe(&game, &exe)?,
        None => (games::find_exe(&game)?, GraphicsApi::Dxgi),
    };
    let name = name.unwrap_or(&game.name);
    // The file lists the packs that suit the game. A game that gets one
    // starts on that alone: packs like gposingway bring ReShade's standard
    // effects, and the repo would load them a second time.
    let draft = games::steam_file(name, game.app_id, &exe, &[], &[]);
    let suggested = packs::suggested(&GameConfig::parse(id, &games::file_path(id)?, &draft)?)?;
    let repos = if suggested.is_empty() {
        games::standard_repos()
    } else {
        Vec::new()
    };
    let text = games::steam_file(name, game.app_id, &exe, &suggested, &repos);
    let config = games::create(id, &text)?;

    println!("Added {} as {id}.", config.name);
    describe_new(&config, Some(&game));
    if api == GraphicsApi::Unknown {
        println!();
        println!(
            "Its exe doesn't import Direct3D itself, so lzshade can't tell which graphics API \
             it uses. ReShade goes in as dxgi.dll, which works for Direct3D 10, 11 and 12."
        );
    }
    Ok(())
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
            "lzshade isn't looking after any games yet. `lzshade game add ffxiv` adds FFXIV, \
             and `lzshade game add <id> --steam <app>` a Steam game."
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
