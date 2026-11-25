//! Core of lzshade: finding the game, installing ReShade and managing shader packs.
//!
//! The `lzshade` CLI is a thin layer over this crate, and a later desktop app
//! is meant to reuse it as-is.

pub mod addon;
pub mod archive;
pub mod d3dcompiler;
pub mod download;
pub mod fsutil;
pub mod game;
pub mod gposingway;
pub mod ini;
pub mod install;
pub mod paths;
pub mod pe;
pub mod report;
pub mod repos;
pub mod reshade;
pub mod state;
pub mod status;
pub mod uninstall;
pub mod wine;
