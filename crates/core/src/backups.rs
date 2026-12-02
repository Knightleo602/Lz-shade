//! Backups of what lzshade takes out of a game folder, and putting them back.
//!
//! Each install, update or uninstall that replaces something makes one
//! backup, `.lzshade-backup/<unix time>` in the game folder, and only the
//! newest few are kept. A backup holds what can't simply be downloaded
//! again: ReShade's `dxgi.dll`, a pack's folders that hold the user's own
//! edits (its `backup` list, like gposingway's presets), files the user
//! added to a pack's other folders, and on uninstall everything lzshade took
//! out. Its `backup.json` says which entries replace the game folder's whole
//! and which hold single files to merge back into a folder.
//!
//! Restoring a backup first backs up whatever it replaces, so restoring
//! again puts that back. (Files a restore merges in where there were none
//! stay.)

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::fsutil;

/// The folder inside the game folder that holds the backups. It's on the
/// same drive, so moving even large folders into it is instant.
pub const DIR: &str = ".lzshade-backup";

/// How many backups to keep before deleting the oldest.
const KEEP: usize = 3;

/// Each backup's record of what it holds.
const MANIFEST: &str = "backup.json";

/// What a backup holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// What made it, for `lzshade backup list`.
    #[serde(default)]
    pub note: String,
    /// Top-level files and folders that replace the game folder's own whole.
    #[serde(default)]
    pub whole: Vec<String>,
    /// Top-level folders holding single files, each to be put back into the
    /// game folder's folder of the same name.
    #[serde(default)]
    pub merged: Vec<String>,
}

/// A backup being made. Its folder is only created once something goes in.
#[derive(Debug)]
pub struct Backup {
    game_dir: PathBuf,
    path: Option<PathBuf>,
    manifest: Manifest,
}

impl Backup {
    pub fn new(game_dir: &Path, note: impl Into<String>) -> Self {
        Self {
            game_dir: game_dir.to_path_buf(),
            path: None,
            manifest: Manifest {
                note: note.into(),
                ..Manifest::default()
            },
        }
    }

    /// Moves whichever of `names` (top-level entries of the game folder)
    /// exist into the backup, whole.
    pub fn take_whole(&mut self, names: &[&str]) -> Result<()> {
        for name in names {
            let from = self.game_dir.join(name);
            if from.symlink_metadata().is_err() {
                continue;
            }
            let to = self.folder()?.join(name);
            fs::rename(&from, &to).with_context(|| format!("moving {name} into a backup"))?;
            if !self.manifest.whole.iter().any(|entry| entry == name) {
                self.manifest.whole.push((*name).to_owned());
            }
            self.save()?;
        }
        Ok(())
    }

    /// Moves one file, `relative` to the game folder, into the backup, to
    /// be merged back into its folder on restore.
    pub fn take_file(&mut self, relative: &Path) -> Result<()> {
        let Some(top) = relative
            .components()
            .next()
            .and_then(|c| c.as_os_str().to_str())
            .map(str::to_owned)
        else {
            return Ok(());
        };
        let from = self.game_dir.join(relative);
        let to = self.folder()?.join(relative);
        if let Some(dir) = to.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        fs::rename(&from, &to)
            .with_context(|| format!("moving {} into a backup", relative.display()))?;
        if !self.manifest.merged.contains(&top) {
            self.manifest.merged.push(top);
        }
        self.save()
    }

    /// Finishes the backup, deleting all but the newest few. Returns its
    /// folder, or `None` if nothing went in.
    pub fn finish(self) -> Result<Option<PathBuf>> {
        if self.path.is_some() {
            prune(&self.game_dir.join(DIR))?;
        }
        Ok(self.path)
    }

    fn folder(&mut self) -> Result<PathBuf> {
        if let Some(path) = &self.path {
            return Ok(path.clone());
        }
        let root = self.game_dir.join(DIR);
        fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        // `<unix seconds>-<nanoseconds>`, fixed width, so names never repeat
        // and sort oldest first.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let path = root.join(format!("{:010}-{:09}", now.as_secs(), now.subsec_nanos()));
        fs::create_dir(&path).with_context(|| format!("creating {}", path.display()))?;
        self.path = Some(path.clone());
        Ok(path)
    }

    fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        fsutil::write_atomic(
            &path.join(MANIFEST),
            serde_json::to_string_pretty(&self.manifest)?.as_bytes(),
        )
    }
}

/// Deletes all but the newest [`KEEP`] backups.
fn prune(root: &Path) -> Result<()> {
    let mut backups = folders(root)?;
    let excess = backups.len().saturating_sub(KEEP);
    for old in backups.drain(..excess) {
        fs::remove_dir_all(&old)
            .with_context(|| format!("removing old backup {}", old.display()))?;
    }
    Ok(())
}

/// The backup folders, oldest first (their names are timestamps).
fn folders(root: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("listing {}", root.display())),
    };
    let mut backups: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    backups.sort();
    Ok(backups)
}

/// One backup in a game folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    /// Its folder's name, which `restore` takes.
    pub name: String,
    pub path: PathBuf,
    /// When it was made, in Unix seconds.
    pub created: u64,
    pub manifest: Manifest,
    /// Its size in bytes.
    pub size: u64,
}

impl Entry {
    fn read(path: PathBuf) -> Self {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let created = name
            .split('-')
            .next()
            .and_then(|secs| secs.parse().ok())
            .unwrap_or(0);
        let manifest = fs::read_to_string(path.join(MANIFEST))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| Manifest {
                // From before backups recorded what they hold: everything in
                // them replaced the game folder's own whole.
                whole: fs::read_dir(&path)
                    .map(|entries| {
                        let mut names: Vec<String> = entries
                            .flatten()
                            .map(|entry| entry.file_name().to_string_lossy().into_owned())
                            .filter(|name| name != MANIFEST)
                            .collect();
                        names.sort();
                        names
                    })
                    .unwrap_or_default(),
                ..Manifest::default()
            });
        let size = fsutil::dir_size(&path);
        Self {
            name,
            path,
            created,
            manifest,
            size,
        }
    }
}

/// The game folder's backups, newest first.
pub fn list(game_dir: &Path) -> Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = folders(&game_dir.join(DIR))?
        .into_iter()
        .map(Entry::read)
        .collect();
    entries.reverse();
    Ok(entries)
}

/// What [`restore`] did.
#[derive(Debug, Clone)]
pub struct Restored {
    /// The backup that was put back; it's gone now.
    pub restored: Entry,
    /// Where what it replaced went, if anything did.
    pub replaced: Option<PathBuf>,
}

/// Puts a backup (the newest, without `name`) back into the game folder.
/// What it replaces goes into a new backup first.
pub fn restore(game_dir: &Path, name: Option<&str>) -> Result<Restored> {
    let entries = list(game_dir)?;
    let entry = match name {
        None => entries
            .first()
            .with_context(|| format!("there are no backups in {}", game_dir.join(DIR).display()))?,
        Some(name) => entries
            .iter()
            .find(|entry| entry.name == name)
            .with_context(|| format!("there's no backup called {name}"))?,
    }
    .clone();

    // The manifest is a file in the game folder, so a name in it that could
    // reach outside the game folder or the backup is refused, not followed.
    if let Some(bad) = entry
        .manifest
        .whole
        .iter()
        .chain(&entry.manifest.merged)
        .find(|name| !is_top_level_name(name))
    {
        bail!(
            "backup {} lists {bad:?}, which isn't a plain name in the game folder; not restoring it",
            entry.name
        );
    }

    let mut replaced = Backup::new(game_dir, format!("before restoring {}", entry.name));
    for name in &entry.manifest.whole {
        let from = entry.path.join(name);
        if from.symlink_metadata().is_err() {
            continue;
        }
        replaced.take_whole(&[name])?;
        fs::rename(&from, game_dir.join(name)).with_context(|| format!("putting {name} back"))?;
    }
    for folder in &entry.manifest.merged {
        for file in files_under(&entry.path.join(folder)) {
            let relative = Path::new(folder).join(&file);
            let target = game_dir.join(&relative);
            if target.symlink_metadata().is_ok() {
                replaced.take_file(&relative)?;
            }
            if let Some(dir) = target.parent() {
                fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            }
            fs::rename(entry.path.join(&relative), &target)
                .with_context(|| format!("putting {} back", relative.display()))?;
        }
    }
    fsutil::remove_path(&entry.path)?;
    let replaced = replaced.finish()?;
    Ok(Restored {
        restored: entry,
        replaced,
    })
}

/// A single file or folder name, with no `..` or path separators.
fn is_top_level_name(name: &str) -> bool {
    let path = Path::new(name);
    crate::archive::is_plain_relative(path) && path.components().count() == 1
}

/// Deletes every backup in the game folder. Returns how many bytes that
/// freed.
pub fn clear(game_dir: &Path) -> Result<u64> {
    let root = game_dir.join(DIR);
    if root.symlink_metadata().is_err() {
        return Ok(0);
    }
    let size = fsutil::dir_size(&root);
    fsutil::remove_path(&root)?;
    Ok(size)
}

/// Every file under `dir`, relative to it, not following symlinks (a
/// symlink counts as a file). Empty when `dir` isn't a folder.
pub fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let Ok(entries) = fs::read_dir(dir.join(&relative)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = relative.join(entry.file_name());
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(path),
                Ok(_) => found.push(path),
                Err(_) => {}
            }
        }
    }
    found.sort();
    found
}

/// A Unix time as `YYYY-MM-DD HH:MM UTC`.
pub fn format_time(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let minutes = secs % 86_400 / 60;
    // Howard Hinnant's days-to-civil algorithm.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        minutes / 60,
        minutes % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lzshade-test-backups-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn keeps_only_the_newest_few() {
        let dir = temp_dir("prune");
        assert_eq!(Backup::new(&dir, "nothing").finish().unwrap(), None);
        for round in 0..5 {
            fs::write(dir.join("dxgi.dll"), format!("{round}")).unwrap();
            let mut backup = Backup::new(&dir, format!("round {round}"));
            backup.take_whole(&["dxgi.dll", "missing"]).unwrap();
            let path = backup.finish().unwrap().unwrap();
            assert_eq!(
                fs::read_to_string(path.join("dxgi.dll")).unwrap(),
                round.to_string()
            );
        }
        let entries = list(&dir).unwrap();
        assert_eq!(entries.len(), KEEP);
        assert_eq!(entries[0].manifest.note, "round 4");
        assert_eq!(entries[0].manifest.whole, ["dxgi.dll"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn restores_whole_and_merged_entries_and_can_be_undone() {
        let dir = temp_dir("restore");
        fs::create_dir_all(dir.join("presets")).unwrap();
        fs::write(dir.join("presets/mine.ini"), "edited").unwrap();
        fs::create_dir_all(dir.join("shaders/Sub")).unwrap();
        fs::write(dir.join("shaders/Sub/added.fx"), "my own").unwrap();

        let mut backup = Backup::new(&dir, "update");
        backup.take_whole(&["presets"]).unwrap();
        backup.take_file(Path::new("shaders/Sub/added.fx")).unwrap();
        backup.finish().unwrap().unwrap();
        // The update put new versions in.
        fs::create_dir_all(dir.join("presets")).unwrap();
        fs::write(dir.join("presets/mine.ini"), "fresh").unwrap();
        fs::write(dir.join("shaders/new.fx"), "new").unwrap();

        let restored = restore(&dir, None).unwrap();
        assert_eq!(restored.restored.manifest.merged, ["shaders"]);
        assert_eq!(
            fs::read_to_string(dir.join("presets/mine.ini")).unwrap(),
            "edited"
        );
        assert_eq!(
            fs::read_to_string(dir.join("shaders/Sub/added.fx")).unwrap(),
            "my own"
        );
        assert!(
            dir.join("shaders/new.fx").is_file(),
            "merging keeps the rest"
        );

        // Restoring again undoes it.
        let undone = restore(&dir, None).unwrap();
        assert_eq!(
            undone.restored.manifest.note,
            format!("before restoring {}", restored.restored.name)
        );
        assert_eq!(
            fs::read_to_string(dir.join("presets/mine.ini")).unwrap(),
            "fresh"
        );
        assert_eq!(list(&dir).unwrap().len(), 1);

        assert!(restore(&dir, Some("nope")).is_err());
        assert!(clear(&dir).unwrap() > 0);
        assert!(list(&dir).unwrap().is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reads_backups_from_before_manifests() {
        let dir = temp_dir("legacy");
        let old = dir.join(DIR).join("1795577968-942536687");
        fs::create_dir_all(old.join("reshade-shaders")).unwrap();
        fs::write(old.join("dxgi.dll"), "old").unwrap();
        let entries = list(&dir).unwrap();
        assert_eq!(entries[0].manifest.whole, ["dxgi.dll", "reshade-shaders"]);
        assert_eq!(entries[0].created, 1_795_577_968);
        restore(&dir, None).unwrap();
        assert!(dir.join("reshade-shaders").is_dir());
        assert_eq!(fs::read_to_string(dir.join("dxgi.dll")).unwrap(), "old");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_manifest_names_outside_the_game_folder() {
        let dir = temp_dir("escape");
        let backup = dir.join(DIR).join("1795577968-000000000");
        fs::create_dir_all(&backup).unwrap();
        fs::write(
            backup.join(MANIFEST),
            r#"{"note": "x", "whole": ["../outside"], "merged": []}"#,
        )
        .unwrap();
        let err = format!("{:#}", restore(&dir, None).unwrap_err());
        assert!(err.contains("isn't a plain name"), "{err}");
        assert!(backup.is_dir(), "the backup is left as it is");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn formats_times() {
        assert_eq!(format_time(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_time(1_795_577_968), "2026-11-25 03:39 UTC");
    }
}
