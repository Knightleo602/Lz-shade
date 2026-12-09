//! Linux: games run under Wine or Proton.

use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Once;
use std::sync::atomic::{AtomicI32, Ordering};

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

/// The native install (reached through either of its usual paths), the
/// Flatpak and the Snap.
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
        home.join("snap/steam/common/.local/share/Steam"),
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

/// A script started in a process group of its own, so [`ScriptTree::kill`]
/// also stops whatever it starts.
///
/// Its own group also keeps the terminal's Ctrl+C from reaching it, so
/// while it runs, the signals that end lzshade (Ctrl+C, a closed terminal,
/// `kill`) are passed on to the group. Otherwise a script lzshade gave up on
/// that way would keep running with no time limit.
pub struct ScriptTree {
    group: libc::pid_t,
    slot: Option<usize>,
}

/// The process groups of the scripts running now, 0 marking a free slot,
/// for [`pass_on`] to read.
static SCRIPT_GROUPS: [AtomicI32; 64] = [const { AtomicI32::new(0) }; 64];

impl ScriptTree {
    pub fn spawn(command: &mut Command) -> io::Result<(Child, Self)> {
        command.process_group(0);
        pass_signals_on();
        let child = command.spawn()?;
        let group = libc::pid_t::try_from(child.id()).unwrap_or(0);
        let slot = (group > 0)
            .then(|| {
                SCRIPT_GROUPS.iter().position(|slot| {
                    slot.compare_exchange(0, group, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                })
            })
            .flatten();
        Ok((child, Self { group, slot }))
    }

    /// Kills `child`, the script, and everything else in its group.
    pub fn kill(&self, child: &mut Child) {
        if self.group > 0 {
            // SAFETY: kill(2) with a negative pid signals the process group
            // the script leads; it touches no memory of ours.
            unsafe {
                libc::kill(-self.group, libc::SIGKILL);
            }
        }
        let _ = child.kill();
    }
}

impl Drop for ScriptTree {
    fn drop(&mut self) {
        if let Some(slot) = self.slot {
            SCRIPT_GROUPS[slot].store(0, Ordering::SeqCst);
        }
    }
}

/// Has [`pass_on`] handle the signals that end lzshade, except any lzshade
/// was started ignoring (as `nohup` does) or that something else handles.
fn pass_signals_on() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            // SAFETY: both sigaction structs are zeroed, which is valid for
            // them, before use; the handler only makes async-signal-safe
            // calls.
            unsafe {
                let mut current: libc::sigaction = std::mem::zeroed();
                if libc::sigaction(signal, std::ptr::null(), &mut current) != 0
                    || current.sa_sigaction != libc::SIG_DFL
                {
                    continue;
                }
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = pass_on as extern "C" fn(libc::c_int) as libc::sighandler_t;
                action.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                libc::sigaction(signal, &action, std::ptr::null_mut());
            }
        }
    });
}

/// Sends `signal` on to every running script's group, then lets it end
/// lzshade as it would have.
extern "C" fn pass_on(signal: libc::c_int) {
    for slot in &SCRIPT_GROUPS {
        let group = slot.load(Ordering::SeqCst);
        if group > 0 {
            // SAFETY: kill(2) is async-signal-safe and touches no memory
            // of ours.
            unsafe {
                libc::kill(-group, signal);
            }
        }
    }
    // SAFETY: signal(2) and raise(3) are async-signal-safe. The raised
    // signal waits until this handler returns, then takes its default
    // action.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

/// Whether `path` still names the open `file`, rather than a file put in
/// its place after it was deleted.
pub fn same_file(file: &File, path: &Path) -> bool {
    match (file.metadata(), fs::metadata(path)) {
        (Ok(open), Ok(named)) => open.dev() == named.dev() && open.ino() == named.ino(),
        _ => false,
    }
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
