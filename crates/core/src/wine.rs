//! Telling Wine's own DLLs apart from real Windows ones, and whether Wine
//! loads a DLL from the game folder ahead of its own.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DllKind {
    Missing,
    /// Wine's own implementation, which is what a fresh prefix has.
    WineBuiltin,
    /// A stub Wine writes so Windows programs see the file exists.
    WinePlaceholder,
    /// A real Windows DLL, such as Microsoft's d3dcompiler_47 or DXVK's dxgi.
    Native,
}

// winebuild stamps these right after the 64-byte DOS header.
const SIGNATURE_OFFSET: usize = 0x40;
const BUILTIN_SIGNATURE: &[u8] = b"Wine builtin DLL";
const PLACEHOLDER_SIGNATURE: &[u8] = b"Wine placeholder DLL";

pub fn dll_kind(path: &Path) -> io::Result<DllKind> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(DllKind::Missing),
        Err(err) => return Err(err),
    };
    let mut head = Vec::with_capacity(0x60);
    file.take(0x60).read_to_end(&mut head)?;
    Ok(classify(&head))
}

fn classify(head: &[u8]) -> DllKind {
    let signature = head.get(SIGNATURE_OFFSET..).unwrap_or_default();
    if signature.starts_with(BUILTIN_SIGNATURE) {
        DllKind::WineBuiltin
    } else if signature.starts_with(PLACEHOLDER_SIGNATURE) {
        DllKind::WinePlaceholder
    } else {
        DllKind::Native
    }
}

/// The `WINEDLLOVERRIDES` entry a game needs for Wine to load ReShade's
/// `dll` (like `opengl32.dll`) from the game folder, or `None` when Wine
/// does that already.
///
/// Without an override, Wine loads its own builtin DLL in place of a
/// game-folder one of the same name. What's known to set one:
///
/// - `dxgi.dll`: DXVK, which Proton and most launchers set up, makes it
///   native, so lzshade has never asked for an override.
/// - `d3d9.dll`: Proton makes DXVK's d3d9 native unless it runs on wined3d,
///   so a game under Proton (`proton`) needs nothing.
/// - Anything set native-first in the prefix's registry (`winecfg`, or
///   tools that install DXVK there), for the game's exe or every program.
///
/// Anything else needs `<name>=n,b`: native first, so ReShade loads, then
/// builtin, so ReShade can load Wine's own from the system folder.
pub fn reshade_override(prefix: &Path, exe_name: &str, dll: &str, proton: bool) -> Option<String> {
    let module = dll.strip_suffix(".dll").unwrap_or(dll).to_ascii_lowercase();
    if module == "dxgi" || (module == "d3d9" && proton) {
        return None;
    }
    let user_reg = fs::read_to_string(prefix.join("user.reg")).unwrap_or_default();
    match registry_load_order(&user_reg, exe_name, &module) {
        Some(order) if native_first(&order) => None,
        _ => Some(format!("{module}=n,b")),
    }
}

/// Whether `prefix` is one Proton made: Proton keeps `version` and
/// `tracked_files` in its compat data folder, which holds the prefix as
/// `pfx`.
pub fn is_proton_prefix(prefix: &Path) -> bool {
    prefix.file_name().is_some_and(|name| name == "pfx")
        && prefix.parent().is_some_and(|data| {
            data.join("version").is_file() && data.join("tracked_files").is_file()
        })
}

/// The load order `user_reg` (a prefix's `user.reg`) gives `module` for
/// `exe_name`, as Wine looks it up for a DLL outside the system folder:
/// `*module` then `module`, each first under
/// `Software\Wine\AppDefaults\<exe>\DllOverrides`, then under
/// `Software\Wine\DllOverrides`.
fn registry_load_order(user_reg: &str, exe_name: &str, module: &str) -> Option<String> {
    let app_key = format!("Software\\Wine\\AppDefaults\\{exe_name}\\DllOverrides");
    let std_key = "Software\\Wine\\DllOverrides";
    let wildcard = format!("*{module}");
    for name in [wildcard.as_str(), module] {
        for key in [app_key.as_str(), std_key] {
            if let Some(order) = registry_value(user_reg, key, name) {
                return Some(order);
            }
        }
    }
    None
}

/// The string value `name` under `key` in a Wine `.reg` file, both matched
/// ignoring case, as the registry does.
fn registry_value(reg: &str, key: &str, name: &str) -> Option<String> {
    let mut in_key = false;
    for line in reg.lines() {
        if let Some(header) = line.strip_prefix('[') {
            // `[Software\\Wine\\DllOverrides] 1712345678`: the path, with
            // its backslashes doubled, then when it was written.
            in_key = header
                .rsplit_once(']')
                .is_some_and(|(path, _)| path.replace("\\\\", "\\").eq_ignore_ascii_case(key));
            continue;
        }
        if !in_key {
            continue;
        }
        let Some((found, rest)) = reg_string(line) else {
            continue;
        };
        if found.eq_ignore_ascii_case(name)
            && let Some(value) = rest.strip_prefix('=').and_then(reg_string)
        {
            return Some(value.0);
        }
    }
    None
}

/// A quoted `.reg` string at the start of `text`, unescaped, and what
/// follows it.
fn reg_string(text: &str) -> Option<(String, &str)> {
    let body = text.strip_prefix('"')?;
    let mut value = String::new();
    let mut chars = body.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Some((value, &body[at + 1..])),
            '\\' => value.push(chars.next()?.1),
            c => value.push(c),
        }
    }
    None
}

/// Whether a load order like `native,builtin` tries the native DLL first.
/// Wine reads only each entry's first letter.
fn native_first(order: &str) -> bool {
    order
        .split([',', ' '])
        .find(|entry| !entry.is_empty())
        .is_some_and(|first| first.starts_with(['n', 'N']))
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER_REG: &str = r#"WINE REGISTRY Version 2
;; All keys relative to \\User\\S-1-5-21-0-0-0-1000

#arch=win64

[Software\\Wine\\AppDefaults\\game.exe\\DllOverrides] 1712345678
#time=1da8b1c2d3e4f50
"opengl32"="native,builtin"

[Software\\Wine\\DllOverrides] 1712345678
#time=1da8b1c2d3e4f50
"*d3d9"="native"
"d3dcompiler_47"="native,builtin"
"opengl32"="builtin"
"quoted\"name"="b"
"#;

    #[test]
    fn reads_dll_overrides_as_wine_does() {
        // The exe's own setting comes before the one for every program.
        assert_eq!(
            registry_load_order(USER_REG, "game.exe", "opengl32").as_deref(),
            Some("native,builtin")
        );
        assert_eq!(
            registry_load_order(USER_REG, "other.exe", "opengl32").as_deref(),
            Some("builtin")
        );
        // `*name` counts, and key and value names ignore case.
        assert_eq!(
            registry_load_order(USER_REG, "GAME.EXE", "d3d9").as_deref(),
            Some("native")
        );
        assert_eq!(registry_load_order(USER_REG, "game.exe", "dxgi"), None);
        assert_eq!(
            registry_value(USER_REG, "software\\wine\\dlloverrides", "quoted\"name").as_deref(),
            Some("b")
        );
        assert!(native_first("native,builtin"));
        assert!(native_first(" n,b"));
        assert!(!native_first("builtin,native"));
        assert!(!native_first(""));
    }

    #[test]
    fn says_which_override_reshade_needs() {
        let prefix =
            std::env::temp_dir().join(format!("lzshade-test-overrides-{}", std::process::id()));
        std::fs::create_dir_all(&prefix).unwrap();
        // No registry at all: everything but dxgi needs one.
        assert_eq!(
            reshade_override(&prefix, "game.exe", "dxgi.dll", false),
            None
        );
        assert_eq!(
            reshade_override(&prefix, "game.exe", "d3d9.dll", false).as_deref(),
            Some("d3d9=n,b")
        );
        assert_eq!(
            reshade_override(&prefix, "game.exe", "d3d9.dll", true),
            None
        );
        assert_eq!(
            reshade_override(&prefix, "game.exe", "opengl32.dll", true).as_deref(),
            Some("opengl32=n,b")
        );

        std::fs::write(prefix.join("user.reg"), USER_REG).unwrap();
        assert_eq!(
            reshade_override(&prefix, "game.exe", "opengl32.dll", false),
            None
        );
        assert_eq!(
            reshade_override(&prefix, "other.exe", "opengl32.dll", false).as_deref(),
            Some("opengl32=n,b")
        );
        assert_eq!(
            reshade_override(&prefix, "other.exe", "d3d9.dll", false),
            None
        );
        std::fs::remove_dir_all(&prefix).unwrap();
    }

    #[test]
    fn knows_protons_prefixes() {
        let data = std::env::temp_dir().join(format!("lzshade-test-proton-{}", std::process::id()));
        let prefix = data.join("pfx");
        std::fs::create_dir_all(&prefix).unwrap();
        assert!(!is_proton_prefix(&prefix));
        std::fs::write(data.join("version"), "1700000000 proton-10.0\n").unwrap();
        std::fs::write(data.join("tracked_files"), "").unwrap();
        assert!(is_proton_prefix(&prefix));
        assert!(!is_proton_prefix(&data));
        std::fs::remove_dir_all(&data).unwrap();
    }

    fn header_with(signature: &[u8]) -> Vec<u8> {
        let mut head = b"MZ".to_vec();
        head.resize(SIGNATURE_OFFSET, 0);
        head.extend_from_slice(signature);
        head
    }

    #[test]
    fn recognizes_wine_dlls() {
        assert_eq!(
            classify(&header_with(BUILTIN_SIGNATURE)),
            DllKind::WineBuiltin
        );
        assert_eq!(
            classify(&header_with(PLACEHOLDER_SIGNATURE)),
            DllKind::WinePlaceholder
        );
    }

    #[test]
    fn anything_else_is_native() {
        assert_eq!(
            classify(&header_with(b"This program cannot be run in DOS mode.")),
            DllKind::Native
        );
        assert_eq!(classify(b"MZ"), DllKind::Native);
    }
}
