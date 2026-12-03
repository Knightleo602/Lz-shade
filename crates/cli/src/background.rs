//! Downloads that run apart from the game: `lzshade update --download-only`,
//! which the game-start update starts in the background for anything not in
//! lzshade's cache yet.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use lzshade_core::game::GameInstall;
use lzshade_core::install;
use lzshade_core::{paths, platform};

use crate::output::{TermReporter, command_for};

/// Starts `lzshade update --download-only` detached from the game, logging
/// to `download.log` in lzshade's data folder. If another lzshade is
/// downloading or installing, it waits its turn.
pub fn start(install: &GameInstall) -> Result<()> {
    let log_path = paths::download_log()?;
    // A download that's running may still be writing the log.
    let log = if running()? {
        OpenOptions::new().create(true).append(true).open(&log_path)
    } else {
        File::create(&log_path)
    }
    .with_context(|| format!("opening {}", log_path.display()))?;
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

/// `lzshade update --download-only`, once any other download or install is
/// done.
pub fn download(install: &GameInstall) -> Result<()> {
    let _lock = take_lock(|| println!("Waiting for another lzshade to finish downloading..."))?;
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

/// The file whose lock a download into lzshade's cache holds, so two never
/// write the same file at once.
fn lock_file(path: &Path) -> Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))
}

/// Takes the download lock for an install or update, waiting for a
/// background download to finish first rather than writing the same files
/// at the same time. Held until the returned file is dropped.
pub fn wait_for_downloads() -> Result<File> {
    let log = paths::download_log()?;
    take_lock(|| {
        println!(
            "Waiting for a background download to finish (see {})...",
            log.display()
        );
    })
}

/// Takes the download lock, calling `waiting` first if another lzshade
/// holds it.
fn take_lock(waiting: impl FnOnce()) -> Result<File> {
    let path = paths::download_lock()?;
    let mut waiting = Some(waiting);
    loop {
        let lock = lock_file(&path)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                if let Some(waiting) = waiting.take() {
                    waiting();
                }
                lock.lock().context("waiting for the download lock")?;
            }
            Err(TryLockError::Error(err)) => {
                return Err(err).with_context(|| format!("locking {}", path.display()));
            }
        }
        // A purge deletes the lock's file once it's done with it, so a lock
        // taken on that file while waiting for it locks nothing: take the
        // new file's instead.
        if platform::same_file(&lock, &path) {
            return Ok(lock);
        }
    }
}

fn running() -> Result<bool> {
    let path = paths::download_lock()?;
    Ok(matches!(
        lock_file(&path)?.try_lock(),
        Err(TryLockError::WouldBlock)
    ))
}
