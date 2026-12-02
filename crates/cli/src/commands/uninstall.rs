//! `lzshade uninstall [--purge]`.

use anyhow::Result;
use lzshade_core::d3dcompiler::Removal;
use lzshade_core::game::{self, GameInstall, Overrides};
use lzshade_core::uninstall::{self, Summary};
use lzshade_core::{backups, fsutil, paths};

use crate::background::wait_for_downloads;
use crate::output::{TermReporter, command_for, confirm, megabytes, row};

pub fn run(overrides: &Overrides, purge: bool, yes: bool) -> Result<()> {
    let install = game::detect(overrides)?;
    let options = uninstall::Options { purge };
    let plan = uninstall::plan(&install, &options)?;
    if plan.is_empty() {
        println!(
            "lzshade hasn't installed anything in {}; nothing to do.",
            install.game_dir.display()
        );
        return Ok(());
    }
    if purge && !yes {
        println!("This permanently deletes:");
        for path in plan.game_files.iter().chain(&plan.purge_dirs) {
            println!("  {}", path.display());
        }
        if !confirm("Continue?")? {
            println!("Nothing was deleted.");
            return Ok(());
        }
    }
    // A purge deletes the cache, so not while a download is writing to it.
    let downloads = if purge {
        Some(wait_for_downloads()?)
    } else {
        None
    };
    let summary = uninstall::run(&install, &plan, &options, &TermReporter::new())?;
    drop(downloads);
    uninstall::remove_data_dir(&plan);
    print_summary(&summary, &plan, &install);
    Ok(())
}

fn print_summary(summary: &Summary, plan: &uninstall::Plan, install: &GameInstall) {
    let game_dir = &install.game_dir;
    println!();
    println!("Done.");
    let names: Vec<String> = plan
        .game_files
        .iter()
        .filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
        .collect();
    // Without an install record (a purge after an earlier uninstall), only
    // the purged folders are worth reporting.
    if plan.installed_here {
        let game_files = match (&summary.moved_to, names.is_empty()) {
            (_, true) => "none to remove".to_owned(),
            (Some(backup), false) => {
                format!("moved {} to {}", names.join(", "), backup.display())
            }
            (None, false) => format!("deleted {}", names.join(", ")),
        };
        row("game files", &game_files);
        if let Some(dll) = &plan.foreign_dll {
            row(dll, "left alone: it isn't ReShade");
        }
        if install.prefix.is_some() {
            row(
                "d3dcompiler_47",
                match summary.d3dcompiler {
                    Removal::RestoredWine => "Wine's copy restored",
                    Removal::Removed => "lzshade's copy removed",
                    Removal::LeftAlone => "left as it is (lzshade didn't install it)",
                    Removal::BackupMissing => "left as it is: the backup of Wine's copy is missing",
                },
            );
        }
    }
    for dir in &plan.purge_dirs {
        row("deleted", &dir.display().to_string());
    }
    for dir in &plan.kept_dirs {
        row(
            "kept",
            &format!("{}: it holds files lzshade didn't make", dir.display()),
        );
    }
    if !plan.purge_dirs.is_empty() && !plan.other_games.is_empty() {
        row(
            "kept",
            &format!(
                "lzshade's downloads, which {} still uses",
                plan.other_games.join(", ")
            ),
        );
    }

    if !plan.purge_dirs.is_empty() {
        return;
    }
    let backups = fsutil::dir_size(&game_dir.join(backups::DIR));
    let data = paths::data_dir().map_or(0, |dir| fsutil::dir_size(&dir));
    if backups + data > 0 {
        println!();
        println!(
            "Backups and lzshade's downloads still take {}; `{}` deletes them.",
            megabytes(backups + data),
            command_for(&install.id, "uninstall --purge")
        );
    }
}
