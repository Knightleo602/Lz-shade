//! `lzshade backup list|restore|clear`.

use anyhow::{Result, bail};
use lzshade_core::backups;
use lzshade_core::game::{self, Overrides};
use lzshade_core::state::State;

use crate::cli::BackupCommand;
use crate::output::{command_for, confirm, megabytes, row};

pub fn run(overrides: &Overrides, command: BackupCommand) -> Result<()> {
    let install = game::detect(overrides)?;
    let game_dir = &install.game_dir;
    match command {
        BackupCommand::List => {
            let entries = backups::list(game_dir)?;
            if entries.is_empty() {
                println!("{} has no backups.", install.name);
                return Ok(());
            }
            for entry in &entries {
                println!(
                    "{}  {}, {}",
                    entry.name,
                    backups::format_time(entry.created),
                    megabytes(entry.size)
                );
                if !entry.manifest.note.is_empty() {
                    row("made", &entry.manifest.note);
                }
                if !entry.manifest.whole.is_empty() {
                    row("holds", &entry.manifest.whole.join(", "));
                }
                if !entry.manifest.merged.is_empty() {
                    row(
                        "files from",
                        &format!(
                            "{} (put back next to what's there)",
                            entry.manifest.merged.join(", ")
                        ),
                    );
                }
            }
            println!();
            println!(
                "`{}` puts the newest back; add a name for another.",
                command_for(&install.id, "backup restore")
            );
        }
        BackupCommand::Restore { name } => {
            if install.is_running() {
                bail!("{} is running; close it and try again", install.name);
            }
            let restored = backups::restore(game_dir, name.as_deref())?;
            println!(
                "Restored {} ({}).",
                restored.restored.name,
                backups::format_time(restored.restored.created)
            );
            if let Some(replaced) = &restored.replaced {
                let name = replaced
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                println!(
                    "What it replaced is in backup {name}; `{}` puts that back.",
                    command_for(&install.id, "backup restore")
                );
            }
            if State::load(&install.id)?.game_dir.is_some() {
                println!(
                    "`{}` brings ReShade and the shaders back up to date.",
                    command_for(&install.id, "update")
                );
            } else {
                println!(
                    "`{}` records the install again and brings ReShade and the shaders up to date.",
                    command_for(&install.id, "install")
                );
            }
        }
        BackupCommand::Clear { yes } => {
            let entries = backups::list(game_dir)?;
            if entries.is_empty() {
                println!("{} has no backups.", install.name);
                return Ok(());
            }
            let total: u64 = entries.iter().map(|entry| entry.size).sum();
            if !yes {
                println!(
                    "This permanently deletes {} backups of {} ({}):",
                    entries.len(),
                    install.name,
                    megabytes(total)
                );
                println!("  {}", game_dir.join(backups::DIR).display());
                if !confirm("Continue?")? {
                    println!("Nothing was deleted.");
                    return Ok(());
                }
            }
            let freed = backups::clear(game_dir)?;
            println!("Deleted the backups, freeing {}.", megabytes(freed));
        }
    }
    Ok(())
}
