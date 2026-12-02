//! One module per `lzshade` subcommand.

pub mod auto_update;
pub mod backup;
pub mod game;
pub mod install;
pub mod repo;
pub mod status;
pub mod uninstall;
pub mod update;

use anyhow::{Result, bail};
use lzshade_core::game::{GameInstall, Overrides, detect_game, selected_id};
use lzshade_core::games::Games;
use lzshade_core::state::State;

/// One game a command that can cover several works on: its id and name,
/// and its install, or why it couldn't be found.
pub struct Target {
    pub id: String,
    pub name: String,
    pub install: Result<GameInstall>,
}

/// The games `status` and `update` work on: the one picked (by `--game`, by
/// `--game-path`, or by being the only game), or else every game lzshade
/// has installed into.
pub fn targets(overrides: &Overrides) -> Result<Vec<Target>> {
    let games = Games::load()?;
    let picked = overrides.game.is_some() || overrides.game_path.is_some();
    if picked || games.ids().len() <= 1 {
        let id = selected_id(&games, overrides)?;
        let config = games.get(&id)?;
        return Ok(vec![Target {
            id: config.id.clone(),
            name: config.name.clone(),
            install: detect_game(config, overrides),
        }]);
    }

    let records = State::all()?;
    let installed: Vec<Target> = games
        .games
        .values()
        .filter(|config| {
            records
                .get(&config.id)
                .is_some_and(|state| state.game_dir.is_some())
        })
        .map(|config| Target {
            id: config.id.clone(),
            name: config.name.clone(),
            install: detect_game(config, overrides),
        })
        .collect();
    if installed.is_empty() {
        bail!(
            "lzshade hasn't installed into any of its games yet ({}); pick one with --game <id>",
            games.ids().join(", ")
        );
    }
    Ok(installed)
}

/// Runs `each` for every target, carrying on past failures and reporting
/// them at the end. With several, each gets a heading unless `each` prints
/// its own.
pub fn for_each_target(
    targets: Vec<Target>,
    headings: bool,
    mut each: impl FnMut(&GameInstall) -> Result<()>,
) -> Result<()> {
    if let [target] = targets.as_slice() {
        let install = match &target.install {
            Ok(install) => install,
            Err(err) => bail!("{err:#}"),
        };
        return each(install);
    }
    let mut failed = Vec::new();
    for (index, target) in targets.iter().enumerate() {
        if index > 0 {
            println!();
        }
        if headings || target.install.is_err() {
            println!("{} ({})", target.name, target.id);
        }
        let result = match &target.install {
            Ok(install) => each(install),
            Err(err) => Err(anyhow::anyhow!("{err:#}")),
        };
        if let Err(err) = result {
            println!("  error: {err:#}");
            failed.push(target.id.as_str());
        }
    }
    if !failed.is_empty() {
        bail!(
            "{} didn't finish: {}",
            plural(failed.len()),
            failed.join(", ")
        );
    }
    Ok(())
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "one game" } else { "some games" }
}
