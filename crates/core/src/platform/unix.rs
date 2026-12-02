//! Linux: games run under Wine or Proton.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use anyhow::{Context, Result};

pub const GAMES_RUN_IN_WINE: bool = true;

pub const SHELL: &[&str] = super::Os::Linux.default_shell();

/// Linux keeps the first 15 bytes of a process's name in `/proc/<pid>/comm`.
const COMM_LEN: usize = 15;

/// Whether a process running `exe_name` exists.
///
/// Wine names each process after its exe and makes `argv[0]` the Windows
/// path, so the game shows up under its exe's name in either. Only those two
/// are checked: a shell or editor that merely mentions the name in its
/// arguments doesn't count.
pub fn is_running(exe_name: &str) -> bool {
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
        is_game_process(exe_name, &comm, &cmdline)
    })
}

/// Checks a process's `/proc/<pid>/comm` and `/proc/<pid>/cmdline`.
fn is_game_process(exe_name: &str, comm: &str, cmdline: &[u8]) -> bool {
    if exe_name.is_empty() {
        return false;
    }
    let comm = comm.trim_end();
    let short = &exe_name.as_bytes()[..exe_name.len().min(COMM_LEN)];
    if !comm.is_empty() && comm.as_bytes().eq_ignore_ascii_case(short) {
        return true;
    }
    let argv0 = cmdline.split(|&b| b == 0).next().unwrap_or_default();
    let file_name = argv0
        .rsplit(|&b| b == b'\\' || b == b'/')
        .next()
        .unwrap_or_default();
    file_name.eq_ignore_ascii_case(exe_name.as_bytes())
}

/// The native install (reached through either of its usual paths) and the
/// Flatpak.
pub fn steam_roots() -> Vec<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    vec![
        home.join(".local/share/Steam"),
        home.join(".steam/steam"),
        home.join(".steam/root"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        home.join(".var/app/com.valvesoftware.Steam/data/Steam"),
    ]
}

pub fn make_executable(path: &Path) -> Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("making {} executable", path.display()))
}

/// Its own process group, so it isn't caught up in the game's.
pub fn detach(command: &mut Command) {
    command.process_group(0);
}

/// Starts `command` in a process group of its own, so [`kill_tree`] also
/// stops whatever it starts.
pub fn own_process_group(command: &mut Command) {
    command.process_group(0);
}

/// Kills `child` and, when it was started with [`own_process_group`],
/// everything else in its process group.
pub fn kill_tree(child: &mut Child) {
    if let Ok(group) = libc::pid_t::try_from(child.id()) {
        // SAFETY: kill(2) with a negative pid signals the process group
        // `child` leads; it touches no memory of ours.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

/// Nothing to do: Rust opens files close-on-exec, so children only get the
/// stdio they're given.
pub fn keep_stdio_private() {}

/// `%TEMP%\ReShade` for each user in the prefix.
pub fn reshade_cache_dirs(prefix: Option<&Path>) -> Vec<PathBuf> {
    let Some(Ok(users)) = prefix.map(|prefix| fs::read_dir(prefix.join("drive_c/users"))) else {
        return Vec::new();
    };
    users
        .flatten()
        .map(|user| user.path().join("AppData/Local/Temp/ReShade"))
        .filter(|dir| dir.is_dir())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spots_the_game_process() {
        let exe = "ffxiv_dx11.exe";
        // How Wine presents the game.
        assert!(is_game_process(exe, "ffxiv_dx11.exe\n", b""));
        assert!(is_game_process(
            exe,
            "",
            b"C:\\Program Files\\FFXIV\\game\\ffxiv_dx11.exe\0DEV.TestSID=x\0"
        ));
        assert!(is_game_process(
            exe,
            "",
            b"/mnt/games/game/FFXIV_DX11.EXE\0"
        ));
        // Things that only mention it.
        assert!(!is_game_process(
            exe,
            "zsh\n",
            b"/usr/bin/zsh\0-c\0touch game/ffxiv_dx11.exe\0"
        ));
        assert!(!is_game_process(
            exe,
            "start.exe\n",
            b"start.exe\0/exec\0ffxiv_dx11.exe\0"
        ));
        assert!(!is_game_process(exe, "", b""));
    }

    #[test]
    fn matches_long_names_cut_short_in_comm() {
        let relink = "granblue_fantasy_relink.exe";
        assert!(is_game_process(relink, "granblue_fantas\n", b""));
        assert!(is_game_process(
            relink,
            "",
            b"Z:\\mnt\\games\\Granblue Fantasy Relink\\granblue_fantasy_relink.exe\0"
        ));
        assert!(!is_game_process(relink, "granblue\n", b""));
    }
}
