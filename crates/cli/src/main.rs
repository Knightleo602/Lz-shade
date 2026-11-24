use std::cell::Cell;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use lzshade_core::d3dcompiler::{self, Removal};
use lzshade_core::game::{self, Source};
use lzshade_core::install::{self, Summary};
use lzshade_core::report::{Reporter, Unit};
use lzshade_core::reshade::{self, Installed};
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

        /// ReShade version to install (default: the latest on reshade.me)
        #[arg(long, value_name = "VERSION")]
        reshade_version: Option<String>,
    },
    /// Update everything and repair anything Wine reset (not implemented yet)
    Update,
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
                reshade_version,
            };
            let summary = install::run(&install, &options, &TermReporter::new())?;
            print_summary(&summary, &install.game_dir());
        }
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
        Command::Update => {
            bail!("not implemented yet; running `lzshade install` again updates for now")
        }
    }
    Ok(())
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

fn print_summary(summary: &Summary, game_dir: &Path) {
    println!();
    println!("Done.");
    row(
        "ReShade",
        &if summary.reshade_changed {
            format!("{} installed as dxgi.dll", summary.reshade_version)
        } else {
            format!("{} (already up to date)", summary.reshade_version)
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
        &if summary.gposingway_changed {
            format!(
                "{} ({} files)",
                summary.gposingway_version, summary.files_extracted
            )
        } else {
            format!("{} (already up to date)", summary.gposingway_version)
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
    if let Some(backup) = &summary.backup {
        row("old files", &format!("moved to {}", backup.display()));
    }

    println!();
    let key = fs::read_to_string(game_dir.join("ReShade.ini"))
        .ok()
        .and_then(|text| reshade::overlay_key(&text));
    match key {
        Some(key) => println!("Start the game through XIVLauncher. {key} opens ReShade's menu."),
        None => println!("Start the game through XIVLauncher."),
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
                    "{} (dxgi.dll)",
                    version.as_deref().unwrap_or("unknown version")
                )
            }
        },
    );
    row("ReShade.ini", present(game.reshade_ini));
    row("shaders", present(game.shaders_dir));
    row("presets", present(game.presets_dir));
    row(
        "add-ons",
        &if game.addons.is_empty() {
            "none".to_owned()
        } else {
            game.addons.join(", ")
        },
    );
}

fn row(label: &str, value: &str) {
    println!("  {label:<16}{value}");
}

fn present(found: bool) -> &'static str {
    if found { "present" } else { "missing" }
}
