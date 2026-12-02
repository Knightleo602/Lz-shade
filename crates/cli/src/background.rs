//! Downloads that run apart from the game: `lzshade update --download-only`,
//! which the game-start update starts in the background for anything not in
//! lzshade's cache yet.

use std::fs::{self, File};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use lzshade_core::game::GameInstall;
use lzshade_core::install;
use lzshade_core::{paths, platform};

use crate::output::{TermReporter, command_for};

/// Starts `lzshade update --download-only` detached from the game, logging
/// to `download.log` in lzshade's data folder.
pub fn start(install: &GameInstall) -> Result<()> {
    if running()? {
        println!("A download is already running in the background.");
        return Ok(());
    }
    let log_path = paths::download_log()?;
    let log =
        File::create(&log_path).with_context(|| format!("creating {}", log_path.display()))?;
    let exe = std::env::current_exe().context("finding the lzshade binary")?;
    let mut command = Command::new(exe);
    command
        .arg("--game")
        .arg(&install.id)
        .arg("--game-path")
        .arg(&install.game_dir);
    if let Some(prefix) = &install.prefix {
        command.arg("--prefix").arg(prefix);
    }
    command
        .args(["update", "--download-only"])
        .env_remove("LD_PRELOAD")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    platform::detach(&mut command);
    command
        .spawn()
        .context("starting the background download")?;
    Ok(())
}

/// `lzshade update --download-only`.
pub fn download(install: &GameInstall) -> Result<()> {
    let lock = lock()?;
    if lock.try_lock().is_err() {
        println!("Another lzshade download is already running.");
        return Ok(());
    }
    let reporter = TermReporter::new();
    let plan = install::plan_update(install, &reporter)?;
    if plan.is_up_to_date() {
        println!("Everything is up to date.");
        return Ok(());
    }
    install::download(&plan, &reporter)?;
    println!(
        "Downloaded. `{}`, or the next game start, installs it.",
        command_for(&install.id, "update")
    );
    Ok(())
}

/// The lock a download into lzshade's cache holds, so two never write the
/// same file at once.
pub fn lock() -> Result<File> {
    let path = paths::download_lock()?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    File::create(&path).with_context(|| format!("opening {}", path.display()))
}

/// Takes the download lock for an install or update, waiting for a
/// background download to finish first rather than writing the same files
/// at the same time. Held until the returned file is dropped.
pub fn wait_for_downloads() -> Result<File> {
    let lock = lock()?;
    if lock.try_lock().is_err() {
        println!(
            "Waiting for a background download to finish (see {})...",
            paths::download_log()?.display()
        );
        lock.lock().context("waiting for the background download")?;
    }
    Ok(lock)
}

fn running() -> Result<bool> {
    Ok(lock()?.try_lock().is_err())
}
