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
//! - `own_process_group(command)` and `kill_tree(child)`: lets a script that
//!   runs too long be stopped along with whatever it started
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

/// lzshade's binary name, as the add-on runs it.
pub const BINARY_NAME: &str = if cfg!(windows) {
    "lzshade.exe"
} else {
    "lzshade"
};
