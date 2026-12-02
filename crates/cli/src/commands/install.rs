//! `lzshade install`, and the plan and summary printing `update` shares.

use std::fs;

use anyhow::Result;
use lzshade_core::game::{self, GameInstall, Overrides};
use lzshade_core::install::{
    self, Action, ApplyOptions, PackPlan, Plan, RepoPlan, ReshadeChoice, Summary,
};
use lzshade_core::{addon, d3dcompiler, ini, platform, repos, reshade};

use crate::background::wait_for_downloads;
use crate::commands::auto_update::addon_missing_note;
use crate::output::{TermReporter, command_for, row};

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
    // d3dcompiler_47 is only lzshade's business in a Wine prefix; Windows
    // ships its own.
    if platform::GAMES_RUN_IN_WINE {
        row(
            "d3dcompiler_47",
            match plan.d3dcompiler {
                _ if !plan.manages_d3dcompiler => "left alone (the game's file turns this off)",
                Action::Keep if plan.other_prefix => {
                    "left alone: lzshade installed into another Wine prefix"
                }
                Action::Keep => "native DLL in place",
                Action::Repair => "replaced since the last install; will reinstall the native DLL",
                _ => "will install the native DLL",
            },
        );
    }

    let version = &plan.reshade_version;
    let reshade = describe(
        &plan.reshade,
        version,
        "dxgi.dll is missing or isn't ReShade",
    );
    row(
        "ReShade",
        &match (
            &plan.reshade,
            plan.reshade_pinned,
            plan.reshade_latest.as_deref(),
        ) {
            (_, false, _) => reshade,
            (Action::Keep, true, Some(latest)) if latest != version => format!(
                "{version}, pinned (the latest is {latest}; `lzshade install` switches to it)"
            ),
            (Action::Keep, true, _) => format!("{version}, pinned"),
            (_, true, _) => format!("{reshade} (pinned)"),
        },
    );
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
    row(
        "ReShade",
        &if plan.reshade.is_needed() {
            format!("{} installed as dxgi.dll{pinned}", plan.reshade_version)
        } else {
            format!("{} (already up to date{pinned})", plan.reshade_version)
        },
    );
    if install.prefix.is_some() {
        row(
            "d3dcompiler_47",
            &match &summary.d3dcompiler {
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
    row(
        "auto-update",
        &match addon::auto_update(game_dir) {
            _ if addon::EMBEDDED.is_none() => "not available (built without the add-on)".to_owned(),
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
    if addon::EMBEDDED.is_none() {
        println!();
        println!("{}", addon_missing_note(&install.id));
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
