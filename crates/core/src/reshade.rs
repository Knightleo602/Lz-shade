//! ReShade itself: finding the latest add-on build and spotting an existing install.

use std::fs;
use std::io;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::report::Reporter;
use crate::state::State;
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
    prune_cache(version)?;
    Ok(bytes)
}

/// Deletes cached ReShade DLLs other than `keep`, except versions some
/// game's install record still names (a pinned one, say).
fn prune_cache(keep: &str) -> Result<()> {
    let in_use: Vec<String> = State::all()?
        .into_values()
        .filter_map(|state| state.reshade_version)
        .collect();
    let cache = paths::cache_dir()?;
    for entry in fs::read_dir(&cache).with_context(|| format!("listing {}", cache.display()))? {
        let path = entry?.path();
        let Some(version) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(cached_version)
        else {
            continue;
        };
        if version != keep && !in_use.iter().any(|used| used == version) {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(())
}

/// The version in a cached DLL's name, `ReShade64-<version>-Addon.dll`.
fn cached_version(file_name: &str) -> Option<&str> {
    file_name
        .strip_prefix("ReShade64-")?
        .strip_suffix("-Addon.dll")
        .filter(|version| is_version(version))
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

/// Folders ReShade looks in for effects and textures, as ReShade.ini lists
/// them (`.\folder\Shaders\**`, relative to the game folder).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchPaths {
    #[serde(default)]
    pub effects: Vec<String>,
    #[serde(default)]
    pub textures: Vec<String>,
}

impl SearchPaths {
    pub fn is_empty(&self) -> bool {
        self.effects.is_empty() && self.textures.is_empty()
    }

    /// Adds `other`'s paths that aren't here yet.
    pub fn extend(&mut self, other: &SearchPaths) {
        for (mine, theirs) in [
            (&mut self.effects, &other.effects),
            (&mut self.textures, &other.textures),
        ] {
            for path in theirs {
                if !mine.iter().any(|have| have.eq_ignore_ascii_case(path)) {
                    mine.push(path.clone());
                }
            }
        }
    }

    /// Every path, for messages.
    pub fn all(&self) -> Vec<&str> {
        self.effects
            .iter()
            .chain(&self.textures)
            .map(String::as_str)
            .collect()
    }
}

const EFFECT_KEY: &str = "EffectSearchPaths";
const TEXTURE_KEY: &str = "TextureSearchPaths";

/// Which of `wanted` the game's ReShade.ini doesn't list yet.
pub fn missing_search_paths(game_dir: &Path, wanted: &SearchPaths) -> Result<SearchPaths> {
    let ini = read_ini(game_dir)?;
    let missing = |key: &str, paths: &[String]| -> Vec<String> {
        let list = crate::ini::get(&ini, "GENERAL", key);
        paths
            .iter()
            .filter(|path| !lists(list, path))
            .cloned()
            .collect()
    };
    Ok(SearchPaths {
        effects: missing(EFFECT_KEY, &wanted.effects),
        textures: missing(TEXTURE_KEY, &wanted.textures),
    })
}

/// Adds `wanted`'s paths to ReShade.ini's search paths, after the ones it
/// lists already. Writes the file only if something was missing.
pub fn add_search_paths(game_dir: &Path, wanted: &SearchPaths) -> Result<()> {
    let mut ini = read_ini(game_dir)?;
    let mut changed = false;
    for (key, paths) in [
        (EFFECT_KEY, &wanted.effects),
        (TEXTURE_KEY, &wanted.textures),
    ] {
        for path in paths {
            let current = crate::ini::get(&ini, "GENERAL", key);
            if lists(current, path) {
                continue;
            }
            let value = match current.map(str::trim).filter(|v| !v.is_empty()) {
                Some(current) => format!("{current},{path}"),
                None => path.clone(),
            };
            ini = crate::ini::set(&ini, "GENERAL", key, Some(&value));
            changed = true;
        }
    }
    if changed {
        fsutil::write_atomic(&game_dir.join(INI_NAME), ini.as_bytes())?;
    }
    Ok(())
}

/// Whether a comma-separated ReShade path list includes `path`.
fn lists(list: Option<&str>, path: &str) -> bool {
    list.is_some_and(|list| {
        list.split(',')
            .any(|entry| entry.trim().eq_ignore_ascii_case(path))
    })
}

fn read_ini(game_dir: &Path) -> Result<String> {
    let path = game_dir.join(INI_NAME);
    match fs::read_to_string(&path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

/// Whether version `a` is older than `b`, comparing number by number
/// (so 6.10.0 is newer than 6.8.0). Missing numbers count as 0.
pub fn is_older(a: &str, b: &str) -> bool {
    let numbers = |version: &str| -> Vec<u64> {
        version
            .split('.')
            .map(|part| part.parse().unwrap_or(0))
            .collect()
    };
    let (a, b) = (numbers(a), numbers(b));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if x != y {
            return x < y;
        }
    }
    false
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
    fn adds_missing_search_paths_once() {
        let dir = std::env::temp_dir().join(format!("lzshade-test-paths-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(INI_NAME),
            "[GENERAL]\nEffectSearchPaths=.\\reshade-shaders\\Shaders\\**\n",
        )
        .unwrap();
        let wanted = SearchPaths {
            effects: vec![
                r".\RESHADE-shaders\Shaders\**".into(),
                r".\lzshade-shaders\Shaders\**".into(),
            ],
            textures: vec![r".\lzshade-shaders\Textures\**".into()],
        };
        let missing = missing_search_paths(&dir, &wanted).unwrap();
        assert_eq!(missing.effects, [r".\lzshade-shaders\Shaders\**"]);
        assert_eq!(missing.textures, [r".\lzshade-shaders\Textures\**"]);

        add_search_paths(&dir, &wanted).unwrap();
        let ini = fs::read_to_string(dir.join(INI_NAME)).unwrap();
        assert!(
            ini.contains(
                r"EffectSearchPaths=.\reshade-shaders\Shaders\**,.\lzshade-shaders\Shaders\**"
            ),
            "{ini}"
        );
        assert!(
            ini.contains(r"TextureSearchPaths=.\lzshade-shaders\Textures\**"),
            "{ini}"
        );
        assert!(missing_search_paths(&dir, &wanted).unwrap().is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_cached_dll_names() {
        assert_eq!(cached_version("ReShade64-6.8.0-Addon.dll"), Some("6.8.0"));
        assert_eq!(cached_version("ReShade64-x-Addon.dll"), None);
        assert_eq!(cached_version("d3dcompiler_47.dll"), None);
        assert_eq!(cached_version("gposingway-8.3.1.zip"), None);
    }

    #[test]
    fn compares_versions_as_numbers() {
        assert!(is_older("6.7.3", "6.8.0"));
        assert!(!is_older("6.10.0", "6.8.0"));
        assert!(!is_older("6.8", "6.8.0"));
        assert!(!is_older("6.8.0", "6.8.0"));
        assert!(is_older("5.9.2", "6.0"));
    }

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
