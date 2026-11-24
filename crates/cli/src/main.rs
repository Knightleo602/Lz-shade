use std::cell::Cell;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use lzshade_core::d3dcompiler;
use lzshade_core::game::{self, Source};
use lzshade_core::install::{self, Summary};
use lzshade_core::report::{Reporter, Unit};
use lzshade_core::reshade::{self, Installed};
use lzshade_core::status::{self, Status};
use lzshade_core::wine::DllKind;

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
    /// Remove everything lzshade installed (not implemented yet)
    Uninstall,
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
        Command::Update | Command::Uninstall => {
            bail!("not implemented yet; see the roadmap in README.md")
        }
    }
    Ok(())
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

fn print_summary(summary: &Summary, game_dir: &std::path::Path) {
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
