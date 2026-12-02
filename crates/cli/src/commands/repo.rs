//! `lzshade repo add|remove|list`, kept in the selected game's file.

use anyhow::{Result, bail};
use lzshade_core::fsutil;
use lzshade_core::game::{self, Overrides};
use lzshade_core::games::{self, Games};
use lzshade_core::repos::{self, Repo};
use lzshade_core::state::State;

use crate::background::wait_for_downloads;
use crate::cli::RepoCommand;
use crate::commands::update;
use crate::output::{TermReporter, command_for, row};

pub fn run(overrides: &Overrides, command: RepoCommand) -> Result<()> {
    let games = Games::load()?;
    let id = game::selected_id(&games, overrides)?;
    let config = games.get(&id)?.clone();
    match command {
        RepoCommand::Add { url, name, branch } => {
            let repo = Repo::new(&url, name.as_deref(), branch.as_deref())?;
            if let Some(existing) = config.repos.iter().find(|r| r.name == repo.name) {
                bail!(
                    "there's already a repo called {} ({}); pass --name to pick another name",
                    existing.name,
                    existing.url()
                );
            }
            if let Some(existing) = config.repos.iter().find(|r| {
                r.owner.eq_ignore_ascii_case(&repo.owner)
                    && r.repo.eq_ignore_ascii_case(&repo.repo)
                    && r.branch == repo.branch
            }) {
                bail!("{} is already added as {}", repo.url(), existing.name);
            }
            // Checking now catches a mistyped URL, or a repo without
            // shaders, before it's saved. The download stays cached.
            let _downloads = wait_for_downloads()?;
            let commit = repos::latest_commit(&repo)?;
            let zip = repos::fetch(&repo, &commit, &TermReporter::new())?;
            repos::check_layout(&zip, &repo.name)?;

            let mut updated = config.clone();
            updated.repos.push(repo.clone());
            games::set_repos(&config, &updated.repos)?;
            println!(
                "Added {} to {} as {} ({}, commit {}).",
                repo.url(),
                config.name,
                repo.name,
                repo.branch
                    .as_deref()
                    .map_or("default branch".to_owned(), |b| format!("branch {b}")),
                repos::short(&commit)
            );

            let install = game::detect_game(&updated, overrides)?;
            let installed_here = State::load(&id)?
                .game_dir
                .is_some_and(|dir| fsutil::same_path(&dir, &install.game_dir));
            if !installed_here {
                println!(
                    "`{}` installs it along with everything else.",
                    command_for(&id, "install")
                );
            } else if install.is_running() {
                println!(
                    "It goes in the next time the game starts, or run `{}` once the game is closed.",
                    command_for(&id, "update")
                );
            } else {
                update::update_one(&install, false)?;
            }
        }
        RepoCommand::Remove { name } => {
            let Some(repo) = config.repos.iter().find(|repo| repo.name == name) else {
                bail!(
                    "{} has no repo called {name}; `{}` shows them",
                    config.name,
                    command_for(&id, "repo list")
                );
            };
            let remaining: Vec<Repo> = config
                .repos
                .iter()
                .filter(|other| other.name != name)
                .cloned()
                .collect();
            games::set_repos(&config, &remaining)?;
            if let Ok(install) = game::detect_game(&config, overrides) {
                repos::remove_files(&install.game_dir, &repo.name)?;
            }
            let mut state = State::load(&id)?;
            if state.repos.remove(&repo.name).is_some() {
                state.save(&id)?;
            }
            println!(
                "Removed {} ({}) and its shaders from {}.",
                repo.name,
                repo.url(),
                config.name
            );
        }
        RepoCommand::List => {
            if config.repos.is_empty() {
                println!(
                    "{} has no extra shader repositories. `{}` adds one.",
                    config.name,
                    command_for(&id, "repo add <github url>")
                );
                return Ok(());
            }
            let state = State::load(&id)?;
            for repo in &config.repos {
                let branch = repo
                    .branch
                    .as_deref()
                    .map_or(String::new(), |b| format!(", branch {b}"));
                let installed = state
                    .repos
                    .get(&repo.name)
                    .map_or("not installed yet".to_owned(), |c| {
                        format!("commit {}", repos::short(c))
                    });
                row(&repo.name, &format!("{} ({installed}{branch})", repo.url()));
            }
        }
    }
    Ok(())
}
