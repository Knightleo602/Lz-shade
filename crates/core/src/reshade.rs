//! ReShade itself: finding the latest add-on build and spotting an existing install.

use std::fs;
use std::io;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::report::Reporter;
use crate::{archive, download, fsutil, paths, pe};

pub const RESHADE_URL: &str = "https://reshade.me";

/// The file name ReShade takes in the game folder, so it loads ahead of DXVK's dxgi.
pub const DLL_NAME: &str = "dxgi.dll";
/// ReShade's settings file, next to its DLL.
pub const INI_NAME: &str = "ReShade.ini";

/// Installer URL for an add-on build, e.g. version `6.7.3`.
pub fn addon_installer_url(version: &str) -> String {
    format!("{RESHADE_URL}/downloads/ReShade_Setup_{version}_Addon.exe")
}

/// The newest add-on build listed on reshade.me.
pub fn fetch_latest_version() -> Result<String> {
    let html = download::get_text(RESHADE_URL)?;
    latest_addon_version(&html)
        .context("couldn't find the add-on build's download link on reshade.me")
}

/// The 64-bit ReShade DLL for `version`, from lzshade's cache or reshade.me.
///
/// The installer is a .NET program with a zip of the DLLs appended, so the
/// DLL comes out with a zip reader and nothing has to run under Wine.
pub fn fetch_dll(version: &str, reporter: &dyn Reporter) -> Result<Vec<u8>> {
    if let Some(bytes) = cached_dll(version)? {
        return Ok(bytes);
    }
    let cache = paths::cache_dir()?;
    let cached = cached_dll_path(version)?;

    reporter.step(&format!(
        "Downloading ReShade {version} with add-on support"
    ));
    let installer = cache.join(format!("ReShade_Setup_{version}_Addon.exe"));
    download::download_file(&addon_installer_url(version), &installer, reporter)?;
    let bytes = archive::read_entry(&installer, "ReShade64.dll")?;
    match dll_version(&bytes) {
        Some(found) if found == version => {}
        found => bail!(
            "the ReShade {version} installer contained {}",
            found.map_or("something that isn't ReShade".to_owned(), |v| format!(
                "ReShade {v}"
            ))
        ),
    }
    fsutil::write_atomic(&cached, &bytes)?;
    fs::remove_file(&installer).with_context(|| format!("removing {}", installer.display()))?;
    Ok(bytes)
}

/// Whether [`fetch_dll`] would find `version` without downloading.
pub fn is_cached(version: &str) -> bool {
    matches!(cached_dll(version), Ok(Some(_)))
}

fn cached_dll(version: &str) -> Result<Option<Vec<u8>>> {
    let bytes = fs::read(cached_dll_path(version)?).ok();
    Ok(bytes.filter(|bytes| dll_version(bytes).as_deref() == Some(version)))
}

fn cached_dll_path(version: &str) -> Result<std::path::PathBuf> {
    if !is_version(version) {
        bail!("{version:?} isn't a ReShade version number");
    }
    Ok(paths::cache_dir()?.join(format!("ReShade64-{version}-Addon.dll")))
}

/// Puts the ReShade DLL into the game folder as `dxgi.dll`.
pub fn install_dll(game_dir: &Path, bytes: &[u8]) -> Result<()> {
    fsutil::write_atomic(&game_dir.join(DLL_NAME), bytes)
}

/// Describes ReShade's menu key from a ReShade.ini, e.g. `KeyOverlay=113,0,1,0`
/// becomes "Shift+F2". The fields are the Windows key code, then Ctrl, Shift and Alt.
pub fn overlay_key(ini_text: &str) -> Option<String> {
    let value = crate::ini::get(ini_text, "INPUT", "KeyOverlay")?;
    let fields: Vec<u32> = value
        .split(',')
        .map(|field| field.trim().parse().ok())
        .collect::<Option<_>>()?;
    let (&code, modifiers) = fields.split_first()?;
    if code == 0 {
        return None;
    }
    let mut name = String::new();
    for (&flag, label) in modifiers.iter().zip(["Ctrl+", "Shift+", "Alt+"]) {
        if flag != 0 {
            name.push_str(label);
        }
    }
    name.push_str(&match code {
        112..=135 => format!("F{}", code - 111),
        33 => "Page Up".to_owned(),
        34 => "Page Down".to_owned(),
        35 => "End".to_owned(),
        36 => "Home".to_owned(),
        45 => "Insert".to_owned(),
        46 => "Delete".to_owned(),
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(code)?.to_string(),
        _ => format!("key code {code}"),
    });
    Some(name)
}

/// The ReShade version of a DLL, or `None` if it isn't ReShade.
fn dll_version(bytes: &[u8]) -> Option<String> {
    if pe::version_string(bytes, "ProductName")? != "ReShade" {
        return None;
    }
    pe::version_string(bytes, "ProductVersion").filter(|v| is_version(v))
}

/// Pulls the newest add-on build's version out of reshade.me's front page.
///
/// The site has no API. reshade-linux.sh does the same thing by grepping for
/// `/downloads/ReShade_Setup_<version>_Addon.exe`.
pub fn latest_addon_version(html: &str) -> Option<String> {
    const PREFIX: &str = "/downloads/ReShade_Setup_";
    const SUFFIX: &str = "_Addon.exe";
    html.match_indices(PREFIX).find_map(|(i, _)| {
        let rest = &html[i + PREFIX.len()..];
        let version = &rest[..rest.find(SUFFIX)?];
        is_version(version).then(|| version.to_owned())
    })
}

/// Whether `s` looks like a ReShade version number, such as `6.8.0`.
pub fn is_version(s: &str) -> bool {
    !s.is_empty()
        && s.split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

/// What sits at `game/dxgi.dll`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum Installed {
    Missing,
    /// A `dxgi.dll` that isn't ReShade.
    Other,
    Reshade {
        version: Option<String>,
    },
}

pub fn installed(game_dir: &Path) -> Result<Installed> {
    let path = game_dir.join(DLL_NAME);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Installed::Missing),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    let is_reshade =
        pe::version_string(&bytes, "ProductName").is_some_and(|name| name == "ReShade");
    if !is_reshade {
        return Ok(Installed::Other);
    }
    let version = pe::version_string(&bytes, "ProductVersion").filter(|v| is_version(v));
    Ok(Installed::Reshade { version })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_addon_build_and_skips_others() {
        let html = r#"
            <a href="/downloads/ReShade_Setup_6.7.3.exe">Download</a>
            <a href="/downloads/ReShade_Setup_6.7.3_Addon.exe">Download with full add-on support</a>
        "#;
        assert_eq!(latest_addon_version(html).as_deref(), Some("6.7.3"));
    }

    #[test]
    fn no_addon_link_is_none() {
        assert_eq!(
            latest_addon_version("<a href=\"/downloads/ReShade_Setup_6.7.3.exe\">"),
            None
        );
    }

    #[test]
    fn describes_overlay_key() {
        assert_eq!(
            overlay_key("[INPUT]\nKeyOverlay=113,0,1,0\n").as_deref(),
            Some("Shift+F2")
        );
        assert_eq!(
            overlay_key("[INPUT]\nKeyOverlay=36,0,0,0\n").as_deref(),
            Some("Home")
        );
        assert_eq!(overlay_key("[INPUT]\nKeyOverlay=0,0,0,0\n"), None);
        assert_eq!(overlay_key("[GENERAL]\n"), None);
    }

    #[test]
    fn builds_installer_url() {
        assert_eq!(
            addon_installer_url("6.7.3"),
            "https://reshade.me/downloads/ReShade_Setup_6.7.3_Addon.exe"
        );
    }
}
