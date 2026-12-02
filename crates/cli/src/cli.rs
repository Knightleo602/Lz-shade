//! The command line, as clap parses it.

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

/// Lazy ReShade and shader manager for games on Linux (Wine and Proton) and
/// Windows.
#[derive(Parser)]
#[command(name = "lzshade", version, about)]
pub struct Cli {
    /// The game to work on, by the id `lzshade game list` shows (default:
    /// the only game, or for `status` and `update` every installed game)
    #[arg(long, short, global = true, value_name = "ID", env = "LZSHADE_GAME")]
    pub game: Option<String>,

    /// The game's folder (default: what the game's file finds)
    #[arg(long, global = true, value_name = "PATH")]
    pub game_path: Option<PathBuf>,

    /// The game's Wine prefix (default: what the game's file finds)
    #[arg(long, global = true, value_name = "PATH")]
    pub prefix: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Add, remove or list the games lzshade looks after
    ///
    /// Each game has a YAML file in lzshade's games folder (`game list` shows
    /// each one) saying how to find it and what it gets: shader packs and
    /// repos, ReShade.ini settings, and scripts run around updates and as the
    /// game starts.
    ///
    /// `game add --game-path <folder>` or `game add --steam <app>` writes one
    /// for any game. `game add <id>` copies a ready-made file lzshade ships
    /// (like `ffxiv`), and with a place as well, uses that file at that place.
    Game {
        #[command(subcommand)]
        command: GameCommand,
    },
    /// Show what's installed and what's missing
    Status {
        /// Print JSON instead of text
        #[arg(long)]
        json: bool,
    },
    /// Install or bring up to date ReShade and the shaders (and in a Wine
    /// prefix, d3dcompiler_47)
    Install {
        /// Reinstall ReShade and the shaders even if they're up to date, and
        /// put ReShade in place of another DLL under its name (backing that
        /// one up)
        #[arg(long)]
        force: bool,

        /// ReShade version to install and keep through updates
        /// (default: the latest on reshade.me)
        #[arg(long, value_name = "VERSION")]
        reshade_version: Option<String>,
    },
    /// Bring installs up to date and repair anything Wine reset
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
    /// They're kept in the game's file. Each repo's Shaders and Textures
    /// folders go into the game folder's lzshade-shaders folder, and
    /// `update` follows the repo's latest commit.
    Repo {
        #[command(subcommand)]
        command: RepoCommand,
    },
    /// List, restore or clear the backups of what lzshade replaced
    ///
    /// Each install, update or uninstall that replaces something keeps a
    /// backup in the game folder's .lzshade-backup folder (the newest three):
    /// ReShade's DLL, presets and other files you may have edited, and
    /// files you added to a pack's folders. Restoring one backs up what it
    /// replaces first, so restoring again puts that back.
    Backup {
        #[command(subcommand)]
        command: BackupCommand,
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
pub enum GameCommand {
    /// Add a game: by an id lzshade ships a file for (`ffxiv`), from a
    /// folder (`--game-path`, with `--prefix` on Linux), or from Steam
    /// (`--steam`); an id with a folder or Steam uses that game's file there
    Add {
        /// A short name for it on the command line, such as `relink`, and
        /// its file's name. An id lzshade ships a file for (`ffxiv`) uses
        /// that file. Optional with --game-path or --steam (default: made
        /// from the game's name)
        id: Option<String>,

        /// Its Steam app id, or part of its name as Steam shows it
        #[arg(long, value_name = "APP")]
        steam: Option<String>,

        /// The game's exe, relative to its folder (default: the one that
        /// uses Direct3D 9–12 or OpenGL); with --game-path or --steam
        #[arg(long, value_name = "PATH")]
        exe: Option<PathBuf>,

        /// What to call it in messages (default: its name on Steam, or its
        /// folder's name); with --game-path or --steam
        #[arg(long)]
        name: Option<String>,

        /// The game's graphics API, written into its file (default: what
        /// lzshade installed for before, else read from the exe); with
        /// --game-path or --steam
        #[arg(long, value_enum)]
        api: Option<ApiArg>,

        /// Whether the game is 32 or 64-bit, written into its file (default:
        /// what lzshade installed for before, else read from the exe); with
        /// --game-path or --steam
        #[arg(long, value_enum)]
        bits: Option<BitsArg>,
    },
    /// Stop looking after a game and delete its file (uninstall from it first)
    Remove {
        /// The id `lzshade game list` shows
        id: String,
    },
    /// List the games, their files, and what lzshade has installed into each
    List,
}

#[derive(Subcommand)]
pub enum BackupCommand {
    /// List the game's backups, newest first
    List,
    /// Put a backup back into the game folder (default: the newest)
    Restore {
        /// The name `lzshade backup list` shows
        name: Option<String>,
    },
    /// Delete all of the game's backups
    Clear {
        /// Don't ask before deleting
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Subcommand)]
pub enum RepoCommand {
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

/// A graphics API, as game files write it.
#[derive(Clone, Copy, ValueEnum)]
pub enum ApiArg {
    /// Direct3D 10, 11 or 12
    Dxgi,
    /// Direct3D 9
    D3d9,
    Opengl,
    Vulkan,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum BitsArg {
    #[value(name = "32")]
    Bits32,
    #[value(name = "64")]
    Bits64,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum OnOff {
    On,
    Off,
}
