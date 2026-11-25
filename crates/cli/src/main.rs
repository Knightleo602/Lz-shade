use std::cell::Cell;
use std::fs::{self, File};
use std::io::{self, IsTerminal, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use lzshade_core::addon;
use lzshade_core::d3dcompiler::{self, Removal};
use lzshade_core::game::{self, FfxivInstall, Source};
use lzshade_core::install::{self, Action, ApplyOptions, Plan, RepoPlan, ReshadeChoice, Summary};
use lzshade_core::report::{Reporter, Unit};
use lzshade_core::repos::{self, Config, Repo};
use lzshade_core::reshade::{self, Installed};
use lzshade_core::state::State;
use lzshade_core::status::{self, Status};
use lzshade_core::uninstall::{self, Summary as UninstallSummary};
use lzshade_core::wine::DllKind;
use lzshade_core::{fsutil, paths};

/// Lazy ReShade and shader manager for FFXIV on Linux.
#[derive(Parser)]
#[command(name = "lzshade", version, about)]
struct Cli {
    /// The "FINAL FANTASY XIV Online" folder (default: XIVLauncher's GamePath)
    #[arg(long, global = true, value_name = "PATH")]
    game_path: Option<PathBuf>,

    /// The game's Wine prefix (default: XIVLauncher's)
    #[arg(long, global = true, value_name = "PATH")]
    prefix: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show what's installed and what's missing
    Status {
        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Install or bring up to date ReShade, d3dcompiler_47 and gposingway
    Install {
        /// Reinstall ReShade and gposingway even if they're up to date
        #[arg(long)]
        force: bool,

        /// ReShade version to install and keep through updates
        /// (default: the latest on reshade.me)
        #[arg(long, value_name = "VERSION")]
        reshade_version: Option<String>,
    },
    /// Bring an install up to date and repair anything Wine reset
    ///
    /// ReShade stays on the version given to `install --reshade-version`, if
    /// one was. Running `install` without it goes back to the latest.
    Update {
        /// Only show what's out of date; change nothing
        #[arg(long, conflicts_with = "download_only")]
        check: bool,

        /// Download what's out of date without installing it, so the next
        /// update needs no downloads
        #[arg(long)]
        download_only: bool,

        /// Run by lzshade's ReShade add-on as the game starts
        #[arg(long, hide = true, conflicts_with_all = ["check", "download_only"])]
        on_launch: bool,

        /// Where the add-on listens for this run's output
        #[arg(long, hide = true, requires = "on_launch", value_name = "ADDRESS")]
        report_to: Option<SocketAddr>,
    },
    /// Turn updating as the game starts on or off, or show whether it's on
    ///
    /// lzshade's ReShade add-on does the updating, so this works whichever
    /// launcher starts the game. The setting is `[LZSHADE] AutoUpdate` in
    /// ReShade.ini, and ReShade's Add-ons tab has the same switch.
    AutoUpdate {
        #[arg(value_enum)]
        state: Option<OnOff>,
    },
    /// Add, remove or list extra shader repositories from GitHub
    ///
    /// Each repo's Shaders and Textures folders go into the game folder's
    /// lzshade-shaders folder, next to gposingway's, and `update` follows the
    /// repo's latest commit.
    Repo {
        #[command(subcommand)]
        command: RepoCommand,
    },
    /// Take out what lzshade installed and put Wine's d3dcompiler_47 back
    ///
    /// ReShade's files are moved to the game folder's .lzshade-backup folder.
    /// Screenshots are never touched.
    Uninstall {
        /// Delete instead of backing up, and also delete every backup,
        /// lzshade's downloads and ReShade's shader cache
        #[arg(long)]
        purge: bool,

        /// Don't ask before deleting
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum RepoCommand {
    /// Add a repository and install its shaders
    Add {
        /// https://github.com/owner/repo, or just owner/repo
        url: String,

        /// Name for its folder (default: the repository's name in lower case)
        #[arg(long)]
        name: Option<String>,

        /// Branch or tag to follow (default: the repository's default branch)
        #[arg(long)]
        branch: Option<String>,
    },
    /// Remove a repository and delete its shaders from the game folder
    Remove {
        /// The name `lzshade repo list` shows
        name: String,
    },
    /// List the repositories and the commit installed from each
    List,
}

#[derive(Clone, Copy, ValueEnum)]
enum OnOff {
    On,
    Off,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let overrides = game::Overrides {
        game_path: cli.game_path,
        prefix: cli.prefix,
    };

    match cli.command {
        Command::Status { json } => {
            let status = status::collect(game::detect(&overrides)?)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                print_status(&status);
            }
        }
        Command::Install {
            force,
            reshade_version,
        } => {
            let install = game::detect(&overrides)?;
            let options = install::Options {
                force,
                reshade: reshade_version.map_or(ReshadeChoice::Latest, ReshadeChoice::Pin),
            };
            let reporter = TermReporter::new();
            let plan = install::plan(&install, &options, &reporter)?;
            let summary = install::apply(&install, &plan, &ApplyOptions::default(), &reporter)?;
            print_summary(&plan, &summary, &install.game_dir());
        }
        Command::Update {
            on_launch: true,
            report_to,
            ..
        } => {
            let install = game::detect(&overrides)?;
            return match report_to {
                Some(address) => report_on_launch(address, &install),
                None => update_on_launch(&install),
            };
        }
        Command::Update {
            download_only: true,
            ..
        } => {
            let install = game::detect(&overrides)?;
            download_updates(&install)?;
        }
        Command::Update { check, .. } => {
            run_update(&game::detect(&overrides)?, check)?;
        }
        Command::AutoUpdate { state } => {
            let install = game::detect(&overrides)?;
            auto_update(&install, state)?;
        }
        Command::Repo { command } => repo_command(&overrides, command)?,
        Command::Uninstall { purge, yes } => {
            let install = game::detect(&overrides)?;
            let options = uninstall::Options { purge };
            let plan = uninstall::plan(&install, &options)?;
            if plan.is_empty() {
                println!(
                    "lzshade hasn't installed anything in {}; nothing to do.",
                    install.game_dir().display()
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
            let summary = uninstall::run(&install, &plan, &options, &TermReporter::new())?;
            print_uninstall_summary(&summary, &plan, &install.game_dir());
        }
    }
    Ok(())
}

/// `lzshade update [--check]`.
fn run_update(install: &FfxivInstall, check: bool) -> Result<()> {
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
        println!("Run `lzshade update` to install these.");
        return Ok(());
    }
    let summary = install::apply(install, &plan, &ApplyOptions::default(), &reporter)?;
    println!();
    match &summary.backup {
        Some(backup) => println!("Done. Replaced files were moved to {}.", backup.display()),
        None => println!("Done."),
    }
    Ok(())
}

/// `lzshade repo add|remove|list`.
fn repo_command(overrides: &game::Overrides, command: RepoCommand) -> Result<()> {
    let mut config = Config::load()?;
    match command {
        RepoCommand::Add { url, name, branch } => {
            let repo = Repo::new(&url, name.as_deref(), branch.as_deref())?;
            if let Some(existing) = config.find(&repo.name) {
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
            let commit = repos::latest_commit(&repo)?;
            let zip = repos::fetch(&repo, &commit, &TermReporter::new())?;
            repos::check_layout(&zip, &repo.name)?;
            config.repos.push(repo.clone());
            config.save()?;
            println!(
                "Added {} as {} ({}, commit {}).",
                repo.url(),
                repo.name,
                repo.branch
                    .as_deref()
                    .map_or("default branch".to_owned(), |b| format!("branch {b}")),
                repos::short(&commit)
            );

            let install = game::detect(overrides)?;
            let installed_here = State::load()?
                .game_dir
                .is_some_and(|dir| fsutil::same_path(&dir, &install.game_dir()));
            if !installed_here {
                println!("`lzshade install` installs it along with everything else.");
            } else if game::is_running() {
                println!(
                    "It goes in the next time the game starts, or run `lzshade update` once the game is closed."
                );
            } else {
                run_update(&install, false)?;
            }
        }
        RepoCommand::Remove { name } => {
            let Some(index) = config.repos.iter().position(|repo| repo.name == name) else {
                bail!("there's no repo called {name}; `lzshade repo list` shows them");
            };
            let repo = config.repos.remove(index);
            config.save()?;
            if let Ok(install) = game::detect(overrides) {
                repos::remove_files(&install.game_dir(), &repo.name)?;
            }
            let mut state = State::load()?;
            if state.repos.remove(&repo.name).is_some() {
                state.save()?;
            }
            println!("Removed {} ({}) and its shaders.", repo.name, repo.url());
        }
        RepoCommand::List => {
            if config.repos.is_empty() {
                println!("No extra shader repositories. `lzshade repo add <github url>` adds one.");
                return Ok(());
            }
            let state = State::load()?;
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

/// `lzshade update --on-launch --report-to <address>`: connects back to the
/// add-on and runs the update with its output going there.
///
/// Wine starts Linux programs from the game with nothing on stdout, so the
/// add-on listens on a loopback port instead. Running the update as a child
/// with the connection as its stdout sends everything it prints, and the
/// connection closes when it's done, crash or not.
///
/// Steam's `LD_PRELOAD` (its overlay, in 32 and 64-bit) is dropped for the
/// child: lzshade doesn't need the overlay, and the loader's complaint about
/// the 32-bit copy would otherwise end up in ReShade.log.
fn report_on_launch(address: SocketAddr, install: &FfxivInstall) -> Result<()> {
    let Ok(stream) = TcpStream::connect_timeout(&address, Duration::from_secs(5)) else {
        // The add-on stopped waiting; update anyway, unheard.
        return update_on_launch(install);
    };
    let exe = std::env::current_exe().context("finding the lzshade binary")?;
    let status = Process::new(exe)
        .arg("--game-path")
        .arg(&install.root)
        .arg("--prefix")
        .arg(&install.prefix)
        .args(["update", "--on-launch"])
        .env_remove("LD_PRELOAD")
        // The add-on answers on the same connection; see `may_install`.
        .stdin(Stdio::from(OwnedFd::from(stream.try_clone()?)))
        .stdout(Stdio::from(OwnedFd::from(stream.try_clone()?)))
        .stderr(Stdio::from(OwnedFd::from(stream)))
        .status()
        .context("running the update")?;
    std::process::exit(status.code().unwrap_or(1));
}

/// `lzshade update --on-launch`, run by the add-on inside the starting game.
///
/// The add-on holds ReShade's first shader load until this finishes, so
/// the shaders ReShade loads are the updated ones. Everything printed ends
/// up in ReShade.log, and the last line is shown in the game and in the
/// add-on's entry in ReShade's Add-ons tab. Only what's already downloaded
/// is installed, so the game is only held up for a few seconds; the rest
/// downloads in the background and goes in at the next start.
fn update_on_launch(install: &FfxivInstall) -> Result<()> {
    // Wine passes paths through its dosdevices links; resolve them so
    // they match what install recorded.
    let install = FfxivInstall {
        root: install.root.canonicalize().unwrap_or(install.root.clone()),
        prefix: install
            .prefix
            .canonicalize()
            .unwrap_or(install.prefix.clone()),
        ..install.clone()
    };
    let reporter = LaunchReporter::default();
    let result = (|| -> Result<String> {
        let mut plan = install::plan_launch(&install, &reporter)?;
        print_plan(&plan);
        if plan.is_up_to_date() {
            return Ok("Everything is up to date.".to_owned());
        }
        let deferred = plan.defer_uncached();
        if !deferred.is_empty() {
            start_background_download(&install)?;
        }
        let mut done = Vec::new();
        let mut postponed = Vec::new();
        if !plan.is_up_to_date() {
            // In the order apply installs them. The flag marks what's
            // already loaded in the running game, so only counts from the
            // next start.
            let mut pending = Vec::new();
            if plan.addon.is_needed() {
                pending.push(("lzshade's add-on".to_owned(), true));
            }
            if plan.gposingway.is_needed() {
                pending.push((format!("gposingway {}", plan.gposingway_version), false));
            }
            pending.extend(
                plan.repos
                    .iter()
                    .filter(|repo| repo.action.is_needed())
                    .map(|repo| (repo.repo.name.clone(), false)),
            );
            if plan.reshade.is_needed() {
                pending.push((format!("ReShade {}", plan.reshade_version), true));
            }
            if plan.d3dcompiler.is_needed() {
                pending.push(("d3dcompiler_47".to_owned(), true));
            }

            if may_install() {
                install::apply(
                    &install,
                    &plan,
                    &ApplyOptions { from_game: true },
                    &reporter,
                )?;
                done = pending
                    .into_iter()
                    .map(|(name, next_start)| {
                        if next_start {
                            format!("{name} (from the next start)")
                        } else {
                            name
                        }
                    })
                    .collect();
            } else {
                postponed = pending.into_iter().map(|(name, _)| name).collect();
            }
        }
        Ok(launch_result(&done, &postponed, &deferred))
    })();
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

/// The one-line result the add-on shows in the game and in ReShade's
/// Add-ons tab.
fn launch_result(done: &[String], postponed: &[String], deferred: &[String]) -> String {
    let mut sentences = Vec::new();
    if !done.is_empty() {
        sentences.push(format!("Updated {}.", done.join(", ")));
    }
    if !postponed.is_empty() {
        sentences.push(format!(
            "{} will go in next time the game starts; the check took too long this time.",
            postponed.join(", ")
        ));
    }
    if !deferred.is_empty() {
        sentences.push(format!(
            "Downloading {} in the background for next time.",
            deferred.join(", ")
        ));
    }
    if sentences.is_empty() {
        "Everything is up to date.".to_owned()
    } else {
        sentences.join(" ")
    }
}

/// Lines starting with this are for the add-on, not for people.
const CONTROL: &str = "@lzshade:";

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
/// on, it answers `later`, since ReShade may be reading the files. With
/// nobody listening (stdin is a terminal), or the add-on hanging up because
/// the game closed, nothing is reading them, so it goes ahead.
fn may_install() -> bool {
    if io::stdin().is_terminal() {
        return true;
    }
    say(&format!("{CONTROL}install"));
    let mut answer = String::new();
    match io::stdin().read_line(&mut answer) {
        Ok(0) | Err(_) => true,
        Ok(_) => answer.trim() != "later",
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
}

/// Starts `lzshade update --download-only` detached from the game, logging
/// to `download.log` in lzshade's data folder.
fn start_background_download(install: &FfxivInstall) -> Result<()> {
    if download_running()? {
        println!("A download is already running in the background.");
        return Ok(());
    }
    let log_path = paths::data_dir()?.join("download.log");
    let log =
        File::create(&log_path).with_context(|| format!("creating {}", log_path.display()))?;
    let exe = std::env::current_exe().context("finding the lzshade binary")?;
    Process::new(exe)
        .arg("--game-path")
        .arg(&install.root)
        .arg("--prefix")
        .arg(&install.prefix)
        .args(["update", "--download-only"])
        .env_remove("LD_PRELOAD")
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        // Its own process group, so it isn't caught up in the game's.
        .process_group(0)
        .spawn()
        .context("starting the background download")?;
    Ok(())
}

/// The lock a background download holds, so two never run at once.
fn download_lock() -> Result<File> {
    let dir = paths::data_dir()?;
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("download.lock");
    File::create(&path).with_context(|| format!("opening {}", path.display()))
}

fn download_running() -> Result<bool> {
    Ok(download_lock()?.try_lock().is_err())
}

/// `lzshade update --download-only`.
fn download_updates(install: &FfxivInstall) -> Result<()> {
    let lock = download_lock()?;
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
    println!("Downloaded. `lzshade update`, or the next game start, installs it.");
    Ok(())
}

/// `lzshade auto-update [on|off]`.
fn auto_update(install: &FfxivInstall, state: Option<OnOff>) -> Result<()> {
    let game_dir = install.game_dir();
    if !game_dir.join("ReShade.ini").is_file() {
        bail!(
            "there's no ReShade.ini in {}; run `lzshade install` first",
            game_dir.display()
        );
    }
    if let Some(state) = state {
        // ReShade keeps its settings in memory and saves them back, which
        // would undo a change made underneath it.
        if game::is_running() {
            bail!(
                "FFXIV is running; use the switch in ReShade's Add-ons tab, or close the game first"
            );
        }
        addon::set_auto_update(&game_dir, matches!(state, OnOff::On))?;
    }
    let on = addon::auto_update(&game_dir)?.unwrap_or(false);
    println!(
        "{}",
        if on {
            "Updates run each time the game starts."
        } else {
            "The game starts without checking for updates. `lzshade update` still works."
        }
    );
    if !addon::is_installed(&game_dir) {
        println!();
        println!("{}", addon_missing_note());
    }
    Ok(())
}

/// Why lzshade's add-on isn't in the game folder, and what to do.
fn addon_missing_note() -> &'static str {
    if addon::EMBEDDED.is_some() {
        "lzshade's ReShade add-on isn't in the game folder yet; `lzshade update` puts it there."
    } else {
        "This lzshade was built without its ReShade add-on, so nothing updates at game start. \
         Install mingw-w64-gcc and rebuild lzshade."
    }
}

/// Asks a yes/no question on the terminal; anything but yes means no.
fn confirm(question: &str) -> Result<bool> {
    if !io::stdin().is_terminal() {
        bail!("not asking for confirmation without a terminal; pass --yes to go ahead");
    }
    print!("{question} [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn print_uninstall_summary(summary: &UninstallSummary, plan: &uninstall::Plan, game_dir: &Path) {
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
        if plan.foreign_dxgi {
            row("dxgi.dll", "left alone: it isn't ReShade");
        }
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
    for dir in &plan.purge_dirs {
        row("deleted", &dir.display().to_string());
    }

    if game_dir.join("gposingway-screenshots").is_dir() {
        println!();
        println!("Screenshots in gposingway-screenshots were left in the game folder.");
    }
    if !plan.purge_dirs.is_empty() {
        return;
    }
    let backups = fsutil::dir_size(&game_dir.join(fsutil::BACKUP_DIR));
    let data = paths::data_dir().map_or(0, |dir| fsutil::dir_size(&dir));
    if backups + data > 0 {
        println!();
        println!(
            "Backups and lzshade's downloads still take {}; `lzshade uninstall --purge` deletes them.",
            megabytes(backups + data)
        );
    }
}

/// Prints steps to stdout and a single redrawn progress line to stderr.
struct TermReporter {
    tty: bool,
    /// Last number drawn, to skip redraws that wouldn't change anything.
    last: Cell<Option<u64>>,
}

impl TermReporter {
    fn new() -> Self {
        Self {
            tty: io::stderr().is_terminal(),
            last: Cell::new(None),
        }
    }
}

impl Reporter for TermReporter {
    fn step(&self, message: &str) {
        println!("==> {message}");
    }

    fn progress(&self, done: u64, total: Option<u64>, unit: Unit) {
        if !self.tty {
            return;
        }
        let percent = total.filter(|&t| t > 0).map(|t| done * 100 / t);
        let key = percent.unwrap_or(done >> 20);
        if self.last.get() == Some(key) {
            return;
        }
        self.last.set(Some(key));

        let amount = match unit {
            Unit::Bytes => format!(
                "{} / {}",
                megabytes(done),
                total.map_or("?".into(), megabytes)
            ),
            Unit::Files => format!(
                "{done} / {} files",
                total.map_or("?".into(), |t| t.to_string())
            ),
        };
        match percent {
            Some(percent) => eprint!("\r    {percent:>3}%  {amount}    "),
            None => eprint!("\r    {amount}    "),
        }
        let _ = io::stderr().flush();
    }

    fn progress_done(&self) {
        if self.tty && self.last.take().is_some() {
            eprintln!();
        }
    }
}

fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

/// What `lzshade update` is about to do, one row per part.
fn print_plan(plan: &Plan) {
    row(
        "d3dcompiler_47",
        match plan.d3dcompiler {
            Action::Keep if plan.other_prefix => {
                "left alone: lzshade installed into another Wine prefix"
            }
            Action::Keep => "native DLL in place",
            Action::Repair => "replaced since the last install; will reinstall the native DLL",
            _ => "will install the native DLL",
        },
    );

    let version = &plan.reshade_version;
    let reshade = describe(
        &plan.reshade,
        version,
        "dxgi.dll is missing or isn't ReShade",
    );
    row(
        "ReShade",
        &match (
            &plan.reshade,
            plan.reshade_pinned,
            plan.reshade_latest.as_deref(),
        ) {
            (_, false, _) => reshade,
            (Action::Keep, true, Some(latest)) if latest != version => format!(
                "{version}, pinned (the latest is {latest}; `lzshade install` switches to it)"
            ),
            (Action::Keep, true, _) => format!("{version}, pinned"),
            (_, true, _) => format!("{reshade} (pinned)"),
        },
    );
    row(
        "gposingway",
        &describe(
            &plan.gposingway,
            &plan.gposingway_version,
            "shader or preset folder missing",
        ),
    );
    if plan.write_ini {
        row("ReShade.ini", "missing; will write gposingway's");
    }
    match plan.addon {
        Action::Keep => {}
        Action::Install => row("auto-update", "will install lzshade's ReShade add-on"),
        _ => row("auto-update", "will update lzshade's ReShade add-on"),
    }
    for repo in &plan.repos {
        row(&repo.repo.name, &describe_repo(repo));
    }
    if plan.repo_search_paths {
        row("search paths", "will add lzshade-shaders to ReShade.ini");
    }
}

/// One shader repository's row in a plan, with short commits.
fn describe_repo(repo: &RepoPlan) -> String {
    let (Some(commit), None) = (&repo.commit, &repo.error) else {
        return format!(
            "couldn't check, left as it is: {}",
            repo.error.as_deref().unwrap_or("no commit")
        );
    };
    let action = match &repo.action {
        Action::Change { from } => Action::Change {
            from: from.as_deref().map(|c| repos::short(c).to_owned()),
        },
        other => other.clone(),
    };
    describe(&action, repos::short(commit), "its folder is missing")
}

/// One part of a plan. `repair_reason` says what went missing.
fn describe(action: &Action, version: &str, repair_reason: &str) -> String {
    match action {
        Action::Keep => format!("{version}, up to date"),
        Action::Install => format!("will install {version}"),
        Action::Change { from } => format!(
            "{} → {version}",
            from.as_deref().unwrap_or("unknown version")
        ),
        Action::Repair => format!("{repair_reason}; will reinstall {version}"),
        Action::Reinstall => format!("will reinstall {version}"),
    }
}

fn print_summary(plan: &Plan, summary: &Summary, game_dir: &Path) {
    println!();
    println!("Done.");
    let pinned = if plan.reshade_pinned {
        ", pinned for updates"
    } else {
        ""
    };
    row(
        "ReShade",
        &if plan.reshade.is_needed() {
            format!("{} installed as dxgi.dll{pinned}", plan.reshade_version)
        } else {
            format!("{} (already up to date{pinned})", plan.reshade_version)
        },
    );
    row(
        "d3dcompiler_47",
        &match &summary.d3dcompiler {
            d3dcompiler::Outcome::AlreadyNative => "native DLL already in place".to_owned(),
            d3dcompiler::Outcome::Installed { backup: None } => {
                "native DLL installed in system32".to_owned()
            }
            d3dcompiler::Outcome::Installed {
                backup: Some(backup),
            } => format!(
                "native DLL installed; Wine's copy saved to {}",
                backup.display()
            ),
        },
    );
    row(
        "gposingway",
        &if plan.gposingway.is_needed() {
            format!(
                "{} ({} files)",
                plan.gposingway_version, summary.files_extracted
            )
        } else {
            format!("{} (already up to date)", plan.gposingway_version)
        },
    );
    row(
        "ReShade.ini",
        if summary.wrote_ini {
            "written from gposingway"
        } else {
            "kept the existing file"
        },
    );
    for repo in &plan.repos {
        if repo.error.is_some() {
            row(&repo.repo.name, &describe_repo(repo));
        }
    }
    if !summary.repos_installed.is_empty() {
        row("repos", &summary.repos_installed.join(", "));
    }
    if let Some(backup) = &summary.backup {
        row("old files", &format!("moved to {}", backup.display()));
    }
    row(
        "auto-update",
        &match addon::auto_update(game_dir) {
            _ if addon::EMBEDDED.is_none() => "not available (built without the add-on)".to_owned(),
            Ok(Some(true)) => {
                "on: each game start checks for updates (`lzshade auto-update off` stops it)"
                    .to_owned()
            }
            _ => "off (`lzshade auto-update on` turns it on)".to_owned(),
        },
    );
    if addon::EMBEDDED.is_none() {
        println!();
        println!("{}", addon_missing_note());
    }

    println!();
    let key = fs::read_to_string(game_dir.join("ReShade.ini"))
        .ok()
        .and_then(|text| reshade::overlay_key(&text));
    match key {
        Some(key) => println!("Start the game. {key} opens ReShade's menu."),
        None => println!("Start the game."),
    }
}

fn print_status(status: &Status) {
    let install = &status.install;
    println!(
        "FFXIV (from {})",
        match install.source {
            Source::XlCore => "XIVLauncher.Core",
            Source::XlCoreFlatpak => "XIVLauncher.Core Flatpak",
            Source::Manual => "command-line paths",
        }
    );
    row("game folder", &install.game_dir().display().to_string());
    row("wine prefix", &install.prefix.display().to_string());
    println!();

    row(
        "d3dcompiler_47",
        match status.d3dcompiler {
            DllKind::Native => "native DLL in system32 (good)",
            DllKind::WineBuiltin | DllKind::WinePlaceholder => {
                "Wine's own copy; ReShade needs the native DLL"
            }
            DllKind::Missing => "missing from system32",
        },
    );
    row(
        "gposingway",
        &status
            .gposingway_version
            .as_deref()
            .map_or("not installed by lzshade".to_owned(), |v| {
                format!("{v} (installed by lzshade)")
            }),
    );

    let Some(game) = &status.game else {
        row(
            "game files",
            "game folder not found (is its drive mounted?)",
        );
        return;
    };
    if !game.exe_found {
        row("game files", "ffxiv_dx11.exe not found in the game folder");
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
    row("shaders", present(game.shaders_dir));
    row("presets", present(game.presets_dir));
    row(
        "auto-update",
        match (game.lzshade_addon, game.auto_update) {
            (false, _) => "off: lzshade's add-on isn't installed",
            (true, Some(true)) => "on, at each game start",
            (true, _) => "off (`lzshade auto-update on` turns it on)",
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
}

fn row(label: &str, value: &str) {
    println!("  {label:<16}{value}");
}

fn present(found: bool) -> &'static str {
    if found { "present" } else { "missing" }
}
