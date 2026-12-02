//! `lzshade auto-update [on|off]`.

use anyhow::{Result, bail};
use lzshade_core::game::{self, Overrides};
use lzshade_core::pe::Bitness;
use lzshade_core::state::State;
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
    // The add-on that goes with what was installed, or would be.
    let bits = install
        .renderer(&State::load(&install.id)?)
        .map_or(Bitness::Bits64, |renderer| renderer.bits);
    if !addon::is_installed(game_dir, bits) {
        println!();
        println!("{}", addon_missing_note(&install.id, bits));
    }
    Ok(())
}

/// Why lzshade's add-on for a game of `bits` isn't in the game folder, and
/// what to do.
pub fn addon_missing_note(game: &str, bits: Bitness) -> String {
    if addon::embedded(bits).is_some() {
        format!(
            "lzshade's ReShade add-on isn't in the game folder yet; `{}` puts it there.",
            command_for(game, "update")
        )
    } else if bits == Bitness::Bits32 && addon::EMBEDDED.is_some() {
        "This lzshade was built without its 32-bit ReShade add-on, so nothing updates as this \
         32-bit game starts. Install mingw-w64's 32-bit g++ (i686-w64-mingw32-g++) and rebuild \
         lzshade."
            .to_owned()
    } else {
        "This lzshade was built without its ReShade add-on, so nothing updates at game start. \
         Install mingw-w64-gcc and rebuild lzshade."
            .to_owned()
    }
}
