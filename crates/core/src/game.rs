//! Finding the FFXIV install and the Wine prefix it runs in.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Serialize;

/// Where the paths of an install came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    XlCore,
    XlCoreFlatpak,
    Manual,
}

/// A FFXIV install and its Wine prefix.
#[derive(Debug, Clone, Serialize)]
pub struct FfxivInstall {
    pub source: Source,
    /// The "FINAL FANTASY XIV Online" folder, which XIVLauncher calls `GamePath`.
    pub root: PathBuf,
    pub prefix: PathBuf,
}

impl FfxivInstall {
    /// The folder holding `ffxiv_dx11.exe`. ReShade, its ini, shaders and
    /// presets all go here.
    pub fn game_dir(&self) -> PathBuf {
        self.root.join("game")
    }

    pub fn exe(&self) -> PathBuf {
        self.game_dir().join("ffxiv_dx11.exe")
    }

    pub fn system32(&self) -> PathBuf {
        self.prefix.join("drive_c/windows/system32")
    }
}

/// Paths given by the user, which win over anything detected.
#[derive(Debug, Default, Clone)]
pub struct Overrides {
    pub game_path: Option<PathBuf>,
    pub prefix: Option<PathBuf>,
}

/// Finds the install from XIVLauncher.Core's config, applying any overrides.
///
/// This only reads config. It doesn't check that the game folder exists,
/// because it can live on a drive that isn't mounted right now.
pub fn detect(overrides: &Overrides) -> Result<FfxivInstall> {
    if let (Some(root), Some(prefix)) = (&overrides.game_path, &overrides.prefix) {
        return Ok(FfxivInstall {
            source: Source::Manual,
            root: normalize_root(root),
            prefix: prefix.clone(),
        });
    }

    let Some((source, xlcore)) = xlcore_dirs()
        .into_iter()
        .find(|(_, dir)| dir.join("launcher.ini").is_file())
    else {
        bail!(
            "no XIVLauncher.Core config in ~/.xlcore or its Flatpak folder; \
             pass --game-path and --prefix"
        );
    };

    let ini_path = xlcore.join("launcher.ini");
    let text =
        fs::read_to_string(&ini_path).with_context(|| format!("reading {}", ini_path.display()))?;
    let ini = parse_launcher_ini(&text);

    let root = match &overrides.game_path {
        Some(path) => normalize_root(path),
        None => ini
            .get("GamePath")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            // XIVLauncher.Core's default when GamePath was never set.
            .unwrap_or_else(|| xlcore.join("ffxiv")),
    };
    let prefix = overrides
        .prefix
        .clone()
        .unwrap_or_else(|| xlcore.join("wineprefix"));

    Ok(FfxivInstall {
        source,
        root,
        prefix,
    })
}

/// Whether the game is running.
///
/// Wine names each process after its exe and makes `argv[0]` the Windows
/// path, so the game shows up as `ffxiv_dx11.exe` in either. Only those two
/// are checked: a shell or editor that merely mentions the name in its
/// arguments doesn't count.
pub fn is_running() -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        if !name
            .to_str()
            .is_some_and(|pid| pid.bytes().all(|b| b.is_ascii_digit()))
        {
            return false;
        }
        let comm = fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
        let cmdline = fs::read(entry.path().join("cmdline")).unwrap_or_default();
        is_game_process(&comm, &cmdline)
    })
}

const GAME_EXE: &str = "ffxiv_dx11.exe";

/// Checks a process's `/proc/<pid>/comm` and `/proc/<pid>/cmdline`.
fn is_game_process(comm: &str, cmdline: &[u8]) -> bool {
    if comm.trim_end().eq_ignore_ascii_case(GAME_EXE) {
        return true;
    }
    let argv0 = cmdline.split(|&b| b == 0).next().unwrap_or_default();
    let file_name = argv0
        .rsplit(|&b| b == b'\\' || b == b'/')
        .next()
        .unwrap_or_default();
    file_name.eq_ignore_ascii_case(GAME_EXE.as_bytes())
}

/// XIVLauncher.Core config folders to try, in order.
fn xlcore_dirs() -> Vec<(Source, PathBuf)> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    vec![
        (Source::XlCore, home.join(".xlcore")),
        (
            Source::XlCoreFlatpak,
            home.join(".var/app/dev.goats.xivlauncher/data/xlcore"),
        ),
    ]
}

/// Accepts either the game's root folder or its `game` subfolder.
fn normalize_root(path: &Path) -> PathBuf {
    if path.join("ffxiv_dx11.exe").is_file()
        && let Some(parent) = path.parent()
    {
        return parent.to_path_buf();
    }
    path.to_path_buf()
}

/// launcher.ini is flat `Key=Value` lines with no sections.
fn parse_launcher_ini(text: &str) -> HashMap<&str, &str> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), value.trim()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spots_the_game_process() {
        // How Wine presents the game.
        assert!(is_game_process("ffxiv_dx11.exe\n", b""));
        assert!(is_game_process(
            "",
            b"C:\\Program Files\\FFXIV\\game\\ffxiv_dx11.exe\0DEV.TestSID=x\0"
        ));
        assert!(is_game_process("", b"/mnt/games/game/FFXIV_DX11.EXE\0"));
        // Things that only mention it.
        assert!(!is_game_process(
            "zsh\n",
            b"/usr/bin/zsh\0-c\0touch game/ffxiv_dx11.exe\0"
        ));
        assert!(!is_game_process(
            "start.exe\n",
            b"start.exe\0/exec\0ffxiv_dx11.exe\0"
        ));
        assert!(!is_game_process("", b""));
    }

    #[test]
    fn parses_launcher_ini() {
        let ini = parse_launcher_ini(
            "GamePath=/games/FINAL FANTASY XIV Online\nDalamudEnabled=true\nAddons=[]\n",
        );
        assert_eq!(ini["GamePath"], "/games/FINAL FANTASY XIV Online");
        assert_eq!(ini["DalamudEnabled"], "true");
        assert_eq!(ini["Addons"], "[]");
    }

    #[test]
    fn game_dir_is_under_root() {
        let install = FfxivInstall {
            source: Source::Manual,
            root: "/games/ffxiv".into(),
            prefix: "/prefix".into(),
        };
        assert_eq!(install.game_dir(), Path::new("/games/ffxiv/game"));
        assert_eq!(
            install.system32(),
            Path::new("/prefix/drive_c/windows/system32")
        );
    }
}
