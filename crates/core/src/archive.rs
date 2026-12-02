//! Reading zip files without letting their contents escape the destination.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use zip::ZipArchive;

use crate::report::{Reporter, Unit};

pub fn open(path: &Path) -> Result<ZipArchive<File>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    ZipArchive::new(file).with_context(|| format!("{} isn't a valid zip file", path.display()))
}

/// Reads one file out of a zip.
pub fn read_entry(zip_path: &Path, name: &str) -> Result<Vec<u8>> {
    let mut archive = open(zip_path)?;
    let mut entry = archive
        .by_name(name)
        .with_context(|| format!("{name} not found in {}", zip_path.display()))?;
    let mut bytes = Vec::new();
    entry
        .read_to_end(&mut bytes)
        .with_context(|| format!("reading {name} from {}", zip_path.display()))?;
    Ok(bytes)
}

/// The path of every file and folder in the zip. Entries with unsafe paths
/// are left out; [`extract`] refuses those anyway.
pub fn entry_names(zip_path: &Path) -> Result<Vec<PathBuf>> {
    let mut archive = open(zip_path)?;
    let mut names = Vec::with_capacity(archive.len());
    for index in 0..archive.len() {
        let entry = archive
            .by_index_raw(index)
            .with_context(|| format!("reading entry {index} of {}", zip_path.display()))?;
        names.extend(entry.enclosed_name());
    }
    Ok(names)
}

/// Extracts files into `dest`.
///
/// `map` gets each file's path inside the zip and returns where it should go
/// under `dest`, or `None` to skip it. Symlinks in the zip are skipped, and a
/// symlink already at a destination path is replaced rather than written through.
/// Returns how many files were written.
pub fn extract(
    zip_path: &Path,
    dest: &Path,
    mut map: impl FnMut(&Path) -> Option<PathBuf>,
    reporter: &dyn Reporter,
) -> Result<usize> {
    let mut archive = open(zip_path)?;
    let total = archive.len() as u64;
    let mut written = 0;

    for index in 0..archive.len() {
        if reporter.cancelled() {
            reporter.progress_done();
            bail!("cancelled");
        }
        let mut entry = archive
            .by_index(index)
            .with_context(|| format!("reading entry {index} of {}", zip_path.display()))?;
        reporter.progress(index as u64 + 1, Some(total), Unit::Files);

        if entry.is_symlink() {
            continue;
        }
        let Some(inner) = entry.enclosed_name() else {
            bail!(
                "{} contains an unsafe path: {:?}",
                zip_path.display(),
                entry.name().unwrap_or_default()
            );
        };
        if entry.is_dir() {
            continue;
        }
        let Some(relative) = map(&inner) else {
            continue;
        };
        if !is_plain_relative(&relative) {
            bail!("refusing to extract to {}", relative.display());
        }

        let target = dest.join(&relative);
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        if target
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_symlink())
        {
            fs::remove_file(&target).with_context(|| format!("removing {}", target.display()))?;
        }
        let mut out =
            File::create(&target).with_context(|| format!("creating {}", target.display()))?;
        io::copy(&mut entry, &mut out)
            .with_context(|| format!("extracting {}", inner.display()))?;
        written += 1;
    }
    reporter.progress_done();
    Ok(written)
}

/// A relative path made only of normal names: no `..`, root or prefix.
pub fn is_plain_relative(path: &Path) -> bool {
    path.components().next().is_some()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_relative_paths() {
        assert!(is_plain_relative(Path::new(
            "reshade-shaders/Shaders/CAS.fx"
        )));
        assert!(!is_plain_relative(Path::new("../x")));
        assert!(!is_plain_relative(Path::new("/etc/passwd")));
        assert!(!is_plain_relative(Path::new("")));
    }
}
