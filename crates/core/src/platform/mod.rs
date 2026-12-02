//! What differs between Linux and Windows, behind one interface, so the
//! rest of lzshade doesn't need `cfg` of its own.
//!
//! On Linux, games run in Wine or Proton prefixes, and lzshade looks after
//! the prefix's d3dcompiler_47 too. On Windows there's no prefix: Windows
//! ships d3dcompiler_47 itself, and the game runs as it is.
//!
//! Each platform module provides:
//!
//! - `GAMES_RUN_IN_WINE`: whether games need a Wine prefix
//! - `SHELL`: the program and arguments a game file's scripts run with,
//!   the script going last
//! - `is_running(exe_name)`: whether a process of that exe is running
//! - `steam_roots()`: Steam's own folders, to read its library list from
//! - `make_executable(path)`: lets a copied binary run
//! - `detach(command)`: keeps a background process apart from the game
//! - `ScriptTree`: starts a script so that, if it runs too long, it can be
//!   stopped along with whatever it started
//! - `same_file(file, path)`: whether a path still names an open file
//! - `keep_stdio_private()`: stops processes lzshade starts from holding on
//!   to its stdin and stdout, which the add-on waits on
//! - `reshade_cache_dirs(prefix)`: where ReShade keeps compiled shaders

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// The systems game and pack files can have a block of settings for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Linux,
    Windows,
}

impl Os {
    /// The system lzshade was built for.
    pub const CURRENT: Os = if cfg!(windows) {
        Os::Windows
    } else {
        Os::Linux
    };

    /// Every system, for checking each one's block.
    pub const ALL: [Os; 2] = [Os::Linux, Os::Windows];

    /// What runs game and pack files' scripts there unless a file's `shell`
    /// says otherwise: the program and arguments, the script going last.
    pub const fn default_shell(self) -> &'static [&'static str] {
        match self {
            Os::Linux => &["sh", "-c"],
            // Windows PowerShell, which every Windows 10 and 11 install has.
            Os::Windows => &[
                "powershell.exe",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
            ],
        }
    }

    /// Its block's key in game and pack files.
    pub fn key(self) -> &'static str {
        match self {
            Os::Linux => "linux",
            Os::Windows => "windows",
        }
    }
}

/// lzshade's binary name, as the add-on runs it.
pub const BINARY_NAME: &str = if cfg!(windows) {
    "lzshade.exe"
} else {
    "lzshade"
};

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::path::Path;
    use std::process::Command;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    /// A script that starts a process through one that exits at once, so the
    /// process outlives its parent, then waits. The process makes `started`,
    /// then `done` two seconds later.
    fn orphan_maker(started: &Path, done: &Path) -> Command {
        #[cfg(unix)]
        {
            let mut command = Command::new("sh");
            command.args([
                "-c",
                &format!(
                    "(sh -c \"touch '{}'; sleep 2; touch '{}'\" &); sleep 30",
                    started.display(),
                    done.display()
                ),
            ]);
            command
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let mut command = Command::new("cmd");
            command.raw_arg(format!(
                "/c cmd /c start \"\" /b powershell -NoProfile -NonInteractive -Command \
                 \"Set-Content -LiteralPath '{}' -Value x; Start-Sleep 2; \
                 Set-Content -LiteralPath '{}' -Value x\" & ping -n 30 127.0.0.1 >nul",
                started.display(),
                done.display()
            ));
            command
        }
    }

    #[test]
    fn a_killed_script_takes_processes_that_outlived_their_parent_with_it() {
        let dir = std::env::temp_dir().join(format!("lzshade-test-tree-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (started, done) = (dir.join("started"), dir.join("done"));

        let (mut child, tree) = ScriptTree::spawn(&mut orphan_maker(&started, &done)).unwrap();
        let waiting = Instant::now();
        while !started.exists() {
            assert!(
                waiting.elapsed() < Duration::from_secs(30),
                "the process never started"
            );
            thread::sleep(Duration::from_millis(20));
        }
        tree.kill(&mut child);
        let _ = child.wait();
        thread::sleep(Duration::from_secs(3));
        let outlived = done.exists();
        let _ = fs::remove_dir_all(&dir);
        assert!(!outlived, "a process the script started outlived it");
    }

    #[test]
    fn tells_a_replaced_file_from_the_one_still_open() {
        let dir = std::env::temp_dir().join(format!("lzshade-test-same-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("download.lock");

        let open = File::create(&path).unwrap();
        assert!(same_file(&open, &path));
        fs::rename(&path, dir.join("old.lock")).unwrap();
        assert!(!same_file(&open, &path));
        File::create(&path).unwrap();
        assert!(!same_file(&open, &path));
        drop(open);
        let _ = fs::remove_dir_all(&dir);
    }
}
