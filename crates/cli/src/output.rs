//! Terminal output shared by the commands: progress, rows and questions.

use std::cell::Cell;
use std::io::{self, IsTerminal, Write};

use anyhow::{Result, bail};
use lzshade_core::games::Games;
use lzshade_core::renderer::{Origin, Renderer};
use lzshade_core::report::{Reporter, Unit};

/// Prints steps to stdout and a single redrawn progress line to stderr.
pub struct TermReporter {
    tty: bool,
    /// Last number drawn, to skip redraws that wouldn't change anything.
    last: Cell<Option<u64>>,
}

impl TermReporter {
    pub fn new() -> Self {
        Self {
            tty: io::stderr().is_terminal(),
            last: Cell::new(None),
        }
    }
}

impl Reporter for TermReporter {
    fn step(&self, message: &str) {
        println!("==> {message}");
    }

    fn progress(&self, done: u64, total: Option<u64>, unit: Unit) {
        if !self.tty {
            return;
        }
        let percent = total.filter(|&t| t > 0).map(|t| done * 100 / t);
        let key = percent.unwrap_or(done >> 20);
        if self.last.get() == Some(key) {
            return;
        }
        self.last.set(Some(key));

        let amount = match unit {
            Unit::Bytes => format!(
                "{} / {}",
                megabytes(done),
                total.map_or("?".into(), megabytes)
            ),
            Unit::Files => format!(
                "{done} / {} files",
                total.map_or("?".into(), |t| t.to_string())
            ),
        };
        match percent {
            Some(percent) => eprint!("\r    {percent:>3}%  {amount}    "),
            None => eprint!("\r    {amount}    "),
        }
        let _ = io::stderr().flush();
    }

    fn progress_done(&self) {
        if self.tty && self.last.take().is_some() {
            eprintln!();
        }
    }

    fn output(&self, line: &str) {
        println!("{line}");
    }
}

/// One `label  value` line of a report.
pub fn row(label: &str, value: &str) {
    println!("  {label:<16}{value}");
}

/// A game's graphics API and bitness, and where each came from.
pub fn describe_renderer(renderer: &Renderer) -> String {
    let api = renderer.api.describe();
    let bits = renderer.bits.describe();
    if renderer.api_from == renderer.bits_from {
        format!("{api}, {bits} ({})", renderer.api_from.describe())
    } else {
        format!(
            "{api} ({}), {bits} ({})",
            renderer.api_from.describe(),
            renderer.bits_from.describe()
        )
    }
}

/// What a report adds about a game's API and bitness: a guess lzshade
/// made, or an install that no longer matches the exe.
pub fn renderer_notes(renderer: &Renderer) -> Vec<String> {
    let mut notes = Vec::new();
    if renderer.api_from == Origin::Assumed {
        notes.push(
            "the exe imports no graphics API, so lzshade goes with Direct3D 10–12 (dxgi.dll); \
             set `api:` in the game's file if the game uses another"
                .to_owned(),
        );
    }
    if let Some(settings) = renderer.exe_disagrees() {
        notes.push(format!(
            "ReShade stays as it was installed, though the exe now reads otherwise; set \
             {settings} in the game's file to switch"
        ));
    }
    notes
}

/// The rows saying which `WINEDLLOVERRIDES` entry a game needs for Wine to
/// load ReShade's `dll`, and where it goes: Steam's launch options for a
/// Steam game, or else the environment of whatever starts it.
pub fn wine_override_rows(entry: &str, dll: &str, steam: bool) {
    row(
        "launch option",
        &format!("Wine needs WINEDLLOVERRIDES=\"{entry}\" to load ReShade's {dll}"),
    );
    if steam {
        row(
            "",
            &format!(
                "Steam: set the game's launch options to WINEDLLOVERRIDES=\"{entry}\" %command%"
            ),
        );
    } else {
        row(
            "",
            "set it in the environment of whatever starts the game (its launcher's settings)",
        );
    }
}

pub fn present(found: bool) -> &'static str {
    if found { "present" } else { "missing" }
}

pub fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_000_000.0)
}

/// How to run an lzshade command for a game: `--game` is only needed when
/// lzshade looks after more than one.
pub fn command_for(game: &str, rest: &str) -> String {
    let several = Games::load().is_ok_and(|games| games.ids().len() > 1);
    if several {
        format!("lzshade --game {game} {rest}")
    } else {
        format!("lzshade {rest}")
    }
}

/// Asks a yes/no question on the terminal; anything but yes means no.
pub fn confirm(question: &str) -> Result<bool> {
    if !io::stdin().is_terminal() {
        bail!("not asking for confirmation without a terminal; pass --yes to go ahead");
    }
    print!("{question} [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}
