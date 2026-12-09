//! Finding Steam games, and on Linux the Proton prefixes they run in.
//!
//! Steam lists its library folders in `steamapps/libraryfolders.vdf`, and
//! each library has an `appmanifest_<app id>.acf` per installed game naming
//! its folder under `steamapps/common`. Proton keeps each game's Wine prefix
//! in the same library, at `steamapps/compatdata/<app id>/pfx`. Where Steam
//! itself is comes from [`platform::steam_roots`].

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::platform;

/// An installed Steam game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SteamGame {
    pub app_id: u32,
    pub name: String,
    /// The game's folder, under `steamapps/common`.
    pub install_dir: PathBuf,
    /// The library folder holding it.
    pub library: PathBuf,
}

impl SteamGame {
    /// The Wine prefix Proton runs the game in, on Linux. It only exists
    /// once the game has been started through Proton.
    pub fn prefix(&self) -> Option<PathBuf> {
        platform::GAMES_RUN_IN_WINE.then(|| {
            self.library
                .join("steamapps")
                .join("compatdata")
                .join(self.app_id.to_string())
                .join("pfx")
        })
    }
}

/// Every installed game Steam knows about, across its library folders.
pub fn installed_games() -> Vec<SteamGame> {
    let mut games = Vec::new();
    for library in libraries() {
        let steamapps = library.join("steamapps");
        let Ok(entries) = fs::read_dir(&steamapps) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let is_manifest = name.starts_with("appmanifest_") && name.ends_with(".acf");
            if let Some(game) = is_manifest
                .then(|| read_manifest(&entry.path(), &library))
                .flatten()
            {
                games.push(game);
            }
        }
    }
    games.sort_by_key(|game| game.app_id);
    games.dedup_by_key(|game| game.app_id);
    games
}

/// The installed game with this app id.
pub fn find(app_id: u32) -> Option<SteamGame> {
    let manifest = format!("appmanifest_{app_id}.acf");
    libraries().into_iter().find_map(|library| {
        read_manifest(&library.join("steamapps").join(&manifest), &library)
            .filter(|game| game.app_id == app_id)
    })
}

/// Installed games whose app id is `query`, or whose name contains it
/// (ignoring case).
pub fn search(query: &str) -> Vec<SteamGame> {
    let query = query.trim();
    if let Ok(app_id) = query.parse::<u32>() {
        return find(app_id).into_iter().collect();
    }
    let needle = query.to_lowercase();
    installed_games()
        .into_iter()
        .filter(|game| game.name.to_lowercase().contains(&needle))
        .collect()
}

/// Every library folder, from each Steam install's libraryfolders.vdf. A
/// Steam folder is a library itself even when the file doesn't say so.
fn libraries() -> Vec<PathBuf> {
    let mut found = Vec::new();
    for root in platform::steam_roots() {
        found.push(root.clone());
        let file = root.join("steamapps").join("libraryfolders.vdf");
        if let Ok(text) = fs::read_to_string(&file) {
            found.extend(library_paths(&text));
        }
    }
    unique_dirs(found)
}

/// Folders that exist, each once however it was reached. They're kept as
/// written: on Windows a resolved path is a `\\?\` one, which other path
/// pieces can't simply be joined onto.
fn unique_dirs(dirs: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    dirs.into_iter()
        .filter(|dir| {
            dir.is_dir()
                && dir
                    .canonicalize()
                    .is_ok_and(|resolved| seen.insert(resolved))
        })
        .collect()
}

/// The `path` of each library in libraryfolders.vdf.
fn library_paths(text: &str) -> Vec<PathBuf> {
    let Some(root) = parse(text) else {
        return Vec::new();
    };
    let Some(folders) = root.get("libraryfolders") else {
        return Vec::new();
    };
    folders
        .entries()
        .iter()
        .filter_map(|(_, folder)| folder.get("path")?.as_str())
        .map(PathBuf::from)
        .collect()
}

fn read_manifest(path: &Path, library: &Path) -> Option<SteamGame> {
    let text = fs::read_to_string(path).ok()?;
    manifest_game(&text, library)
}

fn manifest_game(text: &str, library: &Path) -> Option<SteamGame> {
    let root = parse(text)?;
    let state = root.get("AppState")?;
    let app_id = state.get("appid")?.as_str()?.trim().parse().ok()?;
    let dir = state.get("installdir")?.as_str()?;
    // The folder name comes from a file on disk; keep it to one plain name.
    if dir.is_empty() || dir.contains(['/', '\\']) || dir == "." || dir == ".." {
        return None;
    }
    Some(SteamGame {
        app_id,
        name: state
            .get("name")
            .and_then(Vdf::as_str)
            .unwrap_or(dir)
            .to_owned(),
        install_dir: library.join("steamapps").join("common").join(dir),
        library: library.to_path_buf(),
    })
}

/// Valve's text KeyValues format: quoted keys, each followed by a quoted
/// value or a `{ }` block of more pairs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vdf {
    Str(String),
    Block(Vec<(String, Vdf)>),
}

impl Vdf {
    /// The value under `key`, ignoring case as Steam does.
    pub fn get(&self, key: &str) -> Option<&Vdf> {
        self.entries()
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    pub fn entries(&self) -> &[(String, Vdf)] {
        match self {
            Vdf::Block(entries) => entries,
            Vdf::Str(_) => &[],
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Vdf::Str(s) => Some(s),
            Vdf::Block(_) => None,
        }
    }
}

/// Parses a whole file as one block of pairs. `None` if it's malformed.
pub fn parse(text: &str) -> Option<Vdf> {
    let mut tokens = Tokens { rest: text };
    let entries = parse_block(&mut tokens, false)?;
    Some(Vdf::Block(entries))
}

fn parse_block(tokens: &mut Tokens, nested: bool) -> Option<Vec<(String, Vdf)>> {
    let mut entries = Vec::new();
    loop {
        let key = match tokens.next() {
            Some(Token::Text(key)) => key,
            Some(Token::Close) if nested => return Some(entries),
            None if !nested => return Some(entries),
            _ => return None,
        };
        let value = match tokens.next()? {
            Token::Text(value) => Vdf::Str(value),
            Token::Open => Vdf::Block(parse_block(tokens, true)?),
            Token::Close => return None,
        };
        entries.push((key, value));
    }
}

enum Token {
    Text(String),
    Open,
    Close,
}

struct Tokens<'a> {
    rest: &'a str,
}

impl Tokens<'_> {
    fn next(&mut self) -> Option<Token> {
        loop {
            self.rest = self.rest.trim_start();
            if let Some(comment) = self.rest.strip_prefix("//") {
                self.rest = comment.split_once('\n').map_or("", |(_, after)| after);
                continue;
            }
            break;
        }
        let mut chars = self.rest.chars();
        match chars.next()? {
            '{' => {
                self.rest = chars.as_str();
                Some(Token::Open)
            }
            '}' => {
                self.rest = chars.as_str();
                Some(Token::Close)
            }
            '"' => {
                let mut text = String::new();
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            'n' => text.push('\n'),
                            't' => text.push('\t'),
                            other => text.push(other),
                        },
                        other => text.push(other),
                    }
                }
                self.rest = chars.as_str();
                Some(Token::Text(text))
            }
            // Unquoted tokens run to the next space or brace.
            _ => {
                let end = self
                    .rest
                    .find(|c: char| c.is_whitespace() || c == '{' || c == '}' || c == '"')
                    .unwrap_or(self.rest.len());
                let (text, rest) = self.rest.split_at(end);
                self.rest = rest;
                Some(Token::Text(text.to_owned()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Trimmed from a real file.
    const LIBRARY_FOLDERS: &str = r#"
"libraryfolders"
{
	"0"
	{
		"path"		"/home/someone/.local/share/Steam"
		"label"		""
		"apps"
		{
			"228980"		"484138412"
		}
	}
	"1"
	{
		"path"		"/mnt/nvme/SteamLibrary"
		"apps"
		{
			"881020"		"110000000000"
		}
	}
}
"#;

    const MANIFEST: &str = r#"
"AppState"
{
	"appid"		"881020"
	"Universe"		"1"
	"name"		"Granblue Fantasy: Relink"
	"StateFlags"		"4"
	"installdir"		"Granblue Fantasy Relink"
	"InstalledDepots"
	{
		"881021" { "manifest" "123" }
	}
}
"#;

    #[test]
    fn reads_library_paths() {
        assert_eq!(
            library_paths(LIBRARY_FOLDERS),
            [
                PathBuf::from("/home/someone/.local/share/Steam"),
                PathBuf::from("/mnt/nvme/SteamLibrary"),
            ]
        );
    }

    #[test]
    fn reads_a_manifest() {
        let game = manifest_game(MANIFEST, Path::new("/mnt/nvme/SteamLibrary")).unwrap();
        assert_eq!(game.app_id, 881020);
        assert_eq!(game.name, "Granblue Fantasy: Relink");
        assert_eq!(
            game.install_dir,
            Path::new("/mnt/nvme/SteamLibrary/steamapps/common/Granblue Fantasy Relink")
        );
        if platform::GAMES_RUN_IN_WINE {
            assert_eq!(
                game.prefix().as_deref(),
                Some(Path::new(
                    "/mnt/nvme/SteamLibrary/steamapps/compatdata/881020/pfx"
                ))
            );
        }
    }

    #[test]
    fn refuses_install_dirs_that_escape() {
        let manifest = MANIFEST.replace("Granblue Fantasy Relink", "../../etc");
        assert_eq!(manifest_game(&manifest, Path::new("/lib")), None);
    }

    #[test]
    fn parses_escapes_comments_and_bare_words() {
        let vdf = parse("// comment\n\"a\" \"C:\\\\Games\\\\x\" b { c \"d\" }").unwrap();
        assert_eq!(vdf.get("A").and_then(Vdf::as_str), Some("C:\\Games\\x"));
        assert_eq!(
            vdf.get("b").and_then(|b| b.get("c")).and_then(Vdf::as_str),
            Some("d")
        );
    }

    #[test]
    fn malformed_is_none() {
        assert_eq!(parse("\"a\" { \"b\" \"c\""), None);
        assert_eq!(parse("\"a\""), None);
        assert_eq!(parse("}"), None);
    }
}
