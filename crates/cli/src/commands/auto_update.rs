//! `lzshade auto-update [on|off]`.

use anyhow::{Result, bail};
use lzshade_core::game::{self, Overrides};
use lzshade_core::{addon, reshade};

use crate::cli::OnOff;
use crate::output::command_for;

pub fn run(overrides: &Overrides, state: Option<OnOff>) -> Result<()> {
    let install = game::detect(overrides)?;
    let game_dir = &install.game_dir;
    if !game_dir.join(reshade::INI_NAME).is_file() {
        bail!(
            "there's no ReShade.ini in {}; run `{}` first",
            game_dir.display(),
            command_for(&install.id, "install")
        );
    }
    if let Some(state) = state {
        // ReShade keeps its settings in memory and saves them back, which
        // would undo a change made underneath it.
        if install.is_running() {
            bail!(
                "{} is running; use the switch in ReShade's Add-ons tab, or close the game first",
                install.name
            );
        }
        addon::set_auto_update(game_dir, matches!(state, OnOff::On))?;
    }
    let on = addon::auto_update(game_dir)?.unwrap_or(false);
    if on {
        println!("Updates run each time {} starts.", install.name);
    } else {
        println!(
            "{} starts without checking for updates. `{}` still works.",
            install.name,
            command_for(&install.id, "update")
        );
    }
    if !addon::is_installed(game_dir) {
        println!();
        println!("{}", addon_missing_note(&install.id));
    }
    Ok(())
}

/// Why lzshade's add-on isn't in the game folder, and what to do.
pub fn addon_missing_note(game: &str) -> String {
    if addon::EMBEDDED.is_some() {
        format!(
            "lzshade's ReShade add-on isn't in the game folder yet; `{}` puts it there.",
            command_for(game, "update")
        )
    } else {
        "This lzshade was built without its ReShade add-on, so nothing updates at game start. \
         Install mingw-w64-gcc and rebuild lzshade."
            .to_owned()
    }
}
