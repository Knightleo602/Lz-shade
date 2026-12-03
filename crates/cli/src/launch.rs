//! `lzshade update --on-launch`: the update lzshade's ReShade add-on runs
//! inside the starting game, and how it talks to the add-on.
//!
//! The add-on holds ReShade's first shader load until this finishes, so the
//! shaders ReShade loads are the updated ones. Everything printed ends up in
//! ReShade.log, and the last line is shown in the game and in the add-on's
//! entry in ReShade's Add-ons tab. Only what's already downloaded is
//! installed, so the game is only held up for a few seconds; the rest
//! downloads in the background and goes in at the next start.
//!
//! On Windows the add-on runs lzshade with pipes for stdin and stdout. Under
//! Wine it can't (Wine gives a Linux program started from the game nothing
//! there), so it listens on a loopback port and passes `--report-to`.

use std::cell::Cell;
use std::io::{self, IsTerminal, Write};
use std::net::SocketAddr;

use anyhow::Result;
use lzshade_core::game::{self, GameInstall, Overrides};
use lzshade_core::hooks::{self, Hook};
use lzshade_core::install::{self, ApplyOptions, Plan};
use lzshade_core::platform;
use lzshade_core::report::{Reporter, Unit};

use crate::background;
use crate::commands::install::print_plan;

/// Lines starting with this are for the add-on, not for people.
const CONTROL: &str = "@lzshade:";

pub fn run(overrides: &Overrides, report_to: Option<SocketAddr>) -> Result<()> {
    match report_to {
        Some(address) => report_on_launch(address, overrides),
        None => update_on_launch(overrides),
    }
}

/// `--report-to <address>`: connects back to the add-on and runs the update
/// with its output going there. Only the add-on running a Linux lzshade
/// under Wine asks for this.
///
/// Wine starts Linux programs from the game with nothing on stdout, so the
/// add-on listens on a loopback port instead. Running the update as a child
/// with the connection as its stdout sends everything it prints, and the
/// connection closes when it's done, crash or not.
///
/// Steam's `LD_PRELOAD` (its overlay, in 32 and 64-bit) is dropped for the
/// child: lzshade doesn't need the overlay, and the loader's complaint about
/// the 32-bit copy would otherwise end up in ReShade.log.
#[cfg(unix)]
fn report_on_launch(address: SocketAddr, overrides: &Overrides) -> Result<()> {
    use std::net::TcpStream;
    use std::time::Duration;

    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_secs(5)) else {
        // The add-on stopped waiting, so ReShade may be loading shaders by
        // now and nothing in the game folder may change. What's new can
        // still be downloaded, detached like any background download, to go
        // in at the next start.
        return game::detect(overrides).and_then(|install| background::start(&install));
    };
    // Connected first, so that even failing to work out the game is the
    // add-on's to show, rather than leaving it waiting.
    let status = game::detect(overrides).and_then(|install| run_reporting_to(&install, &stream));
    match status {
        Ok(status) => {
            // The update says why when it fails (and exits with 1). A child
            // that crashed or was killed said nothing, so say it here, or
            // the add-on would show its last line as the result.
            if !status.success() && status.code() != Some(1) {
                let _ = writeln!(
                    stream,
                    "Update failed: lzshade stopped unexpectedly ({status})"
                );
            }
            std::process::exit(status.code().unwrap_or(1));
        }
        Err(err) => {
            let _ = writeln!(stream, "Update failed: {err:#}");
            std::process::exit(1);
        }
    }
}

/// Runs `lzshade update --on-launch` for `install` with `stream` as its
/// stdin, stdout and stderr, and waits for it.
#[cfg(unix)]
fn run_reporting_to(
    install: &GameInstall,
    stream: &std::net::TcpStream,
) -> Result<std::process::ExitStatus> {
    use std::os::fd::OwnedFd;
    use std::process::{Command, Stdio};

    use anyhow::Context;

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
    let connection = || -> Result<Stdio> { Ok(Stdio::from(OwnedFd::from(stream.try_clone()?))) };
    command
        .args(["update", "--on-launch"])
        .env_remove("LD_PRELOAD")
        // The add-on answers on the same connection; see `may_install`.
        .stdin(connection()?)
        .stdout(connection()?)
        .stderr(connection()?)
        .status()
        .context("running the update")
}

/// The add-on only asks for a connection when it runs lzshade under Wine.
#[cfg(not(unix))]
fn report_on_launch(_address: SocketAddr, _overrides: &Overrides) -> Result<()> {
    anyhow::bail!("--report-to is only for a Linux lzshade run from the game under Wine")
}

/// The update itself, printing for the add-on.
fn update_on_launch(overrides: &Overrides) -> Result<()> {
    // The add-on waits for stdout to close; a background download mustn't
    // hold on to it.
    platform::keep_stdio_private();
    let result = game::detect(overrides).and_then(|install| {
        // Wine passes paths through its dosdevices links; resolve them so
        // they match what install recorded.
        let resolve = |path: &std::path::Path| path.canonicalize().unwrap_or(path.to_path_buf());
        let install = GameInstall {
            game_dir: if platform::GAMES_RUN_IN_WINE {
                resolve(&install.game_dir)
            } else {
                install.game_dir.clone()
            },
            prefix: install.prefix.as_deref().map(resolve),
            ..install
        };
        update(&install)
    });
    match result {
        Ok(line) => {
            say(&line);
            Ok(())
        }
        Err(err) => {
            // One line, so the add-on shows the actual problem.
            say(&format!("Update failed: {err:#}"));
            std::process::exit(1);
        }
    }
}

/// What happened, as [`result_line`] puts it.
#[derive(Default)]
struct Outcome {
    done: Vec<String>,
    postponed: Vec<String>,
    deferred: Vec<String>,
    hook_skipped: bool,
    busy: bool,
}

fn update(install: &GameInstall) -> Result<String> {
    let reporter = LaunchReporter::default();
    let mut plan = install::plan_launch(install, &reporter)?;
    print_plan(&plan);
    let on_launch = hooks::has(install, Hook::OnLaunch);
    let mut outcome = Outcome::default();
    if !plan.is_up_to_date() {
        outcome.deferred = plan.defer_uncached();
        if !outcome.deferred.is_empty()
            && let Err(err) = background::start(install)
        {
            say(&format!("Couldn't start background download: {err:#}"));
            outcome.deferred.clear();
        }
    }
    let work = !plan.is_up_to_date();
    if !work && !on_launch {
        return Ok(result_line(&outcome));
    }

    let pending = if work { pending(&plan) } else { Vec::new() };
    let Some(lock) = install::try_lock(&install.id)? else {
        outcome.busy = true;
        return Ok(result_line(&outcome));
    };
    if !may_install() {
        outcome.postponed = pending.into_iter().map(|(name, _)| name).collect();
        outcome.hook_skipped = on_launch;
        return Ok(result_line(&outcome));
    }
    let changes = if work {
        install::apply_locked(
            install,
            &plan,
            &ApplyOptions { from_game: true },
            &lock,
            &reporter,
        )?
        .changes
    } else {
        Vec::new()
    };
    outcome.done = pending
        .into_iter()
        .map(|(name, next_start)| {
            if next_start {
                format!("{name} (from the next start)")
            } else {
                name
            }
        })
        .collect();
    hooks::run(install, Hook::OnLaunch, &changes, &reporter)?;
    Ok(result_line(&outcome))
}

/// What the plan installs, in the order it does. The flag marks what's
/// already loaded in the running game, so only counts from the next start.
fn pending(plan: &Plan) -> Vec<(String, bool)> {
    let mut pending = Vec::new();
    if plan.addon.is_needed() {
        pending.push(("lzshade's add-on".to_owned(), true));
    }
    pending.extend(
        plan.packs
            .iter()
            .filter(|pack| pack.is_needed())
            .filter_map(|pack| {
                let release = pack.release.as_ref()?;
                Some((format!("{} {}", pack.pack.name, release.version), false))
            }),
    );
    pending.extend(
        plan.repos
            .iter()
            .filter(|repo| repo.action.is_needed())
            .map(|repo| (repo.repo.name.clone(), false)),
    );
    if !plan.search_paths.is_empty() {
        pending.push(("ReShade.ini search paths".to_owned(), true));
    }
    if plan.reshade.is_needed() {
        pending.push((format!("ReShade {}", plan.reshade_version), true));
    }
    if plan.d3dcompiler.is_needed() {
        pending.push(("d3dcompiler_47".to_owned(), true));
    }
    pending
}

/// The one-line result the add-on shows in the game and in ReShade's
/// Add-ons tab.
fn result_line(outcome: &Outcome) -> String {
    let mut sentences = Vec::new();
    if !outcome.done.is_empty() {
        sentences.push(format!("Updated {}.", outcome.done.join(", ")));
    }
    if outcome.busy {
        sentences.push(
            "Another lzshade update is already running; leaving this one for next time.".to_owned(),
        );
    } else if !outcome.postponed.is_empty() {
        sentences.push(format!(
            "{} will go in next time the game starts; the check took too long this time.",
            outcome.postponed.join(", ")
        ));
    } else if outcome.hook_skipped {
        sentences
            .push("The on_launch hook didn't run; the check took too long this time.".to_owned());
    }
    if !outcome.deferred.is_empty() {
        sentences.push(format!(
            "Downloading {} in the background for next time.",
            outcome.deferred.join(", ")
        ));
    }
    if sentences.is_empty() {
        "Everything is up to date.".to_owned()
    } else {
        sentences.join(" ")
    }
}

/// Prints a line for the add-on, carrying on if the game has gone away:
/// an install that has started should finish, not stop half-way.
fn say(line: &str) {
    let _ = writeln!(io::stdout(), "{line}");
}

/// Asks the add-on whether lzshade may change the game's files, and waits
/// for the answer.
///
/// The add-on holds ReShade's first shader load while lzshade runs and
/// answers `go`; if lzshade took so long that the add-on let ReShade carry
/// on, it answers `later`, since ReShade may be reading the files. If the
/// add-on isn't on the other end (EOF or a read error, such as when the
/// connection closed after a timeout), this returns `false` so lzshade never
/// mutates shader folders while ReShade may be loading them. Only an
/// interactive terminal (manual testing) goes ahead without asking.
fn may_install() -> bool {
    if io::stdin().is_terminal() {
        return true;
    }
    say(&format!("{CONTROL}install"));
    read_install_permission(io::stdin().lock())
}

fn read_install_permission(mut input: impl io::BufRead) -> bool {
    let mut answer = String::new();
    match input.read_line(&mut answer) {
        Ok(0) | Err(_) => false,
        Ok(_) => answer.trim() == "go",
    }
}

/// Output for the add-on: steps as plain lines, and progress as control
/// lines it draws as a progress bar, at most one per percent.
#[derive(Default)]
struct LaunchReporter {
    last: Cell<Option<u64>>,
}

impl Reporter for LaunchReporter {
    fn step(&self, message: &str) {
        say(&format!("==> {message}"));
    }

    fn progress(&self, done: u64, total: Option<u64>, _unit: Unit) {
        let Some(total) = total.filter(|&total| total > 0) else {
            return;
        };
        let percent = done * 100 / total;
        if self.last.replace(Some(percent)) != Some(percent) {
            say(&format!("{CONTROL}progress {done} {total}"));
        }
    }

    fn progress_done(&self) {
        self.last.set(None);
    }

    fn output(&self, line: &str) {
        // A hook's line that looks like one of lzshade's control lines
        // mustn't be taken for one.
        if line.starts_with(CONTROL) {
            say(&format!(" {line}"));
        } else {
            say(line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_lines() {
        let line = |outcome: Outcome| result_line(&outcome);
        assert_eq!(line(Outcome::default()), "Everything is up to date.");
        assert_eq!(
            line(Outcome {
                done: vec![
                    "gposingway 8.3.1".into(),
                    "ReShade 6.8.0 (from the next start)".into()
                ],
                deferred: vec!["sweetfx".into()],
                ..Outcome::default()
            }),
            "Updated gposingway 8.3.1, ReShade 6.8.0 (from the next start). \
             Downloading sweetfx in the background for next time."
        );
        assert_eq!(
            line(Outcome {
                hook_skipped: true,
                ..Outcome::default()
            }),
            "The on_launch hook didn't run; the check took too long this time."
        );
        assert_eq!(
            line(Outcome {
                busy: true,
                ..Outcome::default()
            }),
            "Another lzshade update is already running; leaving this one for next time."
        );
    }

    #[test]
    fn install_permission_postpones_on_eof_or_later() {
        assert!(read_install_permission(io::Cursor::new("go\n")));
        assert!(read_install_permission(io::Cursor::new("go\r\n")));
        assert!(!read_install_permission(io::Cursor::new("later\n")));
        assert!(!read_install_permission(io::Cursor::new("")));
        struct Broken;
        impl io::Read for Broken {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
            }
        }
        assert!(!read_install_permission(io::BufReader::new(Broken)));
    }
}
