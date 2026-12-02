//! The `lzshade` command: a thin layer over `lzshade-core` that parses the
//! command line, runs the subcommand and prints what happened.
//!
//! - [`cli`]: the command line as clap parses it
//! - [`commands`]: one module per subcommand
//! - [`launch`]: the update lzshade's ReShade add-on runs as the game starts
//! - [`background`]: downloads that run apart from the game
//! - [`output`]: progress, rows and questions on the terminal

mod background;
mod cli;
mod commands;
mod launch;
mod output;

use anyhow::Result;
use clap::Parser;
use lzshade_core::game::{self, Overrides};

use crate::cli::{Cli, Command};

fn main() -> Result<()> {
    let cli = Cli::parse();
    let overrides = Overrides {
        game: cli.game,
        game_path: cli.game_path,
        prefix: cli.prefix,
    };

    match cli.command {
        Command::Game { command } => commands::game::run(command, &overrides),
        Command::Status { json } => commands::status::run(&overrides, json),
        Command::Install {
            force,
            reshade_version,
        } => commands::install::run(&overrides, force, reshade_version),
        Command::Update {
            on_launch: true,
            report_to,
            ..
        } => launch::run(&overrides, report_to),
        Command::Update {
            download_only: true,
            ..
        } => background::download(&game::detect(&overrides)?),
        Command::Update { check, .. } => commands::update::run(&overrides, check),
        Command::AutoUpdate { state } => commands::auto_update::run(&overrides, state),
        Command::Repo { command } => commands::repo::run(&overrides, command),
        Command::Backup { command } => commands::backup::run(&overrides, command),
        Command::Uninstall { purge, yes } => commands::uninstall::run(&overrides, purge, yes),
    }
}
