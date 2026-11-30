//! The scripts in a game's file: its hooks, run around updates and as the
//! game starts, its packs' `check` scripts, and the `locate` script that
//! finds the game.
//!
//! Each runs in the game folder with the game file's `shell` (`sh -c` on
//! Linux and PowerShell on Windows, unless the file names another), with
//! stdin closed and these in its environment:
//!
//! - `LZSHADE_GAME`: the game's id
//! - `LZSHADE_GAME_NAME`: its name
//! - `LZSHADE_GAME_DIR`: the folder ReShade is in, next to the game's exe
//! - `LZSHADE_PREFIX`: the game's Wine prefix (not on Windows)
//! - `LZSHADE_HOOK`: which hook is running (hooks only)
//! - `LZSHADE_UPDATED`: for `after_update` and `on_launch`, what this run
//!   changed, comma-separated: `addon`, `pack:<name>`, `repo:<name>`,
//!   `reshade`, `d3dcompiler`, `reshade.ini`

use std::path::Path;
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, bail};

use crate::game::GameInstall;
use crate::report::Reporter;

/// When a hook runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hook {
    BeforeUpdate,
    AfterUpdate,
    OnLaunch,
    AfterUninstall,
}

impl Hook {
    /// Its key in a game's file.
    pub fn name(self) -> &'static str {
        match self {
            Hook::BeforeUpdate => "before_update",
            Hook::AfterUpdate => "after_update",
            Hook::OnLaunch => "on_launch",
            Hook::AfterUninstall => "after_uninstall",
        }
    }

    fn script(self, install: &GameInstall) -> Option<&str> {
        let hooks = &install.hooks;
        match self {
            Hook::BeforeUpdate => hooks.before_update.as_deref(),
            Hook::AfterUpdate => hooks.after_update.as_deref(),
            Hook::OnLaunch => hooks.on_launch.as_deref(),
            Hook::AfterUninstall => hooks.after_uninstall.as_deref(),
        }
    }
}

/// Whether the game's file has `hook`.
pub fn has(install: &GameInstall, hook: Hook) -> bool {
    hook.script(install).is_some()
}

/// Runs `hook` if the game's file has it, with its output going where
/// lzshade's does. `updated` names what this run changed.
pub fn run(
    install: &GameInstall,
    hook: Hook,
    updated: &[String],
    reporter: &dyn Reporter,
) -> Result<()> {
    let Some(script) = hook.script(install) else {
        return Ok(());
    };
    reporter.step(&format!("Running the {} hook", hook.name()));
    let status = game_command(install, &install.shell, script, hook.name())?
        .env("LZSHADE_HOOK", hook.name())
        .env("LZSHADE_UPDATED", updated.join(","))
        .status()
        .with_context(|| format!("running the {} hook", hook.name()))?;
    if !status.success() {
        bail!(
            "the {} hook in {} failed ({status})",
            hook.name(),
            install.config_file.display()
        );
    }
    Ok(())
}

/// Runs a pack's `check` script and returns its output, failing with what
/// it printed to stderr if it fails.
/// It runs with the pack's own `shell`, not the game's: the pack's file was
/// written for it. `origin` names the pack's file in messages.
pub fn run_check(
    install: &GameInstall,
    pack: &str,
    script: &str,
    shell_command: &[String],
    origin: &str,
) -> Result<Output> {
    let output = game_command(install, shell_command, script, &format!("check-{pack}"))?
        .output()
        .with_context(|| format!("running {pack}'s check script"))?;
    if !output.status.success() {
        bail!(
            "{pack}'s check script in {origin} failed ({}){}",
            output.status,
            stderr_note(&output)
        );
    }
    Ok(output)
}

/// A script run for the game: in its folder, with stdin closed and the
/// game's details in the environment.
fn game_command(
    install: &GameInstall,
    shell_command: &[String],
    script: &str,
    name: &str,
) -> Result<Command> {
    let mut command = shell(shell_command, script, name)?;
    command
        .env("LZSHADE_GAME", &install.id)
        .env("LZSHADE_GAME_NAME", &install.name)
        .env("LZSHADE_GAME_DIR", &install.game_dir)
        .stdin(Stdio::null());
    if let Some(prefix) = &install.prefix {
        command.env("LZSHADE_PREFIX", prefix);
    }
    if install.game_dir.is_dir() {
        command.current_dir(&install.game_dir);
    }
    Ok(command)
}

/// `: <what the script printed to stderr>`, if anything.
fn stderr_note(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let why = stderr.trim();
    if why.is_empty() {
        String::new()
    } else {
        format!(": {why}")
    }
}

/// Runs a `locate` script and returns its output, failing with what it
/// printed to stderr if it fails.
pub fn run_locate(script: &str, shell_command: &[String], file: &Path) -> Result<Output> {
    let output = shell(shell_command, script, "locate")?
        .stdin(Stdio::null())
        .output()
        .context("running the locate script")?;
    if !output.status.success() {
        bail!(
            "the locate script in {} failed ({}){}",
            file.display(),
            output.status,
            stderr_note(&output)
        );
    }
    Ok(output)
}

/// `script` run by `shell_command`, as the last argument. With the usual
/// `sh -c`, `$0` names the script in the shell's own error messages.
fn shell(shell_command: &[String], script: &str, name: &str) -> Result<Command> {
    let Some((program, args)) = shell_command.split_first() else {
        bail!("no shell to run the {name} script with");
    };
    let mut command = Command::new(program);
    command.args(args).arg(script);
    if shell_command == ["sh", "-c"] {
        command.arg(format!("lzshade-{name}"));
    }
    Ok(command)
}
