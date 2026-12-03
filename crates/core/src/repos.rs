//! Extra shader repositories from GitHub, on top of a game's shader packs or
//! on their own. Each game has its own list, the `repos:` list in its file
//! (see [`crate::games`]).
//!
//! Each repo's `Shaders` and `Textures` folders go into the game folder as
//! `lzshade-shaders/Shaders/<name>` and `lzshade-shaders/Textures/<name>`,
//! and a `ComputeShaders` folder beside its `Shaders` goes into
//! `lzshade-shaders/ComputeShaders/<name>`. That's apart from packs' folders
//! (like `reshade-shaders`), so a pack update never removes them, and ReShade
//! finds them through search paths lzshade adds to ReShade.ini. Compute
//! shaders get a search path of their own, added only for games whose API
//! runs them: under Direct3D 9, ReShade would list each one as failing to
//! compile.
//!
//! Repos are downloaded on this machine straight from GitHub, as zips of a
//! commit, so git isn't needed and nothing is re-hosted. lzshade follows each
//! repo's latest commit on its default branch, or on a chosen branch.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::renderer::GraphicsApi;
use crate::report::Reporter;
use crate::reshade::SearchPaths;
use crate::{archive, download, fsutil, paths};

/// The folder in the game folder holding every repo's files.
pub const DIR: &str = "lzshade-shaders";

/// The folder in [`DIR`] holding every repo's compute shaders.
const COMPUTE_DIR: &str = "ComputeShaders";

const EFFECT_PATH: &str = r".\lzshade-shaders\Shaders\**";
const COMPUTE_PATH: &str = r".\lzshade-shaders\ComputeShaders\**";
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
        && s != "."
        && s != ".."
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

/// Where a repo's compute shaders go, relative to the game folder.
pub fn compute_shaders_dir(name: &str) -> PathBuf {
    Path::new(DIR).join(COMPUTE_DIR).join(name)
}

/// Every folder a repo's files go in, relative to the game folder.
fn dirs(name: &str) -> [PathBuf; 3] {
    [
        shaders_dir(name),
        compute_shaders_dir(name),
        textures_dir(name),
    ]
}

/// Whether the repo's effects are in the game folder.
pub fn is_present(game_dir: &Path, name: &str) -> bool {
    game_dir.join(shaders_dir(name)).is_dir()
}

/// Replaces the repo's files in the game folder with the zip's. Returns how
/// many files were written.
///
/// The zip's shallowest `Shaders` folder (any case) is taken as the effects,
/// a `ComputeShaders` folder beside it as the compute shaders, and the
/// shallowest `Textures` folder as the textures; the rest is ignored.
/// They're unpacked into a staging folder first and swapped in at the end,
/// so an update that's cut short leaves the previous files in place.
pub fn extract(zip: &Path, game_dir: &Path, name: &str, reporter: &dyn Reporter) -> Result<usize> {
    let layout = layout(zip, name)?;

    reporter.step(&format!("Extracting {name}"));
    let staging = fsutil::fresh_staging(game_dir)?;
    let written = archive::extract(
        zip,
        &staging,
        |inner| {
            let from = |dir: Option<&Path>| inner.strip_prefix(dir?).ok();
            if let Some(rest) = from(Some(&layout.shaders)) {
                Some(shaders_dir(name).join(rest))
            } else if let Some(rest) = from(layout.compute.as_deref()) {
                Some(compute_shaders_dir(name).join(rest))
            } else {
                from(layout.textures.as_deref()).map(|rest| textures_dir(name).join(rest))
            }
        },
        reporter,
    )?;

    for (tag, dir) in [
        ("replaced-shaders", shaders_dir(name)),
        ("replaced-compute", compute_shaders_dir(name)),
        ("replaced-textures", textures_dir(name)),
    ] {
        let from = staging.join(&dir);
        let to = game_dir.join(&dir);
        if to.symlink_metadata().is_ok() {
            fs::rename(&to, staging.join(tag))
                .with_context(|| format!("moving {name}'s old files out of the way"))?;
        }
        if from.symlink_metadata().is_err() {
            continue;
        }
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

/// Where a repo's folders are in its zip.
#[derive(Debug, PartialEq, Eq)]
struct Layout {
    shaders: PathBuf,
    /// A `ComputeShaders` folder beside `shaders`. One inside it is already
    /// part of the effects.
    compute: Option<PathBuf>,
    textures: Option<PathBuf>,
}

fn layout(zip: &Path, name: &str) -> Result<Layout> {
    let Some(layout) = layout_of(&archive::entry_names(zip)?) else {
        bail!("{name} has no Shaders folder, so ReShade wouldn't find any effects in it");
    };
    Ok(layout)
}

/// The layout of a zip with these entries, or `None` without a `Shaders`
/// folder.
fn layout_of(entries: &[PathBuf]) -> Option<Layout> {
    let shaders = shallowest_dir(entries, "shaders")?;
    Some(Layout {
        compute: beside(entries, &shaders, "computeshaders"),
        textures: shallowest_dir(entries, "textures"),
        shaders,
    })
}

/// The folder called `name` (any case) next to `dir` among the zip's
/// entries.
fn beside(entries: &[PathBuf], dir: &Path, name: &str) -> Option<PathBuf> {
    let parent = dir.parent()?;
    entries.iter().find_map(|entry| {
        let mut components = entry.strip_prefix(parent).ok()?.components();
        let folder = components.next()?;
        // Like `shallowest_dir`, only a folder with something in it counts.
        components.next()?;
        folder
            .as_os_str()
            .to_str()?
            .eq_ignore_ascii_case(name)
            .then(|| parent.join(folder))
    })
}

/// Deletes the repo's files from the game folder.
pub fn remove_files(game_dir: &Path, name: &str) -> Result<()> {
    for dir in dirs(name) {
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

/// The search paths ReShade needs for the repos' folders in `game_dir`.
///
/// The compute shaders' path is only included when a repo has put some in
/// and the game's API runs them: ReShade reports every compute shader as
/// failing under Direct3D 9, and a path to a folder that isn't there only
/// earns a warning in its log.
pub fn search_paths(game_dir: &Path, api: GraphicsApi) -> SearchPaths {
    let mut effects = vec![EFFECT_PATH.to_owned()];
    let compute = game_dir.join(DIR).join(COMPUTE_DIR);
    if api.runs_compute_shaders() && fs::read_dir(compute).is_ok_and(|mut d| d.next().is_some()) {
        effects.push(COMPUTE_PATH.to_owned());
    }
    SearchPaths {
        effects,
        textures: vec![TEXTURE_PATH.to_owned()],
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
        assert_eq!(parse_github("../.."), None);
        assert_eq!(parse_github("github.com/owner/."), None);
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

    fn paths(entries: &[&str]) -> Vec<PathBuf> {
        entries.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn takes_compute_shaders_beside_the_shaders_folder() {
        let layout = layout_of(&paths(&[
            "GShade-abc/Shaders/SMAA.fx",
            "GShade-abc/computeshaders/BilateralCS.fx",
            "GShade-abc/Textures/AreaTex.png",
            "GShade-abc/Fonts/font.ttf",
        ]))
        .unwrap();
        assert_eq!(
            layout,
            Layout {
                shaders: PathBuf::from("GShade-abc/Shaders"),
                compute: Some(PathBuf::from("GShade-abc/computeshaders")),
                textures: Some(PathBuf::from("GShade-abc/Textures")),
            }
        );

        // Inside the Shaders folder, they're installed with the effects.
        let inside = layout_of(&paths(&[
            "r-abc/Shaders/x.fx",
            "r-abc/Shaders/ComputeShaders/y.fx",
        ]))
        .unwrap();
        assert_eq!(inside.compute, None);
        // Anywhere else, they belong to something other than the effects.
        let elsewhere = layout_of(&paths(&[
            "r-abc/Shaders/x.fx",
            "r-abc/docs/ComputeShaders/y.fx",
        ]))
        .unwrap();
        assert_eq!(elsewhere.compute, None);
        // Even when that's shallower than the one beside the effects.
        let deeper = layout_of(&paths(&[
            "r-abc/ComputeShaders/old.fx",
            "r-abc/src/Shaders/x.fx",
            "r-abc/src/ComputeShaders/y.fx",
        ]))
        .unwrap();
        assert_eq!(
            deeper.compute,
            Some(PathBuf::from("r-abc/src/ComputeShaders"))
        );
        // Shaders at the top of the zip.
        let top = layout_of(&paths(&["Shaders/x.fx", "ComputeShaders/y.fx"])).unwrap();
        assert_eq!(top.compute, Some(PathBuf::from("ComputeShaders")));
        // Compute shaders alone aren't enough to install a repo.
        assert_eq!(layout_of(&paths(&["r-abc/ComputeShaders/y.fx"])), None);
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lzshade-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct Quiet;
    impl Reporter for Quiet {
        fn step(&self, _: &str) {}
    }

    #[test]
    fn extracts_and_removes_compute_shaders() {
        use std::io::Write;

        let dir = temp_dir("repo-compute");
        let zip_path = dir.join("gshade.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&zip_path).unwrap());
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for name in [
            "GShade-abc/Shaders/SMAA.fx",
            "GShade-abc/ComputeShaders/BilateralCS.fx",
            "GShade-abc/Textures/AreaTex.png",
            "GShade-abc/Fonts/font.ttf",
        ] {
            zip.start_file(name, options).unwrap();
            zip.write_all(name.as_bytes()).unwrap();
        }
        zip.finish().unwrap();

        let game = dir.join("game");
        fs::create_dir_all(&game).unwrap();
        assert_eq!(extract(&zip_path, &game, "gshade", &Quiet).unwrap(), 3);
        let shaders = game.join(DIR).join("Shaders/gshade/SMAA.fx");
        let compute = game.join(DIR).join("ComputeShaders/gshade/BilateralCS.fx");
        let texture = game.join(DIR).join("Textures/gshade/AreaTex.png");
        for file in [&shaders, &compute, &texture] {
            assert!(file.is_file(), "{} is missing", file.display());
        }
        assert!(!game.join(DIR).join("Fonts").exists());

        // An update swaps every folder; a file gone from the repo goes too.
        fs::write(compute.with_file_name("Retired.fx"), "").unwrap();
        extract(&zip_path, &game, "gshade", &Quiet).unwrap();
        assert!(compute.is_file());
        assert!(!compute.with_file_name("Retired.fx").exists());

        // A commit that drops the compute shaders takes them out.
        let without = dir.join("without-compute.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&without).unwrap());
        zip.start_file("GShade-def/Shaders/SMAA.fx", options)
            .unwrap();
        zip.finish().unwrap();
        extract(&without, &game, "gshade", &Quiet).unwrap();
        assert!(shaders.is_file());
        assert!(!game.join(compute_shaders_dir("gshade")).exists());
        assert!(!game.join(textures_dir("gshade")).exists());
        extract(&zip_path, &game, "gshade", &Quiet).unwrap();

        remove_files(&game, "gshade").unwrap();
        for file in [&shaders, &compute, &texture] {
            assert!(!file.exists(), "{} is still there", file.display());
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn adds_the_compute_path_only_where_it_runs() {
        let game = temp_dir("repo-compute-paths");
        let compute_path = COMPUTE_PATH.to_owned();
        let has_compute = |api| search_paths(&game, api).effects.contains(&compute_path);

        // No repo has put compute shaders in.
        assert!(!has_compute(GraphicsApi::Dxgi));
        fs::create_dir_all(game.join(DIR).join(COMPUTE_DIR)).unwrap();
        assert!(!has_compute(GraphicsApi::Dxgi));

        fs::create_dir_all(game.join(compute_shaders_dir("gshade"))).unwrap();
        assert!(has_compute(GraphicsApi::Dxgi));
        assert!(has_compute(GraphicsApi::OpenGl));
        assert!(!has_compute(GraphicsApi::D3d9));
        // The effects and textures are there either way.
        let d3d9 = search_paths(&game, GraphicsApi::D3d9);
        assert_eq!(d3d9.effects, [EFFECT_PATH]);
        assert_eq!(d3d9.textures, [TEXTURE_PATH]);
        fs::remove_dir_all(&game).unwrap();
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
