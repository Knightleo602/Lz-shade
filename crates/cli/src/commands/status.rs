//! `lzshade status`, for one game or every installed one.

use anyhow::{Result, bail};
use lzshade_core::game::{Overrides, Source};
use lzshade_core::pe::Bitness;
use lzshade_core::reshade::Installed;
use lzshade_core::status::{self, Status};
use lzshade_core::wine::DllKind;
use lzshade_core::{d3dcompiler, repos};

use crate::commands::{for_each_target, targets};
use crate::output::{
    command_for, describe_renderer, present, renderer_notes, row, wine_override_rows,
};

pub fn run(overrides: &Overrides, json: bool) -> Result<()> {
    let targets = targets(overrides)?;
    if json {
        let mut all = Vec::with_capacity(targets.len());
        let mut failed = Vec::new();
        for target in targets {
            match target.install.and_then(status::collect) {
                Ok(status) => all.push(serde_json::to_value(status)?),
                Err(err) => {
                    failed.push(target.id.clone());
                    all.push(serde_json::json!({
                        "id": target.id,
                        "name": target.name,
                        "error": format!("{err:#}"),
                    }));
                }
            }
        }
        println!("{}", serde_json::to_string_pretty(&all)?);
        if !failed.is_empty() {
            let label = if failed.len() == 1 {
                "one game"
            } else {
                "some games"
            };
            bail!("{label} didn't finish: {}", failed.join(", "));
        }
        return Ok(());
    }
    for_each_target(targets, false, |install| {
        print_status(&status::collect(install.clone())?);
        Ok(())
    })
}

/// The d3dcompiler_47 row, for a game in a Wine prefix.
fn print_d3dcompiler(status: &Status) {
    let install = &status.install;
    let Some(renderer) = &status.renderer else {
        return;
    };
    if !renderer.api.needs_d3dcompiler() {
        row(
            "d3dcompiler_47",
            &format!("not needed for {}", renderer.api.describe()),
        );
        return;
    }
    let folder = d3dcompiler::dir(install, renderer.bits)
        .and_then(|dir| Some(dir.file_name()?.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "system32".to_owned());
    row(
        "d3dcompiler_47",
        &match status.d3dcompiler {
            None => "left to the game (its file turns this off)".to_owned(),
            Some(DllKind::Native) => format!("native DLL in {folder} (good)"),
            Some(DllKind::WineBuiltin | DllKind::WinePlaceholder) => {
                "Wine's own copy; ReShade needs the native DLL".to_owned()
            }
            Some(DllKind::Missing) => format!("missing from {folder}"),
        },
    );
    if renderer.bits == Bitness::Bits32
        && !matches!(status.d3dcompiler, None | Some(DllKind::Native))
        && let Some(dir) = d3dcompiler::dir(install, renderer.bits)
    {
        row(
            "note",
            &d3dcompiler::no_32_bit_download(&dir, &install.config_file),
        );
    }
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

    match &status.renderer {
        Some(renderer) => {
            row("graphics API", &describe_renderer(renderer));
            for note in renderer_notes(renderer) {
                row("note", &note);
            }
            if let Some(why) = renderer.api.refusal() {
                row("note", why);
            }
        }
        None => row(
            "graphics API",
            &format!(
                "couldn't tell: {}",
                status.renderer_error.as_deref().unwrap_or("unknown")
            ),
        ),
    }
    // Only a Wine prefix needs lzshade's d3dcompiler_47; Windows ships it.
    if install.prefix.is_some() {
        print_d3dcompiler(status);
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
    let dll = status.reshade_dll.as_deref().unwrap_or("no DLL");
    row(
        "ReShade",
        &match &game.reshade {
            _ if status.reshade_dll.is_none() => "not supported for this game".to_owned(),
            Installed::Missing => "not installed".to_owned(),
            Installed::Other => format!("{dll} present but it isn't ReShade"),
            Installed::Reshade { version, bits } => {
                format!(
                    "{} ({dll}{}{})",
                    version.as_deref().unwrap_or("unknown version"),
                    bits.map_or(String::new(), |bits| format!(", {}", bits.describe())),
                    if status.reshade_pinned {
                        ", pinned"
                    } else {
                        ""
                    }
                )
            }
        },
    );
    // An install for another API, which the next update moves.
    if let Some(wanted) = status
        .renderer
        .as_ref()
        .and_then(|renderer| renderer.api.reshade_dll())
        .filter(|wanted| !wanted.eq_ignore_ascii_case(dll))
        && status.installed
    {
        row(
            "note",
            &format!(
                "the game's file now says ReShade goes in as {wanted}; `{}` moves it",
                command_for(&install.id, "update")
            ),
        );
    }
    if let (Some(entry), Some(dll)) = (&status.wine_override, &status.reshade_dll) {
        wine_override_rows(entry, dll, install.source == Source::Steam);
    }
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
