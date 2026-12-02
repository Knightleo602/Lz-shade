//! Core of lzshade: finding games, installing ReShade and managing shader packs.
//!
//! The `lzshade` CLI is a thin layer over this crate, and a later desktop app
//! is meant to reuse it as-is.

pub mod addon;
pub mod archive;
pub mod backups;
pub mod d3dcompiler;
pub mod download;
pub mod fsutil;
pub mod game;
pub mod games;
pub mod hooks;
pub mod ini;
pub mod install;
pub mod packs;
pub mod paths;
pub mod pe;
pub mod platform;
pub mod renderer;
pub mod report;
pub mod repos;
pub mod reshade;
pub mod state;
pub mod status;
pub mod steam;
pub mod uninstall;
pub mod wine;
