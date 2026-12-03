//! `lzshade install`, and the plan and summary printing `update` shares.

use std::fs;

use anyhow::Result;
use lzshade_core::game::{self, GameInstall, Overrides};
use lzshade_core::install::{
    self, Action, ApplyOptions, PackPlan, Plan, RepoPlan, ReshadeChoice, Summary,
};
use lzshade_core::reshade::Installed;
use lzshade_core::{addon, d3dcompiler, ini, platform, repos, reshade};

use crate::background::wait_for_downloads;
use crate::commands::auto_update::addon_missing_note;
use crate::output::{
    TermReporter, command_for, describe_renderer, renderer_notes, row, wine_override_rows,
};

pub fn run(overrides: &Overrides, force: bool, reshade_version: Option<String>) -> Result<()> {
    let install = game::detect(overrides)?;
    let _downloads = wait_for_downloads()?;
    let options = install::Options {
        force,
        reshade: reshade_version.map_or(ReshadeChoice::Latest, ReshadeChoice::Pin),
    };
    let reporter = TermReporter::new();
    let plan = install::plan(&install, &options, &reporter)?;
    let summary = install::apply(&install, &plan, &ApplyOptions::default(), &reporter)?;
    print_summary(&plan, &summary, &install);
    Ok(())
}

/// What an update is about to do, one row per part.
pub fn print_plan(plan: &Plan) {
    row("graphics API", &describe_renderer(&plan.renderer));
    for note in renderer_notes(&plan.renderer) {
        row("note", &note);
    }
    // d3dcompiler_47 is only lzshade's business in a Wine prefix; Windows
    // ships its own.
    if platform::GAMES_RUN_IN_WINE {
        row(
            "d3dcompiler_47",
            &match plan.d3dcompiler {
                _ if !plan.renderer.api.needs_d3dcompiler() => {
                    format!("not needed for {}", plan.renderer.api.describe())
                }
                _ if !plan.manages_d3dcompiler => {
                    "left alone (the game's file turns this off)".to_owned()
                }
                Action::Keep if plan.other_prefix => {
                    "left alone: lzshade installed into another Wine prefix".to_owned()
                }
                Action::Keep => "native DLL in place".to_owned(),
                Action::Repair => {
                    "replaced since the last install; will reinstall the native DLL".to_owned()
                }
                _ => "will install the native DLL".to_owned(),
            },
        );
    }

    let version = &plan.reshade_version;
    let reshade = describe_reshade(plan);
    row(
        "ReShade",
        &if let Some(error) = &plan.reshade_error {
            format!("couldn't check, left as it is: {error}")
        } else {
            match (
                &plan.reshade,
                plan.reshade_pinned,
                plan.reshade_latest.as_deref(),
            ) {
                (_, false, _) => reshade,
                (Action::Keep, true, Some(latest)) if latest != version => format!(
                    "{reshade}, pinned (the latest is {latest}; `lzshade install` switches to it)"
                ),
                (Action::Keep, true, _) => format!("{reshade}, pinned"),
                (_, true, _) => format!("{reshade} (pinned)"),
            }
        },
    );
    if plan.reshade == Action::Install && plan.reshade_found == Installed::Other {
        row(
            plan.reshade_dll,
            "isn't ReShade; it goes into the backup to make way",
        );
    }
    if let Some(entry) = &plan.wine_override {
        wine_override_rows(entry, plan.reshade_dll, plan.steam);
    }
    for pack in &plan.packs {
        row(&pack.pack.name, &describe_pack(pack));
        if pack.release.is_some() {
            for file in &pack.missing_files {
                row(file, &format!("missing; will put in {}'s", pack.pack.name));
            }
        }
    }
    if !plan.reshade_ini.is_empty() {
        let keys: Vec<String> = plan
            .reshade_ini
            .iter()
            .map(|setting| format!("{}.{}", setting.section, setting.key))
            .collect();
        row("ReShade.ini", &format!("will set {}", keys.join(", ")));
    }
    match plan.addon {
        Action::Keep => {}
        Action::Install => row("auto-update", "will install lzshade's ReShade add-on"),
        _ => row("auto-update", "will update lzshade's ReShade add-on"),
    }
    for repo in &plan.repos {
        row(&repo.repo.name, &describe_repo(repo));
    }
    for note in &plan.notes {
        row("note", note);
    }
    for error in &plan.pack_errors {
        row("pack", &format!("left out: {error}"));
    }
    if !plan.search_paths.is_empty() {
        row(
            "search paths",
            &format!(
                "will add {} to ReShade.ini",
                plan.search_paths.all().join(", ")
            ),
        );
    }
}

/// One shader pack's row in a plan.
pub fn describe_pack(pack: &PackPlan) -> String {
    match (&pack.release, &pack.error) {
        (Some(release), None) => {
            describe(&pack.action, &release.version, "its folders are missing")
        }
        (_, error) => format!(
            "couldn't check, left as it is: {}",
            error.as_deref().unwrap_or("no release")
        ),
    }
}

/// One shader repository's row in a plan, with short commits.
pub fn describe_repo(repo: &RepoPlan) -> String {
    let (Some(commit), None) = (&repo.commit, &repo.error) else {
        return format!(
            "couldn't check, left as it is: {}",
            repo.error.as_deref().unwrap_or("no commit")
        );
    };
    let action = match &repo.action {
        Action::Change { from } => Action::Change {
            from: from.as_deref().map(|c| repos::short(c).to_owned()),
        },
        other => other.clone(),
    };
    describe(&action, repos::short(commit), "its folder is missing")
}

/// ReShade's row in a plan: its version, its name in the game folder, and
/// what it takes the place of.
fn describe_reshade(plan: &Plan) -> String {
    let version = &plan.reshade_version;
    let dll = plan.reshade_dll;
    let bits = plan.renderer.bits;
    let mut text = match (&plan.reshade, &plan.reshade_found) {
        (Action::Keep, _) => format!("{version} as {dll}, up to date"),
        (
            Action::Change { from: Some(from) },
            Installed::Reshade {
                bits: Some(found_bits),
                ..
            },
        ) if *found_bits != bits => format!(
            "{from} ({}) → {version} ({}), as {dll}",
            found_bits.describe(),
            bits.describe()
        ),
        (Action::Repair, _) => {
            format!("{dll} is missing or isn't ReShade; will reinstall {version}")
        }
        (action, _) => format!("{} as {dll}", describe(action, version, "")),
    };
    if let Some(old) = &plan.old_reshade_dll {
        text.push_str(&format!(", in place of {old}"));
    }
    text
}

/// One part of a plan. `repair_reason` says what went missing.
fn describe(action: &Action, version: &str, repair_reason: &str) -> String {
    match action {
        Action::Keep => format!("{version}, up to date"),
        Action::Install => format!("will install {version}"),
        Action::Change { from } => format!(
            "{} → {version}",
            from.as_deref().unwrap_or("unknown version")
        ),
        Action::Repair => format!("{repair_reason}; will reinstall {version}"),
        Action::Reinstall => format!("will reinstall {version}"),
    }
}

/// What `lzshade install` did.
fn print_summary(plan: &Plan, summary: &Summary, install: &GameInstall) {
    let game_dir = &install.game_dir;
    println!();
    println!("Done.");
    let pinned = if plan.reshade_pinned {
        ", pinned for updates"
    } else {
        ""
    };
    row("graphics API", &describe_renderer(&plan.renderer));
    for note in renderer_notes(&plan.renderer) {
        row("note", &note);
    }
    let in_place_of = plan
        .old_reshade_dll
        .as_ref()
        .map_or(String::new(), |old| format!(", in place of {old}"));
    row(
        "ReShade",
        &if plan.reshade.is_needed() {
            format!(
                "{} installed as {}{in_place_of}{pinned}",
                plan.reshade_version, plan.reshade_dll
            )
        } else {
            format!(
                "{} as {} (already up to date{pinned}){in_place_of}",
                plan.reshade_version, plan.reshade_dll
            )
        },
    );
    if let Some(entry) = &plan.wine_override {
        wine_override_rows(entry, plan.reshade_dll, plan.steam);
    }
    if install.prefix.is_some() {
        row(
            "d3dcompiler_47",
            &match &summary.d3dcompiler {
                _ if !plan.renderer.api.needs_d3dcompiler() => {
                    format!("not needed for {}", plan.renderer.api.describe())
                }
                _ if !install.d3dcompiler => {
                    "left to the game (its file turns this off)".to_owned()
                }
                d3dcompiler::Outcome::AlreadyNative => "native DLL already in place".to_owned(),
                d3dcompiler::Outcome::Installed { backup: None } => {
                    "native DLL installed in system32".to_owned()
                }
                d3dcompiler::Outcome::Installed {
                    backup: Some(backup),
                } => format!(
                    "native DLL installed; Wine's copy saved to {}",
                    backup.display()
                ),
            },
        );
    }
    for pack in &plan.packs {
        let installed = summary
            .packs_installed
            .iter()
            .find(|(name, _, _)| *name == pack.pack.name);
        row(
            &pack.pack.name,
            &match (installed, &pack.release) {
                (Some((_, version, files)), _) => format!("{version} ({files} files)"),
                (None, Some(release)) => format!("{} (already up to date)", release.version),
                (None, None) => describe_pack(pack),
            },
        );
    }
    for (file, pack) in &summary.files_added {
        row(file, &format!("put in from {pack}"));
    }
    if !summary.ini_settings.is_empty() {
        row(
            "ReShade.ini",
            &format!(
                "set {} from the game's file",
                summary.ini_settings.join(", ")
            ),
        );
    }
    for repo in &plan.repos {
        if repo.error.is_some() {
            row(&repo.repo.name, &describe_repo(repo));
        }
    }
    if !summary.repos_installed.is_empty() {
        row("repos", &summary.repos_installed.join(", "));
    }
    if let Some(backup) = &summary.backup {
        row(
            "backup",
            &format!("what it replaced is in {}", backup.display()),
        );
    }
    let bits = plan.renderer.bits;
    row(
        "auto-update",
        &match addon::auto_update(game_dir) {
            _ if addon::embedded(bits).is_none() => format!(
                "not available (built without the {} add-on)",
                bits.describe()
            ),
            Ok(Some(true)) => format!(
                "on: each game start checks for updates (`{}` stops it)",
                command_for(&install.id, "auto-update off")
            ),
            _ => format!(
                "off (`{}` turns it on)",
                command_for(&install.id, "auto-update on")
            ),
        },
    );
    if addon::embedded(bits).is_none() {
        println!();
        println!("{}", addon_missing_note(&install.id, bits));
    }

    println!();
    let ini_text = fs::read_to_string(game_dir.join(reshade::INI_NAME)).unwrap_or_default();
    let key = match ini::get(&ini_text, "INPUT", "KeyOverlay") {
        Some(_) => reshade::overlay_key(&ini_text),
        // ReShade's own default.
        None => Some("Home".to_owned()),
    };
    match key {
        Some(key) => println!("Start {}. {key} opens ReShade's menu.", install.name),
        None => println!("Start {}.", install.name),
    }
}
