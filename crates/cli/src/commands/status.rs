//! `lzshade status`, for one game or every installed one.

use anyhow::Result;
use lzshade_core::game::{Overrides, Source};
use lzshade_core::repos;
use lzshade_core::reshade::Installed;
use lzshade_core::status::{self, Status};
use lzshade_core::wine::DllKind;

use crate::commands::{for_each_target, targets};
use crate::output::{command_for, present, row};

pub fn run(overrides: &Overrides, json: bool) -> Result<()> {
    let targets = targets(overrides)?;
    if json {
        let mut all = Vec::new();
        for target in targets {
            all.push(status::collect(target.install?)?);
        }
        match all.as_slice() {
            [one] => println!("{}", serde_json::to_string_pretty(one)?),
            _ => println!("{}", serde_json::to_string_pretty(&all)?),
        }
        return Ok(());
    }
    for_each_target(targets, false, |install| {
        print_status(&status::collect(install.clone())?);
        Ok(())
    })
}

fn print_status(status: &Status) {
    let install = &status.install;
    println!(
        "{} ({}, found through {})",
        install.name,
        install.id,
        match install.source {
            Source::Steam => "Steam",
            Source::Script => "its locate script",
            Source::Config => "the paths in its file",
            Source::Manual => "command-line paths",
        }
    );
    row("settings", &install.config_file.display().to_string());
    row("game folder", &install.game_dir.display().to_string());
    if let Some(prefix) = &install.prefix {
        row("wine prefix", &prefix.display().to_string());
    }
    println!();

    // Only a Wine prefix needs lzshade's d3dcompiler_47; Windows ships it.
    if install.prefix.is_some() {
        row(
            "d3dcompiler_47",
            match status.d3dcompiler {
                None => "left to the game (its file turns this off)",
                Some(DllKind::Native) => "native DLL in system32 (good)",
                Some(DllKind::WineBuiltin | DllKind::WinePlaceholder) => {
                    "Wine's own copy; ReShade needs the native DLL"
                }
                Some(DllKind::Missing) => "missing from system32",
            },
        );
    }

    let Some(game) = &status.game else {
        row(
            "game files",
            "game folder not found (is its drive mounted?)",
        );
        return;
    };
    if !game.exe_found {
        row(
            "game files",
            &format!("{} not found in the game folder", install.exe_name),
        );
    }
    row(
        "ReShade",
        &match &game.reshade {
            Installed::Missing => "not installed".to_owned(),
            Installed::Other => "dxgi.dll present but it isn't ReShade".to_owned(),
            Installed::Reshade { version } => {
                format!(
                    "{} (dxgi.dll{})",
                    version.as_deref().unwrap_or("unknown version"),
                    if status.reshade_pinned {
                        ", pinned"
                    } else {
                        ""
                    }
                )
            }
        },
    );
    row("ReShade.ini", present(game.reshade_ini));
    for error in &install.pack_errors {
        row("pack", &format!("left out: {error}"));
    }
    for pack in &status.packs {
        row(
            &pack.name,
            &match (&pack.version, pack.present) {
                (Some(version), true) => format!("{version} (installed by lzshade)"),
                (Some(version), false) => format!("{version}, but its folders are missing"),
                (None, _) => "not installed yet".to_owned(),
            },
        );
    }
    row(
        "auto-update",
        &match (game.lzshade_addon, game.auto_update) {
            (false, _) => "off: lzshade's add-on isn't installed".to_owned(),
            (true, Some(true)) => "on, at each game start".to_owned(),
            (true, _) => format!(
                "off (`{}` turns it on)",
                command_for(&install.id, "auto-update on")
            ),
        },
    );
    row(
        "add-ons",
        &if game.addons.is_empty() {
            "none".to_owned()
        } else {
            game.addons.join(", ")
        },
    );
    for repo in &status.repos {
        let installed = repo
            .commit
            .as_deref()
            .map_or("not installed yet".to_owned(), |c| {
                format!("commit {}", repos::short(c))
            });
        row(&repo.name, &format!("{installed} ({})", repo.url));
    }
    let hooks: Vec<&str> = [
        ("before_update", &install.hooks.before_update),
        ("after_update", &install.hooks.after_update),
        ("on_launch", &install.hooks.on_launch),
        ("after_uninstall", &install.hooks.after_uninstall),
    ]
    .into_iter()
    .filter(|(_, script)| script.is_some())
    .map(|(name, _)| name)
    .collect();
    if !hooks.is_empty() {
        row("hooks", &hooks.join(", "));
    }
}
