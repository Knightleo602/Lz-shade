//! `lzshade update [--check]`, for one game or every installed one.

use anyhow::Result;
use lzshade_core::game::{GameInstall, Overrides};
use lzshade_core::install::{self, ApplyOptions};

use crate::background::wait_for_downloads;
use crate::commands::install::print_plan;
use crate::commands::{for_each_target, targets};
use crate::output::{TermReporter, command_for};

pub fn run(overrides: &Overrides, check: bool) -> Result<()> {
    let targets = targets(overrides)?;
    let _downloads = if check {
        None
    } else {
        Some(wait_for_downloads()?)
    };
    for_each_target(targets, true, |install| update_one(install, check))
}

/// Updates one game, or with `check` only shows what's out of date. The
/// caller holds the download lock (see [`wait_for_downloads`]) unless
/// `check` is set.
pub fn update_one(install: &GameInstall, check: bool) -> Result<()> {
    let reporter = TermReporter::new();
    let plan = install::plan_update(install, &reporter)?;
    println!();
    print_plan(&plan);
    println!();
    if plan.is_up_to_date() {
        println!("Everything is up to date.");
        return Ok(());
    }
    if check {
        println!(
            "Run `{}` to install these.",
            command_for(&install.id, "update")
        );
        return Ok(());
    }
    let summary = install::apply(install, &plan, &ApplyOptions::default(), &reporter)?;
    println!();
    match &summary.backup {
        Some(backup) => println!(
            "Done. A backup of what it replaced is in {}.",
            backup.display()
        ),
        None => println!("Done."),
    }
    Ok(())
}
