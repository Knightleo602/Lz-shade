//! Extra shader repositories from GitHub, on top of gposingway.
//!
//! Each repo's `Shaders` and `Textures` folders go into the game folder as
//! `lzshade-shaders/Shaders/<name>` and `lzshade-shaders/Textures/<name>`.
//! That's apart from gposingway's `reshade-shaders`, so a gposingway update
//! never removes them, and ReShade finds them through search paths lzshade
//! adds to ReShade.ini.
//!
//! Repos are downloaded on this machine straight from GitHub, as zips of a
//! commit, so git isn't needed and nothing is re-hosted. lzshade follows each
//! repo's latest commit on its default branch, or on a chosen branch.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::report::Reporter;
use crate::{archive, download, fsutil, ini, paths};

/// The folder in the game folder holding every repo's files.
pub const DIR: &str = "lzshade-shaders";

const INI_NAME: &str = "ReShade.ini";
const EFFECT_PATH: &str = r".\lzshade-shaders\Shaders\**";
const TEXTURE_PATH: &str = r".\lzshade-shaders\Textures\**";

/// A GitHub repository to install shaders from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    /// Folder name in the game folder, and how the CLI refers to it.
    pub name: String,
    pub owner: String,
    pub repo: String,
    /// Branch or tag to follow; `None` follows the default branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

impl Repo {
    /// Builds a repo from a GitHub URL or `owner/repo`. The name defaults to
    /// the repository's name in lower case.
    pub fn new(url: &str, name: Option<&str>, branch: Option<&str>) -> Result<Self> {
        let Some((owner, repo)) = parse_github(url) else {
            bail!(
                "{url:?} isn't a GitHub repository; use https://github.com/owner/repo or owner/repo"
            );
        };
        let name = name.map_or_else(|| repo.to_ascii_lowercase(), str::to_owned);
        if !is_valid_name(&name) {
            bail!(
                "{name:?} can't be used as a folder name; pass --name with letters, digits, '.', '-' or '_'"
            );
        }
        if let Some(branch) = branch
            && !is_branch_name(branch)
        {
            bail!("{branch:?} isn't a usable branch name");
        }
        Ok(Self {
            name,
            owner,
            repo,
            branch: branch.map(str::to_owned),
        })
    }

    pub fn url(&self) -> String {
        format!("https://github.com/{}/{}", self.owner, self.repo)
    }

    fn git_ref(&self) -> &str {
        self.branch.as_deref().unwrap_or("HEAD")
    }
}

/// The user's list of repos, in `~/.config/lzshade/repos.json`.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub repos: Vec<Repo>,
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = paths::repos_file()?;
        match fs::read_to_string(&path) {
            Ok(text) => {
                serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = paths::repos_file()?;
        let dir = path.parent().context("repos file has no parent folder")?;
        fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        fsutil::write_atomic(&path, serde_json::to_string_pretty(self)?.as_bytes())
    }

    pub fn find(&self, name: &str) -> Option<&Repo> {
        self.repos.iter().find(|repo| repo.name == name)
    }
}

/// Accepts `https://github.com/owner/repo`, without the scheme, with `.git`
/// or a trailing slash, or just `owner/repo`.
pub fn parse_github(input: &str) -> Option<(String, String)> {
    let mut rest = input.trim();
    for prefix in ["https://", "http://"] {
        rest = rest.strip_prefix(prefix).unwrap_or(rest);
    }
    rest = rest.strip_prefix("www.").unwrap_or(rest);
    if let Some(path) = rest.strip_prefix("github.com/") {
        rest = path;
    } else if rest.contains('.')
        && rest
            .split('/')
            .next()
            .is_some_and(|host| host.contains('.'))
    {
        // Some other host.
        return None;
    }
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let mut parts = rest.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    if parts.next().is_some() || !is_github_name(owner) || !is_github_name(repo) {
        return None;
    }
    Some((owner.to_owned(), repo.to_owned()))
}

fn is_github_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Branch and tag names go into a URL, so only plain ones are allowed.
fn is_branch_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('/')
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'/'))
}

fn is_valid_name(s: &str) -> bool {
    !s.starts_with('.') && is_github_name(s)
}

/// The commit the repo's branch points at now.
pub fn latest_commit(repo: &Repo) -> Result<String> {
    let url = format!(
        "https://api.github.com/repos/{}/{}/commits/{}",
        repo.owner,
        repo.repo,
        repo.git_ref()
    );
    let sha = match download::get_text_as(&url, "application/vnd.github.sha") {
        Ok(sha) => sha,
        Err(err) => {
            let status = err.chain().find_map(|cause| match cause.downcast_ref() {
                Some(ureq::Error::StatusCode(code)) => Some(*code),
                _ => None,
            });
            match status {
                Some(404) => bail!(
                    "GitHub has no repository at {} (or it's private)",
                    repo.url()
                ),
                Some(422) => bail!(
                    "{} has no branch or tag called {}",
                    repo.url(),
                    repo.git_ref()
                ),
                Some(403 | 429) => {
                    bail!("GitHub is rate-limiting lzshade's checks for now; it allows 60 an hour")
                }
                _ => return Err(err.context(format!("checking {} on GitHub", repo.url()))),
            }
        }
    };
    let sha = sha.trim();
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("GitHub didn't return a commit for {}", repo.url());
    }
    Ok(sha.to_ascii_lowercase())
}

/// A commit as it's shown to people.
pub fn short(commit: &str) -> &str {
    &commit[..commit.len().min(7)]
}

fn zip_path(repo: &Repo, commit: &str) -> Result<PathBuf> {
    Ok(paths::cache_dir()?
        .join("repos")
        .join(format!("{}-{commit}.zip", repo.name)))
}

/// Whether [`fetch`] would find this commit without downloading.
pub fn is_cached(repo: &Repo, commit: &str) -> bool {
    zip_path(repo, commit).is_ok_and(|zip| zip.is_file() && archive::open(&zip).is_ok())
}

/// The zip of `commit`, from lzshade's cache or GitHub. Older cached zips of
/// the same repo are deleted once it's in place.
pub fn fetch(repo: &Repo, commit: &str, reporter: &dyn Reporter) -> Result<PathBuf> {
    let zip = zip_path(repo, commit)?;
    if is_cached(repo, commit) {
        return Ok(zip);
    }
    reporter.step(&format!("Downloading {} ({})", repo.name, short(commit)));
    let url = format!(
        "https://codeload.github.com/{}/{}/zip/{commit}",
        repo.owner, repo.repo
    );
    download::download_file(&url, &zip, reporter)?;
    archive::open(&zip)?;

    let dir = zip.parent().context("cache path has no parent folder")?;
    for entry in fs::read_dir(dir).with_context(|| format!("listing {}", dir.display()))? {
        let path = entry?.path();
        if path != zip && is_zip_of(&path, &repo.name) {
            fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
    }
    Ok(zip)
}

/// Whether `path` is a cached zip of the repo called `name`: `<name>-<sha>.zip`.
fn is_zip_of(path: &Path, name: &str) -> bool {
    let Some(file) = path.file_name().and_then(|f| f.to_str()) else {
        return false;
    };
    file.strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.strip_suffix(".zip"))
        .is_some_and(|sha| sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Where a repo's effects go, relative to the game folder.
pub fn shaders_dir(name: &str) -> PathBuf {
    Path::new(DIR).join("Shaders").join(name)
}

/// Where a repo's textures go, relative to the game folder.
pub fn textures_dir(name: &str) -> PathBuf {
    Path::new(DIR).join("Textures").join(name)
}

/// Whether the repo's effects are in the game folder.
pub fn is_present(game_dir: &Path, name: &str) -> bool {
    game_dir.join(shaders_dir(name)).is_dir()
}

/// Replaces the repo's files in the game folder with the zip's. Returns how
/// many files were written.
///
/// The zip's shallowest `Shaders` folder (any case) is taken as the effects
/// and its shallowest `Textures` folder as the textures; the rest is ignored.
/// They're unpacked into a staging folder first and swapped in at the end,
/// so an update that's cut short leaves the previous files in place.
pub fn extract(zip: &Path, game_dir: &Path, name: &str, reporter: &dyn Reporter) -> Result<usize> {
    let (shaders, textures) = layout(zip, name)?;

    reporter.step(&format!("Extracting {name}"));
    let staging = fsutil::fresh_staging(game_dir)?;
    let written = archive::extract(
        zip,
        &staging,
        |inner| {
            if let Ok(rest) = inner.strip_prefix(&shaders) {
                return Some(shaders_dir(name).join(rest));
            }
            let rest = inner.strip_prefix(textures.as_deref()?).ok()?;
            Some(textures_dir(name).join(rest))
        },
        reporter,
    )?;

    remove_files(game_dir, name)?;
    for dir in [shaders_dir(name), textures_dir(name)] {
        let from = staging.join(&dir);
        if from.symlink_metadata().is_err() {
            continue;
        }
        let to = game_dir.join(&dir);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        fs::rename(&from, &to).with_context(|| format!("moving {name}'s files into place"))?;
    }
    fsutil::remove_path(&staging)?;
    Ok(written)
}

/// Checks that a downloaded repo has effects lzshade can install.
pub fn check_layout(zip: &Path, name: &str) -> Result<()> {
    layout(zip, name).map(|_| ())
}

/// The zip's `Shaders` folder and, if it has one, its `Textures` folder.
fn layout(zip: &Path, name: &str) -> Result<(PathBuf, Option<PathBuf>)> {
    let entries = archive::entry_names(zip)?;
    let Some(shaders) = shallowest_dir(&entries, "shaders") else {
        bail!("{name} has no Shaders folder, so ReShade wouldn't find any effects in it");
    };
    Ok((shaders, shallowest_dir(&entries, "textures")))
}

/// Deletes the repo's files from the game folder.
pub fn remove_files(game_dir: &Path, name: &str) -> Result<()> {
    for dir in [shaders_dir(name), textures_dir(name)] {
        let path = game_dir.join(dir);
        if path.symlink_metadata().is_ok() {
            fsutil::remove_path(&path)?;
        }
    }
    Ok(())
}

/// The shallowest folder called `name` (any case) among the zip's entries.
fn shallowest_dir(entries: &[PathBuf], name: &str) -> Option<PathBuf> {
    entries
        .iter()
        .filter_map(|entry| {
            let components: Vec<_> = entry.components().collect();
            // The last component is the entry itself; only folders above
            // something count.
            let depth = components[..components.len().saturating_sub(1)]
                .iter()
                .position(|c| {
                    c.as_os_str()
                        .to_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(name))
                })?;
            Some(components[..=depth].iter().collect::<PathBuf>())
        })
        .min_by_key(|dir| dir.components().count())
}

/// Whether ReShade.ini's search paths include the repos' folders.
pub fn has_search_paths(game_dir: &Path) -> Result<bool> {
    let ini = read_ini(game_dir)?;
    Ok(
        includes(ini::get(&ini, "GENERAL", "EffectSearchPaths"), EFFECT_PATH)
            && includes(
                ini::get(&ini, "GENERAL", "TextureSearchPaths"),
                TEXTURE_PATH,
            ),
    )
}

/// Adds the repos' folders to ReShade.ini's search paths, keeping the rest.
pub fn add_search_paths(game_dir: &Path) -> Result<()> {
    let mut ini = read_ini(game_dir)?;
    for (key, path) in [
        ("EffectSearchPaths", EFFECT_PATH),
        ("TextureSearchPaths", TEXTURE_PATH),
    ] {
        let current = ini::get(&ini, "GENERAL", key);
        if includes(current, path) {
            continue;
        }
        let value = match current.map(str::trim).filter(|v| !v.is_empty()) {
            Some(current) => format!("{current},{path}"),
            None => path.to_owned(),
        };
        ini = ini::set(&ini, "GENERAL", key, Some(&value));
    }
    fsutil::write_atomic(&game_dir.join(INI_NAME), ini.as_bytes())
}

/// Whether a comma-separated ReShade path list includes `path`.
fn includes(list: Option<&str>, path: &str) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_urls() {
        let sweetfx = Some(("CeeJayDK".to_owned(), "SweetFX".to_owned()));
        assert_eq!(parse_github("https://github.com/CeeJayDK/SweetFX"), sweetfx);
        assert_eq!(parse_github("github.com/CeeJayDK/SweetFX/"), sweetfx);
        assert_eq!(
            parse_github("https://github.com/CeeJayDK/SweetFX.git"),
            sweetfx
        );
        assert_eq!(parse_github("CeeJayDK/SweetFX"), sweetfx);
        assert_eq!(parse_github("https://gitlab.com/a/b"), None);
        assert_eq!(parse_github("https://github.com/CeeJayDK"), None);
        assert_eq!(parse_github("https://github.com/a/b/tree/main"), None);
        assert_eq!(parse_github("a/../b"), None);
    }

    #[test]
    fn names_default_to_the_repo() {
        let repo = Repo::new("https://github.com/martymcmodding/qUINT", None, None).unwrap();
        assert_eq!(repo.name, "quint");
        assert_eq!(repo.url(), "https://github.com/martymcmodding/qUINT");
        assert!(Repo::new("a/b", Some(".hidden"), None).is_err());
        assert!(Repo::new("a/b", Some("x/y"), None).is_err());
    }

    #[test]
    fn finds_the_shallowest_shaders_folder() {
        let entries: Vec<PathBuf> = [
            "SweetFX-abc/",
            "SweetFX-abc/Shaders/",
            "SweetFX-abc/Shaders/SMAA.fx",
            "SweetFX-abc/Shaders/SweetFX/Shaders/x.fx",
            "SweetFX-abc/textures/SMAA_AreaTex.dds",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(
            shallowest_dir(&entries, "shaders"),
            Some(PathBuf::from("SweetFX-abc/Shaders"))
        );
        assert_eq!(
            shallowest_dir(&entries, "textures"),
            Some(PathBuf::from("SweetFX-abc/textures"))
        );
        assert_eq!(shallowest_dir(&entries, "presets"), None);
    }

    #[test]
    fn adds_search_paths_once() {
        assert!(includes(
            Some(r".\a\**, .\lzshade-shaders\Shaders\**"),
            EFFECT_PATH
        ));
        assert!(!includes(
            Some(r".\reshade-shaders\Shaders\**"),
            EFFECT_PATH
        ));
        assert!(!includes(None, EFFECT_PATH));
    }

    #[test]
    fn spots_cached_zips() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert!(is_zip_of(
            Path::new(&format!("/c/sweetfx-{sha}.zip")),
            "sweetfx"
        ));
        assert!(!is_zip_of(
            Path::new(&format!("/c/sweetfx-extra-{sha}.zip")),
            "sweetfx"
        ));
        assert!(!is_zip_of(Path::new("/c/sweetfx-main.zip"), "sweetfx"));
    }
}
