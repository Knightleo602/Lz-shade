//! File operations that don't leave things half-done.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Folder inside the game folder where new shader files are unpacked before
/// they're swapped in, so an update that's cut short never leaves half a
/// folder in place.
pub const STAGING_DIR: &str = ".lzshade-staging";

/// Writes `bytes` to `path` through a temporary file and a rename, so the
/// file is never seen half-written, even after a crash or power loss. A
/// symlink at `path` (or at the temporary file's name) is replaced, not
/// followed.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".lzshade-tmp");
    let tmp = PathBuf::from(tmp);
    // Left by an earlier run that was cut short. Removing it first, and
    // creating the file new, means a symlink planted there isn't written
    // through.
    match fs::remove_file(&tmp) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => {
            return Err(err).with_context(|| format!("removing {}", tmp.display()));
        }
        _ => {}
    }
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        });
    if let Err(err) = written {
        let _ = fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("writing {}", tmp.display()));
    }
    fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Whether two paths lead to the same place. Wine hands out paths through
/// its `dosdevices` links (`.../dosdevices/z:/mnt/...`), so they're
/// compared after resolving links, falling back to comparing as written.
pub fn same_path(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Deletes a file, folder or symlink. A symlink is removed itself; what it
/// points to is never touched.
pub fn remove_path(path: &Path) -> Result<()> {
    let meta = path
        .symlink_metadata()
        .with_context(|| format!("reading {}", path.display()))?;
    if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
    .with_context(|| format!("removing {}", path.display()))
}

/// How many files are at or under `path`, not following symlinks.
pub fn count_files(path: &Path) -> usize {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_dir() => fs::read_dir(path)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| count_files(&entry.path()))
                    .sum()
            })
            .unwrap_or(0),
        Ok(_) => 1,
        Err(_) => 0,
    }
}

/// Total size of the files under `path`, not following symlinks. Unreadable
/// entries count as zero.
pub fn dir_size(path: &Path) -> u64 {
    let Ok(meta) = path.symlink_metadata() else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    fs::read_dir(path)
        .map(|entries| entries.flatten().map(|entry| dir_size(&entry.path())).sum())
        .unwrap_or(0)
}

/// An empty staging folder in `dir`, clearing out anything an interrupted
/// update left there.
pub fn fresh_staging(dir: &Path) -> Result<PathBuf> {
    let staging = dir.join(STAGING_DIR);
    if staging.symlink_metadata().is_ok() {
        remove_path(&staging)?;
    }
    fs::create_dir(&staging).with_context(|| format!("creating {}", staging.display()))?;
    Ok(staging)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lzshade-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn staging_starts_empty() {
        let dir = temp_dir("staging");
        // Left by an update that was cut short.
        fs::create_dir_all(dir.join(STAGING_DIR).join("reshade-shaders")).unwrap();
        fs::write(dir.join(STAGING_DIR).join("reshade-shaders/partial.fx"), "").unwrap();
        let staging = fresh_staging(&dir).unwrap();
        assert_eq!(fs::read_dir(&staging).unwrap().count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn atomic_write_replaces_symlink() {
        let dir = temp_dir("atomic");
        fs::write(dir.join("target"), "original").unwrap();
        std::os::unix::fs::symlink(dir.join("target"), dir.join("link")).unwrap();
        write_atomic(&dir.join("link"), b"new").unwrap();
        assert_eq!(fs::read_to_string(dir.join("target")).unwrap(), "original");
        assert_eq!(fs::read_to_string(dir.join("link")).unwrap(), "new");

        // A symlink waiting at the temporary name isn't written through.
        std::os::unix::fs::symlink(dir.join("target"), dir.join("file.lzshade-tmp")).unwrap();
        write_atomic(&dir.join("file"), b"mine").unwrap();
        assert_eq!(fs::read_to_string(dir.join("target")).unwrap(), "original");
        assert_eq!(fs::read_to_string(dir.join("file")).unwrap(), "mine");
        fs::remove_dir_all(&dir).unwrap();
    }
}
