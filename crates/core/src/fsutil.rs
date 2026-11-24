//! File operations that don't leave things half-done.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

/// Folder inside the game folder holding what lzshade moved out of the way.
/// It's on the same drive, so moving even large shader folders is instant.
pub const BACKUP_DIR: &str = ".lzshade-backup";

/// How many backups to keep before deleting the oldest.
const KEEP_BACKUPS: usize = 3;

/// Writes `bytes` to `path` through a temporary file and a rename, so the
/// file is never seen half-written. A symlink at `path` is replaced, not followed.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".lzshade-tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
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

/// Moves whichever of `names` exist in `dir` into a new timestamped folder
/// under `dir/.lzshade-backup`, then deletes all but the newest few backups.
/// Returns the new backup folder, or `None` if there was nothing to move.
pub fn move_aside(dir: &Path, names: &[&str]) -> Result<Option<PathBuf>> {
    let existing: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| dir.join(name).symlink_metadata().is_ok())
        .collect();
    if existing.is_empty() {
        return Ok(None);
    }

    let root = dir.join(BACKUP_DIR);
    let backup = new_backup_dir(&root)?;
    for name in existing {
        fs::rename(dir.join(name), backup.join(name))
            .with_context(|| format!("moving {name} to {}", backup.display()))?;
    }
    prune_backups(&root)?;
    Ok(Some(backup))
}

/// Named `<unix seconds>-<nanoseconds>`, fixed width, so names never repeat
/// and sort oldest first.
fn new_backup_dir(root: &Path) -> Result<PathBuf> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let backup = root.join(format!("{:010}-{:09}", now.as_secs(), now.subsec_nanos()));
    fs::create_dir_all(root).with_context(|| format!("creating {}", root.display()))?;
    fs::create_dir(&backup).with_context(|| format!("creating {}", backup.display()))?;
    Ok(backup)
}

fn prune_backups(root: &Path) -> Result<()> {
    let mut backups: Vec<PathBuf> = fs::read_dir(root)
        .with_context(|| format!("listing {}", root.display()))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_dir())
        .collect();
    // Names are Unix timestamps, so name order is age order.
    backups.sort();
    let excess = backups.len().saturating_sub(KEEP_BACKUPS);
    for old in &backups[..excess] {
        fs::remove_dir_all(old)
            .with_context(|| format!("removing old backup {}", old.display()))?;
    }
    Ok(())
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
    fn moves_only_existing_and_prunes() {
        let dir = temp_dir("move-aside");
        assert_eq!(move_aside(&dir, &["dxgi.dll"]).unwrap(), None);

        for round in 0..5 {
            fs::write(dir.join("dxgi.dll"), format!("{round}")).unwrap();
            fs::create_dir_all(dir.join("reshade-shaders")).unwrap();
            let backup = move_aside(&dir, &["dxgi.dll", "reshade-shaders", "missing"])
                .unwrap()
                .unwrap();
            assert!(backup.join("dxgi.dll").is_file());
            assert!(backup.join("reshade-shaders").is_dir());
            assert!(!dir.join("dxgi.dll").exists());
        }
        let kept = fs::read_dir(dir.join(BACKUP_DIR)).unwrap().count();
        assert_eq!(kept, KEEP_BACKUPS);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn atomic_write_replaces_symlink() {
        let dir = temp_dir("atomic");
        fs::write(dir.join("target"), "original").unwrap();
        std::os::unix::fs::symlink(dir.join("target"), dir.join("link")).unwrap();
        write_atomic(&dir.join("link"), b"new").unwrap();
        assert_eq!(fs::read_to_string(dir.join("target")).unwrap(), "original");
        assert_eq!(fs::read_to_string(dir.join("link")).unwrap(), "new");
        fs::remove_dir_all(&dir).unwrap();
    }
}
