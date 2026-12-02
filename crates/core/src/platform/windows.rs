//! Windows: games run as they are, and Windows ships d3dcompiler_47.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::Result;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    SetHandleInformation,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
};
use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

pub const GAMES_RUN_IN_WINE: bool = false;

/// Windows PowerShell, which every Windows 10 and 11 install has.
pub const SHELL: &[&str] = &[
    "powershell.exe",
    "-NoProfile",
    "-NonInteractive",
    "-ExecutionPolicy",
    "Bypass",
    "-Command",
];

/// Whether a process running `exe_name` exists, by the exe name Windows
/// lists for each process.
pub fn is_running(exe_name: &str) -> bool {
    if exe_name.is_empty() {
        return false;
    }
    // SAFETY: a process snapshot, walked with a correctly sized entry and
    // closed afterwards.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut found = false;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = OsString::from_wide(&entry.szExeFile[..len]);
            if name.to_string_lossy().eq_ignore_ascii_case(exe_name) {
                found = true;
                break;
            }
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        found
    }
}

/// Where the registry says Steam is, then its default folder.
pub fn steam_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for (key, path, value) in [
        (HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath"),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Valve\Steam",
            "InstallPath",
        ),
        (HKEY_LOCAL_MACHINE, r"SOFTWARE\Valve\Steam", "InstallPath"),
    ] {
        if let Some(dir) = registry_string(key, path, value) {
            roots.push(PathBuf::from(dir));
        }
    }
    if let Some(program_files) = std::env::var_os("ProgramFiles(x86)") {
        roots.push(PathBuf::from(program_files).join("Steam"));
    }
    roots
}

/// A `REG_SZ` value, if it's there.
fn registry_string(key: HKEY, path: &str, value: &str) -> Option<String> {
    let path = wide(path);
    let value = wide(value);
    let mut buffer = vec![0u16; 1024];
    let mut size = (buffer.len() * 2) as u32;
    // SAFETY: the buffer and its size in bytes match, and both names are
    // null-terminated.
    let status = unsafe {
        RegGetValueW(
            key,
            path.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let len = (size as usize / 2).min(buffer.len());
    buffer.truncate(len);
    while buffer.last() == Some(&0) {
        buffer.pop();
    }
    Some(String::from_utf16_lossy(&buffer)).filter(|text| !text.is_empty())
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Nothing to do on Windows: an .exe runs as it is.
pub fn make_executable(_path: &Path) -> Result<()> {
    Ok(())
}

/// No console window, and a process group of its own.
pub fn detach(command: &mut Command) {
    command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
}

/// A script in a job object of its own, so [`ScriptTree::kill`] also stops
/// whatever it starts, even processes whose parent has already exited.
///
/// Ctrl+C reaches the script as it does lzshade, since they share the
/// console, so nothing needs passing on.
pub struct ScriptTree {
    /// Null if the job couldn't be made, and then `taskkill` finds the
    /// script's children by their parent instead.
    job: HANDLE,
}

impl ScriptTree {
    pub fn spawn(command: &mut Command) -> io::Result<(Child, Self)> {
        let child = command.spawn()?;
        // A script is put in the job as soon as it starts, well before it
        // can have started anything itself.
        // SAFETY: a job with no name or security attributes; the process
        // handle is `child`'s own, open while `child` is.
        let job = unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if !job.is_null() && AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE) == 0
            {
                CloseHandle(job);
                std::ptr::null_mut()
            } else {
                job
            }
        };
        Ok((child, Self { job }))
    }

    /// Kills `child`, the script, and everything it started.
    pub fn kill(&self, child: &mut Child) {
        if self.job.is_null() {
            let _ = Command::new("taskkill")
                .args(["/T", "/F", "/PID", &child.id().to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        } else {
            // SAFETY: the job handle is open until `self` is dropped.
            unsafe {
                TerminateJobObject(self.job, 1);
            }
        }
        let _ = child.kill();
    }
}

impl Drop for ScriptTree {
    fn drop(&mut self) {
        if !self.job.is_null() {
            // SAFETY: the job handle is ours and closed only here. Closing it
            // leaves running whatever the script left running, as on Linux.
            unsafe {
                CloseHandle(self.job);
            }
        }
    }
}

/// Whether `path` still names the open `file`, rather than a file put in
/// its place after it was deleted.
pub fn same_file(file: &File, path: &Path) -> bool {
    let Ok(named) = File::open(path) else {
        return false;
    };
    match (file_id(file), file_id(&named)) {
        (Some(open), Some(named)) => open == named,
        _ => false,
    }
}

/// The volume and index Windows identifies a file by.
fn file_id(file: &File) -> Option<(u32, u32, u32)> {
    // SAFETY: zeroed is valid for this plain struct, which the call fills;
    // the handle is `file`'s own.
    unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        (GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) != 0).then_some((
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        ))
    }
}

/// Windows children inherit every inheritable handle, and the add-on's
/// pipes arrive inheritable, so a long background download would keep the
/// add-on waiting for it. Clearing the flag here doesn't stop children
/// that are meant to share lzshade's output (hooks): Rust hands them
/// their own copies.
pub fn keep_stdio_private() {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: GetStdHandle returns this process's own handles, or null
        // or INVALID_HANDLE_VALUE, which SetHandleInformation rejects.
        unsafe {
            let handle = GetStdHandle(which);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

/// `%TEMP%\ReShade`.
pub fn reshade_cache_dirs(_prefix: Option<&Path>) -> Vec<PathBuf> {
    let dir = std::env::temp_dir().join("ReShade");
    if dir.is_dir() { vec![dir] } else { Vec::new() }
}
