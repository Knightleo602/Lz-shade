//! Terminal output shared by the commands: progress, rows and questions.

use std::cell::Cell;
use std::io::{self, IsTerminal, Write};

use anyhow::{Result, bail};
use lzshade_core::games::Games;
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
