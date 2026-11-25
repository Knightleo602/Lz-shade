//! The gposingway shader and preset pack, and the release file its updater reads.
//!
//! Every gposingway release publishes `gposingway-definitions.json` with the
//! current version, the package zip, files to delete and optional extra packs.
//! The Windows `gposingway-update.bat` works from this file alone, and so does lzshade.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::report::Reporter;
use crate::{archive, download, fsutil, ini, paths};

pub const DEFINITIONS_URL: &str =
    "https://github.com/gposingway/gposingway/releases/latest/download/gposingway-definitions.json";

/// The folders gposingway's package fills, relative to the game folder.
pub const PACK_DIRS: [&str; 2] = ["reshade-shaders", "reshade-presets"];

const INI_NAME: &str = "ReShade.ini";

pub fn fetch_definitions() -> Result<Definitions> {
    Definitions::parse(&download::get_text(DEFINITIONS_URL)?)
}

/// The package zip for `defs`, from lzshade's cache or downloaded. Older
/// cached packages are deleted once the new one is in place.
pub fn fetch_package(defs: &Definitions, reporter: &dyn Reporter) -> Result<PathBuf> {
    let version = &defs.version;
    let zip = package_path(defs)?;
    if is_package_cached(defs) {
        return Ok(zip);
    }
    let cache = paths::cache_dir()?;

    reporter.step(&format!("Downloading gposingway {version} (about 485 MB)"));
    download::download_file(&defs.package_url, &zip, reporter)?;
    archive::open(&zip)?;

    for entry in fs::read_dir(&cache).with_context(|| format!("listing {}", cache.display()))? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.starts_with("gposingway-") && name.ends_with(".zip") && path != zip {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(zip)
}

/// Whether [`fetch_package`] would find the package without downloading.
pub fn is_package_cached(defs: &Definitions) -> bool {
    package_path(defs).is_ok_and(|zip| zip.is_file() && archive::open(&zip).is_ok())
}

fn package_path(defs: &Definitions) -> Result<PathBuf> {
    let version = &defs.version;
    if version.is_empty()
        || !version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        bail!("gposingway's version {version:?} isn't usable as a file name");
    }
    Ok(paths::cache_dir()?.join(format!("gposingway-{version}.zip")))
}

/// Extracts the shader and preset folders into the game folder and removes
/// files the release marks as deprecated. Returns how many files were written.
///
/// Anything outside [`PACK_DIRS`] in the zip is ignored, and `ReShade.ini`
/// is handled by [`write_ini_if_missing`].
pub fn extract_pack(
    zip: &Path,
    game_dir: &Path,
    defs: &Definitions,
    reporter: &dyn Reporter,
) -> Result<usize> {
    reporter.step("Extracting shaders and presets");
    let written = archive::extract(
        zip,
        game_dir,
        |inner| {
            let first = inner.components().next()?.as_os_str().to_str()?;
            PACK_DIRS.contains(&first).then(|| inner.to_path_buf())
        },
        reporter,
    )?;

    for relative in defs.deprecated_paths() {
        if !relative
            .components()
            .next()
            .and_then(|c| c.as_os_str().to_str())
            .is_some_and(|first| PACK_DIRS.contains(&first))
        {
            continue;
        }
        let path = game_dir.join(&relative);
        let Ok(meta) = path.symlink_metadata() else {
            continue;
        };
        if meta.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        }
        .with_context(|| format!("removing deprecated {}", path.display()))?;
    }
    Ok(written)
}

/// Writes gposingway's `ReShade.ini` unless the game folder already has one,
/// which is kept as the user's own settings. Returns whether it wrote one.
pub fn write_ini_if_missing(zip: &Path, game_dir: &Path) -> Result<bool> {
    let target = game_dir.join(INI_NAME);
    if target.symlink_metadata().is_ok() {
        return Ok(false);
    }
    let bytes = archive::read_entry(zip, INI_NAME)?;
    let text = String::from_utf8_lossy(&bytes);
    // gposingway's file carries a cache path from its maintainer's PC.
    // Without the key, ReShade uses its default temp folder.
    let text = ini::set(&text, "GENERAL", "IntermediateCachePath", None);
    fsutil::write_atomic(&target, text.as_bytes())?;
    Ok(true)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Definitions {
    pub version: String,
    #[serde(rename = "gposingwayUrl")]
    pub package_url: String,
    /// Paths in the game folder to delete, in Windows syntax.
    #[serde(rename = "Deprecated", default)]
    pub deprecated: Vec<String>,
    #[serde(rename = "Optional", default)]
    pub optional: Vec<OptionalPack>,
}

/// An extra pack gposingway offers but doesn't bundle, such as iMMERSE.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OptionalPack {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Url")]
    pub url: String,
    /// `from:to` pairs separated by `;`, in Windows syntax.
    #[serde(rename = "Mappings", default)]
    pub mappings: String,
}

/// Copy the contents of `from` (inside the pack's zip) into `to` (inside the game folder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mapping {
    /// Starts with the zip's top-level folder. GitHub names that after the
    /// branch, which doesn't always match the definitions file, so match the
    /// first component loosely when extracting.
    pub from: PathBuf,
    pub to: PathBuf,
}

impl Definitions {
    pub fn parse(json: &str) -> Result<Self> {
        Ok(serde_json::from_str(json)?)
    }

    /// Deprecated paths relative to the game folder. Entries that could
    /// reach outside it are dropped.
    pub fn deprecated_paths(&self) -> Vec<PathBuf> {
        self.deprecated
            .iter()
            .filter_map(|p| safe_relative(p))
            .collect()
    }
}

impl OptionalPack {
    /// The pack's mappings. Pairs that could reach outside their folder are dropped.
    pub fn mappings(&self) -> Vec<Mapping> {
        self.mappings
            .split(';')
            .filter_map(|pair| {
                let (from, to) = pair.split_once(':')?;
                Some(Mapping {
                    from: safe_relative(from)?,
                    to: safe_relative(to)?,
                })
            })
            .collect()
    }
}

/// Turns a Windows-style relative path from the definitions file into a
/// relative path, refusing anything that could escape the folder it's joined to.
///
/// The definitions file comes from the network and drives deletions, so this
/// is the only way its paths should reach the filesystem.
pub fn safe_relative(windows_path: &str) -> Option<PathBuf> {
    if windows_path.starts_with(['\\', '/']) {
        return None;
    }
    let mut path = PathBuf::new();
    for part in windows_path.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." => return None,
            // Drive letters and alternate data streams.
            part if part.contains(':') => return None,
            part => path.push(part),
        }
    }
    (!path.as_os_str().is_empty()).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Trimmed from the real 8.3.1 release.
    const SAMPLE: &str = r#"{
      "version": "8.3.1",
      "gposingwayUrl": "https://github.com/gposingway/gposingway/releases/latest/download/gposingway.zip",
      "Deprecated": [
        "reshade-shaders\\Shaders\\zfast_crt.fx",
        "reshade-shaders\\Shaders\\qUINT\\qUINT_mxao.fx",
        "reshade-presets\\Ipsusu"
      ],
      "Optional": [
        {
          "Name": "iMMERSE",
          "Url": "https://github.com/martymcmodding/iMMERSE/archive/refs/heads/master.zip",
          "Mappings": "iMMERSE-main\\Shaders:reshade-shaders\\Shaders;iMMERSE-main\\Textures:reshade-shaders\\Textures"
        }
      ]
    }"#;

    #[test]
    fn parses_real_definitions() {
        let defs = Definitions::parse(SAMPLE).unwrap();
        assert_eq!(defs.version, "8.3.1");
        assert_eq!(
            defs.deprecated_paths(),
            vec![
                PathBuf::from("reshade-shaders/Shaders/zfast_crt.fx"),
                PathBuf::from("reshade-shaders/Shaders/qUINT/qUINT_mxao.fx"),
                PathBuf::from("reshade-presets/Ipsusu"),
            ]
        );
        assert_eq!(
            defs.optional[0].mappings(),
            vec![
                Mapping {
                    from: "iMMERSE-main/Shaders".into(),
                    to: "reshade-shaders/Shaders".into(),
                },
                Mapping {
                    from: "iMMERSE-main/Textures".into(),
                    to: "reshade-shaders/Textures".into(),
                },
            ]
        );
    }

    #[test]
    fn missing_lists_default_to_empty() {
        let defs = Definitions::parse(r#"{"version": "1", "gposingwayUrl": "x"}"#).unwrap();
        assert!(defs.deprecated.is_empty());
        assert!(defs.optional.is_empty());
    }

    #[test]
    fn refuses_paths_that_escape() {
        for bad in [
            "..\\ffxiv_dx11.exe",
            "reshade-shaders\\..\\..\\x",
            "\\Windows\\System32",
            "/etc/passwd",
            "C:\\Windows",
            "file.fx:stream",
            "",
            ".\\",
        ] {
            assert_eq!(safe_relative(bad), None, "{bad:?} should be refused");
        }
    }

    #[test]
    fn keeps_normal_paths() {
        assert_eq!(
            safe_relative(".\\reshade-shaders\\Shaders\\CAS.fx"),
            Some(PathBuf::from("reshade-shaders/Shaders/CAS.fx"))
        );
    }
}
